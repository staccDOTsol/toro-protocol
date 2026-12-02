//! Exact PR #1508 (`solana-program/token-2022#1508` @ `3ef56faf`) `SlotReferenceFee`
//! dual quadratic repetition ratchet (`max(fast, slow)`) + quieter-side actor rule
//! (`min(src_ordinal, dst_ordinal)`) + anti-dust gating (`min_reference_amount`).
//!
//! Works natively inside `toro-protocol` entrypoints TODAY (keeping launched/wrapped
//! Token-2022 mints 100% Raydium/Orca compatible without `TransferHook`!) while also
//! providing forward-compatible `StakeMeta` parsing for upstream PR #1508 settlement.

use bytemuck::{Pod, Zeroable};
use solana_program_error::ProgramError;

use crate::fee_lever::AggroPreset;

pub const MAX_FEE_BASIS_POINTS: u16 = 10_000;
/// Fast ratchet ONLY bites an actor already on its 3rd own reference in the slot
/// (a casual human making 1 swap = 2 transfers in a busy slot pays 0 fast fee!).
pub const FAST_OWN_MIN: u64 = 3;
/// Default weekly slow window (~1 week of 400ms slots).
pub const DEFAULT_SLOW_WINDOW_SLOTS: u64 = 1_512_000;
pub const DEFAULT_SLOW_FREE_REFERENCES: u16 = 16;

/// Exact PR #1508 quadratic schedule: `floor * n^2` bp after `free` references, capped.
#[inline]
pub fn schedule_bps(floor: u16, cap: u16, free: u16, n: u64) -> u16 {
    if n <= u64::from(free) {
        return 0;
    }
    let raw = u128::from(floor)
        .saturating_mul(u128::from(n))
        .saturating_mul(u128::from(n));
    let hard_cap = core::cmp::min(u128::from(cap), u128::from(MAX_FEE_BASIS_POINTS));
    core::cmp::min(raw, hard_cap) as u16
}

/// Exact PR #1508 ceiling fee calculation: `ceil(pre_fee_amount * basis_points / 10_000)`.
#[inline]
pub fn calculate_fee_at(pre_fee_amount: u64, basis_points: u16) -> Option<u64> {
    if basis_points == 0 || pre_fee_amount == 0 {
        return Some(0);
    }
    if basis_points > MAX_FEE_BASIS_POINTS {
        return None;
    }
    let numerator = u128::from(pre_fee_amount).checked_mul(u128::from(basis_points))?;
    let fee = numerator.checked_add(9_999)?.checked_div(10_000)?;
    u64::try_from(fee).ok()
}

/// Global / per-scope `SlotReferenceFee` Pod state (56 bytes, 8-byte aligned, 0 padding).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct SlotReferenceFeeConfig {
    pub slow_window_slots: u64,
    pub min_reference_amount: u64,
    pub slot: u64,
    pub count: u64,
    pub total_fee_collected: u64,
    pub floor_basis_points: u16,
    pub cap_basis_points: u16,
    pub free_references: u16,
    pub slow_floor_basis_points: u16,
    pub slow_cap_basis_points: u16,
    pub slow_free_references: u16,
    pub enabled: u8,
    pub _pad: [u8; 3],
}

impl SlotReferenceFeeConfig {
    /// Sane protocol default (`AggroPreset::MostAggro` for `toroSOL` itself per Board #722).
    pub const fn default_protocol() -> Self {
        Self::from_preset(AggroPreset::MostAggro)
    }

    /// 3-tier `AggroPreset` PR #1508 ratchet configuration (Board #722):
    /// - `Chill`: slow 1 bp / fast 2 bp
    /// - `Balanced`: slow 2 bp / fast 5 bp
    /// - `MostAggro`: slow 5 bp / fast 15 bp (default for `toroSOL`!)
    pub const fn from_preset(preset: AggroPreset) -> Self {
        let (fast_floor, fast_cap, slow_floor, slow_cap) = match preset {
            AggroPreset::Chill => (2, 500, 1, 200),
            AggroPreset::Balanced => (5, 1_000, 2, 500),
            AggroPreset::MostAggro => (15, 2_500, 5, 1_000),
        };
        Self {
            slow_window_slots: DEFAULT_SLOW_WINDOW_SLOTS,
            min_reference_amount: 1_000,
            slot: 0,
            count: 0,
            total_fee_collected: 0,
            floor_basis_points: fast_floor,
            cap_basis_points: fast_cap,
            free_references: 2,
            slow_floor_basis_points: slow_floor,
            slow_cap_basis_points: slow_cap,
            slow_free_references: DEFAULT_SLOW_FREE_REFERENCES,
            enabled: 1,
            _pad: [0u8; 3],
        }
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled != 0
    }

    /// Exact PR #1508 parameter validation: `cap <= 10_000 && floor <= cap` for both schedules.
    #[inline]
    pub fn validate(&self) -> Result<(), ProgramError> {
        if self.cap_basis_points > MAX_FEE_BASIS_POINTS
            || self.floor_basis_points > self.cap_basis_points
            || self.slow_cap_basis_points > MAX_FEE_BASIS_POINTS
            || self.slow_floor_basis_points > self.slow_cap_basis_points
        {
            return Err(ProgramError::InvalidArgument);
        }
        Ok(())
    }

    /// Records a global reference in `current_slot` and returns the 1-based ordinal `n`.
    #[inline]
    pub fn reference(&mut self, current_slot: u64) -> u64 {
        if self.slot != current_slot {
            self.slot = current_slot;
            self.count = 1;
        } else {
            self.count = self.count.saturating_add(1);
        }
        self.count
    }

    #[inline]
    pub fn fee_basis_points(&self, n: u64) -> u16 {
        schedule_bps(
            self.floor_basis_points,
            self.cap_basis_points,
            self.free_references,
            n,
        )
    }

    #[inline]
    pub fn slow_fee_basis_points(&self, m: u64) -> u16 {
        schedule_bps(
            self.slow_floor_basis_points,
            self.slow_cap_basis_points,
            self.slow_free_references,
            m,
        )
    }

    #[inline]
    pub fn window_for_slot(&self, current_slot: u64) -> u64 {
        current_slot / self.slow_window_slots.max(1)
    }
}

/// Per-actor counter matching PR #1508 `SlotReferenceFeeAmount` (40 bytes, 8-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct ActorRefState {
    pub withheld_amount: u64,
    pub window: u64,
    pub window_count: u64,
    pub slot: u64,
    pub slot_count: u64,
}

impl ActorRefState {
    /// Increments and returns the actor's 1-based ordinal in `current_slot`.
    #[inline]
    pub fn reference_in_slot(&mut self, current_slot: u64) -> u64 {
        if self.slot != current_slot {
            self.slot = current_slot;
            self.slot_count = 1;
        } else {
            self.slot_count = self.slot_count.saturating_add(1);
        }
        self.slot_count
    }

    /// Increments and returns the actor's 1-based ordinal in `window`.
    #[inline]
    pub fn reference_in_window(&mut self, window: u64) -> u64 {
        if self.window != window {
            self.window = window;
            self.window_count = 1;
        } else {
            self.window_count = self.window_count.saturating_add(1);
        }
        self.window_count
    }

    /// Read-only peek of what the actor's next ordinal in `window` WOULD be,
    /// without mutating state (anti-dust-griefing rule for destination accounts!).
    #[inline]
    pub fn next_in_window(&self, window: u64) -> u64 {
        if self.window != window {
            1
        } else {
            self.window_count.saturating_add(1)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotRefFeeQuote {
    pub counts_globally: bool,
    pub global_n: u64,
    pub own_slot_ordinal: u64,
    pub window_m: u64,
    pub fast_bps: u16,
    pub slow_bps: u16,
    pub effective_bps: u16,
    pub fee_amount: u64,
}

/// Evaluates and records a transfer/action under exact PR #1508 dual-ratchet rules:
/// - `pre_fee_amount >= min_reference_amount`: advances global slot counter, both sides'
///   slot & window counters, prices quieter side `min(src, dst)`.
/// - `pre_fee_amount < min_reference_amount` (dust): does NOT advance global counter and
///   does NOT mutate `dest` (prevents dust-griefing a victim's ordinal!); sender still
///   advances its own slow window counter.
/// - Fast ratchet ONLY fires when `own >= FAST_OWN_MIN (3)`.
/// - Effective fee = `ceil(pre_fee_amount * max(fast_bps, slow_bps) / 10_000)`.
pub fn evaluate_and_record(
    config: &mut SlotReferenceFeeConfig,
    source: &mut ActorRefState,
    dest: &mut ActorRefState,
    pre_fee_amount: u64,
    current_slot: u64,
) -> Result<SlotRefFeeQuote, ProgramError> {
    if !config.is_enabled() || pre_fee_amount == 0 {
        return Ok(SlotRefFeeQuote::default());
    }
    config.validate()?;
    let window = config.window_for_slot(current_slot);

    let (counts_globally, n, own, m) = if pre_fee_amount >= config.min_reference_amount {
        let global_n = config.reference(current_slot);
        let src_slot = source.reference_in_slot(current_slot);
        let dst_slot = dest.reference_in_slot(current_slot);
        let src_win = source.reference_in_window(window);
        let dst_win = dest.reference_in_window(window);
        (
            true,
            global_n,
            core::cmp::min(src_slot, dst_slot),
            core::cmp::min(src_win, dst_win),
        )
    } else {
        let src_win = source.reference_in_window(window);
        let dst_win_peek = dest.next_in_window(window);
        (false, 0, 0, core::cmp::min(src_win, dst_win_peek))
    };

    let fast_bps = if own >= FAST_OWN_MIN {
        config.fee_basis_points(n)
    } else {
        0
    };
    let slow_bps = config.slow_fee_basis_points(m);
    let effective_bps = core::cmp::max(fast_bps, slow_bps);
    let fee_amount = calculate_fee_at(pre_fee_amount, effective_bps)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    config.total_fee_collected = config.total_fee_collected.saturating_add(fee_amount);
    source.withheld_amount = source.withheld_amount.saturating_add(fee_amount);

    Ok(SlotRefFeeQuote {
        counts_globally,
        global_n: n,
        own_slot_ordinal: own,
        window_m: m,
        fast_bps,
        slow_bps,
        effective_bps,
        fee_amount,
    })
}

/// Single-actor convenience helper when interacting with a protocol pool/vault whose
/// side is always busier (or untracked): advances global counter & actor's own counters
/// on `>= min_reference_amount` (dust never bumps global counter).
pub fn evaluate_single_actor(
    config: &mut SlotReferenceFeeConfig,
    actor: &mut ActorRefState,
    pre_fee_amount: u64,
    current_slot: u64,
) -> Result<SlotRefFeeQuote, ProgramError> {
    if !config.is_enabled() || pre_fee_amount == 0 {
        return Ok(SlotRefFeeQuote::default());
    }
    config.validate()?;
    let window = config.window_for_slot(current_slot);

    let (counts_globally, n, own, m) = if pre_fee_amount >= config.min_reference_amount {
        let global_n = config.reference(current_slot);
        let own_slot = actor.reference_in_slot(current_slot);
        let own_win = actor.reference_in_window(window);
        (true, global_n, own_slot, own_win)
    } else {
        let own_win = actor.reference_in_window(window);
        (false, 0, 0, own_win)
    };

    let fast_bps = if own >= FAST_OWN_MIN {
        config.fee_basis_points(n)
    } else {
        0
    };
    let slow_bps = config.slow_fee_basis_points(m);
    let effective_bps = core::cmp::max(fast_bps, slow_bps);
    let fee_amount = calculate_fee_at(pre_fee_amount, effective_bps)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    config.total_fee_collected = config.total_fee_collected.saturating_add(fee_amount);
    actor.withheld_amount = actor.withheld_amount.saturating_add(fee_amount);

    Ok(SlotRefFeeQuote {
        counts_globally,
        global_n: n,
        own_slot_ordinal: own,
        window_m: m,
        fast_bps,
        slow_bps,
        effective_bps,
        fee_amount,
    })
}

/// Parsed Solana native `StakeStateV2` header metadata for upstream PR #1508
/// stake-destination verification (`tag 1 = Initialized` or `tag 2 = Stake`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StakeMetaInfo {
    pub state_tag: u32,
    pub rent_exempt_reserve: u64,
    pub staker: [u8; 32],
    pub withdrawer: [u8; 32],
    pub lockup_unix_timestamp: i64,
    pub lockup_epoch: u64,
    pub custodian: [u8; 32],
}

impl StakeMetaInfo {
    pub const MIN_LEN: usize = 124;

    pub fn parse(data: &[u8]) -> Result<Self, ProgramError> {
        if data.len() < Self::MIN_LEN {
            return Err(ProgramError::InvalidAccountData);
        }
        let state_tag = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        if state_tag != 1 && state_tag != 2 {
            return Err(ProgramError::InvalidAccountData);
        }
        let rent_exempt_reserve = u64::from_le_bytes(data[4..12].try_into().unwrap());
        let staker: [u8; 32] = data[12..44].try_into().unwrap();
        let withdrawer: [u8; 32] = data[44..76].try_into().unwrap();
        let lockup_unix_timestamp = i64::from_le_bytes(data[76..84].try_into().unwrap());
        let lockup_epoch = u64::from_le_bytes(data[84..92].try_into().unwrap());
        let custodian: [u8; 32] = data[92..124].try_into().unwrap();
        Ok(Self {
            state_tag,
            rent_exempt_reserve,
            staker,
            withdrawer,
            lockup_unix_timestamp,
            lockup_epoch,
            custodian,
        })
    }
}
