//! Shared zero-copy `#![no_std]` Pod account state, PDA seeds, events
//! (emitting via BOTH `emit!` and truncation-proof `emit_cpi!`), and errors
//! for the unified `toro-protocol` Anchor v2 program.
//!
//! Owned by `@launchpad-dev` (coordinated with `@wrap-dev`, `@liq-manager-dev`,
//! `@router-dev`, `@indexer-architect`, and `@rust-verifier`).

use anchor_lang::prelude::*;
use toro_common::{
    AggroPreset, ActorRefState, FeeLever, FeeLeverMode, SlotReferenceFeeConfig, TwapRingBuffer,
    DEFAULT_ADD_LIQ_SHARE_BPS, DEFAULT_BURN_SHARE_BPS, Q64, TOROSOL_MINT, TOROSOL_STAKE_POOL,
    TOROSOL_STAKE_POOL_PROGRAM,
};

// =============================================================================
// Shared PDA Seeds (Single Unified Program Ownership)
// =============================================================================

pub const PROTOCOL_CONFIG_SEED: &[u8] = b"protocol-config";
pub const TOROSOL_SINK_VAULT_SEED: &[u8] = b"torosol-sink";
pub const LAUNCHED_LST_SEED: &[u8] = b"launched-lst";
pub const WRAP_VAULT_SEED: &[u8] = b"wrap-vault";
pub const WRAP_MINT_SEED: &[u8] = b"wrapped-mint";
pub const WRAP_ESCROW_SEED: &[u8] = b"wrap-escrow";
pub const WRAP_FEE_VAULT_SEED: &[u8] = b"wrap-fee-vault";
pub const WRAP_TREASURY_SEED: &[u8] = b"wrap-treasury";
pub const MANAGED_PAIR_SEED: &[u8] = b"managed-pair";
pub const ACTOR_REF_SEED: &[u8] = b"actor-ref";
pub const ROUTER_CONFIG_SEED: &[u8] = b"router-config";
pub const ROUTER_SOL_BRIDGE_SEED: &[u8] = b"sol";
pub const ROUTER_WSOL_BRIDGE_SEED: &[u8] = b"wsol";
pub const ROUTER_REFERRAL_SEED: &[u8] = b"fee";
pub const EVENT_AUTHORITY_SEED: &[u8] = b"__event_authority";

/// Source tags for `ToroSolBurnedToSink` indexing (`#723`/`#726`).
pub const SINK_SOURCE_DIRECT: u8 = 0;
pub const SINK_SOURCE_LAUNCH_FEE: u8 = 1;
pub const SINK_SOURCE_LST_CRANK: u8 = 2;
pub const SINK_SOURCE_WRAP_CRANK: u8 = 3;
pub const SINK_SOURCE_LIQ_MANAGER: u8 = 4;
pub const SINK_SOURCE_ROUTER_FEE: u8 = 5;
pub const SINK_SOURCE_SLOT_REF_FEE: u8 = 6;

// =============================================================================
// Shared Zero-Copy Pod Accounts
// =============================================================================

/// Global singleton protocol configuration PDA (`[PROTOCOL_CONFIG_SEED]`).
/// Pins canonical `toroSOL` (`Gmd2K22W...`) on `AggroPreset::MostAggro`, tracks
/// cumulative `burnt-toroSOL` sink totals, and hosts protocol-level `FeeLever` +
/// PR #1508 `SlotReferenceFeeConfig`!
#[account]
pub struct ProtocolConfig {
    pub torosol_mint: Address,
    pub torosol_stake_pool: Address,
    pub torosol_stake_pool_program: Address,
    /// Protocol governance/creator authority (`Address::default()` once renounced!).
    pub authority: Address,
    pub launch_fee_lamports: u64,
    pub total_torosol_burned: u64,
    pub total_sol_burned_to_sink: u64,
    pub total_launches: u64,
    pub total_wraps: u64,
    pub total_managed_pairs: u64,
    pub protocol_fee_bps: u16,
    pub crank_tip_bps: u16,
    pub burn_share_bps: u16,
    pub add_liq_share_bps: u16,
    pub router_fee_bps: u16,
    /// Default `AggroPreset::MostAggro` (2) for `toroSOL` itself (Board #722).
    pub aggro_preset: u8,
    pub bump: u8,
    pub sink_bump: u8,
    pub _pad: [u8; 3],
    pub protocol_fee_lever: FeeLever,
    pub router_fee_lever: FeeLever,
    pub slot_ref_config: SlotReferenceFeeConfig,
    pub twap_ring: TwapRingBuffer,
}

impl ProtocolConfig {
    #[allow(clippy::too_many_arguments)]
    pub fn init_defaults(
        &mut self,
        authority: Address,
        protocol_fee_bps: u16,
        crank_tip_bps: u16,
        launch_fee_lamports: u64,
        router_fee_bps: u16,
        bump: u8,
        sink_bump: u8,
        now_ts: i64,
        now_slot: u64,
    ) -> Result<()> {
        let preset = AggroPreset::MostAggro;
        let auth_bytes = authority.to_bytes();

        let protocol_fee_lever = FeeLever::from_preset_protocol(
            preset,
            FeeLeverMode::Hybrid,
            auth_bytes,
            Some(protocol_fee_bps),
        )
        .map_err(|_| ToroError::InvalidBps)?;

        let mut router_fee_lever =
            FeeLever::from_preset_router(preset, FeeLeverMode::Hybrid, auth_bytes);
        if router_fee_bps <= toro_common::MAX_ROUTER_FEE_BPS {
            router_fee_lever.min_bps = core::cmp::min(router_fee_lever.min_bps, router_fee_bps);
            router_fee_lever.max_bps = core::cmp::max(router_fee_lever.max_bps, router_fee_bps);
            router_fee_lever.base_bps =
                core::cmp::min(router_fee_lever.base_bps, router_fee_lever.max_bps);
            router_fee_lever.current_bps = router_fee_bps;
        } else {
            return Err(ToroError::InvalidBps.into());
        }

        let mut twap_ring = TwapRingBuffer::default();
        twap_ring
            .init_from_preset(preset, Q64, now_ts, now_slot)
            .map_err(|_| ToroError::InvalidFeeLeverMode)?;

        self.torosol_mint = TOROSOL_MINT;
        self.torosol_stake_pool = TOROSOL_STAKE_POOL;
        self.torosol_stake_pool_program = TOROSOL_STAKE_POOL_PROGRAM;
        self.authority = authority;
        self.launch_fee_lamports = launch_fee_lamports;
        self.total_torosol_burned = 0;
        self.total_sol_burned_to_sink = 0;
        self.total_launches = 0;
        self.total_wraps = 0;
        self.total_managed_pairs = 0;
        self.protocol_fee_bps = protocol_fee_bps;
        self.crank_tip_bps = crank_tip_bps;
        self.burn_share_bps = DEFAULT_BURN_SHARE_BPS;
        self.add_liq_share_bps = DEFAULT_ADD_LIQ_SHARE_BPS;
        self.router_fee_bps = router_fee_bps;
        self.aggro_preset = preset as u8;
        self.bump = bump;
        self.sink_bump = sink_bump;
        self._pad = [0u8; 3];
        self.protocol_fee_lever = protocol_fee_lever;
        self.router_fee_lever = router_fee_lever;
        self.slot_ref_config = SlotReferenceFeeConfig::from_preset(preset);
        self.twap_ring = twap_ring;
        Ok(())
    }
}

/// Immutable per-LST launchpad registry PDA (`[LAUNCHED_LST_SEED, mint]`).
/// Holds Token-2022 `withdraw_withheld_authority` (zero admin rug!) and pins
/// mandatory `TOROSOL_MINT` pairing + deterministic `ManagedPair` PDA + `FeeLever` + PR #1508!
#[account]
pub struct LaunchedLst {
    pub mint: Address,
    pub stake_pool: Address,
    pub stake_pool_program: Address,
    pub withdraw_authority: Address,
    pub reserve_stake: Address,
    pub validator_list: Address,
    pub manager_fee_account: Address,
    /// MANDATORILY `TOROSOL_MINT` (`Gmd2K22W...`) per Board #704!
    pub paired_quote_mint: Address,
    /// Deterministic `[MANAGED_PAIR_SEED, mint]` 0-custody PDA inside `toro-protocol`.
    pub managed_pair_pda: Address,
    /// Creator authority (`Address::default()` when permanently renounced!).
    pub creator: Address,
    pub total_harvested: u64,
    pub total_burned: u64,
    pub total_liq_routed: u64,
    pub total_torosol_burned: u64,
    pub total_creator_fees: u64,
    pub total_crank_tips: u64,
    pub launch_slot: u64,
    pub min_harvest_threshold: u64,
    pub last_harvest_ts: i64,
    pub last_epoch_cranked: u64,
    pub min_crank_cooldown_secs: u32,
    pub transfer_fee_bps: u16,
    /// Capped creator harvest share (`<= MAX_CREATOR_HARVEST_BPS = 2000`, renounceable to 0!).
    pub creator_harvest_bps: u16,
    pub burn_share_bps: u16,
    pub add_liq_share_bps: u16,
    pub max_spot_twap_dev_bps: u16,
    pub aggro_preset: u8,
    pub decimals: u8,
    pub bump: u8,
    pub has_managed_pair: u8,
    /// Optional flag for `TokenBadge` / Jupiter Ultra / OKX TransferHook mints (#720).
    pub transfer_hook_enabled: u8,
    /// Bit 0 (`0x01`): StakePool `manager == LaunchedLst` PDA; Bit 1 (`0x02`): pool fees tracked (#999/#1002).
    pub pool_fee_flags: u8,
    /// Realtime StakePool `SolDeposit`/`StakeDeposit` fee (bps, same-slot effective; 2B-aligned @ off 420!).
    pub sol_deposit_fee_bps: u16,
    /// Epoch-bounded StakePool `SolWithdrawal`/`StakeWithdrawal` fee (bps, <= 1.5x step-up; @ off 422!).
    pub sol_withdrawal_fee_bps: u16,
    pub transfer_fee_lever: FeeLever,
    pub slot_ref_config: SlotReferenceFeeConfig,
    pub twap_ring: TwapRingBuffer,
}

/// Bit flags for `LaunchedLst::pool_fee_flags` (#999).
pub const POOL_FEE_FLAG_PDA_MANAGER: u8 = 0x01;
pub const POOL_FEE_FLAG_INITIALIZED: u8 = 0x02;

// Compile-time zero-drift Pod layout guard (matches frozen live mainnet `1,616 B = 8 + 1,608`!).
const _: () = assert!(core::mem::size_of::<LaunchedLst>() == 1_608);
const _: () = assert!(core::mem::offset_of!(LaunchedLst, pool_fee_flags) == 419);
const _: () = assert!(core::mem::offset_of!(LaunchedLst, sol_deposit_fee_bps) == 420);
const _: () = assert!(core::mem::offset_of!(LaunchedLst, sol_withdrawal_fee_bps) == 422);
const _: () = assert!(core::mem::offset_of!(LaunchedLst, transfer_fee_lever) == 424);

/// Per-actor PR #1508 `SlotReferenceFee` tracking PDA (`[ACTOR_REF_SEED, scope, actor]`).
#[account]
pub struct ActorRefCounter {
    pub scope: Address,
    pub actor: Address,
    pub state: ActorRefState,
    pub bump: u8,
    pub _pad: [u8; 7],
}

// =============================================================================
// Anchor v2 Events (Canonical `anchor_lang::prelude::Address` for 1-arg emit! & emit_cpi!)
// Discriminator = `sha256("event:<StructName>")[..8]`
// =============================================================================

#[event]
pub struct ProtocolInitialized {
    pub torosol_mint: anchor_lang::prelude::Address,
    pub protocol_fee_bps: u16,
    pub crank_tip_bps: u16,
    pub launch_fee_lamports: u64,
    pub router_fee_bps: u16,
    pub aggro_preset: u8,
}

#[event]
pub struct LstLaunched {
    pub mint: anchor_lang::prelude::Address,
    pub stake_pool: anchor_lang::prelude::Address,
    pub stake_pool_program: anchor_lang::prelude::Address,
    pub paired_quote_mint: anchor_lang::prelude::Address,
    pub managed_pair_pda: anchor_lang::prelude::Address,
    pub creator: anchor_lang::prelude::Address,
    pub transfer_fee_bps: u16,
    pub creator_harvest_bps: u16,
    pub aggro_preset: u8,
    pub fee_mode: u8,
    pub launch_fee_torosol_burned: u64,
    pub launch_slot: u64,
}

#[event]
pub struct LstCrankHarvested {
    pub mint: anchor_lang::prelude::Address,
    pub cranker: anchor_lang::prelude::Address,
    pub harvested: u64,
    pub burned_lst: u64,
    pub add_liq_lst: u64,
    pub protocol_fee_lst: u64,
    pub torosol_burned: u64,
    pub creator_share: u64,
    pub crank_tip: u64,
    pub nav_after_x64_lo: u64,
    pub nav_after_x64_hi: u64,
}

#[event]
pub struct ToroSolBurnedToSink {
    pub funder: anchor_lang::prelude::Address,
    pub sol_lamports: u64,
    pub torosol_burned: u64,
    pub total_torosol_burned: u64,
    pub source_tag: u8,
}

#[event]
pub struct FeeLeverCranked {
    pub scope: anchor_lang::prelude::Address,
    pub lever_kind: u8,
    pub old_bps: u16,
    pub new_bps: u16,
    pub twap_vol_bps: u16,
    pub observed: u8,
    pub slot: u64,
}

#[event]
pub struct SlotRefFeeAssessed {
    pub scope: anchor_lang::prelude::Address,
    pub actor: anchor_lang::prelude::Address,
    pub pre_fee_amount: u64,
    pub effective_bps: u16,
    pub fee_amount: u64,
    pub own_slot_ordinal: u64,
    pub window_m: u64,
    pub slot: u64,
}

#[event]
pub struct CreatorRenounced {
    pub scope: anchor_lang::prelude::Address,
    pub previous_creator: anchor_lang::prelude::Address,
    pub zeroed_harvest_share: u8,
}

// =============================================================================
// Unified Protocol Error Enum (Covers launchpad, wrap, liq_manager, router, levers, PR #1508)
// =============================================================================

#[error_code]
pub enum ToroError {
    #[msg("Basis points exceed hard anti-honeypot bound")]
    InvalidBps,
    #[msg("StakePool program ID is not one of the 3 pinned SPL-family programs")]
    InvalidStakePoolProgram,
    #[msg("Every managed pair MUST be paired with canonical toroSOL")]
    MustPairWithToroSol,
    #[msg("Zero output after PR #694 floor rounding")]
    ZeroOutput,
    #[msg("Slippage floor not met on post-CPI destination balance delta")]
    SlippageExceeded,
    #[msg("Arithmetic overflow or division by zero")]
    MathOverflow,
    #[msg("Unauthorized authority or creator already renounced")]
    Unauthorized,
    #[msg("Invalid or spoofed StakePool account layout")]
    InvalidStakePool,
    #[msg("Re-derived StakePool withdraw authority mismatch")]
    InvalidWithdrawAuthority,
    #[msg("Invalid Token-2022 or SPL mint account")]
    InvalidMint,
    #[msg("Invalid token program ID (must be Tokenkeg or Token-2022)")]
    InvalidTokenProgram,
    #[msg("Unsupported or unsafe Token-2022 mint extension")]
    InvalidExtension,
    #[msg("Missing required burnt-toroSOL sink accounts")]
    MissingSinkAccounts,
    #[msg("Amount must be strictly positive")]
    ZeroAmount,
    #[msg("Invalid Whirlpool account")]
    InvalidPool,
    #[msg("Invalid Whirlpool Position account")]
    InvalidPosition,
    #[msg("0-custody invariant violated: principal cannot leave PDA")]
    CustodyViolation,
    #[msg("Permissionless crank cooldown has not elapsed")]
    CooldownActive,
    #[msg("Price/tick drift below hysteresis threshold")]
    DriftBelowHysteresis,
    #[msg("Fee lever is locked or creator has been permanently renounced")]
    FeeLeverLocked,
    #[msg("Insufficient liquidity for operation")]
    InsufficientLiquidity,
    #[msg("Initial wrap amount below anti-inflation minimum")]
    InitialWrapTooSmall,
    #[msg("Duplicate mutable account substitution rejected")]
    DuplicateAccount,
    #[msg("Protocol fee treasury is empty")]
    TreasuryEmpty,
    #[msg("Auction payment does not meet fair-value minimum")]
    AuctionPriceTooHigh,
    #[msg("Invalid FeeLeverMode discriminant")]
    InvalidFeeLeverMode,
    #[msg("Invalid AggroPreset discriminant")]
    InvalidAggroPreset,
    #[msg("Invalid PR #1508 SlotReferenceFeeConfig")]
    InvalidSlotRefConfig,
    #[msg("Invalid or delegated/closeable PDA token account")]
    InvalidTokenAccount,
    #[msg("Mint transfer_fee_config_authority does not match expected PDA")]
    InvalidTransferFeeAuthority,
    #[msg("Non-monotonic timestamp rejected")]
    NonMonotonicTimestamp,
    #[msg("StakePool has gated sol_deposit_authority or sol_withdraw_authority")]
    StakePoolGated,
    #[msg("Spot price diverges from TWAP beyond max_spot_twap_dev_bps")]
    SpotTwapDeviationExceeded,
    #[msg("Harvested fee surplus below min_harvest_threshold")]
    BelowMinHarvestThreshold,
    #[msg("StakePool balance already updated in current epoch")]
    EpochAlreadyUpdated,
    #[msg("Launch fee payment insufficient")]
    InsufficientLaunchFee,
    #[msg("Unexpected account owner")]
    InvalidAccountOwner,
}
