//! Shared `#![no_std]` constants, zero-copy parsers, checked floor-safe math,
//! unified `FeeLever` TWAP ring buffer (#705), and exact PR #1508 `SlotReferenceFee`
//! dual quadratic ratchet for the `toro-launchpad-v2` Anchor v2 (Pinocchio) suite.
//!
//! Owned by `@launchpad-dev`; coordinated with `@wrap-dev`, `@liq-manager-dev`,
//! and `@router-dev`.

#![cfg_attr(not(feature = "idl-build"), no_std)]

use anchor_lang::prelude::Address;

pub mod fee_lever;
pub mod math;
pub mod slot_reference_fee;
pub mod stake_pool;
pub mod token22;
pub mod whirlpool;

pub use fee_lever::*;
pub use math::*;
pub use slot_reference_fee::*;
pub use stake_pool::*;
pub use token22::*;
pub use whirlpool::*;

// =============================================================================
// Unified Single Program ID (`programs/toro-protocol`)
// =============================================================================

pub const TORO_PROTOCOL_PROGRAM_ID: Address =
    anchor_lang::address!("toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG");

// =============================================================================
// Live Mainnet `toroSOL` Constants (verified live on mainnet-beta)
// =============================================================================

/// Canonical `toroSOL` Token-2022 mint (9 decimals, TransferFeeConfig + Metadata).
pub const TOROSOL_MINT: Address =
    anchor_lang::address!("Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt");
/// Sanctum SPL Single-Validator StakePool program hosting live `toroSOL`.
pub const TOROSOL_STAKE_POOL_PROGRAM: Address = SANCTUM_SPL_STAKE_POOL_PROGRAM;
/// Live `toroSOL` StakePool account (611 bytes).
pub const TOROSOL_STAKE_POOL: Address =
    anchor_lang::address!("3X1zrKG6mkWPrbKNuBckNEwUKeQkEB3FEcbSAUdzzAfp");
/// Live `toroSOL` StakePool withdraw authority PDA (`[TOROSOL_STAKE_POOL, b"withdraw"]`, bump 254).
pub const TOROSOL_WITHDRAW_AUTHORITY: Address =
    anchor_lang::address!("yGRadR1WvSvozEPdJ318qvABDZ4nY1aAg1eovx6ia8k");
pub const TOROSOL_WITHDRAW_BUMP: u8 = 254;
/// Live `toroSOL` ValidatorList account.
pub const TOROSOL_VALIDATOR_LIST: Address =
    anchor_lang::address!("9mzC5oFsYvDehZzJHVc39kZeGTekLXRrhP54R2UUUq5k");
/// Live `toroSOL` ReserveStake account.
pub const TOROSOL_RESERVE_STAKE: Address =
    anchor_lang::address!("FewUSFpSCUorumAgnUjTTSG1zaQXTnKwNQjFo2fSRhuS");
/// Live `toroSOL` StakePool manager fee Token-2022 account.
pub const TOROSOL_MANAGER_FEE_ACCOUNT: Address =
    anchor_lang::address!("DruV37zLUcsTdDmPzMWZSw2jXKBrogcTo9BYCc2TQgLj");
/// Live `toroSOL` flagship Orca Whirlpool (`SOL/toroSOL`).
pub const TOROSOL_FLAGSHIP_WHIRLPOOL: Address =
    anchor_lang::address!("3m5V1UfeYiFUiMRQxvdZQv6kktUcSCHzbMa4HsVSt2Up");

// =============================================================================
// Pinned SPL-Family StakePool Programs (exact PR #4 security pinning)
// =============================================================================

pub const SPL_STAKE_POOL_PROGRAM: Address =
    anchor_lang::address!("SPoo1Ku8WFXoNDMHPsrGSTSG1Y47rzgn41SLUNakuHy");
pub const SANCTUM_SPL_STAKE_POOL_PROGRAM: Address =
    anchor_lang::address!("SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY");
pub const SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM: Address =
    anchor_lang::address!("SPMBzsVUuoHA4Jm6KunbsotaahvVikZs1JyTW6iJvbn");

pub const PINNED_STAKE_POOL_PROGRAMS: [Address; 3] = [
    SPL_STAKE_POOL_PROGRAM,
    SANCTUM_SPL_STAKE_POOL_PROGRAM,
    SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM,
];

#[inline]
pub fn is_pinned_stake_pool_program(key: &Address) -> bool {
    anchor_lang::address_eq(key, &SPL_STAKE_POOL_PROGRAM)
        || anchor_lang::address_eq(key, &SANCTUM_SPL_STAKE_POOL_PROGRAM)
        || anchor_lang::address_eq(key, &SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM)
}

// =============================================================================
// Canonical External Program, Sysvar & Mint IDs
// =============================================================================

pub const SYSTEM_PROGRAM_ID: Address =
    anchor_lang::address!("11111111111111111111111111111111");
pub const TOKEN_PROGRAM_ID: Address =
    anchor_lang::address!("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
pub const TOKEN_2022_PROGRAM_ID: Address =
    anchor_lang::address!("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");
pub const ATA_PROGRAM_ID: Address =
    anchor_lang::address!("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL");
pub const MEMO_PROGRAM_ID: Address =
    anchor_lang::address!("MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr");
pub const ORCA_WHIRLPOOL_PROGRAM_ID: Address =
    anchor_lang::address!("whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc");
pub const STAKE_PROGRAM_ID: Address =
    anchor_lang::address!("Stake11111111111111111111111111111111111111");
pub const SYSVAR_CLOCK_ID: Address =
    anchor_lang::address!("SysvarC1ock11111111111111111111111111111111");
pub const SYSVAR_STAKE_HISTORY_ID: Address =
    anchor_lang::address!("SysvarStakeHistory1111111111111111111111111");
pub const SYSVAR_RENT_ID: Address =
    anchor_lang::address!("SysvarRent111111111111111111111111111111111");
pub const WSOL_MINT: Address =
    anchor_lang::address!("So11111111111111111111111111111111111111112");
/// PermissionlessLST upstream reference router program ID (PR #4).
pub const PERMISSIONLESS_LST_REFERENCE_PROGRAM: Address =
    anchor_lang::address!("9XPcSKi9zHn2eqZGUFEDpPC5PBF1oAu3NhyzTrkoe3h3");
/// Pyth Solana Receiver program ID for permissionless Tier 2 `PriceUpdateV2` verification (#763).
pub const PYTH_RECEIVER_PROGRAM_ID: Address =
    anchor_lang::address!("rec5EKMGg6MxZYaMdyBfgwp4d5rB9T1VQH5pJv5LtFJ");
pub const PYTH_PRICE_UPDATE_V2_DISC: [u8; 8] = [34, 241, 35, 99, 157, 126, 244, 205];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedPythPriceUpdateV2 {
    pub feed_id: [u8; 32],
    pub price: i64,
    pub conf: u64,
    pub expo: i32,
    pub publish_time: i64,
}

impl ParsedPythPriceUpdateV2 {
    pub const MIN_FULL_LEN: usize = 101;

    /// Parses and validates a `VerificationLevel::Full` Pyth `PriceUpdateV2` account
    /// (`price > 0`, `publish_time <= now_ts + 15` to tolerate normal mainnet Pythnet
    /// clock lead, `now_ts - publish_time <= max_age_secs`, `conf * 10_000 <= price * max_conf_bps`).
    pub fn parse_and_verify(
        data: &[u8],
        now_ts: i64,
        max_age_secs: i64,
        max_conf_bps: u64,
    ) -> core::result::Result<Self, solana_program_error::ProgramError> {
        use solana_program_error::ProgramError;
        if data.len() < Self::MIN_FULL_LEN
            || data[0..8] != PYTH_PRICE_UPDATE_V2_DISC
            || data[40] != 1
        {
            return Err(ProgramError::InvalidAccountData);
        }
        let feed_id: [u8; 32] = data[41..73].try_into().unwrap();
        let price = i64::from_le_bytes(data[73..81].try_into().unwrap());
        let conf = u64::from_le_bytes(data[81..89].try_into().unwrap());
        let expo = i32::from_le_bytes(data[89..93].try_into().unwrap());
        let publish_time = i64::from_le_bytes(data[93..101].try_into().unwrap());
        if price <= 0 {
            return Err(ProgramError::InvalidAccountData);
        }
        if publish_time > now_ts.saturating_add(15)
            || now_ts.saturating_sub(publish_time) > max_age_secs
        {
            return Err(ProgramError::InvalidArgument);
        }
        let lhs = u128::from(conf)
            .checked_mul(BPS_DENOM)
            .ok_or(ProgramError::ArithmeticOverflow)?;
        let rhs = u128::from(price as u64)
            .checked_mul(u128::from(max_conf_bps))
            .ok_or(ProgramError::ArithmeticOverflow)?;
        if lhs > rhs {
            return Err(ProgramError::InvalidArgument);
        }
        Ok(Self {
            feed_id,
            price,
            conf,
            expo,
            publish_time,
        })
    }
}

#[inline]
pub fn is_supported_token_program(key: &Address) -> bool {
    anchor_lang::address_eq(key, &TOKEN_PROGRAM_ID)
        || anchor_lang::address_eq(key, &TOKEN_2022_PROGRAM_ID)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn pr694_exact_test_vectors() {
        // Wrap: supply=100_000, escrow=150_001, amount=750 -> floor(750*100_000/150_001) = 499
        assert_eq!(convert_floor_nonzero(750, 100_000, 150_001).unwrap(), 499);
        // Unwrap: supply=100_000, escrow=150_001, amount=500 -> floor(500*150_001/100_000) = 750
        assert_eq!(convert_floor_nonzero(500, 150_001, 100_000).unwrap(), 750);
        // Zero output rejected
        assert!(convert_floor_nonzero(1, 100_000, 150_001).is_err());
        assert!(convert_floor_nonzero(0, 100_000, 100_000).is_err());
        assert!(convert_floor_nonzero(100, 100_000, 0).is_err());
    }

    #[test]
    fn pr1508_exact_test_vectors() {
        // config(floor=10, cap=10_000, free=1)
        assert_eq!(schedule_bps(10, 10_000, 1, 1), 0);
        assert_eq!(schedule_bps(10, 10_000, 1, 2), 40);
        assert_eq!(schedule_bps(10, 10_000, 1, 3), 90);
        assert_eq!(schedule_bps(10, 10_000, 1, 5), 250);
        assert_eq!(schedule_bps(10, 10_000, 1, 10), 1_000);
        assert_eq!(schedule_bps(10, 10_000, 1, 31), 9_610);
        assert_eq!(schedule_bps(10, 10_000, 1, 32), 10_000);
        assert_eq!(schedule_bps(10, 10_000, 1, 1_000_000), 10_000);

        // config(floor=10, cap=500, free=0)
        assert_eq!(schedule_bps(10, 500, 0, 1), 10);
        assert_eq!(schedule_bps(10, 500, 0, 7), 490);
        assert_eq!(schedule_bps(10, 500, 0, 8), 500);

        // Ceil rounding
        assert_eq!(calculate_fee_at(1, 40), Some(1));
        assert_eq!(calculate_fee_at(1_000_000, 40), Some(4_000));
        assert_eq!(calculate_fee_at(u64::MAX, 10_000), Some(u64::MAX));
    }

    #[test]
    fn pr1508_quieter_side_antidust_and_window_reset() {
        let mut cfg = SlotReferenceFeeConfig {
            slow_window_slots: 1_280,
            min_reference_amount: 1_000,
            floor_basis_points: 10,
            cap_basis_points: 10_000,
            free_references: 1,
            slow_floor_basis_points: 2,
            slow_cap_basis_points: 500,
            slow_free_references: 2,
            enabled: 1,
            ..Default::default()
        };
        let mut vault = ActorRefState {
            slot: 100,
            slot_count: 50,
            window: 0,
            window_count: 50,
            withheld_amount: 0,
        };
        let mut human = ActorRefState::default();

        // Human 1st swap against hot vault -> min(51, 1) = 1 < FAST_OWN_MIN(3) -> 0 fast fee & 0 slow fee!
        let q1 = evaluate_and_record(&mut cfg, &mut human, &mut vault, 10_000, 100).unwrap();
        assert!(q1.counts_globally);
        assert_eq!(q1.own_slot_ordinal, 1);
        assert_eq!(q1.fast_bps, 0);
        assert_eq!(q1.slow_bps, 0);
        assert_eq!(q1.fee_amount, 0);

        // Dust transfer from attacker to victim (< min_reference_amount=1_000) MUST NOT mutate victim!
        let mut attacker = ActorRefState::default();
        let victim_before = human;
        let q_dust = evaluate_and_record(&mut cfg, &mut attacker, &mut human, 999, 100).unwrap();
        assert!(!q_dust.counts_globally);
        assert_eq!(human, victim_before, "dust must never mutate destination ordinal");

        // Serial bot on 3rd own reference in same slot triggers fast quadratic fee!
        let mut bot = ActorRefState::default();
        let _ = evaluate_and_record(&mut cfg, &mut bot, &mut vault, 10_000, 100).unwrap();
        let _ = evaluate_and_record(&mut cfg, &mut bot, &mut vault, 10_000, 100).unwrap();
        let q3 = evaluate_and_record(&mut cfg, &mut bot, &mut vault, 10_000, 100).unwrap();
        assert_eq!(q3.own_slot_ordinal, 3);
        assert!(q3.fast_bps > 0);
        assert!(q3.fee_amount > 0);

        // Window reset at slot 1_280 (window 1)
        let q_next_win = evaluate_and_record(&mut cfg, &mut human, &mut vault, 10_000, 1_280).unwrap();
        assert_eq!(human.window, 1);
        assert_eq!(human.window_count, 1);
        assert_eq!(q_next_win.slow_bps, 0);
    }

    #[test]
    fn fee_lever_twap_anti_manipulation_wraparound_and_renounce() {
        let creator = [7u8; 32];
        let mut ring = TwapRingBuffer::default();
        ring.init(15, 60, Q64, 1_000, 100).unwrap();
        let mut lever = FeeLever::new_checked(
            FeeLeverConfig {
                mode: FeeLeverMode::Hybrid,
                preset: AggroPreset::MostAggro,
                creator,
                initial_bps: 200,
                min_bps: 50,
                max_bps: 500,
                base_bps: 100,
                max_step_bps: 100,
                target_vol_bps: 400,
                flash_detonate_bps: 1_000,
            },
            1_000,
        )
        .unwrap();

        // Same-slot manipulation attempt -> strict no-op!
        let same_slot = lever
            .record_and_crank(&mut ring, Q64 * 5, Q64, 999, 1_030, 100)
            .unwrap();
        assert!(!same_slot.observed);
        assert_eq!(lever.current_bps, 200);

        // Sub-spacing (<15s) manipulation attempt -> strict no-op!
        let too_soon = lever
            .record_and_crank(&mut ring, Q64 * 5, Q64, 999, 1_010, 105)
            .unwrap();
        assert!(!too_soon.observed);
        assert_eq!(lever.current_bps, 200);

        // Backward timestamp rejected!
        assert!(lever
            .record_and_crank(&mut ring, Q64, Q64, 0, 999, 105)
            .is_err());

        // Single-slot flash spike on first valid spacing gets ZERO immediate TWAP weight (lagged integration!)
        let flash1 = lever
            .record_and_crank(&mut ring, Q64 * 2, Q64, 1_000, 1_020, 120)
            .unwrap();
        assert!(flash1.observed);
        assert_eq!(flash1.twap_vol_bps, 0);

        // Sustained volatility across next 20 observations (forces full ring wrap-around past N=16!)
        let mut ts = 1_040i64;
        let mut slot = 150u64;
        for i in 0..20u64 {
            let price = if i % 2 == 0 { Q64 + Q64 / 5 } else { Q64 };
            let out = lever
                .record_and_crank(&mut ring, price, Q64, 500, ts, slot)
                .unwrap();
            assert!(out.observed);
            assert!(out.new_bps >= lever.min_bps && out.new_bps <= lever.max_bps);
            ts += 20;
            slot += 50;
        }
        assert_eq!(ring.obs_count as usize, TWAP_RING_LEN);
        assert!(lever.current_bps > lever.base_bps);

        // Creator override within bounds works; exceeding max_bps fails
        assert!(lever.creator_set_bps(&creator, 300).is_ok());
        assert!(lever.creator_set_bps(&creator, 501).is_err());
        // Cannot raise max_bps above initial 500
        assert!(lever
            .creator_tune_params(&creator, 50, 600, 100, 100, 400, 1_000)
            .is_err());

        // Creator renounce is permanent & irreversible
        lever.renounce_creator(&creator).unwrap();
        assert!(lever.is_renounced());
        assert!(lever.creator_set_bps(&creator, 250).is_err());
        assert!(lever.renounce_creator(&creator).is_err());
    }

    #[test]
    fn aggro_presets_all_three_tiers() {
        let chill = FeeLever::from_preset_t22(AggroPreset::Chill, FeeLeverMode::AutoTwap, ZERO_CREATOR);
        assert_eq!((chill.min_bps, chill.max_bps, chill.current_bps, chill.max_step_bps), (25, 100, 50, 15));
        let bal = FeeLever::from_preset_t22(AggroPreset::Balanced, FeeLeverMode::AutoTwap, ZERO_CREATOR);
        assert_eq!((bal.min_bps, bal.max_bps, bal.current_bps, bal.max_step_bps), (50, 250, 150, 35));
        let aggro = FeeLever::from_preset_t22(AggroPreset::MostAggro, FeeLeverMode::AutoTwap, ZERO_CREATOR);
        assert_eq!((aggro.min_bps, aggro.max_bps, aggro.current_bps, aggro.max_step_bps), (150, 500, 300, 75));

        let sr_chill = SlotReferenceFeeConfig::from_preset(AggroPreset::Chill);
        assert_eq!((sr_chill.slow_floor_basis_points, sr_chill.floor_basis_points), (1, 2));
        let sr_bal = SlotReferenceFeeConfig::from_preset(AggroPreset::Balanced);
        assert_eq!((sr_bal.slow_floor_basis_points, sr_bal.floor_basis_points), (2, 5));
        let sr_aggro = SlotReferenceFeeConfig::from_preset(AggroPreset::MostAggro);
        assert_eq!((sr_aggro.slow_floor_basis_points, sr_aggro.floor_basis_points), (5, 15));

        // Verify LP preset flash_detonate_bps > target_vol_bps (never inverted!) & smooth intermediate step (#765 #5)
        for preset in [AggroPreset::Chill, AggroPreset::Balanced, AggroPreset::MostAggro] {
            let mut lp = FeeLever::from_preset_lp(preset, FeeLeverMode::AutoTwap, ZERO_CREATOR);
            assert!(lp.flash_detonate_bps > lp.target_vol_bps);
            assert_eq!(preset.lp_flash_detonate_fee_rate(), 200);
            let mid_snap = TwapSnapshot {
                observed: true,
                twap_price_x64: Q64,
                twap_vol_bps: lp.target_vol_bps / 2,
                window_fee_volume: 1_000,
            };
            lp.current_bps = lp.min_bps;
            let out = lp.apply_twap_snapshot(&mid_snap).unwrap();
            assert!(
                out.new_bps > lp.min_bps && out.new_bps < lp.max_bps,
                "mid vol must produce smooth intermediate LP fee, not slam to max_bps!"
            );
        }
    }

    #[test]
    fn calc_relative_price_x64_extreme_ratios_no_saturation() {
        // 2:1 ratio exact
        assert_eq!(calc_relative_price_x64(20_000, 10_000, 10_000, 10_000).unwrap(), 2 * Q64);
        // High NAV ratio (~1_000_000_000 / 1 vs 3 / 1 -> asset_nav > 2^93, rem * 2^32 would overflow!)
        let p = calc_relative_price_x64(1_000_000_001, 1, 3, 1).unwrap();
        let expected_int = 333_333_333u128 * Q64 + (2 * Q64) / 3;
        assert!(p.abs_diff(expected_int) <= (1u128 << 33), "extreme ratio drifted: got {p}, expected ~{expected_int}");
        // Fractional high-denominator ratio (1/3 = 0.3333...)
        let p_frac = calc_relative_price_x64(1, 1, 3, 1).unwrap();
        assert!(p_frac.abs_diff(Q64 / 3) <= 2);
    }

    #[test]
    fn pyth_price_update_v2_and_transfer_hook_flag() {
        let mut buf = [0u8; 101];
        buf[0..8].copy_from_slice(&PYTH_PRICE_UPDATE_V2_DISC);
        buf[40] = 1; // VerificationLevel::Full
        buf[73..81].copy_from_slice(&150_000_000i64.to_le_bytes()); // $1.50
        buf[81..89].copy_from_slice(&1_000_000u64.to_le_bytes());   // ~0.67% conf <= 5%
        buf[89..93].copy_from_slice(&(-8i32).to_le_bytes());
        buf[93..101].copy_from_slice(&1_700_000_000i64.to_le_bytes());
        assert!(ParsedPythPriceUpdateV2::parse_and_verify(&buf, 1_700_000_060, 120, 500).is_ok());
        // Mainnet Pythnet slight future clock lead (+5s) accepted; excessive future skew (+16s) rejected
        assert!(ParsedPythPriceUpdateV2::parse_and_verify(&buf, 1_699_999_995, 120, 500).is_ok());
        assert!(ParsedPythPriceUpdateV2::parse_and_verify(&buf, 1_699_999_984, 120, 500).is_err());
        // Stale rejected
        assert!(ParsedPythPriceUpdateV2::parse_and_verify(&buf, 1_700_000_500, 120, 500).is_err());
        // Partial verification rejected
        buf[40] = 0;
        assert!(ParsedPythPriceUpdateV2::parse_and_verify(&buf, 1_700_000_060, 120, 500).is_err());

        // TransferHookAccount flag check
        let mut tok = [0u8; 171];
        tok[165] = 2; // AccountType::Account
        tok[166..168].copy_from_slice(&EXT_TRANSFER_HOOK_ACCOUNT.to_le_bytes());
        tok[168..170].copy_from_slice(&1u16.to_le_bytes());
        tok[170] = 0;
        assert!(!is_t22_account_transferring(&tok));
        tok[170] = 1;
        assert!(is_t22_account_transferring(&tok));
    }

    #[test]
    fn fee_waterfall_exact_conservation_and_burn_rounding() {
        let wf = compute_fee_waterfall(1_003, 1_000, 100, 500, 6_000, 4_000).unwrap();
        assert_eq!(wf.protocol_fee, 100);
        assert_eq!(wf.crank_tip, 10);
        assert_eq!(wf.creator_share, 50);
        // Remainder = 843; add_liq = floor(843 * 4000 / 10000) = 337; burn = 506 (gets rounding dust!)
        assert_eq!(wf.add_liq_amount, 337);
        assert_eq!(wf.burn_amount, 506);
        assert_eq!(
            wf.protocol_fee + wf.crank_tip + wf.creator_share + wf.burn_amount + wf.add_liq_amount,
            1_003
        );
        // Exceeding creator harvest hard cap (2000 bps) fails!
        assert!(compute_fee_waterfall(1_000, 1_000, 100, 2_001, 6_000, 4_000).is_err());
    }

    #[test]
    fn pod_sizes_and_alignment() {
        assert_eq!(core::mem::size_of::<TwapObservation>(), 64);
        assert_eq!(core::mem::align_of::<TwapObservation>(), 8);
        assert_eq!(core::mem::size_of::<TwapRingBuffer>(), 1_072);
        assert_eq!(core::mem::align_of::<TwapRingBuffer>(), 8);
        assert_eq!(core::mem::size_of::<FeeLever>(), 56);
        assert_eq!(core::mem::align_of::<FeeLever>(), 2);
        assert_eq!(core::mem::size_of::<SlotReferenceFeeConfig>(), 56);
        assert_eq!(core::mem::align_of::<SlotReferenceFeeConfig>(), 8);
        assert_eq!(core::mem::size_of::<ActorRefState>(), 40);
        assert_eq!(core::mem::align_of::<ActorRefState>(), 8);
    }

    #[test]
    fn v22_realtime_pool_fees_deadband_and_twap_lag_integration() {
        // 1. Upstream SPL StakePool <= 1.5x withdrawal step-up cap + 10bp zero-baseline
        assert_eq!(clamp_stake_pool_withdrawal_fee_bps(0, 50), 15);
        assert_eq!(clamp_stake_pool_withdrawal_fee_bps(0, 12), 12);
        assert_eq!(clamp_stake_pool_withdrawal_fee_bps(5, 50), 7);
        assert_eq!(clamp_stake_pool_withdrawal_fee_bps(15, 50), 22);
        assert_eq!(clamp_stake_pool_withdrawal_fee_bps(50, 100), 75);
        assert_eq!(clamp_stake_pool_withdrawal_fee_bps(75, 20), 20); // unrestricted down-step

        // 2. Realtime deadzone-down vs surge-up + shock flash
        assert_eq!(step_realtime_fee_bps(100, 50, 200, 35, 200, 400, 300, true), 65);  // deadzone-down
        assert_eq!(step_realtime_fee_bps(65, 50, 200, 35, 200, 400, 0, false), 50);    // calm -> min
        assert_eq!(step_realtime_fee_bps(75, 50, 200, 35, 200, 400, 100, false), 110); // surge-up bounded
        assert_eq!(step_realtime_fee_bps(75, 50, 200, 35, 200, 400, 450, false), 200); // shock -> max

        // 3. T22 >= 10bp deadband suppresses tiny noise while allowing >= 10bp & boundary hits
        let mut t22 = FeeLever::from_preset_t22(AggroPreset::Balanced, FeeLeverMode::AutoTwap, ZERO_CREATOR);
        t22.current_bps = 100;
        let tiny_snap = TwapSnapshot {
            observed: true,
            twap_price_x64: Q64,
            twap_vol_bps: 70, // target = 50 + 200*70/250 = 106 -> delta=6 < 10 -> suppressed!
            window_fee_volume: 0,
        };
        let out_tiny = t22.apply_twap_snapshot_with_deadband(&tiny_snap, T22_SET_FEE_DEADBAND_BPS).unwrap();
        assert!(!out_tiny.fee_changed);
        assert_eq!(out_tiny.new_bps, 100);
        let big_snap = TwapSnapshot {
            observed: true,
            twap_price_x64: Q64,
            twap_vol_bps: 100, // target = 50 + 80 = 130 -> delta=30 >= 10 -> applied!
            window_fee_volume: 0,
        };
        let out_big = t22.apply_twap_snapshot_with_deadband(&big_snap, T22_SET_FEE_DEADBAND_BPS).unwrap();
        assert!(out_big.fee_changed);
        assert_eq!(out_big.new_bps, 130);

        // 4. Exact lag-integrated TWAP price & vol over uneven dt intervals
        let mut ring = TwapRingBuffer::default();
        ring.init(15, 120, Q64, 1_000, 100).unwrap();
        // t=1020 (+20s): prev=1.0*Q64, prev_vol=0 -> spike spot to 1.125*Q64 (exact 1250bp), zero immediate weight!
        let s1 = ring.record_observation(Q64 + (Q64 >> 3), Q64, 0, 1_020, 140).unwrap();
        assert_eq!(s1.twap_price_x64, Q64);
        assert_eq!(s1.twap_vol_bps, 0);
        // t=1040 (+20s): prev=1.125*Q64, prev_vol=1250bp -> 40s integral = (1.0*20 + 1.125*20)/40 = 1.0625*Q64, vol=625bp!
        let s2 = ring.record_observation(Q64, Q64, 0, 1_040, 180).unwrap();
        assert_eq!(s2.twap_price_x64, Q64 + (Q64 >> 4));
        assert_eq!(s2.twap_vol_bps, 625);
        assert_eq!(ring.current_twap_vol_bps(1_040), 625);
    }
}
