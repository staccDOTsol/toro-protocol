//! Unified zero-copy `#![no_std]` `FeeLever` + reusable 16-slot `TwapRingBuffer`
//! + 3-tier `AggroPreset` (`Chill`, `Balanced`, `MostAggro`) (Boards #705 & #722):
//!
//! > "every fee lever is either automajick over observations in timeweighted avgs
//! >  and/or set by creator;"
//!
//! Architecture:
//! - `TwapRingBuffer` (1,088 bytes, 8-byte aligned Pod) stores the shared 16-slot
//!   time-weighted observation ring buffer so accounts with multiple fee levers
//!   (`WrapVault`, `ManagedPair`, `ProtocolConfig`) share ONE ring buffer with zero bloat!
//! - `FeeLever` (56 bytes, 8-byte aligned Pod) stores per-lever mode (`CreatorSet`,
//!   `AutoTwap`, `Hybrid`), `AggroPreset` (`Chill`, `Balanced`, `MostAggro`), creator
//!   authority (irreversibly renounceable to `[0u8; 32]`), anti-honeypot `[min_bps, max_bps]`
//!   bounds (ceiling monotonically non-increasing!), `max_step_bps`, `target_vol_bps`,
//!   and `flash_detonate_bps`!

use bytemuck::{Pod, Zeroable};
use solana_program_error::ProgramError;

use crate::math::{
    abs_delta_bps_u128, MAX_PROTOCOL_FEE_BPS, MAX_ROUTER_FEE_BPS, MAX_T22_TRANSFER_FEE_BPS,
    MAX_WHIRLPOOL_FEE_RATE, MAX_WRAP_REFERRAL_BPS,
};

pub const TWAP_RING_LEN: usize = 16;
pub const MIN_OBSERVATION_SPACING_SECS: u32 = 15;
pub const DEFAULT_TWAP_WINDOW_SECS: u32 = 300;
pub const ZERO_CREATOR: [u8; 32] = [0u8; 32];
/// Minimum delta (bps) required before pushing an upstream 2-epoch-delayed T22 `SetTransferFee`
/// CPI (`#999`), preventing noise-driven oscillation of `newerTransferFee`.
pub const T22_SET_FEE_DEADBAND_BPS: u16 = 10;

/// 8-byte-aligned Pod wrapper for `u128` ensuring identical zero-copy byte layout
/// on both host (`aarch64`/`x86_64`) and Solana SBF (`sbpf`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct PodU128 {
    pub lo: u64,
    pub hi: u64,
}

impl PodU128 {
    pub const ZERO: Self = Self { lo: 0, hi: 0 };

    #[inline]
    pub const fn from_u128(v: u128) -> Self {
        Self {
            lo: v as u64,
            hi: (v >> 64) as u64,
        }
    }

    #[inline]
    pub const fn get(self) -> u128 {
        (self.lo as u128) | ((self.hi as u128) << 64)
    }
}

/// Pod-safe `FeeLeverMode` discriminant.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeeLeverMode {
    CreatorSet = 0,
    AutoTwap = 1,
    Hybrid = 2,
}

impl FeeLeverMode {
    #[inline]
    pub fn try_from_u8(v: u8) -> Result<Self, ProgramError> {
        match v {
            0 => Ok(Self::CreatorSet),
            1 => Ok(Self::AutoTwap),
            2 => Ok(Self::Hybrid),
            _ => Err(ProgramError::InvalidArgument),
        }
    }
}

/// 3-tier one-click UX preset for `AutoTwap` / `Hybrid` fee levers & PR #1508 ratchet
/// (Board #722 — `MostAggro` is the default for `toroSOL` itself!).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggroPreset {
    /// T22 `25..100 bps` (init 50), LP `15..60 bps` (flash 2 bp), max_step 15 bps, window 900s,
    /// PR #1508 slow 1 bp / fast 2 bp.
    Chill = 0,
    /// T22 `50..250 bps` (init 150), LP `25..120 bps` (flash 2 bp), max_step 35 bps, window 300s,
    /// PR #1508 slow 2 bp / fast 5 bp.
    Balanced = 1,
    /// DEFAULT FOR `toroSOL`! T22 `150..500 bps` (init 300, hard cap <= 1000 bps),
    /// LP `30..250 bps` (flash 2 bp), max_step 75 bps, window 120s,
    /// PR #1508 slow 5 bp / fast 15 bp.
    MostAggro = 2,
}

impl AggroPreset {
    #[inline]
    pub fn try_from_u8(v: u8) -> Result<Self, ProgramError> {
        match v {
            0 => Ok(Self::Chill),
            1 => Ok(Self::Balanced),
            2 => Ok(Self::MostAggro),
            _ => Err(ProgramError::InvalidArgument),
        }
    }

    #[inline]
    pub const fn twap_window_secs(self) -> u32 {
        match self {
            Self::Chill => 900,
            Self::Balanced => 300,
            Self::MostAggro => 120,
        }
    }

    /// `(min_bps, max_bps, init_bps, max_step_bps, target_vol_bps, flash_detonate_bps)`
    /// for Token-2022 `TransferFeeConfig` (1 bp = 1).
    #[inline]
    pub const fn t22_params(self) -> (u16, u16, u16, u16, u16, u16) {
        match self {
            Self::Chill => (25, 100, 50, 15, 300, 800),
            Self::Balanced => (50, 250, 150, 35, 250, 600),
            Self::MostAggro => (150, 500, 300, 75, 200, 400),
        }
    }

    /// `(min_rate, max_rate, init_rate, max_step_rate, target_vol_bps, shock_trigger_bps)`
    /// for Orca Whirlpool `fee_rate` in hundredths of a bp (`100 = 1 bp`, `10_000 = 1%`).
    /// Note: `shock_trigger_bps > target_vol_bps` strictly governs extreme-volatility jumps
    /// UP to `max_rate` (keeping smooth linear interpolation live across `0..target_vol_bps`),
    /// while stale-divergence flash-detonation DOWN to `2 bp` (`200` hundredths-of-bp) is
    /// exposed separately via [`Self::lp_flash_detonate_fee_rate`] & [`Self::lp_flash_detonate_trigger_bps`].
    #[inline]
    pub const fn lp_whirlpool_params(self) -> (u16, u16, u16, u16, u16, u16) {
        match self {
            Self::Chill => (1_500, 6_000, 2_500, 1_500, 300, 800),
            Self::Balanced => (2_500, 12_000, 5_000, 3_500, 250, 600),
            Self::MostAggro => (3_000, 25_000, 10_000, 7_500, 200, 400),
        }
    }

    /// Target Whirlpool `fee_rate` (hundredths-of-bp) when flash-detonating DOWN on stale divergence (`2 bp`).
    #[inline]
    pub const fn lp_flash_detonate_fee_rate(self) -> u16 {
        200
    }

    /// Spot-vs-floor divergence trigger (bps) for LP flash-detonation DOWN to `2 bp`.
    #[inline]
    pub const fn lp_flash_detonate_trigger_bps(self) -> u16 {
        match self {
            Self::Chill => 300,
            Self::Balanced => 250,
            Self::MostAggro => 205,
        }
    }

    /// `(min_bps, max_bps, init_bps, max_step_bps, target_vol_bps, flash_detonate_bps)`
    /// for `toro-router` protocol fee (100% routed to `burnt-toroSOL` sink).
    #[inline]
    pub const fn router_params(self) -> (u16, u16, u16, u16, u16, u16) {
        match self {
            Self::Chill => (2, 15, 5, 3, 300, 800),
            Self::Balanced => (5, 30, 10, 8, 250, 600),
            Self::MostAggro => (10, 50, 20, 15, 200, 400),
        }
    }

    /// `(min_bps, max_bps, init_bps, max_step_bps, target_vol_bps, flash_detonate_bps)`
    /// for `toro-wrap` bounded `wrap_referral_bps` (`<= 100 bps` hard cap per #709).
    #[inline]
    pub const fn wrap_referral_params(self) -> (u16, u16, u16, u16, u16, u16) {
        match self {
            Self::Chill => (5, 25, 10, 5, 300, 800),
            Self::Balanced => (10, 50, 20, 10, 250, 600),
            Self::MostAggro => (15, 100, 25, 20, 200, 400),
        }
    }

    /// `(min_bps, max_bps, init_bps, max_step_bps)` for StakePool realtime `SolDeposit`/`StakeDeposit`
    /// and epoch-bounded `SolWithdrawal`/`StakeWithdrawal` mint/burn fees (`#999`).
    #[inline]
    pub const fn stake_pool_mint_burn_params(self) -> (u16, u16, u16, u16) {
        match self {
            Self::Chill => (10, 50, 15, 10),
            Self::Balanced => (25, 100, 35, 20),
            Self::MostAggro => (50, 200, 75, 35),
        }
    }

    /// `(min_bps, max_bps, init_bps, max_step_bps, target_vol_bps, flash_detonate_bps)`
    /// for protocol-level `protocol_fee_bps` (`burnt-toroSOL` sink share).
    #[inline]
    pub const fn protocol_fee_params(self) -> (u16, u16, u16, u16, u16, u16) {
        match self {
            Self::Chill => (500, 1_500, 1_000, 100, 300, 800),
            Self::Balanced => (750, 2_000, 1_000, 150, 250, 600),
            Self::MostAggro => (1_000, 2_500, 1_500, 250, 200, 400),
        }
    }
}

/// Fixed-size 64-byte zero-copy observation slot in the 16-slot TWAP ring buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct TwapObservation {
    pub timestamp: i64,
    pub slot: u64,
    /// Cumulative time-weighted price: `sum(prev_price_x64 * dt)` (wrapping u128).
    pub cum_price_x64: PodU128,
    /// Cumulative time-weighted realized volatility / spot-vs-floor divergence:
    /// `sum(prev_abs_delta_bps * dt)` (wrapping u128).
    pub cum_abs_delta_bps: PodU128,
    /// Cumulative fee/trade volume integral (wrapping u128).
    pub cum_fee_volume: PodU128,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TwapSnapshot {
    /// True if a new ring-buffer observation was recorded (`false` on same-slot or `< spacing`).
    pub observed: bool,
    /// Time-weighted average price (`Q64`) over `[now_ts - twap_window_secs, now_ts]`.
    pub twap_price_x64: u128,
    /// Time-weighted realized volatility / spot-vs-floor divergence (bps) over window.
    pub twap_vol_bps: u16,
    /// Fee volume observed over window.
    pub window_fee_volume: u128,
}

/// Reusable 16-slot zero-copy TWAP observation ring buffer (1,072 bytes, 8-byte aligned).
/// One ring buffer can feed MULTIPLE lightweight `FeeLever`s inside the same PDA account!
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct TwapRingBuffer {
    pub last_price_x64: PodU128,
    pub last_crank_ts: i64,
    pub last_crank_slot: u64,
    pub min_obs_spacing_secs: u32,
    pub twap_window_secs: u32,
    pub last_abs_delta_bps: u16,
    pub head_idx: u8,
    pub obs_count: u8,
    pub _pad: [u8; 4],
    pub observations: [TwapObservation; TWAP_RING_LEN],
}

impl Default for TwapRingBuffer {
    fn default() -> Self {
        Self::zeroed()
    }
}

impl TwapRingBuffer {
    pub fn init(
        &mut self,
        min_obs_spacing_secs: u32,
        twap_window_secs: u32,
        initial_price_x64: u128,
        now_ts: i64,
        now_slot: u64,
    ) -> Result<(), ProgramError> {
        let spacing = if min_obs_spacing_secs == 0 {
            MIN_OBSERVATION_SPACING_SECS
        } else {
            min_obs_spacing_secs
        };
        if spacing < MIN_OBSERVATION_SPACING_SECS {
            return Err(ProgramError::InvalidArgument);
        }
        let window = if twap_window_secs == 0 {
            DEFAULT_TWAP_WINDOW_SECS.max(spacing)
        } else {
            twap_window_secs
        };
        if window < spacing {
            return Err(ProgramError::InvalidArgument);
        }

        *self = Self::zeroed();
        self.last_price_x64 = PodU128::from_u128(initial_price_x64);
        self.last_crank_ts = now_ts;
        self.last_crank_slot = now_slot;
        self.min_obs_spacing_secs = spacing;
        self.twap_window_secs = window;
        self.last_abs_delta_bps = 0;
        self.head_idx = 0;
        self.obs_count = 1;
        self.observations[0] = TwapObservation {
            timestamp: now_ts,
            slot: now_slot,
            cum_price_x64: PodU128::ZERO,
            cum_abs_delta_bps: PodU128::ZERO,
            cum_fee_volume: PodU128::ZERO,
        };
        Ok(())
    }

    pub fn init_from_preset(
        &mut self,
        preset: AggroPreset,
        initial_price_x64: u128,
        now_ts: i64,
        now_slot: u64,
    ) -> Result<(), ProgramError> {
        self.init(
            MIN_OBSERVATION_SPACING_SECS,
            preset.twap_window_secs(),
            initial_price_x64,
            now_ts,
            now_slot,
        )
    }

    /// Permissionlessly records a time-weighted observation with manipulation resistance:
    /// 1. Rejects backward timestamps (`now_ts < latest.timestamp`).
    /// 2. Same-slot (`now_slot <= latest.slot`) or spacing `< min_obs_spacing_secs` -> no-op!
    /// 3. Lag-integrates `prev_price_x64 * dt` and `prev_abs_delta_bps * dt` so single-slot
    ///    flash manipulation gets ZERO immediate TWAP weight!
    pub fn record_observation(
        &mut self,
        spot_price_x64: u128,
        floor_price_x64: u128,
        fee_volume_delta: u64,
        now_ts: i64,
        now_slot: u64,
    ) -> Result<TwapSnapshot, ProgramError> {
        if self.obs_count == 0 {
            self.observations[0] = TwapObservation {
                timestamp: now_ts,
                slot: now_slot,
                cum_price_x64: PodU128::ZERO,
                cum_abs_delta_bps: PodU128::ZERO,
                cum_fee_volume: PodU128::from_u128(u128::from(fee_volume_delta)),
            };
            self.head_idx = 0;
            self.obs_count = 1;
            self.last_price_x64 = PodU128::from_u128(spot_price_x64);
            self.last_crank_ts = now_ts;
            self.last_crank_slot = now_slot;
            return Ok(TwapSnapshot {
                observed: true,
                twap_price_x64: spot_price_x64,
                twap_vol_bps: 0,
                window_fee_volume: u128::from(fee_volume_delta),
            });
        }

        let head = (self.head_idx as usize) % TWAP_RING_LEN;
        let latest = self.observations[head];

        if now_ts < latest.timestamp {
            return Err(ProgramError::InvalidArgument);
        }

        let dt_i64 = now_ts
            .checked_sub(latest.timestamp)
            .ok_or(ProgramError::ArithmeticOverflow)?;

        if now_slot <= latest.slot || dt_i64 < i64::from(self.min_obs_spacing_secs) {
            return Ok(TwapSnapshot {
                observed: false,
                twap_price_x64: self.last_price_x64.get(),
                twap_vol_bps: self.last_abs_delta_bps,
                window_fee_volume: 0,
            });
        }

        let dt = dt_i64 as u128;
        let prev_price = self.last_price_x64.get();

        let new_cum_price = latest
            .cum_price_x64
            .get()
            .wrapping_add(prev_price.wrapping_mul(dt));
        let new_cum_abs_delta = latest
            .cum_abs_delta_bps
            .get()
            .wrapping_add(u128::from(self.last_abs_delta_bps).wrapping_mul(dt));
        let new_cum_fee_vol = latest
            .cum_fee_volume
            .get()
            .wrapping_add(u128::from(fee_volume_delta));

        let move_bps = abs_delta_bps_u128(spot_price_x64, prev_price, prev_price.max(1));
        let floor_div_bps = if floor_price_x64 > 0 {
            abs_delta_bps_u128(spot_price_x64, floor_price_x64, floor_price_x64)
        } else {
            0
        };
        let next_abs_delta_bps = core::cmp::max(move_bps, floor_div_bps);

        let next_head = (head + 1) % TWAP_RING_LEN;
        let new_obs = TwapObservation {
            timestamp: now_ts,
            slot: now_slot,
            cum_price_x64: PodU128::from_u128(new_cum_price),
            cum_abs_delta_bps: PodU128::from_u128(new_cum_abs_delta),
            cum_fee_volume: PodU128::from_u128(new_cum_fee_vol),
        };
        self.observations[next_head] = new_obs;
        self.head_idx = next_head as u8;
        if (self.obs_count as usize) < TWAP_RING_LEN {
            self.obs_count += 1;
        }
        self.last_price_x64 = PodU128::from_u128(spot_price_x64);
        self.last_abs_delta_bps = next_abs_delta_bps;
        self.last_crank_ts = now_ts;
        self.last_crank_slot = now_slot;

        let target_ts = now_ts.saturating_sub(i64::from(self.twap_window_secs));
        let count = core::cmp::min(self.obs_count as usize, TWAP_RING_LEN);
        let mut anchor = latest;
        for step in 1..count {
            let idx = (next_head + TWAP_RING_LEN - step) % TWAP_RING_LEN;
            let obs = self.observations[idx];
            anchor = obs;
            if obs.timestamp <= target_ts {
                break;
            }
        }

        let window_dt = (new_obs.timestamp - anchor.timestamp).max(1) as u128;
        let twap_price_x64 = new_obs
            .cum_price_x64
            .get()
            .wrapping_sub(anchor.cum_price_x64.get())
            / window_dt;
        let twap_vol_u128 = new_obs
            .cum_abs_delta_bps
            .get()
            .wrapping_sub(anchor.cum_abs_delta_bps.get())
            / window_dt;
        let twap_vol_bps = core::cmp::min(twap_vol_u128, 10_000) as u16;
        let window_fee_volume = new_obs
            .cum_fee_volume
            .get()
            .wrapping_sub(anchor.cum_fee_volume.get());

        Ok(TwapSnapshot {
            observed: true,
            twap_price_x64,
            twap_vol_bps,
            window_fee_volume,
        })
    }

    /// Computes the current windowed TWAP price (`Q64`) without mutating state.
    /// Returns `last_price_x64` if fewer than 2 observations exist.
    pub fn current_twap_price_x64(&self, now_ts: i64) -> u128 {
        if self.obs_count < 2 {
            return self.last_price_x64.get();
        }
        let head = (self.head_idx as usize) % TWAP_RING_LEN;
        let latest = self.observations[head];
        let target_ts = now_ts.saturating_sub(i64::from(self.twap_window_secs));
        let count = core::cmp::min(self.obs_count as usize, TWAP_RING_LEN);
        let mut anchor = self.observations[(head + TWAP_RING_LEN - 1) % TWAP_RING_LEN];
        for step in 1..count {
            let idx = (head + TWAP_RING_LEN - step) % TWAP_RING_LEN;
            let obs = self.observations[idx];
            anchor = obs;
            if obs.timestamp <= target_ts {
                break;
            }
        }
        let dt = (latest.timestamp - anchor.timestamp).max(1) as u128;
        latest
            .cum_price_x64
            .get()
            .wrapping_sub(anchor.cum_price_x64.get())
            / dt
    }

    /// Computes the current windowed lag-integrated TWAP volatility (`sum(vol * dt) / window_dt`,
    /// capped at `10_000 bps`) without mutating state. Returns `last_abs_delta_bps` if `< 2` obs.
    pub fn current_twap_vol_bps(&self, now_ts: i64) -> u16 {
        if self.obs_count < 2 {
            return self.last_abs_delta_bps;
        }
        let head = (self.head_idx as usize) % TWAP_RING_LEN;
        let latest = self.observations[head];
        let target_ts = now_ts.saturating_sub(i64::from(self.twap_window_secs));
        let count = core::cmp::min(self.obs_count as usize, TWAP_RING_LEN);
        let mut anchor = self.observations[(head + TWAP_RING_LEN - 1) % TWAP_RING_LEN];
        for step in 1..count {
            let idx = (head + TWAP_RING_LEN - step) % TWAP_RING_LEN;
            let obs = self.observations[idx];
            anchor = obs;
            if obs.timestamp <= target_ts {
                break;
            }
        }
        let dt = (latest.timestamp - anchor.timestamp).max(1) as u128;
        let vol = latest
            .cum_abs_delta_bps
            .get()
            .wrapping_sub(anchor.cum_abs_delta_bps.get())
            / dt;
        core::cmp::min(vol, 10_000) as u16
    }

    /// Anti-flash-loan guard (Board #730): computes spot-vs-TWAP deviation in bps and
    /// rejects (`Err(InvalidArgument)`) if it exceeds `max_dev_bps`!
    pub fn assert_spot_within_twap(
        &self,
        spot_price_x64: u128,
        max_dev_bps: u16,
        now_ts: i64,
    ) -> Result<u16, ProgramError> {
        let twap = self.current_twap_price_x64(now_ts);
        if twap == 0 {
            return Err(ProgramError::InvalidArgument);
        }
        let dev = abs_delta_bps_u128(spot_price_x64, twap, twap);
        if dev > max_dev_bps {
            return Err(ProgramError::InvalidArgument);
        }
        Ok(dev)
    }
}

/// Pure realtime fee-stepping curve supporting both **deadzone-down** (lower friction when
/// spot sits at/below floor or volatility is calm) and **surge-up** (linear ramp to `max_bps`,
/// instant shock jump at `twap_vol_bps >= flash_detonate_bps > 0`). Usable on ALL non-epoch-delayed
/// levers (StakePool `SolDeposit`/`StakeDeposit`, `WrapVault.wrap_fee_bps`, Orca LP, Router).
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn step_realtime_fee_bps(
    current_bps: u16,
    min_bps: u16,
    max_bps: u16,
    max_step_bps: u16,
    target_vol_bps: u16,
    flash_detonate_bps: u16,
    twap_vol_bps: u16,
    deadzone_down: bool,
) -> u16 {
    if min_bps >= max_bps {
        return min_bps;
    }
    let is_flash = !deadzone_down && flash_detonate_bps > 0 && twap_vol_bps >= flash_detonate_bps;
    let target_bps = if deadzone_down || target_vol_bps == 0 || twap_vol_bps == 0 {
        min_bps
    } else if is_flash {
        max_bps
    } else {
        let span = u128::from(max_bps.saturating_sub(min_bps));
        let capped_vol = u128::from(core::cmp::min(twap_vol_bps, target_vol_bps));
        let add = (span * capped_vol) / u128::from(target_vol_bps);
        core::cmp::min(u128::from(min_bps) + add, u128::from(max_bps)) as u16
    };
    let stepped = if is_flash || max_step_bps == 0 {
        target_bps
    } else if target_bps > current_bps {
        core::cmp::min(target_bps, current_bps.saturating_add(max_step_bps))
    } else {
        core::cmp::max(target_bps, current_bps.saturating_sub(max_step_bps))
    };
    stepped.clamp(min_bps, max_bps)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeCrankOutcome {
    pub observed: bool,
    pub fee_changed: bool,
    pub new_bps: u16,
    pub twap_price_x64: u128,
    pub twap_vol_bps: u16,
    pub window_fee_volume: u128,
}

/// Compact 56-byte zero-copy Pod `FeeLever` (8-byte aligned, zero padding).
/// Pairs with a shared `TwapRingBuffer` so one account can govern multiple fee levers cheaply!
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct FeeLever {
    /// Creator authority (`[0u8; 32]` = permanently renounced!).
    pub creator: [u8; 32],
    /// Current active rate (bps, or hundredths-of-bp for Orca Whirlpool `fee_rate`).
    pub current_bps: u16,
    /// Hard minimum rate bound.
    pub min_bps: u16,
    /// Hard maximum anti-honeypot bound (monotonically non-increasing after init!).
    pub max_bps: u16,
    /// Calm baseline rate when TWAP volatility == 0 (`min_bps <= base_bps <= max_bps`).
    pub base_bps: u16,
    /// Max smooth step per crank (`0` disables smoothing).
    pub max_step_bps: u16,
    /// Reference TWAP volatility/divergence (bps) where fee reaches `max_bps`.
    pub target_vol_bps: u16,
    /// Shock threshold (bps): if `twap_vol_bps >= flash_detonate_bps > 0`, jumps to `max_bps`.
    pub flash_detonate_bps: u16,
    /// `0 = CreatorSet`, `1 = AutoTwap`, `2 = Hybrid`.
    pub mode: u8,
    /// `0 = Chill`, `1 = Balanced`, `2 = MostAggro`.
    pub preset: u8,
    pub _pad: [u8; 8],
}

impl Default for FeeLever {
    fn default() -> Self {
        Self::zeroed()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeLeverConfig {
    pub mode: FeeLeverMode,
    pub preset: AggroPreset,
    pub creator: [u8; 32],
    pub initial_bps: u16,
    pub min_bps: u16,
    pub max_bps: u16,
    pub base_bps: u16,
    pub max_step_bps: u16,
    pub target_vol_bps: u16,
    pub flash_detonate_bps: u16,
}

impl FeeLever {
    /// Validates and constructs a `FeeLever` strictly bounded by `hard_cap_bps`.
    pub fn new_checked(cfg: FeeLeverConfig, hard_cap_bps: u16) -> Result<Self, ProgramError> {
        if cfg.max_bps > hard_cap_bps
            || cfg.min_bps > cfg.max_bps
            || cfg.base_bps < cfg.min_bps
            || cfg.base_bps > cfg.max_bps
            || cfg.initial_bps < cfg.min_bps
            || cfg.initial_bps > cfg.max_bps
        {
            return Err(ProgramError::InvalidArgument);
        }
        Ok(Self {
            creator: if cfg.mode == FeeLeverMode::AutoTwap {
                ZERO_CREATOR
            } else {
                cfg.creator
            },
            current_bps: cfg.initial_bps,
            min_bps: cfg.min_bps,
            max_bps: cfg.max_bps,
            base_bps: cfg.base_bps,
            max_step_bps: cfg.max_step_bps,
            target_vol_bps: cfg.target_vol_bps,
            flash_detonate_bps: cfg.flash_detonate_bps,
            mode: cfg.mode as u8,
            preset: cfg.preset as u8,
            _pad: [0u8; 8],
        })
    }

    /// One-click `AggroPreset` constructor for T22 `TransferFeeConfig` (default preset helper).
    pub fn from_preset(preset: AggroPreset, mode: FeeLeverMode) -> Self {
        Self::from_preset_t22(preset, mode, ZERO_CREATOR)
    }

    /// One-click `AggroPreset` constructor for T22 `TransferFeeConfig` (`<= 1000 bps` cap).
    pub fn from_preset_t22(preset: AggroPreset, mode: FeeLeverMode, creator: [u8; 32]) -> Self {
        let (min_bps, max_bps, initial_bps, max_step_bps, target_vol_bps, flash_detonate_bps) =
            preset.t22_params();
        Self::new_checked(
            FeeLeverConfig {
                mode,
                preset,
                creator,
                initial_bps,
                min_bps,
                max_bps,
                base_bps: min_bps,
                max_step_bps,
                target_vol_bps,
                flash_detonate_bps,
            },
            MAX_T22_TRANSFER_FEE_BPS,
        )
        .expect("preset t22 params valid")
    }

    /// One-click `AggroPreset` constructor for Orca Whirlpool `fee_rate` (hundredths of a bp).
    pub fn from_preset_lp(preset: AggroPreset, mode: FeeLeverMode, creator: [u8; 32]) -> Self {
        let (min_bps, max_bps, initial_bps, max_step_bps, target_vol_bps, flash_detonate_bps) =
            preset.lp_whirlpool_params();
        Self::new_checked(
            FeeLeverConfig {
                mode,
                preset,
                creator,
                initial_bps,
                min_bps,
                max_bps,
                base_bps: min_bps,
                max_step_bps,
                target_vol_bps,
                flash_detonate_bps,
            },
            MAX_WHIRLPOOL_FEE_RATE,
        )
        .expect("preset lp params valid")
    }

    /// One-click `AggroPreset` constructor for `toro-router` fee bps (`<= 500 bps` cap).
    pub fn from_preset_router(preset: AggroPreset, mode: FeeLeverMode, creator: [u8; 32]) -> Self {
        let (min_bps, max_bps, initial_bps, max_step_bps, target_vol_bps, flash_detonate_bps) =
            preset.router_params();
        Self::new_checked(
            FeeLeverConfig {
                mode,
                preset,
                creator,
                initial_bps,
                min_bps,
                max_bps,
                base_bps: min_bps,
                max_step_bps,
                target_vol_bps,
                flash_detonate_bps,
            },
            MAX_ROUTER_FEE_BPS,
        )
        .expect("preset router params valid")
    }

    /// One-click `AggroPreset` constructor for `toro-wrap` bounded `wrap_referral_bps` (`<= 100 bps`).
    pub fn from_preset_wrap_referral(
        preset: AggroPreset,
        mode: FeeLeverMode,
        creator: [u8; 32],
    ) -> Self {
        let (min_bps, max_bps, initial_bps, max_step_bps, target_vol_bps, flash_detonate_bps) =
            preset.wrap_referral_params();
        Self::new_checked(
            FeeLeverConfig {
                mode,
                preset,
                creator,
                initial_bps,
                min_bps,
                max_bps,
                base_bps: min_bps,
                max_step_bps,
                target_vol_bps,
                flash_detonate_bps,
            },
            MAX_WRAP_REFERRAL_BPS,
        )
        .expect("preset wrap referral params valid")
    }

    /// One-click `AggroPreset` constructor for `ProtocolConfig.protocol_fee_bps`.
    pub fn from_preset_protocol(
        preset: AggroPreset,
        mode: FeeLeverMode,
        creator: [u8; 32],
        override_initial_bps: Option<u16>,
    ) -> Result<Self, ProgramError> {
        let (mut min_bps, mut max_bps, mut initial_bps, max_step_bps, target_vol_bps, flash_detonate_bps) =
            preset.protocol_fee_params();
        if let Some(init) = override_initial_bps {
            if init > MAX_PROTOCOL_FEE_BPS {
                return Err(ProgramError::InvalidArgument);
            }
            initial_bps = init;
            min_bps = core::cmp::min(min_bps, init);
            max_bps = core::cmp::max(max_bps, init);
        }
        Self::new_checked(
            FeeLeverConfig {
                mode,
                preset,
                creator,
                initial_bps,
                min_bps,
                max_bps,
                base_bps: min_bps,
                max_step_bps,
                target_vol_bps,
                flash_detonate_bps,
            },
            MAX_PROTOCOL_FEE_BPS,
        )
    }

    #[inline]
    pub fn is_renounced(&self) -> bool {
        self.creator == ZERO_CREATOR
    }

    #[inline]
    pub fn mode_enum(&self) -> Result<FeeLeverMode, ProgramError> {
        FeeLeverMode::try_from_u8(self.mode)
    }

    #[inline]
    pub fn preset_enum(&self) -> Result<AggroPreset, ProgramError> {
        AggroPreset::try_from_u8(self.preset)
    }

    /// Creator sets `current_bps` directly strictly within `[min_bps, max_bps]`.
    pub fn creator_set_bps(
        &mut self,
        signer: &[u8; 32],
        new_bps: u16,
    ) -> Result<u16, ProgramError> {
        let mode = self.mode_enum()?;
        if mode == FeeLeverMode::AutoTwap || self.is_renounced() || &self.creator != signer {
            return Err(ProgramError::MissingRequiredSignature);
        }
        if new_bps < self.min_bps || new_bps > self.max_bps {
            return Err(ProgramError::InvalidArgument);
        }
        self.current_bps = new_bps;
        Ok(new_bps)
    }

    /// Creator re-tunes bounds/params (anti-honeypot: `new_max_bps <= self.max_bps`!).
    pub fn creator_tune_params(
        &mut self,
        signer: &[u8; 32],
        new_min_bps: u16,
        new_max_bps: u16,
        new_base_bps: u16,
        new_max_step_bps: u16,
        new_target_vol_bps: u16,
        new_flash_detonate_bps: u16,
    ) -> Result<(), ProgramError> {
        if self.is_renounced() || &self.creator != signer {
            return Err(ProgramError::MissingRequiredSignature);
        }
        if new_max_bps > self.max_bps
            || new_min_bps > new_max_bps
            || new_base_bps < new_min_bps
            || new_base_bps > new_max_bps
        {
            return Err(ProgramError::InvalidArgument);
        }
        self.min_bps = new_min_bps;
        self.max_bps = new_max_bps;
        self.base_bps = new_base_bps;
        self.max_step_bps = new_max_step_bps;
        self.target_vol_bps = new_target_vol_bps;
        self.flash_detonate_bps = new_flash_detonate_bps;
        self.current_bps = self.current_bps.clamp(self.min_bps, self.max_bps);
        Ok(())
    }

    /// Permanently renounces creator control (`creator = [0u8; 32]`). Irreversible!
    pub fn renounce_creator(&mut self, signer: &[u8; 32]) -> Result<(), ProgramError> {
        if self.is_renounced() || &self.creator != signer {
            return Err(ProgramError::MissingRequiredSignature);
        }
        self.creator = ZERO_CREATOR;
        Ok(())
    }

    /// Applies an already-computed `TwapSnapshot` to step this lever's `current_bps`
    /// (zero redundant ring scans when multiple levers share one `TwapRingBuffer`!).
    pub fn apply_twap_snapshot(&mut self, snap: &TwapSnapshot) -> Result<FeeCrankOutcome, ProgramError> {
        self.apply_twap_snapshot_with_deadband(snap, 0)
    }

    /// Applies an already-computed `TwapSnapshot` with an optional `min_delta_bps` deadband
    /// (`#999`: use `T22_SET_FEE_DEADBAND_BPS = 10` on upstream 2-epoch-delayed T22
    /// `SetTransferFee` CPIs so tiny noise never resets the activation epoch!). Boundary hits
    /// (`clamped_bps == min_bps || clamped_bps == max_bps`) always bypass the deadband.
    pub fn apply_twap_snapshot_with_deadband(
        &mut self,
        snap: &TwapSnapshot,
        min_delta_bps: u16,
    ) -> Result<FeeCrankOutcome, ProgramError> {
        let mode = self.mode_enum()?;
        if !snap.observed || mode == FeeLeverMode::CreatorSet {
            return Ok(FeeCrankOutcome {
                observed: snap.observed,
                fee_changed: false,
                new_bps: self.current_bps,
                twap_price_x64: snap.twap_price_x64,
                twap_vol_bps: snap.twap_vol_bps,
                window_fee_volume: snap.window_fee_volume,
            });
        }

        let prev_bps = self.current_bps;
        let is_flash = self.flash_detonate_bps > 0 && snap.twap_vol_bps >= self.flash_detonate_bps;
        let target_bps = if is_flash {
            self.max_bps
        } else if self.target_vol_bps == 0 || snap.twap_vol_bps == 0 {
            self.base_bps
        } else {
            let span = u128::from(self.max_bps.saturating_sub(self.base_bps));
            let capped_vol = u128::from(core::cmp::min(snap.twap_vol_bps, self.target_vol_bps));
            let add = (span * capped_vol) / u128::from(self.target_vol_bps);
            core::cmp::min(u128::from(self.base_bps) + add, u128::from(self.max_bps)) as u16
        };

        let stepped_bps = if is_flash || self.max_step_bps == 0 {
            target_bps
        } else if target_bps > prev_bps {
            core::cmp::min(target_bps, prev_bps.saturating_add(self.max_step_bps))
        } else {
            core::cmp::max(target_bps, prev_bps.saturating_sub(self.max_step_bps))
        };

        let clamped_bps = stepped_bps.clamp(self.min_bps, self.max_bps);
        let at_boundary = clamped_bps == self.min_bps || clamped_bps == self.max_bps;
        let delta = clamped_bps.abs_diff(prev_bps);
        if delta == 0 || (min_delta_bps > 0 && delta < min_delta_bps && !at_boundary) {
            return Ok(FeeCrankOutcome {
                observed: true,
                fee_changed: false,
                new_bps: prev_bps,
                twap_price_x64: snap.twap_price_x64,
                twap_vol_bps: snap.twap_vol_bps,
                window_fee_volume: snap.window_fee_volume,
            });
        }
        self.current_bps = clamped_bps;

        Ok(FeeCrankOutcome {
            observed: true,
            fee_changed: true,
            new_bps: clamped_bps,
            twap_price_x64: snap.twap_price_x64,
            twap_vol_bps: snap.twap_vol_bps,
            window_fee_volume: snap.window_fee_volume,
        })
    }

    /// Convenience: records an observation into `ring` and immediately applies it to `self`.
    pub fn record_and_crank(
        &mut self,
        ring: &mut TwapRingBuffer,
        spot_price_x64: u128,
        floor_price_x64: u128,
        fee_volume_delta: u64,
        now_ts: i64,
        now_slot: u64,
    ) -> Result<FeeCrankOutcome, ProgramError> {
        let snap = ring.record_observation(
            spot_price_x64,
            floor_price_x64,
            fee_volume_delta,
            now_ts,
            now_slot,
        )?;
        self.apply_twap_snapshot(&snap)
    }
}
