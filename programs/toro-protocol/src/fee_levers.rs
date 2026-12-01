//! Unified zero-copy `#![no_std]` `FeeLever` + `TwapRingBuffer` + 3-tier
//! `AggroPreset` (`Chill`, `Balanced`, `MostAggro`) wrapper for `toro-protocol`.
//!
//! Owned by `@launchpad-dev`; consumed by `launchpad`, `wrap`, `liq_manager`, and `router`.

use anchor_lang::prelude::*;
pub use toro_common::fee_lever::{
    AggroPreset, FeeCrankOutcome, FeeLever, FeeLeverConfig, FeeLeverMode, PodU128,
    TwapObservation, TwapRingBuffer, TwapSnapshot, DEFAULT_TWAP_WINDOW_SECS,
    MIN_OBSERVATION_SPACING_SECS, TWAP_RING_LEN, ZERO_CREATOR,
};

use crate::state::ToroError;

/// Maps a `FeeLever` / `TwapRingBuffer` `ProgramError` onto typed `ToroError`.
#[inline]
pub fn map_lever_err(e: ProgramError) -> Error {
    match e {
        ProgramError::MissingRequiredSignature => ToroError::FeeLeverLocked.into(),
        ProgramError::ArithmeticOverflow => ToroError::MathOverflow.into(),
        _ => ToroError::InvalidBps.into(),
    }
}

/// Validates and parses `mode: u8` into `FeeLeverMode`.
#[inline]
pub fn parse_mode(mode: u8) -> Result<FeeLeverMode> {
    FeeLeverMode::try_from_u8(mode).map_err(|_| ToroError::InvalidFeeLeverMode.into())
}

/// Validates and parses `preset: u8` into `AggroPreset`.
#[inline]
pub fn parse_preset(preset: u8) -> Result<AggroPreset> {
    AggroPreset::try_from_u8(preset).map_err(|_| ToroError::InvalidAggroPreset.into())
}

/// Records an observation into `ring`, mapping backward timestamps to `ToroError::NonMonotonicTimestamp`.
#[inline]
pub fn record_twap_observation(
    ring: &mut TwapRingBuffer,
    spot_price_x64: u128,
    floor_price_x64: u128,
    fee_volume_delta: u64,
    now_ts: i64,
    now_slot: u64,
) -> Result<TwapSnapshot> {
    if ring.obs_count > 0 {
        let head = (ring.head_idx as usize) % TWAP_RING_LEN;
        if now_ts < ring.observations[head].timestamp {
            return Err(ToroError::NonMonotonicTimestamp.into());
        }
    }
    ring.record_observation(
        spot_price_x64,
        floor_price_x64,
        fee_volume_delta,
        now_ts,
        now_slot,
    )
    .map_err(map_lever_err)
}

/// Anti-flash-loan check (Board #730): asserts live `spot_price_x64` is within
/// `max_dev_bps` of `ring`'s current TWAP price, failing with `SpotTwapDeviationExceeded`.
#[inline]
pub fn require_spot_within_twap(
    ring: &TwapRingBuffer,
    spot_price_x64: u128,
    max_dev_bps: u16,
    now_ts: i64,
) -> Result<u16> {
    ring.assert_spot_within_twap(spot_price_x64, max_dev_bps, now_ts)
        .map_err(|_| ToroError::SpotTwapDeviationExceeded.into())
}
