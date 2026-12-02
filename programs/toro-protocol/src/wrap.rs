//! Any-SPL / Any-Token-2022 appreciating-floor wrapper inside the unified
//! `toro-protocol` Anchor v2 (Pinocchio) program (`#700`, `#704`, `#705`,
//! `#706`, `#707`, `#709`, `#710`, `#720`, `#722`, `#730`).
//!
//! # Core Mechanics & Invariants
//! 1. **Exact PR #694 (`solana-program/token-wrap#694`) Rate Pricing**:
//!    - `Wrap`: measures exact received delta `actual_in = escrow_after - escrow_before`
//!      (100% safe for fee-bearing underlying Token-2022 mints like `toroSOL`!).
//!      When `wrapped_supply == 0`: enforces `actual_in >= min_initial_wrap` (anti-inflation
//!      first-depositor guard) and mints `1:1`. Otherwise mints
//!      `floor(net_in * wrapped_supply / escrow_before)` (rejects `== 0`).
//!    - `Unwrap`: computes `floor(amount * escrow / wrapped_supply)` (rejects `== 0`),
//!      burns wrapped T22, transfers unwrapped from `escrow`, and checks post-CPI
//!      `recipient_after - recipient_before >= min_unwrapped_out`.
//!    - Rounding ALWAYS favors remaining holders:
//!      `escrow_after * supply_before >= escrow_before * supply_after`.
//! 2. **DEX-Safe Token-2022 Wrapped Mint (`#707` & `#720`)**:
//!    - Default wrapped mints carry ONLY `TransferFeeConfig` (100% Orca + Raydium CLMM/CPMM
//!      + Meteora + Jupiter Metis + Jupiter Ultra compatible), with `mint_authority`,
//!      `withdraw_withheld_authority`, and `transfer_fee_config_authority` pinned to the
//!      immutable `WrapVault` PDA and `freeze_authority = None`.
//!    - Optional `enable_transfer_hook = 1` attaches `TransferHook` (`crate::ID`) for mints
//!      targeting `TokenBadge` + Jupiter Ultra / OKX DEX Router (`#720`).
//! 3. **Unified `FeeLever` + Shared `TwapRingBuffer` + 3-Tier `AggroPreset` (`#705`, `#722`) & PR #1508 `SlotReferenceFee` (`#706`)**:
//!    - Controls wrapped T22 `TransferFeeConfig` (`SetTransferFee`), optional `unwrap_fee_bps`
//!      (retained in `escrow` -> raises floor!), and bounded `wrap_referral_bps` (`<= 100 bps`,
//!      taken strictly OUT OF PR #694 `total_wrapped_out` so backing floor NEVER drops!).
//!    - Native PR #1508 dual quadratic repetition ratchet (`FAST_OWN_MIN = 3`, quieter-side
//!      `min(src, dst)`, anti-dust `< min_reference_amount`): casual humans pay `0`, serial
//!      same-slot bots pay quadratically into holder floor + `burnt-toroSOL` sink!
//! 4. **Permissionless Cranks & Permanent `burnt-toroSOL` Protocol Fee Sink (`#709`, `#730`)**:
//!    - `crank_harvest_and_burn`: permissionless harvest + burn with bounded keeper tip
//!      (`<= 250 bps`, paid strictly from harvested fee surplus when `>= min_harvest_threshold`),
//!      optional capped `creator_harvest_bps` (`<= 2000 bps`, renounceable to 0), mandatory
//!      protocol share unwrapped at PRE-BURN rate -> directly burned if `toroSOL`, or staged
//!      into `protocol_fee_treasury` for `flush_wsol_protocol_fees` (wSOL -> `DepositSol` ->
//!      `Burn toroSOL`) or permissionless self-calibrating Dutch auction `buy_protocol_fees_with_torosol`
//!      (any arbitrary SPL/T22 -> buyer burns `toroSOL` into permanent sink!).
//!    - Emits BOTH `emit!` AND truncation-proof self-CPI `emit_cpi!` (`EVENT_IX_TAG_LE`)!
//! 5. **Zero-CPI Internal Hooks for Single-Program Composition (`#710`)**:
//!    - Exports `wrap_internal`, `unwrap_internal` (for `router.rs`),
//!      `harvest_wrapped_fees_for_liq_manager` (for `liq_manager.rs` `crank_60_40`),
//!      `quote_wrap_exact`, `quote_unwrap_exact`, and `floor_nav_x64`.

use anchor_lang::prelude::*;
use anchor_lang::unchecked_invoke_signed_fixed;
use pinocchio::instruction::InstructionAccount;
use toro_common::{
    bps_mul_ceil, bps_mul_floor, calc_nav_x64, calculate_fee_at, compute_fee_waterfall,
    convert_floor_nonzero, derive_stake_pool_withdraw_authority, encode_deposit_sol_with_slippage,
    inspect_t22_mint_extensions, is_pinned_stake_pool_program, is_supported_token_program,
    mul_div_ceil, mul_div_floor, step_realtime_fee_bps, ActorRefState, AggroPreset, FeeLever,
    FeeLeverConfig, FeeLeverMode, ParsedMint, ParsedStakePool, ParsedTokenAccount,
    SlotReferenceFeeConfig, TwapRingBuffer, TwapSnapshot, DEFAULT_BURN_SHARE_BPS,
    MAX_CREATOR_HARVEST_BPS, MAX_PROTOCOL_FEE_BPS, MAX_T22_TRANSFER_FEE_BPS, MAX_WRAP_REFERRAL_BPS,
    MIN_BURN_SHARE_BPS, MIN_OBSERVATION_SPACING_SECS, Q64, SYSTEM_PROGRAM_ID,
    TOKEN_2022_PROGRAM_ID, TOKEN_PROGRAM_ID, TOROSOL_MINT, TOROSOL_STAKE_POOL,
    TOROSOL_STAKE_POOL_PROGRAM, WSOL_MINT,
};
pub use toro_common::T22_SET_FEE_DEADBAND_BPS;

use crate::cpi::{initialize_transfer_fee_config, token_initialize_account3, token_initialize_mint2};

/// Non-inlined 32-byte address equality (matches `liq_manager::addr_eq`, keeps SBF `.text` compact).
#[inline(never)]
fn wrap_addr_eq(a: &Address, b: &Address) -> bool {
    a.as_ref() == b.as_ref()
}
use crate::fee_levers::{map_lever_err, parse_mode, parse_preset, record_twap_observation};
use crate::slot_ref_fee::{apply_single_actor_reference, derive_actor_ref_pda};
use crate::state::{
    ActorRefCounter, ProtocolConfig, ToroError, ToroSolBurnedToSink, ACTOR_REF_SEED,
    MANAGED_PAIR_SEED, PROTOCOL_CONFIG_SEED, SINK_SOURCE_LAUNCH_FEE, SINK_SOURCE_SLOT_REF_FEE,
    SINK_SOURCE_WRAP_CRANK, WRAP_ESCROW_SEED, WRAP_FEE_VAULT_SEED, WRAP_MINT_SEED,
    WRAP_TREASURY_SEED, WRAP_VAULT_SEED,
};

// =============================================================================
// Additional PDA Seeds & Constants
// =============================================================================

pub const WRAPPED_MINT_SEED: &[u8] = WRAP_MINT_SEED;
pub const WRAP_PROTOCOL_TREASURY_SEED: &[u8] = WRAP_TREASURY_SEED;
pub const WRAP_SOL_BRIDGE_SEED: &[u8] = b"wrap-sol-bridge";
pub const WRAP_WSOL_UNWRAP_SEED: &[u8] = b"wrap-wsol-unwrap";

/// Hard anti-honeypot cap on optional unwrap fee (retained 100% in escrow).
pub const MAX_WRAP_UNWRAP_FEE_BPS: u16 = 1_000;
/// Hard anti-honeypot cap on realtime wrap/mint fee (retained 100% in escrow -> instant floor lift!).
pub const MAX_WRAP_MINT_FEE_BPS: u16 = 1_000;
/// Hard cap on stacked (`base_realtime_bps + slot_ref_ratchet_bps`) wrap/unwrap fees (`#999` v2.2).
pub const MAX_COMBINED_WRAP_FEE_BPS: u16 = 5_000;
/// `WrapVault.wrap_fee_flags` bitmasks (`#999` v2.2):
/// - Bit 0 (`0x01`): realtime wrap/mint fee enabled (`wrap_fee_bps` retained in escrow on `wrap`).
/// - Bit 1 (`0x02`): auto-step `wrap_fee_bps` in real time from `twap_ring` on `wrap` & `crank_wrap_fee_levers`.
pub const WRAP_FEE_FLAG_ENABLED: u8 = 0x01;
pub const WRAP_FEE_FLAG_AUTO_STEP: u8 = 0x02;
/// Hard anti-honeypot cap on permissionless keeper crank tip (#730).
pub const MAX_WRAP_CRANK_TIP_BPS: u16 = 250;
/// Maximum burn share of post-waterfall remainder (`<= 9000` guarantees >= 10% Auto-LP; #924 P2-5).
pub const MAX_WRAP_BURN_SHARE_BPS: u16 = 9_000;
/// Maximum combined top-of-waterfall cut (`protocol + crank_tip + creator_harvest`)
/// ensuring >= 60% of harvested fees ALWAYS flow to burn / 60-40 POL.
pub const MAX_WATERFALL_TOP_CUT_BPS: u16 = 4_000;
/// Dutch auction duration bounds (1 minute .. 7 days).
pub const MIN_AUCTION_DURATION_SECS: u64 = 60;
pub const MAX_AUCTION_DURATION_SECS: u64 = 604_800;
/// Default minimum harvested surplus before keeper crank tips pay out (#730).
pub const DEFAULT_MIN_HARVEST_THRESHOLD: u64 = 1_000;
/// Minimum Dutch auction start price restored on reset (`0.01 toroSOL`, prevents `#969` `$0.00032` collapse!).
pub const DEFAULT_AUCTION_START_PRICE_TOROSOL: u64 = 10_000_000;
/// Regulated Paxos Token-2022 stablecoins explicitly exempt from the `PermanentDelegate` ban (`#848`/`#972`).
pub const PYUSD_MINT: Address =
    anchor_lang::address!("2b1kV6DkPAnxd5ixfnxCpjxmKwqjjaYmCZfHsFu24GXo");
pub const USDG_MINT: Address =
    anchor_lang::address!("2u1tszSeqZ3qBWF3uNGPFc8TzMk2tdiwknnRMWGWjGWH");
/// SPL Token-2022 `ExtensionType::DefaultAccountState` TLV tag.
const EXT_DEFAULT_ACCOUNT_STATE: u16 = 6;
/// Micro-bounty bps paid from `fee_vault` surplus on genuine `crank_wrap_fee_levers` transitions.
pub const FEE_LEVER_CRANK_BOUNTY_BPS: u16 = 25;

/// Token-2022 exact account sizes verified against `spl-token-2022-interface 2.1.0`:
/// - `Mint + TransferFeeConfig`: 165 (base+pad) + 1 (AccountType) + 4 (TLV) + 108 = 278 bytes.
pub const T22_MINT_TRANSFER_FEE_LEN: usize = 278;
/// - `Mint + TransferFeeConfig + TransferHook`: 278 + 4 (TLV) + 64 = 346 bytes.
pub const T22_MINT_TRANSFER_FEE_HOOK_LEN: usize = 346;
/// - `Account + TransferFeeAmount`: 165 (base) + 1 (AccountType) + 4 (TLV) + 8 = 178 bytes.
pub const T22_ACCOUNT_TRANSFER_FEE_LEN: usize = 178;
/// - `Account + TransferFeeAmount + TransferHookAccount`: 178 + 4 (TLV) + 1 = 183 bytes.
pub const T22_ACCOUNT_TRANSFER_FEE_HOOK_LEN: usize = 183;

/// Custom preset sentinel (`0=Chill, 1=Balanced, 2=MostAggro, 255=Custom`).
pub const AGGRO_PRESET_CUSTOM: u8 = 255;

// =============================================================================
// On-Chain Zero-Copy Pod State (`WrapVault`)
// =============================================================================

/// Zero-copy `WrapVault` account (`1,736` bytes, 8-byte aligned, zero implicit padding).
///
/// Acts as the immutable, zero-custody PDA authority (`mint_authority`,
/// `withdraw_withheld_authority`, `transfer_fee_config_authority`, and token owner
/// of `escrow`, `fee_vault`, and `protocol_fee_treasury`).
#[account]
pub struct WrapVault {
    // 9 * 32 = 288 bytes (offset 0..288)
    pub unwrapped_mint: Address,
    pub unwrapped_token_program: Address,
    pub wrapped_mint: Address,
    pub escrow: Address,
    pub fee_vault: Address,
    pub protocol_fee_treasury: Address,
    /// Creator authority (`Address::default()` once permanently renounced!).
    pub creator: Address,
    /// Optional wrapped-token ATA for capped `creator_harvest_bps` (`<= 2000 bps`).
    pub creator_fee_account: Address,
    /// Linked `ManagedPair` PDA in `liq_manager` (`Address::default()` until paired with `toroSOL`).
    pub managed_pair: Address,

    // 16 * 8 = 128 bytes (offset 288..416)
    pub vault_id: u64,
    pub max_fee: u64,
    /// Anti-inflation first-depositor floor when `wrapped_supply == 0`.
    pub min_initial_wrap: u64,
    /// Minimum harvested surplus required before keeper crank tips pay out (#730).
    pub min_harvest_threshold: u64,
    pub total_wrapped_burned: u64,
    pub total_torosol_burned: u64,
    pub total_protocol_fees_unwrapped: u64,
    pub total_referral_wrapped: u64,
    pub total_creator_harvested: u64,
    pub total_slot_ref_fees: u64,
    pub total_unwrap_fees_retained: u64,
    pub total_keeper_tips_paid: u64,
    /// Permissionless self-calibrating Dutch auction state for arbitrary SPL/T22 protocol fees.
    pub auction_start_ts: i64,
    pub auction_duration_secs: u64,
    pub auction_start_price_torosol: u64,
    pub auction_min_torosol_bid: u64,

    // 3 lightweight 56-byte `FeeLever`s + 56-byte `SlotReferenceFeeConfig` + 1 shared 1,072-byte `TwapRingBuffer`:
    // 3 * 56 + 56 + 1072 = 1,296 bytes (offset 416..1712)
    pub transfer_fee_lever: FeeLever,
    pub unwrap_fee_lever: FeeLever,
    pub referral_fee_lever: FeeLever,
    pub slot_ref_config: SlotReferenceFeeConfig,
    pub twap_ring: TwapRingBuffer,

    // 4 * 2 = 8 bytes (offset 1712..1720)
    pub protocol_fee_bps: u16,
    pub crank_tip_bps: u16,
    pub creator_harvest_bps: u16,
    pub burn_share_bps: u16,

    // 8 * 1 = 8 bytes (offset 1720..1728)
    pub aggro_preset: u8,
    pub enable_transfer_hook: u8,
    pub unwrapped_decimals: u8,
    pub bump: u8,
    pub wrapped_mint_bump: u8,
    pub escrow_bump: u8,
    pub fee_vault_bump: u8,
    pub treasury_bump: u8,

    // 8 bytes (offset 1728..1736) — Recursive PR #694 Shield Stacking (`#781`)
    // + Realtime Dynamic Wrap/Mint Fee (`#999` / `#1002` v2.2), ZERO padding, 1,736 B FROZEN!
    /// `1` = base/LST wrap, `2+` = recursive wrap-of-a-wrap (`parent.wrap_depth + 1`).
    pub wrap_depth: u8,
    /// Bit 0 (`0x01`): realtime wrap fee enabled; Bit 1 (`0x02`): auto-step from `twap_ring`.
    /// (Placed at odd offset 1729 so the 3 `u16`s align cleanly at 1730/1732/1734 with 0 padding!)
    pub wrap_fee_flags: u8,
    /// Current realtime wrap/mint fee in bps (`<= MAX_WRAP_MINT_FEE_BPS`), retained 100% in escrow!
    pub wrap_fee_bps: u16,
    /// Minimum realtime wrap/mint fee bound (bps).
    pub wrap_fee_min_bps: u16,
    /// Maximum realtime wrap/mint fee bound (bps, `<= MAX_WRAP_MINT_FEE_BPS`).
    pub wrap_fee_max_bps: u16,
}

// Compile-time mainnet account-layout freeze guards (`#930` / `#1002`: ZERO byte drift!).
const _: () = assert!(core::mem::size_of::<WrapVault>() == 1_736);
const _: () = assert!(core::mem::align_of::<WrapVault>() == 8);
const _: () = assert!(core::mem::offset_of!(WrapVault, wrap_depth) == 1_728);
const _: () = assert!(core::mem::offset_of!(WrapVault, wrap_fee_flags) == 1_729);
const _: () = assert!(core::mem::offset_of!(WrapVault, wrap_fee_bps) == 1_730);
const _: () = assert!(core::mem::offset_of!(WrapVault, wrap_fee_min_bps) == 1_732);
const _: () = assert!(core::mem::offset_of!(WrapVault, wrap_fee_max_bps) == 1_734);

// =============================================================================
// Instruction Parameter Structs (Anchor v2 borsh/wincode compatible)
// =============================================================================

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, Debug)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct CreateWrappedMintParams {
    /// `0 = Chill`, `1 = Balanced`, `2 = MostAggro`, `255 = Custom`.
    pub aggro_preset: u8,
    /// `0 = CreatorSet`, `1 = AutoTwap`, `2 = Hybrid`.
    pub fee_lever_mode: u8,
    /// Custom transfer fee bps (used when `aggro_preset == 255`; otherwise preset default).
    pub transfer_fee_bps: u16,
    /// Custom min transfer fee bps (when `aggro_preset == 255`).
    pub min_transfer_fee_bps: u16,
    /// Custom max transfer fee bps (when `aggro_preset == 255`; hard cap `<= 1000 bps`).
    pub max_transfer_fee_bps: u16,
    /// Token-2022 `TransferFeeConfig.maximum_fee` (`0` -> `u64::MAX`).
    pub max_fee: u64,
    /// Optional unwrap fee bps retained in escrow to lift floor (`<= 1000 bps`; 0 = pure PR #694).
    pub unwrap_fee_bps: u16,
    /// Bounded wrap referral bps paid to referrer out of PR #694 shares (`<= 100 bps`; #709).
    pub wrap_referral_bps: u16,
    /// Optional capped creator harvest share (`<= 2000 bps`; 0 = none; renounceable; #709).
    pub creator_harvest_bps: u16,
    /// Protocol fee share (`>= ProtocolConfig.protocol_fee_bps`, `<= 5000 bps`).
    pub protocol_fee_bps: u16,
    /// Permissionless keeper crank tip (`<= 250 bps`; #730).
    pub crank_tip_bps: u16,
    /// Burn share of post-waterfall remainder in 60/40 mode (`>= 5000`, `<= 10000`; 0 -> 6000).
    pub burn_share_bps: u16,
    /// Minimum harvested surplus before keeper tips pay out (`0` -> `1_000`).
    pub min_harvest_threshold: u64,
    /// Dutch auction decay duration in seconds (`[60, 604_800]`; `0` -> `86_400`).
    pub auction_duration_secs: u64,
    /// Initial Dutch auction starting bid in `toroSOL` raw units (`0` -> `10_000_000`).
    pub auction_start_price_torosol: u64,
    /// Dutch auction floor bid in `toroSOL` raw units (`0` -> `1_000`).
    pub auction_min_torosol_bid: u64,
    /// Optional `toroSOL` launch fee burned atomically into `burnt-toroSOL` sink on creation.
    pub launch_fee_torosol: u64,
    /// `0` = DEX-safe `{TransferFeeConfig}` ONLY (Orca + Raydium + Meteora + Jupiter);
    /// `1` = also attach `TransferHook` (`crate::ID`) for `TokenBadge` + Jupiter Ultra / OKX (`#720`).
    pub enable_transfer_hook: u8,
    /// `0` = PR #1508 `SlotReferenceFee` disabled; `1` = enabled with preset ratchet!
    pub enable_slot_ref_fee: u8,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, Debug)]
#[cfg_attr(feature = "idl-build", derive(anchor_lang::IdlType))]
pub struct CreatorSetWrapLeversParams {
    /// `u16::MAX` = unchanged; otherwise new T22 transfer fee bps within `[min, max]`.
    pub transfer_fee_bps: u16,
    /// `u16::MAX` = unchanged; otherwise new unwrap fee bps within `[min, max]`.
    pub unwrap_fee_bps: u16,
    /// `u16::MAX` = unchanged; otherwise new wrap referral bps within `[min, max]`.
    pub referral_fee_bps: u16,
    /// `u16::MAX` = unchanged; otherwise strictly non-increasing `creator_harvest_bps <= current`.
    pub creator_harvest_bps: u16,
}

// =============================================================================
// Events (Emitted via BOTH `emit!` AND truncation-proof self-CPI `emit_cpi!`)
// Discriminator = `sha256("event:<StructName>")[..8]`
// =============================================================================

#[event]
#[derive(Clone, Copy)]
pub struct WrappedMintCreated {
    pub wrap_vault: anchor_lang::prelude::Address,
    pub unwrapped_mint: anchor_lang::prelude::Address,
    pub wrapped_mint: anchor_lang::prelude::Address,
    pub escrow: anchor_lang::prelude::Address,
    pub creator: anchor_lang::prelude::Address,
    pub vault_id: u64,
    pub transfer_fee_bps: u16,
    pub unwrap_fee_bps: u16,
    pub wrap_referral_bps: u16,
    pub protocol_fee_bps: u16,
    pub creator_harvest_bps: u16,
    pub aggro_preset: u8,
    pub fee_lever_mode: u8,
    pub enable_transfer_hook: u8,
    pub launch_torosol_burned: u64,
    /// Recursive PR #694 Shield Stacking depth (`1` = base/LST wrap, `2+` = wrap-of-a-wrap, `#781`).
    pub wrap_depth: u8,
}

#[event]
#[derive(Clone, Copy)]
pub struct TokensWrapped {
    pub wrap_vault: anchor_lang::prelude::Address,
    pub wrapped_mint: anchor_lang::prelude::Address,
    pub user: anchor_lang::prelude::Address,
    pub referrer: anchor_lang::prelude::Address,
    pub actual_in: u64,
    pub user_wrapped_out: u64,
    pub referrer_wrapped_out: u64,
    pub slot_ref_fee_taken: u64,
    pub escrow_after: u64,
    pub supply_after: u64,
}

#[event]
#[derive(Clone, Copy)]
pub struct TokensUnwrapped {
    pub wrap_vault: anchor_lang::prelude::Address,
    pub wrapped_mint: anchor_lang::prelude::Address,
    pub user: anchor_lang::prelude::Address,
    pub wrapped_burned: u64,
    pub gross_unwrapped: u64,
    pub actual_unwrapped_out: u64,
    pub retained_fee_unwrapped: u64,
    pub slot_ref_fee_bps: u16,
    pub escrow_after: u64,
    pub supply_after: u64,
}

#[event]
#[derive(Clone, Copy)]
pub struct WrappedFeesHarvestedAndBurned {
    pub wrap_vault: anchor_lang::prelude::Address,
    pub wrapped_mint: anchor_lang::prelude::Address,
    pub cranker: anchor_lang::prelude::Address,
    pub harvested_wrapped: u64,
    pub burned_wrapped: u64,
    pub protocol_unwrapped: u64,
    pub torosol_burned: u64,
    pub crank_tip_wrapped: u64,
    pub creator_wrapped: u64,
    pub escrow_after: u64,
    pub supply_after: u64,
}

#[event]
#[derive(Clone, Copy)]
pub struct WsolProtocolFeesFlushed {
    pub wrap_vault: anchor_lang::prelude::Address,
    pub cranker: anchor_lang::prelude::Address,
    pub wsol_flushed: u64,
    pub torosol_burned: u64,
    pub total_torosol_burned: u64,
}

#[event]
#[derive(Clone, Copy)]
pub struct ProtocolFeesAuctionedToToroSolBurn {
    pub wrap_vault: anchor_lang::prelude::Address,
    pub unwrapped_mint: anchor_lang::prelude::Address,
    pub buyer: anchor_lang::prelude::Address,
    pub torosol_burned: u64,
    pub tokens_claimed: u64,
    pub next_start_price_torosol: u64,
    pub total_torosol_burned: u64,
}

#[event]
#[derive(Clone, Copy)]
pub struct WrapFeeLeversUpdated {
    pub wrap_vault: anchor_lang::prelude::Address,
    pub wrapped_mint: anchor_lang::prelude::Address,
    pub actor: anchor_lang::prelude::Address,
    pub transfer_fee_bps: u16,
    pub unwrap_fee_bps: u16,
    pub referral_fee_bps: u16,
    pub creator_harvest_bps: u16,
    pub twap_vol_bps: u16,
    pub keeper_bounty_paid: u64,
    pub is_creator_override: u8,
}

#[event]
#[derive(Clone, Copy)]
pub struct WrapCreatorRenounced {
    pub wrap_vault: anchor_lang::prelude::Address,
    pub previous_creator: anchor_lang::prelude::Address,
    pub zeroed_creator_harvest: u8,
}

// =============================================================================
// Pure `#![no_std]` PR #694 Rate Math, Preset Builders & Auction Pricing
// =============================================================================

/// Anti-inflation minimum initial wrap scaled cleanly by decimals:
/// `10^min(decimals, 3)` (`1_000` for 3+ decimals, `100` for 2, `10` for 1, `1` for 0).
#[inline]
pub const fn default_min_initial_wrap(decimals: u8) -> u64 {
    match decimals {
        0 => 1,
        1 => 10,
        2 => 100,
        _ => 1_000,
    }
}

/// Exact PR #694 wrap quote (`unwrapped -> wrapped`):
/// - When `wrapped_supply == 0`: enforces `actual_in >= min_initial_wrap` and returns `actual_in` (1:1).
/// - When `wrapped_supply > 0`: requires `escrow_before > 0` and returns
///   `floor(actual_in * wrapped_supply / escrow_before)`, rejecting `0` output!
#[inline]
pub fn quote_wrap_exact(
    actual_in: u64,
    escrow_before: u64,
    wrapped_supply: u64,
    min_initial_wrap: u64,
) -> Result<u64> {
    require!(actual_in > 0, ToroError::ZeroAmount);
    if wrapped_supply == 0 {
        require!(actual_in >= min_initial_wrap, ToroError::InitialWrapTooSmall);
        return Ok(actual_in);
    }
    require!(escrow_before > 0, ToroError::MathOverflow);
    convert_floor_nonzero(actual_in, u128::from(wrapped_supply), u128::from(escrow_before))
        .map_err(|_| ToroError::ZeroOutput.into())
}

/// Exact PR #694 unwrap quote (`wrapped -> unwrapped`) with optional `unwrap_fee_bps`
/// retained in `escrow` to strictly raise remaining holders' floor.
///
/// Returns `(net_unwrapped_out, retained_fee_unwrapped)`:
/// - When `unwrap_fee_bps == 0` OR on final 100% exit (`amount == wrapped_supply`),
///   `retained_fee_unwrapped == 0` and `net_unwrapped_out == floor(amount * escrow / wrapped_supply)`.
#[inline]
pub fn quote_unwrap_exact(
    amount: u64,
    escrow: u64,
    wrapped_supply: u64,
    unwrap_fee_bps: u16,
) -> Result<(u64, u64)> {
    require!(amount > 0, ToroError::ZeroAmount);
    require!(
        wrapped_supply > 0 && amount <= wrapped_supply && escrow > 0,
        ToroError::MathOverflow
    );
    require!(unwrap_fee_bps <= MAX_WRAP_UNWRAP_FEE_BPS, ToroError::InvalidBps);

    let gross = convert_floor_nonzero(amount, u128::from(escrow), u128::from(wrapped_supply))
        .map_err(|_| ToroError::ZeroOutput)?;

    if unwrap_fee_bps == 0 || amount == wrapped_supply {
        return Ok((gross, 0));
    }
    let retained_fee = bps_mul_ceil(gross, unwrap_fee_bps).map_err(|_| ToroError::MathOverflow)?;
    let net = gross
        .checked_sub(retained_fee)
        .ok_or(ToroError::MathOverflow)?;
    require!(net > 0, ToroError::ZeroOutput);
    Ok((net, retained_fee))
}

/// Computes `Q64` backing floor NAV (`escrow * 2^64 / wrapped_supply`) for
/// `toro-liq-manager` floor-anchored range recentering and TWAP observation feeds.
#[inline]
pub fn floor_nav_x64(escrow: u64, wrapped_supply: u64) -> Result<u128> {
    calc_nav_x64(escrow, wrapped_supply).map_err(|_| ToroError::MathOverflow.into())
}

/// Verifies the strict PR #694 monotonic floor invariant using exact `u128` cross-multiplication:
/// `escrow_after / supply_after >= escrow_before / supply_before`
/// `<=> escrow_after * supply_before >= escrow_before * supply_after`.
#[inline]
pub fn assert_floor_monotonic(
    escrow_before: u64,
    supply_before: u64,
    escrow_after: u64,
    supply_after: u64,
) -> Result<()> {
    if supply_before == 0 || supply_after == 0 {
        return Ok(());
    }
    let lhs = u128::from(escrow_after)
        .checked_mul(u128::from(supply_before))
        .ok_or(ToroError::MathOverflow)?;
    let rhs = u128::from(escrow_before)
        .checked_mul(u128::from(supply_after))
        .ok_or(ToroError::MathOverflow)?;
    require!(lhs >= rhs, ToroError::CustodyViolation);
    Ok(())
}

/// Computes the current decaying Dutch auction bid in `toroSOL` raw units.
/// Rounds UP on the decaying component so protocol sink revenue is never rounded away.
#[inline]
pub fn current_auction_price_torosol(
    start_price: u64,
    min_bid: u64,
    start_ts: i64,
    duration_secs: u64,
    now_ts: i64,
) -> Result<u64> {
    require!(min_bid > 0 && duration_secs > 0, ToroError::MathOverflow);
    if start_price <= min_bid {
        return Ok(min_bid);
    }
    let elapsed_i64 = now_ts.saturating_sub(start_ts);
    if elapsed_i64 <= 0 {
        return Ok(start_price);
    }
    let elapsed = elapsed_i64 as u64;
    if elapsed >= duration_secs {
        return Ok(min_bid);
    }
    let remaining = duration_secs - elapsed;
    let spread = start_price - min_bid;
    let decay_part = mul_div_ceil(spread, u128::from(remaining), u128::from(duration_secs))
        .map_err(|_| ToroError::MathOverflow)?;
    min_bid
        .checked_add(decay_part)
        .ok_or_else(|| ToroError::MathOverflow.into())
}

/// Builds the wrapped Token-2022 `TransferFeeConfig` `FeeLever` from a 3-tier
/// `AggroPreset` (`#722`) or custom creator bounds.
pub fn build_transfer_fee_lever(
    params: &CreateWrappedMintParams,
    mode: FeeLeverMode,
    creator: [u8; 32],
) -> Result<(FeeLever, AggroPreset)> {
    if params.aggro_preset == AGGRO_PRESET_CUSTOM {
        let max_bps = if params.max_transfer_fee_bps == 0 {
            params.transfer_fee_bps
        } else {
            params.max_transfer_fee_bps
        };
        let min_bps = params.min_transfer_fee_bps;
        require!(
            max_bps <= MAX_T22_TRANSFER_FEE_BPS
                && min_bps <= params.transfer_fee_bps
                && params.transfer_fee_bps <= max_bps,
            ToroError::InvalidBps
        );
        let lever = FeeLever::new_checked(
            FeeLeverConfig {
                mode,
                preset: AggroPreset::Balanced,
                creator,
                initial_bps: params.transfer_fee_bps,
                min_bps,
                max_bps,
                base_bps: min_bps,
                max_step_bps: 50,
                target_vol_bps: 300,
                flash_detonate_bps: 800,
            },
            MAX_T22_TRANSFER_FEE_BPS,
        )
        .map_err(map_lever_err)?;
        Ok((lever, AggroPreset::Balanced))
    } else {
        let preset = parse_preset(params.aggro_preset)?;
        Ok((FeeLever::from_preset_t22(preset, mode, creator), preset))
    }
}

/// Steps `WrapVault.wrap_fee_bps` **in real time** from the lag-integrated `TwapSnapshot`
/// (`#999` v2.2), bounding transitions strictly within `[wrap_fee_min_bps, wrap_fee_max_bps]`:
/// - Calm / deadzone (`twap_vol_bps == 0`): steps down toward `wrap_fee_min_bps`.
/// - Volatile (`0 < twap_vol_bps < flash_detonate_bps`): ramps linearly toward `wrap_fee_max_bps`.
/// - Flash spike (`twap_vol_bps >= flash_detonate_bps`): immediately surges to `wrap_fee_max_bps`.
/// Returns `true` iff `wrap_fee_bps` changed.
#[inline(never)]
pub fn step_realtime_wrap_fee(vault: &mut WrapVault, snap: &TwapSnapshot) -> bool {
    if !snap.observed
        || (vault.wrap_fee_flags & WRAP_FEE_FLAG_ENABLED) == 0
        || (vault.wrap_fee_flags & WRAP_FEE_FLAG_AUTO_STEP) == 0
    {
        return false;
    }
    let min_bps = vault.wrap_fee_min_bps.min(MAX_WRAP_MINT_FEE_BPS);
    let max_bps = vault.wrap_fee_max_bps.min(MAX_WRAP_MINT_FEE_BPS).max(min_bps);
    let prev_bps = vault.wrap_fee_bps;
    let next_bps = step_realtime_fee_bps(
        prev_bps.clamp(min_bps, max_bps),
        min_bps,
        max_bps,
        vault.unwrap_fee_lever.max_step_bps.max(10),
        vault.unwrap_fee_lever.target_vol_bps,
        vault.unwrap_fee_lever.flash_detonate_bps,
        snap.twap_vol_bps,
        false,
    );
    vault.wrap_fee_bps = next_bps;
    next_bps != prev_bps
}

/// Calibrates a Dutch auction start price (`toroSOL` atoms) directly from the vault's
/// live `TwapRingBuffer` (`#1010` v2.2):
/// 1. Indexes `base_start` by the vault's lag-integrated TWAP NAV appreciation (`max(twap_price_x64, Q64) / Q64`).
/// 2. Adds a TWAP volatility surge buffer (`(10_000 + twap_vol_bps) / 10_000`) so volatile
///    regimes never underprice protocol-fee batches while calm regimes settle to NAV-indexed baseline.
#[inline]
pub fn calibrate_auction_start_from_twap(
    base_start: u64,
    ring: &TwapRingBuffer,
    now_ts: i64,
) -> u64 {
    let twap_price_x64 = ring.current_twap_price_x64(now_ts).max(Q64);
    let nav_indexed = mul_div_ceil(base_start, twap_price_x64, Q64).unwrap_or(u64::MAX);
    let twap_vol_bps = ring.current_twap_vol_bps(now_ts);
    if twap_vol_bps > 0 {
        mul_div_ceil(nav_indexed, 10_000u128 + u128::from(twap_vol_bps), 10_000)
            .unwrap_or(u64::MAX)
    } else {
        nav_indexed
    }
}

/// Resets `auction_start_ts` AND floors/scales `auction_start_price_torosol` from `twap_ring`
/// (`#969` #3 / `#972` / `#1010`) so a quiet-day `min_bid` drain can NEVER leave the auction
/// permanently ratcheted down to `2 * min_bid` (`$0.00032`) when real protocol fees arrive!
#[inline(never)]
fn reset_auction_clock_and_price(
    vault: &mut WrapVault,
    treasury_before: u64,
    added: u64,
    now_ts: i64,
) {
    let twap_floor = calibrate_auction_start_from_twap(
        DEFAULT_AUCTION_START_PRICE_TOROSOL,
        &vault.twap_ring,
        now_ts,
    );
    let floor_start = twap_floor.max(vault.auction_min_torosol_bid.saturating_mul(2));
    let cur = vault.auction_start_price_torosol;
    let scaled = if treasury_before > 0 {
        let treasury_after = treasury_before.saturating_add(added);
        mul_div_ceil(cur, u128::from(treasury_after), u128::from(treasury_before))
            .unwrap_or(u64::MAX)
    } else {
        cur
    };
    vault.auction_start_price_torosol = cur.max(scaled).max(floor_start);
    vault.auction_start_ts = now_ts;
}

/// Calculates the exact byte size required to initialize a token account for ANY
/// SPL Token (`Tokenkeg`) OR Token-2022 mint while blocking hostile underlying T22 extensions
/// (`#972` / `#969` #6):
/// - Rejects `NonTransferable`, `DefaultAccountState = Frozen`, external `TransferHook != crate::ID`,
///   and `PermanentDelegate` (exempting verified Paxos regulated stables `PYUSD` & `USDG`).
pub fn required_token_account_space(mint_view: &AccountView, token_program: &Address) -> Result<usize> {
    if wrap_addr_eq(token_program, &TOKEN_PROGRAM_ID) {
        return Ok(toro_common::TOKEN_ACCOUNT_BASE_LEN);
    }
    require!(
        wrap_addr_eq(token_program, &TOKEN_2022_PROGRAM_ID),
        ToroError::InvalidTokenProgram
    );
    let data = mint_view.try_borrow()?;
    let (flags, _) = inspect_t22_mint_extensions(&data).map_err(|_| ToroError::InvalidExtension)?;
    require!(!flags.has_non_transferable, ToroError::InvalidExtension);

    // Reject external TransferHook != crate::ID (prevents hostile hook CU drain / unwrap brick!).
    if let Some(hook_prog) = flags.transfer_hook_program {
        require!(
            wrap_addr_eq(&hook_prog, &crate::ID),
            ToroError::InvalidExtension
        );
    }

    // Reject PermanentDelegate escrow-drain risk (exempting verified Paxos stables PYUSD & USDG).
    if flags.has_permanent_delegate {
        let mint_addr = mint_view.address();
        require!(
            wrap_addr_eq(mint_addr, &PYUSD_MINT)
                || wrap_addr_eq(mint_addr, &USDG_MINT),
            ToroError::InvalidExtension
        );
    }

    // Reject DefaultAccountState == Frozen (AccountState::Frozen = 2) on underlying mints!
    if data.len() > toro_common::T22_TLV_START {
        let mut o = toro_common::T22_TLV_START;
        while o + 4 <= data.len() {
            let ext_type = u16::from_le_bytes([data[o], data[o + 1]]);
            let ext_len = u16::from_le_bytes([data[o + 2], data[o + 3]]) as usize;
            if ext_type == 0 || o + 4 + ext_len > data.len() {
                break;
            }
            if ext_type == EXT_DEFAULT_ACCOUNT_STATE && ext_len >= 1 && data[o + 4] == 2 {
                return Err(ToroError::InvalidExtension.into());
            }
            o += 4 + ext_len;
        }
    }

    let mut ext_bytes = 0usize;
    if flags.has_transfer_fee {
        ext_bytes += 4 + 8; // ExtensionType::TransferFeeAmount
    }
    if flags.has_transfer_hook {
        ext_bytes += 4 + 1; // ExtensionType::TransferHookAccount
    }
    if flags.has_pausable {
        ext_bytes += 4; // ExtensionType::PausableAccount
    }
    if ext_bytes == 0 {
        Ok(toro_common::TOKEN_ACCOUNT_BASE_LEN)
    } else {
        Ok(toro_common::T22_TLV_START + ext_bytes)
    }
}

// =============================================================================
// Zero-Copy Account Readers & Borrow-Safe Anchor v2 CPI Helpers
// =============================================================================

#[inline(never)]
fn read_parsed_mint(view: &AccountView, expected_program: &Address) -> Result<ParsedMint> {
    require!(view.owned_by(expected_program), ToroError::InvalidMint);
    let data = view.try_borrow()?;
    ParsedMint::parse(&data).map_err(|_| ToroError::InvalidMint.into())
}

#[inline(never)]
fn read_parsed_token_account(
    view: &AccountView,
    expected_program: &Address,
    expected_mint: &Address,
) -> Result<ParsedTokenAccount> {
    require!(
        view.owned_by(expected_program),
        ToroError::InvalidTokenAccount
    );
    let data = view.try_borrow()?;
    let acc = ParsedTokenAccount::parse(&data).map_err(|_| ToroError::InvalidTokenAccount)?;
    require!(
        wrap_addr_eq(&acc.mint, expected_mint),
        ToroError::InvalidTokenAccount
    );
    Ok(acc)
}

#[inline(never)]
fn cpi_t22_initialize_transfer_hook<'a>(
    mint: CpiHandle<'a>,
    authority: &Address,
    hook_program: &Address,
) -> Result<()> {
    // ExtensionDiscriminator::TransferHook = 36, Initialize = 0, authority(32), program_id(32)
    let mut data = [0u8; 66];
    data[0] = 36;
    data[1] = 0;
    data[2..34].copy_from_slice(authority.as_ref());
    data[34..66].copy_from_slice(hook_program.as_ref());
    let metas = [InstructionAccount::writable(mint.address())];
    let handles = [mint];
    unchecked_invoke_signed_fixed(&TOKEN_2022_PROGRAM_ID, &data, &metas, &handles, &[])?;
    Ok(())
}

#[inline(never)]
fn cpi_transfer_checked<'a>(
    token_program: &'a Address,
    source: CpiHandle<'a>,
    mint: CpiHandle<'a>,
    destination: CpiHandle<'a>,
    authority: CpiHandle<'a>,
    amount: u64,
    decimals: u8,
    signer_seeds: &'a [&'a [&'a [u8]]],
) -> Result<()> {
    let mut data = [0u8; 10];
    data[0] = 12; // SPL Token / Token-2022 TransferChecked
    data[1..9].copy_from_slice(&amount.to_le_bytes());
    data[9] = decimals;
    let metas = [
        InstructionAccount::writable(source.address()),
        InstructionAccount::readonly(mint.address()),
        InstructionAccount::writable(destination.address()),
        InstructionAccount::readonly_signer(authority.address()),
    ];
    let handles = [source, mint, destination, authority];
    unchecked_invoke_signed_fixed(token_program, &data, &metas, &handles, signer_seeds)?;
    Ok(())
}

#[inline(never)]
fn cpi_mint_to<'a>(
    token_program: &'a Address,
    mint: CpiHandle<'a>,
    destination: CpiHandle<'a>,
    authority: CpiHandle<'a>,
    amount: u64,
    signer_seeds: &'a [&'a [&'a [u8]]],
) -> Result<()> {
    let mut data = [0u8; 9];
    data[0] = 7; // SPL Token / Token-2022 MintTo
    data[1..9].copy_from_slice(&amount.to_le_bytes());
    let metas = [
        InstructionAccount::writable(mint.address()),
        InstructionAccount::writable(destination.address()),
        InstructionAccount::readonly_signer(authority.address()),
    ];
    let handles = [mint, destination, authority];
    unchecked_invoke_signed_fixed(token_program, &data, &metas, &handles, signer_seeds)?;
    Ok(())
}

#[inline(never)]
fn cpi_burn<'a>(
    token_program: &'a Address,
    account: CpiHandle<'a>,
    mint: CpiHandle<'a>,
    authority: CpiHandle<'a>,
    amount: u64,
    signer_seeds: &'a [&'a [&'a [u8]]],
) -> Result<()> {
    let mut data = [0u8; 9];
    data[0] = 8; // SPL Token / Token-2022 Burn
    data[1..9].copy_from_slice(&amount.to_le_bytes());
    let metas = [
        InstructionAccount::writable(account.address()),
        InstructionAccount::writable(mint.address()),
        InstructionAccount::readonly_signer(authority.address()),
    ];
    let handles = [account, mint, authority];
    unchecked_invoke_signed_fixed(token_program, &data, &metas, &handles, signer_seeds)?;
    Ok(())
}

#[inline(never)]
fn cpi_close_account<'a>(
    token_program: &'a Address,
    account: CpiHandle<'a>,
    destination: CpiHandle<'a>,
    authority: CpiHandle<'a>,
    signer_seeds: &'a [&'a [&'a [u8]]],
) -> Result<()> {
    let data = [9u8]; // SPL Token / Token-2022 CloseAccount
    let metas = [
        InstructionAccount::writable(account.address()),
        InstructionAccount::writable(destination.address()),
        InstructionAccount::readonly_signer(authority.address()),
    ];
    let handles = [account, destination, authority];
    unchecked_invoke_signed_fixed(token_program, &data, &metas, &handles, signer_seeds)?;
    Ok(())
}

#[inline(never)]
fn cpi_t22_withdraw_withheld_from_mint<'a>(
    mint: CpiHandle<'a>,
    destination: CpiHandle<'a>,
    authority: CpiHandle<'a>,
    signer_seeds: &'a [&'a [&'a [u8]]],
) -> Result<()> {
    let data = [26u8, 2u8]; // TransferFee(26) :: WithdrawWithheldTokensFromMint(2)
    let metas = [
        InstructionAccount::writable(mint.address()),
        InstructionAccount::writable(destination.address()),
        InstructionAccount::readonly_signer(authority.address()),
    ];
    let handles = [mint, destination, authority];
    unchecked_invoke_signed_fixed(
        &TOKEN_2022_PROGRAM_ID,
        &data,
        &metas,
        &handles,
        signer_seeds,
    )?;
    Ok(())
}

#[inline(never)]
fn cpi_t22_set_transfer_fee<'a>(
    mint: CpiHandle<'a>,
    authority: CpiHandle<'a>,
    transfer_fee_bps: u16,
    max_fee: u64,
    signer_seeds: &'a [&'a [&'a [u8]]],
) -> Result<()> {
    let mut data = [0u8; 12];
    data[0] = 26;
    data[1] = 5;
    data[2..4].copy_from_slice(&transfer_fee_bps.to_le_bytes());
    data[4..12].copy_from_slice(&max_fee.to_le_bytes());
    let metas = [
        InstructionAccount::writable(mint.address()),
        InstructionAccount::readonly_signer(authority.address()),
    ];
    let handles = [mint, authority];
    unchecked_invoke_signed_fixed(
        &TOKEN_2022_PROGRAM_ID,
        &data,
        &metas,
        &handles,
        signer_seeds,
    )?;
    Ok(())
}

#[inline(never)]
fn cpi_system_transfer<'a>(
    from: CpiHandle<'a>,
    to: CpiHandle<'a>,
    lamports: u64,
    signer_seeds: &'a [&'a [&'a [u8]]],
) -> Result<()> {
    let mut data = [0u8; 12];
    data[0..4].copy_from_slice(&2u32.to_le_bytes()); // SystemInstruction::Transfer
    data[4..12].copy_from_slice(&lamports.to_le_bytes());
    let metas = [
        InstructionAccount::writable_signer(from.address()),
        InstructionAccount::writable(to.address()),
    ];
    let handles = [from, to];
    unchecked_invoke_signed_fixed(&SYSTEM_PROGRAM_ID, &data, &metas, &handles, signer_seeds)?;
    Ok(())
}

/// Borrow-safe Anchor v2 StakePool `DepositSolWithSlippage` (tag 25) CPI
/// used by `flush_wsol_protocol_fees` to convert protocol SOL -> `toroSOL` -> burn!
#[allow(clippy::too_many_arguments)]
fn cpi_stake_pool_deposit_sol_with_slippage<'a>(
    stake_pool_program: &'a Address,
    stake_pool: CpiHandle<'a>,
    withdraw_authority: CpiHandle<'a>,
    reserve_stake: CpiHandle<'a>,
    funding_account: CpiHandle<'a>,
    dest_pool_ata: CpiHandle<'a>,
    manager_fee_ata: CpiHandle<'a>,
    referrer_ata: CpiHandle<'a>,
    pool_mint: CpiHandle<'a>,
    system_program: CpiHandle<'a>,
    token_program: CpiHandle<'a>,
    lamports: u64,
    min_pool_tokens_out: u64,
    signer_seeds: &'a [&'a [&'a [u8]]],
) -> Result<()> {
    let data = encode_deposit_sol_with_slippage(lamports, min_pool_tokens_out);
    let metas = [
        InstructionAccount::writable(stake_pool.address()),
        InstructionAccount::readonly(withdraw_authority.address()),
        InstructionAccount::writable(reserve_stake.address()),
        InstructionAccount::writable_signer(funding_account.address()),
        InstructionAccount::writable(dest_pool_ata.address()),
        InstructionAccount::writable(manager_fee_ata.address()),
        InstructionAccount::writable(referrer_ata.address()),
        InstructionAccount::writable(pool_mint.address()),
        InstructionAccount::readonly(system_program.address()),
        InstructionAccount::readonly(token_program.address()),
    ];
    let handles = [
        stake_pool,
        withdraw_authority,
        reserve_stake,
        funding_account,
        dest_pool_ata,
        manager_fee_ata,
        referrer_ata,
        pool_mint,
        system_program,
        token_program,
    ];
    unchecked_invoke_signed_fixed(stake_pool_program, &data, &metas, &handles, signer_seeds)?;
    Ok(())
}

// =============================================================================
// Zero-CPI Internal Composition Hooks (`router.rs` & `liq_manager.rs`)
// =============================================================================

/// Result returned by [`wrap_internal`] for callers (`wrap` ix & `router.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WrapOutcome {
    pub actual_in: u64,
    pub user_wrapped_out: u64,
    pub referrer_wrapped_out: u64,
    pub slot_ref_fee_taken: u64,
    pub slot_ref_torosol_burned: u64,
    pub escrow_after: u64,
    pub supply_after: u64,
}

/// Result returned by [`unwrap_internal`] for callers (`unwrap` ix & `router.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnwrapOutcome {
    pub gross_unwrapped: u64,
    pub actual_unwrapped_out: u64,
    pub retained_fee_unwrapped: u64,
    pub slot_ref_fee_bps: u16,
    pub escrow_after: u64,
    pub supply_after: u64,
}

/// Direct zero-CPI wrap implementation shared by `#[discrim = 11] wrap` and
/// `router.rs` (`wrap_route`, `wsol_to_wrapped_lst`).
///
/// Enforces:
/// - Exact post-transfer `escrow_after - escrow_before` delta (T22 underlying fee safe!)
/// - Native PR #1508 `SlotReferenceFee` ratchet (when `actor_ref` provided & enabled)
/// - Exact PR #694 rate math (`1:1` on empty with `>= min_initial_wrap`; else `floor(net_in * S / E)`)
/// - Bounded `wrap_referral_bps` taken OUT OF `total_wrapped_out` (NEVER dilutes backing floor!)
/// - Strict monotonic floor assertion (`escrow_after * supply_before >= escrow_before * supply_after`)
#[allow(clippy::too_many_arguments)]
pub fn wrap_internal<'a>(
    wrap_vault: &mut Account<WrapVault>,
    protocol_config: Option<&mut ProtocolConfig>,
    user_authority: AccountView,
    mut user_unwrapped_ata: AccountView,
    mut user_wrapped_ata: AccountView,
    mut referrer_wrapped_ata: Option<AccountView>,
    mut unwrapped_mint: AccountView,
    mut wrapped_mint: AccountView,
    mut escrow: AccountView,
    mut protocol_fee_treasury: Option<AccountView>,
    unwrapped_token_program: &'a Address,
    actor_ref: Option<&mut ActorRefState>,
    amount: u64,
    min_wrapped_out: u64,
    now_ts: i64,
    now_slot: u64,
) -> Result<WrapOutcome> {
    require!(amount > 0, ToroError::ZeroAmount);
    let unwrapped_mint_key = wrap_vault.unwrapped_mint;
    let wrapped_mint_key = wrap_vault.wrapped_mint;
    let escrow_key = wrap_vault.escrow;
    let fee_vault_key = wrap_vault.fee_vault;
    let treasury_key = wrap_vault.protocol_fee_treasury;
    let unwrapped_tp_expected = wrap_vault.unwrapped_token_program;
    let unwrapped_decimals = wrap_vault.unwrapped_decimals;
    let vault_id_le = wrap_vault.vault_id.to_le_bytes();
    let bump_slice = [wrap_vault.bump];
    let min_initial_wrap = wrap_vault.min_initial_wrap;
    // Dynamically read live `ProtocolConfig.protocol_fee_bps` whenever provided (`#1010` v2.2)
    // so vaults never stay frozen at creation-time protocol fee rates!
    let protocol_fee_bps = protocol_config
        .as_ref()
        .map(|cfg| cfg.protocol_fee_bps.min(MAX_PROTOCOL_FEE_BPS))
        .unwrap_or(wrap_vault.protocol_fee_bps);
    let referral_bps = core::cmp::min(wrap_vault.referral_fee_lever.current_bps, MAX_WRAP_REFERRAL_BPS);

    require!(
        wrap_addr_eq(unwrapped_mint.address(), &unwrapped_mint_key),
        ToroError::InvalidMint
    );
    require!(
        wrap_addr_eq(wrapped_mint.address(), &wrapped_mint_key),
        ToroError::InvalidMint
    );
    require!(
        wrap_addr_eq(escrow.address(), &escrow_key),
        ToroError::InvalidTokenAccount
    );
    require!(
        wrap_addr_eq(unwrapped_token_program, &unwrapped_tp_expected),
        ToroError::InvalidTokenProgram
    );
    // Reject duplicate / self-substitution accounts (#730)
    require!(
        !wrap_addr_eq(user_unwrapped_ata.address(), escrow.address()),
        ToroError::DuplicateAccount
    );
    require!(
        !wrap_addr_eq(user_wrapped_ata.address(), &fee_vault_key),
        ToroError::DuplicateAccount
    );

    // Validate token accounts & snapshot PRE-TRANSFER reserve and supply!
    let _user_in_acc = read_parsed_token_account(
        &user_unwrapped_ata,
        unwrapped_token_program,
        &unwrapped_mint_key,
    )?;
    let _user_out_acc = read_parsed_token_account(
        &user_wrapped_ata,
        &TOKEN_2022_PROGRAM_ID,
        &wrapped_mint_key,
    )?;
    let escrow_before = read_parsed_token_account(
        &escrow,
        unwrapped_token_program,
        &unwrapped_mint_key,
    )?
    .amount;
    let supply_before = read_parsed_mint(&wrapped_mint, &TOKEN_2022_PROGRAM_ID)?.supply;

    let vault_seeds: [&[u8]; 4] = [
        WRAP_VAULT_SEED,
        unwrapped_mint_key.as_ref(),
        &vault_id_le,
        &bump_slice,
    ];
    let vault_signers: [&[&[u8]]; 1] = [&vault_seeds];

    // 1. Transfer underlying from user -> escrow and measure EXACT received delta!
    cpi_transfer_checked(
        unwrapped_token_program,
        CpiHandle::writable(&mut user_unwrapped_ata),
        CpiHandle::readonly(&unwrapped_mint),
        CpiHandle::writable(&mut escrow),
        CpiHandle::readonly(&user_authority),
        amount,
        unwrapped_decimals,
        &[],
    )?;

    let escrow_after_transfer = read_parsed_token_account(
        &escrow,
        unwrapped_token_program,
        &unwrapped_mint_key,
    )?
    .amount;
    let actual_in = escrow_after_transfer
        .checked_sub(escrow_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(actual_in > 0, ToroError::ZeroOutput);

    // 2. Realtime dynamic wrap/mint fee (`#999` v2.2) + mandatory PR #1508 SlotReferenceFee ratchet!
    //    When `WRAP_FEE_FLAG_AUTO_STEP` is active and vault already has supply, step `wrap_fee_bps`
    //    in real time from `twap_ring` right on `wrap` (`disc 11`) before pricing this mint!
    if (wrap_vault.wrap_fee_flags & WRAP_FEE_FLAG_AUTO_STEP) != 0 && supply_before > 0 {
        if let Ok(nav_pre_x64) = floor_nav_x64(escrow_before, supply_before) {
            if let Ok(pre_snap) = record_twap_observation(
                &mut wrap_vault.twap_ring,
                nav_pre_x64,
                nav_pre_x64,
                actual_in,
                now_ts,
                now_slot,
            ) {
                let _ = step_realtime_wrap_fee(&mut *wrap_vault, &pre_snap);
                let _ = wrap_vault.unwrap_fee_lever.apply_twap_snapshot(&pre_snap);
            }
        }
    }

    let base_wrap_bps = if (wrap_vault.wrap_fee_flags & WRAP_FEE_FLAG_ENABLED) != 0 {
        wrap_vault.wrap_fee_bps.min(MAX_WRAP_MINT_FEE_BPS)
    } else {
        0
    };

    // Mandatory whenever `slot_ref_config.is_enabled()` so bots can NEVER omit `actor_ref` (#766).
    let mut slot_ref_bps = 0u16;
    if wrap_vault.slot_ref_config.is_enabled() {
        let actor_state = actor_ref.ok_or(ToroError::MissingSinkAccounts)?;
        let quote = apply_single_actor_reference(
            &mut wrap_vault.slot_ref_config,
            actor_state,
            actual_in,
            now_slot,
        )?;
        slot_ref_bps = quote.effective_bps;
    }

    // Exact additive stacking (`#999` v2.2): `effective = base_realtime_bps + slot_ref_ratchet_bps`!
    // `base_wrap_fee` stays 100% inside `escrow` with 0 shares minted -> instant floor lift on every mint!
    let effective_wrap_bps = base_wrap_bps
        .saturating_add(slot_ref_bps)
        .min(MAX_COMBINED_WRAP_FEE_BPS);
    let base_wrap_fee = if base_wrap_bps > 0 {
        calculate_fee_at(actual_in, base_wrap_bps).ok_or(ToroError::MathOverflow)?
    } else {
        0
    };
    let total_wrap_fee = if effective_wrap_bps > 0 {
        calculate_fee_at(actual_in, effective_wrap_bps).ok_or(ToroError::MathOverflow)?
    } else {
        0
    };
    let slot_ref_fee_taken = total_wrap_fee.saturating_sub(base_wrap_fee);

    let net_in = actual_in
        .checked_sub(total_wrap_fee)
        .ok_or(ToroError::MathOverflow)?;
    require!(net_in > 0, ToroError::ZeroOutput);

    // Route protocol cut of PR #1508 repetition fee into burnt-toroSOL sink / treasury;
    // the remainder stays inside `escrow` with ZERO shares minted -> instant floor boost!
    let mut slot_ref_torosol_burned = 0u64;
    if slot_ref_fee_taken > 0 {
        wrap_vault.total_slot_ref_fees =
            wrap_vault.total_slot_ref_fees.saturating_add(slot_ref_fee_taken);
        let proto_rep =
            bps_mul_floor(slot_ref_fee_taken, protocol_fee_bps).map_err(|_| ToroError::MathOverflow)?;
        if proto_rep > 0 {
            if wrap_addr_eq(&unwrapped_mint_key, &TOROSOL_MINT) {
                cpi_burn(
                    &TOKEN_2022_PROGRAM_ID,
                    CpiHandle::writable(&mut escrow),
                    CpiHandle::writable(&mut unwrapped_mint),
                    wrap_vault.to_cpi_handle(),
                    proto_rep,
                    &vault_signers,
                )?;
                slot_ref_torosol_burned = proto_rep;
                wrap_vault.total_torosol_burned =
                    wrap_vault.total_torosol_burned.saturating_add(proto_rep);
                if let Some(cfg) = protocol_config {
                    cfg.total_torosol_burned = cfg.total_torosol_burned.saturating_add(proto_rep);
                }
            } else {
                let treasury = protocol_fee_treasury
                    .as_mut()
                    .ok_or(ToroError::MissingSinkAccounts)?;
                require!(
                    wrap_addr_eq(treasury.address(), &treasury_key),
                    ToroError::InvalidTokenAccount
                );
                let treas_before = read_parsed_token_account(
                    treasury,
                    unwrapped_token_program,
                    &unwrapped_mint_key,
                )?
                .amount;
                cpi_transfer_checked(
                    unwrapped_token_program,
                    CpiHandle::writable(&mut escrow),
                    CpiHandle::readonly(&unwrapped_mint),
                    CpiHandle::writable(treasury),
                    wrap_vault.to_cpi_handle(),
                    proto_rep,
                    unwrapped_decimals,
                    &vault_signers,
                )?;
                // Dust-proof Dutch auction clock + price floor/scale reset (#766/#969/#972).
                if treas_before == 0
                    || proto_rep >= treas_before
                    || now_ts
                        >= wrap_vault
                            .auction_start_ts
                            .saturating_add(wrap_vault.auction_duration_secs as i64)
                {
                    reset_auction_clock_and_price(&mut *wrap_vault, treas_before, proto_rep, now_ts);
                }
                wrap_vault.total_protocol_fees_unwrapped = wrap_vault
                    .total_protocol_fees_unwrapped
                    .saturating_add(proto_rep);
            }
        }
    }

    // 3. Exact PR #694 rate math priced against PRE-TRANSFER `escrow_before` and `supply_before`!
    let total_wrapped_out =
        quote_wrap_exact(net_in, escrow_before, supply_before, min_initial_wrap)?;

    // 4. Bounded `wrap_referral_bps` creator/frontend incentive (#709):
    //    Taken strictly OUT OF `total_wrapped_out` so `escrow / wrapped_supply` NEVER drops!
    let mut referrer_wrapped_out = 0u64;
    let use_referrer = match referrer_wrapped_ata.as_ref() {
        Some(ref_ata)
            if referral_bps > 0
                && !wrap_addr_eq(ref_ata.address(), user_wrapped_ata.address()) =>
        {
            require!(
                !wrap_addr_eq(ref_ata.address(), &fee_vault_key),
                ToroError::DuplicateAccount
            );
            let _ = read_parsed_token_account(
                ref_ata,
                &TOKEN_2022_PROGRAM_ID,
                &wrapped_mint_key,
            )?;
            referrer_wrapped_out = bps_mul_floor(total_wrapped_out, referral_bps)
                .map_err(|_| ToroError::MathOverflow)?;
            referrer_wrapped_out > 0
        }
        _ => false,
    };

    let user_wrapped_out = total_wrapped_out
        .checked_sub(referrer_wrapped_out)
        .ok_or(ToroError::MathOverflow)?;
    require!(user_wrapped_out > 0, ToroError::ZeroOutput);
    require!(user_wrapped_out >= min_wrapped_out, ToroError::SlippageExceeded);

    // 5. Mint wrapped T22 (`MintTo` incurs 0 transfer fee!).
    cpi_mint_to(
        &TOKEN_2022_PROGRAM_ID,
        CpiHandle::writable(&mut wrapped_mint),
        CpiHandle::writable(&mut user_wrapped_ata),
        wrap_vault.to_cpi_handle(),
        user_wrapped_out,
        &vault_signers,
    )?;
    if use_referrer {
        if let Some(ref mut ref_ata) = referrer_wrapped_ata {
            cpi_mint_to(
                &TOKEN_2022_PROGRAM_ID,
                CpiHandle::writable(&mut wrapped_mint),
                CpiHandle::writable(ref_ata),
                wrap_vault.to_cpi_handle(),
                referrer_wrapped_out,
                &vault_signers,
            )?;
            wrap_vault.total_referral_wrapped = wrap_vault
                .total_referral_wrapped
                .saturating_add(referrer_wrapped_out);
        }
    }

    // 6. Post-state PR #694 monotonic backing floor invariant & passive TWAP observation!
    let escrow_after = read_parsed_token_account(
        &escrow,
        unwrapped_token_program,
        &unwrapped_mint_key,
    )?
    .amount;
    let supply_after = read_parsed_mint(&wrapped_mint, &TOKEN_2022_PROGRAM_ID)?.supply;
    assert_floor_monotonic(escrow_before, supply_before, escrow_after, supply_after)?;

    let nav_x64 = floor_nav_x64(escrow_after, supply_after)?;
    let _ = record_twap_observation(
        &mut wrap_vault.twap_ring,
        nav_x64,
        nav_x64,
        slot_ref_fee_taken,
        now_ts,
        now_slot,
    );

    Ok(WrapOutcome {
        actual_in,
        user_wrapped_out,
        referrer_wrapped_out,
        slot_ref_fee_taken,
        slot_ref_torosol_burned,
        escrow_after,
        supply_after,
    })
}

/// Direct zero-CPI unwrap implementation shared by `#[discrim = 12] unwrap` and
/// `router.rs` (`unwrap_route`, `wrapped_lst_to_wsol`).
///
/// Enforces:
/// - Exact PR #694 `floor(amount * escrow / wrapped_supply)` (rejects `0` output)
/// - Optional `unwrap_fee_bps` + PR #1508 `SlotReferenceFee` (retained in `escrow` -> lifts floor!)
/// - Post-CPI `recipient_after - recipient_before >= min_unwrapped_out` (100% T22 underlying fee safe!)
/// - Strict monotonic floor assertion (`escrow_after * supply_before >= escrow_before * supply_after`)
#[allow(clippy::too_many_arguments)]
pub fn unwrap_internal<'a>(
    wrap_vault: &mut Account<WrapVault>,
    user_authority: AccountView,
    mut user_wrapped_ata: AccountView,
    mut user_unwrapped_ata: AccountView,
    unwrapped_mint: AccountView,
    mut wrapped_mint: AccountView,
    mut escrow: AccountView,
    unwrapped_token_program: &'a Address,
    actor_ref: Option<&mut ActorRefState>,
    amount: u64,
    min_unwrapped_out: u64,
    now_ts: i64,
    now_slot: u64,
) -> Result<UnwrapOutcome> {
    require!(amount > 0, ToroError::ZeroAmount);
    let unwrapped_mint_key = wrap_vault.unwrapped_mint;
    let wrapped_mint_key = wrap_vault.wrapped_mint;
    let escrow_key = wrap_vault.escrow;
    let fee_vault_key = wrap_vault.fee_vault;
    let unwrapped_tp_expected = wrap_vault.unwrapped_token_program;
    let unwrapped_decimals = wrap_vault.unwrapped_decimals;
    let vault_id_le = wrap_vault.vault_id.to_le_bytes();
    let bump_slice = [wrap_vault.bump];

    require!(
        wrap_addr_eq(unwrapped_mint.address(), &unwrapped_mint_key),
        ToroError::InvalidMint
    );
    require!(
        wrap_addr_eq(wrapped_mint.address(), &wrapped_mint_key),
        ToroError::InvalidMint
    );
    require!(
        wrap_addr_eq(escrow.address(), &escrow_key),
        ToroError::InvalidTokenAccount
    );
    require!(
        wrap_addr_eq(unwrapped_token_program, &unwrapped_tp_expected),
        ToroError::InvalidTokenProgram
    );
    require!(
        !wrap_addr_eq(user_unwrapped_ata.address(), escrow.address()),
        ToroError::DuplicateAccount
    );
    require!(
        !wrap_addr_eq(user_wrapped_ata.address(), &fee_vault_key),
        ToroError::DuplicateAccount
    );

    let _user_in_acc = read_parsed_token_account(
        &user_wrapped_ata,
        &TOKEN_2022_PROGRAM_ID,
        &wrapped_mint_key,
    )?;
    let user_unwrapped_before = read_parsed_token_account(
        &user_unwrapped_ata,
        unwrapped_token_program,
        &unwrapped_mint_key,
    )?
    .amount;
    let escrow_before = read_parsed_token_account(
        &escrow,
        unwrapped_token_program,
        &unwrapped_mint_key,
    )?
    .amount;
    let supply_before = read_parsed_mint(&wrapped_mint, &TOKEN_2022_PROGRAM_ID)?.supply;
    let min_initial_wrap = wrap_vault.min_initial_wrap;

    // Anti-inflation residual supply guard (#766): prevent partial unwraps from shrinking
    // `wrapped_supply` into `1..min_initial_wrap - 1` (allows exact 100% exit to 0).
    let expected_supply_after = supply_before
        .checked_sub(amount)
        .ok_or(ToroError::MathOverflow)?;
    if supply_before >= min_initial_wrap {
        require!(
            expected_supply_after == 0 || expected_supply_after >= min_initial_wrap,
            ToroError::InitialWrapTooSmall
        );
    }

    // 1. Gross PR #694 payout.
    let (gross_unwrapped, _) = quote_unwrap_exact(amount, escrow_before, supply_before, 0)?;

    // 2. Realtime TWAP step (when auto-step active) + optional `unwrap_fee_lever`
    //    + mandatory PR #1508 `SlotReferenceFee` ratchet (`#766` / `#999` v2.2).
    if (wrap_vault.wrap_fee_flags & WRAP_FEE_FLAG_AUTO_STEP) != 0 && supply_before > 0 {
        if let Ok(nav_pre_x64) = floor_nav_x64(escrow_before, supply_before) {
            if let Ok(pre_snap) = record_twap_observation(
                &mut wrap_vault.twap_ring,
                nav_pre_x64,
                nav_pre_x64,
                gross_unwrapped,
                now_ts,
                now_slot,
            ) {
                let _ = step_realtime_wrap_fee(&mut *wrap_vault, &pre_snap);
                let _ = wrap_vault.unwrap_fee_lever.apply_twap_snapshot(&pre_snap);
            }
        }
    }
    let lever_unwrap_bps =
        core::cmp::min(wrap_vault.unwrap_fee_lever.current_bps, MAX_WRAP_UNWRAP_FEE_BPS);

    let mut slot_ref_fee_bps = 0u16;
    if wrap_vault.slot_ref_config.is_enabled() {
        let actor_state = actor_ref.ok_or(ToroError::MissingSinkAccounts)?;
        let q = apply_single_actor_reference(
            &mut wrap_vault.slot_ref_config,
            actor_state,
            gross_unwrapped,
            now_slot,
        )?;
        slot_ref_fee_bps = q.effective_bps;
    }

    // Exact additive stacking (`#999` v2.2): `effective = base_realtime_bps + slot_ref_ratchet_bps`!
    let effective_fee_bps = if amount == supply_before {
        // Final 100% exit: do not strand dust in empty vault.
        0
    } else {
        lever_unwrap_bps
            .saturating_add(slot_ref_fee_bps)
            .min(MAX_COMBINED_WRAP_FEE_BPS)
    };

    let base_unwrap_fee = if effective_fee_bps > 0 && lever_unwrap_bps > 0 {
        calculate_fee_at(gross_unwrapped, lever_unwrap_bps).ok_or(ToroError::MathOverflow)?
    } else {
        0
    };
    let retained_fee_unwrapped = if effective_fee_bps > 0 {
        calculate_fee_at(gross_unwrapped, effective_fee_bps).ok_or(ToroError::MathOverflow)?
    } else {
        0
    };
    let net_unwrapped = gross_unwrapped
        .checked_sub(retained_fee_unwrapped)
        .ok_or(ToroError::MathOverflow)?;
    require!(net_unwrapped > 0, ToroError::ZeroOutput);

    if retained_fee_unwrapped > 0 {
        wrap_vault.total_unwrap_fees_retained = wrap_vault
            .total_unwrap_fees_retained
            .saturating_add(retained_fee_unwrapped);
        let slot_ref_part = retained_fee_unwrapped.saturating_sub(base_unwrap_fee);
        if slot_ref_part > 0 {
            wrap_vault.total_slot_ref_fees = wrap_vault
                .total_slot_ref_fees
                .saturating_add(slot_ref_part);
        }
    }

    let vault_seeds: [&[u8]; 4] = [
        WRAP_VAULT_SEED,
        unwrapped_mint_key.as_ref(),
        &vault_id_le,
        &bump_slice,
    ];
    let vault_signers: [&[&[u8]]; 1] = [&vault_seeds];

    // 3. Burn wrapped T22 from user (`Burn` incurs 0 transfer fee!).
    cpi_burn(
        &TOKEN_2022_PROGRAM_ID,
        CpiHandle::writable(&mut user_wrapped_ata),
        CpiHandle::writable(&mut wrapped_mint),
        CpiHandle::readonly(&user_authority),
        amount,
        &[],
    )?;

    // 4. Transfer `net_unwrapped` underlying from escrow -> user.
    cpi_transfer_checked(
        unwrapped_token_program,
        CpiHandle::writable(&mut escrow),
        CpiHandle::readonly(&unwrapped_mint),
        CpiHandle::writable(&mut user_unwrapped_ata),
        wrap_vault.to_cpi_handle(),
        net_unwrapped,
        unwrapped_decimals,
        &vault_signers,
    )?;

    // 5. Measure exact post-CPI destination balance delta (100% T22 underlying fee safe!).
    let user_unwrapped_after = read_parsed_token_account(
        &user_unwrapped_ata,
        unwrapped_token_program,
        &unwrapped_mint_key,
    )?
    .amount;
    let actual_unwrapped_out = user_unwrapped_after
        .checked_sub(user_unwrapped_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(actual_unwrapped_out > 0, ToroError::ZeroOutput);
    require!(
        actual_unwrapped_out >= min_unwrapped_out,
        ToroError::SlippageExceeded
    );

    // 6. Post-state PR #694 monotonic backing floor invariant & passive TWAP observation!
    let escrow_after = read_parsed_token_account(
        &escrow,
        unwrapped_token_program,
        &unwrapped_mint_key,
    )?
    .amount;
    let supply_after = read_parsed_mint(&wrapped_mint, &TOKEN_2022_PROGRAM_ID)?.supply;
    assert_floor_monotonic(escrow_before, supply_before, escrow_after, supply_after)?;

    let nav_x64 = floor_nav_x64(escrow_after, supply_after)?;
    let _ = record_twap_observation(
        &mut wrap_vault.twap_ring,
        nav_x64,
        nav_x64,
        retained_fee_unwrapped,
        now_ts,
        now_slot,
    );

    Ok(UnwrapOutcome {
        gross_unwrapped,
        actual_unwrapped_out,
        retained_fee_unwrapped,
        slot_ref_fee_bps,
        escrow_after,
        supply_after,
    })
}

/// Borrow-safe zero-CPI hook called by `liq_manager.rs` (`crank_60_40`, `#924` P2-3 / `#932`)
/// using raw `wrap_vault_view: &AccountView`:
/// - Verifies `WrapVault` owner, writable, exact `DISCRIMINATOR`, exact byte length, and canonical PDA.
/// - Drops borrow BEFORE Token-2022 CPIs (zero `AccountBorrowFailed`!).
/// - Harvests optional `source_accounts` and withdraws withheld T22 transfer fees from `wrapped_mint`
///   straight into the verified 0-custody `ManagedPair` PDA vault (`0%` T22 fee loss!).
/// - Binds `wrap_vault.managed_pair = *expected_managed_pair` if previously unbound.
#[inline(never)]
pub fn harvest_wrapped_fees_for_liq_manager(
    wrap_vault_view: &AccountView,
    wrapped_mint: AccountView,
    dest_pda_vault: AccountView,
    expected_managed_pair: &Address,
    source_accounts: &[AccountView],
) -> Result<u64> {
    require!(
        wrap_vault_view.owned_by(&crate::ID) && wrap_vault_view.is_writable(),
        ToroError::InvalidAccountOwner
    );
    require!(
        !wrap_addr_eq(expected_managed_pair, &Address::default()),
        ToroError::Unauthorized
    );

    let (unwrapped_mint_key, wrapped_mint_key, vault_id, bump, stored_mp) = {
        let data = wrap_vault_view.try_borrow()?;
        require!(
            data.len() == 8 + core::mem::size_of::<WrapVault>()
                && &data[0..8] == WrapVault::DISCRIMINATOR,
            ToroError::InvalidAccountOwner
        );
        let v: &WrapVault =
            bytemuck::try_from_bytes(&data[8..]).map_err(|_| ToroError::InvalidAccountOwner)?;
        (
            v.unwrapped_mint,
            v.wrapped_mint,
            v.vault_id,
            v.bump,
            v.managed_pair,
        )
    };

    require!(
        wrap_addr_eq(wrapped_mint.address(), &wrapped_mint_key),
        ToroError::InvalidMint
    );
    if !wrap_addr_eq(&stored_mp, &Address::default()) {
        require!(
            wrap_addr_eq(&stored_mp, expected_managed_pair),
            ToroError::Unauthorized
        );
    }

    let vault_id_le = vault_id.to_le_bytes();
    let (expected_vault_pda, expected_bump) = Address::find_program_address(
        &[WRAP_VAULT_SEED, unwrapped_mint_key.as_ref(), &vault_id_le],
        &crate::ID,
    );
    require!(
        wrap_addr_eq(wrap_vault_view.address(), &expected_vault_pda)
            && bump == expected_bump,
        ToroError::InvalidAccountOwner
    );

    let before = crate::cpi::verify_pda_token_account(
        &dest_pda_vault,
        &wrapped_mint_key,
        expected_managed_pair,
        &TOKEN_2022_PROGRAM_ID,
    )?;

    if !source_accounts.is_empty() {
        crate::cpi::harvest_withheld_tokens_to_mint(&wrapped_mint, source_accounts)?;
    }

    let bump_slice = [bump];
    let vault_seeds: [&[u8]; 4] = [
        WRAP_VAULT_SEED,
        unwrapped_mint_key.as_ref(),
        &vault_id_le,
        &bump_slice,
    ];
    crate::cpi::withdraw_withheld_tokens_from_mint(
        &wrapped_mint,
        &dest_pda_vault,
        wrap_vault_view,
        &vault_seeds,
    )?;

    let after = crate::cpi::read_token_balance(&dest_pda_vault)?;
    let harvested = after.checked_sub(before).ok_or(ToroError::MathOverflow)?;

    if wrap_addr_eq(&stored_mp, &Address::default()) {
        let mut wrap_vault_mut = *wrap_vault_view;
        let mut data = wrap_vault_mut.try_borrow_mut()?;
        let v: &mut WrapVault =
            bytemuck::try_from_bytes_mut(&mut data[8..]).map_err(|_| ToroError::InvalidAccountOwner)?;
        v.managed_pair = *expected_managed_pair;
    }

    Ok(harvested)
}

// =============================================================================
// Instruction Account Structs (`#[discrim = 10..=19]`)
// =============================================================================

/// `#[discrim = 10]` Permissionlessly create a PR #694 appreciating Token-2022 wrapper
/// for ANY legacy SPL (`Tokenkeg`) OR Token-2022 `unwrapped_mint`.
///
/// Optional `remaining_accounts`:
/// - When `params.launch_fee_torosol > 0`: `[0]` `payer_torosol_ata` [w], `[1]` `torosol_mint` [w], optional `[2]` `creator_fee_account`.
/// - When `params.launch_fee_torosol == 0`: optional `[0]` `creator_fee_account`.
#[event_cpi]
#[derive(Accounts)]
#[instruction(_vault_id: u64)]
pub struct CreateWrappedMint {
    #[account(mut)]
    pub payer: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = protocol_config.bump,
    )]
    pub protocol_config: Account<ProtocolConfig>,
    #[account(
        init,
        payer = payer,
        seeds = [WRAP_VAULT_SEED, unwrapped_mint.address().as_ref(), &_vault_id.to_le_bytes()],
        bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    /// CHECK: Validated initialized SPL or Token-2022 mint owned by `unwrapped_token_program`.
    pub unwrapped_mint: UncheckedAccount,
    /// CHECK: Derived deterministic PDA `[WRAP_MINT_SEED, wrap_vault]`, created & initialized here.
    #[account(
        mut,
        seeds = [WRAP_MINT_SEED, wrap_vault.account().address().as_ref()],
        bump,
    )]
    pub wrapped_mint: UncheckedAccount,
    /// CHECK: Derived deterministic PDA `[WRAP_ESCROW_SEED, wrap_vault]`, created & initialized here.
    #[account(
        mut,
        seeds = [WRAP_ESCROW_SEED, wrap_vault.account().address().as_ref()],
        bump,
    )]
    pub escrow: UncheckedAccount,
    /// CHECK: Derived deterministic PDA `[WRAP_FEE_VAULT_SEED, wrap_vault]`, created & initialized here.
    #[account(
        mut,
        seeds = [WRAP_FEE_VAULT_SEED, wrap_vault.account().address().as_ref()],
        bump,
    )]
    pub fee_vault: UncheckedAccount,
    /// CHECK: Derived deterministic PDA `[WRAP_TREASURY_SEED, wrap_vault]`, created & initialized here.
    #[account(
        mut,
        seeds = [WRAP_TREASURY_SEED, wrap_vault.account().address().as_ref()],
        bump,
    )]
    pub protocol_fee_treasury: UncheckedAccount,
    /// CHECK: Validated `TOKEN_PROGRAM_ID` or `TOKEN_2022_PROGRAM_ID`.
    pub unwrapped_token_program: UncheckedAccount,
    /// CHECK: Validated `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
    pub system_program: Program<System>,
}

/// `#[discrim = 11]` Wrap underlying SPL/T22 tokens at exact PR #694 rate.
///
/// Optional `remaining_accounts`:
/// - `[0]` `referrer_wrapped_ata` [w] (UI/UX defaults to creator ATA; pass `user_wrapped_ata` to skip)
/// - `[1]` `actor_ref` [w] (`ActorRefCounter` PDA for PR #1508 quadratic repetition ratchet)
/// - `[2]` `protocol_fee_treasury` [w] (when PR #1508 fee fires on non-toroSOL mint)
#[event_cpi]
#[derive(Accounts)]
pub struct WrapTokens {
    pub user_authority: Signer,
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    /// CHECK: Verified against `wrap_vault.unwrapped_mint` (writable if `toroSOL` PR #1508 burn occurs).
    #[account(mut)]
    pub unwrapped_mint: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.wrapped_mint`.
    #[account(mut)]
    pub wrapped_mint: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.escrow`.
    #[account(mut)]
    pub escrow: UncheckedAccount,
    /// CHECK: Validated source token account for `unwrapped_mint`.
    #[account(mut)]
    pub user_unwrapped_ata: UncheckedAccount,
    /// CHECK: Validated destination Token-2022 account for `wrapped_mint`.
    #[account(mut)]
    pub user_wrapped_ata: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.unwrapped_token_program`.
    pub unwrapped_token_program: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

/// `#[discrim = 12]` Unwrap wrapped Token-2022 tokens at exact PR #694 rate.
///
/// Optional `remaining_accounts`:
/// - `[0]` `actor_ref` [w] (`ActorRefCounter` PDA for PR #1508 quadratic repetition ratchet)
#[event_cpi]
#[derive(Accounts)]
pub struct UnwrapTokens {
    pub user_authority: Signer,
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    /// CHECK: Verified against `wrap_vault.unwrapped_mint`.
    pub unwrapped_mint: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.wrapped_mint`.
    #[account(mut)]
    pub wrapped_mint: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.escrow`.
    #[account(mut)]
    pub escrow: UncheckedAccount,
    /// CHECK: Validated source Token-2022 account for `wrapped_mint`.
    #[account(mut)]
    pub user_wrapped_ata: UncheckedAccount,
    /// CHECK: Validated destination token account for `unwrapped_mint`.
    #[account(mut)]
    pub user_unwrapped_ata: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.unwrapped_token_program`.
    pub unwrapped_token_program: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

/// `#[discrim = 13]` Permissionless harvest + burn + protocol `burnt-toroSOL` sink crank!
///
/// Pass any Token-2022 wrapped token accounts holding withheld transfer fees in
/// `remaining_accounts` to harvest them to the mint atomically before withdrawal.
#[event_cpi]
#[derive(Accounts)]
pub struct CrankHarvestAndBurn {
    pub cranker: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = protocol_config.bump,
    )]
    pub protocol_config: Account<ProtocolConfig>,
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    /// CHECK: Verified against `wrap_vault.unwrapped_mint` (writable for direct `toroSOL` burn!).
    #[account(mut)]
    pub unwrapped_mint: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.wrapped_mint`.
    #[account(mut)]
    pub wrapped_mint: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.escrow`.
    #[account(mut)]
    pub escrow: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.fee_vault`.
    #[account(mut)]
    pub fee_vault: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.protocol_fee_treasury`.
    #[account(mut)]
    pub protocol_fee_treasury: UncheckedAccount,
    /// CHECK: Cranker's wrapped-token ATA for optional keeper tip (or pass `fee_vault` to waive!).
    #[account(mut)]
    pub cranker_wrapped_ata: UncheckedAccount,
    /// CHECK: Creator's wrapped-token ATA matching `wrap_vault.creator_fee_account` (or `fee_vault` if 0).
    #[account(mut)]
    pub creator_fee_ata: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.unwrapped_token_program`.
    pub unwrapped_token_program: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

/// `#[discrim = 14]` Permissionlessly unwrap accumulated wSOL protocol fees -> SOL ->
/// StakePool `DepositSolWithSlippage` into `toroSOL` -> permanent `Token2022::Burn`!
#[event_cpi]
#[derive(Accounts)]
pub struct FlushWsolProtocolFees {
    #[account(mut)]
    pub cranker: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = protocol_config.bump,
    )]
    pub protocol_config: Account<ProtocolConfig>,
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    /// CHECK: Verified `WSOL_MINT`.
    pub wsol_mint: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.protocol_fee_treasury`.
    #[account(mut)]
    pub protocol_fee_treasury: UncheckedAccount,
    /// CHECK: Ephemeral PDA `[WRAP_WSOL_UNWRAP_SEED, wrap_vault]` created & closed atomically in this ix.
    #[account(
        mut,
        seeds = [WRAP_WSOL_UNWRAP_SEED, wrap_vault.account().address().as_ref()],
        bump,
    )]
    pub wsol_unwrap_buffer: UncheckedAccount,
    /// CHECK: PDA `[WRAP_SOL_BRIDGE_SEED, wrap_vault]` receiving unwrapped SOL & funding `DepositSolWithSlippage`.
    #[account(
        mut,
        seeds = [WRAP_SOL_BRIDGE_SEED, wrap_vault.account().address().as_ref()],
        bump,
    )]
    pub sol_bridge: UncheckedAccount,
    /// CHECK: Verified pinned `TOROSOL_STAKE_POOL_PROGRAM`.
    pub torosol_stake_pool_program: UncheckedAccount,
    /// CHECK: Verified `protocol_config.torosol_stake_pool`.
    #[account(mut)]
    pub torosol_stake_pool: UncheckedAccount,
    /// CHECK: Re-derived on-chain `[torosol_stake_pool, b"withdraw"]` PDA.
    pub torosol_withdraw_authority: UncheckedAccount,
    /// CHECK: Verified against `ParsedStakePool.reserve_stake`.
    #[account(mut)]
    pub torosol_reserve_stake: UncheckedAccount,
    /// CHECK: Verified against `ParsedStakePool.manager_fee_account`.
    #[account(mut)]
    pub torosol_manager_fee_account: UncheckedAccount,
    /// CHECK: Verified `protocol_config.torosol_mint` (`TOROSOL_MINT`).
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    /// CHECK: Validated Token-2022 `toroSOL` staging ATA owned by `wrap_vault` PDA.
    #[account(mut)]
    pub vault_torosol_sink_ata: UncheckedAccount,
    /// CHECK: Verified `TOKEN_PROGRAM_ID`.
    pub token_program: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
    pub system_program: Program<System>,
}

/// `#[discrim = 15]` Permissionless self-calibrating Dutch auction for ANY arbitrary
/// SPL / Token-2022 underlying protocol fees: buyer burns `toroSOL` straight into the
/// permanent `burnt-toroSOL` sink to claim 100% of `protocol_fee_treasury`!
#[event_cpi]
#[derive(Accounts)]
pub struct BuyProtocolFeesWithToroSol {
    pub buyer: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = protocol_config.bump,
    )]
    pub protocol_config: Account<ProtocolConfig>,
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    /// CHECK: Verified against `wrap_vault.unwrapped_mint`.
    pub unwrapped_mint: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.protocol_fee_treasury`.
    #[account(mut)]
    pub protocol_fee_treasury: UncheckedAccount,
    /// CHECK: Buyer's destination token account for `unwrapped_mint`.
    #[account(mut)]
    pub buyer_unwrapped_ata: UncheckedAccount,
    /// CHECK: Verified `protocol_config.torosol_mint` (`TOROSOL_MINT`).
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    /// CHECK: Buyer's `toroSOL` Token-2022 account burned directly into `burnt-toroSOL` sink!
    #[account(mut)]
    pub buyer_torosol_ata: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.unwrapped_token_program`.
    pub unwrapped_token_program: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

/// `#[discrim = 16]` Permissionless `AutoTwap` / `Hybrid` fee-lever crank!
///
/// Updates shared `twap_ring` and steps `transfer_fee_lever` (invoking T22 `SetTransferFee`
/// if changed!), `unwrap_fee_lever`, and `referral_fee_lever`. Pays a bounded micro-bounty
/// from `fee_vault` surplus ONLY on genuine state transitions (`#730`), NEVER principal!
#[event_cpi]
#[derive(Accounts)]
pub struct CrankWrapFeeLevers {
    pub cranker: Signer,
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    /// CHECK: Verified against `wrap_vault.wrapped_mint`.
    #[account(mut)]
    pub wrapped_mint: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.escrow`.
    pub escrow: UncheckedAccount,
    /// CHECK: Verified against `wrap_vault.fee_vault`.
    #[account(mut)]
    pub fee_vault: UncheckedAccount,
    /// CHECK: Cranker's wrapped-token ATA for optional micro-bounty (or pass `fee_vault` to waive!).
    #[account(mut)]
    pub cranker_wrapped_ata: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

/// `#[discrim = 17]` Creator-only bounded fee-lever update (rejected if renounced!).
#[event_cpi]
#[derive(Accounts)]
pub struct CreatorSetWrapFeeLevers {
    pub creator: Signer,
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    /// CHECK: Verified against `wrap_vault.wrapped_mint`.
    #[account(mut)]
    pub wrapped_mint: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

/// `#[discrim = 18]` Permanently and irreversibly renounce creator authority on `WrapVault`.
#[event_cpi]
#[derive(Accounts)]
pub struct RenounceWrapCreator {
    pub creator: Signer,
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
}

/// `#[discrim = 19]` Permissionlessly initialize a per-actor PR #1508 `ActorRefCounter` PDA
/// scoped to `wrap_vault`.
#[derive(Accounts)]
pub struct InitWrapActorRef {
    #[account(mut)]
    pub payer: Signer,
    #[account(
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    /// CHECK: The actor wallet whose PR #1508 ordinals are tracked.
    pub actor: UncheckedAccount,
    #[account(
        init,
        payer = payer,
        seeds = [ACTOR_REF_SEED, wrap_vault.account().address().as_ref(), actor.address().as_ref()],
        bump,
    )]
    pub actor_ref: Account<ActorRefCounter>,
    pub system_program: Program<System>,
}

// =============================================================================
// Instruction Handlers (`#[discrim = 10..=19]`)
// =============================================================================

pub fn handle_create_wrapped_mint(
    ctx: &mut Context<CreateWrappedMint>,
    vault_id: u64,
    params: CreateWrappedMintParams,
) -> Result<()> {
    let unwrapped_tp = *ctx.accounts.unwrapped_token_program.address();
    require!(
        is_supported_token_program(&unwrapped_tp),
        ToroError::InvalidTokenProgram
    );
    require!(
        wrap_addr_eq(
            ctx.accounts.token_2022_program.address(),
            &TOKEN_2022_PROGRAM_ID
        ),
        ToroError::InvalidTokenProgram
    );
    require!(
        params.enable_transfer_hook <= 1 && params.enable_slot_ref_fee <= 1,
        ToroError::InvalidBps
    );

    // Validate underlying mint & compute required escrow/treasury token account space!
    let unwrapped_mint_info =
        read_parsed_mint(ctx.accounts.unwrapped_mint.account(), &unwrapped_tp)?;
    let escrow_space =
        required_token_account_space(ctx.accounts.unwrapped_mint.account(), &unwrapped_tp)?;

    // Validate fee caps & waterfall bounds (#709, #730).
    let min_proto_bps = ctx.accounts.protocol_config.protocol_fee_bps;
    let protocol_fee_bps = if params.protocol_fee_bps == 0 {
        min_proto_bps
    } else {
        params.protocol_fee_bps
    };
    require!(
        protocol_fee_bps >= min_proto_bps && protocol_fee_bps <= MAX_PROTOCOL_FEE_BPS,
        ToroError::InvalidBps
    );
    require!(
        params.crank_tip_bps <= MAX_WRAP_CRANK_TIP_BPS
            && params.creator_harvest_bps <= MAX_CREATOR_HARVEST_BPS
            && params.unwrap_fee_bps <= MAX_WRAP_UNWRAP_FEE_BPS
            && params.wrap_referral_bps <= MAX_WRAP_REFERRAL_BPS,
        ToroError::InvalidBps
    );
    let top_cut = u32::from(protocol_fee_bps)
        + u32::from(params.crank_tip_bps)
        + u32::from(params.creator_harvest_bps);
    require!(
        top_cut <= u32::from(MAX_WATERFALL_TOP_CUT_BPS),
        ToroError::InvalidBps
    );

    let burn_share_bps = if params.burn_share_bps == 0 {
        DEFAULT_BURN_SHARE_BPS
    } else {
        params.burn_share_bps
    };
    require!(
        (MIN_BURN_SHARE_BPS..=MAX_WRAP_BURN_SHARE_BPS).contains(&burn_share_bps),
        ToroError::InvalidBps
    );

    let auction_duration_secs = if params.auction_duration_secs == 0 {
        86_400
    } else {
        params.auction_duration_secs
    };
    require!(
        (MIN_AUCTION_DURATION_SECS..=MAX_AUCTION_DURATION_SECS).contains(&auction_duration_secs),
        ToroError::InvalidBps
    );
    let auction_min_torosol_bid = if params.auction_min_torosol_bid == 0 {
        1_000
    } else {
        params.auction_min_torosol_bid
    };
    let auction_start_price_torosol = if params.auction_start_price_torosol == 0 {
        10_000_000u64.max(auction_min_torosol_bid)
    } else {
        params.auction_start_price_torosol
    };
    require!(
        auction_start_price_torosol >= auction_min_torosol_bid,
        ToroError::InvalidBps
    );

    let mode = parse_mode(params.fee_lever_mode)?;
    let creator_addr = *ctx.accounts.payer.address();
    let creator_bytes = creator_addr.to_bytes();
    let clock = Clock::get()?;

    // Build all 3 lightweight 56-byte `FeeLever`s + 1 shared `TwapRingBuffer`!
    let (transfer_fee_lever, resolved_preset) =
        build_transfer_fee_lever(&params, mode, creator_bytes)?;

    // Realtime dynamic wrap/mint + unwrap/burn fee bounds (`#999` v2.2):
    // - When `params.unwrap_fee_bps == 0`: locked at `[0, 0]` (pure 1:1 PR #694 zero-mint/burn-fee mode).
    // - When `params.unwrap_fee_bps > 0`: initializes dynamic `[min, max]` band from `resolved_preset`
    //   (`Chill: 10..50`, `Balanced: 25..100`, `MostAggro: 50..200`, clamped to include `params.unwrap_fee_bps`
    //   and hard cap `<= MAX_WRAP_MINT_FEE_BPS = 1_000`) for BOTH `wrap_fee_bps` and `unwrap_fee_lever`!
    let (preset_min, preset_max, _, preset_step) = resolved_preset.stake_pool_mint_burn_params();
    let (_, _, _, _, preset_target_vol, preset_flash) = resolved_preset.t22_params();
    let (wrap_fee_flags, wrap_fee_bps, wrap_fee_min_bps, wrap_fee_max_bps) =
        if params.unwrap_fee_bps == 0 {
            (0u8, 0u16, 0u16, 0u16)
        } else {
            let wf_min = core::cmp::min(preset_min, params.unwrap_fee_bps);
            let wf_max =
                core::cmp::max(preset_max, params.unwrap_fee_bps).min(MAX_WRAP_MINT_FEE_BPS);
            let wf_init = params.unwrap_fee_bps.clamp(wf_min, wf_max);
            let wf_flags = if mode == FeeLeverMode::CreatorSet {
                WRAP_FEE_FLAG_ENABLED
            } else {
                WRAP_FEE_FLAG_ENABLED | WRAP_FEE_FLAG_AUTO_STEP
            };
            (wf_flags, wf_init, wf_min, wf_max)
        };

    let unwrap_fee_lever = FeeLever::new_checked(
        FeeLeverConfig {
            mode,
            preset: resolved_preset,
            creator: creator_bytes,
            initial_bps: wrap_fee_bps,
            min_bps: wrap_fee_min_bps,
            max_bps: wrap_fee_max_bps,
            base_bps: wrap_fee_min_bps,
            max_step_bps: preset_step,
            target_vol_bps: preset_target_vol,
            flash_detonate_bps: preset_flash,
        },
        MAX_WRAP_UNWRAP_FEE_BPS,
    )
    .map_err(map_lever_err)?;

    let referral_fee_lever = if params.wrap_referral_bps == 0 {
        FeeLever::new_checked(
            FeeLeverConfig {
                mode,
                preset: resolved_preset,
                creator: creator_bytes,
                initial_bps: 0,
                min_bps: 0,
                max_bps: MAX_WRAP_REFERRAL_BPS,
                base_bps: 0,
                max_step_bps: 10,
                target_vol_bps: 500,
                flash_detonate_bps: 0,
            },
            MAX_WRAP_REFERRAL_BPS,
        )
        .map_err(map_lever_err)?
    } else {
        let mut ref_lever = FeeLever::from_preset_wrap_referral(resolved_preset, mode, creator_bytes);
        ref_lever.min_bps = core::cmp::min(ref_lever.min_bps, params.wrap_referral_bps);
        ref_lever.max_bps = core::cmp::max(ref_lever.max_bps, params.wrap_referral_bps)
            .min(MAX_WRAP_REFERRAL_BPS);
        ref_lever.base_bps = core::cmp::min(ref_lever.base_bps, ref_lever.max_bps);
        ref_lever.current_bps = params.wrap_referral_bps;
        ref_lever
    };

    let mut twap_ring = TwapRingBuffer::default();
    twap_ring
        .init(
            MIN_OBSERVATION_SPACING_SECS,
            resolved_preset.twap_window_secs(),
            Q64,
            clock.unix_timestamp,
            clock.slot,
        )
        .map_err(map_lever_err)?;

    let mut slot_ref_config = SlotReferenceFeeConfig::from_preset(resolved_preset);
    slot_ref_config.min_reference_amount = default_min_initial_wrap(unwrapped_mint_info.decimals);
    slot_ref_config.enabled = params.enable_slot_ref_fee;

    let max_fee = if params.max_fee == 0 {
        u64::MAX
    } else {
        params.max_fee
    };
    let wrap_vault_addr = *ctx.accounts.wrap_vault.account().address();

    // 1. Create & initialize Token-2022 wrapped mint PDA (`TransferFeeConfig`, optional `TransferHook`).
    let mint_space = if params.enable_transfer_hook != 0 {
        T22_MINT_TRANSFER_FEE_HOOK_LEN
    } else {
        T22_MINT_TRANSFER_FEE_LEN
    };
    let fee_vault_space = if params.enable_transfer_hook != 0 {
        T22_ACCOUNT_TRANSFER_FEE_HOOK_LEN
    } else {
        T22_ACCOUNT_TRANSFER_FEE_LEN
    };

    let wm_bump = [ctx.bumps.wrapped_mint];
    let wm_seeds: [&[u8]; 3] = [WRAP_MINT_SEED, wrap_vault_addr.as_ref(), &wm_bump];
    anchor_lang::create_account_with_signers(
        ctx.accounts.payer.account(),
        ctx.accounts.wrapped_mint.account(),
        mint_space,
        &TOKEN_2022_PROGRAM_ID,
        Some(&wm_seeds),
        None,
    )?;

    initialize_transfer_fee_config(
        ctx.accounts.wrapped_mint.account(),
        Some(&wrap_vault_addr),
        Some(&wrap_vault_addr),
        transfer_fee_lever.current_bps,
        max_fee,
    )?;

    if params.enable_transfer_hook != 0 {
        cpi_t22_initialize_transfer_hook(
            ctx.accounts.wrapped_mint.try_to_cpi_handle_mut()?.into(),
            &wrap_vault_addr,
            &crate::ID,
        )?;
    }

    token_initialize_mint2(
        &TOKEN_2022_PROGRAM_ID,
        ctx.accounts.wrapped_mint.account(),
        unwrapped_mint_info.decimals,
        &wrap_vault_addr,
        None, // Permanently unfreezable!
    )?;

    // 2. Create & initialize `escrow` PDA (supports both `Tokenkeg` & `Token-2022`!).
    let esc_bump = [ctx.bumps.escrow];
    let esc_seeds: [&[u8]; 3] = [WRAP_ESCROW_SEED, wrap_vault_addr.as_ref(), &esc_bump];
    anchor_lang::create_account_with_signers(
        ctx.accounts.payer.account(),
        ctx.accounts.escrow.account(),
        escrow_space,
        &unwrapped_tp,
        Some(&esc_seeds),
        None,
    )?;
    token_initialize_account3(
        &unwrapped_tp,
        ctx.accounts.escrow.account(),
        ctx.accounts.unwrapped_mint.account(),
        &wrap_vault_addr,
    )?;

    // 3. Create & initialize `fee_vault` PDA (Token-2022 account for `wrapped_mint`).
    let fv_bump = [ctx.bumps.fee_vault];
    let fv_seeds: [&[u8]; 3] = [WRAP_FEE_VAULT_SEED, wrap_vault_addr.as_ref(), &fv_bump];
    anchor_lang::create_account_with_signers(
        ctx.accounts.payer.account(),
        ctx.accounts.fee_vault.account(),
        fee_vault_space,
        &TOKEN_2022_PROGRAM_ID,
        Some(&fv_seeds),
        None,
    )?;
    token_initialize_account3(
        &TOKEN_2022_PROGRAM_ID,
        ctx.accounts.fee_vault.account(),
        ctx.accounts.wrapped_mint.account(),
        &wrap_vault_addr,
    )?;

    // 4. Create & initialize `protocol_fee_treasury` PDA (for `unwrapped_mint`).
    let tr_bump = [ctx.bumps.protocol_fee_treasury];
    let tr_seeds: [&[u8]; 3] = [WRAP_TREASURY_SEED, wrap_vault_addr.as_ref(), &tr_bump];
    anchor_lang::create_account_with_signers(
        ctx.accounts.payer.account(),
        ctx.accounts.protocol_fee_treasury.account(),
        escrow_space,
        &unwrapped_tp,
        Some(&tr_seeds),
        None,
    )?;
    token_initialize_account3(
        &unwrapped_tp,
        ctx.accounts.protocol_fee_treasury.account(),
        ctx.accounts.unwrapped_mint.account(),
        &wrap_vault_addr,
    )?;

    // 5. Launch fee floor enforcement & atomic burn into permanent `burnt-toroSOL` sink (#766)!
    //    When `protocol_config.launch_fee_lamports > 0`, enforces either:
    //    - Exact live `toroSOL` StakePool NAV equivalence (when `remaining[2]` is `protocol_config.torosol_stake_pool`), OR
    //    - Conservative 1:1 `toroSOL` floor (`params.launch_fee_torosol >= launch_fee_lamports`, since 1 toroSOL >= 1 SOL).
    let min_launch_fee_lamports = ctx.accounts.protocol_config.launch_fee_lamports;
    let mut has_stake_pool_in_rem = false;
    if min_launch_fee_lamports > 0 {
        let required_torosol = {
            let rem = ctx.remaining_accounts();
            let expected_sp = ctx.accounts.protocol_config.torosol_stake_pool;
            let expected_sp_prog = ctx.accounts.protocol_config.torosol_stake_pool_program;
            if rem.len() >= 3
                && wrap_addr_eq(rem[2].address(), &expected_sp)
                && rem[2].owned_by(&expected_sp_prog)
            {
                has_stake_pool_in_rem = true;
                let sp_data = rem[2].try_borrow()?;
                let sp = ParsedStakePool::parse(&sp_data).map_err(|_| ToroError::InvalidStakePool)?;
                if sp.total_lamports == 0 || sp.pool_token_supply == 0 {
                    min_launch_fee_lamports
                } else {
                    mul_div_ceil(
                        min_launch_fee_lamports,
                        u128::from(sp.pool_token_supply),
                        u128::from(sp.total_lamports),
                    )
                    .map_err(|_| ToroError::MathOverflow)?
                }
            } else {
                min_launch_fee_lamports
            }
        };
        require!(
            params.launch_fee_torosol >= required_torosol,
            ToroError::InsufficientLaunchFee
        );
    }

    let mut launch_torosol_burned = 0u64;
    if params.launch_fee_torosol > 0 {
        let (mut payer_torosol, mut torosol_mint) = {
            let remaining = ctx.remaining_accounts();
            require!(remaining.len() >= 2, ToroError::MissingSinkAccounts);
            (remaining[0], remaining[1])
        };
        let torosol_mint_expected = ctx.accounts.protocol_config.torosol_mint;
        require!(
            wrap_addr_eq(torosol_mint.address(), &torosol_mint_expected),
            ToroError::MustPairWithToroSol
        );
        let _ = read_parsed_token_account(
            &payer_torosol,
            &TOKEN_2022_PROGRAM_ID,
            &torosol_mint_expected,
        )?;
        cpi_burn(
            &TOKEN_2022_PROGRAM_ID,
            CpiHandle::writable(&mut payer_torosol),
            CpiHandle::writable(&mut torosol_mint),
            ctx.accounts.payer.to_cpi_handle(),
            params.launch_fee_torosol,
            &[],
        )?;
        launch_torosol_burned = params.launch_fee_torosol;
        ctx.accounts.protocol_config.total_torosol_burned = ctx
            .accounts
            .protocol_config
            .total_torosol_burned
            .saturating_add(launch_torosol_burned);
        let sink_ev = ToroSolBurnedToSink {
            funder: creator_addr,
            sol_lamports: 0,
            torosol_burned: launch_torosol_burned,
            total_torosol_burned: ctx.accounts.protocol_config.total_torosol_burned,
            source_tag: SINK_SOURCE_LAUNCH_FEE,
        };
        crate::cpi::emit_both(
            ctx.accounts.event_authority.account(),
            ctx.bumps.event_authority,
            &sink_ev,
        )?;
    }

    let unwrapped_mint_addr = *ctx.accounts.unwrapped_mint.address();
    let wrapped_mint_addr = *ctx.accounts.wrapped_mint.address();
    let escrow_addr = *ctx.accounts.escrow.address();
    let fee_vault_addr = *ctx.accounts.fee_vault.address();
    let treasury_addr = *ctx.accounts.protocol_fee_treasury.address();

    // Auto-detect recursive PR #694 wrapping ("Shield Stacking", `#781`) if caller passes the
    // verified parent `WrapVault` PDA in `remaining_accounts`, and resolve optional `creator_fee_account`.
    let scan_start = if params.launch_fee_torosol > 0 {
        if has_stake_pool_in_rem { 3 } else { 2 }
    } else {
        0
    };
    let (creator_fee_account, wrap_depth) = {
        let rem = ctx.remaining_accounts();
        let mut found_creator_ata = Address::default();
        let mut detected_depth: u8 = 1;
        for acc in rem.iter().skip(scan_start) {
            if acc.owned_by(&crate::ID) {
                let data = acc.try_borrow()?;
                if data.len() == 8 + core::mem::size_of::<WrapVault>()
                    && &data[..8] == WrapVault::DISCRIMINATOR
                {
                    let parent: &WrapVault = bytemuck::from_bytes(&data[8..]);
                    if wrap_addr_eq(&parent.wrapped_mint, &unwrapped_mint_addr) {
                        detected_depth = parent.wrap_depth.max(1).saturating_add(1);
                        continue;
                    }
                }
                continue;
            }
            if wrap_addr_eq(&found_creator_ata, &Address::default()) {
                found_creator_ata = *acc.address();
            }
        }
        (found_creator_ata, detected_depth)
    };

    // 6. Persist `WrapVault` Pod state & increment protocol launch/wrap counters!
    let v = &mut *ctx.accounts.wrap_vault;
    v.unwrapped_mint = unwrapped_mint_addr;
    v.unwrapped_token_program = unwrapped_tp;
    v.wrapped_mint = wrapped_mint_addr;
    v.escrow = escrow_addr;
    v.fee_vault = fee_vault_addr;
    v.protocol_fee_treasury = treasury_addr;
    v.creator = if mode == FeeLeverMode::AutoTwap {
        Address::default()
    } else {
        creator_addr
    };
    v.creator_fee_account = creator_fee_account;
    v.managed_pair = Address::default();
    v.vault_id = vault_id;
    v.max_fee = max_fee;
    v.min_initial_wrap = default_min_initial_wrap(unwrapped_mint_info.decimals);
    v.min_harvest_threshold = if params.min_harvest_threshold == 0 {
        DEFAULT_MIN_HARVEST_THRESHOLD
    } else {
        params.min_harvest_threshold
    };
    v.total_wrapped_burned = 0;
    v.total_torosol_burned = launch_torosol_burned;
    v.total_protocol_fees_unwrapped = 0;
    v.total_referral_wrapped = 0;
    v.total_creator_harvested = 0;
    v.total_slot_ref_fees = 0;
    v.total_unwrap_fees_retained = 0;
    v.total_keeper_tips_paid = 0;
    v.auction_start_ts = clock.unix_timestamp;
    v.auction_duration_secs = auction_duration_secs;
    v.auction_start_price_torosol = auction_start_price_torosol;
    v.auction_min_torosol_bid = auction_min_torosol_bid;
    v.transfer_fee_lever = transfer_fee_lever;
    v.unwrap_fee_lever = unwrap_fee_lever;
    v.referral_fee_lever = referral_fee_lever;
    v.slot_ref_config = slot_ref_config;
    v.twap_ring = twap_ring;
    v.protocol_fee_bps = protocol_fee_bps;
    v.crank_tip_bps = params.crank_tip_bps;
    v.creator_harvest_bps = params.creator_harvest_bps;
    v.burn_share_bps = burn_share_bps;
    v.aggro_preset = params.aggro_preset;
    v.enable_transfer_hook = params.enable_transfer_hook;
    v.unwrapped_decimals = unwrapped_mint_info.decimals;
    v.bump = ctx.bumps.wrap_vault;
    v.wrapped_mint_bump = ctx.bumps.wrapped_mint;
    v.escrow_bump = ctx.bumps.escrow;
    v.fee_vault_bump = ctx.bumps.fee_vault;
    v.treasury_bump = ctx.bumps.protocol_fee_treasury;
    v.wrap_depth = wrap_depth;
    v.wrap_fee_flags = wrap_fee_flags;
    v.wrap_fee_bps = wrap_fee_bps;
    v.wrap_fee_min_bps = wrap_fee_min_bps;
    v.wrap_fee_max_bps = wrap_fee_max_bps;

    ctx.accounts.protocol_config.total_launches =
        ctx.accounts.protocol_config.total_launches.saturating_add(1);
    ctx.accounts.protocol_config.total_wraps =
        ctx.accounts.protocol_config.total_wraps.saturating_add(1);

    let ev = WrappedMintCreated {
        wrap_vault: wrap_vault_addr,
        unwrapped_mint: unwrapped_mint_addr,
        wrapped_mint: wrapped_mint_addr,
        escrow: escrow_addr,
        creator: v.creator,
        vault_id,
        transfer_fee_bps: v.transfer_fee_lever.current_bps,
        unwrap_fee_bps: v.unwrap_fee_lever.current_bps,
        wrap_referral_bps: v.referral_fee_lever.current_bps,
        protocol_fee_bps,
        creator_harvest_bps: params.creator_harvest_bps,
        aggro_preset: params.aggro_preset,
        fee_lever_mode: params.fee_lever_mode,
        enable_transfer_hook: params.enable_transfer_hook,
        launch_torosol_burned,
        wrap_depth,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

/// Validates an `ActorRefCounter` PDA passed via `remaining_accounts` (`#766`):
/// - Checks owner `== crate::ID`, `is_writable()`, exact PDA `derive_actor_ref_pda`,
///   exact byte length, AND exact 8-byte Anchor `ActorRefCounter::DISCRIMINATOR`.
/// - When `required == true` (PR #1508 enabled on vault), omitting or passing an invalid
///   account fails unconditionally so bots can NEVER bypass `SlotReferenceFee`!
fn load_validated_actor_ref(
    rem_actor: Option<AccountView>,
    wrap_vault_addr: &Address,
    user_addr: &Address,
    required: bool,
) -> Result<Option<ActorRefState>> {
    let acc = match rem_actor {
        Some(acc) => acc,
        None => {
            if required {
                return Err(ToroError::MissingSinkAccounts.into());
            }
            return Ok(None);
        }
    };
    if !required && !acc.owned_by(&crate::ID) {
        return Ok(None);
    }
    require!(acc.owned_by(&crate::ID), ToroError::InvalidAccountOwner);
    require!(acc.is_writable(), ToroError::Unauthorized);
    let (expected_pda, _) = derive_actor_ref_pda(wrap_vault_addr, user_addr);
    require!(
        wrap_addr_eq(acc.address(), &expected_pda),
        ToroError::Unauthorized
    );
    let data = acc.try_borrow()?;
    require!(
        data.len() == 8 + core::mem::size_of::<ActorRefCounter>()
            && &data[..8] == ActorRefCounter::DISCRIMINATOR,
        ToroError::InvalidAccountOwner
    );
    let rec: &ActorRefCounter = bytemuck::from_bytes(&data[8..]);
    Ok(Some(rec.state))
}

pub fn handle_wrap(
    ctx: &mut Context<WrapTokens>,
    amount: u64,
    min_wrapped_out: u64,
) -> Result<()> {
    require!(
        wrap_addr_eq(
            ctx.accounts.token_2022_program.address(),
            &TOKEN_2022_PROGRAM_ID
        ),
        ToroError::InvalidTokenProgram
    );
    let clock = Clock::get()?;
    let unwrapped_tp = *ctx.accounts.unwrapped_token_program.address();
    let wrap_vault_addr = *ctx.accounts.wrap_vault.account().address();
    let user_addr = *ctx.accounts.user_authority.address();
    let user_wrapped_addr = *ctx.accounts.user_wrapped_ata.address();
    let slot_ref_enabled = ctx.accounts.wrap_vault.slot_ref_config.is_enabled();

    let (rem_ref, mut rem_actor, rem_treasury, rem_proto_cfg) = {
        let rem = ctx.remaining_accounts();
        (
            rem.first().copied(),
            rem.get(1).copied(),
            rem.get(2).copied(),
            rem.get(3).copied(),
        )
    };
    // Optional live `ProtocolConfig` sync at `remaining[3]` (`#1010` v2.2; zero breaking account drift!).
    if let Some(pc_acc) = rem_proto_cfg {
        let (expected_pc, _) = Address::find_program_address(&[PROTOCOL_CONFIG_SEED], &crate::ID);
        if wrap_addr_eq(pc_acc.address(), &expected_pc) && pc_acc.owned_by(&crate::ID) {
            if let Ok(pc_data) = pc_acc.try_borrow() {
                if pc_data.len() == 8 + core::mem::size_of::<ProtocolConfig>()
                    && &pc_data[..8] == ProtocolConfig::DISCRIMINATOR
                {
                    let pc: &ProtocolConfig = bytemuck::from_bytes(&pc_data[8..]);
                    ctx.accounts.wrap_vault.protocol_fee_bps =
                        pc.protocol_fee_bps.min(MAX_PROTOCOL_FEE_BPS);
                }
            }
        }
    }

    let (referrer_view, referrer_addr) = match rem_ref {
        Some(acc) if !wrap_addr_eq(acc.address(), &user_wrapped_addr) => {
            let addr = *acc.address();
            (Some(acc), addr)
        }
        _ => (None, Address::default()),
    };

    let mut actor_state_copy =
        load_validated_actor_ref(rem_actor, &wrap_vault_addr, &user_addr, slot_ref_enabled)?;
    let has_actor_ref = actor_state_copy.is_some();

    let outcome = wrap_internal(
        &mut ctx.accounts.wrap_vault,
        None,
        *ctx.accounts.user_authority.account(),
        *ctx.accounts.user_unwrapped_ata.account(),
        *ctx.accounts.user_wrapped_ata.account(),
        referrer_view,
        *ctx.accounts.unwrapped_mint.account(),
        *ctx.accounts.wrapped_mint.account(),
        *ctx.accounts.escrow.account(),
        rem_treasury,
        &unwrapped_tp,
        actor_state_copy.as_mut(),
        amount,
        min_wrapped_out,
        clock.unix_timestamp,
        clock.slot,
    )?;

    if has_actor_ref {
        if let (Some(acc), Some(updated_state)) = (rem_actor.as_mut(), actor_state_copy) {
            let mut data = acc.try_borrow_mut()?;
            let rec: &mut ActorRefCounter = bytemuck::from_bytes_mut(&mut data[8..]);
            rec.state = updated_state;
        }
    }

    if outcome.slot_ref_torosol_burned > 0 {
        let sink_ev = ToroSolBurnedToSink {
            funder: user_addr,
            sol_lamports: 0,
            torosol_burned: outcome.slot_ref_torosol_burned,
            total_torosol_burned: ctx.accounts.wrap_vault.total_torosol_burned,
            source_tag: SINK_SOURCE_SLOT_REF_FEE,
        };
        crate::cpi::emit_both(
            ctx.accounts.event_authority.account(),
            ctx.bumps.event_authority,
            &sink_ev,
        )?;
    }

    let ev = TokensWrapped {
        wrap_vault: wrap_vault_addr,
        wrapped_mint: ctx.accounts.wrap_vault.wrapped_mint,
        user: user_addr,
        referrer: referrer_addr,
        actual_in: outcome.actual_in,
        user_wrapped_out: outcome.user_wrapped_out,
        referrer_wrapped_out: outcome.referrer_wrapped_out,
        slot_ref_fee_taken: outcome.slot_ref_fee_taken,
        escrow_after: outcome.escrow_after,
        supply_after: outcome.supply_after,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

pub fn handle_unwrap(
    ctx: &mut Context<UnwrapTokens>,
    amount: u64,
    min_unwrapped_out: u64,
) -> Result<()> {
    require!(
        wrap_addr_eq(
            ctx.accounts.token_2022_program.address(),
            &TOKEN_2022_PROGRAM_ID
        ),
        ToroError::InvalidTokenProgram
    );
    let clock = Clock::get()?;
    let unwrapped_tp = *ctx.accounts.unwrapped_token_program.address();
    let wrap_vault_addr = *ctx.accounts.wrap_vault.account().address();
    let user_addr = *ctx.accounts.user_authority.address();
    let slot_ref_enabled = ctx.accounts.wrap_vault.slot_ref_config.is_enabled();

    let mut rem_actor = ctx.remaining_accounts().first().copied();
    let mut actor_state_copy =
        load_validated_actor_ref(rem_actor, &wrap_vault_addr, &user_addr, slot_ref_enabled)?;
    let has_actor_ref = actor_state_copy.is_some();

    let outcome = unwrap_internal(
        &mut ctx.accounts.wrap_vault,
        *ctx.accounts.user_authority.account(),
        *ctx.accounts.user_wrapped_ata.account(),
        *ctx.accounts.user_unwrapped_ata.account(),
        *ctx.accounts.unwrapped_mint.account(),
        *ctx.accounts.wrapped_mint.account(),
        *ctx.accounts.escrow.account(),
        &unwrapped_tp,
        actor_state_copy.as_mut(),
        amount,
        min_unwrapped_out,
        clock.unix_timestamp,
        clock.slot,
    )?;

    if has_actor_ref {
        if let (Some(acc), Some(updated_state)) = (rem_actor.as_mut(), actor_state_copy) {
            let mut data = acc.try_borrow_mut()?;
            let rec: &mut ActorRefCounter = bytemuck::from_bytes_mut(&mut data[8..]);
            rec.state = updated_state;
        }
    }

    let ev = TokensUnwrapped {
        wrap_vault: wrap_vault_addr,
        wrapped_mint: ctx.accounts.wrap_vault.wrapped_mint,
        user: user_addr,
        wrapped_burned: amount,
        gross_unwrapped: outcome.gross_unwrapped,
        actual_unwrapped_out: outcome.actual_unwrapped_out,
        retained_fee_unwrapped: outcome.retained_fee_unwrapped,
        slot_ref_fee_bps: outcome.slot_ref_fee_bps,
        escrow_after: outcome.escrow_after,
        supply_after: outcome.supply_after,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

pub fn handle_crank_harvest_and_burn(ctx: &mut Context<CrankHarvestAndBurn>) -> Result<()> {
    let (
        unwrapped_tp,
        unwrapped_mint_key,
        wrapped_mint_key,
        unwrapped_decimals,
        vault_id_le,
        bump_slice,
        min_harvest_threshold,
        crank_tip_bps,
        creator_harvest_bps,
        creator_fee_account,
        protocol_fee_bps,
        stored_burn_share_bps,
        stored_managed_pair,
        auction_start_ts,
        auction_duration_secs,
    ) = {
        let v = &*ctx.accounts.wrap_vault;
        require!(
            wrap_addr_eq(ctx.accounts.unwrapped_mint.address(), &v.unwrapped_mint)
                && wrap_addr_eq(ctx.accounts.wrapped_mint.address(), &v.wrapped_mint),
            ToroError::InvalidMint
        );
        require!(
            wrap_addr_eq(ctx.accounts.escrow.address(), &v.escrow)
                && wrap_addr_eq(ctx.accounts.fee_vault.address(), &v.fee_vault)
                && wrap_addr_eq(
                    ctx.accounts.protocol_fee_treasury.address(),
                    &v.protocol_fee_treasury
                ),
            ToroError::InvalidTokenAccount
        );
        require!(
            wrap_addr_eq(
                ctx.accounts.unwrapped_token_program.address(),
                &v.unwrapped_token_program
            ) && wrap_addr_eq(
                ctx.accounts.token_2022_program.address(),
                &TOKEN_2022_PROGRAM_ID
            ),
            ToroError::InvalidTokenProgram
        );
        (
            v.unwrapped_token_program,
            v.unwrapped_mint,
            v.wrapped_mint,
            v.unwrapped_decimals,
            v.vault_id.to_le_bytes(),
            [v.bump],
            v.min_harvest_threshold,
            v.crank_tip_bps,
            v.creator_harvest_bps,
            v.creator_fee_account,
            // Dynamically read LIVE `ProtocolConfig.protocol_fee_bps` (`#1010` v2.2) — never frozen
            // at vault creation when `ProtocolConfig` updates via TWAP crank or governance!
            ctx.accounts.protocol_config.protocol_fee_bps.min(MAX_PROTOCOL_FEE_BPS),
            v.burn_share_bps,
            v.managed_pair,
            v.auction_start_ts,
            v.auction_duration_secs,
        )
    };

    let clock = Clock::get()?;
    let vault_seeds: [&[u8]; 4] = [
        WRAP_VAULT_SEED,
        unwrapped_mint_key.as_ref(),
        &vault_id_le,
        &bump_slice,
    ];
    let vault_signers: [&[&[u8]]; 1] = [&vault_seeds];

    // 1. Detect optional trailing `(ManagedPair, managed_pair_wrapped_ata)` pair in
    //    `remaining_accounts` (#924 P2-1), preserving 100% backward compatibility when omitted!
    //    Accepts `[...sources..., managed_pair, pair_wrapped_ata]` (canonical) or
    //    `[...sources..., pair_wrapped_ata, managed_pair]`.
    let (expected_managed_pair, _) = Address::find_program_address(
        &[MANAGED_PAIR_SEED, wrapped_mint_key.as_ref()],
        &crate::ID,
    );
    let fee_vault_key = *ctx.accounts.fee_vault.address();
    let escrow_key = *ctx.accounts.escrow.address();

    let (harvest_end, mut opt_managed_pair, mut opt_pair_ata) = {
        let rem = ctx.remaining_accounts();
        let len = rem.len();
        if len >= 2 && wrap_addr_eq(rem[len - 2].address(), &expected_managed_pair) {
            if rem[len - 2].owned_by(&crate::ID) {
                (len - 2, Some(rem[len - 2]), Some(rem[len - 1]))
            } else {
                // Uninitialized ManagedPair PDA passed speculatively before disc 20 bootstrap
                (len - 2, None, None)
            }
        } else if len >= 1 && wrap_addr_eq(rem[len - 1].address(), &expected_managed_pair)
        {
            if rem[len - 1].owned_by(&crate::ID) {
                require!(len >= 2, ToroError::InvalidTokenAccount);
                (len - 2, Some(rem[len - 1]), Some(rem[len - 2]))
            } else {
                (len - 1, None, None)
            }
        } else {
            (len, None, None)
        }
    };

    if !wrap_addr_eq(&stored_managed_pair, &Address::default())
        && (opt_managed_pair.is_none() || opt_pair_ata.is_none())
    {
        return Err(ToroError::Unauthorized.into());
    }

    if let (Some(mp_view), Some(pair_ata_view)) = (opt_managed_pair, opt_pair_ata) {
        require!(mp_view.is_writable() && pair_ata_view.is_writable(), ToroError::Unauthorized);
        if !wrap_addr_eq(&stored_managed_pair, &Address::default()) {
            require!(
                wrap_addr_eq(&stored_managed_pair, &expected_managed_pair),
                ToroError::Unauthorized
            );
        }
        let expected_pair_ata = {
            let mp_data = mp_view.try_borrow()?;
            require!(
                mp_data.len() == 8 + core::mem::size_of::<crate::liq_manager::ManagedPair>()
                    && &mp_data[0..8] == crate::liq_manager::ManagedPair::DISCRIMINATOR,
                ToroError::InvalidAccountOwner
            );
            let mp: &crate::liq_manager::ManagedPair = bytemuck::try_from_bytes(&mp_data[8..])
                .map_err(|_| ToroError::InvalidAccountOwner)?;
            require!(
                wrap_addr_eq(&mp.asset_mint, &wrapped_mint_key),
                ToroError::InvalidMint
            );
            mp.pair_asset_ata
        };
        require!(
            wrap_addr_eq(pair_ata_view.address(), &expected_pair_ata)
                && !wrap_addr_eq(pair_ata_view.address(), &fee_vault_key)
                && !wrap_addr_eq(pair_ata_view.address(), &escrow_key),
            ToroError::InvalidTokenAccount
        );
        let _ = crate::cpi::verify_pda_token_account(
            &pair_ata_view,
            &wrapped_mint_key,
            &expected_managed_pair,
            &TOKEN_2022_PROGRAM_ID,
        )?;
    }

    // Harvest withheld T22 fees from all caller-supplied source accounts in ONE CPI (+ pair ATA if withheld).
    if harvest_end > 0 {
        let rem = ctx.remaining_accounts();
        crate::cpi::harvest_withheld_tokens_to_mint(
            ctx.accounts.wrapped_mint.account(),
            &rem[..harvest_end],
        )?;
    }
    if let Some(pair_ata_view) = opt_pair_ata {
        let pair_info =
            read_parsed_token_account(&pair_ata_view, &TOKEN_2022_PROGRAM_ID, &wrapped_mint_key)?;
        if pair_info.withheld_amount > 0 {
            crate::cpi::harvest_withheld_tokens_to_mint(
                ctx.accounts.wrapped_mint.account(),
                &[pair_ata_view],
            )?;
        }
    }

    // 2. Withdraw all withheld T22 fees from `wrapped_mint` into `fee_vault` (0% fee!).
    cpi_t22_withdraw_withheld_from_mint(
        ctx.accounts.wrapped_mint.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.fee_vault.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.wrap_vault.to_cpi_handle(),
        &vault_signers,
    )?;

    let available = read_parsed_token_account(
        ctx.accounts.fee_vault.account(),
        &TOKEN_2022_PROGRAM_ID,
        &wrapped_mint_key,
    )?
    .amount;
    require!(available > 0, ToroError::ZeroAmount);

    // 3. Snapshot PRE-BURN reserve & supply!
    let escrow_before =
        read_parsed_token_account(ctx.accounts.escrow.account(), &unwrapped_tp, &unwrapped_mint_key)?
            .amount;
    let supply_before =
        read_parsed_mint(ctx.accounts.wrapped_mint.account(), &TOKEN_2022_PROGRAM_ID)?.supply;
    require!(supply_before > available, ToroError::MathOverflow);

    // 4. Compute #709 + #924 waterfall:
    //    - When `ManagedPair` + `managed_pair_wrapped_ata` are verified: honor `v.burn_share_bps`
    //      (clamped `5000..=9000`, default `6000` Burn / `4000` Auto-LP)!
    //    - Fallback to `100%` Burn (`10_000 / 0`) ONLY when no `ManagedPair` is passed yet!
    //    Keeper tip ONLY pays when `available >= min_harvest_threshold` AND valid cranker ATA provided (#730).
    let cranker_wants_tip = !wrap_addr_eq(
        ctx.accounts.cranker_wrapped_ata.address(),
        ctx.accounts.fee_vault.address(),
    ) && available >= min_harvest_threshold;
    let eff_tip_bps = if cranker_wants_tip { crank_tip_bps } else { 0 };

    // Anti-bypass + anti-DoS creator cut:
    // If creator configured `creator_harvest_bps > 0` and a `creator_fee_account`, cranker MUST
    // pass that exact account (preventing griefing bypass), while gracefully skipping payout if
    // the creator ATA is not yet initialized / closed (preventing permissionless crank DoS).
    let creator_wants_cut = if creator_harvest_bps > 0
        && !wrap_addr_eq(&creator_fee_account, &Address::default())
    {
        require!(
            wrap_addr_eq(
                ctx.accounts.creator_fee_ata.address(),
                &creator_fee_account,
            ),
            ToroError::InvalidTokenAccount
        );
        !wrap_addr_eq(
            ctx.accounts.creator_fee_ata.address(),
            ctx.accounts.fee_vault.address(),
        ) && read_parsed_token_account(
            ctx.accounts.creator_fee_ata.account(),
            &TOKEN_2022_PROGRAM_ID,
            &wrapped_mint_key,
        )
        .map(|a| a.state == 1)
        .unwrap_or(false)
    } else {
        false
    };
    let eff_creator_bps = if creator_wants_cut {
        creator_harvest_bps
    } else {
        0
    };

    let (eff_burn_bps, eff_add_liq_bps) = if opt_managed_pair.is_some() {
        let burn_bps = stored_burn_share_bps.clamp(MIN_BURN_SHARE_BPS, MAX_WRAP_BURN_SHARE_BPS);
        (burn_bps, 10_000u16.saturating_sub(burn_bps))
    } else {
        (10_000u16, 0u16)
    };

    // Cap live protocol fee against `MAX_WATERFALL_TOP_CUT_BPS` so >= 60% ALWAYS flows to burn/LP!
    let eff_protocol_fee_bps = protocol_fee_bps.min(
        MAX_WATERFALL_TOP_CUT_BPS
            .saturating_sub(eff_tip_bps)
            .saturating_sub(eff_creator_bps),
    );

    let wf = compute_fee_waterfall(
        available,
        eff_protocol_fee_bps,
        eff_tip_bps,
        eff_creator_bps,
        eff_burn_bps,
        eff_add_liq_bps,
    )
    .map_err(|_| ToroError::MathOverflow)?;

    // Strict #730 security cap check: keeper tip can NEVER exceed MAX_WRAP_CRANK_TIP_BPS of harvested surplus!
    let max_allowed_tip =
        bps_mul_floor(available, MAX_WRAP_CRANK_TIP_BPS).map_err(|_| ToroError::MathOverflow)?;
    require!(wf.crank_tip <= max_allowed_tip, ToroError::InvalidBps);

    // 5. Compute `protocol_unwrapped` at PRE-BURN `(escrow_before, supply_before)` rate
    //    so the protocol cut NEVER steals the holder burn appreciation!
    let protocol_unwrapped = if wf.protocol_fee > 0 && escrow_before > 0 {
        mul_div_floor(
            wf.protocol_fee,
            u128::from(escrow_before),
            u128::from(supply_before),
        )
        .map_err(|_| ToroError::MathOverflow)?
    } else {
        0
    };

    // 6. Burn `wf.burn_amount + wf.protocol_fee` wrapped T22 in ONE zero-fee Burn CPI!
    let total_wrapped_to_burn = wf
        .burn_amount
        .checked_add(wf.protocol_fee)
        .ok_or(ToroError::MathOverflow)?;
    if total_wrapped_to_burn > 0 {
        cpi_burn(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.fee_vault.try_to_cpi_handle_mut()?.into(),
            ctx.accounts.wrapped_mint.try_to_cpi_handle_mut()?.into(),
            ctx.accounts.wrap_vault.to_cpi_handle(),
            total_wrapped_to_burn,
            &vault_signers,
        )?;
    }

    // 7. Transfer optional cranker tip, creator harvest cut, AND 40% Auto-LP slice strictly from `fee_vault`!
    if wf.crank_tip > 0 {
        let _ = read_parsed_token_account(
            ctx.accounts.cranker_wrapped_ata.account(),
            &TOKEN_2022_PROGRAM_ID,
            &wrapped_mint_key,
        )?;
        cpi_transfer_checked(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.fee_vault.try_to_cpi_handle_mut()?.into(),
            ctx.accounts.wrapped_mint.to_cpi_handle(),
            ctx.accounts.cranker_wrapped_ata.try_to_cpi_handle_mut()?.into(),
            ctx.accounts.wrap_vault.to_cpi_handle(),
            wf.crank_tip,
            unwrapped_decimals,
            &vault_signers,
        )?;
    }
    if wf.creator_share > 0 {
        let _ = read_parsed_token_account(
            ctx.accounts.creator_fee_ata.account(),
            &TOKEN_2022_PROGRAM_ID,
            &wrapped_mint_key,
        )?;
        cpi_transfer_checked(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.fee_vault.try_to_cpi_handle_mut()?.into(),
            ctx.accounts.wrapped_mint.to_cpi_handle(),
            ctx.accounts.creator_fee_ata.try_to_cpi_handle_mut()?.into(),
            ctx.accounts.wrap_vault.to_cpi_handle(),
            wf.creator_share,
            unwrapped_decimals,
            &vault_signers,
        )?;
    }
    // 7b. 40% Auto-LP share -> strictly PDA-to-PDA into 0-custody ManagedPair vault,
    //     measuring exact net-of-T22-transfer-fee delta and crediting `pending_add_liq_asset` (#924 P2-1)!
    let mut actual_add_liq_received = 0u64;
    if wf.add_liq_amount > 0 {
        if let Some(ref mut pair_ata_view) = opt_pair_ata {
            let pair_ata_before = crate::cpi::read_token_balance(pair_ata_view)?;
            cpi_transfer_checked(
                &TOKEN_2022_PROGRAM_ID,
                ctx.accounts.fee_vault.try_to_cpi_handle_mut()?.into(),
                ctx.accounts.wrapped_mint.to_cpi_handle(),
                CpiHandle::writable(pair_ata_view),
                ctx.accounts.wrap_vault.to_cpi_handle(),
                wf.add_liq_amount,
                unwrapped_decimals,
                &vault_signers,
            )?;
            let pair_ata_after = crate::cpi::read_token_balance(pair_ata_view)?;
            actual_add_liq_received = pair_ata_after
                .checked_sub(pair_ata_before)
                .ok_or(ToroError::MathOverflow)?;
        }
    }
    if let Some(ref mut mp_view) = opt_managed_pair {
        let mut mp_data = mp_view.try_borrow_mut()?;
        let mp: &mut crate::liq_manager::ManagedPair =
            bytemuck::try_from_bytes_mut(&mut mp_data[8..])
                .map_err(|_| ToroError::InvalidAccountOwner)?;
        mp.pending_add_liq_asset = mp
            .pending_add_liq_asset
            .saturating_add(actual_add_liq_received);
    }

    // 8. Route `protocol_unwrapped` -> direct `burnt-toroSOL` burn if underlying IS `toroSOL`,
    //    else stage in `protocol_fee_treasury` (for `flush_wsol_protocol_fees` or Dutch auction!).
    let mut torosol_burned = 0u64;
    let mut reset_auction_ts = false;
    let mut treasury_before_for_reset = 0u64;
    if protocol_unwrapped > 0 {
        let canonical_torosol = ctx.accounts.protocol_config.torosol_mint;
        if wrap_addr_eq(&unwrapped_mint_key, &canonical_torosol) {
            cpi_burn(
                &TOKEN_2022_PROGRAM_ID,
                ctx.accounts.escrow.try_to_cpi_handle_mut()?.into(),
                ctx.accounts.unwrapped_mint.try_to_cpi_handle_mut()?.into(),
                ctx.accounts.wrap_vault.to_cpi_handle(),
                protocol_unwrapped,
                &vault_signers,
            )?;
            torosol_burned = protocol_unwrapped;
            ctx.accounts.protocol_config.total_torosol_burned = ctx
                .accounts
                .protocol_config
                .total_torosol_burned
                .saturating_add(torosol_burned);
            let sink_ev = ToroSolBurnedToSink {
                funder: *ctx.accounts.cranker.address(),
                sol_lamports: 0,
                torosol_burned,
                total_torosol_burned: ctx.accounts.protocol_config.total_torosol_burned,
                source_tag: SINK_SOURCE_WRAP_CRANK,
            };
            crate::cpi::emit_both(
                ctx.accounts.event_authority.account(),
                ctx.bumps.event_authority,
                &sink_ev,
            )?;
        } else {
            let treasury_before = read_parsed_token_account(
                ctx.accounts.protocol_fee_treasury.account(),
                &unwrapped_tp,
                &unwrapped_mint_key,
            )?
            .amount;
            cpi_transfer_checked(
                &unwrapped_tp,
                ctx.accounts.escrow.try_to_cpi_handle_mut()?.into(),
                ctx.accounts.unwrapped_mint.to_cpi_handle(),
                ctx.accounts.protocol_fee_treasury.try_to_cpi_handle_mut()?.into(),
                ctx.accounts.wrap_vault.to_cpi_handle(),
                protocol_unwrapped,
                unwrapped_decimals,
                &vault_signers,
            )?;
            // Dust-proof Dutch auction clock + price floor/scale reset (#766/#969/#972).
            if treasury_before == 0
                || protocol_unwrapped >= treasury_before
                || clock.unix_timestamp
                    >= auction_start_ts.saturating_add(auction_duration_secs as i64)
            {
                reset_auction_ts = true;
                treasury_before_for_reset = treasury_before;
            }
        }
    }

    // 9. Strict post-crank PR #694 floor appreciation & 0-custody conservation assertion (#730)!
    let escrow_after =
        read_parsed_token_account(ctx.accounts.escrow.account(), &unwrapped_tp, &unwrapped_mint_key)?
            .amount;
    let supply_after =
        read_parsed_mint(ctx.accounts.wrapped_mint.account(), &TOKEN_2022_PROGRAM_ID)?.supply;
    assert_floor_monotonic(escrow_before, supply_before, escrow_after, supply_after)?;

    let nav_x64 = floor_nav_x64(escrow_after, supply_after)?;
    let vault_mut = &mut *ctx.accounts.wrap_vault;
    // Keep cached `WrapVault.protocol_fee_bps` synced with live `ProtocolConfig` (`#1010`).
    vault_mut.protocol_fee_bps = eff_protocol_fee_bps;
    vault_mut.total_wrapped_burned = vault_mut.total_wrapped_burned.saturating_add(wf.burn_amount);
    vault_mut.total_torosol_burned = vault_mut.total_torosol_burned.saturating_add(torosol_burned);
    vault_mut.total_protocol_fees_unwrapped = vault_mut
        .total_protocol_fees_unwrapped
        .saturating_add(protocol_unwrapped);
    vault_mut.total_creator_harvested = vault_mut
        .total_creator_harvested
        .saturating_add(wf.creator_share);
    vault_mut.total_keeper_tips_paid = vault_mut.total_keeper_tips_paid.saturating_add(wf.crank_tip);
    if opt_managed_pair.is_some() {
        vault_mut.managed_pair = expected_managed_pair;
    }
    let _ = record_twap_observation(
        &mut vault_mut.twap_ring,
        nav_x64,
        nav_x64,
        available,
        clock.unix_timestamp,
        clock.slot,
    );
    if reset_auction_ts {
        reset_auction_clock_and_price(
            vault_mut,
            treasury_before_for_reset,
            protocol_unwrapped,
            clock.unix_timestamp,
        );
    }

    let ev = WrappedFeesHarvestedAndBurned {
        wrap_vault: *ctx.accounts.wrap_vault.account().address(),
        wrapped_mint: wrapped_mint_key,
        cranker: *ctx.accounts.cranker.address(),
        harvested_wrapped: available,
        burned_wrapped: wf.burn_amount,
        protocol_unwrapped,
        torosol_burned,
        crank_tip_wrapped: wf.crank_tip,
        creator_wrapped: wf.creator_share,
        escrow_after,
        supply_after,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

pub fn handle_flush_wsol_protocol_fees(
    ctx: &mut Context<FlushWsolProtocolFees>,
    min_torosol_burned: u64,
) -> Result<()> {
    let v = &*ctx.accounts.wrap_vault;
    require!(
        wrap_addr_eq(&v.unwrapped_mint, &WSOL_MINT)
            && wrap_addr_eq(ctx.accounts.wsol_mint.address(), &WSOL_MINT),
        ToroError::InvalidMint
    );
    require!(
        wrap_addr_eq(
            ctx.accounts.protocol_fee_treasury.address(),
            &v.protocol_fee_treasury
        ),
        ToroError::InvalidTokenAccount
    );
    require!(
        wrap_addr_eq(ctx.accounts.token_program.address(), &TOKEN_PROGRAM_ID)
            && wrap_addr_eq(
                ctx.accounts.token_2022_program.address(),
                &TOKEN_2022_PROGRAM_ID
            ),
        ToroError::InvalidTokenProgram
    );

    // Pin & verify StakePool program, StakePool account, withdraw authority PDA, and `toroSOL` mint!
    let sp_prog = *ctx.accounts.torosol_stake_pool_program.address();
    require!(
        is_pinned_stake_pool_program(&sp_prog)
            && wrap_addr_eq(&sp_prog, &TOROSOL_STAKE_POOL_PROGRAM),
        ToroError::InvalidStakePoolProgram
    );
    let expected_pool = ctx.accounts.protocol_config.torosol_stake_pool;
    require!(
        wrap_addr_eq(ctx.accounts.torosol_stake_pool.address(), &expected_pool)
            || wrap_addr_eq(ctx.accounts.torosol_stake_pool.address(), &TOROSOL_STAKE_POOL),
        ToroError::InvalidStakePool
    );
    require!(
        ctx.accounts.torosol_stake_pool.account().owned_by(&sp_prog),
        ToroError::InvalidStakePool
    );

    let parsed_pool = {
        let sp_data = ctx.accounts.torosol_stake_pool.account().try_borrow()?;
        ParsedStakePool::parse(&sp_data).map_err(|_| ToroError::InvalidStakePool)?
    };
    let (derived_withdraw_auth, _) =
        derive_stake_pool_withdraw_authority(ctx.accounts.torosol_stake_pool.address(), &sp_prog);
    require!(
        wrap_addr_eq(
            ctx.accounts.torosol_withdraw_authority.address(),
            &derived_withdraw_auth
        ),
        ToroError::InvalidWithdrawAuthority
    );
    require!(
        wrap_addr_eq(
            ctx.accounts.torosol_reserve_stake.address(),
            &parsed_pool.reserve_stake
        ) && wrap_addr_eq(
            ctx.accounts.torosol_manager_fee_account.address(),
            &parsed_pool.manager_fee_account
        ) && wrap_addr_eq(ctx.accounts.torosol_mint.address(), &parsed_pool.pool_mint)
            && wrap_addr_eq(
                ctx.accounts.torosol_mint.address(),
                &ctx.accounts.protocol_config.torosol_mint
            ),
        ToroError::MustPairWithToroSol
    );

    let wrap_vault_addr = *ctx.accounts.wrap_vault.account().address();
    let sink_ata_info = read_parsed_token_account(
        ctx.accounts.vault_torosol_sink_ata.account(),
        &TOKEN_2022_PROGRAM_ID,
        &parsed_pool.pool_mint,
    )?;
    require!(
        wrap_addr_eq(&sink_ata_info.owner, &wrap_vault_addr)
            && !sink_ata_info.has_delegate
            && !sink_ata_info.has_close_authority,
        ToroError::CustodyViolation
    );
    let torosol_before = sink_ata_info.amount;

    let wsol_amount = read_parsed_token_account(
        ctx.accounts.protocol_fee_treasury.account(),
        &TOKEN_PROGRAM_ID,
        &WSOL_MINT,
    )?
    .amount;
    require!(wsol_amount > 0, ToroError::TreasuryEmpty);

    let vault_id_le = v.vault_id.to_le_bytes();
    let bump_slice = [v.bump];
    let vault_seeds: [&[u8]; 4] = [
        WRAP_VAULT_SEED,
        WSOL_MINT.as_ref(),
        &vault_id_le,
        &bump_slice,
    ];
    let vault_signers: [&[&[u8]]; 1] = [&vault_seeds];

    let buf_bump = [ctx.bumps.wsol_unwrap_buffer];
    let buf_seeds: [&[u8]; 3] = [WRAP_WSOL_UNWRAP_SEED, wrap_vault_addr.as_ref(), &buf_bump];
    let bridge_bump = [ctx.bumps.sol_bridge];
    let bridge_seeds: [&[u8]; 3] = [WRAP_SOL_BRIDGE_SEED, wrap_vault_addr.as_ref(), &bridge_bump];
    let bridge_signers: [&[&[u8]]; 1] = [&bridge_seeds];

    // 1. Create ephemeral wSOL buffer (rent fronted by cranker; immune to prefund griefing!),
    //    transfer wSOL into it, close it to `sol_bridge`, and refund EXACT rent fronted by `cranker`!
    let rent = Rent::get()?;
    let wsol_rent = rent.try_minimum_balance(toro_common::TOKEN_ACCOUNT_BASE_LEN)?;
    let buf_lamports_before = ctx.accounts.wsol_unwrap_buffer.account().lamports();
    let cranker_fronted = wsol_rent.saturating_sub(buf_lamports_before);
    anchor_lang::create_account_with_signers(
        ctx.accounts.cranker.account(),
        ctx.accounts.wsol_unwrap_buffer.account(),
        toro_common::TOKEN_ACCOUNT_BASE_LEN,
        &TOKEN_PROGRAM_ID,
        Some(&buf_seeds),
        None,
    )?;
    token_initialize_account3(
        &TOKEN_PROGRAM_ID,
        ctx.accounts.wsol_unwrap_buffer.account(),
        ctx.accounts.wsol_mint.account(),
        &wrap_vault_addr,
    )?;
    cpi_transfer_checked(
        &TOKEN_PROGRAM_ID,
        ctx.accounts.protocol_fee_treasury.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.wsol_mint.to_cpi_handle(),
        ctx.accounts.wsol_unwrap_buffer.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.wrap_vault.to_cpi_handle(),
        wsol_amount,
        9,
        &vault_signers,
    )?;
    cpi_close_account(
        &TOKEN_PROGRAM_ID,
        ctx.accounts.wsol_unwrap_buffer.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.sol_bridge.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.wrap_vault.to_cpi_handle(),
        &vault_signers,
    )?;
    if cranker_fronted > 0 {
        cpi_system_transfer(
            ctx.accounts.sol_bridge.try_to_cpi_handle_mut()?.into(),
            ctx.accounts.cranker.try_to_cpi_handle_mut()?.into(),
            cranker_fronted,
            &bridge_signers,
        )?;
    }

    // 2. Sweep full `sol_bridge` balance (`wsol_amount` + any unsolicited dust donations so
    //    `sol_bridge` always exits at exact 0 lamports, immune to rent-dust DoS!) into
    //    `toroSOL` StakePool -> mints `toroSOL` into `vault_torosol_sink_ata`!
    let deposit_lamports = ctx.accounts.sol_bridge.account().lamports();
    require!(deposit_lamports >= wsol_amount, ToroError::MathOverflow);
    let sink_handle: CpiHandle = ctx.accounts.vault_torosol_sink_ata.try_to_cpi_handle_mut()?.into();
    cpi_stake_pool_deposit_sol_with_slippage(
        &sp_prog,
        ctx.accounts.torosol_stake_pool.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.torosol_withdraw_authority.to_cpi_handle(),
        ctx.accounts.torosol_reserve_stake.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.sol_bridge.try_to_cpi_handle_mut()?.into(),
        sink_handle,
        ctx.accounts.torosol_manager_fee_account.try_to_cpi_handle_mut()?.into(),
        sink_handle,
        ctx.accounts.torosol_mint.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.system_program.to_cpi_handle(),
        ctx.accounts.token_2022_program.to_cpi_handle(),
        deposit_lamports,
        min_torosol_burned,
        &bridge_signers,
    )?;

    // 3. Measure exact `toroSOL` received (immune to StakePool deposit fee) & permanently BURN it!
    let torosol_after = read_parsed_token_account(
        ctx.accounts.vault_torosol_sink_ata.account(),
        &TOKEN_2022_PROGRAM_ID,
        &parsed_pool.pool_mint,
    )?
    .amount;
    let torosol_minted = torosol_after
        .checked_sub(torosol_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(torosol_minted > 0, ToroError::ZeroOutput);
    require!(
        torosol_minted >= min_torosol_burned,
        ToroError::SlippageExceeded
    );

    cpi_burn(
        &TOKEN_2022_PROGRAM_ID,
        ctx.accounts.vault_torosol_sink_ata.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.torosol_mint.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.wrap_vault.to_cpi_handle(),
        torosol_minted,
        &vault_signers,
    )?;

    ctx.accounts.protocol_config.total_torosol_burned = ctx
        .accounts
        .protocol_config
        .total_torosol_burned
        .saturating_add(torosol_minted);
    ctx.accounts.protocol_config.total_sol_burned_to_sink = ctx
        .accounts
        .protocol_config
        .total_sol_burned_to_sink
        .saturating_add(deposit_lamports);
    ctx.accounts.wrap_vault.total_torosol_burned = ctx
        .accounts
        .wrap_vault
        .total_torosol_burned
        .saturating_add(torosol_minted);

    let sink_ev = ToroSolBurnedToSink {
        funder: *ctx.accounts.cranker.address(),
        sol_lamports: deposit_lamports,
        torosol_burned: torosol_minted,
        total_torosol_burned: ctx.accounts.protocol_config.total_torosol_burned,
        source_tag: SINK_SOURCE_WRAP_CRANK,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &sink_ev,
    )?;
    let ev = WsolProtocolFeesFlushed {
        wrap_vault: wrap_vault_addr,
        cranker: *ctx.accounts.cranker.address(),
        wsol_flushed: deposit_lamports,
        torosol_burned: torosol_minted,
        total_torosol_burned: ctx.accounts.wrap_vault.total_torosol_burned,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

pub fn handle_buy_protocol_fees_with_torosol(
    ctx: &mut Context<BuyProtocolFeesWithToroSol>,
    max_torosol_in: u64,
    min_tokens_out: u64,
) -> Result<()> {
    let v = &*ctx.accounts.wrap_vault;
    let canonical_torosol = ctx.accounts.protocol_config.torosol_mint;
    require!(
        wrap_addr_eq(ctx.accounts.unwrapped_mint.address(), &v.unwrapped_mint)
            && wrap_addr_eq(ctx.accounts.torosol_mint.address(), &canonical_torosol),
        ToroError::InvalidMint
    );
    require!(
        wrap_addr_eq(
            ctx.accounts.protocol_fee_treasury.address(),
            &v.protocol_fee_treasury
        ),
        ToroError::InvalidTokenAccount
    );
    require!(
        wrap_addr_eq(
            ctx.accounts.unwrapped_token_program.address(),
            &v.unwrapped_token_program
        ) && wrap_addr_eq(
            ctx.accounts.token_2022_program.address(),
            &TOKEN_2022_PROGRAM_ID
        ),
        ToroError::InvalidTokenProgram
    );
    require!(
        !wrap_addr_eq(
            ctx.accounts.buyer_unwrapped_ata.address(),
            ctx.accounts.protocol_fee_treasury.address()
        ),
        ToroError::DuplicateAccount
    );

    let unwrapped_tp = v.unwrapped_token_program;
    let unwrapped_mint_key = v.unwrapped_mint;
    let unwrapped_decimals = v.unwrapped_decimals;

    let treasury_amount = read_parsed_token_account(
        ctx.accounts.protocol_fee_treasury.account(),
        &unwrapped_tp,
        &unwrapped_mint_key,
    )?
    .amount;
    require!(treasury_amount > 0, ToroError::TreasuryEmpty);

    let buyer_unwrapped_before = read_parsed_token_account(
        ctx.accounts.buyer_unwrapped_ata.account(),
        &unwrapped_tp,
        &unwrapped_mint_key,
    )?
    .amount;
    let _buyer_torosol = read_parsed_token_account(
        ctx.accounts.buyer_torosol_ata.account(),
        &TOKEN_2022_PROGRAM_ID,
        &canonical_torosol,
    )?;

    let clock = Clock::get()?;
    let required_torosol = current_auction_price_torosol(
        v.auction_start_price_torosol,
        v.auction_min_torosol_bid,
        v.auction_start_ts,
        v.auction_duration_secs,
        clock.unix_timestamp,
    )?;
    require!(required_torosol > 0, ToroError::ZeroOutput);
    require!(required_torosol <= max_torosol_in, ToroError::AuctionPriceTooHigh);

    // 1. Immediately BURN `required_torosol` of buyer's `toroSOL` into permanent `burnt-toroSOL` sink!
    cpi_burn(
        &TOKEN_2022_PROGRAM_ID,
        ctx.accounts.buyer_torosol_ata.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.torosol_mint.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.buyer.to_cpi_handle(),
        required_torosol,
        &[],
    )?;

    // 2. Transfer 100% of accumulated non-SOL protocol fee tokens from `protocol_fee_treasury` -> buyer!
    let vault_id_le = v.vault_id.to_le_bytes();
    let bump_slice = [v.bump];
    let vault_seeds: [&[u8]; 4] = [
        WRAP_VAULT_SEED,
        unwrapped_mint_key.as_ref(),
        &vault_id_le,
        &bump_slice,
    ];
    let vault_signers: [&[&[u8]]; 1] = [&vault_seeds];

    cpi_transfer_checked(
        &unwrapped_tp,
        ctx.accounts.protocol_fee_treasury.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.unwrapped_mint.to_cpi_handle(),
        ctx.accounts.buyer_unwrapped_ata.try_to_cpi_handle_mut()?.into(),
        ctx.accounts.wrap_vault.to_cpi_handle(),
        treasury_amount,
        unwrapped_decimals,
        &vault_signers,
    )?;

    // 3. Verify exact post-CPI destination balance delta against `min_tokens_out` (T22 underlying safe!).
    let buyer_unwrapped_after = read_parsed_token_account(
        ctx.accounts.buyer_unwrapped_ata.account(),
        &unwrapped_tp,
        &unwrapped_mint_key,
    )?
    .amount;
    let actual_claimed = buyer_unwrapped_after
        .checked_sub(buyer_unwrapped_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(actual_claimed > 0, ToroError::ZeroOutput);
    require!(
        actual_claimed >= min_tokens_out,
        ToroError::SlippageExceeded
    );

    // 4. Self-calibrate next Dutch auction starting price = 2x clearing price scaled by live
    //    `TwapRingBuffer` volatility (`#1010` v2.2; exact 2x when calm, surge-buffered when volatile!).
    let base_next = required_torosol
        .saturating_mul(2)
        .max(v.auction_min_torosol_bid.saturating_mul(2));
    let twap_vol_bps = v.twap_ring.current_twap_vol_bps(clock.unix_timestamp);
    let next_start = if twap_vol_bps > 0 {
        mul_div_ceil(base_next, 10_000u128 + u128::from(twap_vol_bps), 10_000).unwrap_or(u64::MAX)
    } else {
        base_next
    };

    let wrap_vault_addr = *ctx.accounts.wrap_vault.account().address();
    ctx.accounts.protocol_config.total_torosol_burned = ctx
        .accounts
        .protocol_config
        .total_torosol_burned
        .saturating_add(required_torosol);
    let total_vault_torosol_burned = {
        let vault_mut = &mut *ctx.accounts.wrap_vault;
        vault_mut.total_torosol_burned = vault_mut
            .total_torosol_burned
            .saturating_add(required_torosol);
        vault_mut.auction_start_ts = clock.unix_timestamp;
        vault_mut.auction_start_price_torosol = next_start;
        vault_mut.total_torosol_burned
    };

    let sink_ev = ToroSolBurnedToSink {
        funder: *ctx.accounts.buyer.address(),
        sol_lamports: 0,
        torosol_burned: required_torosol,
        total_torosol_burned: ctx.accounts.protocol_config.total_torosol_burned,
        source_tag: SINK_SOURCE_WRAP_CRANK,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &sink_ev,
    )?;
    let ev = ProtocolFeesAuctionedToToroSolBurn {
        wrap_vault: wrap_vault_addr,
        unwrapped_mint: unwrapped_mint_key,
        buyer: *ctx.accounts.buyer.address(),
        torosol_burned: required_torosol,
        tokens_claimed: actual_claimed,
        next_start_price_torosol: next_start,
        total_torosol_burned: total_vault_torosol_burned,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

pub fn handle_crank_wrap_fee_levers(ctx: &mut Context<CrankWrapFeeLevers>) -> Result<()> {
    let v = &*ctx.accounts.wrap_vault;
    require!(
        wrap_addr_eq(ctx.accounts.wrapped_mint.address(), &v.wrapped_mint),
        ToroError::InvalidMint
    );
    require!(
        wrap_addr_eq(ctx.accounts.escrow.address(), &v.escrow)
            && wrap_addr_eq(ctx.accounts.fee_vault.address(), &v.fee_vault),
        ToroError::InvalidTokenAccount
    );
    require!(
        wrap_addr_eq(
            ctx.accounts.token_2022_program.address(),
            &TOKEN_2022_PROGRAM_ID
        ),
        ToroError::InvalidTokenProgram
    );

    let clock = Clock::get()?;
    let unwrapped_tp = v.unwrapped_token_program;
    let unwrapped_mint_key = v.unwrapped_mint;
    let wrapped_mint_key = v.wrapped_mint;
    let unwrapped_decimals = v.unwrapped_decimals;
    let max_fee = v.max_fee;
    let vault_id_le = v.vault_id.to_le_bytes();
    let bump_slice = [v.bump];
    let vault_seeds: [&[u8]; 4] = [
        WRAP_VAULT_SEED,
        unwrapped_mint_key.as_ref(),
        &vault_id_le,
        &bump_slice,
    ];
    let vault_signers: [&[&[u8]]; 1] = [&vault_seeds];

    let escrow_bal =
        read_parsed_token_account(ctx.accounts.escrow.account(), &unwrapped_tp, &unwrapped_mint_key)?
            .amount;
    let supply =
        read_parsed_mint(ctx.accounts.wrapped_mint.account(), &TOKEN_2022_PROGRAM_ID)?.supply;
    let nav_x64 = floor_nav_x64(escrow_bal, supply)?;

    // v2.3 (#1130/#1143 S-LST3): Lock out upstream Token-2022 `SetTransferFee` while
    // `clock.epoch < fc.newer_epoch` so pending fee changes CANNOT be starved indefinitely!
    let t22_activation_pending = {
        let d = ctx.accounts.wrapped_mint.account().try_borrow()?;
        let (_, fc) =
            inspect_t22_mint_extensions(&d).map_err(|_| ToroError::InvalidExtension)?;
        fc.map(|c| clock.epoch < c.newer_epoch).unwrap_or(false)
    };

    // Record ONE observation into shared `twap_ring`, then apply snapshot across all levers
    // including realtime `wrap_fee_bps` (`#999` v2.2)!
    let (snap, t22_cpi_bps, t22_changed, unwrap_changed, ref_changed, wrap_fee_changed) = {
        let vm = &mut *ctx.accounts.wrap_vault;
        let snap = record_twap_observation(
            &mut vm.twap_ring,
            nav_x64,
            nav_x64,
            0,
            clock.unix_timestamp,
            clock.slot,
        )?;
        // Deadband (`>= 10 bps` or exact min/max bound) + epoch activation lockout (`clock.epoch >= newer_epoch`)
        // on upstream epoch+2 delayed T22 `SetTransferFee` prevents Zeno starvation (#999/#1130/#1143).
        let (t22_bps, t22_did_change) = if t22_activation_pending {
            (vm.transfer_fee_lever.current_bps, false)
        } else {
            let o1 = vm
                .transfer_fee_lever
                .apply_twap_snapshot_with_deadband(&snap, T22_SET_FEE_DEADBAND_BPS)
                .map_err(map_lever_err)?;
            (o1.new_bps, o1.fee_changed)
        };
        let o2 = vm.unwrap_fee_lever.apply_twap_snapshot(&snap).map_err(map_lever_err)?;
        let o3 = vm.referral_fee_lever.apply_twap_snapshot(&snap).map_err(map_lever_err)?;
        let o4 = step_realtime_wrap_fee(vm, &snap);
        (snap, t22_bps, t22_did_change, o2.fee_changed, o3.fee_changed, o4)
    };

    // If T22 transfer fee stepped beyond deadband, invoke Token-2022 `SetTransferFee` (takes effect epoch+2)!
    if t22_changed {
        cpi_t22_set_transfer_fee(
            ctx.accounts.wrapped_mint.try_to_cpi_handle_mut()?.into(),
            ctx.accounts.wrap_vault.to_cpi_handle(),
            t22_cpi_bps,
            max_fee,
            &vault_signers,
        )?;
    }

    // Pay bounded micro-bounty strictly from `fee_vault` surplus ONLY on genuine state transition (#730)!
    let genuine_transition =
        snap.observed && (t22_changed || unwrap_changed || ref_changed || wrap_fee_changed);
    let mut keeper_bounty_paid = 0u64;
    if genuine_transition
        && !wrap_addr_eq(
            ctx.accounts.cranker_wrapped_ata.address(),
            ctx.accounts.fee_vault.address(),
        )
    {
        let fee_surplus = read_parsed_token_account(
            ctx.accounts.fee_vault.account(),
            &TOKEN_2022_PROGRAM_ID,
            &wrapped_mint_key,
        )?
        .amount;
        if fee_surplus >= ctx.accounts.wrap_vault.min_harvest_threshold {
            let bounty = bps_mul_floor(fee_surplus, FEE_LEVER_CRANK_BOUNTY_BPS)
                .map_err(|_| ToroError::MathOverflow)?;
            if bounty > 0 {
                let _ = read_parsed_token_account(
                    ctx.accounts.cranker_wrapped_ata.account(),
                    &TOKEN_2022_PROGRAM_ID,
                    &wrapped_mint_key,
                )?;
                cpi_transfer_checked(
                    &TOKEN_2022_PROGRAM_ID,
                    ctx.accounts.fee_vault.try_to_cpi_handle_mut()?.into(),
                    ctx.accounts.wrapped_mint.to_cpi_handle(),
                    ctx.accounts.cranker_wrapped_ata.try_to_cpi_handle_mut()?.into(),
                    ctx.accounts.wrap_vault.to_cpi_handle(),
                    bounty,
                    unwrapped_decimals,
                    &vault_signers,
                )?;
                keeper_bounty_paid = bounty;
                ctx.accounts.wrap_vault.total_keeper_tips_paid = ctx
                    .accounts
                    .wrap_vault
                    .total_keeper_tips_paid
                    .saturating_add(bounty);
            }
        }
    }

    let vm = &*ctx.accounts.wrap_vault;
    let ev = WrapFeeLeversUpdated {
        wrap_vault: *ctx.accounts.wrap_vault.account().address(),
        wrapped_mint: wrapped_mint_key,
        actor: *ctx.accounts.cranker.address(),
        transfer_fee_bps: vm.transfer_fee_lever.current_bps,
        unwrap_fee_bps: vm.unwrap_fee_lever.current_bps,
        referral_fee_bps: vm.referral_fee_lever.current_bps,
        creator_harvest_bps: vm.creator_harvest_bps,
        twap_vol_bps: snap.twap_vol_bps,
        keeper_bounty_paid,
        is_creator_override: 0,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

pub fn handle_creator_set_wrap_fee_levers(
    ctx: &mut Context<CreatorSetWrapFeeLevers>,
    params: CreatorSetWrapLeversParams,
) -> Result<()> {
    let signer_addr = *ctx.accounts.creator.address();
    let signer_bytes = signer_addr.to_bytes();
    {
        let v = &*ctx.accounts.wrap_vault;
        require!(
            !wrap_addr_eq(&v.creator, &Address::default())
                && wrap_addr_eq(&v.creator, &signer_addr),
            ToroError::FeeLeverLocked
        );
        require!(
            wrap_addr_eq(ctx.accounts.wrapped_mint.address(), &v.wrapped_mint),
            ToroError::InvalidMint
        );
        require!(
            wrap_addr_eq(
                ctx.accounts.token_2022_program.address(),
                &TOKEN_2022_PROGRAM_ID
            ),
            ToroError::InvalidTokenProgram
        );
    }

    let mut t22_changed = false;
    let new_t22_bps;
    let max_fee;
    let unwrapped_mint_key;
    let wrapped_mint_key;
    let vault_id_le;
    let bump_slice;
    {
        let vm = &mut *ctx.accounts.wrap_vault;
        if params.transfer_fee_bps != u16::MAX {
            let prev = vm.transfer_fee_lever.current_bps;
            let updated = vm
                .transfer_fee_lever
                .creator_set_bps(&signer_bytes, params.transfer_fee_bps)
                .map_err(map_lever_err)?;
            t22_changed = updated != prev;
        }
        if params.unwrap_fee_bps != u16::MAX {
            let updated_u = vm
                .unwrap_fee_lever
                .creator_set_bps(&signer_bytes, params.unwrap_fee_bps)
                .map_err(map_lever_err)?;
            if (vm.wrap_fee_flags & WRAP_FEE_FLAG_ENABLED) != 0 {
                vm.wrap_fee_bps = updated_u.clamp(vm.wrap_fee_min_bps, vm.wrap_fee_max_bps);
            }
        }
        if params.referral_fee_bps != u16::MAX {
            vm.referral_fee_lever
                .creator_set_bps(&signer_bytes, params.referral_fee_bps)
                .map_err(map_lever_err)?;
        }
        if params.creator_harvest_bps != u16::MAX {
            // Anti-rug: creator can ONLY lower/zero `creator_harvest_bps`, NEVER raise!
            require!(
                params.creator_harvest_bps <= vm.creator_harvest_bps,
                ToroError::InvalidBps
            );
            vm.creator_harvest_bps = params.creator_harvest_bps;
        }
        new_t22_bps = vm.transfer_fee_lever.current_bps;
        max_fee = vm.max_fee;
        unwrapped_mint_key = vm.unwrapped_mint;
        wrapped_mint_key = vm.wrapped_mint;
        vault_id_le = vm.vault_id.to_le_bytes();
        bump_slice = [vm.bump];
    }

    if t22_changed {
        let vault_seeds: [&[u8]; 4] = [
            WRAP_VAULT_SEED,
            unwrapped_mint_key.as_ref(),
            &vault_id_le,
            &bump_slice,
        ];
        let vault_signers: [&[&[u8]]; 1] = [&vault_seeds];
        cpi_t22_set_transfer_fee(
            ctx.accounts.wrapped_mint.try_to_cpi_handle_mut()?.into(),
            ctx.accounts.wrap_vault.to_cpi_handle(),
            new_t22_bps,
            max_fee,
            &vault_signers,
        )?;
    }

    let vm = &*ctx.accounts.wrap_vault;
    let ev = WrapFeeLeversUpdated {
        wrap_vault: *ctx.accounts.wrap_vault.account().address(),
        wrapped_mint: wrapped_mint_key,
        actor: signer_addr,
        transfer_fee_bps: vm.transfer_fee_lever.current_bps,
        unwrap_fee_bps: vm.unwrap_fee_lever.current_bps,
        referral_fee_bps: vm.referral_fee_lever.current_bps,
        creator_harvest_bps: vm.creator_harvest_bps,
        twap_vol_bps: 0,
        keeper_bounty_paid: 0,
        is_creator_override: 1,
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

pub fn handle_renounce_wrap_creator(
    ctx: &mut Context<RenounceWrapCreator>,
    zero_creator_harvest: u8,
) -> Result<()> {
    let signer_addr = *ctx.accounts.creator.address();
    let signer_bytes = signer_addr.to_bytes();
    let vm = &mut *ctx.accounts.wrap_vault;
    require!(
        !wrap_addr_eq(&vm.creator, &Address::default())
            && wrap_addr_eq(&vm.creator, &signer_addr),
        ToroError::FeeLeverLocked
    );

    if !vm.transfer_fee_lever.is_renounced() {
        vm.transfer_fee_lever
            .renounce_creator(&signer_bytes)
            .map_err(map_lever_err)?;
    }
    if !vm.unwrap_fee_lever.is_renounced() {
        vm.unwrap_fee_lever
            .renounce_creator(&signer_bytes)
            .map_err(map_lever_err)?;
    }
    if !vm.referral_fee_lever.is_renounced() {
        vm.referral_fee_lever
            .renounce_creator(&signer_bytes)
            .map_err(map_lever_err)?;
    }
    vm.creator = Address::default();
    if zero_creator_harvest != 0 {
        vm.creator_harvest_bps = 0;
    }

    let ev = WrapCreatorRenounced {
        wrap_vault: *ctx.accounts.wrap_vault.account().address(),
        previous_creator: signer_addr,
        zeroed_creator_harvest: if zero_creator_harvest != 0 { 1 } else { 0 },
    };
    crate::cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

pub fn handle_init_wrap_actor_ref(ctx: &mut Context<InitWrapActorRef>) -> Result<()> {
    let rec = &mut *ctx.accounts.actor_ref;
    rec.scope = *ctx.accounts.wrap_vault.account().address();
    rec.actor = *ctx.accounts.actor.address();
    rec.state = ActorRefState::default();
    rec.bump = ctx.bumps.actor_ref;
    rec._pad = [0u8; 7];
    Ok(())
}

// =============================================================================
// Unit Tests (PR #694 math, rounding, Pod alignment, Dutch auction, Presets)
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_pod_layouts_zero_padding_and_compact() {
        assert_eq!(core::mem::size_of::<WrapVault>(), 1_736);
        assert_eq!(core::mem::align_of::<WrapVault>(), 8);
        assert_eq!(core::mem::offset_of!(WrapVault, wrap_depth), 1_728);
        assert_eq!(core::mem::offset_of!(WrapVault, wrap_fee_flags), 1_729);
        assert_eq!(core::mem::offset_of!(WrapVault, wrap_fee_bps), 1_730);
        assert_eq!(core::mem::offset_of!(WrapVault, wrap_fee_min_bps), 1_732);
        assert_eq!(core::mem::offset_of!(WrapVault, wrap_fee_max_bps), 1_734);
        assert_eq!(core::mem::size_of::<ActorRefCounter>(), 112);
        assert_eq!(core::mem::align_of::<ActorRefCounter>(), 8);
    }

    #[test]
    fn realtime_wrap_fee_stepping_deadzone_surge_and_flash() {
        let mut vault: WrapVault = bytemuck::Zeroable::zeroed();
        vault.wrap_fee_flags = WRAP_FEE_FLAG_ENABLED | WRAP_FEE_FLAG_AUTO_STEP;
        vault.wrap_fee_bps = 50;
        vault.wrap_fee_min_bps = 50;
        vault.wrap_fee_max_bps = 200;
        vault.unwrap_fee_lever.max_step_bps = 35;
        vault.unwrap_fee_lever.target_vol_bps = 200;
        vault.unwrap_fee_lever.flash_detonate_bps = 400;

        // Unobserved snapshot -> strict no-op
        let no_obs = TwapSnapshot {
            observed: false,
            twap_price_x64: Q64,
            twap_vol_bps: 300,
            window_fee_volume: 0,
        };
        assert!(!step_realtime_wrap_fee(&mut vault, &no_obs));
        assert_eq!(vault.wrap_fee_bps, 50);

        // Moderate vol (100 bps = 50% of target_vol=200) -> target = 50 + 75 = 125, stepped by +35 -> 85
        let mod_vol = TwapSnapshot {
            observed: true,
            twap_price_x64: Q64,
            twap_vol_bps: 100,
            window_fee_volume: 0,
        };
        assert!(step_realtime_wrap_fee(&mut vault, &mod_vol));
        assert_eq!(vault.wrap_fee_bps, 85);

        // Flash vol (>= 400 bps) -> instant snap to max_bps (200), bypassing max_step!
        let flash_vol = TwapSnapshot {
            observed: true,
            twap_price_x64: Q64,
            twap_vol_bps: 450,
            window_fee_volume: 0,
        };
        assert!(step_realtime_wrap_fee(&mut vault, &flash_vol));
        assert_eq!(vault.wrap_fee_bps, 200);

        // Calm deadzone (vol == 0) -> steps down smoothly by max_step (35) toward min_bps (50)
        let calm = TwapSnapshot {
            observed: true,
            twap_price_x64: Q64,
            twap_vol_bps: 0,
            window_fee_volume: 0,
        };
        assert!(step_realtime_wrap_fee(&mut vault, &calm));
        assert_eq!(vault.wrap_fee_bps, 165);

        // Disabled auto-step flag -> strict no-op
        vault.wrap_fee_flags = WRAP_FEE_FLAG_ENABLED;
        assert!(!step_realtime_wrap_fee(&mut vault, &calm));
        assert_eq!(vault.wrap_fee_bps, 165);
    }

    #[test]
    fn dutch_auction_twap_calibration_tracks_nav_and_vol() {
        let mut ring = TwapRingBuffer::default();
        ring.init(15, 120, Q64, 1_000, 100).unwrap();
        // Calm baseline at 1.0x -> exact base_start (10_000_000)
        assert_eq!(
            calibrate_auction_start_from_twap(DEFAULT_AUCTION_START_PRICE_TOROSOL, &ring, 1_000),
            DEFAULT_AUCTION_START_PRICE_TOROSOL
        );
        // Record exact +12.5% NAV jump (`Q64 + Q64/8`, zero Q64 truncation) at t=1_020:
        // lag-integrated obs1 stores `last_abs_delta_bps = 1_250`.
        let nav_1125 = Q64 + (Q64 >> 3);
        let _ = ring.record_observation(nav_1125, nav_1125, 0, 1_020, 150).unwrap();
        // Sustain +12.5% NAV at t=1_040 -> exact `twap_price = 1.0625x`, `twap_vol = 625 bps`!
        let _ = ring.record_observation(nav_1125, nav_1125, 0, 1_040, 200).unwrap();
        let cal = calibrate_auction_start_from_twap(DEFAULT_AUCTION_START_PRICE_TOROSOL, &ring, 1_040);
        // ceil(10_000_000 * 1.0625) = 10_625_000; ceil(10_625_000 * 10_625 / 10_000) = 11_289_063
        assert_eq!(cal, 11_289_063);
    }

    #[test]
    fn pr694_exact_parity_appreciation_and_rounding_invariants() {
        // 1. Empty vault: rejects < min_initial_wrap, mints 1:1 at >= min_initial_wrap
        assert!(quote_wrap_exact(999, 0, 0, 1_000).is_err());
        assert_eq!(quote_wrap_exact(100_000, 0, 0, 1_000).unwrap(), 100_000);

        // 2. 1:1 parity before any burns
        assert_eq!(quote_wrap_exact(50_000, 100_000, 100_000, 1_000).unwrap(), 50_000);
        assert_eq!(quote_unwrap_exact(50_000, 150_000, 150_000, 0).unwrap(), (50_000, 0));

        // 3. Exact PR #694 test vectors (supply=100_000, escrow=150_001)
        let w = quote_wrap_exact(750, 150_001, 100_000, 1_000).unwrap();
        assert_eq!(w, 499); // floor(750 * 100_000 / 150_001) = 499, NOT 500
        assert_floor_monotonic(150_001, 100_000, 150_001 + 750, 100_000 + w).unwrap();

        let (u, fee) = quote_unwrap_exact(500, 150_001, 100_000, 0).unwrap();
        assert_eq!((u, fee), (750, 0)); // floor(500 * 150_001 / 100_000) = 750
        assert_floor_monotonic(150_001, 100_000, 150_001 - u, 100_000 - 500).unwrap();

        // 4. Zero-output rejected on both wrap and unwrap
        assert!(quote_wrap_exact(1, 150_001, 100_000, 1_000).is_err());
        assert!(quote_unwrap_exact(1, 50, 100, 0).is_err());

        // 5. Optional unwrap fee stays in escrow -> strictly lifts floor, waived on full exit
        let (u_net, u_fee) = quote_unwrap_exact(10_000, 200_000, 100_000, 100).unwrap();
        assert_eq!(u_fee, 200);
        assert_eq!(u_net, 19_800);
        assert_floor_monotonic(200_000, 100_000, 200_000 - u_net, 90_000).unwrap();
        let (u_all, u_all_fee) = quote_unwrap_exact(100_000, 200_000, 100_000, 100).unwrap();
        assert_eq!((u_all, u_all_fee), (200_000, 0));
    }

    #[test]
    fn wrap_referral_bps_never_dilutes_pr694_floor() {
        let escrow = 150_001u64;
        let supply = 100_000u64;
        let deposit = 750u64;
        let total = quote_wrap_exact(deposit, escrow, supply, 1_000).unwrap(); // 499
        let ref_out = bps_mul_floor(total, 100).unwrap(); // 1% = 4
        let user_out = total - ref_out; // 495
        assert_eq!(user_out + ref_out, total);
        assert_floor_monotonic(escrow, supply, escrow + deposit, supply + user_out + ref_out).unwrap();
    }

    #[test]
    fn dutch_auction_decay_and_floor_bounds() {
        assert_eq!(
            current_auction_price_torosol(10_000_000, 1_000, 1_000, 100, 1_000).unwrap(),
            10_000_000
        );
        assert_eq!(
            current_auction_price_torosol(10_000_000, 1_000, 1_000, 100, 1_050).unwrap(),
            5_000_500
        );
        assert_eq!(
            current_auction_price_torosol(10_000_000, 1_000, 1_000, 100, 1_100).unwrap(),
            1_000
        );
        assert_eq!(
            current_auction_price_torosol(10_000_000, 1_000, 1_000, 100, 9_999).unwrap(),
            1_000
        );
    }

    #[test]
    fn aggro_presets_match_board_722_spec() {
        let mut params = CreateWrappedMintParams {
            aggro_preset: AggroPreset::Chill as u8,
            fee_lever_mode: FeeLeverMode::AutoTwap as u8,
            transfer_fee_bps: 0,
            min_transfer_fee_bps: 0,
            max_transfer_fee_bps: 0,
            max_fee: u64::MAX,
            unwrap_fee_bps: 0,
            wrap_referral_bps: 20,
            creator_harvest_bps: 0,
            protocol_fee_bps: 1_000,
            crank_tip_bps: 50,
            burn_share_bps: 6_000,
            min_harvest_threshold: 1_000,
            auction_duration_secs: 86_400,
            auction_start_price_torosol: 10_000_000,
            auction_min_torosol_bid: 1_000,
            launch_fee_torosol: 0,
            enable_transfer_hook: 0,
            enable_slot_ref_fee: 1,
        };

        let (chill, p) = build_transfer_fee_lever(&params, FeeLeverMode::AutoTwap, [0; 32]).unwrap();
        assert_eq!(p, AggroPreset::Chill);
        assert_eq!((chill.min_bps, chill.current_bps, chill.max_bps, chill.max_step_bps), (25, 50, 100, 15));

        params.aggro_preset = AggroPreset::Balanced as u8;
        let (bal, p) = build_transfer_fee_lever(&params, FeeLeverMode::AutoTwap, [0; 32]).unwrap();
        assert_eq!(p, AggroPreset::Balanced);
        assert_eq!((bal.min_bps, bal.current_bps, bal.max_bps, bal.max_step_bps), (50, 150, 250, 35));

        params.aggro_preset = AggroPreset::MostAggro as u8;
        let (aggro, p) = build_transfer_fee_lever(&params, FeeLeverMode::AutoTwap, [0; 32]).unwrap();
        assert_eq!(p, AggroPreset::MostAggro);
        assert_eq!((aggro.min_bps, aggro.current_bps, aggro.max_bps, aggro.max_step_bps), (150, 300, 500, 75));
    }
}
