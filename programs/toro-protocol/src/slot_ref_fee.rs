//! Native PR #1508 (`solana-program/token-2022#1508`) `SlotReferenceFee`
//! dual quadratic repetition ratchet (`max(fast, slow)`) + quieter-side actor
//! rule (`min(src, dst)`) + anti-dust gating (`min_reference_amount`), plus
//! Anchor `ActorRefCounter` helpers for all `toro-protocol` modules.
//!
//! Owned by `@launchpad-dev`. See `docs/pr1508_slot_reference_fee.md`.

use anchor_lang::prelude::*;
pub use toro_common::slot_reference_fee::{
    calculate_fee_at, evaluate_and_record, evaluate_single_actor, schedule_bps, ActorRefState,
    SlotRefFeeQuote, SlotReferenceFeeConfig, StakeMetaInfo, DEFAULT_SLOW_FREE_REFERENCES,
    DEFAULT_SLOW_WINDOW_SLOTS, FAST_OWN_MIN, MAX_FEE_BASIS_POINTS,
};

pub use crate::state::{ActorRefCounter, SlotRefFeeAssessed, ACTOR_REF_SEED};
use crate::state::ToroError;

/// Applies exact PR #1508 two-sided quieter-side evaluation between two `ActorRefCounter` PDAs.
#[inline]
pub fn apply_reference(
    config: &mut SlotReferenceFeeConfig,
    source: &mut ActorRefState,
    dest: &mut ActorRefState,
    pre_fee_amount: u64,
    current_slot: u64,
) -> Result<SlotRefFeeQuote> {
    evaluate_and_record(config, source, dest, pre_fee_amount, current_slot)
        .map_err(|_| ToroError::InvalidSlotRefConfig.into())
}

/// Applies PR #1508 single-actor evaluation (against protocol pool/vault whose side is busier).
#[inline]
pub fn apply_single_actor_reference(
    config: &mut SlotReferenceFeeConfig,
    actor: &mut ActorRefState,
    pre_fee_amount: u64,
    current_slot: u64,
) -> Result<SlotRefFeeQuote> {
    evaluate_single_actor(config, actor, pre_fee_amount, current_slot)
        .map_err(|_| ToroError::InvalidSlotRefConfig.into())
}

/// Validates a `SlotReferenceFeeConfig` (`cap <= 10_000 && floor <= cap` for both schedules).
#[inline]
pub fn validate_slot_ref_config(config: &SlotReferenceFeeConfig) -> Result<()> {
    config
        .validate()
        .map_err(|_| ToroError::InvalidSlotRefConfig.into())
}

/// Computes the deterministic `ActorRefCounter` PDA for `(scope, actor)`.
#[inline]
pub fn derive_actor_ref_pda(scope: &Address, actor: &Address) -> (Address, u8) {
    Address::find_program_address(&[ACTOR_REF_SEED, scope.as_ref(), actor.as_ref()], &crate::ID)
}
