//! `eat.ag`-inspired 0-custody PDA-owned liquidity manager enforcing mandatory
//! `Asset / toroSOL` Orca Whirlpool pairing, permissionless `60/40` (`60% BURN`
//! vs `40% ADD LIQ`) + `burnt-toroSOL` sink crank, autonomous floor-anchored
//! `manage_liq` range recentering & adaptive `FeeLever` TWAP crank, and native
//! PR #1508 `SlotReferenceFee` quadratic repetition ratchet.
//!
//! Owned by `@liq-manager-dev`.
//!
//! Discriminator block (Board #719 + #730 + #760/#761/#763 + #924 v2.1): `20..=31`
//! - `20`: `bootstrap_mandatory_torosol_pool`
//! - `21`: `crank_60_40` (permissionless `60% BURN` / `40% ADD LIQ` + `burnt-toroSOL` sink + `sync_surplus`)
//! - `22`: `rebalance_range` (in-place `reposition_liquidity_v2`, 0% T22 churn, TWAP flash-loan guard)
//! - `23`: `recenter_to_floor` (atomic decrease + collect + close + open + increase, TWAP flash-loan guard)
//! - `24`: `crank_adaptive_fee` (permissionless `AutoTwap` / `Hybrid` fee & split crank + fee-surplus bounty)
//! - `25`: `creator_tune_pair_levers` (bounded anti-honeypot creator tuning; 0 custody)
//! - `26`: `renounce_pair_creator` (irreversible `creator = Address::default()`)
//! - `27`: `swap_managed_pair` (permissionless Whirlpool swap w/ PR #1508 quadratic ratchet)
//! - `28`: `flush_protocol_sink` (permissionless `pending_protocol_sink_asset` -> `burnt-toroSOL`)
//! - `29`: `rebalance_inventory` (permissionless 0-custody StakePool LST & WrappedAsset inventory rebalance)
//! - `30`: `handle_graph` (permissionless conditional `50/50` Width-vs-Depth graph expansion:
//!         Tier 0 ecosystem member preferred -> Tier 1 `$263K+` `12Nqk2jy` empire -> Tier 2 Pyth `PriceUpdateV2`)
//! - `31`: `collect_graph_edge_fees` (permissionless Width-edge LP fee collection into `60/40` flywheel)

extern crate alloc;

use alloc::vec::Vec;
use anchor_lang::prelude::*;
use bytemuck::{Pod, Zeroable};
use pinocchio::{
    cpi::{invoke_signed_unchecked, CpiAccount, Seed, Signer as PSigner},
    instruction::{InstructionAccount, InstructionView},
    AccountView,
};
use toro_common::{
    bps_mul_floor, is_pinned_stake_pool_program, ATA_PROGRAM_ID, BPS_DENOM,
    DEFAULT_BURN_SHARE_BPS, MEMO_PROGRAM_ID, ORCA_WHIRLPOOL_PROGRAM_ID, STAKE_PROGRAM_ID,
    TOKEN_2022_PROGRAM_ID, TOKEN_PROGRAM_ID, TOROSOL_MINT, TOROSOL_STAKE_POOL, WSOL_MINT,
};

use crate::{
    fee_levers::{FeeLeverMode, MIN_OBSERVATION_SPACING_SECS, TWAP_RING_LEN},
    slot_ref_fee::{schedule_bps, FAST_OWN_MIN, MAX_FEE_BASIS_POINTS},
    state::{
        ProtocolConfig, ToroError, ToroSolBurnedToSink, ACTOR_REF_SEED, MANAGED_PAIR_SEED,
        PROTOCOL_CONFIG_SEED, SINK_SOURCE_LIQ_MANAGER,
    },
};

// =============================================================================
// Constants & Hard Anti-Honeypot / 0-Custody Bounds
// =============================================================================

/// PDA seed for per-pair native SOL bridge (`WithdrawSol -> DepositSol(toroSOL)`).
pub const SOL_BRIDGE_SEED: &[u8] = b"pair-sol-bridge";

/// Canonical Orca Whirlpool Position NFT Metadata update authority (Token-2022).
pub const ORCA_NFT_UPDATE_AUTH: Address =
    anchor_lang::address!("3axbTs2z5GBy6usVbNVoqEgZMng3vZvMnAoX29BFfwhr");

/// Sysvar addresses for raw StakePool / Whirlpool CPIs.
pub const SYSVAR_CLOCK_ID: Address =
    anchor_lang::address!("SysvarC1ock11111111111111111111111111111111");
pub const SYSVAR_RENT_ID: Address =
    anchor_lang::address!("SysvarRent111111111111111111111111111111111");
pub const SYSVAR_STAKE_HISTORY_ID: Address =
    anchor_lang::address!("SysvarStakeHistory1111111111111111111111111");
pub const SYSTEM_PROGRAM_ID: Address =
    anchor_lang::address!("11111111111111111111111111111111");

/// Hard anti-honeypot cap on creator harvest share (20.00% = 2_000 bps, fees ONLY).
pub const MAX_CREATOR_HARVEST_BPS: u16 = 2_000;
/// Hard cap on permissionless cranker tip (2.50% = 250 bps per Board #730, fees ONLY!).
pub const MAX_CRANK_TIP_BPS: u16 = 250;
/// Hard cap on combined pre-split deductions (`protocol + tip + creator <= 50%`).
pub const MAX_PRE_SPLIT_BPS: u16 = 5_000;
/// Hard 0-custody bounds on burn share of post-waterfall remainder (`40%..=90%`, default `60%`).
pub const MIN_BURN_SHARE_BPS: u16 = 4_000;
pub const MAX_BURN_SHARE_BPS: u16 = 9_000;
/// Orca Whirlpool hard fee_rate cap: 60_000 hundredths of a bp = 600 bps (6.00%).
pub const MAX_WHIRLPOOL_FEE_BPS: u16 = 600;
pub const MAX_WHIRLPOOL_FEE_RATE: u16 = 60_000;
/// Hard cap on PR #1508 SlotReferenceFee ratchet (100% = 10_000 bps).
pub const MAX_SLOT_REF_CAP_BPS: u16 = MAX_FEE_BASIS_POINTS;
/// Default minimum cooldown between permissionless rebalances (anti-JIT sandwich).
pub const DEFAULT_MIN_REBALANCE_SLOTS: u64 = 10;
/// Default minimum timestamp cooldown between permissionless rebalances (seconds).
pub const DEFAULT_MIN_CRANK_COOLDOWN_SECS: i64 = 15;
/// Default maximum spot-vs-TWAP divergence (2.00% = 200 bps) allowed during permissionless `manage_liq`
/// (anti-flash-loan / anti-sandwich guard per Board #730 & `ngu-crank`).
pub const DEFAULT_MAX_SPOT_TWAP_DEV_BPS: u16 = 200;
/// Default inventory imbalance threshold (15% = 1500 bps) for permissionless `rebalance_inventory`.
pub const DEFAULT_INVENTORY_IMBALANCE_BPS: u16 = 1_500;
/// Share of harvested fee surplus reserved for permissionless `crank_adaptive_fee` / `manage_liq` bounties (max 50 bps = 0.5%).
pub const KEEPER_BOUNTY_RESERVE_BPS: u16 = 50;

/// Pair flags bitmask.
pub const PAIR_FLAG_FLOOR_HARD_BOUND: u32 = 1 << 0;
pub const PAIR_FLAG_HAS_FEE_AUTHORITY: u32 = 1 << 1;
pub const PAIR_FLAG_TRANSFER_HOOK_ENABLED: u32 = 1 << 2;
pub const PAIR_FLAG_ENABLE_GRAPH_EXPAND: u32 = 1 << 3;
pub const PAIR_FLAG_DISABLE_GRAPH_EXPAND: u32 = 1 << 4;

/// Board #760 / #761 / #763 `handle_graph` 3-Tier Edge Selection & Pyth Pull Oracle Constants.
/// Tier 0: Any `toro-protocol` member (`LaunchedLst` / `WrapVault` / `ManagedPair` / `toroSOL`).
pub const EDGE_TIER_MEMBER: u8 = 0;
/// Tier 1: Stacc's sunk-cost `$263K+` `12Nqk2jy` `proto25` Orca WhirlpoolsConfig empire (`384` configs).
pub const EDGE_TIER_EMPIRE_263K: u8 = 1;
/// Tier 2: Any token with a live, fresh Pyth `PriceUpdateV2` oracle on canonical Orca mainnet config.
pub const EDGE_TIER_PYTH_VERIFIED: u8 = 2;

pub const GRAPH_MODE_DEPTH: u8 = 0;
pub const GRAPH_MODE_WIDTH_EXPAND: u8 = 1;
pub const MEMBER_PRIORITY_BOUNTY_BONUS_BPS: u16 = 50;
pub const DEFAULT_MIN_EXPAND_SURPLUS: u64 = 100_000;
pub const DEFAULT_MAX_ORACLE_AGE_SECS: i64 = 120;
pub const PYTH_MAX_CONF_BPS: u128 = 500; // <= 5.00% confidence band cap
/// Minimum active Whirlpool liquidity required for `handle_graph` Width expansion (v2.3 anti-dust-pool guard).
pub const MIN_GRAPH_WIDTH_LIQUIDITY: u128 = 1_000_000;

/// Canonical mainnet quote mints accepted for Tier 1 Empire & Tier 2 Pyth-verified Width edges (v2.3).
pub const USDC_MINT: Address =
    anchor_lang::address!("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v");
pub const USDT_MINT: Address =
    anchor_lang::address!("Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB");
pub const PYUSD_MINT: Address =
    anchor_lang::address!("2b1kV6DkPAnxd5ixfnxCpjxmKwqjjaYmCZfHsFu24GXo");
pub const USDG_MINT: Address =
    anchor_lang::address!("2u1tszSeqZ3qBWF3uNGPFc8TzMk2tdiwknnRMWGWjGWH");
pub const USDS_MINT: Address =
    anchor_lang::address!("USDSwr9ApdHk5bvJKMjzff41FfuX8bSxdKcR81vTwcA");

/// Verified canonical Pyth Pull Oracle feed IDs for Tier 2 `PriceUpdateV2` binding (v2.3).
pub const PYTH_FEED_SOL_USD: [u8; 32] = [
    0xef, 0x0d, 0x8b, 0x6f, 0xda, 0x2c, 0xeb, 0xa4, 0x1d, 0xa1, 0x5d, 0x40, 0x95, 0xd1, 0xda, 0x39,
    0x2a, 0x0d, 0x2f, 0x8e, 0xd0, 0xc6, 0xc7, 0xbc, 0x0f, 0x4c, 0xfa, 0xc8, 0xc2, 0x80, 0xb5, 0x6d,
];
pub const PYTH_FEED_USDC_USD: [u8; 32] = [
    0xea, 0xa0, 0x20, 0xc6, 0x1c, 0xc4, 0x79, 0x71, 0x28, 0x13, 0x46, 0x1c, 0xe1, 0x53, 0x89, 0x4a,
    0x96, 0xa6, 0xc0, 0x0b, 0x21, 0xed, 0x0c, 0xfc, 0x27, 0x98, 0xd1, 0xf9, 0xa9, 0xe9, 0xc9, 0x4a,
];
pub const PYTH_FEED_USDT_USD: [u8; 32] = [
    0x2b, 0x89, 0xb9, 0xdc, 0x8f, 0xdf, 0x9f, 0x34, 0x70, 0x9a, 0x5b, 0x10, 0x6b, 0x47, 0x2f, 0x0f,
    0x39, 0xbb, 0x6c, 0xa9, 0xce, 0x04, 0xb0, 0xfd, 0x7f, 0x2e, 0x97, 0x16, 0x88, 0xe2, 0xe5, 0x3b,
];

/// Active `12Nqk2jy` Orca WhirlpoolsConfig authority across all 384 `proto25` configs.
pub const EMPIRE_CONFIG_AUTHORITY_12NQ: Address =
    anchor_lang::address!("12Nqk2jyA3XNe3rPxAaLFixytmohnMrBfCsdwrCfWNm2");
/// Default flagship `12Nqk2jy` `proto25` Orca WhirlpoolsConfig (`25%` protocol rake).
pub const EMPIRE_DEFAULT_ORCA_CONFIG: Address =
    anchor_lang::address!("2JFwRaPCGHEaMKBqHWzAx4bZS8ZRQ9GohUzG3fKYB52Z");
/// Canonical Orca mainnet WhirlpoolsConfig (for Tier 2 Pyth-verified fallback edges).
pub const ORCA_MAINNET_WHIRLPOOLS_CONFIG: Address =
    anchor_lang::address!("2LecshUwdy9xi7meFgHtFJQNSKk4KdTrcpvaB56dP2NQ");
/// Canonical Solana Pyth Receiver program (`PriceUpdateV2`).
pub const PYTH_RECEIVER_PROGRAM_ID: Address =
    anchor_lang::address!("rec5EKMGg6MxZYaMdyBfgwp4d5rB9T1VQH5pJv5LtFJ");
/// Verified Anchor discriminator for Pyth `PriceUpdateV2`.
pub const PYTH_PRICE_UPDATE_V2_DISC: [u8; 8] = [34, 241, 35, 99, 157, 126, 244, 205];

/// Orca Whirlpool V2 constants & verified 8-byte Anchor discriminators.
pub const WHIRLPOOL_ACCOUNT_SIZE: usize = 653;
pub const POSITION_ACCOUNT_SIZE: usize = 216;
pub const TICK_ARRAY_SIZE: i32 = 88;
pub const MIN_TICK_INDEX: i32 = -443_636;
pub const MAX_TICK_INDEX: i32 = 443_636;
pub const MIN_SQRT_PRICE_X64: u128 = 4_295_048_016;
pub const MAX_SQRT_PRICE_X64: u128 = 79_226_673_515_401_279_992_447_579_061;
pub const Q64: u128 = 1u128 << 64;

pub const WHIRLPOOL_DISC: [u8; 8] = [63, 149, 209, 12, 225, 128, 99, 9];
pub const POSITION_DISC: [u8; 8] = [170, 188, 143, 228, 122, 64, 247, 208];
pub const WHIRLPOOLS_CONFIG_DISC: [u8; 8] = [157, 20, 49, 224, 217, 87, 193, 254];

pub const IX_INITIALIZE_POOL_V2: [u8; 8] = [207, 45, 87, 242, 27, 63, 204, 67];
pub const IX_INITIALIZE_DYNAMIC_TICK_ARRAY: [u8; 8] = [41, 33, 165, 200, 120, 231, 142, 50];
pub const IX_OPEN_POSITION_WITH_TOKEN_EXTENSIONS: [u8; 8] = [212, 47, 95, 92, 114, 102, 131, 250];
pub const IX_CLOSE_POSITION_WITH_TOKEN_EXTENSIONS: [u8; 8] = [1, 182, 135, 59, 155, 25, 99, 223];
pub const IX_INCREASE_LIQUIDITY_V2: [u8; 8] = [133, 29, 89, 223, 69, 238, 176, 10];
pub const IX_DECREASE_LIQUIDITY_V2: [u8; 8] = [58, 127, 188, 62, 79, 82, 196, 96];
pub const IX_REPOSITION_LIQUIDITY_V2: [u8; 8] = [191, 169, 224, 11, 131, 19, 158, 253];
pub const IX_UPDATE_FEES_AND_REWARDS: [u8; 8] = [154, 230, 250, 13, 236, 209, 75, 223];
pub const IX_COLLECT_FEES_V2: [u8; 8] = [207, 117, 95, 191, 229, 180, 226, 15];
pub const IX_SET_FEE_RATE: [u8; 8] = [53, 243, 137, 65, 8, 140, 158, 6];
pub const IX_SWAP_V2: [u8; 8] = [43, 4, 237, 11, 26, 201, 30, 98];

/// Orca Whirlpool `AccountsType` discriminants for `RemainingAccountsInfo`.
pub const ORCA_ACCOUNTS_TYPE_TRANSFER_HOOK_A: u8 = 0;
pub const ORCA_ACCOUNTS_TYPE_TRANSFER_HOOK_B: u8 = 1;

// =============================================================================
// Pod State & Parameter Enums / Structs
// =============================================================================

/// Backing asset class for a mandatory `Asset / toroSOL` managed pair.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairKind {
    /// Launched SPL/Sanctum StakePool Token-2022 transfer-fee LST (`toro-launchpad`).
    StakePoolLst = 0,
    /// Wrapped SPL / Token-2022 appreciating-floor asset (`toro-wrap` PR #694).
    WrappedAsset = 1,
}

impl PairKind {
    #[inline]
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(Self::StakePoolLst),
            1 => Ok(Self::WrappedAsset),
            _ => Err(ToroError::InvalidBps.into()),
        }
    }
}

/// 3-tier `AggroPreset` UX (Board #722) for `AutoTwap` / `Hybrid` LP & PR #1508 levers.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairAggroPreset {
    /// LP `15..60 bps` (flash `2 bp`), `max_step = 15 bps`, `twap_window = 900s`, PR #1508 slow `1` / fast `2`.
    Chill = 0,
    /// LP `25..120 bps` (flash `2 bp`), `max_step = 35 bps`, `twap_window = 300s`, PR #1508 slow `2` / fast `5`.
    Balanced = 1,
    /// DEFAULT FOR `toroSOL`: LP `30..250 bps` (flash `2 bp`), `max_step = 75 bps`, `twap_window = 120s`, PR #1508 slow `5` / fast `15`.
    MostAggro = 2,
}

impl PairAggroPreset {
    #[inline]
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(Self::Chill),
            1 => Ok(Self::Balanced),
            2 => Ok(Self::MostAggro),
            _ => Err(ToroError::InvalidBps.into()),
        }
    }
}

/// Helper for 8-byte aligned Pod storage of `u128`.
#[inline(always)]
pub const fn u128_to_limbs(v: u128) -> [u64; 2] {
    [v as u64, (v >> 64) as u64]
}

#[inline(always)]
pub const fn u128_from_limbs(limbs: [u64; 2]) -> u128 {
    (limbs[0] as u128) | ((limbs[1] as u128) << 64)
}

/// Single observation slot in the 16-slot zero-copy TWAP ring buffer (64 bytes, align 8).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct PairTwapObservation {
    pub timestamp: i64,
    pub slot: u64,
    pub cum_price_x64: [u64; 2],
    pub cum_abs_delta_bps: [u64; 2],
    pub cum_fee_volume: [u64; 2],
}

/// Fixed-size zero-copy 16-slot time-weighted observation ring buffer (1,064 bytes, align 8).
/// Enforces minimum observation spacing (`>= 15s`) and same-slot no-op against manipulation.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct PairTwapRing {
    pub obs: [PairTwapObservation; TWAP_RING_LEN],
    pub last_price_x64: [u64; 2],
    pub last_timestamp: i64,
    pub last_slot: u64,
    pub head: u8,
    pub count: u8,
    /// Lag-integrated prior realized volatility/divergence (bps, 2B-aligned @ off 1058, 0 B drift!).
    pub last_eff_vol_bps: u16,
    pub _pad: [u8; 4],
}

const _: () = assert!(core::mem::size_of::<PairTwapRing>() == 1_064);
const _: () = assert!(core::mem::offset_of!(PairTwapRing, last_eff_vol_bps) == 1_058);

impl Default for PairTwapRing {
    fn default() -> Self {
        Self::zeroed()
    }
}

impl PairTwapRing {
    pub fn init(&mut self, timestamp: i64, slot: u64, initial_price_x64: u128) {
        *self = Self::zeroed();
        self.obs[0] = PairTwapObservation {
            timestamp,
            slot,
            cum_price_x64: [0, 0],
            cum_abs_delta_bps: [0, 0],
            cum_fee_volume: [0, 0],
        };
        self.last_price_x64 = u128_to_limbs(initial_price_x64);
        self.last_timestamp = timestamp;
        self.last_slot = slot;
        self.head = 0;
        self.count = 1;
    }

    /// Records an observation if `slot > last_slot` and `timestamp - last_timestamp >= MIN_OBSERVATION_SPACING_SECS`.
    /// Returns `true` if a new ring slot was written, `false` if skipped (same-slot / too soon — anti-manipulation!).
    pub fn record(
        &mut self,
        timestamp: i64,
        slot: u64,
        price_x64: u128,
        divergence_bps: u64,
        fee_volume: u64,
    ) -> bool {
        if self.count == 0 {
            self.init(timestamp, slot, price_x64);
            return true;
        }
        // Strict same-slot no-op & monotonic timestamp + >= 15s spacing guard.
        if slot <= self.last_slot || timestamp <= self.last_timestamp {
            return false;
        }
        let dt = timestamp.saturating_sub(self.last_timestamp);
        if dt < i64::from(MIN_OBSERVATION_SPACING_SECS) {
            return false;
        }
        let dt_u128 = dt as u128;
        let prev = self.obs[self.head as usize];
        let prev_price = u128_from_limbs(self.last_price_x64);

        // Realized price movement in bps since previous observation + spot-vs-floor divergence.
        let move_bps = price_delta_bps(prev_price, price_x64);
        let eff_vol_bps = core::cmp::max(move_bps, u128::from(divergence_bps));

        // True Uniswap v2/v3 lag-integrated TWAP & volatility (`sum(prev_price * dt)` and
        // `sum(prev_vol * dt)`): both the price and volatility that held across
        // `[last_timestamp, timestamp]` were `prev_price` and `self.last_eff_vol_bps`, so a
        // single-slot flash swap after an idle gap CANNOT hijack either anchor (#999/#1144 R2)!
        let held_price = if prev_price > 0 { prev_price } else { price_x64 };
        let held_vol = u128::from(self.last_eff_vol_bps);
        let new_cum_price = u128_from_limbs(prev.cum_price_x64)
            .wrapping_add(held_price.saturating_mul(dt_u128));
        let new_cum_delta = u128_from_limbs(prev.cum_abs_delta_bps)
            .wrapping_add(held_vol.saturating_mul(dt_u128));
        let new_cum_vol = u128_from_limbs(prev.cum_fee_volume)
            .wrapping_add(u128::from(fee_volume));

        let next_head = ((self.head as usize) + 1) % TWAP_RING_LEN;
        self.obs[next_head] = PairTwapObservation {
            timestamp,
            slot,
            cum_price_x64: u128_to_limbs(new_cum_price),
            cum_abs_delta_bps: u128_to_limbs(new_cum_delta),
            cum_fee_volume: u128_to_limbs(new_cum_vol),
        };
        self.head = next_head as u8;
        if (self.count as usize) < TWAP_RING_LEN {
            self.count += 1;
        }
        self.last_price_x64 = u128_to_limbs(price_x64);
        self.last_timestamp = timestamp;
        self.last_slot = slot;
        self.last_eff_vol_bps = core::cmp::min(eff_vol_bps, BPS_DENOM) as u16;
        true
    }

    /// Computes time-weighted average realized volatility/divergence (bps) over `window_secs`.
    #[inline(never)]
    pub fn twap_vol_bps(&self, window_secs: i64) -> u64 {
        if self.count < 2 {
            return 0;
        }
        let latest = self.obs[self.head as usize];
        let target_ts = latest.timestamp.saturating_sub(window_secs.max(1));

        // Walk backward through valid entries to find the oldest slot at or just before target_ts.
        let mut chosen = latest;
        let valid = self.count as usize;
        for step in 1..valid {
            let idx = (self.head as usize + TWAP_RING_LEN - step) % TWAP_RING_LEN;
            let cand = self.obs[idx];
            if cand.timestamp >= latest.timestamp {
                continue;
            }
            chosen = cand;
            if cand.timestamp <= target_ts {
                break;
            }
        }
        let elapsed = latest.timestamp.saturating_sub(chosen.timestamp);
        if elapsed <= 0 {
            return 0;
        }
        let d_cum = u128_from_limbs(latest.cum_abs_delta_bps)
            .wrapping_sub(u128_from_limbs(chosen.cum_abs_delta_bps));
        let avg = d_cum / (elapsed as u128);
        core::cmp::min(avg, u128::from(u64::MAX)) as u64
    }

    /// Computes time-weighted average `sqrt_price_x64` over `window_secs` (anti-flash-loan anchor!).
    /// Returns `None` if fewer than 2 time-spaced observations exist.
    #[inline(never)]
    pub fn twap_price_x64(&self, window_secs: i64) -> Option<u128> {
        if self.count < 2 {
            return None;
        }
        let latest = self.obs[self.head as usize];
        let target_ts = latest.timestamp.saturating_sub(window_secs.max(1));

        let mut chosen = latest;
        let valid = self.count as usize;
        for step in 1..valid {
            let idx = (self.head as usize + TWAP_RING_LEN - step) % TWAP_RING_LEN;
            let cand = self.obs[idx];
            if cand.timestamp >= latest.timestamp {
                continue;
            }
            chosen = cand;
            if cand.timestamp <= target_ts {
                break;
            }
        }
        let elapsed = latest.timestamp.saturating_sub(chosen.timestamp);
        if elapsed <= 0 {
            return None;
        }
        let d_cum = u128_from_limbs(latest.cum_price_x64)
            .wrapping_sub(u128_from_limbs(chosen.cum_price_x64));
        let avg = d_cum / (elapsed as u128);
        if avg == 0 {
            None
        } else {
            Some(avg.clamp(MIN_SQRT_PRICE_X64, MAX_SQRT_PRICE_X64))
        }
    }

    /// Returns TWAP `sqrt_price_x64` over `window_secs` when `count >= 2`, falling back to
    /// the stored prior-slot observation `last_price_x64` when `count == 1` so even freshly
    /// bootstrapped pairs are shielded from single-slot flash-loan/sandwich attacks!
    #[inline(never)]
    pub fn reference_price_x64(&self, window_secs: i64) -> Option<u128> {
        if let Some(twap) = self.twap_price_x64(window_secs) {
            return Some(twap);
        }
        if self.count > 0 {
            let p = u128_from_limbs(self.last_price_x64);
            if p >= MIN_SQRT_PRICE_X64 && p <= MAX_SQRT_PRICE_X64 {
                return Some(p);
            }
        }
        None
    }
}

/// Lightweight Pod fee lever config (24 bytes, align 8) driven by `PairTwapRing`
/// (`CreatorSet` / `AutoTwap` / `Hybrid`) + `AggroPreset` (`Chill` / `Balanced` / `MostAggro`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct PairFeeLever {
    pub twap_window_secs: i64,
    pub current_bps: u16,
    pub min_bps: u16,
    pub max_bps: u16,
    pub max_step_bps: u16,
    pub target_vol_bps: u16,
    pub flash_detonate_bps: u16,
    pub flash_trigger_div_bps: u16,
    pub mode: u8,
    pub preset: u8,
}

impl PairFeeLever {
    /// Builds the Whirlpool LP fee lever from Board #722 `AggroPreset` + `FeeLeverMode`.
    pub fn lp_from_preset(preset: PairAggroPreset, mode: FeeLeverMode) -> Self {
        match preset {
            PairAggroPreset::Chill => Self {
                twap_window_secs: 900,
                current_bps: 25,
                min_bps: 15,
                max_bps: 60,
                max_step_bps: 15,
                target_vol_bps: 150,
                flash_detonate_bps: 2,
                flash_trigger_div_bps: 250,
                mode: mode as u8,
                preset: preset as u8,
            },
            PairAggroPreset::Balanced => Self {
                twap_window_secs: 300,
                current_bps: 50,
                min_bps: 25,
                max_bps: 120,
                max_step_bps: 35,
                target_vol_bps: 200,
                flash_detonate_bps: 2,
                flash_trigger_div_bps: 200,
                mode: mode as u8,
                preset: preset as u8,
            },
            PairAggroPreset::MostAggro => Self {
                twap_window_secs: 120,
                current_bps: 80,
                min_bps: 30,
                max_bps: 250,
                max_step_bps: 75,
                target_vol_bps: 250,
                flash_detonate_bps: 2,
                flash_trigger_div_bps: 150,
                mode: mode as u8,
                preset: preset as u8,
            },
        }
    }

    /// Builds the `60/40` burn-vs-add-liq split lever (default pinned `6000 bps` = 60% BURN / 40% ADD LIQ).
    pub fn burn_split_default(burn_bps: u16, preset: PairAggroPreset, mode: FeeLeverMode) -> Result<Self> {
        require!(
            (MIN_BURN_SHARE_BPS..=MAX_BURN_SHARE_BPS).contains(&burn_bps),
            ToroError::InvalidBps
        );
        let (window, step) = match preset {
            PairAggroPreset::Chill => (900, 100),
            PairAggroPreset::Balanced => (300, 250),
            PairAggroPreset::MostAggro => (120, 500),
        };
        Ok(Self {
            twap_window_secs: window,
            current_bps: burn_bps,
            min_bps: MIN_BURN_SHARE_BPS,
            max_bps: MAX_BURN_SHARE_BPS,
            max_step_bps: step,
            target_vol_bps: 200,
            flash_detonate_bps: 0, // unused on burn split
            flash_trigger_div_bps: 0,
            mode: mode as u8,
            preset: preset as u8,
        })
    }

    pub fn validate(&self, hard_min: u16, hard_max: u16) -> Result<()> {
        require!(self.mode <= FeeLeverMode::Hybrid as u8, ToroError::InvalidBps);
        require!(self.preset <= PairAggroPreset::MostAggro as u8, ToroError::InvalidBps);
        require!(self.min_bps >= hard_min && self.max_bps <= hard_max, ToroError::InvalidBps);
        require!(self.min_bps <= self.max_bps, ToroError::InvalidBps);
        // current_bps may sit at flash_detonate_bps (if enabled) or inside [min_bps, max_bps]
        let in_band = self.current_bps >= self.min_bps && self.current_bps <= self.max_bps;
        let is_flash = self.flash_detonate_bps > 0 && self.current_bps == self.flash_detonate_bps;
        require!(in_band || is_flash, ToroError::InvalidBps);
        if self.flash_detonate_bps > 0 {
            require!(self.flash_detonate_bps <= hard_max, ToroError::InvalidBps);
        }
        require!(
            self.twap_window_secs >= i64::from(MIN_OBSERVATION_SPACING_SECS),
            ToroError::InvalidBps
        );
        Ok(())
    }

    /// Permissionless AutoTwap / Hybrid evaluation over the 16-slot ring buffer.
    /// - If `flash_detonate_bps > 0` and live `spot_vs_floor_div_bps >= flash_trigger_div_bps`:
    ///   instantly flashes to `flash_detonate_bps` (e.g. `2 bp` arber detonator!) even same-slot.
    /// - If recovering from a flash (`current_bps < min_bps`) once dislocation clears:
    ///   instantly snaps back to `min_bps` (and steps smoothly if `allow_step`).
    /// - Smooth TWAP surge-up / decay-down inside `[min_bps, max_bps]` steps by `<= max_step_bps`
    ///   ONLY when `allow_step == true` (new slot + `>= 15s` spacing, preventing same-slot step bypass!).
    #[inline(never)]
    pub fn evaluate_twap_with_step_gate(
        &mut self,
        ring: &PairTwapRing,
        spot_vs_floor_div_bps: u64,
        allow_step: bool,
    ) -> u16 {
        if self.mode == FeeLeverMode::CreatorSet as u8 {
            return self.current_bps;
        }
        // Instant flash-detonation DOWN on stale spot-vs-floor dislocation (Board #705/#722/#999)
        if self.flash_detonate_bps > 0
            && self.flash_trigger_div_bps > 0
            && spot_vs_floor_div_bps >= u64::from(self.flash_trigger_div_bps)
        {
            self.current_bps = self.flash_detonate_bps;
            return self.current_bps;
        }
        // If recovering from a flash-detonation and no new TWAP obs was recorded yet, snap back to `min_bps`
        if !allow_step {
            if self.current_bps < self.min_bps {
                self.current_bps = self.min_bps;
            }
            return self.current_bps;
        }
        let twap_vol = ring.twap_vol_bps(self.twap_window_secs);
        let span = u64::from(self.max_bps.saturating_sub(self.min_bps));
        let target_vol = u64::from(self.target_vol_bps.max(1));
        let scaled = if twap_vol >= target_vol {
            span
        } else {
            (span.saturating_mul(twap_vol)) / target_vol
        };
        let desired = self.min_bps.saturating_add(scaled as u16).min(self.max_bps);

        // Smooth step clamped by `max_step_bps` (if recovering from flash detonate, jump at least to min_bps).
        let base = if self.current_bps < self.min_bps {
            self.min_bps
        } else {
            self.current_bps
        };
        let step = self.max_step_bps.max(1);
        let next = if desired > base {
            base.saturating_add(step).min(desired)
        } else {
            base.saturating_sub(step).max(desired)
        };
        self.current_bps = next.clamp(self.min_bps, self.max_bps);
        self.current_bps
    }

    pub fn evaluate_twap(&mut self, ring: &PairTwapRing, spot_vs_floor_div_bps: u64) -> u16 {
        self.evaluate_twap_with_step_gate(ring, spot_vs_floor_div_bps, true)
    }

    /// Bounded creator direct override (ONLY when mode is CreatorSet or Hybrid; clamped to anti-honeypot bounds).
    pub fn creator_override(
        &mut self,
        new_bps: u16,
        new_min_bps: Option<u16>,
        new_max_bps: Option<u16>,
        new_mode: Option<u8>,
        hard_min: u16,
        hard_max: u16,
    ) -> Result<()> {
        require!(self.mode != FeeLeverMode::AutoTwap as u8, ToroError::Unauthorized);
        if let Some(m) = new_mode {
            require!(m <= FeeLeverMode::Hybrid as u8, ToroError::InvalidBps);
            self.mode = m;
        }
        if let Some(lo) = new_min_bps {
            require!(lo >= hard_min && lo <= hard_max, ToroError::InvalidBps);
            self.min_bps = lo;
        }
        if let Some(hi) = new_max_bps {
            require!(hi >= self.min_bps && hi <= hard_max, ToroError::InvalidBps);
            self.max_bps = hi;
        }
        require!(
            new_bps >= self.min_bps && new_bps <= self.max_bps,
            ToroError::InvalidBps
        );
        self.current_bps = new_bps;
        self.validate(hard_min, hard_max)
    }

    /// Called on permanent creator renounce: Hybrid -> pure permissionless AutoTwap.
    pub fn on_creator_renounced(&mut self) {
        if self.mode == FeeLeverMode::Hybrid as u8 {
            self.mode = FeeLeverMode::AutoTwap as u8;
        }
    }
}

/// Native PR #1508 (`SlotReferenceFee`) dual quadratic ratchet config & global slot state (64 bytes, align 8).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct PairSlotRefConfig {
    pub slow_window_slots: u64,
    pub min_reference_amount: u64,
    pub slot: u64,
    pub count: u64,
    pub withheld_asset: u64,
    pub withheld_torosol: u64,
    pub floor_bps: u16,
    pub cap_bps: u16,
    pub free_references: u16,
    pub slow_floor_bps: u16,
    pub slow_cap_bps: u16,
    pub slow_free_references: u16,
    pub _pad: [u8; 4],
}

impl PairSlotRefConfig {
    /// Builds PR #1508 config from Board #722 `AggroPreset` (`Chill`: 1/2, `Balanced`: 2/5, `MostAggro`: 5/15).
    pub fn from_preset(preset: PairAggroPreset, min_reference_amount: u64) -> Self {
        let (slow_floor, fast_floor, cap) = match preset {
            PairAggroPreset::Chill => (1u16, 2u16, 2_500u16),
            PairAggroPreset::Balanced => (2u16, 5u16, 5_000u16),
            PairAggroPreset::MostAggro => (5u16, 15u16, 10_000u16),
        };
        Self {
            slow_window_slots: 1_512_000, // ~1 week @ 400ms slots
            min_reference_amount,
            slot: 0,
            count: 0,
            withheld_asset: 0,
            withheld_torosol: 0,
            floor_bps: fast_floor,
            cap_bps: cap,
            free_references: 1,
            slow_floor_bps: slow_floor,
            slow_cap_bps: cap,
            slow_free_references: 16,
            _pad: [0u8; 4],
        }
    }

    pub fn validate(&self) -> Result<()> {
        require!(
            self.cap_bps <= MAX_SLOT_REF_CAP_BPS && self.floor_bps <= self.cap_bps,
            ToroError::InvalidBps
        );
        require!(
            self.slow_cap_bps <= MAX_SLOT_REF_CAP_BPS && self.slow_floor_bps <= self.slow_cap_bps,
            ToroError::InvalidBps
        );
        Ok(())
    }

    #[inline]
    pub fn reference_global(&mut self, current_slot: u64) -> u64 {
        if self.slot != current_slot {
            self.slot = current_slot;
            self.count = 1;
        } else {
            self.count = self.count.saturating_add(1);
        }
        self.count
    }

    #[inline]
    pub fn fast_bps(&self, n: u64) -> u16 {
        schedule_bps(self.floor_bps, self.cap_bps, self.free_references, n)
    }

    #[inline]
    pub fn slow_bps(&self, m: u64) -> u16 {
        schedule_bps(self.slow_floor_bps, self.slow_cap_bps, self.slow_free_references, m)
    }

    /// Exact PR #1508 ceiling fee rounding (`ceil(pre_fee_amount * bps / 10_000)`).
    #[inline]
    pub fn calculate_fee_ceil(pre_fee_amount: u64, bps: u16) -> Result<u64> {
        if bps == 0 || pre_fee_amount == 0 {
            return Ok(0);
        }
        let num = u128::from(pre_fee_amount)
            .checked_mul(u128::from(bps))
            .ok_or(ToroError::MathOverflow)?;
        let fee = num
            .checked_add(BPS_DENOM - 1)
            .ok_or(ToroError::MathOverflow)?
            / BPS_DENOM;
        u64::try_from(fee).map_err(|_| ToroError::MathOverflow.into())
    }
}

/// Per-actor PR #1508 counter PDA (`seeds = [ACTOR_REF_SEED, managed_pair, actor]`, 120 bytes, align 8).
#[account]
pub struct PairActorRef {
    pub window: u64,
    pub window_count: u64,
    pub slot: u64,
    pub slot_count: u64,
    pub total_fees_paid_asset: u64,
    pub total_fees_paid_torosol: u64,
    pub managed_pair: Address,
    pub actor: Address,
    pub bump: u8,
    pub _pad: [u8; 7],
}

const _: () = assert!(core::mem::size_of::<PairActorRef>() % 8 == 0);

impl PairActorRef {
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

    #[inline]
    pub fn reference_in_window(&mut self, current_window: u64) -> u64 {
        if self.window != current_window {
            self.window = current_window;
            self.window_count = 1;
        } else {
            self.window_count = self.window_count.saturating_add(1);
        }
        self.window_count
    }

    #[inline]
    pub fn peek_next_in_window(&self, current_window: u64) -> u64 {
        if self.window != current_window {
            1
        } else {
            self.window_count.saturating_add(1)
        }
    }
}

/// Evaluates PR #1508 dual quadratic repetition fee with exact quieter-side rule (`min(src, dst)`)
/// and anti-dust gating (`< min_reference_amount` never bumps global slot or destination counters).
pub fn evaluate_slot_ref_fee(
    cfg: &mut PairSlotRefConfig,
    actor_slot: &mut u64,
    actor_slot_count: &mut u64,
    actor_window: &mut u64,
    actor_window_count: &mut u64,
    vault_slot: &mut u64,
    vault_slot_count: &mut u64,
    vault_window: &mut u64,
    vault_window_count: &mut u64,
    current_slot: u64,
    pre_fee_amount: u64,
) -> Result<(u16, u64)> {
    let win_len = cfg.slow_window_slots.max(1);
    let current_window = current_slot / win_len;

    let bump_counter = |stored_key: &mut u64, stored_cnt: &mut u64, key: u64| -> u64 {
        if *stored_key != key {
            *stored_key = key;
            *stored_cnt = 1;
        } else {
            *stored_cnt = stored_cnt.saturating_add(1);
        }
        *stored_cnt
    };

    let (n, own, m) = if pre_fee_amount >= cfg.min_reference_amount {
        let n = cfg.reference_global(current_slot);
        let a_slot = bump_counter(actor_slot, actor_slot_count, current_slot);
        let v_slot = bump_counter(vault_slot, vault_slot_count, current_slot);
        let a_win = bump_counter(actor_window, actor_window_count, current_window);
        let v_win = bump_counter(vault_window, vault_window_count, current_window);
        (n, core::cmp::min(a_slot, v_slot), core::cmp::min(a_win, v_win))
    } else {
        // Dust (< min_reference_amount): NEVER bumps global slot counter or counterparty (vault) counters!
        let a_win = bump_counter(actor_window, actor_window_count, current_window);
        let v_win_next = if *vault_window != current_window {
            1
        } else {
            vault_window_count.saturating_add(1)
        };
        (0u64, 0u64, core::cmp::min(a_win, v_win_next))
    };

    let fast = if own >= FAST_OWN_MIN {
        cfg.fast_bps(n)
    } else {
        0
    };
    let slow = cfg.slow_bps(m);
    let eff_bps = core::cmp::max(fast, slow);
    let fee = PairSlotRefConfig::calculate_fee_ceil(pre_fee_amount, eff_bps)?;
    Ok((eff_bps, fee))
}

/// Main 0-custody PDA owning the mandatory `Asset / toroSOL` Orca Whirlpool Position NFT,
/// vault ATAs, `60/40` accounting, 16-slot TWAP ring, `FeeLever`s, and PR #1508 ratchet.
///
/// Seeds: `[MANAGED_PAIR_SEED, asset_mint.as_ref()]`.
/// ZERO admin withdraw path exists anywhere in the program!
#[account]
pub struct ManagedPair {
    // --- 8-byte aligned sub-structs & counters ---
    pub twap_ring: PairTwapRing,
    pub whirlpool_fee_lever: PairFeeLever,
    pub burn_split_lever: PairFeeLever,
    pub slot_ref_config: PairSlotRefConfig,
    pub last_backing_ratio_x64: [u64; 2],
    pub min_rebalance_slots: u64,
    pub last_rebalance_slot: u64,
    pub rebalance_count: u64,
    pub crank_count: u64,
    pub total_asset_burned: u64,
    pub total_torosol_burned: u64,
    pub total_liq_added_asset: u64,
    pub total_liq_added_torosol: u64,
    pub pending_add_liq_asset: u64,
    pub pending_add_liq_torosol: u64,
    pub pending_protocol_sink_asset: u64,
    pub pending_slot_ref_asset: u64,
    pub pending_slot_ref_torosol: u64,
    pub total_creator_harvested_asset: u64,
    pub total_creator_harvested_torosol: u64,
    pub vault_slot_ref_slot: u64,
    pub vault_slot_ref_count: u64,
    pub vault_window: u64,
    pub vault_window_count: u64,
    /// Board #730 anti-grief / anti-flash-loan / permissionless keeper bounty state (5 * 8 = 40 bytes).
    pub min_harvest_threshold: u64,
    pub min_crank_cooldown_secs: i64,
    pub last_rebalance_ts: i64,
    pub keeper_bounty_pool_asset: u64,
    pub keeper_bounty_pool_torosol: u64,
    /// Board #760 50/50 Width-vs-Depth conditional graph-expansion ledger (3 * 8 = 24 bytes).
    pub depth_allocated_total: u64,
    pub width_allocated_total: u64,
    pub min_expand_surplus: u64,
    // --- 4-byte aligned fields (8 * 4 = 32 bytes) ---
    pub tick_lower: i32,
    pub tick_upper: i32,
    pub lower_width_ticks: i32,
    pub upper_width_ticks: i32,
    pub hysteresis_ticks: i32,
    pub last_floor_tick: i32,
    pub tick_spacing_i32: i32,
    pub flags: u32,
    // --- 2-byte aligned fields (8 * 2 = 16 bytes) ---
    pub tick_spacing: u16,
    pub creator_harvest_bps: u16,
    pub crank_tip_bps: u16,
    pub protocol_fee_bps_floor: u16,
    pub max_spot_twap_dev_bps: u16,
    pub inventory_imbalance_bps: u16,
    pub keeper_bounty_bps: u16,
    pub bridge_edges_count: u16,
    // --- 1-byte aligned addresses & flags (16 * 32 + 8 = 520 bytes) ---
    pub asset_mint: Address,
    pub torosol_mint: Address,
    pub backing_account: Address,
    pub backing_program: Address,
    pub whirlpool: Address,
    pub whirlpools_config: Address,
    pub token_vault_a: Address,
    pub token_vault_b: Address,
    pub position: Address,
    pub position_mint: Address,
    pub position_token_account: Address,
    pub pair_asset_ata: Address,
    pub pair_torosol_ata: Address,
    pub creator: Address,
    pub creator_fee_asset_ata: Address,
    pub creator_fee_torosol_ata: Address,
    pub pair_kind: u8,
    pub torosol_is_a: u8,
    pub asset_decimals: u8,
    pub bump: u8,
    pub sol_bridge_bump: u8,
    /// Conditional graph expansion flag (`1` by default for `MostAggro`; tunable before renounce).
    pub graph_expand_enabled: u8,
    pub _pad: [u8; 2],
}

const _: () = assert!(core::mem::size_of::<ManagedPair>() % 8 == 0);
const _: () = assert!(core::mem::size_of::<ManagedPair>() < 4_096);

impl ManagedPair {
    #[inline]
    pub fn is_torosol_a(&self) -> bool {
        self.torosol_is_a != 0
    }

    #[inline]
    pub fn is_floor_hard_bound(&self) -> bool {
        (self.flags & PAIR_FLAG_FLOOR_HARD_BOUND) != 0
    }

    #[inline]
    pub fn has_fee_authority(&self) -> bool {
        (self.flags & PAIR_FLAG_HAS_FEE_AUTHORITY) != 0
    }

    #[inline]
    pub fn ata_a(&self) -> Address {
        if self.is_torosol_a() {
            self.pair_torosol_ata
        } else {
            self.pair_asset_ata
        }
    }

    #[inline]
    pub fn ata_b(&self) -> Address {
        if self.is_torosol_a() {
            self.pair_asset_ata
        } else {
            self.pair_torosol_ata
        }
    }

    /// Total PDA `Asset` balance strictly reserved for protocol sink, pending 60/40 fees,
    /// and fee-surplus keeper bounties — NEVER eligible to be swept into LP positions!
    #[inline]
    pub fn reserved_asset_balance(&self) -> u64 {
        self.pending_protocol_sink_asset
            .saturating_add(self.pending_slot_ref_asset)
            .saturating_add(self.keeper_bounty_pool_asset)
    }

    /// Total PDA `toroSOL` balance strictly reserved for pending 60/40 fees and fee-surplus
    /// keeper bounties — NEVER eligible to be swept into LP positions!
    #[inline]
    pub fn reserved_torosol_balance(&self) -> u64 {
        self.pending_slot_ref_torosol
            .saturating_add(self.keeper_bounty_pool_torosol)
    }
}

// =============================================================================
// Events (qualified `anchor_lang::prelude::Address` for Anchor v2 1-arg emit!)
// =============================================================================

#[event]
pub struct ManagedPairBootstrapped {
    pub managed_pair: anchor_lang::prelude::Address,
    pub asset_mint: anchor_lang::prelude::Address,
    pub whirlpool: anchor_lang::prelude::Address,
    pub pair_kind: u8,
    pub torosol_is_a: u8,
    pub tick_lower: i32,
    pub tick_upper: i32,
    pub burn_bps: u16,
    pub creator_harvest_bps: u16,
}

#[event]
pub struct Crank6040Executed {
    pub managed_pair: anchor_lang::prelude::Address,
    pub asset_burned: u64,
    pub torosol_burned: u64,
    pub asset_added_liq: u64,
    pub torosol_added_liq: u64,
    pub liquidity_delta_lo: u64,
    pub protocol_sink_asset: u64,
    pub burn_bps_used: u16,
}

#[event]
pub struct RangeManaged {
    pub managed_pair: anchor_lang::prelude::Address,
    pub old_tick_lower: i32,
    pub old_tick_upper: i32,
    pub new_tick_lower: i32,
    pub new_tick_upper: i32,
    pub floor_tick: i32,
    pub new_liquidity_lo: u64,
    pub mode: u8, // 0 = rebalance_range (in-place), 1 = recenter_to_floor (close+reopen)
}

#[event]
pub struct AdaptiveFeeCranked {
    pub managed_pair: anchor_lang::prelude::Address,
    pub whirlpool_fee_bps: u16,
    pub burn_bps: u16,
    pub twap_vol_bps: u64,
    pub spot_vs_floor_div_bps: u64,
    pub obs_recorded: u8,
}

#[event]
pub struct ManagedSwapExecuted {
    pub managed_pair: anchor_lang::prelude::Address,
    pub actor: anchor_lang::prelude::Address,
    pub amount_in: u64,
    pub amount_out: u64,
    pub slot_ref_fee_bps: u16,
    pub slot_ref_fee_paid: u64,
    pub a_to_b: u8,
}

#[event]
pub struct PairCreatorRenounced {
    pub managed_pair: anchor_lang::prelude::Address,
}

#[event]
pub struct InventoryRebalanced {
    pub managed_pair: anchor_lang::prelude::Address,
    pub asset_converted: u64,
    pub torosol_received: u64,
    pub keeper_bounty_paid: u64,
    pub direction: u8, // 0 = Asset -> toroSOL, 1 = toroSOL -> Asset
}

#[event]
pub struct GraphHandled {
    pub managed_pair: anchor_lang::prelude::Address,
    pub target_whirlpool: anchor_lang::prelude::Address,
    pub mode: u8,      // 0 = depth, 1 = width_expand
    pub edge_tier: u8, // 0 = member, 1 = empire_263k, 2 = pyth_verified
    pub amount_routed: u64,
    pub depth_total: u64,
    pub width_total: u64,
    pub bridge_edges_count: u16,
    pub keeper_bounty: u64,
}

#[event]
pub struct GraphEdgeFeesCollected {
    pub managed_pair: anchor_lang::prelude::Address,
    pub bridge_whirlpool: anchor_lang::prelude::Address,
    pub bridge_position: anchor_lang::prelude::Address,
    pub collected_a: u64,
    pub collected_b: u64,
    pub queued_asset_for_60_40: u64,
    pub queued_torosol_for_60_40: u64,
    pub keeper_bounty: u64,
}

// =============================================================================
// Section 1: Exact On-Chain Decoders (Orca Whirlpool, Position, Token/T22, StakePool)
// =============================================================================

/// Parsed header of an Orca Whirlpool V2 account (653 bytes). Exported `pub` for `@router-dev`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedWhirlpool {
    pub whirlpools_config: Address,
    pub tick_spacing: u16,
    pub fee_rate: u16,
    pub protocol_fee_rate: u16,
    pub liquidity: u128,
    pub sqrt_price: u128,
    pub tick_current_index: i32,
    pub token_mint_a: Address,
    pub token_vault_a: Address,
    pub token_mint_b: Address,
    pub token_vault_b: Address,
}

/// Parsed header of an Orca Whirlpool Position account (216 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedPosition {
    pub whirlpool: Address,
    pub position_mint: Address,
    pub liquidity: u128,
    pub tick_lower_index: i32,
    pub tick_upper_index: i32,
    pub fee_owed_a: u64,
    pub fee_owed_b: u64,
}

/// Parsed minimal Token/Token-2022 account header (first 165 bytes) for 0-custody verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedTokenAccount {
    pub mint: Address,
    pub owner: Address,
    pub amount: u64,
    pub has_delegate: bool,
    pub state: u8,
    pub has_close_authority: bool,
}

/// Parsed minimal SPL/Sanctum StakePool NAV fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedStakePoolNav {
    pub manager: Address,
    pub pool_mint: Address,
    pub reserve_stake: Address,
    pub manager_fee_account: Address,
    pub total_lamports: u64,
    pub pool_token_supply: u64,
    pub last_update_epoch: u64,
}

/// Non-inlined 32-byte address equality (prevents LLVM from expanding 230+ `address_eq` checks
/// into ~120 B of inline `4x lddw + 4x ldxdw + 4x jne` each in SBF `.text`).
#[inline(never)]
fn addr_eq(a: &Address, b: &Address) -> bool {
    a.as_ref() == b.as_ref()
}

#[inline]
fn read_addr(d: &[u8], off: usize) -> Address {
    let mut b = [0u8; 32];
    b.copy_from_slice(&d[off..off + 32]);
    Address::from(b)
}

#[inline]
fn read_u16(d: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([d[off], d[off + 1]])
}

#[inline]
fn read_i32(d: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([d[off], d[off + 1], d[off + 2], d[off + 3]])
}

#[inline]
fn read_u32(d: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([d[off], d[off + 1], d[off + 2], d[off + 3]])
}

#[inline]
fn read_u64(d: &[u8], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&d[off..off + 8]);
    u64::from_le_bytes(b)
}

#[inline]
fn read_u128(d: &[u8], off: usize) -> u128 {
    let mut b = [0u8; 16];
    b.copy_from_slice(&d[off..off + 16]);
    u128::from_le_bytes(b)
}

/// Parses raw 653-byte Orca Whirlpool account data (exact offsets verified against mainnet).
pub fn parse_whirlpool_bytes(d: &[u8]) -> Result<ParsedWhirlpool> {
    require!(d.len() == WHIRLPOOL_ACCOUNT_SIZE, ToroError::MustPairWithToroSol);
    require!(d[..8] == WHIRLPOOL_DISC, ToroError::MustPairWithToroSol);
    Ok(ParsedWhirlpool {
        whirlpools_config: read_addr(d, 8),
        tick_spacing: read_u16(d, 41),
        fee_rate: read_u16(d, 45),
        protocol_fee_rate: read_u16(d, 47),
        liquidity: read_u128(d, 49),
        sqrt_price: read_u128(d, 65),
        tick_current_index: read_i32(d, 81),
        token_mint_a: read_addr(d, 101),
        token_vault_a: read_addr(d, 133),
        token_mint_b: read_addr(d, 181),
        token_vault_b: read_addr(d, 213),
    })
}

/// Validates owner == `ORCA_WHIRLPOOL_PROGRAM_ID` and parses Whirlpool account. Exported `pub` for `@router-dev`.
#[inline(never)]
pub fn parse_whirlpool(account: &AccountView) -> Result<ParsedWhirlpool> {
    require!(
        account.owned_by(&ORCA_WHIRLPOOL_PROGRAM_ID),
        ToroError::MustPairWithToroSol
    );
    let data = account.try_borrow()?;
    parse_whirlpool_bytes(&data)
}

/// Parses raw 216-byte Orca Whirlpool Position account data.
pub fn parse_position_bytes(d: &[u8]) -> Result<ParsedPosition> {
    require!(d.len() == POSITION_ACCOUNT_SIZE, ToroError::Unauthorized);
    require!(d[..8] == POSITION_DISC, ToroError::Unauthorized);
    Ok(ParsedPosition {
        whirlpool: read_addr(d, 8),
        position_mint: read_addr(d, 40),
        liquidity: read_u128(d, 72),
        tick_lower_index: read_i32(d, 88),
        tick_upper_index: read_i32(d, 92),
        fee_owed_a: read_u64(d, 112),
        fee_owed_b: read_u64(d, 136),
    })
}

/// Validates owner == `ORCA_WHIRLPOOL_PROGRAM_ID` and parses Position account.
#[inline(never)]
pub fn parse_position(account: &AccountView) -> Result<ParsedPosition> {
    require!(
        account.owned_by(&ORCA_WHIRLPOOL_PROGRAM_ID),
        ToroError::Unauthorized
    );
    let data = account.try_borrow()?;
    parse_position_bytes(&data)
}

/// Parses an SPL Token or Token-2022 token account header.
#[inline(never)]
pub fn parse_token_account(account: &AccountView) -> Result<ParsedTokenAccount> {
    let is_spl = account.owned_by(&TOKEN_PROGRAM_ID) || account.owned_by(&TOKEN_2022_PROGRAM_ID);
    require!(is_spl, ToroError::Unauthorized);
    let d = account.try_borrow()?;
    require!(d.len() >= 165, ToroError::Unauthorized);
    Ok(ParsedTokenAccount {
        mint: read_addr(&d, 0),
        owner: read_addr(&d, 32),
        amount: read_u64(&d, 64),
        has_delegate: read_u32(&d, 72) != 0,
        state: d[108],
        has_close_authority: read_u32(&d, 129) != 0,
    })
}

/// Enforces strict 0-custody invariant on a PDA-owned token/position-NFT account:
/// owned by `expected_owner`, matching `expected_mint`, initialized (`state == 1`),
/// ZERO delegate, ZERO close_authority!
#[inline(never)]
pub fn verify_zero_custody_token_account(
    parsed: &ParsedTokenAccount,
    expected_owner: &Address,
    expected_mint: &Address,
) -> Result<()> {
    require!(addr_eq(&parsed.owner, expected_owner), ToroError::CustodyViolation);
    require!(addr_eq(&parsed.mint, expected_mint), ToroError::MustPairWithToroSol);
    require!(parsed.state == 1, ToroError::InvalidTokenAccount);
    require!(!parsed.has_delegate && !parsed.has_close_authority, ToroError::CustodyViolation);
    Ok(())
}

/// Fast zero-copy SPL/Token-2022 balance reader (returns `u64` directly, avoiding 120 B stack copies).
#[inline(never)]
fn read_token_amount(account: &AccountView) -> Result<u64> {
    let is_spl = account.owned_by(&TOKEN_PROGRAM_ID) || account.owned_by(&TOKEN_2022_PROGRAM_ID);
    require!(is_spl, ToroError::Unauthorized);
    let d = account.try_borrow()?;
    require!(d.len() >= 165, ToroError::Unauthorized);
    Ok(read_u64(&d, 64))
}

/// Parses & enforces strict 0-custody invariant on a PDA-owned token/position-NFT account,
/// returning its balance directly without spilling `ParsedTokenAccount` into caller stack frames.
#[inline(never)]
fn verify_zero_custody_ata(
    account: &AccountView,
    expected_owner: &Address,
    expected_mint: &Address,
) -> Result<u64> {
    let parsed = parse_token_account(account)?;
    verify_zero_custody_token_account(&parsed, expected_owner, expected_mint)?;
    Ok(parsed.amount)
}

/// Reads `(supply, decimals, active_transfer_fee_bps, max_transfer_fee)` from SPL or Token-2022 mint.
#[inline(never)]
pub fn parse_mint_supply_and_fee(
    mint_account: &AccountView,
    current_epoch: u64,
) -> Result<(u64, u8, u16, u64)> {
    let is_t22 = mint_account.owned_by(&TOKEN_2022_PROGRAM_ID);
    let is_spl = mint_account.owned_by(&TOKEN_PROGRAM_ID);
    require!(is_t22 || is_spl, ToroError::Unauthorized);
    let d = mint_account.try_borrow()?;
    require!(d.len() >= 82, ToroError::Unauthorized);
    let supply = read_u64(&d, 36);
    let decimals = d[44];
    let mut fee_bps = 0u16;
    let mut max_fee = 0u64;
    if is_t22 && d.len() > 166 && d[165] == 1 {
        let mut off = 166usize;
        while off + 4 <= d.len() {
            let ext_type = read_u16(&d, off);
            let ext_len = read_u16(&d, off + 2) as usize;
            if ext_type == 0 {
                break;
            }
            if ext_type == 1 && off + 4 + 108 <= d.len() {
                // TransferFeeConfig TLV:
                // base+0..32: transfer_fee_config_authority
                // base+32..64: withdraw_withheld_authority
                // base+64..72: withheld_amount
                // base+72..90: older_transfer_fee (epoch:8, max_fee:8, bps:2)
                // base+90..108: newer_transfer_fee (epoch:8, max_fee:8, bps:2)
                let base = off + 4;
                let newer_epoch = read_u64(&d, base + 90);
                if current_epoch >= newer_epoch {
                    max_fee = read_u64(&d, base + 98);
                    fee_bps = read_u16(&d, base + 106);
                } else {
                    max_fee = read_u64(&d, base + 80);
                    fee_bps = read_u16(&d, base + 88);
                }
                break;
            }
            off = off.saturating_add(4).saturating_add(ext_len);
        }
    }
    Ok((supply, decimals, fee_bps, max_fee))
}

/// Parses an SPL/Sanctum StakePool account (strictly verifies pinned program ID & header).
#[inline(never)]
pub fn parse_stake_pool_nav(account: &AccountView) -> Result<ParsedStakePoolNav> {
    let owner = account.owner();
    require!(is_pinned_stake_pool_program(owner), ToroError::InvalidStakePoolProgram);
    let d = account.try_borrow()?;
    require!(d.len() >= 330 && d[0] == 1, ToroError::InvalidStakePoolProgram);
    Ok(ParsedStakePoolNav {
        manager: read_addr(&d, 1),
        reserve_stake: read_addr(&d, 130),
        pool_mint: read_addr(&d, 162),
        manager_fee_account: read_addr(&d, 194),
        total_lamports: read_u64(&d, 258),
        pool_token_supply: read_u64(&d, 266),
        last_update_epoch: read_u64(&d, 274),
    })
}

/// Strictly verifies `token_program` is canonical SPL Token OR Token-2022 AND owns `mint`
/// (Audit #768 CRITICAL #1: blocks arbitrary CPI invocation with `managed_pair` PDA signer!).
#[inline(never)]
pub fn validate_spl_token_program(token_program: &AccountView, mint: &AccountView) -> Result<()> {
    let prog = token_program.address();
    require!(
        addr_eq(prog, &TOKEN_PROGRAM_ID)
            || addr_eq(prog, &TOKEN_2022_PROGRAM_ID),
        ToroError::Unauthorized
    );
    require!(mint.owned_by(prog), ToroError::InvalidMint);
    Ok(())
}

/// Parses & verifies a `toro-wrap` `WrapVault` account (owned by `crate::ID`, valid discriminator,
/// matching `wrapped_mint`), returning `(unwrapped_mint, escrow, creator, last_price_x64)` to
/// prevent spoofed escrow & PDA squatting attacks and seed live backing ratio on bootstrap!
#[inline(never)]
pub fn parse_verified_wrap_vault(
    account: &AccountView,
    expected_wrapped_mint: &Address,
) -> Result<(Address, Address, Address, u128)> {
    require!(account.owned_by(&crate::ID), ToroError::InvalidAccountOwner);
    let data = account.try_borrow()?;
    let expected_len = 8 + core::mem::size_of::<crate::wrap::WrapVault>();
    require!(data.len() == expected_len, ToroError::InvalidAccountOwner);
    require!(
        &data[..8] == crate::wrap::WrapVault::DISCRIMINATOR,
        ToroError::InvalidAccountOwner
    );
    let vault: &crate::wrap::WrapVault = bytemuck::from_bytes(&data[8..]);
    require!(
        addr_eq(&vault.wrapped_mint, expected_wrapped_mint),
        ToroError::InvalidMint
    );
    Ok((
        vault.unwrapped_mint,
        vault.escrow,
        vault.creator,
        vault.twap_ring.last_price_x64.get(),
    ))
}

/// Strictly verifies a Whirlpool pairs `asset_mint` with canonical `TOROSOL_MINT`
/// (rejecting non-`toroSOL` pools AND degenerate `toroSOL / toroSOL` self-pairs!).
/// Returns `Ok(true)` if `token_mint_a == TOROSOL_MINT`, `Ok(false)` if `token_mint_b == TOROSOL_MINT`.
pub fn verify_mandatory_torosol_whirlpool(
    wp: &ParsedWhirlpool,
    asset_mint: &Address,
) -> Result<bool> {
    // Reject degenerate self-pairing toroSOL / toroSOL
    require!(
        !addr_eq(asset_mint, &TOROSOL_MINT),
        ToroError::MustPairWithToroSol
    );
    // Verify canonical Orca pubkey ordering (mint_a < mint_b)
    require!(
        wp.token_mint_a.as_ref() < wp.token_mint_b.as_ref(),
        ToroError::MustPairWithToroSol
    );
    let a_is_toro = addr_eq(&wp.token_mint_a, &TOROSOL_MINT);
    let b_is_toro = addr_eq(&wp.token_mint_b, &TOROSOL_MINT);
    let a_is_asset = addr_eq(&wp.token_mint_a, asset_mint);
    let b_is_asset = addr_eq(&wp.token_mint_b, asset_mint);

    if a_is_toro && b_is_asset {
        Ok(true)
    } else if b_is_toro && a_is_asset {
        Ok(false)
    } else {
        Err(ToroError::MustPairWithToroSol.into())
    }
}

// =============================================================================
// Section 2: Bit-Exact `#![no_std]` 256-Bit CLMM & Floor Price Math (Zero Floats!)
// =============================================================================

/// Compact `#![no_std]` unsigned 256-bit integer (little-endian `[u64; 4]`) for overflow-free CLMM math.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct U256(pub [u64; 4]);

impl U256 {
    pub const ZERO: Self = Self([0, 0, 0, 0]);
    pub const MAX: Self = Self([u64::MAX, u64::MAX, u64::MAX, u64::MAX]);

    #[inline]
    pub const fn from_u128(v: u128) -> Self {
        Self([v as u64, (v >> 64) as u64, 0, 0])
    }

    #[inline]
    pub const fn from_u128_shl128(v: u128) -> Self {
        Self([0, 0, v as u64, (v >> 64) as u64])
    }

    #[inline]
    pub const fn is_zero(&self) -> bool {
        self.0[0] == 0 && self.0[1] == 0 && self.0[2] == 0 && self.0[3] == 0
    }

    #[inline]
    pub fn as_u128(&self) -> Option<u128> {
        if self.0[2] != 0 || self.0[3] != 0 {
            return None;
        }
        Some((self.0[0] as u128) | ((self.0[1] as u128) << 64))
    }

    #[inline]
    pub fn mul_u128(a: u128, b: u128) -> Self {
        let a0 = a as u64 as u128;
        let a1 = (a >> 64) as u64 as u128;
        let b0 = b as u64 as u128;
        let b1 = (b >> 64) as u64 as u128;

        let p00 = a0 * b0;
        let p01 = a0 * b1;
        let p10 = a1 * b0;
        let p11 = a1 * b1;

        let l0 = p00 as u64;
        let mid1 = (p00 >> 64) + (p01 as u64 as u128) + (p10 as u64 as u128);
        let l1 = mid1 as u64;
        let mid2 = (mid1 >> 64) + (p01 >> 64) + (p10 >> 64) + (p11 as u64 as u128);
        let l2 = mid2 as u64;
        let l3 = ((mid2 >> 64) + (p11 >> 64)) as u64;
        Self([l0, l1, l2, l3])
    }

    #[inline(never)]
    pub fn checked_mul_u64(self, rhs: u64) -> Option<Self> {
        let r = u128::from(rhs);
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        let mut i = 0usize;
        while i < 4 {
            let prod = u128::from(self.0[i]).wrapping_mul(r).wrapping_add(carry);
            out[i] = prod as u64;
            carry = prod >> 64;
            i += 1;
        }
        if carry != 0 {
            None
        } else {
            Some(Self(out))
        }
    }

    #[inline]
    pub fn shl1(&self) -> Self {
        Self([
            self.0[0] << 1,
            (self.0[1] << 1) | (self.0[0] >> 63),
            (self.0[2] << 1) | (self.0[1] >> 63),
            (self.0[3] << 1) | (self.0[2] >> 63),
        ])
    }

    #[inline]
    pub fn shr(&self, bits: u32) -> Self {
        if bits == 0 {
            return *self;
        }
        if bits >= 256 {
            return Self::ZERO;
        }
        let word_shift = (bits / 64) as usize;
        let bit_shift = bits % 64;
        let mut out = [0u64; 4];
        for i in 0..(4 - word_shift) {
            let lo = self.0[i + word_shift] >> bit_shift;
            let hi = if bit_shift > 0 && i + word_shift + 1 < 4 {
                self.0[i + word_shift + 1] << (64 - bit_shift)
            } else {
                0
            };
            out[i] = lo | hi;
        }
        Self(out)
    }

    #[inline]
    pub fn shl(&self, bits: u32) -> Option<Self> {
        if bits == 0 {
            return Some(*self);
        }
        if bits >= 256 {
            return if self.is_zero() { Some(Self::ZERO) } else { None };
        }
        let word_shift = (bits / 64) as usize;
        let bit_shift = bits % 64;
        for i in (4 - word_shift)..4 {
            if self.0[i] != 0 {
                return None;
            }
        }
        if bit_shift > 0 && (self.0[3 - word_shift] >> (64 - bit_shift)) != 0 {
            return None;
        }
        let mut out = [0u64; 4];
        for i in word_shift..4 {
            let hi = self.0[i - word_shift] << bit_shift;
            let lo = if bit_shift > 0 && i > word_shift {
                self.0[i - word_shift - 1] >> (64 - bit_shift)
            } else {
                0
            };
            out[i] = hi | lo;
        }
        Some(Self(out))
    }

    #[inline]
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        let mut out = [0u64; 4];
        let mut carry = 0u64;
        for i in 0..4 {
            let (s1, c1) = self.0[i].overflowing_add(rhs.0[i]);
            let (s2, c2) = s1.overflowing_add(carry);
            out[i] = s2;
            carry = (c1 as u64) + (c2 as u64);
        }
        if carry != 0 {
            None
        } else {
            Some(Self(out))
        }
    }

    #[inline]
    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        let mut out = [0u64; 4];
        let mut borrow = 0u64;
        for i in 0..4 {
            let (d1, b1) = self.0[i].overflowing_sub(rhs.0[i]);
            let (d2, b2) = d1.overflowing_sub(borrow);
            out[i] = d2;
            borrow = (b1 as u64) + (b2 as u64);
        }
        if borrow != 0 {
            None
        } else {
            Some(Self(out))
        }
    }

    #[inline]
    pub fn ge(&self, other: &Self) -> bool {
        for i in (0..4).rev() {
            if self.0[i] != other.0[i] {
                return self.0[i] > other.0[i];
            }
        }
        true
    }

    #[inline]
    pub fn bit(&self, idx: u32) -> bool {
        let w = (idx / 64) as usize;
        let b = idx % 64;
        ((self.0[w] >> b) & 1) != 0
    }

    #[inline]
    pub fn set_bit(&mut self, idx: u32) {
        let w = (idx / 64) as usize;
        let b = idx % 64;
        self.0[w] |= 1u64 << b;
    }

    #[inline]
    pub fn bits(&self) -> u32 {
        for i in (0..4).rev() {
            if self.0[i] != 0 {
                return (i as u32) * 64 + (64 - self.0[i].leading_zeros());
            }
        }
        0
    }

    /// Exact unsigned 256-bit restoring division `(quotient, remainder)` with `u128` fast path
    /// and aligned `shift = top - d_bits` start (3x–10x fewer loop iterations on SBF!).
    #[inline(never)]
    pub fn div_rem(self, divisor: Self) -> Option<(Self, Self)> {
        if divisor.is_zero() {
            return None;
        }
        if !self.ge(&divisor) {
            return Some((Self::ZERO, self));
        }
        if let (Some(a), Some(b)) = (self.as_u128(), divisor.as_u128()) {
            return Some((Self::from_u128(a / b), Self::from_u128(a % b)));
        }
        let top = self.bits();
        let d_bits = divisor.bits();
        let shift = top.saturating_sub(d_bits);
        let mut q = Self::ZERO;
        let mut r = self.shr(shift);
        if r.ge(&divisor) {
            r = r.checked_sub(divisor)?;
            q.set_bit(shift);
        }
        for bit_idx in (0..shift).rev() {
            r = r.shl1();
            if self.bit(bit_idx) {
                r.0[0] |= 1;
            }
            if r.ge(&divisor) {
                r = r.checked_sub(divisor)?;
                q.set_bit(bit_idx);
            }
        }
        Some((q, r))
    }

    /// Exact integer square root `floor(sqrt(self))` returning `u128`.
    #[inline(never)]
    pub fn isqrt_u128(self) -> u128 {
        if self.is_zero() {
            return 0;
        }
        // Native u128 Newton-Raphson fast path (exact in <= 7 iterations, ~200 CU vs ~30k CU!).
        if let Some(v) = self.as_u128() {
            let shift = (128u32 - v.leading_zeros()).div_ceil(2).min(64);
            let mut x = 1u128 << shift;
            loop {
                let next = (x + v / x) >> 1;
                if next >= x {
                    return x;
                }
                x = next;
            }
        }
        // Tight upper bound `2^ceil(bits/2) - 1` for values >= 2^128.
        let root_bits = (self.bits() + 1) / 2;
        let mut lo: u128 = 0;
        let mut hi: u128 = if root_bits >= 128 {
            u128::MAX
        } else {
            (1u128 << root_bits) - 1
        };
        while lo < hi {
            let mid = lo + ((hi - lo) >> 1) + 1;
            let sq = Self::mul_u128(mid, mid);
            if self.ge(&sq) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    }
}

/// Exact Q128 negative tick-power constants `floor(1.0001^(-2^i / 2) * 2^128)` for bits `0..19`.
/// Verified to 0 ULP error across the full Whirlpool tick domain `[-443636, +443636]`.
const TICK_NEG_Q128: [u128; 19] = [
    0xfffcb933bd6fad37aa2d162d1a594001, // bit 0
    0xfff97272373d413259a46990580e2139, // bit 1
    0xfff2e50f5f656932ef12357cf3c7fdcb, // bit 2
    0xffe5caca7e10e4e61c3624eaa0941ccf, // bit 3
    0xffcb9843d60f6159c9db58835c926643, // bit 4
    0xff973b41fa98c081472e6896dfb254bf, // bit 5
    0xff2ea16466c96a3843ec78b326b52860, // bit 6
    0xfe5dee046a99a2a811c461f1969c3052, // bit 7
    0xfcbe86c7900a88aedcffc83b479aa3a3, // bit 8
    0xf987a7253ac413176f2b074cf7815e53, // bit 9
    0xf3392b0822b70005940c7a398e4b70f2, // bit 10
    0xe7159475a2c29b7443b29c7fa6e889d8, // bit 11
    0xd097f3bdfd2022b8845ad8f792aa5825, // bit 12
    0xa9f746462d870fdf8a65dc1f90e061e4, // bit 13
    0x70d869a156d2a1b890bb3df62baf32f6, // bit 14
    0x31be135f97d08fd981231505542fcfa5, // bit 15
    0x09aa508b5b7a84e1c677de54f3e99bc8, // bit 16
    0x005d6af8dedb81196699c329225ee604, // bit 17
    0x00002216e584f5fa1ea926041bedfe97, // bit 18
];

/// Exact Q96 positive tick-power constants `floor(1.0001^(+2^i / 2) * 2^96)` for bits `0..19`.
/// Eliminates the ~100k CU `U256::MAX / ratio` division for positive ticks (`tick > 0`), matching
/// Orca Whirlpool's official `tick_math.rs` to 0 ULP (`MAX_SQRT_PRICE_X64` bit-exact) in ~350 CU!
const TICK_POS_Q96: [u128; 19] = [
    0x00000001000346d6ff11672ae55ad00f, // bit 0
    0x0000000100068db8bac710cb295e9e1b, // bit 1
    0x00000001000d1b9c68abe5f76b30fb75, // bit 2
    0x00000001001a37e4a234cb0830516e51, // bit 3
    0x0000000100347278ab0e92ada25ab460, // bit 4
    0x000000010068efb00a525480a5d7fdc2, // bit 5
    0x0000000100d20a63b4173839df9daaa5, // bit 6
    0x0000000101a4c11c742dd7729738df5e, // bit 7
    0x00000001034c35c31f64cfa6dc0d6de4, // bit 8
    0x0000000106a34b78c8aaffbf81bed5a3, // bit 9
    0x000000010d72a6a46ccd8bce9ae771b1, // bit 10
    0x000000011b9a258e63928596dc757faa, // bit 11
    0x000000013a2e2bda04f8379f3cd17be5, // bit 12
    0x0000000181954be69e0da8fe77f2ab42, // bit 13
    0x0000000244c2655d185a029080252877, // bit 14
    0x0000000525816eeb9f935b1c616779e8, // bit 15
    0x0000001a7c8d00b551684ff4d31ae065, // bit 16
    0x000002bd893d0b2df7c97884590c66cd, // bit 17
    0x00078278e1e19e448cf8b95d2152dccf, // bit 18
];

/// Bit-exact `#![no_std]` conversion `tick -> sqrt_price_x64` (`floor(1.0001^(tick/2) * 2^64)`).
/// Zero divisions across the entire `[-443636, +443636]` domain (~350 CU on SBF for BOTH signs!).
#[inline(never)]
pub fn tick_to_sqrt_price_x64(tick: i32) -> Result<u128> {
    require!(
        (MIN_TICK_INDEX..=MAX_TICK_INDEX).contains(&tick),
        ToroError::MathOverflow
    );
    if tick == 0 {
        return Ok(Q64);
    }
    let abs_tick = tick.unsigned_abs();
    if tick > 0 {
        let mut ratio: u128 = if (abs_tick & 1) != 0 {
            TICK_POS_Q96[0]
        } else {
            1u128 << 96
        };
        let mut rem = abs_tick >> 1;
        let mut i = 1usize;
        while rem != 0 {
            if (rem & 1) != 0 {
                ratio = U256::mul_u128(ratio, TICK_POS_Q96[i])
                    .shr(96)
                    .as_u128()
                    .ok_or(ToroError::MathOverflow)?;
            }
            rem >>= 1;
            i += 1;
        }
        return Ok(ratio >> 32);
    }
    let mut ratio: U256 = if (abs_tick & 1) != 0 {
        U256::from_u128(TICK_NEG_Q128[0])
    } else {
        U256::from_u128_shl128(1)
    };
    let mut rem = abs_tick >> 1;
    let mut i = 1usize;
    while rem != 0 {
        if (rem & 1) != 0 {
            let r_u128 = ratio.as_u128().unwrap_or(0);
            if r_u128 == 0 && ratio.0[2] == 1 && ratio.0[3] == 0 {
                ratio = U256::from_u128(TICK_NEG_Q128[i]);
            } else {
                ratio = U256::mul_u128(r_u128, TICK_NEG_Q128[i]).shr(128);
            }
        }
        rem >>= 1;
        i += 1;
    }
    ratio.shr(64).as_u128().ok_or(ToroError::MathOverflow.into())
}

/// Exact inverse `sqrt_price_x64 -> tick` via binary search over `[MIN_TICK_INDEX, MAX_TICK_INDEX]`.
/// Guaranteed: `tick_to_sqrt_price_x64(t) <= sqrt_price_x64 < tick_to_sqrt_price_x64(t + 1)`.
#[inline(never)]
pub fn sqrt_price_x64_to_tick(sqrt_price_x64: u128) -> Result<i32> {
    require!(
        (MIN_SQRT_PRICE_X64..=MAX_SQRT_PRICE_X64).contains(&sqrt_price_x64),
        ToroError::MathOverflow
    );
    if sqrt_price_x64 == Q64 {
        return Ok(0);
    }
    // Fast bracket via floor(log2(sqrt_price_x64 / Q64)): cuts binary search from 20 -> 14 steps!
    let b = (128u32 - sqrt_price_x64.leading_zeros()) as i32 - 65;
    let mut lo = (b.saturating_mul(13_863).saturating_sub(2_000)).clamp(MIN_TICK_INDEX, MAX_TICK_INDEX);
    let mut hi = ((b + 1).saturating_mul(13_864).saturating_add(2_000)).clamp(MIN_TICK_INDEX, MAX_TICK_INDEX);
    if sqrt_price_x64 < Q64 {
        hi = hi.min(-1);
    } else {
        lo = lo.max(0);
    }
    while lo < hi {
        let mid = lo + ((hi - lo) >> 1) + 1;
        let sp = tick_to_sqrt_price_x64(mid)?;
        if sp <= sqrt_price_x64 {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Ok(lo)
}

/// Converts an exact rational price `num / den` (`tokenB / tokenA` in raw atoms)
/// into `floor(sqrt(num / den) * 2^64)` using fast 3-step native `u128` division (with full
/// 256-bit fallback for extreme ratios), slashing on-chain CU by ~4x!
#[inline(never)]
pub fn ratio_to_sqrt_price_x64(num: u128, den: u128) -> Result<u128> {
    require!(num > 0 && den > 0, ToroError::MathOverflow);
    let den_bits = 128u32 - den.leading_zeros();
    let shift = den_bits.saturating_sub(63);
    let n_s = num >> shift;
    let d_s = den >> shift;
    let quot = if d_s > 0 && (shift == 0 || n_s >= (1u128 << 48)) {
        // Exact 3-step native u128 long division: (n_s << 128) / d_s with ZERO 256-bit bit-loop!
        let q_hi = n_s / d_s;
        let r0 = n_s % d_s;
        let t1 = r0 << 64;
        let q_mid = t1 / d_s;
        let r1 = t1 % d_s;
        let t2 = r1 << 64;
        let q_lo = t2 / d_s;
        U256([q_lo as u64, q_mid as u64, q_hi as u64, (q_hi >> 64) as u64])
    } else {
        let scaled = U256::from_u128_shl128(num);
        let (q, _) = scaled
            .div_rem(U256::from_u128(den))
            .ok_or(ToroError::MathOverflow)?;
        q
    };
    let sp = quot.isqrt_u128();
    Ok(sp.clamp(MIN_SQRT_PRICE_X64, MAX_SQRT_PRICE_X64))
}

/// Exact on-chain floor price ratio `(num, den)` (`tokenB / tokenA`) for a `StakePoolLst / toroSOL` pair:
/// - `asset_nav = asset_lamports / asset_supply`
/// - `torosol_nav = torosol_lamports / torosol_supply`
/// - `torosol_per_asset = (asset_lamports * torosol_supply) / (asset_supply * torosol_lamports)`
pub fn compute_stake_pool_floor_ratio(
    asset_lamports: u64,
    asset_supply: u64,
    torosol_lamports: u64,
    torosol_supply: u64,
    torosol_is_a: bool,
) -> Result<(u128, u128)> {
    require!(
        asset_lamports > 0 && asset_supply > 0 && torosol_lamports > 0 && torosol_supply > 0,
        ToroError::MathOverflow
    );
    let toro_per_asset_num = u128::from(asset_lamports)
        .checked_mul(u128::from(torosol_supply))
        .ok_or(ToroError::MathOverflow)?;
    let toro_per_asset_den = u128::from(asset_supply)
        .checked_mul(u128::from(torosol_lamports))
        .ok_or(ToroError::MathOverflow)?;
    if torosol_is_a {
        // price = tokenB / tokenA = Asset / toroSOL
        Ok((toro_per_asset_den, toro_per_asset_num))
    } else {
        // price = tokenB / tokenA = toroSOL / Asset
        Ok((toro_per_asset_num, toro_per_asset_den))
    }
}

/// Computes `WrappedAsset` backing ratio `floor(escrow * 2^64 / wrapped_supply)` (Q64).
#[inline]
pub fn compute_wrapped_backing_ratio_x64(escrow_balance: u64, wrapped_supply: u64) -> Result<u128> {
    require!(escrow_balance > 0 && wrapped_supply > 0, ToroError::MathOverflow);
    let num = u128::from(escrow_balance)
        .checked_mul(Q64)
        .ok_or(ToroError::MathOverflow)?;
    Ok(num / u128::from(wrapped_supply))
}

/// Computes the deterministic floor tick for a `WrappedAsset / toroSOL` pair:
/// - If `underlying_mint == TOROSOL_MINT`: exact floor `escrow / wrapped_supply` in `toroSOL`!
/// - If `underlying_mint == WSOL_MINT`: exact floor `(escrow * torosol_supply) / (wrapped_supply * torosol_lamports)`!
/// - For arbitrary SPL/T22 underlying: ratchets `last_floor_tick` by exact `delta_ticks(new_ratio / old_ratio)`!
pub fn compute_wrapped_floor_tick(
    underlying_mint: &Address,
    escrow_balance: u64,
    wrapped_supply: u64,
    torosol_pool_nav: Option<(u64, u64)>, // (torosol_lamports, torosol_supply)
    last_backing_ratio_x64: u128,
    last_floor_tick: i32,
    spot_tick: i32,
    torosol_is_a: bool,
) -> Result<(i32, u128)> {
    let new_ratio_x64 = compute_wrapped_backing_ratio_x64(escrow_balance, wrapped_supply)?;
    if addr_eq(underlying_mint, &TOROSOL_MINT) {
        let (num, den) = if torosol_is_a {
            (u128::from(wrapped_supply), u128::from(escrow_balance))
        } else {
            (u128::from(escrow_balance), u128::from(wrapped_supply))
        };
        let sp = ratio_to_sqrt_price_x64(num, den)?;
        return Ok((sqrt_price_x64_to_tick(sp)?, new_ratio_x64));
    }
    if addr_eq(underlying_mint, &WSOL_MINT) {
        if let Some((toro_lam, toro_sup)) = torosol_pool_nav {
            let (num, den) = compute_stake_pool_floor_ratio(
                escrow_balance,
                wrapped_supply,
                toro_lam,
                toro_sup,
                torosol_is_a,
            )?;
            let sp = ratio_to_sqrt_price_x64(num, den)?;
            return Ok((sqrt_price_x64_to_tick(sp)?, new_ratio_x64));
        }
    }
    // Arbitrary SPL/T22 underlying: ratchet floor upward by exact ratio growth `new_ratio / last_ratio`.
    if last_backing_ratio_x64 == 0 {
        return Ok((spot_tick, new_ratio_x64));
    }
    let ratio_sp = ratio_to_sqrt_price_x64(new_ratio_x64, last_backing_ratio_x64)?;
    let growth_ticks = sqrt_price_x64_to_tick(ratio_sp)?;
    let ratcheted = if torosol_is_a {
        // Higher Asset value in toroSOL = LOWER tick when toroSOL is mintA
        last_floor_tick.saturating_sub(growth_ticks)
    } else {
        // Higher Asset value in toroSOL = HIGHER tick when toroSOL is mintB
        last_floor_tick.saturating_add(growth_ticks)
    };
    Ok((ratcheted.clamp(MIN_TICK_INDEX, MAX_TICK_INDEX), new_ratio_x64))
}

#[inline]
pub fn align_tick_floor(tick: i32, tick_spacing: i32) -> i32 {
    let ts = tick_spacing.max(1);
    let rem = tick.rem_euclid(ts);
    tick.saturating_sub(rem)
}

#[inline]
pub fn align_tick_ceil(tick: i32, tick_spacing: i32) -> i32 {
    let ts = tick_spacing.max(1);
    let rem = tick.rem_euclid(ts);
    if rem == 0 {
        tick
    } else {
        tick.saturating_add(ts - rem)
    }
}

#[inline]
pub fn get_start_tick_index(tick_index: i32, tick_spacing: u16) -> i32 {
    let span = TICK_ARRAY_SIZE.saturating_mul(i32::from(tick_spacing.max(1)));
    let rem = tick_index.rem_euclid(span);
    tick_index.saturating_sub(rem)
}

/// Computes exact absolute price divergence in bps between two `sqrt_price_x64` values:
/// `|p2 - p1| / p1 * 10_000 ≈ |(sp2^2 - sp1^2) / sp1^2| * 10_000`.
/// Shift-normalized via `leading_zeros()` so values above `2^80` up to `u128::MAX` never saturate!
#[inline(never)]
pub fn price_delta_bps(sp1: u128, sp2: u128) -> u128 {
    if sp1 == 0 || sp2 == 0 || sp1 == sp2 {
        return 0;
    }
    let (hi, lo) = if sp2 > sp1 { (sp2, sp1) } else { (sp1, sp2) };
    // Normalize so `h < 2^56` -> `h^2 < 2^112` -> `diff * 10_000 < 2^126` (ZERO overflow/saturation!).
    let hi_bits = 128u32.saturating_sub(hi.leading_zeros());
    let shift = hi_bits.saturating_sub(56);
    let h = hi >> shift;
    let l = (lo >> shift).max(1);
    let h2 = h * h;
    let l2 = l * l;
    if h2 <= l2 {
        return 0;
    }
    let diff = h2 - l2;
    diff.saturating_mul(BPS_DENOM) / l2
}

/// Computes deterministic on-chain floor-anchored `[tick_lower, tick_upper]` aligned to `tick_spacing`.
/// When `floor_hard_bound == true`, the center respects the backing floor so LP never bids/asks
/// below the asset's true on-chain backing floor (orientation-aware for `torosol_is_a`!).
pub fn compute_floor_anchored_range(
    floor_tick: i32,
    spot_tick: i32,
    lower_width: i32,
    upper_width: i32,
    tick_spacing: u16,
    floor_hard_bound: bool,
    torosol_is_a: bool,
) -> Result<(i32, i32)> {
    let ts = i32::from(tick_spacing);
    require!(ts > 0 && lower_width > 0 && upper_width > 0, ToroError::InvalidBps);

    let center = if floor_hard_bound {
        if torosol_is_a {
            // Higher Asset value in toroSOL = LOWER tick -> floor is an UPPER bound on tick!
            core::cmp::min(spot_tick, floor_tick)
        } else {
            // Higher Asset value in toroSOL = HIGHER tick -> floor is a LOWER bound on tick!
            core::cmp::max(spot_tick, floor_tick)
        }
    } else {
        // Anchor directly around floor tick (weighted with live spot when spot > floor)
        floor_tick
    };

    let min_aligned = align_tick_ceil(MIN_TICK_INDEX, ts);
    let max_aligned = align_tick_floor(MAX_TICK_INDEX, ts);

    let mut tl = align_tick_floor(center.saturating_sub(lower_width), ts)
        .clamp(min_aligned, max_aligned - ts);
    let mut tu = align_tick_ceil(center.saturating_add(upper_width), ts)
        .clamp(min_aligned + ts, max_aligned);

    if tl >= tu {
        tl = (tu - ts).max(min_aligned);
        tu = (tl + ts).min(max_aligned);
    }
    require!(tl < tu && tl % ts == 0 && tu % ts == 0, ToroError::MathOverflow);
    Ok((tl, tu))
}

#[inline(never)]
fn compute_amounts_for_liquidity_bounds(
    sqrt_price: u128,
    sqrt_a: u128,
    sqrt_b: u128,
    liquidity: u128,
    round_up: bool,
) -> Result<(u64, u64)> {
    require!(sqrt_a < sqrt_b, ToroError::MathOverflow);
    if liquidity == 0 {
        return Ok((0, 0));
    }

    let amount_a_from_range = |sa: u128, sb: u128| -> Result<u64> {
        // amt_a = L * (sb - sa) * Q64 / (sa * sb)
        let diff = sb.checked_sub(sa).ok_or(ToroError::MathOverflow)?;
        let num_no_q64 = U256::mul_u128(liquidity, diff);
        let num = num_no_q64.shl(64).ok_or(ToroError::MathOverflow)?;
        let den = U256::mul_u128(sa, sb);
        let (q, r) = num.div_rem(den).ok_or(ToroError::MathOverflow)?;
        let mut v = q.as_u128().ok_or(ToroError::MathOverflow)?;
        if round_up && !r.is_zero() {
            v = v.checked_add(1).ok_or(ToroError::MathOverflow)?;
        }
        u64::try_from(v).map_err(|_| ToroError::MathOverflow.into())
    };

    let amount_b_from_range = |sa: u128, sb: u128| -> Result<u64> {
        // amt_b = L * (sb - sa) / Q64
        let diff = sb.checked_sub(sa).ok_or(ToroError::MathOverflow)?;
        let num = U256::mul_u128(liquidity, diff);
        let q = num.shr(64);
        let mut v = q.as_u128().ok_or(ToroError::MathOverflow)?;
        if round_up && num.0[0] != 0 {
            v = v.checked_add(1).ok_or(ToroError::MathOverflow)?;
        }
        u64::try_from(v).map_err(|_| ToroError::MathOverflow.into())
    };

    if sqrt_price <= sqrt_a {
        Ok((amount_a_from_range(sqrt_a, sqrt_b)?, 0))
    } else if sqrt_price >= sqrt_b {
        Ok((0, amount_b_from_range(sqrt_a, sqrt_b)?))
    } else {
        Ok((
            amount_a_from_range(sqrt_price, sqrt_b)?,
            amount_b_from_range(sqrt_a, sqrt_price)?,
        ))
    }
}

/// Computes required `(amount_a, amount_b)` for liquidity `L` over `[tick_lower, tick_upper]` at `sqrt_price`.
#[inline(never)]
pub fn compute_amounts_for_liquidity(
    sqrt_price: u128,
    tick_lower: i32,
    tick_upper: i32,
    liquidity: u128,
    round_up: bool,
) -> Result<(u64, u64)> {
    let sqrt_a = tick_to_sqrt_price_x64(tick_lower)?;
    let sqrt_b = tick_to_sqrt_price_x64(tick_upper)?;
    compute_amounts_for_liquidity_bounds(sqrt_price, sqrt_a, sqrt_b, liquidity, round_up)
}

/// Computes max liquidity `L` fitting inside `(max_net_a, max_net_b)` at `sqrt_price` for `[tick_lower, tick_upper]`,
/// returning `(liquidity, req_net_a, req_net_b)` with `req_net_a <= max_net_a` and `req_net_b <= max_net_b`.
#[inline(never)]
pub fn compute_liquidity_for_amounts(
    sqrt_price: u128,
    tick_lower: i32,
    tick_upper: i32,
    max_net_a: u64,
    max_net_b: u64,
) -> Result<(u128, u64, u64)> {
    let sqrt_a = tick_to_sqrt_price_x64(tick_lower)?;
    let sqrt_b = tick_to_sqrt_price_x64(tick_upper)?;
    require!(sqrt_a < sqrt_b, ToroError::MathOverflow);

    let liq_from_a = |sa: u128, sb: u128, amt_a: u64| -> Result<u128> {
        if amt_a == 0 || sb <= sa {
            return Ok(0);
        }
        // L = amt_a * (sa * sb / Q64) / (sb - sa)
        let prod = U256::mul_u128(sa, sb).shr(64);
        let prod_u128 = prod.as_u128().ok_or(ToroError::MathOverflow)?;
        let num = U256::mul_u128(u128::from(amt_a), prod_u128);
        let den = U256::from_u128(sb - sa);
        let (q, _) = num.div_rem(den).ok_or(ToroError::MathOverflow)?;
        q.as_u128().ok_or(ToroError::MathOverflow.into())
    };

    let liq_from_b = |sa: u128, sb: u128, amt_b: u64| -> Result<u128> {
        if amt_b == 0 || sb <= sa {
            return Ok(0);
        }
        // L = amt_b * Q64 / (sb - sa)
        let num = U256::mul_u128(u128::from(amt_b), Q64);
        let den = U256::from_u128(sb - sa);
        let (q, _) = num.div_rem(den).ok_or(ToroError::MathOverflow)?;
        q.as_u128().ok_or(ToroError::MathOverflow.into())
    };

    let mut liq = if sqrt_price <= sqrt_a {
        liq_from_a(sqrt_a, sqrt_b, max_net_a)?
    } else if sqrt_price >= sqrt_b {
        liq_from_b(sqrt_a, sqrt_b, max_net_b)?
    } else {
        let la = liq_from_a(sqrt_price, sqrt_b, max_net_a)?;
        let lb = liq_from_b(sqrt_a, sqrt_price, max_net_b)?;
        core::cmp::min(la, lb)
    };

    if liq == 0 {
        return Ok((0, 0, 0));
    }

    // Ensure ceil-rounded vault requirement strictly fits inside (max_net_a, max_net_b)
    let (mut req_a, mut req_b) =
        compute_amounts_for_liquidity(sqrt_price, tick_lower, tick_upper, liq, true)?;
    if req_a > max_net_a || req_b > max_net_b {
        // Shrink by 1 unit (or safety margin) to absorb ceil rounding cleanly
        liq = liq.saturating_mul(9_999) / 10_000;
        let (ra, rb) =
            compute_amounts_for_liquidity(sqrt_price, tick_lower, tick_upper, liq, true)?;
        req_a = ra;
        req_b = rb;
        if req_a > max_net_a || req_b > max_net_b {
            return Ok((0, 0, 0));
        }
    }
    Ok((liq, req_a, req_b))
}

/// Discounts an available gross Token-2022 balance by active transfer fee `(t22_bps, max_fee)`
/// so Orca's `transfer_fee_included_amount` strictly fits inside `gross_avail`.
#[inline(never)]
pub fn net_deposit_cap_after_t22_fee(gross_avail: u64, t22_bps: u16, max_fee: u64) -> u64 {
    if gross_avail == 0 || t22_bps == 0 {
        return gross_avail;
    }
    let bps = u128::from(t22_bps).min(BPS_DENOM);
    let raw_fee = (u128::from(gross_avail).saturating_mul(bps) + (BPS_DENOM - 1)) / BPS_DENOM;
    let eff_fee = core::cmp::min(raw_fee, u128::from(max_fee)) as u64;
    gross_avail.saturating_sub(eff_fee).saturating_sub(2)
}

// =============================================================================
// Section 3: Exact `60/40` Waterfall & 0-Custody Conservation Math
// =============================================================================

/// Exact conservation-preserving `60/40` fee waterfall breakdown (Board #703/#704/#709).
/// Guaranteed invariant:
/// - `protocol_asset + tip_asset + creator_asset + burn_asset + add_liq_asset == collected_asset`
/// - `protocol_torosol + tip_torosol + creator_torosol + burn_torosol + add_liq_torosol == collected_torosol`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CrankWaterfall {
    pub protocol_asset: u64,
    pub tip_asset: u64,
    pub creator_asset: u64,
    pub burn_asset: u64,
    pub add_liq_asset: u64,
    pub protocol_torosol: u64,
    pub tip_torosol: u64,
    pub creator_torosol: u64,
    pub burn_torosol: u64,
    pub add_liq_torosol: u64,
}

impl CrankWaterfall {
    /// Total `toroSOL` directly burned into the permanent `burnt-toroSOL` sink from collected `toroSOL` fees.
    #[inline]
    pub fn direct_torosol_burn(&self) -> u64 {
        self.protocol_torosol.saturating_add(self.burn_torosol)
    }
}

/// Computes the exact Board #709 waterfall on freshly collected FEES ONLY:
/// 1. Mandatory `burnt-toroSOL` protocol sink (`protocol_fee_bps`)
/// 2. Optional `crank_tip_bps` (`<= 100`) + optional `creator_harvest_bps` (`<= 2000`)
/// 3. Remainder split strictly `burn_bps / (10_000 - burn_bps)` (default **`60%` BURN / `40%` ADD LIQ**)
pub fn compute_60_40_waterfall(
    collected_asset: u64,
    collected_torosol: u64,
    protocol_fee_bps: u16,
    crank_tip_bps: u16,
    creator_harvest_bps: u16,
    burn_bps: u16,
) -> Result<CrankWaterfall> {
    require!(crank_tip_bps <= MAX_CRANK_TIP_BPS, ToroError::InvalidBps);
    require!(creator_harvest_bps <= MAX_CREATOR_HARVEST_BPS, ToroError::InvalidBps);
    require!(
        (MIN_BURN_SHARE_BPS..=MAX_BURN_SHARE_BPS).contains(&burn_bps),
        ToroError::InvalidBps
    );
    let pre_split_bps = protocol_fee_bps
        .checked_add(crank_tip_bps)
        .and_then(|v| v.checked_add(creator_harvest_bps))
        .ok_or(ToroError::InvalidBps)?;
    require!(pre_split_bps <= MAX_PRE_SPLIT_BPS, ToroError::InvalidBps);

    let split_one = |collected: u64| -> Result<(u64, u64, u64, u64, u64)> {
        if collected == 0 {
            return Ok((0, 0, 0, 0, 0));
        }
        let proto = bps_mul_floor(collected, protocol_fee_bps)?;
        let tip = bps_mul_floor(collected, crank_tip_bps)?;
        let creator = bps_mul_floor(collected, creator_harvest_bps)?;
        let rem = collected
            .checked_sub(proto)
            .and_then(|v| v.checked_sub(tip))
            .and_then(|v| v.checked_sub(creator))
            .ok_or(ToroError::MathOverflow)?;
        let burn = bps_mul_floor(rem, burn_bps)?;
        let add_liq = rem.checked_sub(burn).ok_or(ToroError::MathOverflow)?;
        Ok((proto, tip, creator, burn, add_liq))
    };

    let (protocol_asset, tip_asset, creator_asset, burn_asset, add_liq_asset) =
        split_one(collected_asset)?;
    let (protocol_torosol, tip_torosol, creator_torosol, burn_torosol, add_liq_torosol) =
        split_one(collected_torosol)?;

    Ok(CrankWaterfall {
        protocol_asset,
        tip_asset,
        creator_asset,
        burn_asset,
        add_liq_asset,
        protocol_torosol,
        tip_torosol,
        creator_torosol,
        burn_torosol,
        add_liq_torosol,
    })
}

/// Computes exact overflow-free integer-floor `convert_asset` amount so post-conversion
/// `(avail_asset - x, avail_torosol + x * P)` balances the in-range CLMM `(sqrt_price, tick_lower, tick_upper)`
/// ratio with ZERO excess-toroSOL stranding (v2.3 #1144/#1153 R1, matching Lean `R1bc`):
///
/// Exact CLMM value weights in units of token B (independent of reference liquidity `L` so narrow
/// ticks / high 6-vs-9-dec price ratios NEVER round either weight to `0`):
/// - `v_a = sqrt_price * (sqrt_b - sqrt_price)`
/// - `v_b = sqrt_b * (sqrt_price - sqrt_a)`
/// With `v_toro = if torosol_is_a { v_a } else { v_b }` and `v_asset = if torosol_is_a { v_b } else { v_a }`:
/// `x* = (avail_asset * v_toro - (avail_torosol / P) * v_asset) / (v_toro + v_asset)`.
#[inline(never)]
pub fn compute_lst_balancing_convert_amount(
    sqrt_price: u128,
    tick_lower: i32,
    tick_upper: i32,
    avail_asset: u64,
    avail_torosol: u64,
    torosol_is_a: bool,
) -> Result<u64> {
    if avail_asset == 0 {
        return Ok(0);
    }
    let sqrt_a = tick_to_sqrt_price_x64(tick_lower)?;
    let sqrt_b = tick_to_sqrt_price_x64(tick_upper)?;
    if sqrt_price <= sqrt_a {
        // Pure mintA needed: if toroSOL is mintA, convert 100% of Asset -> toroSOL; else 0%.
        return Ok(if torosol_is_a { avail_asset } else { 0 });
    }
    if sqrt_price >= sqrt_b {
        // Pure mintB needed: if toroSOL is mintB, convert 100% of Asset -> toroSOL; else 0%.
        return Ok(if torosol_is_a { 0 } else { avail_asset });
    }
    // Exact U256 CLMM value weights (strictly positive since sqrt_a < sqrt_price < sqrt_b).
    let v_a = U256::mul_u128(sqrt_price, sqrt_b.wrapping_sub(sqrt_price));
    let v_b = U256::mul_u128(sqrt_b, sqrt_price.wrapping_sub(sqrt_a));
    let (v_toro_full, v_asset_full) = if torosol_is_a { (v_a, v_b) } else { (v_b, v_a) };

    // Downshift equally to <= 63 bits: floor(v_toro) and ceil(v_asset) guarantee x <= x* strictly!
    let max_bits = core::cmp::max(v_toro_full.bits(), v_asset_full.bits());
    let shift = max_bits.saturating_sub(63);
    let v_toro = v_toro_full.shr(shift).as_u128().unwrap_or(0);
    if v_toro == 0 {
        return Ok(0);
    }
    let v_asset_floor = v_asset_full.shr(shift).as_u128().unwrap_or(0);
    let v_asset_has_rem = shift > 0 && v_asset_full.shr(shift).shl(shift) != Some(v_asset_full);
    let v_asset = v_asset_floor.saturating_add(u128::from(v_asset_has_rem));
    if v_asset == 0 {
        return Ok(avail_asset);
    }

    // Compute conservative `t_in_asset_ceil = ceil(avail_torosol / P)` where P = toroSOL per Asset.
    let t_in_asset_ceil: u128 = if avail_torosol == 0 {
        0
    } else {
        let sp2 = U256::mul_u128(sqrt_price, sqrt_price);
        if !torosol_is_a {
            let num = U256::from_u128_shl128(u128::from(avail_torosol));
            let Some((q, rem)) = num.div_rem(sp2) else {
                return Err(ToroError::MathOverflow.into());
            };
            let Some(q_u128) = q.as_u128() else {
                return Ok(0);
            };
            q_u128.saturating_add(u128::from(!rem.is_zero()))
        } else {
            let Some(prod) = sp2.checked_mul_u64(avail_torosol) else {
                return Ok(0);
            };
            let q_u128 = prod.shr(128).as_u128().unwrap_or(u128::MAX);
            let rem_nz = (prod.0[0] | prod.0[1]) != 0;
            q_u128.saturating_add(u128::from(rem_nz))
        }
    };

    // Exact rational integer floor: `x = floor((A * v_toro - T_in_asset_ceil * v_asset) / (v_toro + v_asset))`.
    let lhs = u128::from(avail_asset).saturating_mul(v_toro);
    let rhs = t_in_asset_ceil.saturating_mul(v_asset);
    if lhs <= rhs {
        return Ok(0);
    }
    let den = v_toro.saturating_add(v_asset);
    let x = lhs.wrapping_sub(rhs) / den.max(1);
    Ok(core::cmp::min(x, u128::from(avail_asset)) as u64)
}

/// Board #730 Anti-Flash-Loan / Anti-Sandwich TWAP Guard:
/// If `twap_ring` has a valid TWAP `sqrt_price_x64`, rejects permissionless `manage_liq`
/// whenever live Whirlpool spot diverges from TWAP by more than `max_spot_twap_dev_bps`!
/// Also returns the manipulation-proof anchor tick (using TWAP price when available, never raw
/// manipulable spot alone!).
#[inline(never)]
pub fn verify_spot_vs_twap_guard(
    ring: &PairTwapRing,
    window_secs: i64,
    spot_sqrt_price_x64: u128,
    spot_tick: i32,
    max_spot_twap_dev_bps: u16,
) -> Result<i32> {
    if let Some(ref_sp) = ring.reference_price_x64(window_secs) {
        let dev_bps = price_delta_bps(ref_sp, spot_sqrt_price_x64);
        require!(
            dev_bps <= u128::from(max_spot_twap_dev_bps),
            ToroError::SpotTwapDeviationExceeded
        );
        sqrt_price_x64_to_tick(ref_sp)
    } else {
        Ok(spot_tick)
    }
}

/// Board #730 0-Custody Principal Conservation Check:
/// Converts `(asset_amount, torosol_amount)` into common `toroSOL` value units using exact
/// on-chain floor `sqrt_price_x64`, verifying `post_value >= pre_value - max_fee_tolerance`
/// so ZERO principal can EVER leave PDA custody on any permissionless crank!
#[inline(never)]
pub fn compute_pda_floor_value_in_torosol(
    asset_amount: u64,
    torosol_amount: u64,
    floor_sqrt_price_x64: u128,
    torosol_is_a: bool,
) -> Result<u128> {
    // floor_price_B_per_A = floor_sqrt_price_x64^2 / 2^128
    let sp2 = U256::mul_u128(floor_sqrt_price_x64, floor_sqrt_price_x64);
    let asset_in_toro = if asset_amount == 0 {
        0u128
    } else if torosol_is_a {
        // price = Asset / toroSOL -> toroSOL = asset * 2^128 / sp^2
        let num = U256::from_u128_shl128(u128::from(asset_amount));
        let (q, _) = num.div_rem(sp2).ok_or(ToroError::MathOverflow)?;
        q.as_u128().ok_or(ToroError::MathOverflow)?
    } else {
        // price = toroSOL / Asset -> toroSOL = asset * sp^2 / 2^128
        let sp2_q64 = sp2.shr(64).as_u128().ok_or(ToroError::MathOverflow)?;
        let prod = U256::mul_u128(u128::from(asset_amount), sp2_q64).shr(64);
        prod.as_u128().ok_or(ToroError::MathOverflow)?
    };
    asset_in_toro
        .checked_add(u128::from(torosol_amount))
        .ok_or(ToroError::MathOverflow.into())
}

/// Converts a raw amount of `mint` on a Whirlpool `(target_wp.token_mint_a, target_wp.token_mint_b, target_wp.sqrt_price)`
/// into canonical 9-decimal `toroSOL` atoms using `pair_ref_sp` (fixing 6-dec vs 9-dec skew in `handle_graph`
/// and `collect_graph_edge_fees` with zero extra 256-bit code!).
#[inline(never)]
pub fn convert_pool_side_to_torosol(
    mint: &Address,
    amount: u64,
    asset_mint: &Address,
    pair_ref_sp: u128,
    torosol_is_a: bool,
    target_wp: &ParsedWhirlpool,
) -> Result<u64> {
    if amount == 0 {
        return Ok(0);
    }
    if addr_eq(mint, &TOROSOL_MINT) {
        return Ok(amount);
    }
    if addr_eq(mint, asset_mint) {
        let v = compute_pda_floor_value_in_torosol(amount, 0, pair_ref_sp, torosol_is_a)?;
        return Ok(u64::try_from(v).unwrap_or(u64::MAX));
    }
    // External counterparty quote: first convert to the pool's known side (`toroSOL` or `asset_mint`)
    // via `target_wp.sqrt_price`, then to `toroSOL` if the known side is `asset_mint`.
    let (known_mint, known_is_a) = if addr_eq(&target_wp.token_mint_a, &TOROSOL_MINT)
        || addr_eq(&target_wp.token_mint_a, asset_mint)
    {
        (target_wp.token_mint_a, true)
    } else {
        (target_wp.token_mint_b, false)
    };
    let in_known_u128 =
        compute_pda_floor_value_in_torosol(amount, 0, target_wp.sqrt_price, known_is_a)?;
    let in_known = u64::try_from(in_known_u128).unwrap_or(u64::MAX);
    if addr_eq(&known_mint, &TOROSOL_MINT) {
        Ok(in_known)
    } else {
        let v = compute_pda_floor_value_in_torosol(in_known, 0, pair_ref_sp, torosol_is_a)?;
        Ok(u64::try_from(v).unwrap_or(u64::MAX))
    }
}

/// Converts a `toroSOL`-denominated budget (`toro_budget` atoms) into raw token atoms of `mint`
/// using the exact inverse of `convert_pool_side_to_torosol`.
#[inline(never)]
pub fn convert_torosol_budget_to_side(
    mint: &Address,
    toro_budget: u64,
    asset_mint: &Address,
    pair_ref_sp: u128,
    torosol_is_a: bool,
    target_wp: &ParsedWhirlpool,
) -> Result<u64> {
    if toro_budget == 0 {
        return Ok(0);
    }
    if addr_eq(mint, &TOROSOL_MINT) {
        return Ok(toro_budget);
    }
    if addr_eq(mint, asset_mint) {
        // Inverse of asset -> toroSOL is simply flipping `torosol_is_a`!
        let v = compute_pda_floor_value_in_torosol(toro_budget, 0, pair_ref_sp, !torosol_is_a)?;
        return Ok(u64::try_from(v).unwrap_or(u64::MAX));
    }
    let (known_mint, known_is_a) = if addr_eq(&target_wp.token_mint_a, &TOROSOL_MINT)
        || addr_eq(&target_wp.token_mint_a, asset_mint)
    {
        (target_wp.token_mint_a, true)
    } else {
        (target_wp.token_mint_b, false)
    };
    let budget_in_known = if addr_eq(&known_mint, &TOROSOL_MINT) {
        toro_budget
    } else {
        let v = compute_pda_floor_value_in_torosol(toro_budget, 0, pair_ref_sp, !torosol_is_a)?;
        u64::try_from(v).unwrap_or(u64::MAX)
    };
    let in_ext =
        compute_pda_floor_value_in_torosol(budget_in_known, 0, target_wp.sqrt_price, !known_is_a)?;
    Ok(u64::try_from(in_ext).unwrap_or(u64::MAX))
}

/// Computes unreserved stranded balance inside a PDA ATA (`ata_bal - reserved - pending_add_liq`)
/// so `crank_60_40` auto-recovers 40% Auto-LP transfers sent prior to atomic crediting!
#[inline]
pub fn compute_stranded_surplus(ata_bal: u64, reserved: u64, pending_add_liq: u64) -> u64 {
    ata_bal.saturating_sub(reserved.saturating_add(pending_add_liq))
}

#[inline(never)]
pub fn verify_pda_floor_value_conservation(
    pre_asset: u64,
    pre_torosol: u64,
    post_asset: u64,
    post_torosol: u64,
    floor_sqrt_price_x64: u128,
    torosol_is_a: bool,
    max_t22_fee_tolerance_asset: u64,
    max_t22_fee_tolerance_torosol: u64,
) -> Result<()> {
    let pre_val = compute_pda_floor_value_in_torosol(
        pre_asset,
        pre_torosol,
        floor_sqrt_price_x64,
        torosol_is_a,
    )?;
    let post_val = compute_pda_floor_value_in_torosol(
        post_asset,
        post_torosol,
        floor_sqrt_price_x64,
        torosol_is_a,
    )?;
    let tol_val = compute_pda_floor_value_in_torosol(
        max_t22_fee_tolerance_asset,
        max_t22_fee_tolerance_torosol,
        floor_sqrt_price_x64,
        torosol_is_a,
    )?;
    require!(post_val.saturating_add(tol_val) >= pre_val, ToroError::CustodyViolation);
    Ok(())
}

// =============================================================================
// Section 4: Raw Pinocchio CPI Builders (Orca Whirlpool V2 + Token-2022 + StakePool)
// =============================================================================

/// Encodes Orca V2 `Option<RemainingAccountsInfo>` into a fixed stack buffer (zero heap alloc!).
#[inline(never)]
fn write_orca_remaining_info(buf: &mut [u8], pos: usize, hook_a_len: u8, hook_b_len: u8) -> usize {
    let slice_count: u32 = u32::from(hook_a_len > 0) + u32::from(hook_b_len > 0);
    if slice_count == 0 {
        buf[pos] = 0u8;
        pos + 1
    } else {
        buf[pos] = 1u8;
        buf[pos + 1..pos + 5].copy_from_slice(&slice_count.to_le_bytes());
        let mut cur = pos + 5;
        if hook_a_len > 0 {
            buf[cur] = ORCA_ACCOUNTS_TYPE_TRANSFER_HOOK_A;
            buf[cur + 1] = hook_a_len;
            cur += 2;
        }
        if hook_b_len > 0 {
            buf[cur] = ORCA_ACCOUNTS_TYPE_TRANSFER_HOOK_B;
            buf[cur + 1] = hook_b_len;
            cur += 2;
        }
        cur
    }
}

/// Sound Pinocchio raw CPI helper compatible with Anchor v2 `Account<T>` readonly PDA signers:
/// verifies every WRITABLE account has zero active Rust borrows (preventing aliasing), while
/// permitting readonly PDA authority signers (e.g. `managed_pair` with `writable == false`,
/// matching Anchor v2's `unchecked_invoke_signed_fixed` semantics!).
#[inline(never)]
fn invoke_raw_signed(
    program_id: &Address,
    accounts: &[&AccountView],
    writable: &[bool],
    signer_indices: &[usize],
    extra_remaining: &[AccountView],
    data: &[u8],
    signers: &[PSigner],
) -> Result<()> {
    let total = accounts.len() + extra_remaining.len();
    let mut metas = Vec::with_capacity(total);
    let mut cpi_accounts: Vec<CpiAccount> = Vec::with_capacity(total);
    for (i, (&acc, &w)) in accounts.iter().zip(writable.iter()).enumerate() {
        if w {
            // Ensure no active Rust borrow on any account the callee can mutate.
            acc.check_borrow_mut()?;
        }
        let is_signer = signer_indices.contains(&i) || acc.is_signer();
        metas.push(InstructionAccount::new(acc.address(), w, is_signer));
        let mut slot = core::mem::MaybeUninit::<CpiAccount>::uninit();
        CpiAccount::init_from_account_view(acc, &mut slot);
        cpi_accounts.push(unsafe { slot.assume_init() });
    }
    for acc in extra_remaining {
        if acc.is_writable() {
            acc.check_borrow_mut()?;
        }
        metas.push(InstructionAccount::new(
            acc.address(),
            acc.is_writable(),
            acc.is_signer(),
        ));
        let mut slot = core::mem::MaybeUninit::<CpiAccount>::uninit();
        CpiAccount::init_from_account_view(acc, &mut slot);
        cpi_accounts.push(unsafe { slot.assume_init() });
    }
    let ix = InstructionView {
        program_id,
        accounts: &metas,
        data,
    };
    unsafe {
        invoke_signed_unchecked(&ix, &cpi_accounts, signers);
    }
    Ok(())
}

/// Orca Whirlpool V2 `open_position_with_token_extensions` (creates PDA-owned T22 Position NFT).
/// Accounts: `[funder, owner, position, position_mint, position_token_account, whirlpool,
///            token_2022_program, system_program, associated_token_program, metadata_update_auth]`
#[inline(never)]
pub fn whirlpool_open_position_with_token_extensions(
    accounts: [&AccountView; 10],
    tick_lower_index: i32,
    tick_upper_index: i32,
    with_token_metadata: bool,
    signers: &[PSigner],
) -> Result<()> {
    let mut data = [0u8; 8 + 4 + 4 + 1];
    data[..8].copy_from_slice(&IX_OPEN_POSITION_WITH_TOKEN_EXTENSIONS);
    data[8..12].copy_from_slice(&tick_lower_index.to_le_bytes());
    data[12..16].copy_from_slice(&tick_upper_index.to_le_bytes());
    data[16] = u8::from(with_token_metadata);
    let w = [true, false, true, true, true, false, false, false, false, false];
    invoke_raw_signed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        &accounts,
        &w,
        &[0, 3],
        &[],
        &data,
        signers,
    )
}

/// Orca Whirlpool V2 `close_position_with_token_extensions`.
/// Accounts: `[position_authority, receiver, position, position_mint, position_token_account, token_2022_program]`
#[inline(never)]
pub fn whirlpool_close_position_with_token_extensions(
    accounts: [&AccountView; 6],
    signers: &[PSigner],
) -> Result<()> {
    let w = [false, true, true, true, true, false];
    invoke_raw_signed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        &accounts,
        &w,
        &[0],
        &[],
        &IX_CLOSE_POSITION_WITH_TOKEN_EXTENSIONS,
        signers,
    )
}

/// Orca Whirlpool V2 `update_fees_and_rewards`.
/// Accounts: `[whirlpool, position, tick_array_lower, tick_array_upper]`
#[inline(never)]
pub fn whirlpool_update_fees_and_rewards(accounts: [&AccountView; 4]) -> Result<()> {
    let w = [true, true, false, false];
    invoke_raw_signed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        &accounts,
        &w,
        &[],
        &[],
        &IX_UPDATE_FEES_AND_REWARDS,
        &[],
    )
}

/// Orca Whirlpool V2 `collect_fees_v2` (with optional TransferHook remaining accounts).
/// Accounts: `[whirlpool, position_authority, position, position_token_account, mint_a, mint_b,
///            owner_a, vault_a, owner_b, vault_b, token_program_a, token_program_b, memo]`
#[inline(never)]
pub fn whirlpool_collect_fees_v2(
    accounts: [&AccountView; 13],
    hook_a_len: u8,
    hook_b_len: u8,
    extra_remaining: &[AccountView],
    signers: &[PSigner],
) -> Result<()> {
    let mut data = [0u8; 20];
    data[..8].copy_from_slice(&IX_COLLECT_FEES_V2);
    let len = write_orca_remaining_info(&mut data, 8, hook_a_len, hook_b_len);
    let w = [
        false, false, true, false, false, false, true, true, true, true, false, false, false,
    ];
    invoke_raw_signed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        &accounts,
        &w,
        &[1],
        extra_remaining,
        &data[..len],
        signers,
    )
}

/// Orca Whirlpool V2 `increase_liquidity_v2` (with optional TransferHook remaining accounts).
/// Accounts: `[whirlpool, token_program_a, token_program_b, memo, position_authority, position,
///            position_token_account, mint_a, mint_b, owner_a, owner_b, vault_a, vault_b,
///            tick_array_lower, tick_array_upper]`
#[inline(never)]
pub fn whirlpool_increase_liquidity_v2(
    accounts: [&AccountView; 15],
    liquidity_amount: u128,
    token_max_a: u64,
    token_max_b: u64,
    hook_a_len: u8,
    hook_b_len: u8,
    extra_remaining: &[AccountView],
    signers: &[PSigner],
) -> Result<()> {
    let mut data = [0u8; 52];
    data[..8].copy_from_slice(&IX_INCREASE_LIQUIDITY_V2);
    data[8..24].copy_from_slice(&liquidity_amount.to_le_bytes());
    data[24..32].copy_from_slice(&token_max_a.to_le_bytes());
    data[32..40].copy_from_slice(&token_max_b.to_le_bytes());
    let len = write_orca_remaining_info(&mut data, 40, hook_a_len, hook_b_len);
    let w = [
        true, false, false, false, false, true, false, false, false, true, true, true, true, true,
        true,
    ];
    invoke_raw_signed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        &accounts,
        &w,
        &[4],
        extra_remaining,
        &data[..len],
        signers,
    )
}

/// Orca Whirlpool V2 `decrease_liquidity_v2` (with optional TransferHook remaining accounts).
/// Accounts: same 15 accounts as `increase_liquidity_v2`.
#[inline(never)]
pub fn whirlpool_decrease_liquidity_v2(
    accounts: [&AccountView; 15],
    liquidity_amount: u128,
    token_min_a: u64,
    token_min_b: u64,
    hook_a_len: u8,
    hook_b_len: u8,
    extra_remaining: &[AccountView],
    signers: &[PSigner],
) -> Result<()> {
    let mut data = [0u8; 52];
    data[..8].copy_from_slice(&IX_DECREASE_LIQUIDITY_V2);
    data[8..24].copy_from_slice(&liquidity_amount.to_le_bytes());
    data[24..32].copy_from_slice(&token_min_a.to_le_bytes());
    data[32..40].copy_from_slice(&token_min_b.to_le_bytes());
    let len = write_orca_remaining_info(&mut data, 40, hook_a_len, hook_b_len);
    let w = [
        true, false, false, false, false, true, false, false, false, true, true, true, true, true,
        true,
    ];
    invoke_raw_signed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        &accounts,
        &w,
        &[4],
        extra_remaining,
        &data[..len],
        signers,
    )
}

/// Orca Whirlpool V2 `reposition_liquidity_v2` (in-place range move, 0% T22 churn on unchanged tokens!).
/// Accounts: `[whirlpool, token_program_a, token_program_b, memo, position_authority, funder,
///            position, position_token_account, mint_a, mint_b, owner_a, owner_b, vault_a, vault_b,
///            existing_ta_lower, existing_ta_upper, new_ta_lower, new_ta_upper, system_program]`
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub fn whirlpool_reposition_liquidity_v2(
    accounts: [&AccountView; 19],
    new_tick_lower_index: i32,
    new_tick_upper_index: i32,
    new_liquidity_amount: u128,
    existing_range_token_min_a: u64,
    existing_range_token_min_b: u64,
    new_range_token_max_a: u64,
    new_range_token_max_b: u64,
    hook_a_len: u8,
    hook_b_len: u8,
    extra_remaining: &[AccountView],
    signers: &[PSigner],
) -> Result<()> {
    let mut data = [0u8; 80];
    data[..8].copy_from_slice(&IX_REPOSITION_LIQUIDITY_V2);
    data[8..12].copy_from_slice(&new_tick_lower_index.to_le_bytes());
    data[12..16].copy_from_slice(&new_tick_upper_index.to_le_bytes());
    data[16] = 0u8; // RepositionLiquidityMethod::ByLiquidity
    data[17..33].copy_from_slice(&new_liquidity_amount.to_le_bytes());
    data[33..41].copy_from_slice(&existing_range_token_min_a.to_le_bytes());
    data[41..49].copy_from_slice(&existing_range_token_min_b.to_le_bytes());
    data[49..57].copy_from_slice(&new_range_token_max_a.to_le_bytes());
    data[57..65].copy_from_slice(&new_range_token_max_b.to_le_bytes());
    let len = write_orca_remaining_info(&mut data, 65, hook_a_len, hook_b_len);
    let w = [
        true, false, false, false, false, true, true, false, false, false, true, true, true, true,
        true, true, true, true, false,
    ];
    invoke_raw_signed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        &accounts,
        &w,
        &[4, 5],
        extra_remaining,
        &data[..len],
        signers,
    )
}

/// Orca Whirlpool `set_fee_rate` (hundredths of a bp: `100 = 1 bp`, max `60_000 = 600 bps`).
/// Accounts: `[whirlpools_config, whirlpool, fee_authority]`
#[inline(never)]
pub fn whirlpool_set_fee_rate(
    accounts: [&AccountView; 3],
    fee_rate: u16,
    signers: &[PSigner],
) -> Result<()> {
    require!(fee_rate <= MAX_WHIRLPOOL_FEE_RATE, ToroError::InvalidBps);
    let mut data = [0u8; 10];
    data[..8].copy_from_slice(&IX_SET_FEE_RATE);
    data[8..10].copy_from_slice(&fee_rate.to_le_bytes());
    let w = [false, true, false];
    invoke_raw_signed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        &accounts,
        &w,
        &[2],
        &[],
        &data,
        signers,
    )
}

/// Orca Whirlpool V2 `swap_v2` — exported `pub` for `@router-dev`'s `route_via_torosol_pool`!
/// Accounts: `[token_program_a, token_program_b, memo, token_authority, whirlpool, mint_a, mint_b,
///            owner_a, vault_a, owner_b, vault_b, tick_array_0, tick_array_1, tick_array_2, oracle]`
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub fn whirlpool_swap_v2(
    accounts: [&AccountView; 15],
    amount: u64,
    other_amount_threshold: u64,
    sqrt_price_limit: u128,
    amount_specified_is_input: bool,
    a_to_b: bool,
    hook_a_len: u8,
    hook_b_len: u8,
    extra_remaining: &[AccountView],
    signers: &[PSigner],
) -> Result<()> {
    let mut data = [0u8; 56];
    data[..8].copy_from_slice(&IX_SWAP_V2);
    data[8..16].copy_from_slice(&amount.to_le_bytes());
    data[16..24].copy_from_slice(&other_amount_threshold.to_le_bytes());
    data[24..40].copy_from_slice(&sqrt_price_limit.to_le_bytes());
    data[40] = u8::from(amount_specified_is_input);
    data[41] = u8::from(a_to_b);
    let len = write_orca_remaining_info(&mut data, 42, hook_a_len, hook_b_len);
    let w = [
        false, false, false, false, true, false, false, true, true, true, true, true, true, true,
        true,
    ];
    invoke_raw_signed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        &accounts,
        &w,
        &[3],
        extra_remaining,
        &data[..len],
        signers,
    )
}

/// Token-2022 `HarvestWithheldTokensToMint` (`[26, 4]`, permissionless!).
#[inline(never)]
pub fn t22_harvest_withheld_to_mint(mint: &AccountView, sources: &[AccountView]) -> Result<()> {
    if sources.is_empty() {
        return Ok(());
    }
    let data = [26u8, 4u8];
    invoke_raw_signed(&TOKEN_2022_PROGRAM_ID, &[mint], &[true], &[], sources, &data, &[])
}

/// Token-2022 `WithdrawWithheldTokensFromMint` (`[26, 2]`).
#[inline(never)]
pub fn t22_withdraw_withheld_from_mint(
    mint: &AccountView,
    destination: &AccountView,
    authority: &AccountView,
    signers: &[PSigner],
) -> Result<()> {
    let data = [26u8, 2u8];
    let accounts = [mint, destination, authority];
    let w = [true, true, false];
    invoke_raw_signed(&TOKEN_2022_PROGRAM_ID, &accounts, &w, &[2], &[], &data, signers)
}

/// SPL Token / Token-2022 `Burn` (tag `8`).
#[inline(never)]
pub fn token_burn_raw(
    token_program: &Address,
    source_ata: &AccountView,
    mint: &AccountView,
    authority: &AccountView,
    amount: u64,
    signers: &[PSigner],
) -> Result<()> {
    if amount == 0 {
        return Ok(());
    }
    let mut data = [0u8; 9];
    data[0] = 8; // TokenInstruction::Burn
    data[1..9].copy_from_slice(&amount.to_le_bytes());
    let accounts = [source_ata, mint, authority];
    let w = [true, true, false];
    invoke_raw_signed(token_program, &accounts, &w, &[2], &[], &data, signers)
}

/// SPL Token / Token-2022 `TransferChecked` (tag `12`).
#[inline(never)]
pub fn token_transfer_checked_raw(
    token_program: &Address,
    source: &AccountView,
    mint: &AccountView,
    dest: &AccountView,
    authority: &AccountView,
    amount: u64,
    decimals: u8,
    signers: &[PSigner],
) -> Result<()> {
    if amount == 0 {
        return Ok(());
    }
    let mut data = [0u8; 10];
    data[0] = 12; // TokenInstruction::TransferChecked
    data[1..9].copy_from_slice(&amount.to_le_bytes());
    data[9] = decimals;
    let accounts = [source, mint, dest, authority];
    let w = [true, false, true, false];
    invoke_raw_signed(token_program, &accounts, &w, &[3], &[], &data, signers)
}

/// SPL/Sanctum StakePool `WithdrawSol` (tag `16`).
#[inline(never)]
pub fn stake_pool_withdraw_sol_raw(
    stake_pool_program: &Address,
    accounts: [&AccountView; 12],
    pool_tokens: u64,
    signers: &[PSigner],
) -> Result<()> {
    require!(
        is_pinned_stake_pool_program(stake_pool_program),
        ToroError::InvalidStakePoolProgram
    );
    let mut data = [0u8; 9];
    data[0] = 16; // StakePoolInstruction::WithdrawSol
    data[1..9].copy_from_slice(&pool_tokens.to_le_bytes());
    let w = [
        true, false, false, true, true, true, true, true, false, false, false, false,
    ];
    invoke_raw_signed(stake_pool_program, &accounts, &w, &[2], &[], &data, signers)
}

/// SPL/Sanctum StakePool `DepositSol` (tag `14`).
#[inline(never)]
pub fn stake_pool_deposit_sol_raw(
    stake_pool_program: &Address,
    accounts: [&AccountView; 10],
    lamports: u64,
    signers: &[PSigner],
) -> Result<()> {
    require!(
        is_pinned_stake_pool_program(stake_pool_program),
        ToroError::InvalidStakePoolProgram
    );
    let mut data = [0u8; 9];
    data[0] = 14; // StakePoolInstruction::DepositSol
    data[1..9].copy_from_slice(&lamports.to_le_bytes());
    let w = [true, false, true, true, true, true, true, true, false, false];
    invoke_raw_signed(stake_pool_program, &accounts, &w, &[3], &[], &data, signers)
}

// =============================================================================
// Section 5: Instruction Parameter Structs (Anchor v2 Wincode-Clean)
// =============================================================================

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, Debug)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct BootstrapPairArgs {
    pub pair_kind: u8,
    pub aggro_preset: u8,
    pub whirlpool_fee_mode: u8,
    pub burn_split_mode: u8,
    pub burn_bps: u16,
    pub creator_harvest_bps: u16,
    pub crank_tip_bps: u16,
    pub lower_width_ticks: i32,
    pub upper_width_ticks: i32,
    pub hysteresis_ticks: i32,
    pub min_rebalance_slots: u64,
    pub slot_ref_min_amount: u64,
    pub min_harvest_threshold: u64,
    pub max_spot_twap_dev_bps: u16,
    pub flags: u32,
    pub sol_bridge_bump: u8,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, Debug)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct CreatorTuneLeversArgs {
    pub new_whirlpool_fee_bps: Option<u16>,
    pub new_whirlpool_min_bps: Option<u16>,
    pub new_whirlpool_max_bps: Option<u16>,
    pub new_whirlpool_mode: Option<u8>,
    pub new_burn_bps: Option<u16>,
    pub new_burn_mode: Option<u8>,
    /// Creator may lower or tune within `<= MAX_CREATOR_HARVEST_BPS (2000)` (never above cap!).
    pub new_creator_harvest_bps: Option<u16>,
    pub new_crank_tip_bps: Option<u16>,
}

// =============================================================================
// Section 6: Anchor v2 Instruction Contexts & Handlers (`#[discrim = 20..=29]`)
// =============================================================================

// -----------------------------------------------------------------------------
// [20] bootstrap_mandatory_torosol_pool
// -----------------------------------------------------------------------------

#[event_cpi]
#[derive(Accounts)]
pub struct BootstrapMandatoryToroSolPool {
    #[account(mut)]
    pub payer: Signer,
    /// Creator authority ONLY for bounded `FeeLever` tuning (renounceable; ZERO custody!).
    pub creator: UncheckedAccount,
    #[account(mut, seeds = [PROTOCOL_CONFIG_SEED], bump = config.bump)]
    pub config: Account<ProtocolConfig>,
    /// Launched LST mint (`StakePoolLst`) or wrapped T22 mint (`WrappedAsset`).
    pub asset_mint: UncheckedAccount,
    /// Backing StakePool (owned by pinned SPL-family program) OR `WrapVault` (owned by `crate::ID`).
    pub backing_account: UncheckedAccount,
    /// Canonical `toroSOL` StakePool (for exact initial floor NAV).
    pub torosol_stake_pool: UncheckedAccount,
    /// Orca Whirlpool (`whirLbMi...`) — strictly verified to pair `asset_mint / TOROSOL_MINT`!
    pub whirlpool: UncheckedAccount,
    /// Orca Position account (216 bytes) owned by `ORCA_WHIRLPOOL_PROGRAM_ID`.
    pub position: UncheckedAccount,
    /// Position Token-2022 ATA — MUST be owned 100% by `managed_pair` PDA (`amount == 1`, zero delegate/close_auth!).
    pub position_token_account: UncheckedAccount,
    /// `managed_pair` PDA's Asset ATA (0-custody verified!).
    pub pair_asset_ata: UncheckedAccount,
    /// `managed_pair` PDA's `toroSOL` ATA (0-custody verified!).
    pub pair_torosol_ata: UncheckedAccount,
    /// Creator's Asset ATA for optional `creator_harvest_bps` (can be `pair_asset_ata` if `creator_harvest_bps == 0`).
    pub creator_fee_asset_ata: UncheckedAccount,
    /// Creator's `toroSOL` ATA for optional `creator_harvest_bps`.
    pub creator_fee_torosol_ata: UncheckedAccount,
    #[account(
        init,
        payer = payer,
        seeds = [MANAGED_PAIR_SEED, asset_mint.address().as_ref()],
        bump,
    )]
    pub managed_pair: Account<ManagedPair>,
    pub system_program: Program<System>,
}

/// Compact helper verifying `wp.whirlpools_config` is approved for `disc 20` bootstrap (v2.3).
#[inline(never)]
fn verify_bootstrap_config(
    wp_cfg: &Address,
    pair_key: &Address,
    rem: &[AccountView],
) -> Result<()> {
    if addr_eq(wp_cfg, &EMPIRE_DEFAULT_ORCA_CONFIG)
        || addr_eq(wp_cfg, &ORCA_MAINNET_WHIRLPOOLS_CONFIG)
    {
        return Ok(());
    }
    for acc in rem {
        if addr_eq(acc.address(), wp_cfg) {
            if is_empire_12nq_whirlpools_config(acc) {
                return Ok(());
            }
            if acc.owned_by(&ORCA_WHIRLPOOL_PROGRAM_ID) {
                if let Ok(d) = acc.try_borrow() {
                    if d.len() >= 106
                        && d[0..8] == WHIRLPOOLS_CONFIG_DISC
                        && addr_eq(&read_addr(&d, 8), pair_key)
                    {
                        return Ok(());
                    }
                }
            }
        }
    }
    Err(ToroError::InvalidPool.into())
}

/// Compact helper verifying `PairKind::StakePoolLst` anti-squatting creator auth (v2.3 #1144/#1153).
#[inline(never)]
fn verify_lst_bootstrap_creator(
    asset_mint_key: &Address,
    sp_manager: &Address,
    creator_key: &Address,
    payer_key: &Address,
    creator_harvest_bps: u16,
    rem: &[AccountView],
) -> Result<()> {
    let (expected_lst_pda, _) = Address::find_program_address(
        &[crate::state::LAUNCHED_LST_SEED, asset_mint_key.as_ref()],
        &crate::ID,
    );
    let expected_auth = if addr_eq(sp_manager, &expected_lst_pda) {
        let mut found: Option<Address> = None;
        for acc in rem {
            if addr_eq(acc.address(), &expected_lst_pda) && acc.owned_by(&crate::ID) {
                let d = acc.try_borrow()?;
                if d.len() != 8 + core::mem::size_of::<crate::state::LaunchedLst>()
                    || &d[..8] != crate::state::LaunchedLst::DISCRIMINATOR
                {
                    return Err(ToroError::Unauthorized.into());
                }
                let lst_mint = read_addr(&d, 8 + core::mem::offset_of!(crate::state::LaunchedLst, mint));
                if !addr_eq(&lst_mint, asset_mint_key) {
                    return Err(ToroError::InvalidMint.into());
                }
                found = Some(read_addr(
                    &d,
                    8 + core::mem::offset_of!(crate::state::LaunchedLst, creator),
                ));
                break;
            }
        }
        found.ok_or(ToroError::Unauthorized)?
    } else {
        if addr_eq(sp_manager, &Address::default()) {
            return Err(ToroError::Unauthorized.into());
        }
        *sp_manager
    };
    if !addr_eq(&expected_auth, &Address::default()) {
        if addr_eq(creator_key, &expected_auth)
            || (addr_eq(creator_key, &Address::default()) && addr_eq(payer_key, &expected_auth))
        {
            Ok(())
        } else {
            Err(ToroError::Unauthorized.into())
        }
    } else if addr_eq(creator_key, &Address::default()) && creator_harvest_bps == 0 {
        Ok(())
    } else {
        Err(ToroError::Unauthorized.into())
    }
}

pub fn handle_bootstrap_mandatory_torosol_pool(
    ctx: &mut Context<BootstrapMandatoryToroSolPool>,
    args: BootstrapPairArgs,
) -> Result<()> {
    let pair_kind = PairKind::from_u8(args.pair_kind)?;
    let preset = PairAggroPreset::from_u8(args.aggro_preset)?;
    let wp_mode = match args.whirlpool_fee_mode {
        0 => FeeLeverMode::CreatorSet,
        1 => FeeLeverMode::AutoTwap,
        2 => FeeLeverMode::Hybrid,
        _ => return Err(ToroError::InvalidBps.into()),
    };
    let burn_mode = match args.burn_split_mode {
        0 => FeeLeverMode::CreatorSet,
        1 => FeeLeverMode::AutoTwap,
        2 => FeeLeverMode::Hybrid,
        _ => return Err(ToroError::InvalidBps.into()),
    };

    // 1. Validate anti-honeypot fee bounds & 60/40 defaults
    let burn_bps = if args.burn_bps == 0 {
        DEFAULT_BURN_SHARE_BPS
    } else {
        args.burn_bps
    };
    require!(
        (MIN_BURN_SHARE_BPS..=MAX_BURN_SHARE_BPS).contains(&burn_bps),
        ToroError::InvalidBps
    );
    require!(args.creator_harvest_bps <= MAX_CREATOR_HARVEST_BPS, ToroError::InvalidBps);
    require!(args.crank_tip_bps <= MAX_CRANK_TIP_BPS, ToroError::InvalidBps);
    let protocol_fee_floor = ctx.accounts.config.protocol_fee_bps;
    let total_pre = protocol_fee_floor
        .checked_add(args.crank_tip_bps)
        .and_then(|v| v.checked_add(args.creator_harvest_bps))
        .ok_or(ToroError::InvalidBps)?;
    require!(total_pre <= MAX_PRE_SPLIT_BPS, ToroError::InvalidBps);

    // 2. STRICT mandatory `Asset / toroSOL` Orca Whirlpool verification
    let asset_mint_key = *ctx.accounts.asset_mint.address();
    let wp = parse_whirlpool(ctx.accounts.whirlpool.account())?;
    let torosol_is_a = verify_mandatory_torosol_whirlpool(&wp, &asset_mint_key)?;
    let ts = i32::from(wp.tick_spacing);
    require!(
        ts > 0
            && args.lower_width_ticks > 0
            && args.upper_width_ticks > 0
            && args.lower_width_ticks % ts == 0
            && args.upper_width_ticks % ts == 0
            && args.hysteresis_ticks >= ts,
        ToroError::InvalidBps
    );

    // 3. Verify backing account matches declared PairKind (`StakePoolLst` vs `WrappedAsset`)
    let backing_owner = *ctx.accounts.backing_account.account().owner();
    require!(
        addr_eq(ctx.accounts.torosol_stake_pool.address(), &ctx.accounts.config.torosol_stake_pool)
            && addr_eq(ctx.accounts.torosol_stake_pool.address(), &TOROSOL_STAKE_POOL),
        ToroError::MustPairWithToroSol
    );
    let toro_nav = parse_stake_pool_nav(ctx.accounts.torosol_stake_pool.account())?;
    require!(
        addr_eq(&toro_nav.pool_mint, &TOROSOL_MINT),
        ToroError::MustPairWithToroSol
    );

    let clock = Clock::get()?;
    let (asset_supply, asset_decimals, _, _) =
        parse_mint_supply_and_fee(ctx.accounts.asset_mint.account(), clock.epoch)?;

    let creator_key = *ctx.accounts.creator.address();
    let pair_key = *ctx.accounts.managed_pair.account().address();

    // v2.3 (#1144/#1153): Require an approved Orca WhirlpoolsConfig to block rogue-config squatting!
    verify_bootstrap_config(&wp.whirlpools_config, &pair_key, ctx.remaining_accounts())?;

    let (initial_floor_tick, initial_backing_ratio_x64) = match pair_kind {
        PairKind::StakePoolLst => {
            let asset_nav = parse_stake_pool_nav(ctx.accounts.backing_account.account())?;
            require!(
                addr_eq(&asset_nav.pool_mint, &asset_mint_key),
                ToroError::MustPairWithToroSol
            );
            let payer_key = *ctx.accounts.payer.address();
            verify_lst_bootstrap_creator(
                &asset_mint_key,
                &asset_nav.manager,
                &creator_key,
                &payer_key,
                args.creator_harvest_bps,
                ctx.remaining_accounts(),
            )?;
            let (num, den) = compute_stake_pool_floor_ratio(
                asset_nav.total_lamports,
                asset_nav.pool_token_supply,
                toro_nav.total_lamports,
                toro_nav.pool_token_supply,
                torosol_is_a,
            )?;
            let sp = ratio_to_sqrt_price_x64(num, den)?;
            (sqrt_price_x64_to_tick(sp)?, sp)
        }
        PairKind::WrappedAsset => {
            let (unwrapped_mint, expected_escrow, vault_creator, vault_last_ratio_x64) =
                parse_verified_wrap_vault(ctx.accounts.backing_account.account(), &asset_mint_key)?;
            // Anti-squatting (Audit #768 HIGH #5): if WrapVault has a live creator, require match!
            if !addr_eq(&vault_creator, &Address::default()) {
                require!(
                    addr_eq(&creator_key, &vault_creator),
                    ToroError::Unauthorized
                );
            }
            // Wave A P2-7 (#924): Compute live `escrow / supply` Q64 whenever `wrapped_escrow` is
            // passed in `remaining_accounts` (fallback: live `WrapVault.twap_ring.last_price_x64`!).
            let rem = ctx.remaining_accounts();
            let mut live_pair: Option<(i32, u128)> = None;
            if asset_supply > 0 {
                for acc in rem {
                    if addr_eq(acc.address(), &expected_escrow) {
                        let esc = parse_token_account(acc)?;
                        require!(
                            addr_eq(&esc.mint, &unwrapped_mint),
                            ToroError::InvalidMint
                        );
                        if esc.amount > 0 {
                            live_pair = Some(compute_wrapped_floor_tick(
                                &unwrapped_mint,
                                esc.amount,
                                asset_supply,
                                Some((toro_nav.total_lamports, toro_nav.pool_token_supply)),
                                0,
                                wp.tick_current_index,
                                wp.tick_current_index,
                                torosol_is_a,
                            )?);
                        }
                        break;
                    }
                }
            }
            live_pair.unwrap_or((wp.tick_current_index, vault_last_ratio_x64.max(Q64)))
        }
    };

    // Anti-squatting creator signer & fee-ATA validation (Audit #768 HIGH #5)
    if !addr_eq(&creator_key, &Address::default()) {
        require!(
            ctx.accounts.creator.is_signer()
                || addr_eq(ctx.accounts.payer.address(), &creator_key),
            ToroError::Unauthorized
        );
    } else {
        require!(args.creator_harvest_bps == 0, ToroError::InvalidBps);
    }

    // 4. STRICT 0-custody PDA ownership verification on Position NFT + pair vault ATAs!
    let pos = parse_position(ctx.accounts.position.account())?;
    require!(
        addr_eq(&pos.whirlpool, ctx.accounts.whirlpool.address()),
        ToroError::MustPairWithToroSol
    );
    // Reject 0-liquidity squatting positions!
    require!(pos.liquidity > 0, ToroError::InsufficientLiquidity);
    let pos_ata = parse_token_account(ctx.accounts.position_token_account.account())?;
    verify_zero_custody_token_account(&pos_ata, &pair_key, &pos.position_mint)?;
    require!(pos_ata.amount == 1, ToroError::Unauthorized);

    let asset_ata = parse_token_account(ctx.accounts.pair_asset_ata.account())?;
    verify_zero_custody_token_account(&asset_ata, &pair_key, &asset_mint_key)?;

    let toro_ata = parse_token_account(ctx.accounts.pair_torosol_ata.account())?;
    verify_zero_custody_token_account(&toro_ata, &pair_key, &TOROSOL_MINT)?;

    // Validate creator fee ATAs so crank_60_40 can NEVER be DoS'd by bogus creator ATAs!
    let creator_asset_is_pair = addr_eq(
        ctx.accounts.creator_fee_asset_ata.address(),
        ctx.accounts.pair_asset_ata.address(),
    );
    let creator_toro_is_pair = addr_eq(
        ctx.accounts.creator_fee_torosol_ata.address(),
        ctx.accounts.pair_torosol_ata.address(),
    );
    if args.creator_harvest_bps > 0 {
        require!(!creator_asset_is_pair && !creator_toro_is_pair, ToroError::DuplicateAccount);
    }
    if !creator_asset_is_pair {
        let ca = parse_token_account(ctx.accounts.creator_fee_asset_ata.account())?;
        require!(
            ca.state == 1
                && addr_eq(&ca.mint, &asset_mint_key)
                && addr_eq(&ca.owner, &creator_key),
            ToroError::InvalidTokenAccount
        );
    }
    if !creator_toro_is_pair {
        let ct = parse_token_account(ctx.accounts.creator_fee_torosol_ata.account())?;
        require!(
            ct.state == 1
                && addr_eq(&ct.mint, &TOROSOL_MINT)
                && addr_eq(&ct.owner, &creator_key),
            ToroError::InvalidTokenAccount
        );
    }

    // Verify WhirlpoolsConfig.fee_authority == managed_pair PDA before granting PAIR_FLAG_HAS_FEE_AUTHORITY!
    if (args.flags & PAIR_FLAG_HAS_FEE_AUTHORITY) != 0 {
        let rem = ctx.remaining_accounts();
        require!(!rem.is_empty(), ToroError::Unauthorized);
        let wc = &rem[0];
        require!(
            addr_eq(wc.address(), &wp.whirlpools_config)
                && wc.owned_by(&ORCA_WHIRLPOOL_PROGRAM_ID),
            ToroError::Unauthorized
        );
        let wc_data = wc.try_borrow()?;
        require!(
            wc_data.len() >= 106 && wc_data[0..8] == WHIRLPOOLS_CONFIG_DISC,
            ToroError::Unauthorized
        );
        let fee_auth = read_addr(&wc_data, 8);
        require!(
            addr_eq(&fee_auth, &pair_key),
            ToroError::Unauthorized
        );
    }

    // 5. Initialize FeeLevers, 16-slot TWAP ring, and PR #1508 SlotReferenceFeeConfig
    let wp_lever = PairFeeLever::lp_from_preset(preset, wp_mode);
    wp_lever.validate(1, MAX_WHIRLPOOL_FEE_BPS)?;
    let burn_lever = PairFeeLever::burn_split_default(burn_bps, preset, burn_mode)?;
    burn_lever.validate(MIN_BURN_SHARE_BPS, MAX_BURN_SHARE_BPS)?;
    let slot_ref_cfg = PairSlotRefConfig::from_preset(preset, args.slot_ref_min_amount);
    slot_ref_cfg.validate()?;

    // Populate ManagedPair in-place (zero-copy — NEVER copy struct onto SBF stack!)
    let pair = &mut ctx.accounts.managed_pair;
    pair.twap_ring
        .init(clock.unix_timestamp, clock.slot, wp.sqrt_price);
    pair.whirlpool_fee_lever = wp_lever;
    pair.burn_split_lever = burn_lever;
    pair.slot_ref_config = slot_ref_cfg;
    pair.last_backing_ratio_x64 = u128_to_limbs(initial_backing_ratio_x64);
    pair.min_rebalance_slots = if args.min_rebalance_slots == 0 {
        DEFAULT_MIN_REBALANCE_SLOTS
    } else {
        args.min_rebalance_slots
    };
    pair.last_rebalance_slot = clock.slot;
    pair.rebalance_count = 0;
    pair.crank_count = 0;
    pair.total_asset_burned = 0;
    pair.total_torosol_burned = 0;
    pair.total_liq_added_asset = 0;
    pair.total_liq_added_torosol = 0;
    pair.pending_add_liq_asset = 0;
    pair.pending_add_liq_torosol = 0;
    pair.pending_protocol_sink_asset = 0;
    pair.pending_slot_ref_asset = 0;
    pair.pending_slot_ref_torosol = 0;
    pair.total_creator_harvested_asset = 0;
    pair.total_creator_harvested_torosol = 0;
    pair.vault_slot_ref_slot = 0;
    pair.vault_slot_ref_count = 0;
    pair.vault_window = 0;
    pair.vault_window_count = 0;
    pair.min_harvest_threshold = args.min_harvest_threshold;
    pair.min_crank_cooldown_secs = DEFAULT_MIN_CRANK_COOLDOWN_SECS;
    pair.last_rebalance_ts = clock.unix_timestamp;
    pair.keeper_bounty_pool_asset = 0;
    pair.keeper_bounty_pool_torosol = 0;
    pair.depth_allocated_total = 0;
    pair.width_allocated_total = 0;
    pair.min_expand_surplus = if args.min_harvest_threshold > 0 {
        args.min_harvest_threshold
    } else {
        DEFAULT_MIN_EXPAND_SURPLUS
    };

    pair.tick_lower = pos.tick_lower_index;
    pair.tick_upper = pos.tick_upper_index;
    pair.lower_width_ticks = args.lower_width_ticks;
    pair.upper_width_ticks = args.upper_width_ticks;
    pair.hysteresis_ticks = args.hysteresis_ticks;
    pair.last_floor_tick = initial_floor_tick;
    pair.tick_spacing_i32 = ts;
    pair.flags = args.flags;

    pair.tick_spacing = wp.tick_spacing;
    pair.creator_harvest_bps = args.creator_harvest_bps;
    pair.crank_tip_bps = args.crank_tip_bps;
    pair.protocol_fee_bps_floor = protocol_fee_floor;
    pair.max_spot_twap_dev_bps = if args.max_spot_twap_dev_bps == 0 {
        DEFAULT_MAX_SPOT_TWAP_DEV_BPS
    } else {
        args.max_spot_twap_dev_bps.min(1_000)
    };
    pair.inventory_imbalance_bps = DEFAULT_INVENTORY_IMBALANCE_BPS;
    pair.keeper_bounty_bps = KEEPER_BOUNTY_RESERVE_BPS;
    pair.bridge_edges_count = 0;

    pair.asset_mint = asset_mint_key;
    pair.torosol_mint = TOROSOL_MINT;
    pair.backing_account = *ctx.accounts.backing_account.address();
    pair.backing_program = backing_owner;
    pair.whirlpool = *ctx.accounts.whirlpool.address();
    pair.whirlpools_config = wp.whirlpools_config;
    pair.token_vault_a = wp.token_vault_a;
    pair.token_vault_b = wp.token_vault_b;
    pair.position = *ctx.accounts.position.address();
    pair.position_mint = pos.position_mint;
    pair.position_token_account = *ctx.accounts.position_token_account.address();
    pair.pair_asset_ata = *ctx.accounts.pair_asset_ata.address();
    pair.pair_torosol_ata = *ctx.accounts.pair_torosol_ata.address();
    pair.creator = *ctx.accounts.creator.address();
    pair.creator_fee_asset_ata = *ctx.accounts.creator_fee_asset_ata.address();
    pair.creator_fee_torosol_ata = *ctx.accounts.creator_fee_torosol_ata.address();
    pair.pair_kind = pair_kind as u8;
    pair.torosol_is_a = u8::from(torosol_is_a);
    pair.asset_decimals = asset_decimals;
    pair.bump = ctx.bumps.managed_pair;
    pair.sol_bridge_bump = args.sol_bridge_bump;
    pair.graph_expand_enabled = if (args.flags & PAIR_FLAG_DISABLE_GRAPH_EXPAND) != 0 {
        0
    } else {
        u8::from(
            preset == PairAggroPreset::MostAggro
                || (args.flags & PAIR_FLAG_ENABLE_GRAPH_EXPAND) != 0,
        )
    };
    pair._pad = [0u8; 2];

    ctx.accounts.config.total_managed_pairs = ctx
        .accounts
        .config
        .total_managed_pairs
        .saturating_add(1);

    let ev = ManagedPairBootstrapped {
        managed_pair: pair_key,
        asset_mint: asset_mint_key,
        whirlpool: *ctx.accounts.whirlpool.address(),
        pair_kind: pair_kind as u8,
        torosol_is_a: u8::from(torosol_is_a),
        tick_lower: pos.tick_lower_index,
        tick_upper: pos.tick_upper_index,
        burn_bps,
        creator_harvest_bps: args.creator_harvest_bps,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// -----------------------------------------------------------------------------
// [21] crank_60_40 — Permissionless 0-Custody 60% BURN / 40% ADD LIQ + burnt-toroSOL Sink
// -----------------------------------------------------------------------------

#[event_cpi]
#[derive(Accounts)]
pub struct Crank6040 {
    /// Any permissionless caller.
    pub caller: Signer,
    #[account(mut, seeds = [PROTOCOL_CONFIG_SEED], bump = config.bump)]
    pub config: Account<ProtocolConfig>,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
    #[account(mut)]
    pub asset_mint: UncheckedAccount,
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    #[account(mut)]
    pub whirlpool: UncheckedAccount,
    #[account(mut)]
    pub position: UncheckedAccount,
    pub position_token_account: UncheckedAccount,
    #[account(mut)]
    pub pair_asset_ata: UncheckedAccount,
    #[account(mut)]
    pub pair_torosol_ata: UncheckedAccount,
    #[account(mut)]
    pub token_vault_a: UncheckedAccount,
    #[account(mut)]
    pub token_vault_b: UncheckedAccount,
    #[account(mut)]
    pub tick_array_lower: UncheckedAccount,
    #[account(mut)]
    pub tick_array_upper: UncheckedAccount,
    /// Caller's optional tip ATA for `asset_mint` (used only when `crank_tip_bps > 0`).
    #[account(mut)]
    pub caller_tip_asset_ata: UncheckedAccount,
    /// Caller's optional tip ATA for `toroSOL` (used only when `crank_tip_bps > 0`).
    #[account(mut)]
    pub caller_tip_torosol_ata: UncheckedAccount,
    /// Creator's pinned Asset fee ATA (used only when `creator != default && creator_harvest_bps > 0`).
    #[account(mut)]
    pub creator_fee_asset_ata: UncheckedAccount,
    /// Creator's pinned `toroSOL` fee ATA.
    #[account(mut)]
    pub creator_fee_torosol_ata: UncheckedAccount,
    pub token_program_a: UncheckedAccount,
    pub token_program_b: UncheckedAccount,
    pub memo_program: UncheckedAccount,
    pub orca_program: UncheckedAccount,
}

/// Permissionless `crank_60_40`:
/// - `harvest_withheld_mint`: if `true`, pulls withheld T22 fees from `asset_mint` (and harvests
///   any `remaining_accounts[..withheld_source_count]` accounts first).
/// - `collect_lp_fees`: if `true`, runs `update_fees_and_rewards` + `collect_fees_v2` into PDA ATAs.
/// - Strictly computes fee waterfall ONLY on freshly harvested/collected fees (NEVER principal!).
/// - Burns `60%` of `Asset` (raises floor NAV), burns `protocol_fee + 60%` of `toroSOL` into
///   permanent `burnt-toroSOL` sink, and compounds `40%` back into PDA-owned `Asset / toroSOL` LP!
pub fn handle_crank_60_40(
    ctx: &mut Context<Crank6040>,
    harvest_withheld_mint: bool,
    collect_lp_fees: bool,
    withheld_source_count: u8,
    hook_a_len: u8,
    hook_b_len: u8,
) -> Result<()> {
    // 1. Validate pinned accounts against ManagedPair
    let pair_key = *ctx.accounts.managed_pair.account().address();
    let asset_mint_key = ctx.accounts.managed_pair.asset_mint;
    let torosol_is_a = ctx.accounts.managed_pair.is_torosol_a();
    let pair_bump = ctx.accounts.managed_pair.bump;
    let asset_decimals = ctx.accounts.managed_pair.asset_decimals;
    let whirlpool_key = ctx.accounts.managed_pair.whirlpool;
    let position_key = ctx.accounts.managed_pair.position;
    let pos_ata_key = ctx.accounts.managed_pair.position_token_account;
    let pair_asset_ata_key = ctx.accounts.managed_pair.pair_asset_ata;
    let pair_torosol_ata_key = ctx.accounts.managed_pair.pair_torosol_ata;
    let vault_a_key = ctx.accounts.managed_pair.token_vault_a;
    let vault_b_key = ctx.accounts.managed_pair.token_vault_b;
    let creator_key = ctx.accounts.managed_pair.creator;
    let creator_asset_ata_key = ctx.accounts.managed_pair.creator_fee_asset_ata;
    let creator_torosol_ata_key = ctx.accounts.managed_pair.creator_fee_torosol_ata;

    require!(addr_eq(ctx.accounts.asset_mint.address(), &asset_mint_key), ToroError::MustPairWithToroSol);
    require!(addr_eq(ctx.accounts.torosol_mint.address(), &TOROSOL_MINT), ToroError::MustPairWithToroSol);
    require!(addr_eq(ctx.accounts.whirlpool.address(), &whirlpool_key), ToroError::MustPairWithToroSol);
    require!(addr_eq(ctx.accounts.position.address(), &position_key), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.position_token_account.address(), &pos_ata_key), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.pair_asset_ata.address(), &pair_asset_ata_key), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.pair_torosol_ata.address(), &pair_torosol_ata_key), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.token_vault_a.address(), &vault_a_key), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.token_vault_b.address(), &vault_b_key), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.memo_program.address(), &MEMO_PROGRAM_ID), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.orca_program.address(), &ORCA_WHIRLPOOL_PROGRAM_ID), ToroError::Unauthorized);

    // Distinct-account anti-substitution guards (Board #730)
    require!(!addr_eq(&pair_asset_ata_key, &pair_torosol_ata_key), ToroError::Unauthorized);
    require!(!addr_eq(&vault_a_key, &vault_b_key), ToroError::Unauthorized);
    require!(
        !addr_eq(ctx.accounts.caller_tip_asset_ata.address(), &pair_asset_ata_key)
            && !addr_eq(ctx.accounts.caller_tip_asset_ata.address(), &vault_a_key)
            && !addr_eq(ctx.accounts.caller_tip_asset_ata.address(), &vault_b_key),
        ToroError::Unauthorized
    );
    require!(
        !addr_eq(ctx.accounts.caller_tip_torosol_ata.address(), &pair_torosol_ata_key)
            && !addr_eq(ctx.accounts.caller_tip_torosol_ata.address(), &vault_a_key)
            && !addr_eq(ctx.accounts.caller_tip_torosol_ata.address(), &vault_b_key),
        ToroError::Unauthorized
    );

    let pair_kind = ctx.accounts.managed_pair.pair_kind;
    let backing_account_key = ctx.accounts.managed_pair.backing_account;

    // 2. Snapshot pre-harvest PDA ATA balances (so waterfall applies STRICTLY to fresh fee delta!)
    //    AND auto-sync any stranded unreserved 40% Auto-LP balance (`sync_surplus`, #924 P2-2)!
    let pre_asset = parse_token_account(ctx.accounts.pair_asset_ata.account())?.amount;
    let pre_torosol = parse_token_account(ctx.accounts.pair_torosol_ata.account())?.amount;
    let stranded_asset = compute_stranded_surplus(
        pre_asset,
        ctx.accounts.managed_pair.reserved_asset_balance(),
        ctx.accounts.managed_pair.pending_add_liq_asset,
    );
    let stranded_toro = compute_stranded_surplus(
        pre_torosol,
        ctx.accounts.managed_pair.reserved_torosol_balance(),
        ctx.accounts.managed_pair.pending_add_liq_torosol,
    );
    let synced_pending_add_asset = ctx
        .accounts
        .managed_pair
        .pending_add_liq_asset
        .saturating_add(stranded_asset);
    let synced_pending_add_toro = ctx
        .accounts
        .managed_pair
        .pending_add_liq_torosol
        .saturating_add(stranded_toro);

    let bump_slice = [pair_bump];
    let pda_seeds = [
        Seed::from(MANAGED_PAIR_SEED),
        Seed::from(asset_mint_key.as_ref()),
        Seed::from(bump_slice.as_ref()),
    ];
    let pda_signer = [PSigner::from(&pda_seeds)];

    // Copy Pinocchio AccountViews so `ctx.remaining_accounts()` borrow never collides
    let av_whirlpool = *ctx.accounts.whirlpool.account();
    let av_pair = *ctx.accounts.managed_pair.account();
    let av_position = *ctx.accounts.position.account();
    let av_pos_ata = *ctx.accounts.position_token_account.account();
    let av_asset_mint = *ctx.accounts.asset_mint.account();
    let av_toro_mint = *ctx.accounts.torosol_mint.account();
    let av_pair_asset_ata = *ctx.accounts.pair_asset_ata.account();
    let av_pair_toro_ata = *ctx.accounts.pair_torosol_ata.account();
    let av_vault_a = *ctx.accounts.token_vault_a.account();
    let av_vault_b = *ctx.accounts.token_vault_b.account();
    let av_ta_lower = *ctx.accounts.tick_array_lower.account();
    let av_ta_upper = *ctx.accounts.tick_array_upper.account();
    let av_tok_a = *ctx.accounts.token_program_a.account();
    let av_tok_b = *ctx.accounts.token_program_b.account();
    let av_memo = *ctx.accounts.memo_program.account();

    let (mint_a_view, mint_b_view, owner_a_view, owner_b_view) = if torosol_is_a {
        (&av_toro_mint, &av_asset_mint, &av_pair_toro_ata, &av_pair_asset_ata)
    } else {
        (&av_asset_mint, &av_toro_mint, &av_pair_asset_ata, &av_pair_toro_ata)
    };
    // Audit #768 CRITICAL #1: strictly validate token_program_a/b against SPL/T22 AND mint owners!
    validate_spl_token_program(&av_tok_a, mint_a_view)?;
    validate_spl_token_program(&av_tok_b, mint_b_view)?;

    let rem = ctx.remaining_accounts();
    let withheld_n = usize::from(withheld_source_count);
    let hook_n = usize::from(hook_a_len) + usize::from(hook_b_len);
    require!(rem.len() >= withheld_n + hook_n, ToroError::Unauthorized);
    let withheld_sources = &rem[..withheld_n];
    let hook_accounts = &rem[withheld_n..withheld_n + hook_n];
    let opt_backing_auth = rem.get(withheld_n + hook_n);

    // 3. Harvest withheld T22 fees + collect Orca Whirlpool LP fees strictly into PDA ATAs!
    //    Wave A P2-3 (#924/#932): When optional trailing `backing_authority` (`LaunchedLst` or
    //    `WrapVault` PDA) is supplied, invoke the cross-module PDA hook (ZERO `OwnerMismatch`!).
    if harvest_withheld_mint {
        if let Some(auth_view) = opt_backing_auth {
            match PairKind::from_u8(pair_kind)? {
                PairKind::StakePoolLst => {
                    crate::launchpad::harvest_launched_lst_fees_for_liq_manager(
                        auth_view,
                        &av_asset_mint,
                        &av_pair_asset_ata,
                        &pair_key,
                        withheld_sources,
                    )?;
                }
                PairKind::WrappedAsset => {
                    require!(
                        addr_eq(auth_view.address(), &backing_account_key),
                        ToroError::Unauthorized
                    );
                    crate::wrap::harvest_wrapped_fees_for_liq_manager(
                        auth_view,
                        av_asset_mint,
                        av_pair_asset_ata,
                        &pair_key,
                        withheld_sources,
                    )?;
                }
            }
        } else {
            if !withheld_sources.is_empty() {
                t22_harvest_withheld_to_mint(&av_asset_mint, withheld_sources)?;
            }
            t22_withdraw_withheld_from_mint(
                &av_asset_mint,
                &av_pair_asset_ata,
                &av_pair,
                &pda_signer,
            )?;
        }
    }

    if collect_lp_fees {
        whirlpool_update_fees_and_rewards([&av_whirlpool, &av_position, &av_ta_lower, &av_ta_upper])?;
        whirlpool_collect_fees_v2(
            [
                &av_whirlpool,
                &av_pair,
                &av_position,
                &av_pos_ata,
                mint_a_view,
                mint_b_view,
                owner_a_view,
                &av_vault_a,
                owner_b_view,
                &av_vault_b,
                &av_tok_a,
                &av_tok_b,
                &av_memo,
            ],
            hook_a_len,
            hook_b_len,
            hook_accounts,
            &pda_signer,
        )?;
    }

    // 4. Measure STRICT freshly collected fee delta + queued PR #1508 SlotReferenceFee accruals
    let post_collect_asset = read_token_amount(&av_pair_asset_ata)?;
    let post_collect_torosol = read_token_amount(&av_pair_toro_ata)?;

    let slot_ref_asset = ctx.accounts.managed_pair.pending_slot_ref_asset;
    let slot_ref_torosol = ctx.accounts.managed_pair.pending_slot_ref_torosol;

    let collected_asset = post_collect_asset
        .saturating_sub(pre_asset)
        .checked_add(slot_ref_asset)
        .ok_or(ToroError::MathOverflow)?;
    let collected_torosol = post_collect_torosol
        .saturating_sub(pre_torosol)
        .checked_add(slot_ref_torosol)
        .ok_or(ToroError::MathOverflow)?;

    // 5. Compute exact Board #709 + #703 + #730 60/40 waterfall (mandatory protocol sink FIRST!)
    // Tip is paid ONLY when total harvested fees meet `min_harvest_threshold` (anti-dust-spam!).
    let eff_proto_bps = core::cmp::max(
        ctx.accounts.config.protocol_fee_bps,
        ctx.accounts.managed_pair.protocol_fee_bps_floor,
    );
    let total_collected = collected_asset.saturating_add(collected_torosol);
    let eff_tip_bps = if total_collected >= ctx.accounts.managed_pair.min_harvest_threshold {
        ctx.accounts.managed_pair.crank_tip_bps
    } else {
        0
    };
    let eff_creator_bps = if addr_eq(&creator_key, &Address::default())
        || ctx.accounts.managed_pair.creator_harvest_bps == 0
    {
        0
    } else {
        // Audit #969/#972: Always verify canonical pinned creator ATAs first (prevents dodging
        // creator share via fake closed account), then degrade `eff_creator_bps = 0` if the
        // creator actually closed/never initialized their ATA so 60/40 burns can NEVER brick!
        require!(
            addr_eq(ctx.accounts.creator_fee_asset_ata.address(), &creator_asset_ata_key)
                && addr_eq(ctx.accounts.creator_fee_torosol_ata.address(), &creator_torosol_ata_key),
            ToroError::Unauthorized
        );
        let asset_ata_ok = collected_asset == 0
            || parse_token_account(ctx.accounts.creator_fee_asset_ata.account())
                .ok()
                .is_some_and(|t| t.state == 1 && addr_eq(&t.mint, &asset_mint_key));
        let toro_ata_ok = collected_torosol == 0
            || parse_token_account(ctx.accounts.creator_fee_torosol_ata.account())
                .ok()
                .is_some_and(|t| t.state == 1 && addr_eq(&t.mint, &TOROSOL_MINT));
        if asset_ata_ok && toro_ata_ok {
            ctx.accounts.managed_pair.creator_harvest_bps
        } else {
            0
        }
    };
    let eff_burn_bps = ctx.accounts.managed_pair.burn_split_lever.current_bps;

    let wf = compute_60_40_waterfall(
        collected_asset,
        collected_torosol,
        eff_proto_bps,
        eff_tip_bps,
        eff_creator_bps,
        eff_burn_bps,
    )?;

    let asset_token_prog = if torosol_is_a {
        *ctx.accounts.token_program_b.address()
    } else {
        *ctx.accounts.token_program_a.address()
    };

    // 6a. Pay optional caller tip & bounded creator harvest share (strictly from fresh fee delta ONLY!)
    if wf.tip_asset > 0 {
        let tip_acc = parse_token_account(ctx.accounts.caller_tip_asset_ata.account())?;
        require!(addr_eq(&tip_acc.mint, &asset_mint_key), ToroError::Unauthorized);
        token_transfer_checked_raw(
            &asset_token_prog,
            ctx.accounts.pair_asset_ata.account(),
            ctx.accounts.asset_mint.account(),
            ctx.accounts.caller_tip_asset_ata.account(),
            ctx.accounts.managed_pair.account(),
            wf.tip_asset,
            asset_decimals,
            &pda_signer,
        )?;
    }
    if wf.tip_torosol > 0 {
        let tip_acc = parse_token_account(ctx.accounts.caller_tip_torosol_ata.account())?;
        require!(addr_eq(&tip_acc.mint, &TOROSOL_MINT), ToroError::MustPairWithToroSol);
        token_transfer_checked_raw(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.pair_torosol_ata.account(),
            ctx.accounts.torosol_mint.account(),
            ctx.accounts.caller_tip_torosol_ata.account(),
            ctx.accounts.managed_pair.account(),
            wf.tip_torosol,
            9,
            &pda_signer,
        )?;
    }
    if wf.creator_asset > 0 {
        require!(
            addr_eq(ctx.accounts.creator_fee_asset_ata.address(), &creator_asset_ata_key),
            ToroError::Unauthorized
        );
        token_transfer_checked_raw(
            &asset_token_prog,
            ctx.accounts.pair_asset_ata.account(),
            ctx.accounts.asset_mint.account(),
            ctx.accounts.creator_fee_asset_ata.account(),
            ctx.accounts.managed_pair.account(),
            wf.creator_asset,
            asset_decimals,
            &pda_signer,
        )?;
    }
    if wf.creator_torosol > 0 {
        require!(
            addr_eq(ctx.accounts.creator_fee_torosol_ata.address(), &creator_torosol_ata_key),
            ToroError::Unauthorized
        );
        token_transfer_checked_raw(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.pair_torosol_ata.account(),
            ctx.accounts.torosol_mint.account(),
            ctx.accounts.creator_fee_torosol_ata.account(),
            ctx.accounts.managed_pair.account(),
            wf.creator_torosol,
            9,
            &pda_signer,
        )?;
    }

    // 6b. 60% BURN of Asset -> permanently shrinks supply -> monotonically raises backing floor NAV!
    if wf.burn_asset > 0 {
        token_burn_raw(
            &asset_token_prog,
            ctx.accounts.pair_asset_ata.account(),
            ctx.accounts.asset_mint.account(),
            ctx.accounts.managed_pair.account(),
            wf.burn_asset,
            &pda_signer,
        )?;
    }

    // 6c. Permanent `burnt-toroSOL` sink (`protocol_torosol + 60% burn_torosol`)!
    let direct_toro_burn = wf.direct_torosol_burn();
    if direct_toro_burn > 0 {
        token_burn_raw(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.pair_torosol_ata.account(),
            ctx.accounts.torosol_mint.account(),
            ctx.accounts.managed_pair.account(),
            direct_toro_burn,
            &pda_signer,
        )?;
    }

    // 6d. Wave A P2-8 (#924): Carve `keeper_bounty_bps` from fresh `wf.add_liq_*` BEFORE LP add
    //     so `keeper_bounty_pool_torosol` NEVER starves to `0` on clean compounding!
    let bounty_cut_asset =
        bps_mul_floor(wf.add_liq_asset, ctx.accounts.managed_pair.keeper_bounty_bps)?;
    let bounty_cut_toro =
        bps_mul_floor(wf.add_liq_torosol, ctx.accounts.managed_pair.keeper_bounty_bps)?;
    let net_wf_add_asset = wf.add_liq_asset.saturating_sub(bounty_cut_asset);
    let net_wf_add_toro = wf.add_liq_torosol.saturating_sub(bounty_cut_toro);

    // 40% ADD LIQ -> compound directly into PDA-owned `Asset / toroSOL` Whirlpool position!
    // Strictly exclude reserved protocol-sink & keeper-bounty balances from LP deposits!
    let reserved_asset_post = ctx
        .accounts
        .managed_pair
        .pending_protocol_sink_asset
        .checked_add(wf.protocol_asset)
        .ok_or(ToroError::MathOverflow)?
        .saturating_add(ctx.accounts.managed_pair.keeper_bounty_pool_asset)
        .saturating_add(bounty_cut_asset);
    let reserved_toro_post = ctx
        .accounts
        .managed_pair
        .keeper_bounty_pool_torosol
        .saturating_add(bounty_cut_toro);

    let pre_add_asset_bal = parse_token_account(ctx.accounts.pair_asset_ata.account())?.amount;
    let pre_add_toro_bal = parse_token_account(ctx.accounts.pair_torosol_ata.account())?.amount;

    let avail_add_asset = synced_pending_add_asset
        .checked_add(net_wf_add_asset)
        .ok_or(ToroError::MathOverflow)?
        .min(pre_add_asset_bal.saturating_sub(reserved_asset_post));
    let avail_add_torosol = synced_pending_add_toro
        .checked_add(net_wf_add_toro)
        .ok_or(ToroError::MathOverflow)?
        .min(pre_add_toro_bal.saturating_sub(reserved_toro_post));

    let clock = Clock::get()?;
    let wp = parse_whirlpool(ctx.accounts.whirlpool.account())?;
    let pos = parse_position(ctx.accounts.position.account())?;
    let (_, _, asset_t22_bps, asset_t22_max) =
        parse_mint_supply_and_fee(ctx.accounts.asset_mint.account(), clock.epoch)?;
    let (_, _, toro_t22_bps, toro_t22_max) =
        parse_mint_supply_and_fee(ctx.accounts.torosol_mint.account(), clock.epoch)?;

    let net_asset_cap = net_deposit_cap_after_t22_fee(avail_add_asset, asset_t22_bps, asset_t22_max);
    let net_toro_cap = net_deposit_cap_after_t22_fee(avail_add_torosol, toro_t22_bps, toro_t22_max);
    let (max_net_a, max_net_b, gross_cap_a, gross_cap_b) = if torosol_is_a {
        (net_toro_cap, net_asset_cap, avail_add_torosol, avail_add_asset)
    } else {
        (net_asset_cap, net_toro_cap, avail_add_asset, avail_add_torosol)
    };

    let (liq_delta, _, _) = compute_liquidity_for_amounts(
        wp.sqrt_price,
        pos.tick_lower_index,
        pos.tick_upper_index,
        max_net_a,
        max_net_b,
    )?;

    let mut actual_added_asset = 0u64;
    let mut actual_added_torosol = 0u64;
    if liq_delta > 0 {
        let rem_after = ctx.remaining_accounts();
        let hook_after = &rem_after[withheld_n..withheld_n + hook_n];
        whirlpool_increase_liquidity_v2(
            [
                &av_whirlpool,
                &av_tok_a,
                &av_tok_b,
                &av_memo,
                &av_pair,
                &av_position,
                &av_pos_ata,
                mint_a_view,
                mint_b_view,
                owner_a_view,
                owner_b_view,
                &av_vault_a,
                &av_vault_b,
                &av_ta_lower,
                &av_ta_upper,
            ],
            liq_delta,
            gross_cap_a,
            gross_cap_b,
            hook_a_len,
            hook_b_len,
            hook_after,
            &pda_signer,
        )?;
        let post_add_asset_bal = read_token_amount(&av_pair_asset_ata)?;
        let post_add_toro_bal = read_token_amount(&av_pair_toro_ata)?;
        require!(
            post_add_asset_bal >= reserved_asset_post && post_add_toro_bal >= reserved_toro_post,
            ToroError::CustodyViolation
        );
        actual_added_asset = pre_add_asset_bal.saturating_sub(post_add_asset_bal);
        actual_added_torosol = pre_add_toro_bal.saturating_sub(post_add_toro_bal);
    }

    // 7. Strict post-CPI 0-custody invariant check: Position NFT STILL owned by managed_pair PDA!
    let post_pos_ata = parse_token_account(&av_pos_ata)?;
    verify_zero_custody_token_account(&post_pos_ata, &pair_key, &pos.position_mint)?;
    require!(post_pos_ata.amount == 1, ToroError::Unauthorized);

    let rem_add_asset = avail_add_asset.saturating_sub(actual_added_asset);
    let rem_add_toro = avail_add_torosol.saturating_sub(actual_added_torosol);

    // 8. Update ManagedPair & global ProtocolConfig `burnt-toroSOL` sink accounting + TWAP observation
    let pair = &mut ctx.accounts.managed_pair;
    pair.pending_slot_ref_asset = 0;
    pair.pending_slot_ref_torosol = 0;
    pair.pending_protocol_sink_asset = pair
        .pending_protocol_sink_asset
        .checked_add(wf.protocol_asset)
        .ok_or(ToroError::MathOverflow)?;
    pair.keeper_bounty_pool_asset = pair
        .keeper_bounty_pool_asset
        .saturating_add(bounty_cut_asset);
    pair.keeper_bounty_pool_torosol = pair
        .keeper_bounty_pool_torosol
        .saturating_add(bounty_cut_toro);
    pair.pending_add_liq_asset = rem_add_asset;
    pair.pending_add_liq_torosol = rem_add_toro;
    pair.total_asset_burned = pair
        .total_asset_burned
        .saturating_add(wf.burn_asset);
    pair.total_torosol_burned = pair
        .total_torosol_burned
        .saturating_add(direct_toro_burn);
    pair.total_liq_added_asset = pair
        .total_liq_added_asset
        .saturating_add(actual_added_asset);
    pair.total_liq_added_torosol = pair
        .total_liq_added_torosol
        .saturating_add(actual_added_torosol);
    pair.total_creator_harvested_asset = pair
        .total_creator_harvested_asset
        .saturating_add(wf.creator_asset);
    pair.total_creator_harvested_torosol = pair
        .total_creator_harvested_torosol
        .saturating_add(wf.creator_torosol);
    pair.crank_count = pair.crank_count.saturating_add(1);

    let floor_sp = tick_to_sqrt_price_x64(pair.last_floor_tick).unwrap_or(wp.sqrt_price);
    let div_bps = price_delta_bps(floor_sp, wp.sqrt_price) as u64;
    pair.twap_ring.record(
        clock.unix_timestamp,
        clock.slot,
        wp.sqrt_price,
        div_bps,
        collected_asset.saturating_add(collected_torosol),
    );

    ctx.accounts.config.total_torosol_burned = ctx
        .accounts
        .config
        .total_torosol_burned
        .saturating_add(direct_toro_burn);

    if direct_toro_burn > 0 {
        let burn_ev = ToroSolBurnedToSink {
            funder: pair_key,
            sol_lamports: 0,
            torosol_burned: direct_toro_burn,
            total_torosol_burned: ctx.accounts.config.total_torosol_burned,
            source_tag: SINK_SOURCE_LIQ_MANAGER,
        };
        crate::cpi::emit_both(
            ctx.accounts.event_authority.account(),
            ctx.bumps.event_authority,
            &burn_ev,
        )?;
    }

    let ev = Crank6040Executed {
        managed_pair: pair_key,
        asset_burned: wf.burn_asset,
        torosol_burned: direct_toro_burn,
        asset_added_liq: actual_added_asset,
        torosol_added_liq: actual_added_torosol,
        liquidity_delta_lo: liq_delta as u64,
        protocol_sink_asset: wf.protocol_asset,
        burn_bps_used: eff_burn_bps,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// -----------------------------------------------------------------------------
// [22] rebalance_range — Permissionless In-Place `manage_liq` (`reposition_liquidity_v2`)
// -----------------------------------------------------------------------------

#[event_cpi]
#[derive(Accounts)]
pub struct RebalanceRange {
    /// Permissionless caller (funds any dynamic tick array expansion rent; NEVER receives LP tokens!).
    #[account(mut)]
    pub funder: Signer,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
    pub backing_account: UncheckedAccount,
    pub torosol_stake_pool: UncheckedAccount,
    /// Optional WrapVault escrow (for `PairKind::WrappedAsset`; pass `backing_account` if `StakePoolLst`).
    pub wrapped_escrow: UncheckedAccount,
    /// Optional WrapVault underlying mint (for `PairKind::WrappedAsset`).
    pub wrapped_underlying_mint: UncheckedAccount,
    pub asset_mint: UncheckedAccount,
    pub torosol_mint: UncheckedAccount,
    #[account(mut)]
    pub whirlpool: UncheckedAccount,
    #[account(mut)]
    pub position: UncheckedAccount,
    pub position_token_account: UncheckedAccount,
    #[account(mut)]
    pub pair_asset_ata: UncheckedAccount,
    #[account(mut)]
    pub pair_torosol_ata: UncheckedAccount,
    #[account(mut)]
    pub token_vault_a: UncheckedAccount,
    #[account(mut)]
    pub token_vault_b: UncheckedAccount,
    #[account(mut)]
    pub existing_tick_array_lower: UncheckedAccount,
    #[account(mut)]
    pub existing_tick_array_upper: UncheckedAccount,
    #[account(mut)]
    pub new_tick_array_lower: UncheckedAccount,
    #[account(mut)]
    pub new_tick_array_upper: UncheckedAccount,
    pub token_program_a: UncheckedAccount,
    pub token_program_b: UncheckedAccount,
    pub memo_program: UncheckedAccount,
    pub orca_program: UncheckedAccount,
    pub system_program: Program<System>,
}

/// Shared on-chain floor resolver for `rebalance_range`, `recenter_to_floor`, and `crank_adaptive_fee`.
fn resolve_live_floor_tick(
    pair: &ManagedPair,
    backing_account: &AccountView,
    torosol_stake_pool: &AccountView,
    asset_mint: &AccountView,
    wrapped_escrow: &AccountView,
    wrapped_underlying_mint: &AccountView,
    spot_tick: i32,
    current_epoch: u64,
) -> Result<(i32, u128)> {
    // Audit #768 CRITICAL #3: ALWAYS pin asset_mint == pair.asset_mint & torosol_stake_pool == TOROSOL_STAKE_POOL!
    require!(
        addr_eq(asset_mint.address(), &pair.asset_mint),
        ToroError::InvalidMint
    );
    require!(
        addr_eq(backing_account.address(), &pair.backing_account),
        ToroError::Unauthorized
    );
    require!(
        addr_eq(torosol_stake_pool.address(), &TOROSOL_STAKE_POOL),
        ToroError::MustPairWithToroSol
    );
    let toro_nav = parse_stake_pool_nav(torosol_stake_pool)?;
    require!(
        addr_eq(&toro_nav.pool_mint, &TOROSOL_MINT),
        ToroError::MustPairWithToroSol
    );
    let torosol_is_a = pair.is_torosol_a();
    match PairKind::from_u8(pair.pair_kind)? {
        PairKind::StakePoolLst => {
            let asset_nav = parse_stake_pool_nav(backing_account)?;
            require!(
                addr_eq(&asset_nav.pool_mint, &pair.asset_mint),
                ToroError::MustPairWithToroSol
            );
            let (num, den) = compute_stake_pool_floor_ratio(
                asset_nav.total_lamports,
                asset_nav.pool_token_supply,
                toro_nav.total_lamports,
                toro_nav.pool_token_supply,
                torosol_is_a,
            )?;
            let sp = ratio_to_sqrt_price_x64(num, den)?;
            Ok((sqrt_price_x64_to_tick(sp)?, sp))
        }
        PairKind::WrappedAsset => {
            let (expected_underlying, expected_escrow, _vault_creator, _last_ratio) =
                parse_verified_wrap_vault(backing_account, &pair.asset_mint)?;
            require!(
                addr_eq(wrapped_escrow.address(), &expected_escrow)
                    && addr_eq(wrapped_underlying_mint.address(), &expected_underlying),
                ToroError::CustodyViolation
            );
            let escrow = parse_token_account(wrapped_escrow)?;
            require!(
                addr_eq(&escrow.mint, &expected_underlying),
                ToroError::InvalidMint
            );
            let (wrapped_supply, _, _, _) = parse_mint_supply_and_fee(asset_mint, current_epoch)?;
            compute_wrapped_floor_tick(
                &expected_underlying,
                escrow.amount,
                wrapped_supply,
                Some((toro_nav.total_lamports, toro_nav.pool_token_supply)),
                u128_from_limbs(pair.last_backing_ratio_x64),
                pair.last_floor_tick,
                spot_tick,
                torosol_is_a,
            )
        }
    }
}

struct RangeMovePrep {
    clock: Clock,
    wp: ParsedWhirlpool,
    old_pos: ParsedPosition,
    floor_tick: i32,
    new_ratio_x64: u128,
    new_tl: i32,
    new_tu: i32,
    post_collect_asset: u64,
    post_collect_toro: u64,
    new_pending_slot_ref_asset: u64,
    new_pending_slot_ref_toro: u64,
    reserved_asset: u64,
    reserved_toro: u64,
}

/// Packed inputs for `prepare_range_move` (fits in 1 pointer register, zero SBF stack spill!).
struct RangeMoveAccounts<'a> {
    pair: &'a AccountView,
    backing: &'a AccountView,
    toro_sp: &'a AccountView,
    wrapped_escrow: &'a AccountView,
    wrapped_underlying: &'a AccountView,
    asset_mint: &'a AccountView,
    toro_mint: &'a AccountView,
    whirlpool: &'a AccountView,
    old_pos: &'a AccountView,
    old_pos_ata: &'a AccountView,
    pair_asset_ata: &'a AccountView,
    pair_toro_ata: &'a AccountView,
    vault_a: &'a AccountView,
    vault_b: &'a AccountView,
    old_ta_lo: &'a AccountView,
    old_ta_hi: &'a AccountView,
    tok_a: &'a AccountView,
    tok_b: &'a AccountView,
    memo: &'a AccountView,
    orca: &'a AccountView,
    hook_accounts: &'a [AccountView],
    hook_a_len: u8,
    hook_b_len: u8,
    require_range_changed: bool,
}

#[inline(never)]
fn prepare_range_move(pair: &ManagedPair, a: &RangeMoveAccounts<'_>) -> Result<RangeMovePrep> {
    let clock = Clock::get()?;
    let torosol_is_a = pair.is_torosol_a();

    // 1. Validate slot + timestamp cooldown & pinned addresses (Board #730 anti-grief/anti-JIT)
    require!(
        clock.slot >= pair.last_rebalance_slot.saturating_add(pair.min_rebalance_slots)
            && clock.unix_timestamp >= pair.last_rebalance_ts.saturating_add(pair.min_crank_cooldown_secs),
        ToroError::Unauthorized
    );
    require!(addr_eq(a.asset_mint.address(), &pair.asset_mint), ToroError::InvalidMint);
    require!(addr_eq(a.toro_mint.address(), &TOROSOL_MINT), ToroError::MustPairWithToroSol);
    require!(addr_eq(a.whirlpool.address(), &pair.whirlpool), ToroError::MustPairWithToroSol);
    require!(addr_eq(a.old_pos.address(), &pair.position), ToroError::Unauthorized);
    require!(addr_eq(a.old_pos_ata.address(), &pair.position_token_account), ToroError::Unauthorized);
    require!(addr_eq(a.pair_asset_ata.address(), &pair.pair_asset_ata), ToroError::Unauthorized);
    require!(addr_eq(a.pair_toro_ata.address(), &pair.pair_torosol_ata), ToroError::Unauthorized);
    require!(addr_eq(a.vault_a.address(), &pair.token_vault_a), ToroError::Unauthorized);
    require!(addr_eq(a.vault_b.address(), &pair.token_vault_b), ToroError::Unauthorized);
    require!(addr_eq(a.memo.address(), &MEMO_PROGRAM_ID), ToroError::Unauthorized);
    require!(addr_eq(a.orca.address(), &ORCA_WHIRLPOOL_PROGRAM_ID), ToroError::Unauthorized);

    let wp = parse_whirlpool(a.whirlpool)?;
    let old_pos = parse_position(a.old_pos)?;

    // 2. Board #730 Anti-Flash-Loan / Anti-Sandwich TWAP Guard + Floor-Anchored Range!
    let safe_anchor_tick = verify_spot_vs_twap_guard(
        &pair.twap_ring,
        pair.whirlpool_fee_lever.twap_window_secs,
        wp.sqrt_price,
        wp.tick_current_index,
        pair.max_spot_twap_dev_bps,
    )?;
    let (floor_tick, new_ratio_x64) = resolve_live_floor_tick(
        pair,
        a.backing,
        a.toro_sp,
        a.asset_mint,
        a.wrapped_escrow,
        a.wrapped_underlying,
        safe_anchor_tick,
        clock.epoch,
    )?;
    let (new_tl, new_tu) = compute_floor_anchored_range(
        floor_tick,
        safe_anchor_tick,
        pair.lower_width_ticks,
        pair.upper_width_ticks,
        wp.tick_spacing,
        pair.is_floor_hard_bound(),
        torosol_is_a,
    )?;

    let is_oor = wp.tick_current_index < old_pos.tick_lower_index || wp.tick_current_index >= old_pos.tick_upper_index;
    let old_mid = (old_pos.tick_lower_index + old_pos.tick_upper_index) / 2;
    let new_mid = (new_tl + new_tu) / 2;
    require!(is_oor || (new_mid - old_mid).abs() >= pair.hysteresis_ticks, ToroError::InvalidBps);
    if a.require_range_changed {
        require!(new_tl != old_pos.tick_lower_index || new_tu != old_pos.tick_upper_index, ToroError::InvalidBps);
    }

    let (mint_a_view, mint_b_view, owner_a_view, owner_b_view) = if torosol_is_a {
        (a.toro_mint, a.asset_mint, a.pair_toro_ata, a.pair_asset_ata)
    } else {
        (a.asset_mint, a.toro_mint, a.pair_asset_ata, a.pair_toro_ata)
    };
    validate_spl_token_program(a.tok_a, mint_a_view)?;
    validate_spl_token_program(a.tok_b, mint_b_view)?;

    // 3. Collect accrued LP fees first into PDA ATAs (isolating pure fees for 60/40!)
    let bump_slice = [pair.bump];
    let pda_seeds = [
        Seed::from(MANAGED_PAIR_SEED),
        Seed::from(pair.asset_mint.as_ref()),
        Seed::from(bump_slice.as_ref()),
    ];
    let pda_signer = [PSigner::from(&pda_seeds)];

    let pre_collect_asset = read_token_amount(a.pair_asset_ata)?;
    let pre_collect_toro = read_token_amount(a.pair_toro_ata)?;

    whirlpool_update_fees_and_rewards([a.whirlpool, a.old_pos, a.old_ta_lo, a.old_ta_hi])?;
    whirlpool_collect_fees_v2(
        [
            a.whirlpool,
            a.pair,
            a.old_pos,
            a.old_pos_ata,
            mint_a_view,
            mint_b_view,
            owner_a_view,
            a.vault_a,
            owner_b_view,
            a.vault_b,
            a.tok_a,
            a.tok_b,
            a.memo,
        ],
        a.hook_a_len,
        a.hook_b_len,
        a.hook_accounts,
        &pda_signer,
    )?;

    let post_collect_asset = read_token_amount(a.pair_asset_ata)?;
    let post_collect_toro = read_token_amount(a.pair_toro_ata)?;
    let collected_fee_asset = post_collect_asset.saturating_sub(pre_collect_asset);
    let collected_fee_toro = post_collect_toro.saturating_sub(pre_collect_toro);

    let new_pending_slot_ref_asset = pair
        .pending_slot_ref_asset
        .checked_add(collected_fee_asset)
        .ok_or(ToroError::MathOverflow)?;
    let new_pending_slot_ref_toro = pair
        .pending_slot_ref_torosol
        .checked_add(collected_fee_toro)
        .ok_or(ToroError::MathOverflow)?;
    let reserved_asset = pair
        .pending_protocol_sink_asset
        .saturating_add(new_pending_slot_ref_asset)
        .saturating_add(pair.keeper_bounty_pool_asset);
    let reserved_toro = new_pending_slot_ref_toro
        .saturating_add(pair.keeper_bounty_pool_torosol);

    Ok(RangeMovePrep {
        clock,
        wp,
        old_pos,
        floor_tick,
        new_ratio_x64,
        new_tl,
        new_tu,
        post_collect_asset,
        post_collect_toro,
        new_pending_slot_ref_asset,
        new_pending_slot_ref_toro,
        reserved_asset,
        reserved_toro,
    })
}

struct RangeMoveFinalize<'a> {
    pair_key: &'a Address,
    whirlpool_addr: &'a Address,
    final_pos: &'a AccountView,
    final_pos_ata: &'a AccountView,
    owner_a: &'a AccountView,
    owner_b: &'a AccountView,
    event_authority: &'a AccountView,
    prep: &'a RangeMovePrep,
    new_liq: u128,
    pre_total_asset: u64,
    pre_total_toro: u64,
    tol_asset: u64,
    tol_toro: u64,
    new_pos_addrs: Option<(Address, Address, Address)>,
    event_authority_bump: u8,
    mode: u8,
}

#[inline(never)]
fn finalize_range_move(pair: &mut ManagedPair, f: &RangeMoveFinalize<'_>) -> Result<()> {
    let torosol_is_a = pair.is_torosol_a();
    let post_pos = parse_position(f.final_pos)?;
    let nft_amt = verify_zero_custody_ata(f.final_pos_ata, f.pair_key, &post_pos.position_mint)?;
    require!(nft_amt == 1, ToroError::Unauthorized);
    require!(
        addr_eq(&post_pos.whirlpool, f.whirlpool_addr)
            && post_pos.tick_lower_index == f.prep.new_tl
            && post_pos.tick_upper_index == f.prep.new_tu
            && post_pos.liquidity == f.new_liq,
        ToroError::Unauthorized
    );
    let (post_dep_a, post_dep_b) = compute_amounts_for_liquidity(
        f.prep.wp.sqrt_price,
        f.prep.new_tl,
        f.prep.new_tu,
        post_pos.liquidity,
        false,
    )?;
    let post_ata_a = read_token_amount(f.owner_a)?;
    let post_ata_b = read_token_amount(f.owner_b)?;
    let (post_ata_asset, post_ata_toro, post_total_asset, post_total_toro) = if torosol_is_a {
        (
            post_ata_b,
            post_ata_a,
            post_dep_b.saturating_add(post_ata_b),
            post_dep_a.saturating_add(post_ata_a),
        )
    } else {
        (
            post_ata_a,
            post_ata_b,
            post_dep_a.saturating_add(post_ata_a),
            post_dep_b.saturating_add(post_ata_b),
        )
    };
    // STRICT INVARIANT: Reserved protocol-sink, 60/40 pending fees & keeper bounties NEVER touched!
    require!(
        post_ata_asset >= f.prep.reserved_asset && post_ata_toro >= f.prep.reserved_toro,
        ToroError::CustodyViolation
    );
    let floor_sp = tick_to_sqrt_price_x64(f.prep.floor_tick).unwrap_or(f.prep.wp.sqrt_price);
    verify_pda_floor_value_conservation(
        f.pre_total_asset,
        f.pre_total_toro,
        post_total_asset,
        post_total_toro,
        floor_sp,
        torosol_is_a,
        f.tol_asset,
        f.tol_toro,
    )?;

    let old_tl = pair.tick_lower;
    let old_tu = pair.tick_upper;
    if let Some((pos_addr, mint_addr, ata_addr)) = f.new_pos_addrs {
        pair.position = pos_addr;
        pair.position_mint = mint_addr;
        pair.position_token_account = ata_addr;
    }
    pair.tick_lower = f.prep.new_tl;
    pair.tick_upper = f.prep.new_tu;
    pair.last_floor_tick = f.prep.floor_tick;
    pair.last_backing_ratio_x64 = u128_to_limbs(f.prep.new_ratio_x64);
    pair.last_rebalance_slot = f.prep.clock.slot;
    pair.last_rebalance_ts = f.prep.clock.unix_timestamp;
    pair.rebalance_count = pair.rebalance_count.saturating_add(1);
    pair.pending_slot_ref_asset = f.prep.new_pending_slot_ref_asset;
    pair.pending_slot_ref_torosol = f.prep.new_pending_slot_ref_toro;
    pair.pending_add_liq_asset = pair
        .pending_add_liq_asset
        .min(post_ata_asset.saturating_sub(f.prep.reserved_asset));
    pair.pending_add_liq_torosol = pair
        .pending_add_liq_torosol
        .min(post_ata_toro.saturating_sub(f.prep.reserved_toro));

    let div_bps = price_delta_bps(floor_sp, f.prep.wp.sqrt_price) as u64;
    pair.twap_ring
        .record(f.prep.clock.unix_timestamp, f.prep.clock.slot, f.prep.wp.sqrt_price, div_bps, 0);

    let ev = RangeManaged {
        managed_pair: *f.pair_key,
        old_tick_lower: old_tl,
        old_tick_upper: old_tu,
        new_tick_lower: f.prep.new_tl,
        new_tick_upper: f.prep.new_tu,
        floor_tick: f.prep.floor_tick,
        new_liquidity_lo: f.new_liq as u64,
        mode: f.mode,
    };
    crate::cpi::emit_both(f.event_authority, f.event_authority_bump, &ev)
}

pub fn handle_rebalance_range(
    ctx: &mut Context<RebalanceRange>,
    hook_a_len: u8,
    hook_b_len: u8,
) -> Result<()> {
    let pair_key = *ctx.accounts.managed_pair.account().address();
    let asset_mint_key = ctx.accounts.managed_pair.asset_mint;
    let pair_bump = ctx.accounts.managed_pair.bump;
    let torosol_is_a = ctx.accounts.managed_pair.is_torosol_a();

    let av_whirlpool = *ctx.accounts.whirlpool.account();
    let av_pair = *ctx.accounts.managed_pair.account();
    let av_funder = *ctx.accounts.funder.account();
    let av_position = *ctx.accounts.position.account();
    let av_pos_ata = *ctx.accounts.position_token_account.account();
    let av_asset_mint = *ctx.accounts.asset_mint.account();
    let av_toro_mint = *ctx.accounts.torosol_mint.account();
    let av_pair_asset_ata = *ctx.accounts.pair_asset_ata.account();
    let av_pair_toro_ata = *ctx.accounts.pair_torosol_ata.account();
    let av_vault_a = *ctx.accounts.token_vault_a.account();
    let av_vault_b = *ctx.accounts.token_vault_b.account();
    let av_ex_ta_lo = *ctx.accounts.existing_tick_array_lower.account();
    let av_ex_ta_hi = *ctx.accounts.existing_tick_array_upper.account();
    let av_new_ta_lo = *ctx.accounts.new_tick_array_lower.account();
    let av_new_ta_hi = *ctx.accounts.new_tick_array_upper.account();
    let av_tok_a = *ctx.accounts.token_program_a.account();
    let av_tok_b = *ctx.accounts.token_program_b.account();
    let av_memo = *ctx.accounts.memo_program.account();
    let av_sys = *ctx.accounts.system_program.account();
    let av_backing = *ctx.accounts.backing_account.account();
    let av_toro_sp = *ctx.accounts.torosol_stake_pool.account();
    let av_w_escrow = *ctx.accounts.wrapped_escrow.account();
    let av_w_under = *ctx.accounts.wrapped_underlying_mint.account();
    let av_orca = *ctx.accounts.orca_program.account();
    let hook_accounts = ctx.remaining_accounts();

    let prep = prepare_range_move(
        &ctx.accounts.managed_pair,
        &RangeMoveAccounts {
            pair: &av_pair,
            backing: &av_backing,
            toro_sp: &av_toro_sp,
            wrapped_escrow: &av_w_escrow,
            wrapped_underlying: &av_w_under,
            asset_mint: &av_asset_mint,
            toro_mint: &av_toro_mint,
            whirlpool: &av_whirlpool,
            old_pos: &av_position,
            old_pos_ata: &av_pos_ata,
            pair_asset_ata: &av_pair_asset_ata,
            pair_toro_ata: &av_pair_toro_ata,
            vault_a: &av_vault_a,
            vault_b: &av_vault_b,
            old_ta_lo: &av_ex_ta_lo,
            old_ta_hi: &av_ex_ta_hi,
            tok_a: &av_tok_a,
            tok_b: &av_tok_b,
            memo: &av_memo,
            orca: &av_orca,
            hook_accounts,
            hook_a_len,
            hook_b_len,
            require_range_changed: true,
        },
    )?;

    let (mint_a_view, mint_b_view, owner_a_view, owner_b_view) = if torosol_is_a {
        (&av_toro_mint, &av_asset_mint, &av_pair_toro_ata, &av_pair_asset_ata)
    } else {
        (&av_asset_mint, &av_toro_mint, &av_pair_asset_ata, &av_pair_toro_ata)
    };
    let (rel_a, rel_b) = compute_amounts_for_liquidity(
        prep.wp.sqrt_price,
        prep.old_pos.tick_lower_index,
        prep.old_pos.tick_upper_index,
        prep.old_pos.liquidity,
        false,
    )?;
    let (ata_a_bal, ata_b_bal, lp_elig_ata_a, lp_elig_ata_b) = if torosol_is_a {
        (
            prep.post_collect_toro,
            prep.post_collect_asset,
            prep.post_collect_toro.saturating_sub(prep.reserved_toro),
            prep.post_collect_asset.saturating_sub(prep.reserved_asset),
        )
    } else {
        (
            prep.post_collect_asset,
            prep.post_collect_toro,
            prep.post_collect_asset.saturating_sub(prep.reserved_asset),
            prep.post_collect_toro.saturating_sub(prep.reserved_toro),
        )
    };
    let (_, _, bps_a, max_a) = parse_mint_supply_and_fee(mint_a_view, prep.clock.epoch)?;
    let (_, _, bps_b, max_b) = parse_mint_supply_and_fee(mint_b_view, prep.clock.epoch)?;
    let extra_a_net = net_deposit_cap_after_t22_fee(lp_elig_ata_a, bps_a, max_a);
    let extra_b_net = net_deposit_cap_after_t22_fee(lp_elig_ata_b, bps_b, max_b);
    let (new_liq, _, _) = compute_liquidity_for_amounts(
        prep.wp.sqrt_price,
        prep.new_tl,
        prep.new_tu,
        rel_a.saturating_add(extra_a_net),
        rel_b.saturating_add(extra_b_net),
    )?;
    require!(new_liq > 0, ToroError::ZeroOutput);

    let (pre_total_asset, pre_total_toro) = if torosol_is_a {
        (rel_b.saturating_add(ata_b_bal), rel_a.saturating_add(ata_a_bal))
    } else {
        (rel_a.saturating_add(ata_a_bal), rel_b.saturating_add(ata_b_bal))
    };

    let bump_slice = [pair_bump];
    let pda_seeds = [
        Seed::from(MANAGED_PAIR_SEED),
        Seed::from(asset_mint_key.as_ref()),
        Seed::from(bump_slice.as_ref()),
    ];
    let pda_signer = [PSigner::from(&pda_seeds)];

    whirlpool_reposition_liquidity_v2(
        [
            &av_whirlpool,
            &av_tok_a,
            &av_tok_b,
            &av_memo,
            &av_pair,
            &av_funder,
            &av_position,
            &av_pos_ata,
            mint_a_view,
            mint_b_view,
            owner_a_view,
            owner_b_view,
            &av_vault_a,
            &av_vault_b,
            &av_ex_ta_lo,
            &av_ex_ta_hi,
            &av_new_ta_lo,
            &av_new_ta_hi,
            &av_sys,
        ],
        prep.new_tl,
        prep.new_tu,
        new_liq,
        0,
        0,
        lp_elig_ata_a.saturating_add(rel_a),
        lp_elig_ata_b.saturating_add(rel_b),
        hook_a_len,
        hook_b_len,
        hook_accounts,
        &pda_signer,
    )?;

    let tol_a = lp_elig_ata_a.saturating_sub(extra_a_net).saturating_add(16);
    let tol_b = lp_elig_ata_b.saturating_sub(extra_b_net).saturating_add(16);
    let (tol_asset, tol_toro) = if torosol_is_a { (tol_b, tol_a) } else { (tol_a, tol_b) };
    let ev_auth = *ctx.accounts.event_authority.account();
    let ev_bump = ctx.bumps.event_authority;
    finalize_range_move(
        &mut ctx.accounts.managed_pair,
        &RangeMoveFinalize {
            pair_key: &pair_key,
            whirlpool_addr: av_whirlpool.address(),
            final_pos: &av_position,
            final_pos_ata: &av_pos_ata,
            owner_a: owner_a_view,
            owner_b: owner_b_view,
            event_authority: &ev_auth,
            prep: &prep,
            new_liq,
            pre_total_asset,
            pre_total_toro,
            tol_asset,
            tol_toro,
            new_pos_addrs: None,
            event_authority_bump: ev_bump,
            mode: 0,
        },
    )
}

// -----------------------------------------------------------------------------
// [23] recenter_to_floor — Permissionless Atomic Close+Reopen `manage_liq`
//      (decrease_liquidity_v2 -> collect_fees_v2 -> close_position -> open_position -> increase_liquidity_v2)
// -----------------------------------------------------------------------------

#[event_cpi]
#[derive(Accounts)]
pub struct RecenterToFloor {
    /// Permissionless caller (funds new Position NFT rent, refunded old Position NFT rent; 0 token custody!).
    #[account(mut)]
    pub funder: Signer,
    /// Fresh signer keypair for the replacement Token-2022 Position NFT mint (owned by `managed_pair` PDA!).
    #[account(mut)]
    pub new_position_mint: Signer,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
    pub backing_account: UncheckedAccount,
    pub torosol_stake_pool: UncheckedAccount,
    pub wrapped_escrow: UncheckedAccount,
    pub wrapped_underlying_mint: UncheckedAccount,
    pub asset_mint: UncheckedAccount,
    pub torosol_mint: UncheckedAccount,
    #[account(mut)]
    pub whirlpool: UncheckedAccount,
    #[account(mut)]
    pub old_position: UncheckedAccount,
    #[account(mut)]
    pub old_position_mint: UncheckedAccount,
    #[account(mut)]
    pub old_position_token_account: UncheckedAccount,
    #[account(mut)]
    pub new_position: UncheckedAccount,
    #[account(mut)]
    pub new_position_token_account: UncheckedAccount,
    #[account(mut)]
    pub pair_asset_ata: UncheckedAccount,
    #[account(mut)]
    pub pair_torosol_ata: UncheckedAccount,
    #[account(mut)]
    pub token_vault_a: UncheckedAccount,
    #[account(mut)]
    pub token_vault_b: UncheckedAccount,
    #[account(mut)]
    pub old_tick_array_lower: UncheckedAccount,
    #[account(mut)]
    pub old_tick_array_upper: UncheckedAccount,
    #[account(mut)]
    pub new_tick_array_lower: UncheckedAccount,
    #[account(mut)]
    pub new_tick_array_upper: UncheckedAccount,
    pub token_program_a: UncheckedAccount,
    pub token_program_b: UncheckedAccount,
    pub token_2022_program: UncheckedAccount,
    pub associated_token_program: UncheckedAccount,
    pub metadata_update_auth: UncheckedAccount,
    pub memo_program: UncheckedAccount,
    pub orca_program: UncheckedAccount,
    pub system_program: Program<System>,
}

pub fn handle_recenter_to_floor(
    ctx: &mut Context<RecenterToFloor>,
    hook_a_len: u8,
    hook_b_len: u8,
) -> Result<()> {
    let pair_key = *ctx.accounts.managed_pair.account().address();
    let asset_mint_key = ctx.accounts.managed_pair.asset_mint;
    let pair_bump = ctx.accounts.managed_pair.bump;
    let torosol_is_a = ctx.accounts.managed_pair.is_torosol_a();

    // RecenterToFloor-specific pinned & distinct-position guards (checked before any CPI!)
    require!(addr_eq(ctx.accounts.old_position_mint.address(), &ctx.accounts.managed_pair.position_mint), ToroError::Unauthorized);
    require!(!addr_eq(ctx.accounts.old_position.address(), ctx.accounts.new_position.address()), ToroError::Unauthorized);
    require!(!addr_eq(ctx.accounts.old_position_mint.address(), ctx.accounts.new_position_mint.address()), ToroError::Unauthorized);
    require!(!addr_eq(ctx.accounts.old_position_token_account.address(), ctx.accounts.new_position_token_account.address()), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.token_2022_program.address(), &TOKEN_2022_PROGRAM_ID), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.associated_token_program.address(), &ATA_PROGRAM_ID), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.metadata_update_auth.address(), &ORCA_NFT_UPDATE_AUTH), ToroError::Unauthorized);

    let av_funder = *ctx.accounts.funder.account();
    let av_new_pos_mint = *ctx.accounts.new_position_mint.account();
    let av_pair = *ctx.accounts.managed_pair.account();
    let av_asset_mint = *ctx.accounts.asset_mint.account();
    let av_toro_mint = *ctx.accounts.torosol_mint.account();
    let av_whirlpool = *ctx.accounts.whirlpool.account();
    let av_old_pos = *ctx.accounts.old_position.account();
    let av_old_pos_mint = *ctx.accounts.old_position_mint.account();
    let av_old_pos_ata = *ctx.accounts.old_position_token_account.account();
    let av_new_pos = *ctx.accounts.new_position.account();
    let av_new_pos_ata = *ctx.accounts.new_position_token_account.account();
    let av_pair_asset_ata = *ctx.accounts.pair_asset_ata.account();
    let av_pair_toro_ata = *ctx.accounts.pair_torosol_ata.account();
    let av_vault_a = *ctx.accounts.token_vault_a.account();
    let av_vault_b = *ctx.accounts.token_vault_b.account();
    let av_old_ta_lo = *ctx.accounts.old_tick_array_lower.account();
    let av_old_ta_hi = *ctx.accounts.old_tick_array_upper.account();
    let av_new_ta_lo = *ctx.accounts.new_tick_array_lower.account();
    let av_new_ta_hi = *ctx.accounts.new_tick_array_upper.account();
    let av_tok_a = *ctx.accounts.token_program_a.account();
    let av_tok_b = *ctx.accounts.token_program_b.account();
    let av_tok22 = *ctx.accounts.token_2022_program.account();
    let av_ata_prog = *ctx.accounts.associated_token_program.account();
    let av_meta_auth = *ctx.accounts.metadata_update_auth.account();
    let av_memo = *ctx.accounts.memo_program.account();
    let av_sys = *ctx.accounts.system_program.account();
    let av_backing = *ctx.accounts.backing_account.account();
    let av_toro_sp = *ctx.accounts.torosol_stake_pool.account();
    let av_w_escrow = *ctx.accounts.wrapped_escrow.account();
    let av_w_under = *ctx.accounts.wrapped_underlying_mint.account();
    let av_orca = *ctx.accounts.orca_program.account();
    let hook_accounts = ctx.remaining_accounts();

    let prep = prepare_range_move(
        &ctx.accounts.managed_pair,
        &RangeMoveAccounts {
            pair: &av_pair,
            backing: &av_backing,
            toro_sp: &av_toro_sp,
            wrapped_escrow: &av_w_escrow,
            wrapped_underlying: &av_w_under,
            asset_mint: &av_asset_mint,
            toro_mint: &av_toro_mint,
            whirlpool: &av_whirlpool,
            old_pos: &av_old_pos,
            old_pos_ata: &av_old_pos_ata,
            pair_asset_ata: &av_pair_asset_ata,
            pair_toro_ata: &av_pair_toro_ata,
            vault_a: &av_vault_a,
            vault_b: &av_vault_b,
            old_ta_lo: &av_old_ta_lo,
            old_ta_hi: &av_old_ta_hi,
            tok_a: &av_tok_a,
            tok_b: &av_tok_b,
            memo: &av_memo,
            orca: &av_orca,
            hook_accounts,
            hook_a_len,
            hook_b_len,
            require_range_changed: true,
        },
    )?;

    let (mint_a_view, mint_b_view, owner_a_view, owner_b_view) = if torosol_is_a {
        (&av_toro_mint, &av_asset_mint, &av_pair_toro_ata, &av_pair_asset_ata)
    } else {
        (&av_asset_mint, &av_toro_mint, &av_pair_asset_ata, &av_pair_toro_ata)
    };
    let (reserved_a, reserved_b) = if torosol_is_a {
        (prep.reserved_toro, prep.reserved_asset)
    } else {
        (prep.reserved_asset, prep.reserved_toro)
    };

    let bump_slice = [pair_bump];
    let pda_seeds = [
        Seed::from(MANAGED_PAIR_SEED),
        Seed::from(asset_mint_key.as_ref()),
        Seed::from(bump_slice.as_ref()),
    ];
    let pda_signer = [PSigner::from(&pda_seeds)];

    if prep.old_pos.liquidity > 0 {
        whirlpool_decrease_liquidity_v2(
            [
                &av_whirlpool,
                &av_tok_a,
                &av_tok_b,
                &av_memo,
                &av_pair,
                &av_old_pos,
                &av_old_pos_ata,
                mint_a_view,
                mint_b_view,
                owner_a_view,
                owner_b_view,
                &av_vault_a,
                &av_vault_b,
                &av_old_ta_lo,
                &av_old_ta_hi,
            ],
            prep.old_pos.liquidity,
            0,
            0,
            hook_a_len,
            hook_b_len,
            hook_accounts,
            &pda_signer,
        )?;
    }

    let pre_redeposit_a = read_token_amount(owner_a_view)?;
    let pre_redeposit_b = read_token_amount(owner_b_view)?;

    whirlpool_close_position_with_token_extensions(
        [&av_pair, &av_funder, &av_old_pos, &av_old_pos_mint, &av_old_pos_ata, &av_tok22],
        &pda_signer,
    )?;
    whirlpool_open_position_with_token_extensions(
        [
            &av_funder,
            &av_pair,
            &av_new_pos,
            &av_new_pos_mint,
            &av_new_pos_ata,
            &av_whirlpool,
            &av_tok22,
            &av_sys,
            &av_ata_prog,
            &av_meta_auth,
        ],
        prep.new_tl,
        prep.new_tu,
        true,
        &[],
    )?;

    let avail_a = read_token_amount(owner_a_view)?;
    let avail_b = read_token_amount(owner_b_view)?;
    require!(avail_a >= pre_redeposit_a && avail_b >= pre_redeposit_b, ToroError::Unauthorized);

    let lp_elig_a = avail_a.saturating_sub(reserved_a);
    let lp_elig_b = avail_b.saturating_sub(reserved_b);
    let (_, _, bps_a, max_a) = parse_mint_supply_and_fee(mint_a_view, prep.clock.epoch)?;
    let (_, _, bps_b, max_b) = parse_mint_supply_and_fee(mint_b_view, prep.clock.epoch)?;
    let net_a = net_deposit_cap_after_t22_fee(lp_elig_a, bps_a, max_a);
    let net_b = net_deposit_cap_after_t22_fee(lp_elig_b, bps_b, max_b);

    let (new_liq, _, _) =
        compute_liquidity_for_amounts(prep.wp.sqrt_price, prep.new_tl, prep.new_tu, net_a, net_b)?;
    require!(new_liq > 0, ToroError::ZeroOutput);

    whirlpool_increase_liquidity_v2(
        [
            &av_whirlpool,
            &av_tok_a,
            &av_tok_b,
            &av_memo,
            &av_pair,
            &av_new_pos,
            &av_new_pos_ata,
            mint_a_view,
            mint_b_view,
            owner_a_view,
            owner_b_view,
            &av_vault_a,
            &av_vault_b,
            &av_new_ta_lo,
            &av_new_ta_hi,
        ],
        new_liq,
        lp_elig_a,
        lp_elig_b,
        hook_a_len,
        hook_b_len,
        hook_accounts,
        &pda_signer,
    )?;

    let (pre_asset, pre_toro, tol_asset, tol_toro) = if torosol_is_a {
        (
            pre_redeposit_b,
            pre_redeposit_a,
            lp_elig_b.saturating_sub(net_b).saturating_add(16),
            lp_elig_a.saturating_sub(net_a).saturating_add(16),
        )
    } else {
        (
            pre_redeposit_a,
            pre_redeposit_b,
            lp_elig_a.saturating_sub(net_a).saturating_add(16),
            lp_elig_b.saturating_sub(net_b).saturating_add(16),
        )
    };
    let ev_auth = *ctx.accounts.event_authority.account();
    let ev_bump = ctx.bumps.event_authority;
    finalize_range_move(
        &mut ctx.accounts.managed_pair,
        &RangeMoveFinalize {
            pair_key: &pair_key,
            whirlpool_addr: av_whirlpool.address(),
            final_pos: &av_new_pos,
            final_pos_ata: &av_new_pos_ata,
            owner_a: owner_a_view,
            owner_b: owner_b_view,
            event_authority: &ev_auth,
            prep: &prep,
            new_liq,
            pre_total_asset: pre_asset,
            pre_total_toro: pre_toro,
            tol_asset,
            tol_toro,
            new_pos_addrs: Some((*av_new_pos.address(), *av_new_pos_mint.address(), *av_new_pos_ata.address())),
            event_authority_bump: ev_bump,
            mode: 1,
        },
    )
}

// -----------------------------------------------------------------------------
// [24] crank_adaptive_fee — Permissionless `AutoTwap` / `Hybrid` FeeLever Crank
// -----------------------------------------------------------------------------

#[event_cpi]
#[derive(Accounts)]
pub struct CrankAdaptiveFee {
    pub caller: Signer,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
    pub backing_account: UncheckedAccount,
    pub torosol_stake_pool: UncheckedAccount,
    pub wrapped_escrow: UncheckedAccount,
    pub wrapped_underlying_mint: UncheckedAccount,
    pub asset_mint: UncheckedAccount,
    pub whirlpools_config: UncheckedAccount,
    #[account(mut)]
    pub whirlpool: UncheckedAccount,
    pub orca_program: UncheckedAccount,
}

pub fn handle_crank_adaptive_fee(ctx: &mut Context<CrankAdaptiveFee>) -> Result<()> {
    let clock = Clock::get()?;
    let pair_key = *ctx.accounts.managed_pair.account().address();
    let asset_mint_key = ctx.accounts.managed_pair.asset_mint;
    let pair_bump = ctx.accounts.managed_pair.bump;

    require!(addr_eq(ctx.accounts.asset_mint.address(), &asset_mint_key), ToroError::InvalidMint);
    require!(addr_eq(ctx.accounts.whirlpool.address(), &ctx.accounts.managed_pair.whirlpool), ToroError::MustPairWithToroSol);
    require!(addr_eq(ctx.accounts.whirlpools_config.address(), &ctx.accounts.managed_pair.whirlpools_config), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.orca_program.address(), &ORCA_WHIRLPOOL_PROGRAM_ID), ToroError::Unauthorized);

    let wp = parse_whirlpool(ctx.accounts.whirlpool.account())?;
    let (floor_tick, new_ratio_x64) = resolve_live_floor_tick(
        &ctx.accounts.managed_pair,
        ctx.accounts.backing_account.account(),
        ctx.accounts.torosol_stake_pool.account(),
        ctx.accounts.asset_mint.account(),
        ctx.accounts.wrapped_escrow.account(),
        ctx.accounts.wrapped_underlying_mint.account(),
        wp.tick_current_index,
        clock.epoch,
    )?;

    let floor_sp = tick_to_sqrt_price_x64(floor_tick)?;
    let div_bps = price_delta_bps(floor_sp, wp.sqrt_price) as u64;

    // Zero-copy split-field borrow: ZERO 1KiB stack copy of `PairTwapRing`!
    let pair = &mut *ctx.accounts.managed_pair;
    let recorded = pair
        .twap_ring
        .record(clock.unix_timestamp, clock.slot, wp.sqrt_price, div_bps, 0);
    let twap_vol_bps = pair
        .twap_ring
        .twap_vol_bps(pair.whirlpool_fee_lever.twap_window_secs);

    let next_fee_bps = pair
        .whirlpool_fee_lever
        .evaluate_twap_with_step_gate(&pair.twap_ring, div_bps, recorded);
    let next_burn_bps = pair
        .burn_split_lever
        .evaluate_twap_with_step_gate(&pair.twap_ring, div_bps, recorded);
    pair.last_floor_tick = floor_tick;
    pair.last_backing_ratio_x64 = u128_to_limbs(new_ratio_x64);
    let has_fee_auth = pair.has_fee_authority();

    // If `managed_pair` PDA holds Whirlpool fee authority, CPI `Whirlpool::set_fee_rate` in real time
    // whenever Orca's live `fee_rate` differs (deadzone flash-down to 2 bp OR surge-up)!
    if has_fee_auth {
        let orca_fee_rate = next_fee_bps
            .saturating_mul(100)
            .min(MAX_WHIRLPOOL_FEE_RATE);
        if wp.fee_rate != orca_fee_rate {
            let bump_slice = [pair_bump];
            let pda_seeds = [
                Seed::from(MANAGED_PAIR_SEED),
                Seed::from(asset_mint_key.as_ref()),
                Seed::from(bump_slice.as_ref()),
            ];
            let pda_signer = [PSigner::from(&pda_seeds)];
            whirlpool_set_fee_rate(
                [
                    ctx.accounts.whirlpools_config.account(),
                    ctx.accounts.whirlpool.account(),
                    ctx.accounts.managed_pair.account(),
                ],
                orca_fee_rate,
                &pda_signer,
            )?;
        }
    }

    let ev = AdaptiveFeeCranked {
        managed_pair: pair_key,
        whirlpool_fee_bps: next_fee_bps,
        burn_bps: next_burn_bps,
        twap_vol_bps,
        spot_vs_floor_div_bps: div_bps,
        obs_recorded: u8::from(recorded),
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// -----------------------------------------------------------------------------
// [25] creator_tune_pair_levers — Bounded Creator Tuning (0 Custody!)
// -----------------------------------------------------------------------------

#[derive(Accounts)]
pub struct CreatorTunePairLevers {
    pub creator: Signer,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
}

pub fn handle_creator_tune_pair_levers(
    ctx: &mut Context<CreatorTunePairLevers>,
    args: CreatorTuneLeversArgs,
) -> Result<()> {
    let pair = &mut ctx.accounts.managed_pair;
    // Reject if creator was permanently renounced OR wrong signer
    require!(
        !addr_eq(&pair.creator, &Address::default())
            && addr_eq(&pair.creator, ctx.accounts.creator.address()),
        ToroError::Unauthorized
    );

    if let Some(new_fee) = args.new_whirlpool_fee_bps {
        pair.whirlpool_fee_lever.creator_override(
            new_fee,
            args.new_whirlpool_min_bps,
            args.new_whirlpool_max_bps,
            args.new_whirlpool_mode,
            1,
            MAX_WHIRLPOOL_FEE_BPS,
        )?;
    }
    if let Some(new_burn) = args.new_burn_bps {
        pair.burn_split_lever.creator_override(
            new_burn,
            None,
            None,
            args.new_burn_mode,
            MIN_BURN_SHARE_BPS,
            MAX_BURN_SHARE_BPS,
        )?;
    }
    if let Some(new_harvest) = args.new_creator_harvest_bps {
        require!(new_harvest <= MAX_CREATOR_HARVEST_BPS, ToroError::InvalidBps);
        if new_harvest > 0 {
            require!(
                !addr_eq(&pair.creator_fee_asset_ata, &pair.pair_asset_ata)
                    && !addr_eq(&pair.creator_fee_torosol_ata, &pair.pair_torosol_ata)
                    && !addr_eq(&pair.creator_fee_asset_ata, &Address::default())
                    && !addr_eq(&pair.creator_fee_torosol_ata, &Address::default()),
                ToroError::InvalidTokenAccount
            );
        }
        let pre = pair
            .protocol_fee_bps_floor
            .checked_add(pair.crank_tip_bps)
            .and_then(|v| v.checked_add(new_harvest))
            .ok_or(ToroError::InvalidBps)?;
        require!(pre <= MAX_PRE_SPLIT_BPS, ToroError::InvalidBps);
        pair.creator_harvest_bps = new_harvest;
    }
    if let Some(new_tip) = args.new_crank_tip_bps {
        require!(new_tip <= MAX_CRANK_TIP_BPS, ToroError::InvalidBps);
        let pre = pair
            .protocol_fee_bps_floor
            .checked_add(new_tip)
            .and_then(|v| v.checked_add(pair.creator_harvest_bps))
            .ok_or(ToroError::InvalidBps)?;
        require!(pre <= MAX_PRE_SPLIT_BPS, ToroError::InvalidBps);
        pair.crank_tip_bps = new_tip;
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// [26] renounce_pair_creator — Irreversible Creator Renounce
// -----------------------------------------------------------------------------

#[event_cpi]
#[derive(Accounts)]
pub struct RenouncePairCreator {
    pub creator: Signer,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
}

pub fn handle_renounce_pair_creator(ctx: &mut Context<RenouncePairCreator>) -> Result<()> {
    let pair_key = *ctx.accounts.managed_pair.account().address();
    let pair = &mut ctx.accounts.managed_pair;
    require!(
        !addr_eq(&pair.creator, &Address::default())
            && addr_eq(&pair.creator, ctx.accounts.creator.address()),
        ToroError::Unauthorized
    );
    pair.creator = Address::default();
    pair.creator_harvest_bps = 0;
    pair.whirlpool_fee_lever.on_creator_renounced();
    pair.burn_split_lever.on_creator_renounced();

    let ev = PairCreatorRenounced {
        managed_pair: pair_key,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// -----------------------------------------------------------------------------
// [27] swap_managed_pair — Permissionless Whirlpool Swap + Native PR #1508 Ratchet
// -----------------------------------------------------------------------------

#[event_cpi]
#[derive(Accounts)]
pub struct SwapManagedPair {
    #[account(mut)]
    pub trader: Signer,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
    #[account(
        init_if_needed,
        payer = trader,
        seeds = [ACTOR_REF_SEED, managed_pair.account().address().as_ref(), trader.address().as_ref()],
        bump,
    )]
    pub actor_ref: Account<PairActorRef>,
    pub asset_mint: UncheckedAccount,
    pub torosol_mint: UncheckedAccount,
    #[account(mut)]
    pub whirlpool: UncheckedAccount,
    #[account(mut)]
    pub trader_ata_a: UncheckedAccount,
    #[account(mut)]
    pub trader_ata_b: UncheckedAccount,
    #[account(mut)]
    pub pair_asset_ata: UncheckedAccount,
    #[account(mut)]
    pub pair_torosol_ata: UncheckedAccount,
    #[account(mut)]
    pub token_vault_a: UncheckedAccount,
    #[account(mut)]
    pub token_vault_b: UncheckedAccount,
    #[account(mut)]
    pub tick_array_0: UncheckedAccount,
    #[account(mut)]
    pub tick_array_1: UncheckedAccount,
    #[account(mut)]
    pub tick_array_2: UncheckedAccount,
    #[account(mut)]
    pub oracle: UncheckedAccount,
    pub token_program_a: UncheckedAccount,
    pub token_program_b: UncheckedAccount,
    pub memo_program: UncheckedAccount,
    pub orca_program: UncheckedAccount,
    pub system_program: Program<System>,
}

pub fn handle_swap_managed_pair(
    ctx: &mut Context<SwapManagedPair>,
    amount_in: u64,
    min_amount_out: u64,
    sqrt_price_limit: u128,
    a_to_b: bool,
    hook_a_len: u8,
    hook_b_len: u8,
) -> Result<()> {
    require!(amount_in > 0, ToroError::ZeroOutput);
    let clock = Clock::get()?;
    let pair_key = *ctx.accounts.managed_pair.account().address();
    let asset_mint_key = ctx.accounts.managed_pair.asset_mint;
    let trader_key = *ctx.accounts.trader.address();
    let torosol_is_a = ctx.accounts.managed_pair.is_torosol_a();
    let asset_decimals = ctx.accounts.managed_pair.asset_decimals;

    require!(addr_eq(ctx.accounts.asset_mint.address(), &asset_mint_key), ToroError::InvalidMint);
    require!(addr_eq(ctx.accounts.torosol_mint.address(), &TOROSOL_MINT), ToroError::MustPairWithToroSol);
    require!(addr_eq(ctx.accounts.whirlpool.address(), &ctx.accounts.managed_pair.whirlpool), ToroError::MustPairWithToroSol);
    require!(addr_eq(ctx.accounts.pair_asset_ata.address(), &ctx.accounts.managed_pair.pair_asset_ata), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.pair_torosol_ata.address(), &ctx.accounts.managed_pair.pair_torosol_ata), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.token_vault_a.address(), &ctx.accounts.managed_pair.token_vault_a), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.token_vault_b.address(), &ctx.accounts.managed_pair.token_vault_b), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.memo_program.address(), &MEMO_PROGRAM_ID), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.orca_program.address(), &ORCA_WHIRLPOOL_PROGRAM_ID), ToroError::Unauthorized);
    // Audit #768 CRITICAL #1: validate token_program_a/b against SPL/T22 and exact mint owners!
    if torosol_is_a {
        validate_spl_token_program(ctx.accounts.token_program_a.account(), ctx.accounts.torosol_mint.account())?;
        validate_spl_token_program(ctx.accounts.token_program_b.account(), ctx.accounts.asset_mint.account())?;
    } else {
        validate_spl_token_program(ctx.accounts.token_program_a.account(), ctx.accounts.asset_mint.account())?;
        validate_spl_token_program(ctx.accounts.token_program_b.account(), ctx.accounts.torosol_mint.account())?;
    }

    // Initialize PairActorRef metadata on first touch
    if addr_eq(&ctx.accounts.actor_ref.actor, &Address::default()) {
        ctx.accounts.actor_ref.managed_pair = pair_key;
        ctx.accounts.actor_ref.actor = trader_key;
        ctx.accounts.actor_ref.bump = ctx.bumps.actor_ref;
    }

    // 1. Evaluate PR #1508 dual quadratic repetition fee (`max(fast, slow)`, quieter-side `min(src, dst)`)
    let mut cfg = ctx.accounts.managed_pair.slot_ref_config;
    let mut v_slot = ctx.accounts.managed_pair.vault_slot_ref_slot;
    let mut v_scnt = ctx.accounts.managed_pair.vault_slot_ref_count;
    let mut v_win = ctx.accounts.managed_pair.vault_window;
    let mut v_wcnt = ctx.accounts.managed_pair.vault_window_count;
    let mut a_slot = ctx.accounts.actor_ref.slot;
    let mut a_scnt = ctx.accounts.actor_ref.slot_count;
    let mut a_win = ctx.accounts.actor_ref.window;
    let mut a_wcnt = ctx.accounts.actor_ref.window_count;

    let (eff_bps, ref_fee) = evaluate_slot_ref_fee(
        &mut cfg,
        &mut a_slot,
        &mut a_scnt,
        &mut a_win,
        &mut a_wcnt,
        &mut v_slot,
        &mut v_scnt,
        &mut v_win,
        &mut v_wcnt,
        clock.slot,
        amount_in,
    )?;

    ctx.accounts.managed_pair.slot_ref_config = cfg;
    ctx.accounts.managed_pair.vault_slot_ref_slot = v_slot;
    ctx.accounts.managed_pair.vault_slot_ref_count = v_scnt;
    ctx.accounts.managed_pair.vault_window = v_win;
    ctx.accounts.managed_pair.vault_window_count = v_wcnt;
    ctx.accounts.actor_ref.slot = a_slot;
    ctx.accounts.actor_ref.slot_count = a_scnt;
    ctx.accounts.actor_ref.window = a_win;
    ctx.accounts.actor_ref.window_count = a_wcnt;

    let input_is_torosol = (a_to_b && torosol_is_a) || (!a_to_b && !torosol_is_a);
    let swap_amount = amount_in.checked_sub(ref_fee).ok_or(ToroError::ZeroOutput)?;
    require!(swap_amount > 0, ToroError::ZeroOutput);

    // 2. Collect PR #1508 repetition fee strictly INTO ManagedPair PDA ATA -> feeds 60/40 + burnt-toroSOL!
    if ref_fee > 0 {
        let (src_ata, dst_ata, mint_view, tok_prog, dec) = if a_to_b {
            (
                ctx.accounts.trader_ata_a.account(),
                if torosol_is_a {
                    ctx.accounts.pair_torosol_ata.account()
                } else {
                    ctx.accounts.pair_asset_ata.account()
                },
                if torosol_is_a {
                    ctx.accounts.torosol_mint.account()
                } else {
                    ctx.accounts.asset_mint.account()
                },
                *ctx.accounts.token_program_a.address(),
                if torosol_is_a { 9 } else { asset_decimals },
            )
        } else {
            (
                ctx.accounts.trader_ata_b.account(),
                if torosol_is_a {
                    ctx.accounts.pair_asset_ata.account()
                } else {
                    ctx.accounts.pair_torosol_ata.account()
                },
                if torosol_is_a {
                    ctx.accounts.asset_mint.account()
                } else {
                    ctx.accounts.torosol_mint.account()
                },
                *ctx.accounts.token_program_b.address(),
                if torosol_is_a { asset_decimals } else { 9 },
            )
        };
        let pre_pda = read_token_amount(dst_ata)?;
        token_transfer_checked_raw(
            &tok_prog,
            src_ata,
            mint_view,
            dst_ata,
            ctx.accounts.trader.account(),
            ref_fee,
            dec,
            &[],
        )?;
        let actual_ref_fee = read_token_amount(dst_ata)?.saturating_sub(pre_pda);
        if input_is_torosol {
            ctx.accounts.managed_pair.pending_slot_ref_torosol = ctx
                .accounts
                .managed_pair
                .pending_slot_ref_torosol
                .saturating_add(actual_ref_fee);
            ctx.accounts.managed_pair.slot_ref_config.withheld_torosol = ctx
                .accounts
                .managed_pair
                .slot_ref_config
                .withheld_torosol
                .saturating_add(actual_ref_fee);
            ctx.accounts.actor_ref.total_fees_paid_torosol = ctx
                .accounts
                .actor_ref
                .total_fees_paid_torosol
                .saturating_add(actual_ref_fee);
        } else {
            ctx.accounts.managed_pair.pending_slot_ref_asset = ctx
                .accounts
                .managed_pair
                .pending_slot_ref_asset
                .saturating_add(actual_ref_fee);
            ctx.accounts.managed_pair.slot_ref_config.withheld_asset = ctx
                .accounts
                .managed_pair
                .slot_ref_config
                .withheld_asset
                .saturating_add(actual_ref_fee);
            ctx.accounts.actor_ref.total_fees_paid_asset = ctx
                .accounts
                .actor_ref
                .total_fees_paid_asset
                .saturating_add(actual_ref_fee);
        }
    }

    // 3. Measure post-CPI destination balance delta against `min_amount_out` (100% T22 transfer-fee safe!)
    let pair_bump = ctx.accounts.managed_pair.bump;
    let wp_config_key = ctx.accounts.managed_pair.whirlpools_config;
    let has_fee_auth = ctx.accounts.managed_pair.has_fee_authority();
    let av_pair = *ctx.accounts.managed_pair.account();
    let av_tok_a = *ctx.accounts.token_program_a.account();
    let av_tok_b = *ctx.accounts.token_program_b.account();
    let av_memo = *ctx.accounts.memo_program.account();
    let av_trader = *ctx.accounts.trader.account();
    let av_whirlpool = *ctx.accounts.whirlpool.account();
    let av_asset_mint = *ctx.accounts.asset_mint.account();
    let av_toro_mint = *ctx.accounts.torosol_mint.account();
    let av_trader_a = *ctx.accounts.trader_ata_a.account();
    let av_trader_b = *ctx.accounts.trader_ata_b.account();
    let av_vault_a = *ctx.accounts.token_vault_a.account();
    let av_vault_b = *ctx.accounts.token_vault_b.account();
    let av_ta0 = *ctx.accounts.tick_array_0.account();
    let av_ta1 = *ctx.accounts.tick_array_1.account();
    let av_ta2 = *ctx.accounts.tick_array_2.account();
    let av_oracle = *ctx.accounts.oracle.account();

    let hook_n = usize::from(hook_a_len) + usize::from(hook_b_len);
    let rem = ctx.remaining_accounts();
    require!(rem.len() >= hook_n, ToroError::Unauthorized);
    let hook_accounts = &rem[..hook_n];
    let opt_wp_config = rem.get(hook_n).copied();

    let out_ata = if a_to_b { &av_trader_b } else { &av_trader_a };
    let pre_out = read_token_amount(out_ata)?;
    let (mint_a_view, mint_b_view) = if torosol_is_a {
        (&av_toro_mint, &av_asset_mint)
    } else {
        (&av_asset_mint, &av_toro_mint)
    };

    whirlpool_swap_v2(
        [
            &av_tok_a,
            &av_tok_b,
            &av_memo,
            &av_trader,
            &av_whirlpool,
            mint_a_view,
            mint_b_view,
            &av_trader_a,
            &av_vault_a,
            &av_trader_b,
            &av_vault_b,
            &av_ta0,
            &av_ta1,
            &av_ta2,
            &av_oracle,
        ],
        swap_amount,
        min_amount_out,
        sqrt_price_limit,
        true,
        a_to_b,
        hook_a_len,
        hook_b_len,
        hook_accounts,
        &[],
    )?;

    let post_out = read_token_amount(out_ata)?;
    let actual_out = post_out.saturating_sub(pre_out);
    require!(actual_out >= min_amount_out, ToroError::SlippageExceeded);

    // 4. Record lag-integrated TWAP & compose realtime Orca `fee_rate` lever (deadzone flash-down
    //    to `2 bp` + surge-up) WITH PR #1508 quadratic ratchet (#999)!
    let wp_after = parse_whirlpool(&av_whirlpool)?;
    let floor_sp = tick_to_sqrt_price_x64(ctx.accounts.managed_pair.last_floor_tick)
        .unwrap_or(wp_after.sqrt_price);
    let div_bps = price_delta_bps(floor_sp, wp_after.sqrt_price) as u64;
    let pair = &mut *ctx.accounts.managed_pair;
    let recorded = pair.twap_ring.record(
        clock.unix_timestamp,
        clock.slot,
        wp_after.sqrt_price,
        div_bps,
        amount_in,
    );
    let next_fee_bps = pair
        .whirlpool_fee_lever
        .evaluate_twap_with_step_gate(&pair.twap_ring, div_bps, recorded);
    if has_fee_auth {
        if let Some(cfg_view) = opt_wp_config {
            require!(addr_eq(cfg_view.address(), &wp_config_key), ToroError::Unauthorized);
            let orca_fee_rate = next_fee_bps
                .saturating_mul(100)
                .min(MAX_WHIRLPOOL_FEE_RATE);
            if wp_after.fee_rate != orca_fee_rate {
                let bump_slice = [pair_bump];
                let pda_seeds = [
                    Seed::from(MANAGED_PAIR_SEED),
                    Seed::from(asset_mint_key.as_ref()),
                    Seed::from(bump_slice.as_ref()),
                ];
                let pda_signer = [PSigner::from(&pda_seeds)];
                whirlpool_set_fee_rate(
                    [&cfg_view, &av_whirlpool, &av_pair],
                    orca_fee_rate,
                    &pda_signer,
                )?;
            }
        }
    }

    let ev = ManagedSwapExecuted {
        managed_pair: pair_key,
        actor: trader_key,
        amount_in,
        amount_out: actual_out,
        slot_ref_fee_bps: eff_bps,
        slot_ref_fee_paid: ref_fee,
        a_to_b: u8::from(a_to_b),
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// -----------------------------------------------------------------------------
// [28] flush_protocol_sink — Permissionlessly Converts `pending_protocol_sink_asset` -> `burnt-toroSOL`
// -----------------------------------------------------------------------------

#[event_cpi]
#[derive(Accounts)]
pub struct FlushProtocolSink {
    pub caller: Signer,
    #[account(mut, seeds = [PROTOCOL_CONFIG_SEED], bump = config.bump)]
    pub config: Account<ProtocolConfig>,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
    pub asset_mint: UncheckedAccount,
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    #[account(mut)]
    pub whirlpool: UncheckedAccount,
    #[account(mut)]
    pub pair_asset_ata: UncheckedAccount,
    #[account(mut)]
    pub pair_torosol_ata: UncheckedAccount,
    #[account(mut)]
    pub token_vault_a: UncheckedAccount,
    #[account(mut)]
    pub token_vault_b: UncheckedAccount,
    #[account(mut)]
    pub tick_array_0: UncheckedAccount,
    #[account(mut)]
    pub tick_array_1: UncheckedAccount,
    #[account(mut)]
    pub tick_array_2: UncheckedAccount,
    #[account(mut)]
    pub oracle: UncheckedAccount,
    pub token_program_a: UncheckedAccount,
    pub token_program_b: UncheckedAccount,
    pub memo_program: UncheckedAccount,
    pub orca_program: UncheckedAccount,
}

/// Permissionlessly swaps accumulated `pending_protocol_sink_asset` into `toroSOL` via
/// the pair's mandatory `Asset / toroSOL` Whirlpool and **BURNS 100%** of the received `toroSOL`
/// into the permanent `burnt-toroSOL` sink!
pub fn handle_flush_protocol_sink(
    ctx: &mut Context<FlushProtocolSink>,
    min_torosol_burned: u64,
    sqrt_price_limit: u128,
    hook_a_len: u8,
    hook_b_len: u8,
) -> Result<()> {
    let sink_asset = ctx.accounts.managed_pair.pending_protocol_sink_asset;
    require!(sink_asset > 0, ToroError::ZeroOutput);

    let asset_mint_key = ctx.accounts.managed_pair.asset_mint;
    let pair_bump = ctx.accounts.managed_pair.bump;
    let torosol_is_a = ctx.accounts.managed_pair.is_torosol_a();

    let clock = Clock::get()?;
    require!(addr_eq(ctx.accounts.asset_mint.address(), &asset_mint_key), ToroError::InvalidMint);
    require!(addr_eq(ctx.accounts.torosol_mint.address(), &TOROSOL_MINT), ToroError::MustPairWithToroSol);
    require!(addr_eq(ctx.accounts.whirlpool.address(), &ctx.accounts.managed_pair.whirlpool), ToroError::MustPairWithToroSol);
    require!(addr_eq(ctx.accounts.pair_asset_ata.address(), &ctx.accounts.managed_pair.pair_asset_ata), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.pair_torosol_ata.address(), &ctx.accounts.managed_pair.pair_torosol_ata), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.token_vault_a.address(), &ctx.accounts.managed_pair.token_vault_a), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.token_vault_b.address(), &ctx.accounts.managed_pair.token_vault_b), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.memo_program.address(), &MEMO_PROGRAM_ID), ToroError::Unauthorized);
    require!(addr_eq(ctx.accounts.orca_program.address(), &ORCA_WHIRLPOOL_PROGRAM_ID), ToroError::Unauthorized);

    // Audit #768 CRITICAL #4: Anti-MEV Sandwich TWAP + Floor Guard on permissionless flush!
    let wp = parse_whirlpool(ctx.accounts.whirlpool.account())?;
    let _safe_anchor = verify_spot_vs_twap_guard(
        &ctx.accounts.managed_pair.twap_ring,
        ctx.accounts.managed_pair.whirlpool_fee_lever.twap_window_secs,
        wp.sqrt_price,
        wp.tick_current_index,
        ctx.accounts.managed_pair.max_spot_twap_dev_bps,
    )?;
    let ref_sp = ctx
        .accounts
        .managed_pair
        .twap_ring
        .reference_price_x64(ctx.accounts.managed_pair.whirlpool_fee_lever.twap_window_secs)
        .unwrap_or(wp.sqrt_price);
    let twap_expected_toro =
        compute_pda_floor_value_in_torosol(sink_asset, 0, ref_sp, torosol_is_a)?;
    let ref_expected_toro = if ctx.accounts.managed_pair.pair_kind == PairKind::StakePoolLst as u8 {
        let floor_sp = tick_to_sqrt_price_x64(ctx.accounts.managed_pair.last_floor_tick)
            .unwrap_or(ref_sp);
        let floor_expected_toro =
            compute_pda_floor_value_in_torosol(sink_asset, 0, floor_sp, torosol_is_a)?;
        core::cmp::max(twap_expected_toro, floor_expected_toro)
    } else {
        twap_expected_toro
    };
    let (_, _, asset_t22_bps, _) =
        parse_mint_supply_and_fee(ctx.accounts.asset_mint.account(), clock.epoch)?;
    let (_, _, toro_t22_bps, _) =
        parse_mint_supply_and_fee(ctx.accounts.torosol_mint.account(), clock.epoch)?;
    let allowance_bps = u128::from(ctx.accounts.managed_pair.max_spot_twap_dev_bps)
        .saturating_add(u128::from(wp.fee_rate / 100))
        .saturating_add(u128::from(asset_t22_bps))
        .saturating_add(u128::from(toro_t22_bps))
        .min(1_500);
    let min_guard_toro = ref_expected_toro
        .saturating_mul(BPS_DENOM.saturating_sub(allowance_bps))
        / BPS_DENOM;
    let eff_min_toro = core::cmp::max(u128::from(min_torosol_burned), min_guard_toro);
    let eff_min_toro_u64 = u64::try_from(eff_min_toro).unwrap_or(u64::MAX);

    // Ensure other reserved Asset balances (pending_slot_ref_asset + keeper_bounty_pool_asset) remain intact!
    let other_reserved_asset = ctx
        .accounts
        .managed_pair
        .pending_slot_ref_asset
        .saturating_add(ctx.accounts.managed_pair.keeper_bounty_pool_asset);

    let pre_toro = parse_token_account(ctx.accounts.pair_torosol_ata.account())?.amount;
    let bump_slice = [pair_bump];
    let pda_seeds = [
        Seed::from(MANAGED_PAIR_SEED),
        Seed::from(asset_mint_key.as_ref()),
        Seed::from(bump_slice.as_ref()),
    ];
    let pda_signer = [PSigner::from(&pda_seeds)];

    let av_tok_a = *ctx.accounts.token_program_a.account();
    let av_tok_b = *ctx.accounts.token_program_b.account();
    let av_memo = *ctx.accounts.memo_program.account();
    let av_pair = *ctx.accounts.managed_pair.account();
    let av_whirlpool = *ctx.accounts.whirlpool.account();
    let av_asset_mint = *ctx.accounts.asset_mint.account();
    let av_toro_mint = *ctx.accounts.torosol_mint.account();
    let av_pair_asset_ata = *ctx.accounts.pair_asset_ata.account();
    let av_pair_toro_ata = *ctx.accounts.pair_torosol_ata.account();
    let av_vault_a = *ctx.accounts.token_vault_a.account();
    let av_vault_b = *ctx.accounts.token_vault_b.account();
    let av_ta0 = *ctx.accounts.tick_array_0.account();
    let av_ta1 = *ctx.accounts.tick_array_1.account();
    let av_ta2 = *ctx.accounts.tick_array_2.account();
    let av_oracle = *ctx.accounts.oracle.account();

    let (mint_a_view, mint_b_view, owner_a_view, owner_b_view) = if torosol_is_a {
        (&av_toro_mint, &av_asset_mint, &av_pair_toro_ata, &av_pair_asset_ata)
    } else {
        (&av_asset_mint, &av_toro_mint, &av_pair_asset_ata, &av_pair_toro_ata)
    };
    // Audit #768 CRITICAL #1: strictly validate token_program_a/b against SPL/T22 AND mint owners!
    validate_spl_token_program(&av_tok_a, mint_a_view)?;
    validate_spl_token_program(&av_tok_b, mint_b_view)?;
    // Selling Asset -> buying toroSOL: if torosol_is_a, B -> A (a_to_b = false); else A -> B (a_to_b = true)
    let a_to_b = !torosol_is_a;

    whirlpool_swap_v2(
        [
            &av_tok_a,
            &av_tok_b,
            &av_memo,
            &av_pair,
            &av_whirlpool,
            mint_a_view,
            mint_b_view,
            owner_a_view,
            &av_vault_a,
            owner_b_view,
            &av_vault_b,
            &av_ta0,
            &av_ta1,
            &av_ta2,
            &av_oracle,
        ],
        sink_asset,
        eff_min_toro_u64,
        sqrt_price_limit,
        true,
        a_to_b,
        hook_a_len,
        hook_b_len,
        ctx.remaining_accounts(),
        &pda_signer,
    )?;

    let post_asset = read_token_amount(&av_pair_asset_ata)?;
    require!(post_asset >= other_reserved_asset, ToroError::CustodyViolation);
    let post_toro = read_token_amount(&av_pair_toro_ata)?;
    let received_toro = post_toro.saturating_sub(pre_toro);
    require!(
        u128::from(received_toro) >= eff_min_toro && received_toro > 0,
        ToroError::SlippageExceeded
    );

    // Permanently BURN 100% of received `toroSOL` into the `burnt-toroSOL` sink!
    token_burn_raw(
        &TOKEN_2022_PROGRAM_ID,
        &av_pair_toro_ata,
        &av_toro_mint,
        &av_pair,
        received_toro,
        &pda_signer,
    )?;

    let pair_key = *av_pair.address();
    ctx.accounts.managed_pair.pending_protocol_sink_asset = 0;
    ctx.accounts.managed_pair.total_torosol_burned = ctx
        .accounts
        .managed_pair
        .total_torosol_burned
        .saturating_add(received_toro);
    ctx.accounts.config.total_torosol_burned = ctx
        .accounts
        .config
        .total_torosol_burned
        .saturating_add(received_toro);

    let burn_ev = ToroSolBurnedToSink {
        funder: pair_key,
        sol_lamports: 0,
        torosol_burned: received_toro,
        total_torosol_burned: ctx.accounts.config.total_torosol_burned,
        source_tag: SINK_SOURCE_LIQ_MANAGER,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &burn_ev,
    )?;

    let ev = Crank6040Executed {
        managed_pair: pair_key,
        asset_burned: 0,
        torosol_burned: received_toro,
        asset_added_liq: 0,
        torosol_added_liq: 0,
        liquidity_delta_lo: 0,
        protocol_sink_asset: sink_asset,
        burn_bps_used: ctx.accounts.managed_pair.burn_split_lever.current_bps,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// -----------------------------------------------------------------------------
// [29] rebalance_inventory — Permissionless 0-Custody StakePool LST Inventory Rebalance
//      (Covers Keeper v2.73 compact-LP ask-restock & SOL-replenish with ZERO EOA custody!)
// -----------------------------------------------------------------------------

#[event_cpi]
#[derive(Accounts)]
pub struct RebalanceInventory {
    pub caller: Signer,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
    /// Per-pair native SOL bridge PDA (`seeds = [SOL_BRIDGE_SEED, managed_pair]`, 0 EOA custody!).
    #[account(mut)]
    pub sol_bridge: UncheckedAccount,
    #[account(mut)]
    pub asset_stake_pool: UncheckedAccount,
    pub asset_withdraw_authority: UncheckedAccount,
    #[account(mut)]
    pub asset_reserve_stake: UncheckedAccount,
    #[account(mut)]
    pub asset_manager_fee_account: UncheckedAccount,
    #[account(mut)]
    pub asset_mint: UncheckedAccount,
    #[account(mut)]
    pub torosol_stake_pool: UncheckedAccount,
    pub torosol_withdraw_authority: UncheckedAccount,
    #[account(mut)]
    pub torosol_reserve_stake: UncheckedAccount,
    #[account(mut)]
    pub torosol_manager_fee_account: UncheckedAccount,
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    #[account(mut)]
    pub pair_asset_ata: UncheckedAccount,
    #[account(mut)]
    pub pair_torosol_ata: UncheckedAccount,
    /// Caller's optional fee-surplus bounty ATA (ONLY paid from `keeper_bounty_pool_torosol`, NEVER principal!).
    #[account(mut)]
    pub caller_bounty_torosol_ata: UncheckedAccount,
    pub whirlpool: UncheckedAccount,
    pub position: UncheckedAccount,
    pub clock_sysvar: UncheckedAccount,
    pub stake_history_sysvar: UncheckedAccount,
    pub stake_program: UncheckedAccount,
    pub system_program: Program<System>,
    pub token_2022_program: UncheckedAccount,
    pub asset_stake_pool_program: UncheckedAccount,
    pub torosol_stake_pool_program: UncheckedAccount,
}

/// Permissionlessly balances idle PDA `pending_add_liq_asset` <-> `pending_add_liq_torosol`:
/// - `PairKind::StakePoolLst`: atomic `WithdrawSol -> sol_bridge PDA -> DepositSol(toroSOL)`
/// - `PairKind::WrappedAsset` (Wave A P2-6 #924): atomic TWAP+floor-guarded core Whirlpool `swap_v2`
///   via 10-account `remaining_accounts` tail (`[vault_a, vault_b, ta0, ta1, ta2, oracle, tok_a, tok_b, memo, orca]`)
/// (ZERO EOA custody, strict pre/post floor-value conservation, fee-surplus-only keeper bounty!).
pub fn handle_rebalance_inventory(
    ctx: &mut Context<RebalanceInventory>,
    min_torosol_out: u64,
) -> Result<()> {
    let clock = Clock::get()?;
    let pair_key = *ctx.accounts.managed_pair.account().address();
    let asset_mint_key = ctx.accounts.managed_pair.asset_mint;
    let pair_bump = ctx.accounts.managed_pair.bump;
    let bridge_bump = ctx.accounts.managed_pair.sol_bridge_bump;
    let torosol_is_a = ctx.accounts.managed_pair.is_torosol_a();
    let pair_kind = PairKind::from_u8(ctx.accounts.managed_pair.pair_kind)?;

    require!(
        addr_eq(ctx.accounts.torosol_mint.address(), &TOROSOL_MINT)
            && addr_eq(ctx.accounts.asset_mint.address(), &asset_mint_key)
            && ctx.accounts.asset_mint.account().owned_by(&TOKEN_2022_PROGRAM_ID)
            && ctx.accounts.torosol_mint.account().owned_by(&TOKEN_2022_PROGRAM_ID)
            && addr_eq(ctx.accounts.whirlpool.address(), &ctx.accounts.managed_pair.whirlpool)
            && addr_eq(ctx.accounts.position.address(), &ctx.accounts.managed_pair.position)
            && addr_eq(ctx.accounts.pair_asset_ata.address(), &ctx.accounts.managed_pair.pair_asset_ata)
            && addr_eq(ctx.accounts.pair_torosol_ata.address(), &ctx.accounts.managed_pair.pair_torosol_ata)
            && addr_eq(ctx.accounts.token_2022_program.address(), &TOKEN_2022_PROGRAM_ID),
        ToroError::Unauthorized
    );
    require!(
        !addr_eq(
            ctx.accounts.caller_bounty_torosol_ata.address(),
            ctx.accounts.pair_torosol_ata.address()
        ),
        ToroError::Unauthorized
    );

    // v2.3 (#1144/#1153): Enforce per-pair slot + timestamp cooldown on rebalance_inventory
    // so repeated same-slot calls can NEVER defeat the per-crank 10% depth cap!
    require!(
        clock.slot
            >= ctx
                .accounts
                .managed_pair
                .last_rebalance_slot
                .saturating_add(ctx.accounts.managed_pair.min_rebalance_slots.max(1))
            && clock.unix_timestamp
                >= ctx
                    .accounts
                    .managed_pair
                    .last_rebalance_ts
                    .saturating_add(ctx.accounts.managed_pair.min_crank_cooldown_secs),
        ToroError::CooldownActive
    );

    let wp = parse_whirlpool(ctx.accounts.whirlpool.account())?;
    let pos = parse_position(ctx.accounts.position.account())?;

    // Anti-flash-loan TWAP guard (applies to BOTH StakePoolLst & WrappedAsset!)
    let _safe_tick = verify_spot_vs_twap_guard(
        &ctx.accounts.managed_pair.twap_ring,
        ctx.accounts.managed_pair.whirlpool_fee_lever.twap_window_secs,
        wp.sqrt_price,
        wp.tick_current_index,
        ctx.accounts.managed_pair.max_spot_twap_dev_bps,
    )?;

    let reserved_asset = ctx.accounts.managed_pair.reserved_asset_balance();
    let reserved_toro = ctx.accounts.managed_pair.reserved_torosol_balance();
    let pre_asset = parse_token_account(ctx.accounts.pair_asset_ata.account())?.amount;
    let pre_toro = parse_token_account(ctx.accounts.pair_torosol_ata.account())?.amount;

    let avail_asset = ctx
        .accounts
        .managed_pair
        .pending_add_liq_asset
        .min(pre_asset.saturating_sub(reserved_asset));
    let avail_torosol = ctx
        .accounts
        .managed_pair
        .pending_add_liq_torosol
        .min(pre_toro.saturating_sub(reserved_toro));

    let pair_bump_slice = [pair_bump];
    let pda_seeds = [
        Seed::from(MANAGED_PAIR_SEED),
        Seed::from(asset_mint_key.as_ref()),
        Seed::from(pair_bump_slice.as_ref()),
    ];
    let pda_signer = [PSigner::from(&pda_seeds)];

    let direction: u8;
    match pair_kind {
        PairKind::StakePoolLst => {
            direction = 0;
            require!(
                addr_eq(ctx.accounts.asset_stake_pool.address(), &ctx.accounts.managed_pair.backing_account)
                    && addr_eq(ctx.accounts.asset_stake_pool_program.address(), &ctx.accounts.managed_pair.backing_program)
                    && is_pinned_stake_pool_program(ctx.accounts.torosol_stake_pool_program.address())
                    && addr_eq(ctx.accounts.torosol_stake_pool.address(), &TOROSOL_STAKE_POOL)
                    && addr_eq(ctx.accounts.stake_program.address(), &STAKE_PROGRAM_ID)
                    && addr_eq(ctx.accounts.clock_sysvar.address(), &SYSVAR_CLOCK_ID)
                    && addr_eq(ctx.accounts.stake_history_sysvar.address(), &SYSVAR_STAKE_HISTORY_ID),
                ToroError::InvalidStakePoolProgram
            );
            // Re-derive sol_bridge PDA on-chain to prevent any EOA interception of intermediate SOL!
            let (expected_bridge, expected_bridge_bump) = Address::find_program_address(
                &[SOL_BRIDGE_SEED, pair_key.as_ref()],
                &crate::ID,
            );
            require!(
                addr_eq(ctx.accounts.sol_bridge.address(), &expected_bridge)
                    && expected_bridge_bump == bridge_bump,
                ToroError::Unauthorized
            );
            let asset_nav = parse_stake_pool_nav(ctx.accounts.asset_stake_pool.account())?;
            let toro_nav = parse_stake_pool_nav(ctx.accounts.torosol_stake_pool.account())?;
            require!(
                addr_eq(&asset_nav.pool_mint, &asset_mint_key)
                    && addr_eq(&toro_nav.pool_mint, &TOROSOL_MINT),
                ToroError::MustPairWithToroSol
            );

            // Enforce `inventory_imbalance_bps` before triggering rebalance & bounty!
            let (f_num, f_den) = compute_stake_pool_floor_ratio(
                asset_nav.total_lamports,
                asset_nav.pool_token_supply,
                toro_nav.total_lamports,
                toro_nav.pool_token_supply,
                torosol_is_a,
            )?;
            let floor_sp = ratio_to_sqrt_price_x64(f_num, f_den)?;
            let asset_val_in_toro =
                compute_pda_floor_value_in_torosol(avail_asset, 0, floor_sp, torosol_is_a)?;
            let total_val = asset_val_in_toro.saturating_add(u128::from(avail_torosol));
            require!(total_val > 0, ToroError::ZeroOutput);
            let imbalance_bps = asset_val_in_toro
                .abs_diff(u128::from(avail_torosol))
                .saturating_mul(BPS_DENOM)
                / total_val;
            require!(
                imbalance_bps >= u128::from(ctx.accounts.managed_pair.inventory_imbalance_bps),
                ToroError::InvalidBps
            );

            let convert_asset = compute_lst_balancing_convert_amount(
                wp.sqrt_price,
                pos.tick_lower_index,
                pos.tick_upper_index,
                avail_asset,
                avail_torosol,
                torosol_is_a,
            )?;
            require!(convert_asset > 0, ToroError::ZeroOutput);
            require!(
                pre_asset >= reserved_asset.saturating_add(convert_asset),
                ToroError::CustodyViolation
            );

            let pre_sol = ctx.accounts.sol_bridge.account().lamports();
            let bridge_bump_slice = [bridge_bump];
            let bridge_seeds = [
                Seed::from(SOL_BRIDGE_SEED),
                Seed::from(pair_key.as_ref()),
                Seed::from(bridge_bump_slice.as_ref()),
            ];
            let bridge_signer = [PSigner::from(&bridge_seeds)];

            // 1. Atomic WithdrawSol(asset_stake_pool) -> sol_bridge PDA (0 EOA custody!)
            stake_pool_withdraw_sol_raw(
                ctx.accounts.asset_stake_pool_program.address(),
                [
                    ctx.accounts.asset_stake_pool.account(),
                    ctx.accounts.asset_withdraw_authority.account(),
                    ctx.accounts.managed_pair.account(),
                    ctx.accounts.pair_asset_ata.account(),
                    ctx.accounts.asset_reserve_stake.account(),
                    ctx.accounts.sol_bridge.account(),
                    ctx.accounts.asset_manager_fee_account.account(),
                    ctx.accounts.asset_mint.account(),
                    ctx.accounts.clock_sysvar.account(),
                    ctx.accounts.stake_history_sysvar.account(),
                    ctx.accounts.stake_program.account(),
                    ctx.accounts.token_2022_program.account(),
                ],
                convert_asset,
                &pda_signer,
            )?;

            let post_sol = ctx.accounts.sol_bridge.account().lamports();
            let sol_received = post_sol.saturating_sub(pre_sol);
            require!(sol_received > 0, ToroError::ZeroOutput);

            // 2. Atomic DepositSol(toroSOL_stake_pool) from sol_bridge PDA -> pair_torosol_ata!
            stake_pool_deposit_sol_raw(
                ctx.accounts.torosol_stake_pool_program.address(),
                [
                    ctx.accounts.torosol_stake_pool.account(),
                    ctx.accounts.torosol_withdraw_authority.account(),
                    ctx.accounts.torosol_reserve_stake.account(),
                    ctx.accounts.sol_bridge.account(),
                    ctx.accounts.pair_torosol_ata.account(),
                    ctx.accounts.torosol_manager_fee_account.account(),
                    ctx.accounts.pair_torosol_ata.account(),
                    ctx.accounts.torosol_mint.account(),
                    ctx.accounts.system_program.account(),
                    ctx.accounts.token_2022_program.account(),
                ],
                sol_received,
                &bridge_signer,
            )?;
        }
        PairKind::WrappedAsset => {
            // Wave A P2-6 (#924): Full WrappedAsset inventory rebalance via core Whirlpool `swap_v2`
            // with strict TWAP + floor-value conservation guard!
            direction = 1;
            require!(
                addr_eq(ctx.accounts.asset_stake_pool.address(), &ctx.accounts.managed_pair.backing_account)
                    && ctx.accounts.whirlpool.account().is_writable(),
                ToroError::Unauthorized
            );
            let _ = parse_verified_wrap_vault(ctx.accounts.asset_stake_pool.account(), &asset_mint_key)?;

            // Audit #972/#969: Fail closed on cold/stale TWAP (< 3 distinct-slot time-spaced obs) —
            // NEVER fall back to manipulable spot price!
            require!(
                ctx.accounts.managed_pair.twap_ring.count >= 3,
                ToroError::SpotTwapDeviationExceeded
            );
            let ref_sp = ctx
                .accounts
                .managed_pair
                .twap_ring
                .twap_price_x64(ctx.accounts.managed_pair.whirlpool_fee_lever.twap_window_secs)
                .ok_or(ToroError::SpotTwapDeviationExceeded)?;
            let asset_val_in_toro =
                compute_pda_floor_value_in_torosol(avail_asset, 0, ref_sp, torosol_is_a)?;
            let total_val = asset_val_in_toro.saturating_add(u128::from(avail_torosol));
            require!(total_val > 0, ToroError::ZeroOutput);
            let imbalance_bps = asset_val_in_toro
                .abs_diff(u128::from(avail_torosol))
                .saturating_mul(BPS_DENOM)
                / total_val;
            require!(
                imbalance_bps >= u128::from(ctx.accounts.managed_pair.inventory_imbalance_bps),
                ToroError::InvalidBps
            );

            // Audit #972/#969: Cap single-crank swap strictly <= 10% of active in-range pool depth
            // (`±1000` ticks around spot) to mathematically kill single-tx sandwiching!
            let depth_tl = wp.tick_current_index.saturating_sub(1_000).max(MIN_TICK_INDEX);
            let depth_tu = wp.tick_current_index.saturating_add(1_000).min(MAX_TICK_INDEX);
            let (depth_a, depth_b) = compute_amounts_for_liquidity(
                wp.sqrt_price,
                depth_tl,
                depth_tu,
                wp.liquidity,
                false,
            )?;
            let active_asset_depth = if torosol_is_a { depth_b } else { depth_a };
            let max_convert_asset = active_asset_depth / 10;
            let convert_asset = compute_lst_balancing_convert_amount(
                wp.sqrt_price,
                pos.tick_lower_index,
                pos.tick_upper_index,
                avail_asset,
                avail_torosol,
                torosol_is_a,
            )?
            .min(max_convert_asset);
            require!(convert_asset > 0, ToroError::ZeroOutput);
            require!(
                pre_asset >= reserved_asset.saturating_add(convert_asset),
                ToroError::CustodyViolation
            );

            let (_, _, asset_t22_bps, _) =
                parse_mint_supply_and_fee(ctx.accounts.asset_mint.account(), clock.epoch)?;
            let (_, _, toro_t22_bps, _) =
                parse_mint_supply_and_fee(ctx.accounts.torosol_mint.account(), clock.epoch)?;
            let expected_toro =
                compute_pda_floor_value_in_torosol(convert_asset, 0, ref_sp, torosol_is_a)?;
            let allowance_bps = u128::from(wp.fee_rate / 100)
                .saturating_add(u128::from(asset_t22_bps))
                .saturating_add(u128::from(toro_t22_bps))
                .saturating_add(150)
                .min(1_000);
            let min_guard_toro = expected_toro
                .saturating_mul(BPS_DENOM.saturating_sub(allowance_bps))
                / BPS_DENOM;
            let eff_min_toro = core::cmp::max(u128::from(min_torosol_out), min_guard_toro);
            let eff_min_toro_u64 = u64::try_from(eff_min_toro).unwrap_or(u64::MAX);

            let vault_a_key = ctx.accounts.managed_pair.token_vault_a;
            let vault_b_key = ctx.accounts.managed_pair.token_vault_b;
            let av_pair = *ctx.accounts.managed_pair.account();
            let av_wp = *ctx.accounts.whirlpool.account();
            let av_asset_mint = *ctx.accounts.asset_mint.account();
            let av_toro_mint = *ctx.accounts.torosol_mint.account();
            let av_pair_asset_ata = *ctx.accounts.pair_asset_ata.account();
            let av_pair_toro_ata = *ctx.accounts.pair_torosol_ata.account();

            let (mint_a_view, mint_b_view, owner_a_view, owner_b_view) = if torosol_is_a {
                (&av_toro_mint, &av_asset_mint, &av_pair_toro_ata, &av_pair_asset_ata)
            } else {
                (&av_asset_mint, &av_toro_mint, &av_pair_asset_ata, &av_pair_toro_ata)
            };

            let rem = ctx.remaining_accounts();
            require!(rem.len() >= 10, ToroError::Unauthorized);
            let av_vault_a = &rem[0];
            let av_vault_b = &rem[1];
            let av_ta0 = &rem[2];
            let av_ta1 = &rem[3];
            let av_ta2 = &rem[4];
            let av_oracle = &rem[5];
            let av_tok_a = &rem[6];
            let av_tok_b = &rem[7];
            let av_memo = &rem[8];
            let av_orca = &rem[9];
            require!(
                addr_eq(av_vault_a.address(), &vault_a_key)
                    && addr_eq(av_vault_b.address(), &vault_b_key)
                    && addr_eq(av_memo.address(), &MEMO_PROGRAM_ID)
                    && addr_eq(av_orca.address(), &ORCA_WHIRLPOOL_PROGRAM_ID),
                ToroError::Unauthorized
            );
            validate_spl_token_program(av_tok_a, mint_a_view)?;
            validate_spl_token_program(av_tok_b, mint_b_view)?;

            let a_to_b = !torosol_is_a;
            let sqrt_limit = if a_to_b {
                MIN_SQRT_PRICE_X64
            } else {
                MAX_SQRT_PRICE_X64
            };
            whirlpool_swap_v2(
                [
                    av_tok_a,
                    av_tok_b,
                    av_memo,
                    &av_pair,
                    &av_wp,
                    mint_a_view,
                    mint_b_view,
                    owner_a_view,
                    av_vault_a,
                    owner_b_view,
                    av_vault_b,
                    av_ta0,
                    av_ta1,
                    av_ta2,
                    av_oracle,
                ],
                convert_asset,
                eff_min_toro_u64,
                sqrt_limit,
                true,
                a_to_b,
                0,
                0,
                &rem[10..],
                &pda_signer,
            )?;

            let post_asset_chk = read_token_amount(&av_pair_asset_ata)?;
            let post_toro_chk = read_token_amount(&av_pair_toro_ata)?;
            let toro_delta = post_toro_chk.saturating_sub(pre_toro);
            require!(
                u128::from(toro_delta) >= eff_min_toro && toro_delta > 0,
                ToroError::SlippageExceeded
            );
            let tol_asset = bps_mul_floor(convert_asset, allowance_bps as u16)?.saturating_add(16);
            verify_pda_floor_value_conservation(
                pre_asset,
                pre_toro,
                post_asset_chk,
                post_toro_chk,
                ref_sp,
                torosol_is_a,
                tol_asset,
                16,
            )?;
        }
    }

    let post_asset = parse_token_account(ctx.accounts.pair_asset_ata.account())?.amount;
    let post_toro = parse_token_account(ctx.accounts.pair_torosol_ata.account())?.amount;
    require!(
        post_asset >= reserved_asset && post_toro >= reserved_toro,
        ToroError::CustodyViolation
    );
    let toro_received = post_toro.saturating_sub(pre_toro);
    require!(toro_received >= min_torosol_out && toro_received > 0, ToroError::SlippageExceeded);

    // 3. Pay optional keeper bounty STRICTLY from fee-surplus `keeper_bounty_pool_torosol` (NEVER LP principal!)
    let bounty_paid = ctx.accounts.managed_pair.keeper_bounty_pool_torosol.min(
        bps_mul_floor(toro_received, MAX_CRANK_TIP_BPS)?,
    );
    if bounty_paid > 0 {
        let caller_acc = parse_token_account(ctx.accounts.caller_bounty_torosol_ata.account())?;
        require!(addr_eq(&caller_acc.mint, &TOROSOL_MINT), ToroError::MustPairWithToroSol);
        token_transfer_checked_raw(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.pair_torosol_ata.account(),
            ctx.accounts.torosol_mint.account(),
            ctx.accounts.caller_bounty_torosol_ata.account(),
            ctx.accounts.managed_pair.account(),
            bounty_paid,
            9,
            &pda_signer,
        )?;
        ctx.accounts.managed_pair.keeper_bounty_pool_torosol = ctx
            .accounts
            .managed_pair
            .keeper_bounty_pool_torosol
            .saturating_sub(bounty_paid);
    }

    // 4. Update PDA pending_add_liq accounting (strict 0-custody!)
    let actual_asset_spent = pre_asset.saturating_sub(post_asset);
    ctx.accounts.managed_pair.pending_add_liq_asset = ctx
        .accounts
        .managed_pair
        .pending_add_liq_asset
        .saturating_sub(actual_asset_spent);
    ctx.accounts.managed_pair.pending_add_liq_torosol = ctx
        .accounts
        .managed_pair
        .pending_add_liq_torosol
        .saturating_add(toro_received);
    ctx.accounts.managed_pair.last_rebalance_slot = clock.slot;
    ctx.accounts.managed_pair.last_rebalance_ts = clock.unix_timestamp;

    let ev = InventoryRebalanced {
        managed_pair: pair_key,
        asset_converted: actual_asset_spent,
        torosol_received: toro_received,
        keeper_bounty_paid: bounty_paid,
        direction,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// -----------------------------------------------------------------------------
// [30] handle_graph — Permissionless Conditional 50/50 Width-vs-Depth Graph Expansion
//      (Board #760 / #761 / #763: Tier 0 Member Preferred -> Tier 1 $263K 12Nqk2jy Empire ->
//       Tier 2 Permissionless Pyth PriceUpdateV2 on Canonical Orca!)
// -----------------------------------------------------------------------------

/// Verified Pyth Pull Oracle `PriceUpdateV2` fields (zero external crate deps, fixed byte offsets!).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedPythPrice {
    pub feed_id: [u8; 32],
    pub price: i64,
    pub conf: u64,
    pub expo: i32,
    pub publish_time: i64,
}

/// Parses & strictly verifies a Pyth `PriceUpdateV2` payload (Board #763):
/// - `data[0..8] == PYTH_PRICE_UPDATE_V2_DISC` (`[34, 241, 35, 99, 157, 126, 244, 205]`)
/// - `verification_level == 1` (`Full`, byte 40)
/// - `price > 0` (`73..81`)
/// - freshness: `now_ts >= publish_time && now_ts - publish_time <= max_age_secs` (clamped `1..=120`)
/// - confidence band: `conf * 10_000 <= price * 500` (`<= 5.00%`)
pub fn parse_and_verify_pyth_price_update_v2_bytes(
    d: &[u8],
    now_ts: i64,
    max_oracle_age_secs: i64,
) -> Result<ParsedPythPrice> {
    require!(d.len() >= 101, ToroError::InvalidPool);
    require!(d[0..8] == PYTH_PRICE_UPDATE_V2_DISC, ToroError::InvalidPool);
    require!(d[40] == 1, ToroError::InvalidPool); // VerificationLevel::Full
    let mut feed_id = [0u8; 32];
    feed_id.copy_from_slice(&d[41..73]);
    let price = i64::from_le_bytes(d[73..81].try_into().unwrap());
    let conf = read_u64(d, 81);
    let expo = read_i32(d, 89);
    let publish_time = i64::from_le_bytes(d[93..101].try_into().unwrap());

    require!(price > 0, ToroError::InvalidPool);
    let max_age = max_oracle_age_secs.clamp(1, DEFAULT_MAX_ORACLE_AGE_SECS);
    // Allow <= 15s Pythnet-vs-Solana mainnet clock skew while enforcing strict max staleness!
    require!(
        publish_time <= now_ts.saturating_add(15)
            && now_ts.saturating_sub(publish_time) <= max_age,
        ToroError::SpotTwapDeviationExceeded
    );
    let lhs = u128::from(conf)
        .checked_mul(BPS_DENOM)
        .ok_or(ToroError::MathOverflow)?;
    let rhs = u128::from(price as u64)
        .checked_mul(PYTH_MAX_CONF_BPS)
        .ok_or(ToroError::MathOverflow)?;
    require!(lhs <= rhs, ToroError::SpotTwapDeviationExceeded);

    Ok(ParsedPythPrice {
        feed_id,
        price,
        conf,
        expo,
        publish_time,
    })
}

#[inline(never)]
pub fn parse_and_verify_pyth_price_update_v2(
    account: &AccountView,
    now_ts: i64,
    max_oracle_age_secs: i64,
) -> Result<ParsedPythPrice> {
    require!(
        account.owned_by(&PYTH_RECEIVER_PROGRAM_ID),
        ToroError::InvalidAccountOwner
    );
    let data = account.try_borrow()?;
    parse_and_verify_pyth_price_update_v2_bytes(&data, now_ts, max_oracle_age_secs)
}

static CANONICAL_QUOTE_MINTS: [Address; 6] = [
    WSOL_MINT,
    USDC_MINT,
    USDT_MINT,
    PYUSD_MINT,
    USDG_MINT,
    USDS_MINT,
];

/// Returns `true` if `mint` is a canonical mainnet quote asset allowed on Tier 1 Empire pools (v2.3).
#[inline(never)]
pub fn is_canonical_quote_mint(mint: &Address) -> bool {
    let mut i = 0usize;
    while i < CANONICAL_QUOTE_MINTS.len() {
        if addr_eq(mint, &CANONICAL_QUOTE_MINTS[i]) {
            return true;
        }
        i += 1;
    }
    false
}

/// Canonical pinned Pyth `PriceUpdateV2` feed ID binding for Tier 2 quote mints (v2.3 #1144).
#[inline(never)]
pub fn expected_pyth_feed_id(mint: &Address) -> Option<[u8; 32]> {
    if addr_eq(mint, &WSOL_MINT) {
        Some(PYTH_FEED_SOL_USD)
    } else if addr_eq(mint, &USDC_MINT) {
        Some(PYTH_FEED_USDC_USD)
    } else if addr_eq(mint, &USDT_MINT) {
        Some(PYTH_FEED_USDT_USD)
    } else {
        None
    }
}

/// Converts a verified `ParsedPythPrice` + pool mint decimals into expected Orca `sqrt_price_x64`.
#[inline(never)]
pub fn pyth_price_to_sqrt_price_x64(
    pyth: &ParsedPythPrice,
    dec_a: u8,
    dec_b: u8,
    invert: bool,
) -> Result<u128> {
    if pyth.price <= 0 || !(-18..=18).contains(&pyth.expo) {
        return Err(ToroError::InvalidPool.into());
    }
    let dec_diff = if invert {
        i32::from(dec_a).wrapping_sub(i32::from(dec_b))
    } else {
        i32::from(dec_b).wrapping_sub(i32::from(dec_a))
    };
    let exp10 = pyth.expo.saturating_add(dec_diff);
    if !(-18..=18).contains(&exp10) {
        return Err(ToroError::InvalidPool.into());
    }
    let mut pow10 = 1u128;
    let mut k = exp10.unsigned_abs();
    while k > 0 {
        pow10 = pow10.wrapping_mul(10);
        k -= 1;
    }
    let (mut num, mut den) = if exp10 >= 0 {
        let n = u128::from(pyth.price as u64)
            .checked_mul(pow10)
            .ok_or(ToroError::MathOverflow)?;
        (n, 1u128)
    } else {
        (u128::from(pyth.price as u64), pow10)
    };
    if invert {
        core::mem::swap(&mut num, &mut den);
    }
    ratio_to_sqrt_price_x64(num, den)
}

/// Derives TWAP-implied cross `sqrt_price_x64` (`sqrt(mint_b / mint_a) * 2^64`) for a Tier-0
/// member pool from two `toroSOL`-anchored pair reference `sqrt_price_x64`s (overflow-free `U256`).
#[inline(never)]
pub fn compute_cross_sqrt_price_x64(
    sp_a: u128,
    a_toro_is_a: bool,
    sp_b: u128,
    b_toro_is_a: bool,
) -> Result<u128> {
    if sp_a == 0 || sp_b == 0 {
        return Err(ToroError::InvalidPool.into());
    }
    let (num, den) = match (a_toro_is_a, b_toro_is_a) {
        (true, true) => (U256::mul_u128(sp_b, Q64), U256::from_u128(sp_a)),
        (false, false) => (U256::mul_u128(sp_a, Q64), U256::from_u128(sp_b)),
        (false, true) => (U256::mul_u128(sp_a, sp_b), U256::from_u128(Q64)),
        (true, false) => (U256([0, 0, 0, 1]), U256::mul_u128(sp_a, sp_b)),
    };
    let (q, _) = num.div_rem(den).ok_or(ToroError::MathOverflow)?;
    let out = q.as_u128().ok_or(ToroError::MathOverflow)?;
    if !(MIN_SQRT_PRICE_X64..=MAX_SQRT_PRICE_X64).contains(&out) {
        return Err(ToroError::SpotTwapDeviationExceeded.into());
    }
    Ok(out)
}

/// Checks if `member_account` is a genuine active `toro-protocol` ecosystem member
/// (`LaunchedLst` with `has_managed_pair != 0`, `WrapVault` with bound `managed_pair` + warmed
/// TWAP, or `ManagedPair` with warmed TWAP) matching `counterparty_mint`.
/// Returns `Some(Some((ref_sp, toro_is_a)))` for a `ManagedPair` enabling cross-TWAP verification,
/// `Some(None)` for a verified `LaunchedLst`/`WrapVault`, or `None` if unverified.
#[inline(never)]
fn verify_protocol_member(
    member_account: &AccountView,
    counterparty_mint: &Address,
) -> Option<Option<(u128, bool)>> {
    if !member_account.owned_by(&crate::ID) {
        return None;
    }
    let Ok(data) = member_account.try_borrow() else {
        return None;
    };
    if data.len() < 8 {
        return None;
    }
    let disc = &data[..8];
    if disc == crate::state::LaunchedLst::DISCRIMINATOR
        && data.len() == 8 + core::mem::size_of::<crate::state::LaunchedLst>()
    {
        let mint = read_addr(&data, 8 + core::mem::offset_of!(crate::state::LaunchedLst, mint));
        let has_mp = data[8 + core::mem::offset_of!(crate::state::LaunchedLst, has_managed_pair)];
        if addr_eq(&mint, counterparty_mint) && has_mp != 0 {
            return Some(None);
        }
        return None;
    }
    if disc == crate::wrap::WrapVault::DISCRIMINATOR
        && data.len() == 8 + core::mem::size_of::<crate::wrap::WrapVault>()
    {
        let wmint = read_addr(&data, 8 + core::mem::offset_of!(crate::wrap::WrapVault, wrapped_mint));
        let mp = read_addr(&data, 8 + core::mem::offset_of!(crate::wrap::WrapVault, managed_pair));
        let obs_off = 8
            + core::mem::offset_of!(crate::wrap::WrapVault, twap_ring)
            + core::mem::offset_of!(toro_common::TwapRingBuffer, obs_count);
        if addr_eq(&wmint, counterparty_mint)
            && !addr_eq(&mp, &Address::default())
            && data[obs_off] >= 2
        {
            return Some(None);
        }
        return None;
    }
    if disc == ManagedPair::DISCRIMINATOR && data.len() == 8 + core::mem::size_of::<ManagedPair>() {
        let amint = read_addr(&data, 8 + core::mem::offset_of!(ManagedPair, asset_mint));
        let count_off = 8
            + core::mem::offset_of!(ManagedPair, twap_ring)
            + core::mem::offset_of!(PairTwapRing, count);
        if addr_eq(&amint, counterparty_mint) && data[count_off] >= 2 {
            let last_sp_off = 8
                + core::mem::offset_of!(ManagedPair, twap_ring)
                + core::mem::offset_of!(PairTwapRing, last_price_x64);
            let cp_sp = u128_from_limbs([read_u64(&data, last_sp_off), read_u64(&data, last_sp_off + 8)]);
            let cp_toro_is_a = data[8 + core::mem::offset_of!(ManagedPair, torosol_is_a)] != 0;
            if (MIN_SQRT_PRICE_X64..=MAX_SQRT_PRICE_X64).contains(&cp_sp) {
                return Some(Some((cp_sp, cp_toro_is_a)));
            }
        }
        return None;
    }
    None
}

/// Checks if `member_account` is a genuine active `toro-protocol` ecosystem member matching `counterparty_mint`.
#[inline(never)]
pub fn is_verified_protocol_member(
    member_account: &AccountView,
    counterparty_mint: &Address,
) -> bool {
    verify_protocol_member(member_account, counterparty_mint).is_some()
}

/// Checks if an Orca `WhirlpoolsConfig` account belongs to Stacc's `$263K+` `12Nqk2jy` `proto25` empire.
#[inline(never)]
pub fn is_empire_12nq_whirlpools_config(config_account: &AccountView) -> bool {
    if addr_eq(config_account.address(), &EMPIRE_DEFAULT_ORCA_CONFIG) {
        return true;
    }
    if !config_account.owned_by(&ORCA_WHIRLPOOL_PROGRAM_ID) {
        return false;
    }
    let Ok(d) = config_account.try_borrow() else {
        return false;
    };
    if d.len() < 106 || d[0..8] != WHIRLPOOLS_CONFIG_DISC {
        return false;
    }
    let fee_auth = read_addr(&d, 8);
    addr_eq(&fee_auth, &EMPIRE_CONFIG_AUTHORITY_12NQ)
}

/// Classifies a target `handle_graph` Whirlpool into strict 3-tier hierarchy (v2.3 #1144/#1153):
/// ALL tiers strictly require `target_wp.whirlpools_config in {12Nqk2jy Empire, ORCA_MAINNET_CONFIG}`!
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub fn classify_graph_edge_tier(
    target_wp: &ParsedWhirlpool,
    asset_mint: &Address,
    counterparty_mint: &Address,
    counterparty_member: &AccountView,
    target_whirlpools_config: &AccountView,
    pyth_price_update: &AccountView,
    now_ts: i64,
    max_oracle_age_secs: i64,
    pair_ref_sp: u128,
    pair_toro_is_a: bool,
    dec_a: u8,
    dec_b: u8,
    max_spot_twap_dev_bps: u16,
) -> Result<u8> {
    if !addr_eq(target_whirlpools_config.address(), &target_wp.whirlpools_config) {
        return Err(ToroError::InvalidPool.into());
    }
    let is_empire_cfg = is_empire_12nq_whirlpools_config(target_whirlpools_config);
    let is_orca_mainnet_cfg = addr_eq(&target_wp.whirlpools_config, &ORCA_MAINNET_WHIRLPOOLS_CONFIG);
    if !is_empire_cfg && !is_orca_mainnet_cfg {
        return Err(ToroError::InvalidPool.into());
    }

    // Tier 0: Verified active ecosystem member (+ cross-TWAP guard when ManagedPair)!
    if let Some(opt_cp_twap) = verify_protocol_member(counterparty_member, counterparty_mint) {
        if let Some((cp_ref_sp, cp_toro_is_a)) = opt_cp_twap {
            let (sp_a, a_t, sp_b, b_t) = if addr_eq(&target_wp.token_mint_a, asset_mint) {
                (pair_ref_sp, pair_toro_is_a, cp_ref_sp, cp_toro_is_a)
            } else if addr_eq(&target_wp.token_mint_b, asset_mint) {
                (cp_ref_sp, cp_toro_is_a, pair_ref_sp, pair_toro_is_a)
            } else if addr_eq(&target_wp.token_mint_a, &TOROSOL_MINT) {
                (Q64, true, cp_ref_sp, cp_toro_is_a)
            } else {
                (cp_ref_sp, cp_toro_is_a, Q64, true)
            };
            let expected_sp = compute_cross_sqrt_price_x64(sp_a, a_t, sp_b, b_t)?;
            if price_delta_bps(expected_sp, target_wp.sqrt_price) > u128::from(max_spot_twap_dev_bps) {
                return Err(ToroError::SpotTwapDeviationExceeded.into());
            }
        }
        return Ok(EDGE_TIER_MEMBER);
    }
    // Tier 1: 12Nqk2jy proto25 empire config + canonical quote mint!
    if is_empire_cfg && is_canonical_quote_mint(counterparty_mint) {
        return Ok(EDGE_TIER_EMPIRE_263K);
    }
    // Tier 2: Canonical Orca mainnet config + feed-bound Pyth PriceUpdateV2 matching spot price!
    if is_orca_mainnet_cfg {
        let pyth = parse_and_verify_pyth_price_update_v2(
            pyth_price_update,
            now_ts,
            max_oracle_age_secs,
        )?;
        let Some(expected_feed) = expected_pyth_feed_id(counterparty_mint) else {
            return Err(ToroError::InvalidPool.into());
        };
        if pyth.feed_id != expected_feed {
            return Err(ToroError::InvalidPool.into());
        }
        let invert = addr_eq(&target_wp.token_mint_a, counterparty_mint);
        let expected_sp = pyth_price_to_sqrt_price_x64(&pyth, dec_a, dec_b, invert)?;
        if price_delta_bps(expected_sp, target_wp.sqrt_price) > u128::from(max_spot_twap_dev_bps) {
            return Err(ToroError::SpotTwapDeviationExceeded.into());
        }
        return Ok(EDGE_TIER_PYTH_VERIFIED);
    }
    Err(ToroError::InvalidPool.into())
}

/// Pure Board #760/#761 strict `50/50` Width-vs-Depth conditional decision engine:
/// - Returns `(mode: u8 /*0=depth, 1=width_expand*/, max_budget: u64, eff_bounty_bps: u16)`.
/// - Width expansion activates ONLY when `expand_width && graph_expand_enabled && surplus >= min_expand_surplus && width_allocated_total <= depth_allocated_total`,
///   and strictly caps allocation so cumulative Width never outruns Depth beyond 50/50!
/// - Tier 0 (`EDGE_TIER_MEMBER`) grants `+50 bps` keeper priority bonus (still strictly `<= MAX_CRANK_TIP_BPS = 250`).
pub fn decide_graph_leg(
    expand_width: bool,
    graph_expand_enabled: bool,
    surplus: u64,
    min_expand_surplus: u64,
    depth_allocated_total: u64,
    width_allocated_total: u64,
    edge_tier: u8,
    base_bounty_bps: u16,
) -> Result<(u8, u64, u16)> {
    require!(surplus > 0, ToroError::ZeroOutput);
    let can_expand = expand_width
        && graph_expand_enabled
        && surplus >= min_expand_surplus
        && width_allocated_total <= depth_allocated_total;

    if can_expand {
        // Allocate lagging Width share up to 50% (keeping cumulative Width/Depth balanced 50/50!)
        let lag = depth_allocated_total.saturating_sub(width_allocated_total);
        let half = (surplus / 2).max(1);
        let width_budget = core::cmp::min(surplus, core::cmp::max(lag, half));
        let bonus = if edge_tier == EDGE_TIER_MEMBER {
            MEMBER_PRIORITY_BOUNTY_BONUS_BPS
        } else {
            0
        };
        let eff_bounty_bps = base_bounty_bps
            .saturating_add(bonus)
            .min(MAX_CRANK_TIP_BPS);
        Ok((GRAPH_MODE_WIDTH_EXPAND, width_budget, eff_bounty_bps))
    } else {
        let eff_bounty_bps = base_bounty_bps.min(MAX_CRANK_TIP_BPS);
        Ok((GRAPH_MODE_DEPTH, surplus, eff_bounty_bps))
    }
}

#[event_cpi]
#[derive(Accounts)]
pub struct HandleGraph {
    /// Any permissionless keeper.
    pub caller: Signer,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
    /// Target Whirlpool (mandatory `pair.whirlpool` for Depth; `Asset/Quote` or `toroSOL/Quote` for Width).
    #[account(mut)]
    pub target_whirlpool: UncheckedAccount,
    /// Target Whirlpool's `WhirlpoolsConfig` account (verifies Tier 1 `12Nqk2jy` or Tier 2 Orca mainnet).
    pub target_whirlpools_config: UncheckedAccount,
    /// Optional Tier 0 counterparty ecosystem member PDA (`LaunchedLst` / `WrapVault` / `ManagedPair`; pass `managed_pair` if N/A).
    pub counterparty_member: UncheckedAccount,
    /// Optional Tier 2 Pyth `PriceUpdateV2` account (owned by `rec5EKMG...`; pass `managed_pair` if Tier 0/1).
    pub pyth_price_update: UncheckedAccount,
    /// Target Position (owned by `ORCA_WHIRLPOOL_PROGRAM_ID`, NFT strictly held by `managed_pair` PDA!).
    #[account(mut)]
    pub target_position: UncheckedAccount,
    /// Target Position Token-2022 ATA — MUST be 0-custody owned by `managed_pair` PDA (`amount == 1`)!
    pub target_position_token_account: UncheckedAccount,
    pub target_mint_a: UncheckedAccount,
    pub target_mint_b: UncheckedAccount,
    /// `managed_pair` PDA's ATA for `target_mint_a` (0-custody verified!).
    #[account(mut)]
    pub pda_ata_a: UncheckedAccount,
    /// `managed_pair` PDA's ATA for `target_mint_b` (0-custody verified!).
    #[account(mut)]
    pub pda_ata_b: UncheckedAccount,
    #[account(mut)]
    pub target_vault_a: UncheckedAccount,
    #[account(mut)]
    pub target_vault_b: UncheckedAccount,
    #[account(mut)]
    pub tick_array_lower: UncheckedAccount,
    #[account(mut)]
    pub tick_array_upper: UncheckedAccount,
    /// Caller's optional fee-surplus bounty ATA (`toroSOL`, paid ONLY from `keeper_bounty_pool_torosol`!).
    #[account(mut)]
    pub caller_bounty_torosol_ata: UncheckedAccount,
    #[account(mut)]
    pub pair_torosol_ata: UncheckedAccount,
    pub torosol_mint: UncheckedAccount,
    pub token_program_a: UncheckedAccount,
    pub token_program_b: UncheckedAccount,
    pub memo_program: UncheckedAccount,
    pub orca_program: UncheckedAccount,
}

/// Permissionless `handle_graph` (disc `30`, Board #760/#761/#763):
/// Conditionally routes accumulated harvested LP surplus strictly along a `50/50` Width-vs-Depth
/// balance, strictly preferring Tier 0 `toro-protocol` ecosystem members -> Tier 1 `$263K+` `12Nqk2jy`
/// empire -> Tier 2 permissionless Pyth `PriceUpdateV2` on canonical Orca!
pub fn handle_handle_graph(
    ctx: &mut Context<HandleGraph>,
    expand_width: bool,
    is_new_edge: bool,
    max_oracle_age_secs: i64,
    hook_a_len: u8,
    hook_b_len: u8,
) -> Result<()> {
    let clock = Clock::get()?;
    let pair_key = *ctx.accounts.managed_pair.account().address();
    let asset_mint_key = ctx.accounts.managed_pair.asset_mint;
    let pair_bump = ctx.accounts.managed_pair.bump;
    let pair_whirlpool_key = ctx.accounts.managed_pair.whirlpool;
    let pair_position_key = ctx.accounts.managed_pair.position;

    require!(
        addr_eq(ctx.accounts.memo_program.address(), &MEMO_PROGRAM_ID)
            && addr_eq(ctx.accounts.orca_program.address(), &ORCA_WHIRLPOOL_PROGRAM_ID)
            && addr_eq(ctx.accounts.torosol_mint.address(), &TOROSOL_MINT)
            && addr_eq(ctx.accounts.pair_torosol_ata.address(), &ctx.accounts.managed_pair.pair_torosol_ata),
        ToroError::Unauthorized
    );
    require!(
        !addr_eq(
            ctx.accounts.caller_bounty_torosol_ata.address(),
            ctx.accounts.pair_torosol_ata.address()
        ) && !addr_eq(ctx.accounts.pda_ata_a.address(), ctx.accounts.pda_ata_b.address())
            && !addr_eq(ctx.accounts.target_vault_a.address(), ctx.accounts.target_vault_b.address()),
        ToroError::DuplicateAccount
    );

    // 1. Parse & verify target Whirlpool + token programs + strict 0-custody PDA ownership!
    let target_wp = parse_whirlpool(ctx.accounts.target_whirlpool.account())?;
    require!(
        addr_eq(ctx.accounts.target_mint_a.address(), &target_wp.token_mint_a)
            && addr_eq(ctx.accounts.target_mint_b.address(), &target_wp.token_mint_b)
            && addr_eq(ctx.accounts.target_vault_a.address(), &target_wp.token_vault_a)
            && addr_eq(ctx.accounts.target_vault_b.address(), &target_wp.token_vault_b),
        ToroError::InvalidPool
    );
    // Audit #768 CRITICAL #1: strictly validate token_program_a/b against SPL/T22 AND mint owners!
    validate_spl_token_program(
        ctx.accounts.token_program_a.account(),
        ctx.accounts.target_mint_a.account(),
    )?;
    validate_spl_token_program(
        ctx.accounts.token_program_b.account(),
        ctx.accounts.target_mint_b.account(),
    )?;

    // Pin canonical pair ATAs whenever side A/B is `asset_mint` or `TOROSOL_MINT` so reserved accounting can NEVER be bypassed!
    let pair_asset_ata_key = ctx.accounts.managed_pair.pair_asset_ata;
    let pair_toro_ata_key = ctx.accounts.managed_pair.pair_torosol_ata;
    if addr_eq(&target_wp.token_mint_a, &asset_mint_key) {
        require!(addr_eq(ctx.accounts.pda_ata_a.address(), &pair_asset_ata_key), ToroError::Unauthorized);
    } else if addr_eq(&target_wp.token_mint_a, &TOROSOL_MINT) {
        require!(addr_eq(ctx.accounts.pda_ata_a.address(), &pair_toro_ata_key), ToroError::Unauthorized);
    }
    if addr_eq(&target_wp.token_mint_b, &asset_mint_key) {
        require!(addr_eq(ctx.accounts.pda_ata_b.address(), &pair_asset_ata_key), ToroError::Unauthorized);
    } else if addr_eq(&target_wp.token_mint_b, &TOROSOL_MINT) {
        require!(addr_eq(ctx.accounts.pda_ata_b.address(), &pair_toro_ata_key), ToroError::Unauthorized);
    }

    // Target Whirlpool MUST involve EITHER `pair.asset_mint` OR `TOROSOL_MINT`!
    let a_is_ours = addr_eq(&target_wp.token_mint_a, &asset_mint_key)
        || addr_eq(&target_wp.token_mint_a, &TOROSOL_MINT);
    let b_is_ours = addr_eq(&target_wp.token_mint_b, &asset_mint_key)
        || addr_eq(&target_wp.token_mint_b, &TOROSOL_MINT);
    require!(a_is_ours || b_is_ours, ToroError::MustPairWithToroSol);

    let counterparty_mint = if addr_eq(&target_wp.token_mint_a, &TOROSOL_MINT)
        || addr_eq(&target_wp.token_mint_a, &asset_mint_key)
    {
        target_wp.token_mint_b
    } else {
        target_wp.token_mint_a
    };

    // Strict 0-custody verification on target Position NFT + both PDA ATAs!
    let target_pos = parse_position(ctx.accounts.target_position.account())?;
    require!(
        addr_eq(&target_pos.whirlpool, ctx.accounts.target_whirlpool.address()),
        ToroError::InvalidPosition
    );
    let target_pos_ata = parse_token_account(ctx.accounts.target_position_token_account.account())?;
    verify_zero_custody_token_account(&target_pos_ata, &pair_key, &target_pos.position_mint)?;
    require!(target_pos_ata.amount == 1, ToroError::CustodyViolation);

    let pda_ata_a_parsed = parse_token_account(ctx.accounts.pda_ata_a.account())?;
    verify_zero_custody_token_account(&pda_ata_a_parsed, &pair_key, &target_wp.token_mint_a)?;
    let pda_ata_b_parsed = parse_token_account(ctx.accounts.pda_ata_b.account())?;
    verify_zero_custody_token_account(&pda_ata_b_parsed, &pair_key, &target_wp.token_mint_b)?;

    let (_, dec_a, bps_a, max_a) = parse_mint_supply_and_fee(ctx.accounts.target_mint_a.account(), clock.epoch)?;
    let (_, dec_b, bps_b, max_b) = parse_mint_supply_and_fee(ctx.accounts.target_mint_b.account(), clock.epoch)?;

    let torosol_is_a = ctx.accounts.managed_pair.is_torosol_a();
    let pair_ref_sp = ctx
        .accounts
        .managed_pair
        .twap_ring
        .reference_price_x64(ctx.accounts.managed_pair.whirlpool_fee_lever.twap_window_secs)
        .unwrap_or_else(|| {
            tick_to_sqrt_price_x64(ctx.accounts.managed_pair.last_floor_tick).unwrap_or(Q64)
        });

    // 2. Anti-Flash-Loan TWAP Guard (Board #730/#760)!
    if addr_eq(ctx.accounts.target_whirlpool.address(), &pair_whirlpool_key) {
        let _safe_tick = verify_spot_vs_twap_guard(
            &ctx.accounts.managed_pair.twap_ring,
            ctx.accounts.managed_pair.whirlpool_fee_lever.twap_window_secs,
            target_wp.sqrt_price,
            target_wp.tick_current_index,
            ctx.accounts.managed_pair.max_spot_twap_dev_bps,
        )?;
    }

    // 3. Classify 3-Tier Edge Priority (Tier 0 Member -> Tier 1 $263K 12Nqk2jy -> Tier 2 Pyth!)
    let edge_tier = if addr_eq(ctx.accounts.target_whirlpool.address(), &pair_whirlpool_key) {
        EDGE_TIER_MEMBER
    } else {
        classify_graph_edge_tier(
            &target_wp,
            &asset_mint_key,
            &counterparty_mint,
            ctx.accounts.counterparty_member.account(),
            ctx.accounts.target_whirlpools_config.account(),
            ctx.accounts.pyth_price_update.account(),
            clock.unix_timestamp,
            max_oracle_age_secs,
            pair_ref_sp,
            torosol_is_a,
            dec_a,
            dec_b,
            ctx.accounts.managed_pair.max_spot_twap_dev_bps,
        )?
    };

    // 4. Strict 50/50 Width-vs-Depth Decision normalized into canonical `toroSOL` atoms!
    //    (Wave A P2-4 #924: eliminates 6-dec vs 9-dec 1000x skew across toroUSDC / wBTC / toroSOL!)
    let surplus_asset = ctx.accounts.managed_pair.pending_add_liq_asset;
    let surplus_toro = ctx.accounts.managed_pair.pending_add_liq_torosol;
    let total_surplus = u64::try_from(compute_pda_floor_value_in_torosol(
        surplus_asset,
        surplus_toro,
        pair_ref_sp,
        torosol_is_a,
    )?)
    .unwrap_or(u64::MAX);

    let (mode, max_budget_toro, eff_bounty_bps) = decide_graph_leg(
        expand_width,
        ctx.accounts.managed_pair.graph_expand_enabled != 0,
        total_surplus,
        ctx.accounts.managed_pair.min_expand_surplus,
        ctx.accounts.managed_pair.depth_allocated_total,
        ctx.accounts.managed_pair.width_allocated_total,
        edge_tier,
        ctx.accounts.managed_pair.crank_tip_bps,
    )?;

    if mode == GRAPH_MODE_DEPTH {
        require!(
            addr_eq(ctx.accounts.target_whirlpool.address(), &pair_whirlpool_key)
                && addr_eq(ctx.accounts.target_position.address(), &pair_position_key),
            ToroError::InvalidPool
        );
    } else {
        // Audit #785 MEDIUM #2 + v2.3 (#1144/#1153): Width expansion MUST target a distinct non-core
        // pair (NEVER duplicate (asset_mint, toroSOL)!), with >= MIN_GRAPH_WIDTH_LIQUIDITY active depth
        // and a strict in-range two-sided position (`tick_lower <= spot < tick_upper`)!
        require!(
            !addr_eq(ctx.accounts.target_whirlpool.address(), &pair_whirlpool_key)
                && !(a_is_ours && b_is_ours)
                && target_wp.liquidity >= MIN_GRAPH_WIDTH_LIQUIDITY
                && target_pos.tick_lower_index < target_pos.tick_upper_index
                && target_pos.tick_lower_index <= target_wp.tick_current_index
                && target_wp.tick_current_index < target_pos.tick_upper_index,
            ToroError::InvalidPool
        );
    }

    // Audit #768 CRITICAL #2: strictly exclude reserved sink/fee/bounty balances from graph LP!
    let reserved_asset = ctx.accounts.managed_pair.reserved_asset_balance();
    let reserved_toro = ctx.accounts.managed_pair.reserved_torosol_balance();

    // Bound side budgets strictly to UNRESERVED PDA harvested surplus converted from `max_budget_toro`
    let max_a_for_budget = convert_torosol_budget_to_side(
        &target_wp.token_mint_a,
        max_budget_toro,
        &asset_mint_key,
        pair_ref_sp,
        torosol_is_a,
        &target_wp,
    )?;
    let max_b_for_budget = convert_torosol_budget_to_side(
        &target_wp.token_mint_b,
        max_budget_toro,
        &asset_mint_key,
        pair_ref_sp,
        torosol_is_a,
        &target_wp,
    )?;
    let budget_for_mint = |mint: &Address, ata_bal: u64, side_budget: u64| -> u64 {
        if addr_eq(mint, &asset_mint_key) {
            surplus_asset
                .min(ata_bal.saturating_sub(reserved_asset))
                .min(side_budget)
        } else if addr_eq(mint, &TOROSOL_MINT) {
            surplus_toro
                .min(ata_bal.saturating_sub(reserved_toro))
                .min(side_budget)
        } else {
            ata_bal.min(side_budget)
        }
    };
    let gross_a = budget_for_mint(&target_wp.token_mint_a, pda_ata_a_parsed.amount, max_a_for_budget);
    let gross_b = budget_for_mint(&target_wp.token_mint_b, pda_ata_b_parsed.amount, max_b_for_budget);

    let net_a = net_deposit_cap_after_t22_fee(gross_a, bps_a, max_a);
    let net_b = net_deposit_cap_after_t22_fee(gross_b, bps_b, max_b);

    let (liq_delta, _, _) = compute_liquidity_for_amounts(
        target_wp.sqrt_price,
        target_pos.tick_lower_index,
        target_pos.tick_upper_index,
        net_a,
        net_b,
    )?;
    require!(liq_delta > 0, ToroError::InsufficientLiquidity);

    // 5. CPI `Whirlpool::increase_liquidity_v2` signed by `managed_pair` PDA!
    let bump_slice = [pair_bump];
    let pda_seeds = [
        Seed::from(MANAGED_PAIR_SEED),
        Seed::from(asset_mint_key.as_ref()),
        Seed::from(bump_slice.as_ref()),
    ];
    let pda_signer = [PSigner::from(&pda_seeds)];

    let av_wp = *ctx.accounts.target_whirlpool.account();
    let av_tok_a = *ctx.accounts.token_program_a.account();
    let av_tok_b = *ctx.accounts.token_program_b.account();
    let av_memo = *ctx.accounts.memo_program.account();
    let av_pair = *ctx.accounts.managed_pair.account();
    let av_pos = *ctx.accounts.target_position.account();
    let av_pos_ata = *ctx.accounts.target_position_token_account.account();
    let av_mint_a = *ctx.accounts.target_mint_a.account();
    let av_mint_b = *ctx.accounts.target_mint_b.account();
    let av_ata_a = *ctx.accounts.pda_ata_a.account();
    let av_ata_b = *ctx.accounts.pda_ata_b.account();
    let av_vault_a = *ctx.accounts.target_vault_a.account();
    let av_vault_b = *ctx.accounts.target_vault_b.account();
    let av_ta_lo = *ctx.accounts.tick_array_lower.account();
    let av_ta_hi = *ctx.accounts.tick_array_upper.account();
    let av_toro_mint = *ctx.accounts.torosol_mint.account();
    let av_pair_toro_ata = *ctx.accounts.pair_torosol_ata.account();
    let av_caller_bounty_ata = *ctx.accounts.caller_bounty_torosol_ata.account();

    whirlpool_increase_liquidity_v2(
        [
            &av_wp, &av_tok_a, &av_tok_b, &av_memo, &av_pair, &av_pos, &av_pos_ata,
            &av_mint_a, &av_mint_b, &av_ata_a, &av_ata_b, &av_vault_a, &av_vault_b,
            &av_ta_lo, &av_ta_hi,
        ],
        liq_delta,
        gross_a,
        gross_b,
        hook_a_len,
        hook_b_len,
        ctx.remaining_accounts(),
        &pda_signer,
    )?;

    // 6. Measure exact routed amounts & verify post-CPI 0-custody + Reserved-Balance invariants!
    let post_ata_a = read_token_amount(&av_ata_a)?;
    let post_ata_b = read_token_amount(&av_ata_b)?;
    if addr_eq(&target_wp.token_mint_a, &asset_mint_key) {
        require!(post_ata_a >= reserved_asset, ToroError::CustodyViolation);
    } else if addr_eq(&target_wp.token_mint_a, &TOROSOL_MINT) {
        require!(post_ata_a >= reserved_toro, ToroError::CustodyViolation);
    }
    if addr_eq(&target_wp.token_mint_b, &asset_mint_key) {
        require!(post_ata_b >= reserved_asset, ToroError::CustodyViolation);
    } else if addr_eq(&target_wp.token_mint_b, &TOROSOL_MINT) {
        require!(post_ata_b >= reserved_toro, ToroError::CustodyViolation);
    }
    let spent_a = pda_ata_a_parsed.amount.saturating_sub(post_ata_a);
    let spent_b = pda_ata_b_parsed.amount.saturating_sub(post_ata_b);
    let mut spent_asset = 0u64;
    let mut spent_toro = 0u64;
    if addr_eq(&target_wp.token_mint_a, &asset_mint_key) {
        spent_asset = spent_asset.saturating_add(spent_a);
    } else if addr_eq(&target_wp.token_mint_a, &TOROSOL_MINT) {
        spent_toro = spent_toro.saturating_add(spent_a);
    }
    if addr_eq(&target_wp.token_mint_b, &asset_mint_key) {
        spent_asset = spent_asset.saturating_add(spent_b);
    } else if addr_eq(&target_wp.token_mint_b, &TOROSOL_MINT) {
        spent_toro = spent_toro.saturating_add(spent_b);
    }
    // Audit #955 HIGH fix: require actual `asset_mint` or `toroSOL` spend (rejects single-sided
    // external-mint dust donations!) and value STRICTLY via ManagedPair's own core TWAP/floor
    // (`pair_ref_sp`) — NEVER trusting `target_wp.sqrt_price` on an external quote!
    require!(spent_asset > 0 || spent_toro > 0, ToroError::ZeroOutput);
    let known_routed_toro = compute_pda_floor_value_in_torosol(
        spent_asset,
        spent_toro,
        pair_ref_sp,
        torosol_is_a,
    )?
    .min(u64::MAX as u128) as u64;
    let amount_routed = known_routed_toro.max(1);

    let post_pos_ata = parse_token_account(&av_pos_ata)?;
    verify_zero_custody_token_account(&post_pos_ata, &pair_key, &target_pos.position_mint)?;
    require!(post_pos_ata.amount == 1, ToroError::CustodyViolation);

    // 7. Pay capped fee-surplus keeper bounty (strictly bounded to verified `known_routed_toro`!)
    let bounty_cap = bps_mul_floor(known_routed_toro, eff_bounty_bps)?;
    let keeper_bounty = ctx.accounts.managed_pair.keeper_bounty_pool_torosol.min(bounty_cap);
    if keeper_bounty > 0 {
        let b_acc = parse_token_account(&av_caller_bounty_ata)?;
        require!(addr_eq(&b_acc.mint, &TOROSOL_MINT), ToroError::MustPairWithToroSol);
        token_transfer_checked_raw(
            &TOKEN_2022_PROGRAM_ID,
            &av_pair_toro_ata,
            &av_toro_mint,
            &av_caller_bounty_ata,
            &av_pair,
            keeper_bounty,
            9,
            &pda_signer,
        )?;
        ctx.accounts.managed_pair.keeper_bounty_pool_torosol = ctx
            .accounts
            .managed_pair
            .keeper_bounty_pool_torosol
            .saturating_sub(keeper_bounty);
    }

    // 8. Debit surplus & update 50/50 Depth / Width ledger counters
    let pair = &mut ctx.accounts.managed_pair;
    if spent_asset > 0 {
        pair.pending_add_liq_asset = pair.pending_add_liq_asset.saturating_sub(spent_asset);
        pair.total_liq_added_asset = pair.total_liq_added_asset.saturating_add(spent_asset);
    }
    if spent_toro > 0 {
        pair.pending_add_liq_torosol = pair.pending_add_liq_torosol.saturating_sub(spent_toro);
        pair.total_liq_added_torosol = pair.total_liq_added_torosol.saturating_add(spent_toro);
    }

    // Audit #785 MEDIUM #1: Derive new-edge strictly on-chain from pre-CPI `target_pos.liquidity == 0`!
    let _ = is_new_edge;
    let actual_new_edge = target_pos.liquidity == 0;
    if mode == GRAPH_MODE_WIDTH_EXPAND {
        pair.width_allocated_total = pair.width_allocated_total.saturating_add(amount_routed);
        if actual_new_edge {
            pair.bridge_edges_count = pair.bridge_edges_count.saturating_add(1);
        }
    } else {
        pair.depth_allocated_total = pair.depth_allocated_total.saturating_add(amount_routed);
    }

    let ev = GraphHandled {
        managed_pair: pair_key,
        target_whirlpool: *av_wp.address(),
        mode,
        edge_tier,
        amount_routed,
        depth_total: pair.depth_allocated_total,
        width_total: pair.width_allocated_total,
        bridge_edges_count: pair.bridge_edges_count,
        keeper_bounty,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// -----------------------------------------------------------------------------
// [31] collect_graph_edge_fees — Permissionless Width-Edge Fee Collection (#924 P2-4)
// -----------------------------------------------------------------------------

#[event_cpi]
#[derive(Accounts)]
pub struct CollectGraphEdgeFees {
    /// Any permissionless keeper.
    pub caller: Signer,
    #[account(
        mut,
        seeds = [MANAGED_PAIR_SEED, managed_pair.asset_mint.as_ref()],
        bump = managed_pair.bump,
    )]
    pub managed_pair: Account<ManagedPair>,
    /// Width bridge Whirlpool (distinct from core `managed_pair.whirlpool`; involves `asset_mint` or `TOROSOL_MINT`).
    #[account(mut)]
    pub bridge_whirlpool: UncheckedAccount,
    /// PDA-owned Position on `bridge_whirlpool`.
    #[account(mut)]
    pub bridge_position: UncheckedAccount,
    /// Position Token-2022 ATA — MUST be 0-custody owned by `managed_pair` PDA (`amount == 1`)!
    pub bridge_position_token_account: UncheckedAccount,
    pub mint_a: UncheckedAccount,
    pub mint_b: UncheckedAccount,
    /// `managed_pair` PDA's 0-custody ATA for `mint_a` (pinned to `pair_asset_ata`/`pair_torosol_ata` when mint matches!).
    #[account(mut)]
    pub pda_ata_a: UncheckedAccount,
    /// `managed_pair` PDA's 0-custody ATA for `mint_b` (pinned to `pair_asset_ata`/`pair_torosol_ata` when mint matches!).
    #[account(mut)]
    pub pda_ata_b: UncheckedAccount,
    #[account(mut)]
    pub vault_a: UncheckedAccount,
    #[account(mut)]
    pub vault_b: UncheckedAccount,
    #[account(mut)]
    pub tick_array_lower: UncheckedAccount,
    #[account(mut)]
    pub tick_array_upper: UncheckedAccount,
    /// Caller's optional fee-surplus bounty ATA (`toroSOL`, paid ONLY from `keeper_bounty_pool_torosol`!).
    #[account(mut)]
    pub caller_bounty_torosol_ata: UncheckedAccount,
    #[account(mut)]
    pub pair_torosol_ata: UncheckedAccount,
    pub torosol_mint: UncheckedAccount,
    pub token_program_a: UncheckedAccount,
    pub token_program_b: UncheckedAccount,
    pub memo_program: UncheckedAccount,
    pub orca_program: UncheckedAccount,
}

/// Permissionlessly collects accrued Orca LP fees from ANY verified 0-custody PDA-owned Position
/// on a Width-expanded bridge Whirlpool and feeds collected `asset_mint` / `toroSOL` fees into
/// `pending_slot_ref_*` so `crank_60_40` immediately runs the full `10%` sink + `60%` Burn + `40%` LP
/// flywheel (external bridge quote stays 0-custody in `pda_ata_*` for Width compounding!).
pub fn handle_collect_graph_edge_fees(
    ctx: &mut Context<CollectGraphEdgeFees>,
    hook_a_len: u8,
    hook_b_len: u8,
) -> Result<()> {
    let pair_key = *ctx.accounts.managed_pair.account().address();
    let asset_mint_key = ctx.accounts.managed_pair.asset_mint;
    let pair_bump = ctx.accounts.managed_pair.bump;
    let pair_whirlpool_key = ctx.accounts.managed_pair.whirlpool;
    let pair_asset_ata_key = ctx.accounts.managed_pair.pair_asset_ata;
    let pair_toro_ata_key = ctx.accounts.managed_pair.pair_torosol_ata;
    let torosol_is_a = ctx.accounts.managed_pair.is_torosol_a();

    require!(
        addr_eq(ctx.accounts.memo_program.address(), &MEMO_PROGRAM_ID)
            && addr_eq(ctx.accounts.orca_program.address(), &ORCA_WHIRLPOOL_PROGRAM_ID)
            && addr_eq(ctx.accounts.torosol_mint.address(), &TOROSOL_MINT)
            && addr_eq(ctx.accounts.pair_torosol_ata.address(), &pair_toro_ata_key),
        ToroError::Unauthorized
    );
    require!(
        !addr_eq(ctx.accounts.bridge_whirlpool.address(), &pair_whirlpool_key),
        ToroError::InvalidPool
    );
    require!(
        !addr_eq(
            ctx.accounts.caller_bounty_torosol_ata.address(),
            ctx.accounts.pair_torosol_ata.address()
        ) && !addr_eq(ctx.accounts.pda_ata_a.address(), ctx.accounts.pda_ata_b.address())
            && !addr_eq(ctx.accounts.vault_a.address(), ctx.accounts.vault_b.address()),
        ToroError::DuplicateAccount
    );

    // 1. Parse & verify bridge Whirlpool + token programs + 0-custody Position NFT & PDA ATAs
    let bridge_wp = parse_whirlpool(ctx.accounts.bridge_whirlpool.account())?;
    require!(
        addr_eq(ctx.accounts.mint_a.address(), &bridge_wp.token_mint_a)
            && addr_eq(ctx.accounts.mint_b.address(), &bridge_wp.token_mint_b)
            && addr_eq(ctx.accounts.vault_a.address(), &bridge_wp.token_vault_a)
            && addr_eq(ctx.accounts.vault_b.address(), &bridge_wp.token_vault_b),
        ToroError::InvalidPool
    );
    validate_spl_token_program(ctx.accounts.token_program_a.account(), ctx.accounts.mint_a.account())?;
    validate_spl_token_program(ctx.accounts.token_program_b.account(), ctx.accounts.mint_b.account())?;

    let a_is_asset = addr_eq(&bridge_wp.token_mint_a, &asset_mint_key);
    let a_is_toro = addr_eq(&bridge_wp.token_mint_a, &TOROSOL_MINT);
    let b_is_asset = addr_eq(&bridge_wp.token_mint_b, &asset_mint_key);
    let b_is_toro = addr_eq(&bridge_wp.token_mint_b, &TOROSOL_MINT);
    require!(a_is_asset || a_is_toro || b_is_asset || b_is_toro, ToroError::MustPairWithToroSol);

    if a_is_asset {
        require!(addr_eq(ctx.accounts.pda_ata_a.address(), &pair_asset_ata_key), ToroError::Unauthorized);
    } else if a_is_toro {
        require!(addr_eq(ctx.accounts.pda_ata_a.address(), &pair_toro_ata_key), ToroError::Unauthorized);
    }
    if b_is_asset {
        require!(addr_eq(ctx.accounts.pda_ata_b.address(), &pair_asset_ata_key), ToroError::Unauthorized);
    } else if b_is_toro {
        require!(addr_eq(ctx.accounts.pda_ata_b.address(), &pair_toro_ata_key), ToroError::Unauthorized);
    }

    let bridge_pos = parse_position(ctx.accounts.bridge_position.account())?;
    require!(
        addr_eq(&bridge_pos.whirlpool, ctx.accounts.bridge_whirlpool.address()),
        ToroError::InvalidPosition
    );
    let pos_ata_parsed = parse_token_account(ctx.accounts.bridge_position_token_account.account())?;
    verify_zero_custody_token_account(&pos_ata_parsed, &pair_key, &bridge_pos.position_mint)?;
    require!(pos_ata_parsed.amount == 1, ToroError::CustodyViolation);

    let pda_ata_a_parsed = parse_token_account(ctx.accounts.pda_ata_a.account())?;
    verify_zero_custody_token_account(&pda_ata_a_parsed, &pair_key, &bridge_wp.token_mint_a)?;
    let pda_ata_b_parsed = parse_token_account(ctx.accounts.pda_ata_b.account())?;
    verify_zero_custody_token_account(&pda_ata_b_parsed, &pair_key, &bridge_wp.token_mint_b)?;

    // 2. Collect accrued LP fees on the Width bridge position strictly into PDA ATAs!
    let bump_slice = [pair_bump];
    let pda_seeds = [
        Seed::from(MANAGED_PAIR_SEED),
        Seed::from(asset_mint_key.as_ref()),
        Seed::from(bump_slice.as_ref()),
    ];
    let pda_signer = [PSigner::from(&pda_seeds)];

    let av_wp = *ctx.accounts.bridge_whirlpool.account();
    let av_pair = *ctx.accounts.managed_pair.account();
    let av_pos = *ctx.accounts.bridge_position.account();
    let av_pos_ata = *ctx.accounts.bridge_position_token_account.account();
    let av_mint_a = *ctx.accounts.mint_a.account();
    let av_mint_b = *ctx.accounts.mint_b.account();
    let av_ata_a = *ctx.accounts.pda_ata_a.account();
    let av_ata_b = *ctx.accounts.pda_ata_b.account();
    let av_vault_a = *ctx.accounts.vault_a.account();
    let av_vault_b = *ctx.accounts.vault_b.account();
    let av_ta_lo = *ctx.accounts.tick_array_lower.account();
    let av_ta_hi = *ctx.accounts.tick_array_upper.account();
    let av_tok_a = *ctx.accounts.token_program_a.account();
    let av_tok_b = *ctx.accounts.token_program_b.account();
    let av_memo = *ctx.accounts.memo_program.account();
    let av_toro_mint = *ctx.accounts.torosol_mint.account();
    let av_pair_toro_ata = *ctx.accounts.pair_torosol_ata.account();
    let av_caller_bounty_ata = *ctx.accounts.caller_bounty_torosol_ata.account();

    let hook_n = usize::from(hook_a_len) + usize::from(hook_b_len);
    let rem = ctx.remaining_accounts();
    require!(rem.len() >= hook_n, ToroError::Unauthorized);
    let hook_accounts = &rem[..hook_n];

    whirlpool_update_fees_and_rewards([&av_wp, &av_pos, &av_ta_lo, &av_ta_hi])?;
    whirlpool_collect_fees_v2(
        [
            &av_wp, &av_pair, &av_pos, &av_pos_ata, &av_mint_a, &av_mint_b, &av_ata_a,
            &av_vault_a, &av_ata_b, &av_vault_b, &av_tok_a, &av_tok_b, &av_memo,
        ],
        hook_a_len,
        hook_b_len,
        hook_accounts,
        &pda_signer,
    )?;

    // 3. Measure exact collected fees & route Asset/toroSOL directly into 60/40 flywheel!
    let post_a = read_token_amount(&av_ata_a)?;
    let post_b = read_token_amount(&av_ata_b)?;
    let collected_a = post_a.saturating_sub(pda_ata_a_parsed.amount);
    let collected_b = post_b.saturating_sub(pda_ata_b_parsed.amount);
    require!(collected_a > 0 || collected_b > 0, ToroError::ZeroOutput);

    let post_pos_ata = parse_token_account(&av_pos_ata)?;
    verify_zero_custody_token_account(&post_pos_ata, &pair_key, &bridge_pos.position_mint)?;
    require!(post_pos_ata.amount == 1, ToroError::CustodyViolation);

    let mut queued_asset = 0u64;
    let mut queued_toro = 0u64;
    if a_is_asset {
        queued_asset = queued_asset.saturating_add(collected_a);
    } else if a_is_toro {
        queued_toro = queued_toro.saturating_add(collected_a);
    }
    if b_is_asset {
        queued_asset = queued_asset.saturating_add(collected_b);
    } else if b_is_toro {
        queued_toro = queued_toro.saturating_add(collected_b);
    }

    // 4. Audit #955 HIGH fix: Value collected fees STRICTLY from verified `asset_mint` / `toroSOL`
    //    using ManagedPair's own core TWAP/floor (`pair_ref_sp`) — NEVER trusting `bridge_wp.sqrt_price`
    //    on an unverified external mint (eliminates fake-pool `keeper_bounty_pool_torosol` drain!).
    let pair_ref_sp = ctx
        .accounts
        .managed_pair
        .twap_ring
        .reference_price_x64(ctx.accounts.managed_pair.whirlpool_fee_lever.twap_window_secs)
        .unwrap_or_else(|| {
            tick_to_sqrt_price_x64(ctx.accounts.managed_pair.last_floor_tick).unwrap_or(Q64)
        });
    let total_val_toro = compute_pda_floor_value_in_torosol(
        queued_asset,
        queued_toro,
        pair_ref_sp,
        torosol_is_a,
    )?
    .min(u64::MAX as u128) as u64;
    let bounty_cap = bps_mul_floor(total_val_toro, ctx.accounts.managed_pair.crank_tip_bps)?;
    let keeper_bounty = ctx
        .accounts
        .managed_pair
        .keeper_bounty_pool_torosol
        .min(bounty_cap);

    if keeper_bounty > 0 {
        let b_acc = parse_token_account(&av_caller_bounty_ata)?;
        require!(addr_eq(&b_acc.mint, &TOROSOL_MINT), ToroError::MustPairWithToroSol);
        token_transfer_checked_raw(
            &TOKEN_2022_PROGRAM_ID,
            &av_pair_toro_ata,
            &av_toro_mint,
            &av_caller_bounty_ata,
            &av_pair,
            keeper_bounty,
            9,
            &pda_signer,
        )?;
        ctx.accounts.managed_pair.keeper_bounty_pool_torosol = ctx
            .accounts
            .managed_pair
            .keeper_bounty_pool_torosol
            .saturating_sub(keeper_bounty);
    }

    // 5. Credit collected Asset/toroSOL into `pending_slot_ref_*` (strictly processed by `crank_60_40`)
    //    and verify reserved toroSOL balance invariant holds post-bounty!
    let pair = &mut ctx.accounts.managed_pair;
    pair.pending_slot_ref_asset = pair
        .pending_slot_ref_asset
        .checked_add(queued_asset)
        .ok_or(ToroError::MathOverflow)?;
    pair.pending_slot_ref_torosol = pair
        .pending_slot_ref_torosol
        .checked_add(queued_toro)
        .ok_or(ToroError::MathOverflow)?;
    let post_pair_toro = read_token_amount(&av_pair_toro_ata)?;
    require!(
        post_pair_toro >= pair.reserved_torosol_balance(),
        ToroError::CustodyViolation
    );

    let ev = GraphEdgeFeesCollected {
        managed_pair: pair_key,
        bridge_whirlpool: *av_wp.address(),
        bridge_position: *av_pos.address(),
        collected_a,
        collected_b,
        queued_asset_for_60_40: queued_asset,
        queued_torosol_for_60_40: queued_toro,
        keeper_bounty,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// =============================================================================
// Section 7: Exhaustive Unit Tests (Mandatory toroSOL, 0-Custody, 60/40,
//            burnt-toroSOL Sink, Floor-Anchored Recentering, TWAP Anti-Manipulation,
//            PR #1508 Quadratic Ratchet, 3 AggroPresets)
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_whirlpool(mint_a: Address, mint_b: Address, sqrt_price: u128, tick: i32) -> ParsedWhirlpool {
        ParsedWhirlpool {
            whirlpools_config: Address::from([1u8; 32]),
            tick_spacing: 8,
            fee_rate: 500,
            protocol_fee_rate: 2500,
            liquidity: 1_000_000_000,
            sqrt_price,
            tick_current_index: tick,
            token_mint_a: mint_a,
            token_vault_a: Address::from([2u8; 32]),
            token_mint_b: mint_b,
            token_vault_b: Address::from([3u8; 32]),
        }
    }

    #[test]
    fn test_mandatory_torosol_pairing_enforced() {
        let low_mint = Address::from([0x01u8; 32]); // < TOROSOL_MINT
        let high_mint = Address::from([0xFEu8; 32]); // > TOROSOL_MINT
        let other_mint = Address::from([0x02u8; 32]);

        // 1. Valid: Asset < toroSOL -> torosol_is_a == false
        let wp1 = sample_whirlpool(low_mint, TOROSOL_MINT, Q64, 0);
        assert_eq!(verify_mandatory_torosol_whirlpool(&wp1, &low_mint).unwrap(), false);

        // 2. Valid: toroSOL < Asset -> torosol_is_a == true
        let wp2 = sample_whirlpool(TOROSOL_MINT, high_mint, Q64, 0);
        assert_eq!(verify_mandatory_torosol_whirlpool(&wp2, &high_mint).unwrap(), true);

        // 3. REJECT: non-toroSOL pair (e.g., Asset / USDC or Asset / WSOL)
        let wp_non_toro = sample_whirlpool(low_mint, other_mint, Q64, 0);
        assert!(verify_mandatory_torosol_whirlpool(&wp_non_toro, &low_mint).is_err());

        // 4. REJECT: degenerate toroSOL / toroSOL self-pair
        let wp_self = sample_whirlpool(TOROSOL_MINT, TOROSOL_MINT, Q64, 0);
        assert!(verify_mandatory_torosol_whirlpool(&wp_self, &TOROSOL_MINT).is_err());

        // 5. REJECT: mismatched asset_mint vs pool mints
        assert!(verify_mandatory_torosol_whirlpool(&wp1, &high_mint).is_err());
    }

    #[test]
    fn test_zero_custody_token_account_rejects_eoa_delegate_or_close_auth() {
        let pda = Address::from([0xAAu8; 32]);
        let attacker = Address::from([0xBBu8; 32]);
        let mint = Address::from([0xCCu8; 32]);

        let valid = ParsedTokenAccount {
            mint,
            owner: pda,
            amount: 1,
            has_delegate: false,
            state: 1,
            has_close_authority: false,
        };
        assert!(verify_zero_custody_token_account(&valid, &pda, &mint).is_ok());

        // EOA owner rejected
        let mut bad_owner = valid;
        bad_owner.owner = attacker;
        assert!(verify_zero_custody_token_account(&bad_owner, &pda, &mint).is_err());

        // Delegate set rejected (would let EOA drain!)
        let mut bad_delegate = valid;
        bad_delegate.has_delegate = true;
        assert!(verify_zero_custody_token_account(&bad_delegate, &pda, &mint).is_err());

        // Close authority set rejected
        let mut bad_close = valid;
        bad_close.has_close_authority = true;
        assert!(verify_zero_custody_token_account(&bad_close, &pda, &mint).is_err());
    }

    #[test]
    fn test_exact_60_40_waterfall_and_burnt_torosol_sink_conservation() {
        // 1_000_000 Asset fees + 500_000 toroSOL fees
        // protocol=10% (1000 bps), tip=0.5% (50 bps), creator=10% (1000 bps), burn=60% (6000 bps)
        let wf = compute_60_40_waterfall(1_000_000, 500_000, 1_000, 50, 1_000, 6_000).unwrap();

        assert_eq!(wf.protocol_asset, 100_000);
        assert_eq!(wf.tip_asset, 5_000);
        assert_eq!(wf.creator_asset, 100_000);
        // Remainder = 795_000 -> 60% burn = 477_000, 40% add_liq = 318_000
        assert_eq!(wf.burn_asset, 477_000);
        assert_eq!(wf.add_liq_asset, 318_000);
        assert_eq!(
            wf.protocol_asset + wf.tip_asset + wf.creator_asset + wf.burn_asset + wf.add_liq_asset,
            1_000_000
        );

        assert_eq!(wf.protocol_torosol, 50_000);
        assert_eq!(wf.tip_torosol, 2_500);
        assert_eq!(wf.creator_torosol, 50_000);
        // Remainder = 397_500 -> 60% burn = 238_500, 40% add_liq = 159_000
        assert_eq!(wf.burn_torosol, 238_500);
        assert_eq!(wf.add_liq_torosol, 159_000);
        // Permanent burnt-toroSOL sink = protocol (50k) + 60% LP fee burn (238.5k) = 288_500!
        assert_eq!(wf.direct_torosol_burn(), 288_500);
        assert_eq!(
            wf.protocol_torosol
                + wf.tip_torosol
                + wf.creator_torosol
                + wf.burn_torosol
                + wf.add_liq_torosol,
            500_000
        );

        // Odd prime amounts: exact conservation with ZERO dust leak!
        let odd = compute_60_40_waterfall(999_983, 123_457, 1_000, 100, 0, 6_000).unwrap();
        assert_eq!(
            odd.protocol_asset + odd.tip_asset + odd.creator_asset + odd.burn_asset + odd.add_liq_asset,
            999_983
        );
        assert_eq!(
            odd.protocol_torosol
                + odd.tip_torosol
                + odd.creator_torosol
                + odd.burn_torosol
                + odd.add_liq_torosol,
            123_457
        );

        // Anti-honeypot caps enforced: creator_harvest_bps > 2000 or crank_tip_bps > 250 rejected!
        assert!(compute_60_40_waterfall(1_000, 1_000, 1_000, 50, 2_001, 6_000).is_err());
        assert!(compute_60_40_waterfall(1_000, 1_000, 1_000, 250, 0, 6_000).is_ok());
        assert!(compute_60_40_waterfall(1_000, 1_000, 1_000, 251, 0, 6_000).is_err());
        assert!(compute_60_40_waterfall(1_000, 1_000, 1_000, 0, 0, 3_999).is_err());
    }

    #[test]
    fn test_tick_math_bit_exact_roundtrip_and_rising_nav_floor_walk() {
        for &t in &[MIN_TICK_INDEX, -50_000, -7_135, -1, 0, 1, 7_135, 50_000, MAX_TICK_INDEX] {
            let sp = tick_to_sqrt_price_x64(t).unwrap();
            let rt = sqrt_price_x64_to_tick(sp).unwrap();
            assert_eq!(rt, t, "exact roundtrip failed for tick {t}");
        }

        // Simulate StakePool LST floor rising as 60% burns shrink supply while SOL stays constant!
        // Start: Asset NAV = 1.0 SOL (100 SOL / 100 Asset), toroSOL NAV = 2.0 SOL (200 SOL / 100 toroSOL)
        // -> floor = 0.5 toroSOL / Asset
        let (n1, d1) = compute_stake_pool_floor_ratio(100_000, 100_000, 200_000, 100_000, false).unwrap();
        let sp1 = ratio_to_sqrt_price_x64(n1, d1).unwrap();
        let tick1 = sqrt_price_x64_to_tick(sp1).unwrap();

        // After burns: Asset supply drops 100_000 -> 80_000 (+25% floor NAV!)
        let (n2, d2) = compute_stake_pool_floor_ratio(100_000, 80_000, 200_000, 100_000, false).unwrap();
        let sp2 = ratio_to_sqrt_price_x64(n2, d2).unwrap();
        let tick2 = sqrt_price_x64_to_tick(sp2).unwrap();
        // ~ln(1.25)/ln(1.0001) ≈ +2231 ticks!
        assert!(tick2 > tick1 + 2_200 && tick2 < tick1 + 2_260);

        // Floor-anchored range walks upward cleanly when !torosol_is_a
        let (tl1, tu1) = compute_floor_anchored_range(tick1, tick1, 200, 400, 8, true, false).unwrap();
        let (tl2, tu2) = compute_floor_anchored_range(tick2, tick1, 200, 400, 8, true, false).unwrap();
        assert!(tl2 > tl1 + 2_000 && tu2 > tu1 + 2_000);
        assert_eq!(tl2 % 8, 0);
        assert_eq!(tu2 % 8, 0);

        // Inverted orientation (torosol_is_a == true): rising Asset NAV walks ticks DOWNWARD cleanly!
        let (ni1, di1) = compute_stake_pool_floor_ratio(100_000, 100_000, 200_000, 100_000, true).unwrap();
        let (ni2, di2) = compute_stake_pool_floor_ratio(100_000, 80_000, 200_000, 100_000, true).unwrap();
        let ti1 = sqrt_price_x64_to_tick(ratio_to_sqrt_price_x64(ni1, di1).unwrap()).unwrap();
        let ti2 = sqrt_price_x64_to_tick(ratio_to_sqrt_price_x64(ni2, di2).unwrap()).unwrap();
        assert!(ti2 < ti1 - 2_200);
    }

    #[test]
    fn test_clmm_liquidity_and_t22_fee_deposit_caps() {
        let sp = tick_to_sqrt_price_x64(0).unwrap();
        let (liq, req_a, req_b) = compute_liquidity_for_amounts(sp, -400, 400, 1_000_000, 1_000_000).unwrap();
        assert!(liq > 0);
        assert!(req_a <= 1_000_000 && req_a > 990_000);
        assert!(req_b <= 1_000_000 && req_b > 990_000);

        // T22 200 bps (2%) fee cap
        let cap = net_deposit_cap_after_t22_fee(1_000_000, 200, 100_000_000);
        assert_eq!(cap, 979_998);
    }

    #[test]
    fn test_twap_ring_anti_manipulation_and_three_aggro_presets() {
        let mut ring = PairTwapRing::default();
        ring.init(1_000, 100, Q64);

        // Same-slot write MUST be ignored (no-op!)
        assert!(!ring.record(1_020, 100, Q64 + 1_000_000, 500, 100));
        // Spacing < 15s MUST be ignored!
        assert!(!ring.record(1_014, 101, Q64 + 1_000_000, 500, 100));
        assert_eq!(ring.count, 1);

        // Wrap-around across > 16 valid spaced observations works cleanly
        for i in 1..=20u64 {
            let ts = 1_000 + (i as i64) * 30;
            let slot = 100 + i * 50;
            let sp = tick_to_sqrt_price_x64((i as i32) * 10).unwrap();
            assert!(ring.record(ts, slot, sp, 100, 1_000));
        }
        assert_eq!(ring.count as usize, TWAP_RING_LEN);
        assert!(ring.twap_vol_bps(120) >= 100);

        // Verify all 3 AggroPresets (Chill, Balanced, MostAggro) + flash detonation to 2 bp!
        let mut chill = PairFeeLever::lp_from_preset(PairAggroPreset::Chill, FeeLeverMode::AutoTwap);
        let mut bal = PairFeeLever::lp_from_preset(PairAggroPreset::Balanced, FeeLeverMode::AutoTwap);
        let mut aggro = PairFeeLever::lp_from_preset(PairAggroPreset::MostAggro, FeeLeverMode::AutoTwap);
        assert_eq!((chill.min_bps, chill.max_bps, chill.max_step_bps, chill.twap_window_secs, chill.flash_detonate_bps), (15, 60, 15, 900, 2));
        assert_eq!((bal.min_bps, bal.max_bps, bal.max_step_bps, bal.twap_window_secs, bal.flash_detonate_bps), (25, 120, 35, 300, 2));
        assert_eq!((aggro.min_bps, aggro.max_bps, aggro.max_step_bps, aggro.twap_window_secs, aggro.flash_detonate_bps), (30, 250, 75, 120, 2));

        // Normal TWAP evaluation stays within [min, max]
        let f_aggro = aggro.evaluate_twap(&ring, 50);
        assert!((aggro.min_bps..=aggro.max_bps).contains(&f_aggro));

        // Stale dislocation >= flash_trigger_div_bps triggers instant 2 bp flash-detonation!
        assert_eq!(aggro.evaluate_twap(&ring, 200), 2);
        assert_eq!(chill.evaluate_twap(&ring, 300), 2);
        assert_eq!(bal.evaluate_twap(&ring, 250), 2);
    }

    #[test]
    fn test_pr1508_slot_reference_fee_invariants() {
        let mut cfg = PairSlotRefConfig::from_preset(PairAggroPreset::MostAggro, 1_000);
        assert_eq!((cfg.slow_floor_bps, cfg.floor_bps), (5, 15));

        // Simulate hot pool vault already at slot_count = 50 in slot 500
        let (mut v_slot, mut v_scnt, mut v_win, mut v_wcnt) = (500u64, 50u64, 0u64, 50u64);
        let (mut h_slot, mut h_scnt, mut h_win, mut h_wcnt) = (0u64, 0u64, 0u64, 0u64);

        // 1st human swap against hot vault: own = min(1, 51) = 1 < 3 -> 0 fast fee, 0 slow fee!
        let (bps1, fee1) = evaluate_slot_ref_fee(
            &mut cfg,
            &mut h_slot, &mut h_scnt, &mut h_win, &mut h_wcnt,
            &mut v_slot, &mut v_scnt, &mut v_win, &mut v_wcnt,
            500, 100_000,
        ).unwrap();
        assert_eq!((bps1, fee1), (0, 0));

        // 2nd swap in same slot: own = 2 < 3 -> still 0 fast fee!
        let (bps2, _) = evaluate_slot_ref_fee(
            &mut cfg,
            &mut h_slot, &mut h_scnt, &mut h_win, &mut h_wcnt,
            &mut v_slot, &mut v_scnt, &mut v_win, &mut v_wcnt,
            500, 100_000,
        ).unwrap();
        assert_eq!(bps2, 0);

        // 3rd swap in same slot: own = 3 >= FAST_OWN_MIN -> quadratic fast fee triggers (15 * 3^2 = 135 bps)!
        let (bps3, fee3) = evaluate_slot_ref_fee(
            &mut cfg,
            &mut h_slot, &mut h_scnt, &mut h_win, &mut h_wcnt,
            &mut v_slot, &mut v_scnt, &mut v_win, &mut v_wcnt,
            500, 100_000,
        ).unwrap();
        assert_eq!(bps3, 135);
        assert_eq!(fee3, 1_350);

        // Dust (< min_reference_amount = 1_000) NEVER bumps global slot count or vault counters!
        let prev_global = cfg.count;
        let prev_v_scnt = v_scnt;
        let prev_v_wcnt = v_wcnt;
        let (bps_dust, _) = evaluate_slot_ref_fee(
            &mut cfg,
            &mut h_slot, &mut h_scnt, &mut h_win, &mut h_wcnt,
            &mut v_slot, &mut v_scnt, &mut v_win, &mut v_wcnt,
            500, 999,
        ).unwrap();
        assert_eq!(bps_dust, 0);
        assert_eq!(cfg.count, prev_global);
        assert_eq!(v_scnt, prev_v_scnt);
        assert_eq!(v_wcnt, prev_v_wcnt);
    }

    #[test]
    fn test_board730_flash_loan_twap_guard_and_principal_conservation() {
        // Build steady TWAP ring around tick 0 (price = 1.0)
        let mut ring = PairTwapRing::default();
        let base_sp = tick_to_sqrt_price_x64(0).unwrap();
        ring.init(1_000, 100, base_sp);
        for i in 1..=5u64 {
            assert!(ring.record(1_000 + (i as i64) * 30, 100 + i * 50, base_sp, 5, 1_000));
        }

        // Normal spot (+0.5% = +50 bps) passes 200 bps TWAP guard and anchors to TWAP tick!
        let calm_sp = tick_to_sqrt_price_x64(50).unwrap();
        let safe_tick = verify_spot_vs_twap_guard(&ring, 300, calm_sp, 50, 200).unwrap();
        assert_eq!(safe_tick, 0);

        // Flash-loan spike (+5.0% ≈ +488 ticks) MUST be HARD REJECTED with SpotTwapDeviationExceeded!
        let flash_sp = tick_to_sqrt_price_x64(500).unwrap();
        assert!(verify_spot_vs_twap_guard(&ring, 300, flash_sp, 500, 200).is_err());

        // 0-Custody Principal Conservation Check (both orientations):
        let floor_sp = tick_to_sqrt_price_x64(0).unwrap(); // 1:1 floor
        // Exact conservation passes:
        assert!(verify_pda_floor_value_conservation(
            1_000_000, 1_000_000, 990_000, 1_010_000, floor_sp, false, 0, 0
        ).is_ok());
        // Value leak (attacker siphons 50_000 tokens out of PDA) MUST FAIL with CustodyViolation!
        assert!(verify_pda_floor_value_conservation(
            1_000_000, 1_000_000, 950_000, 1_000_000, floor_sp, false, 1_000, 1_000
        ).is_err());
        // Inverted orientation (`torosol_is_a = true`) also enforces exact conservation:
        assert!(verify_pda_floor_value_conservation(
            1_000_000, 1_000_000, 950_000, 1_000_000, floor_sp, true, 1_000, 1_000
        ).is_err());
    }

    #[test]
    fn test_board735_empire_proto25_config_and_lst_inventory_balancing() {
        // Stacc's live 12Nqk2jy proto25 config (25% protocol fee = 2500) accepted seamlessly!
        let empire_config = anchor_lang::address!("2JFwRaPCGHEaMKBqHWzAx4bZS8ZRQ9GohUzG3fKYB52Z");
        let launched_lst = Address::from([0x11u8; 32]);
        let mut wp = sample_whirlpool(launched_lst, TOROSOL_MINT, Q64, 0);
        wp.whirlpools_config = empire_config;
        wp.protocol_fee_rate = 2_500;
        assert_eq!(verify_mandatory_torosol_whirlpool(&wp, &launched_lst).unwrap(), false);

        // StakePool LST inventory balancing converts ~half of idle Asset surplus into toroSOL!
        let convert = compute_lst_balancing_convert_amount(Q64, -400, 400, 1_000_000, 0, false).unwrap();
        assert_eq!(convert, 500_000);
        // Already balanced -> 0 converted!
        let convert_bal = compute_lst_balancing_convert_amount(Q64, -400, 400, 1_000_000, 1_000_000, false).unwrap();
        assert_eq!(convert_bal, 0);
    }

    #[test]
    fn test_board760_761_763_handle_graph_50_50_and_pyth_tier2_verification() {
        // 1. Strict 50/50 Width-vs-Depth conditional discipline:
        // Depth ahead of Width (1_000_000 vs 200_000), surplus >= min -> expands Width + Tier 0 +50bp bonus!
        let (mode, budget, bounty_bps) = decide_graph_leg(
            true,
            true,
            500_000,
            100_000,
            1_000_000,
            200_000,
            EDGE_TIER_MEMBER,
            100,
        )
        .unwrap();
        assert_eq!(mode, GRAPH_MODE_WIDTH_EXPAND);
        assert_eq!(budget, 500_000); // lag = 800k > 500k -> routes up to surplus
        assert_eq!(bounty_bps, 150); // 100 base + 50 Tier-0 Member priority bonus (<= 250 cap!)

        // Tier-0 bonus still respects hard MAX_CRANK_TIP_BPS (250 bp)!
        let (_, _, capped_bps) = decide_graph_leg(
            true, true, 500_000, 100_000, 1_000_000, 500_000, EDGE_TIER_MEMBER, 230,
        ).unwrap();
        assert_eq!(capped_bps, MAX_CRANK_TIP_BPS);

        // Width already ahead of Depth (width=600k > depth=500k) -> forces DEPTH leg (0) to restore 50/50!
        let (mode_depth, budget_depth, bps_depth) = decide_graph_leg(
            true, true, 500_000, 100_000, 500_000, 600_000, EDGE_TIER_EMPIRE_263K, 100,
        ).unwrap();
        assert_eq!(mode_depth, GRAPH_MODE_DEPTH);
        assert_eq!(budget_depth, 500_000);
        assert_eq!(bps_depth, 100);

        // Dust surplus (< min_expand_surplus = 100_000) -> refuses dust Width edge, routes to DEPTH!
        let (mode_dust, _, _) = decide_graph_leg(
            true, true, 50_000, 100_000, 1_000_000, 0, EDGE_TIER_MEMBER, 100,
        ).unwrap();
        assert_eq!(mode_dust, GRAPH_MODE_DEPTH);

        // graph_expand_enabled == false -> routes to DEPTH!
        let (mode_off, _, _) = decide_graph_leg(
            true, false, 500_000, 100_000, 1_000_000, 0, EDGE_TIER_MEMBER, 100,
        ).unwrap();
        assert_eq!(mode_off, GRAPH_MODE_DEPTH);

        // 2. Board #763 Pyth PriceUpdateV2 verification:
        let make_pyth = |ver_lvl: u8, price: i64, conf: u64, pub_ts: i64| -> [u8; 101] {
            let mut d = [0u8; 101];
            d[0..8].copy_from_slice(&PYTH_PRICE_UPDATE_V2_DISC);
            d[40] = ver_lvl;
            d[41..73].copy_from_slice(&[0x42u8; 32]);
            d[73..81].copy_from_slice(&price.to_le_bytes());
            d[81..89].copy_from_slice(&conf.to_le_bytes());
            d[89..93].copy_from_slice(&(-8i32).to_le_bytes());
            d[93..101].copy_from_slice(&pub_ts.to_le_bytes());
            d
        };
        let now = 1_796_000_100i64;
        // Fresh, Full-verified, 1% conf (<= 5% cap) -> PASSES!
        let good = make_pyth(1, 10_000_000_000, 100_000_000, now - 15);
        let parsed = parse_and_verify_pyth_price_update_v2_bytes(&good, now, 120).unwrap();
        assert_eq!(parsed.price, 10_000_000_000);
        // Small mainnet Pythnet future clock skew (+5s <= 15s) -> PASSES!
        assert!(parse_and_verify_pyth_price_update_v2_bytes(&make_pyth(1, 10_000, 10, now + 5), now, 120).is_ok());
        // Excessive future skew (+20s > 15s) -> REJECTED!
        assert!(parse_and_verify_pyth_price_update_v2_bytes(&make_pyth(1, 10_000, 10, now + 20), now, 120).is_err());
        // Partial verification (level 0 != 1) -> REJECTED!
        assert!(parse_and_verify_pyth_price_update_v2_bytes(&make_pyth(0, 10_000, 10, now - 5), now, 120).is_err());
        // Stale (> 120s) -> REJECTED!
        assert!(parse_and_verify_pyth_price_update_v2_bytes(&make_pyth(1, 10_000, 10, now - 121), now, 120).is_err());
        // Wide confidence (> 5%: conf=600 / price=10_000 = 6%) -> REJECTED!
        assert!(parse_and_verify_pyth_price_update_v2_bytes(&make_pyth(1, 10_000, 600, now - 5), now, 120).is_err());
        // Non-positive price -> REJECTED!
        assert!(parse_and_verify_pyth_price_update_v2_bytes(&make_pyth(1, 0, 0, now - 5), now, 120).is_err());
    }

    #[test]
    fn test_audit768_extreme_price_delta_cold_twap_and_reserved_balances() {
        // 1. Audit #768 MEDIUM #6: price_delta_bps MUST NOT saturate above 2^80 or near MAX_SQRT_PRICE_X64!
        let base_hi: u128 = 1u128 << 90;
        let up_1pct = base_hi + (base_hi / 200); // sqrt +0.5% => price +1.0025% (~100 bps)
        let delta = price_delta_bps(base_hi, up_1pct);
        assert!(delta >= 99 && delta <= 102, "expected ~100 bps, got {delta}");

        // Even at MAX_SQRT_PRICE_X64 (~7.92e28, 96 bits!), exact 2x sqrt (+4x price = +30_000 bps) works!
        let half_max = MAX_SQRT_PRICE_X64 / 2;
        let delta_4x = price_delta_bps(half_max, MAX_SQRT_PRICE_X64);
        assert!(delta_4x >= 29_990 && delta_4x <= 30_010, "expected ~30_000 bps, got {delta_4x}");

        // 2. Audit #768 CRITICAL #4: Even on a freshly bootstrapped pair (count == 1 cold TWAP),
        //    verify_spot_vs_twap_guard STILL blocks single-slot sandwich manipulation (> 200 bps)!
        let mut cold_ring = PairTwapRing::default();
        let boot_sp = tick_to_sqrt_price_x64(0).unwrap();
        cold_ring.init(1_000, 100, boot_sp);
        assert_eq!(cold_ring.count, 1);
        let sandwich_sp = tick_to_sqrt_price_x64(-500).unwrap(); // ~5% dump
        assert!(verify_spot_vs_twap_guard(&cold_ring, 300, sandwich_sp, -500, 200).is_err());
        let calm_sp = tick_to_sqrt_price_x64(50).unwrap();
        assert_eq!(verify_spot_vs_twap_guard(&cold_ring, 300, calm_sp, 50, 200).unwrap(), 0);

        // 3. Audit #768 CRITICAL #2: reserved_asset_balance / reserved_torosol_balance sum exact!
        let mut p = ManagedPair::zeroed();
        p.pending_protocol_sink_asset = 10_000;
        p.pending_slot_ref_asset = 25_000;
        p.keeper_bounty_pool_asset = 5_000;
        p.pending_slot_ref_torosol = 12_000;
        p.keeper_bounty_pool_torosol = 3_000;
        assert_eq!(p.reserved_asset_balance(), 40_000);
        assert_eq!(p.reserved_torosol_balance(), 15_000);
    }

    #[test]
    fn test_v21_frozen_layouts_decimal_normalization_and_sync_surplus() {
        // 1. Hard #930 layout-freeze assertion: ZERO byte drift on live mainnet structs!
        assert_eq!(core::mem::size_of::<ManagedPair>(), 1_976); // +8 disc = 1,984 B
        assert_eq!(core::mem::size_of::<PairActorRef>(), 120); // +8 disc = 128 B

        // 2. Wave A P2-4: 6-decimal toroUSDC vs 9-decimal toroSOL normalization!
        // Suppose 1.0 toroUSDC (1_000_000 raw atoms) == 0.00625 toroSOL (6_250_000 raw atoms),
        // so price = toroSOL/toroUSDC = 6.25 -> sqrt_price = 2.5 * Q64 (torosol_is_a = false).
        let toro_usdc = Address::from([0x04u8; 32]);
        let ext_usdc = Address::from([0xDDu8; 32]);
        let pair_sp = (Q64 * 5) / 2; // 2.5 * Q64 -> price = 6.25
        let core_wp = sample_whirlpool(toro_usdc, TOROSOL_MINT, pair_sp, 18_326);
        let toro_val = convert_pool_side_to_torosol(
            &toro_usdc,
            1_000_000,
            &toro_usdc,
            pair_sp,
            false,
            &core_wp,
        )
        .unwrap();
        assert_eq!(toro_val, 6_250_000);
        // Exact inverse budget conversion: 6_250_000 toroSOL atoms -> 1_000_000 toroUSDC atoms!
        let asset_budget = convert_torosol_budget_to_side(
            &toro_usdc,
            6_250_000,
            &toro_usdc,
            pair_sp,
            false,
            &core_wp,
        )
        .unwrap();
        assert_eq!(asset_budget, 1_000_000);

        // External 6-dec quote paired with toroUSDC at 1:1 (sqrt_price = Q64) also normalizes to 6_250_000 toroSOL atoms!
        let bridge_wp = sample_whirlpool(toro_usdc, ext_usdc, Q64, 0);
        let ext_toro_val = convert_pool_side_to_torosol(
            &ext_usdc,
            1_000_000,
            &toro_usdc,
            pair_sp,
            false,
            &bridge_wp,
        )
        .unwrap();
        assert_eq!(ext_toro_val, 6_250_000);

        // 3. Wave A P2-2: `compute_stranded_surplus` recovers stranded unreserved 40% Auto-LP tokens cleanly!
        assert_eq!(compute_stranded_surplus(500_000, 100_000, 50_000), 350_000);
        assert_eq!(compute_stranded_surplus(150_000, 100_000, 50_000), 0);
        assert_eq!(compute_stranded_surplus(80_000, 100_000, 50_000), 0);
    }

    #[test]
    fn test_v22_lag_integrated_twap_flash_down_surge_up_and_pr1508_ratchet() {
        // 1. True lag-integrated TWAP & volatility (`sum(prev_price * dt)` and `sum(prev_vol * dt)`):
        //    After 300s idle at price = Q64 (1.00) and vol = 0, a sudden 4x flash spike MUST NOT hijack
        //    either the 300s TWAP anchor OR `twap_vol_bps` (v2.3 #1144 R2)!
        let mut ring = PairTwapRing::default();
        ring.init(1_000, 100, Q64);
        let flash_5x = Q64.saturating_mul(2); // 4x price (sqrt = 2x)
        assert!(ring.record(1_300, 750, flash_5x, 300, 10_000));
        let twap_after_flash = ring.twap_price_x64(300).unwrap();
        assert_eq!(twap_after_flash, Q64, "lag-integrated TWAP must hold prev_price across idle gap!");
        assert_eq!(price_delta_bps(Q64, twap_after_flash), 0);
        assert_eq!(ring.twap_vol_bps(300), 0, "v2.3 R2: single-slot flash spike MUST get 0 immediate TWAP vol weight!");
        assert_eq!(ring.last_eff_vol_bps, 10_000, "realized vol stored for next spaced interval");

        // 2. Step-gated realtime Orca `fee_rate` lever:
        //    - Deadzone dislocation >= 150 bp flashes DOWN to `2 bp` (200 Orca fee_rate) even when `allow_step == false`!
        //    - Clearing dislocation snaps back immediately to `min_bps` (30 bp) even when `allow_step == false`!
        //    - Same-slot spam (`allow_step == false`) CANNOT bypass `max_step_bps` (75 bp)!
        //    - After a single flash spike (twap_vol == 0), `allow_step == true` stays at min_bps (30 bp)!
        //    - After a SECOND sustained spaced obs (+60s), lag-integrated vol surges smoothly `30 -> 105 -> 180 -> 250`!
        let mut lever = PairFeeLever::lp_from_preset(PairAggroPreset::MostAggro, FeeLeverMode::AutoTwap);
        // Same-slot spam does not step current_bps (80 -> stays 80)
        assert_eq!(lever.evaluate_twap_with_step_gate(&ring, 50, false), 80);
        // Deadzone dislocation (200 bp >= 150 bp trigger) flashes instantly to 2 bp!
        assert_eq!(lever.evaluate_twap_with_step_gate(&ring, 200, false), 2);
        // Dislocation clears -> immediately snaps back to min_bps (30 bp) even same-slot!
        assert_eq!(lever.evaluate_twap_with_step_gate(&ring, 20, false), 30);
        // Single flash spike has twap_vol == 0 -> cannot surge fee on 1-slot manipulation!
        assert_eq!(lever.evaluate_twap_with_step_gate(&ring, 20, true), 30);
        // Sustained vol across a second >=15s spaced interval integrates into twap_vol_bps -> smooth surge!
        assert!(ring.record(1_360, 900, flash_5x, 300, 10_000));
        assert!(ring.twap_vol_bps(120) >= 250);
        assert_eq!(lever.evaluate_twap_with_step_gate(&ring, 20, true), 105);
        assert_eq!(lever.evaluate_twap_with_step_gate(&ring, 20, true), 180);
        assert_eq!(lever.evaluate_twap_with_step_gate(&ring, 20, true), 250);

        // 3. PR #1508 quadratic ratchet (`floor * n^2`) composes cleanly on top:
        let mut cfg = PairSlotRefConfig::from_preset(PairAggroPreset::MostAggro, 1_000);
        let (mut v_s, mut v_sc, mut v_w, mut v_wc) = (500u64, 10u64, 0u64, 10u64);
        let (mut a_s, mut a_sc, mut a_w, mut a_wc) = (0u64, 0u64, 0u64, 0u64);
        let r1 = evaluate_slot_ref_fee(&mut cfg, &mut a_s, &mut a_sc, &mut a_w, &mut a_wc, &mut v_s, &mut v_sc, &mut v_w, &mut v_wc, 500, 100_000).unwrap();
        let r2 = evaluate_slot_ref_fee(&mut cfg, &mut a_s, &mut a_sc, &mut a_w, &mut a_wc, &mut v_s, &mut v_sc, &mut v_w, &mut v_wc, 500, 100_000).unwrap();
        let r3 = evaluate_slot_ref_fee(&mut cfg, &mut a_s, &mut a_sc, &mut a_w, &mut a_wc, &mut v_s, &mut v_sc, &mut v_w, &mut v_wc, 500, 100_000).unwrap();
        let r4 = evaluate_slot_ref_fee(&mut cfg, &mut a_s, &mut a_sc, &mut a_w, &mut a_wc, &mut v_s, &mut v_sc, &mut v_w, &mut v_wc, 500, 100_000).unwrap();
        assert_eq!((r1.0, r2.0, r3.0, r4.0), (0, 0, 135, 240));
    }

    #[test]
    fn test_v23_zero_drift_layouts_exact_rebalance_and_graph_oracle_math() {
        // 1. Strict 0 B struct-drift assertions across ALL live mainnet PDAs & Pod sub-structs!
        assert_eq!(core::mem::size_of::<crate::state::ProtocolConfig>(), 1_432);
        assert_eq!(core::mem::size_of::<crate::state::LaunchedLst>(), 1_608);
        assert_eq!(core::mem::size_of::<crate::state::ActorRefCounter>(), 112);
        assert_eq!(core::mem::size_of::<crate::wrap::WrapVault>(), 1_736);
        assert_eq!(core::mem::size_of::<ManagedPair>(), 1_976);
        assert_eq!(core::mem::size_of::<PairActorRef>(), 120);
        assert_eq!(core::mem::size_of::<crate::router::RouterConfig>(), 1_328);
        assert_eq!(core::mem::size_of::<PairTwapRing>(), 1_064);
        assert_eq!(core::mem::offset_of!(PairTwapRing, last_eff_vol_bps), 1_058);
        assert_eq!(core::mem::size_of::<PairTwapObservation>(), 64);
        assert_eq!(core::mem::size_of::<PairFeeLever>(), 24);
        assert_eq!(core::mem::size_of::<PairSlotRefConfig>(), 64);
        assert_eq!(core::mem::size_of::<toro_common::FeeLever>(), 56);
        assert_eq!(core::mem::size_of::<toro_common::TwapRingBuffer>(), 1_072);
        assert_eq!(core::mem::size_of::<toro_common::SlotReferenceFeeConfig>(), 56);
        assert_eq!(core::mem::size_of::<toro_common::ActorRefState>(), 40);

        // 2. v2.3 R1a/R1bc: 95/5 skewed range (`tick = 0`, `[-20, 380]`, `torosol_is_a = false`, T = 0):
        //    Old code converted 50% (500_000 = 10x overshoot!); exact formula converts ~5% (~50_000)!
        let skewed_x = compute_lst_balancing_convert_amount(Q64, -20, 380, 1_000_000, 0, false).unwrap();
        assert!(
            (49_000..=51_000).contains(&skewed_x),
            "95/5 range must convert ~5% (not 50%!), got {skewed_x}"
        );
        // Zero excess-toroSOL stranding check on high-ratio narrow 6-vs-9-dec range (`tick = 18_326`, `[18_320, 18_336]`):
        let sp_usdc = tick_to_sqrt_price_x64(18_326).unwrap();
        let narrow_x = compute_lst_balancing_convert_amount(sp_usdc, 18_320, 18_336, 1_000_000, 0, false).unwrap();
        assert!(
            narrow_x > 300_000 && narrow_x < 450_000,
            "narrow 6-vs-9-dec range must never round to 0 or 50% overshoot, got {narrow_x}"
        );
        // Existing toroSOL surplus reduces conversion cleanly and never goes negative:
        let partial_x = compute_lst_balancing_convert_amount(Q64, -400, 400, 1_000_000, 400_000, false).unwrap();
        assert!(
            (299_999..=300_001).contains(&partial_x),
            "exact partial rebalance (1M asset, 400k toro) must convert ~300k, got {partial_x}"
        );
        // Inverted orientation (`torosol_is_a = true`) symmetric check:
        let inv_x = compute_lst_balancing_convert_amount(Q64, -400, 400, 1_000_000, 400_000, true).unwrap();
        assert!(
            (299_999..=300_001).contains(&inv_x),
            "inverted partial rebalance must convert ~300k, got {inv_x}"
        );

        // 3. v2.3 Tier 1/2 canonical quote + Pyth feed binding & sqrt_price conversion:
        assert!(is_canonical_quote_mint(&WSOL_MINT));
        assert!(is_canonical_quote_mint(&USDC_MINT));
        assert!(!is_canonical_quote_mint(&Address::from([0xEEu8; 32])));
        assert_eq!(expected_pyth_feed_id(&WSOL_MINT), Some(PYTH_FEED_SOL_USD));
        assert_eq!(expected_pyth_feed_id(&USDC_MINT), Some(PYTH_FEED_USDC_USD));
        assert_eq!(expected_pyth_feed_id(&Address::from([0xEEu8; 32])), None);

        // Pyth $1.00 (100_000_000 @ expo=-8) on 6-dec/6-dec pool -> sqrt_price == Q64!
        let p1 = ParsedPythPrice {
            feed_id: PYTH_FEED_USDC_USD,
            price: 100_000_000,
            conf: 10_000,
            expo: -8,
            publish_time: 1_700_000_000,
        };
        assert_eq!(pyth_price_to_sqrt_price_x64(&p1, 6, 6, false).unwrap(), Q64);

        // Cross-TWAP sqrt_price across all 4 orientations:
        assert_eq!(compute_cross_sqrt_price_x64(Q64, true, Q64, true).unwrap(), Q64);
        assert_eq!(compute_cross_sqrt_price_x64(Q64, false, Q64, false).unwrap(), Q64);
        assert_eq!(compute_cross_sqrt_price_x64(Q64, false, Q64, true).unwrap(), Q64);
        assert_eq!(compute_cross_sqrt_price_x64(Q64, true, Q64, false).unwrap(), Q64);
        // sp_a = 2*Q64 (a_toro_is_a=true -> a=4 toro), sp_b = 2*Q64 (b_toro_is_a=false -> b=0.25 toro)
        // => sqrt(b/a)*Q64 = Q64/4!
        assert_eq!(
            compute_cross_sqrt_price_x64(Q64 * 2, true, Q64 * 2, false).unwrap(),
            Q64 / 4
        );
    }
}
