//! OKX / Jupiter / Aggregator Zero-Config Adapter & Off-Chain Quote Engine for
//! `toro-protocol` (`toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG`).
//!
//! Wire-compatible with PR #4 (`okxlabs/Web3-DEX-Router-Solana-V1#4` —
//! `PermissionlessLstMint` tag `34` / `PermissionlessLstRedeem` tag `35` /
//! permissionless referral init tag `33`), extended cleanly across the unified
//! Anchor v2 `toro-protocol` router:
//!
//! - `33`: `router_init_referral` — permissionlessly create `["fee", lst_mint]` PDA
//! - `34`: `lst_mint_from_wsol` — exact PR #4 `wSOL -> any SPL/Sanctum/T22 LST`
//! - `35`: `lst_redeem_to_wsol` — exact PR #4 `any SPL/Sanctum/T22 LST -> wSOL`
//! - `36`: `swap_lst_to_lst` — Sanctum-inspired single-tx atomic `LST_A <-> LST_B`
//! - `37`: `wrap_route` — PR #694 `escrow / wrapped_supply` wrap (+ creator referral)
//! - `38`: `unwrap_route` — PR #694 `escrow / wrapped_supply` unwrap
//! - `39`: `wsol_to_wrapped_lst` — single-tx atomic `wSOL -> LST -> wrapped LST`
//! - `40`: `wrapped_lst_to_wsol` — single-tx atomic `wrapped LST -> LST -> wSOL`
//! - `41`: `route_via_torosol_pool` — single-tx atomic `wSOL <-> toroSOL <-> Asset`
//! - `42..=45`: `RouterConfig` `FeeLever` (`AutoTwap`/`CreatorSet`/`Hybrid`) + PR #1508 `SlotReferenceFee`
//! - `46`: `quote_view` — read-only on-chain quote return data
//!
//! Zero registry, zero curator listing, zero admin gate.
//! All router protocol fees & PR #1508 repetition fees flow to the permanent
//! `burnt-toroSOL` sink (`Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt`).

use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;

// =============================================================================
// Pinned Program & Canonical Mint Constants (exact PR #4 security pinning)
// =============================================================================

pub const TORO_PROTOCOL_PROGRAM_STR: &str = "toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG";
pub const PERMISSIONLESS_LST_LEGACY_ROUTER_STR: &str =
    "9XPcSKi9zHn2eqZGUFEDpPC5PBF1oAu3NhyzTrkoe3h3";

pub const SPL_STAKE_POOL_PROGRAM_STR: &str = "SPoo1Ku8WFXoNDMHPsrGSTSG1Y47rzgn41SLUNakuHy";
pub const SANCTUM_SPL_STAKE_POOL_PROGRAM_STR: &str = "SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY";
pub const SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM_STR: &str =
    "SPMBzsVUuoHA4Jm6KunbsotaahvVikZs1JyTW6iJvbn";

pub const TOROSOL_MINT_STR: &str = "Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt";
pub const TOROSOL_STAKE_POOL_STR: &str = "3X1zrKG6mkWPrbKNuBckNEwUKeQkEB3FEcbSAUdzzAfp";
pub const WSOL_MINT_STR: &str = "So11111111111111111111111111111111111111112";
pub const TOKEN_PROGRAM_STR: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
pub const TOKEN_2022_PROGRAM_STR: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";
pub const SYSTEM_PROGRAM_STR: &str = "11111111111111111111111111111111";
pub const STAKE_PROGRAM_STR: &str = "Stake11111111111111111111111111111111111111";
pub const ORCA_WHIRLPOOL_PROGRAM_STR: &str = "whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc";
pub const MEMO_PROGRAM_STR: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";
pub const CLOCK_SYSVAR_STR: &str = "SysvarC1ock11111111111111111111111111111111";
pub const STAKE_HISTORY_SYSVAR_STR: &str = "SysvarStakeHistory1111111111111111111111111";

// =============================================================================
// Compact 1-byte Anchor v2 Discriminators (PR #4 wire-compatible 33/34/35!)
// =============================================================================

pub const INIT_REFERRAL_TAG: u8 = 33;
pub const MINT_TAG: u8 = 34;
pub const REDEEM_TAG: u8 = 35;
pub const SWAP_LST_TO_LST_TAG: u8 = 36;
pub const WRAP_ROUTE_TAG: u8 = 37;
pub const UNWRAP_ROUTE_TAG: u8 = 38;
pub const WSOL_TO_WRAPPED_LST_TAG: u8 = 39;
pub const WRAPPED_LST_TO_WSOL_TAG: u8 = 40;
pub const ROUTE_VIA_TOROSOL_POOL_TAG: u8 = 41;
pub const INIT_ROUTER_CONFIG_TAG: u8 = 42;
pub const CRANK_ROUTER_FEE_LEVER_TAG: u8 = 43;
pub const UPDATE_ROUTER_FEE_LEVER_TAG: u8 = 44;
pub const RENOUNCE_ROUTER_CREATOR_TAG: u8 = 45;
pub const QUOTE_VIEW_TAG: u8 = 46;
pub const FLUSH_ROUTER_FEE_VAULT_TAG: u8 = 47;

/// Hard anti-honeypot cap on base `router_fee_lever.current_bps`.
pub const MAX_ROUTER_FEE_BPS: u16 = 500;
/// Hard anti-honeypot combined cap for additive `base_bps + PR #1508 slot_ref_bps` (`#999`).
pub const MAX_COMBINED_ROUTER_FEE_BPS: u16 = 5_000;

/// Universal PR #1508 additive router fee composition (`#999`):
/// `min(min(base_bps, 500) + slot_ref_bps, 5_000)`.
#[inline]
pub const fn compose_router_effective_bps(base_bps: u16, slot_ref_bps: u16) -> u16 {
    let base = if base_bps > MAX_ROUTER_FEE_BPS {
        MAX_ROUTER_FEE_BPS
    } else {
        base_bps
    };
    let sum = base.saturating_add(slot_ref_bps);
    if sum > MAX_COMBINED_ROUTER_FEE_BPS {
        MAX_COMBINED_ROUTER_FEE_BPS
    } else {
        sum
    }
}

/// Exact PR #4 instruction data length: `[tag: u8, amount_in: u64 LE, minimum_out: u64 LE]`.
pub const PR4_ARGS_LEN: usize = 17;
/// Aggregator-mode minimum_out floor matching PR #4 (route-level min_out governs).
pub const AGGREGATOR_ROUTER_MIN_OUT: u64 = 1;

/// Exact PR #4 OKX `Dex` account slice lengths (including leading `dex_program_id`).
pub const PR4_MINT_ACCOUNTS_LEN: usize = 17;
pub const PR4_REDEEM_ACCOUNTS_LEN: usize = 16;

// PDA seeds matching `programs/toro-protocol/src/router.rs` and PR #4.
pub const SEED_ROUTER_CONFIG: &[u8] = b"router-config";
pub const SEED_ROUTER_FEE_VAULT: &[u8] = b"router-fee-vault";
pub const SEED_TOROSOL_SINK_VAULT: &[u8] = b"torosol-sink";
pub const SEED_REFERRAL: &[u8] = b"fee";
pub const SEED_SOL_BRIDGE: &[u8] = b"sol";
pub const SEED_WSOL_BRIDGE: &[u8] = b"wsol";
pub const SEED_LST_BRIDGE: &[u8] = b"lst-bridge";
pub const SEED_EVENT_AUTHORITY: &[u8] = b"__event_authority";

/// OKX-style `Dex` route variants exposed by `toro-protocol`'s permissionless router.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToroRouterDex {
    /// PR #4 `PermissionlessLstMint` (`tag = 34`): `wSOL -> any SPL/Sanctum/T22 StakePool LST`.
    PermissionlessLstMint,
    /// PR #4 `PermissionlessLstRedeem` (`tag = 35`): `any SPL/Sanctum/T22 StakePool LST -> wSOL`.
    PermissionlessLstRedeem,
    /// Atomic `LST_A -> SOL bridge -> LST_B` (`tag = 36`) across any 2 pinned StakePools.
    SwapLstToLst,
    /// PR #694 `toro-wrap` wrap route (`tag = 37`).
    WrapRoute,
    /// PR #694 `toro-wrap` unwrap route (`tag = 38`).
    UnwrapRoute,
    /// Composed `wSOL -> LST -> wrapped LST` (`tag = 39`).
    WsolToWrappedLst,
    /// Composed `wrapped LST -> LST -> wSOL` (`tag = 40`).
    WrappedLstToWsol,
    /// Composed `wSOL <-> toroSOL <-> Asset` via mandatory `Asset/toroSOL` Whirlpool (`tag = 41`).
    RouteViaToroSolPool,
}

impl ToroRouterDex {
    pub const fn tag(self) -> u8 {
        match self {
            Self::PermissionlessLstMint => MINT_TAG,
            Self::PermissionlessLstRedeem => REDEEM_TAG,
            Self::SwapLstToLst => SWAP_LST_TO_LST_TAG,
            Self::WrapRoute => WRAP_ROUTE_TAG,
            Self::UnwrapRoute => UNWRAP_ROUTE_TAG,
            Self::WsolToWrappedLst => WSOL_TO_WRAPPED_LST_TAG,
            Self::WrappedLstToWsol => WRAPPED_LST_TO_WSOL_TAG,
            Self::RouteViaToroSolPool => ROUTE_VIA_TOROSOL_POOL_TAG,
        }
    }
}

pub fn toro_protocol_program_id() -> Pubkey {
    TORO_PROTOCOL_PROGRAM_STR.parse().unwrap()
}

pub fn is_pinned_stake_pool_program(program_id: &Pubkey) -> bool {
    let spl: Pubkey = SPL_STAKE_POOL_PROGRAM_STR.parse().unwrap();
    let sp12: Pubkey = SANCTUM_SPL_STAKE_POOL_PROGRAM_STR.parse().unwrap();
    let spmb: Pubkey = SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM_STR.parse().unwrap();
    *program_id == spl || *program_id == sp12 || *program_id == spmb
}

// =============================================================================
// PDA Derivation Helpers
// =============================================================================

pub fn derive_stake_pool_withdraw_authority(
    stake_pool: &Pubkey,
    stake_pool_program: &Pubkey,
) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[stake_pool.as_ref(), b"withdraw"], stake_pool_program)
}

pub fn derive_router_config(router_program: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[SEED_ROUTER_CONFIG], router_program)
}

pub fn derive_router_fee_vault(router_program: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[SEED_ROUTER_FEE_VAULT], router_program)
}

pub fn derive_referral_account(lst_mint: &Pubkey, router_program: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[SEED_REFERRAL, lst_mint.as_ref()], router_program)
}

pub fn derive_sol_bridge(swap_authority: &Pubkey, router_program: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[SEED_SOL_BRIDGE, swap_authority.as_ref()], router_program)
}

pub fn derive_wsol_bridge(
    swap_authority: &Pubkey,
    wsol_mint: &Pubkey,
    router_program: &Pubkey,
) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[SEED_WSOL_BRIDGE, swap_authority.as_ref(), wsol_mint.as_ref()],
        router_program,
    )
}

pub fn derive_lst_bridge(
    swap_authority: &Pubkey,
    lst_mint: &Pubkey,
    router_program: &Pubkey,
) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[SEED_LST_BRIDGE, swap_authority.as_ref(), lst_mint.as_ref()],
        router_program,
    )
}

// =============================================================================
// Wire Packing (Exact PR #4 17-byte format + Extended Routes)
// =============================================================================

/// Packs `[tag, amount_in: u64 LE, minimum_out: u64 LE]` (17 bytes).
/// Identical wire format to OKX PR #4 `permissionless_lst::args`.
pub fn pack_two_u64_args(tag: u8, amount_in: u64, minimum_out: u64) -> Vec<u8> {
    let mut data = Vec::with_capacity(PR4_ARGS_LEN);
    data.push(tag);
    data.extend_from_slice(&amount_in.to_le_bytes());
    data.extend_from_slice(&minimum_out.to_le_bytes());
    data
}

/// Packs PR #4 aggregator-mode args (`minimum_out = 1`, route-level min_out governs).
pub fn pack_pr4_aggregator_args(tag: u8, amount_in: u64) -> Vec<u8> {
    pack_two_u64_args(tag, amount_in, AGGREGATOR_ROUTER_MIN_OUT)
}

/// Packs `route_via_torosol_pool` (`tag = 41`):
/// `[41, amount_in: u64 LE, min_out: u64 LE, direction: u8, sqrt_price_limit: u128 LE]`.
pub fn pack_route_via_torosol_pool_args(
    amount_in: u64,
    min_out: u64,
    direction: u8,
    sqrt_price_limit: u128,
) -> Vec<u8> {
    let mut data = Vec::with_capacity(1 + 8 + 8 + 1 + 16);
    data.push(ROUTE_VIA_TOROSOL_POOL_TAG);
    data.extend_from_slice(&amount_in.to_le_bytes());
    data.extend_from_slice(&min_out.to_le_bytes());
    data.push(direction);
    data.extend_from_slice(&sqrt_price_limit.to_le_bytes());
    data
}

// =============================================================================
// Optional Burnt-toroSOL Sink & FeeLever / SlotReferenceFee Remaining Accounts
// =============================================================================

/// Optional tail accounts appended to any router instruction to enable:
/// - `RouterConfig` `FeeLever` (`AutoTwap` / `CreatorSet` / `Hybrid`)
/// - PR #1508 `SlotReferenceFee` per-actor quadratic repetition ratchet
/// - Atomic SOL router fee burn into the canonical `burnt-toroSOL` sink (`torosol-sink` PDA)
#[derive(Clone, Debug)]
pub struct RouterSinkTailAccounts {
    pub router_config: Pubkey,
    pub router_fee_vault: Pubkey,
    pub protocol_config: Pubkey,
    pub actor_ref_counter: Pubkey,
    pub torosol_sink_pda: Pubkey,
    pub torosol_sink_ata: Pubkey,
    pub torosol_stake_pool_program: Pubkey,
    pub torosol_stake_pool: Pubkey,
    pub torosol_withdraw_authority: Pubkey,
    pub torosol_reserve_stake: Pubkey,
    pub torosol_manager_fee_account: Pubkey,
    pub torosol_mint: Pubkey,
    pub torosol_token_program: Pubkey,
    pub clock_sysvar: Pubkey,
}

impl RouterSinkTailAccounts {
    pub const LEN: usize = 14;

    pub fn to_account_metas(&self) -> Vec<AccountMeta> {
        vec![
            AccountMeta::new(self.router_config, false),
            AccountMeta::new(self.router_fee_vault, false),
            AccountMeta::new(self.protocol_config, false),
            AccountMeta::new(self.actor_ref_counter, false),
            AccountMeta::new_readonly(self.torosol_sink_pda, false),
            AccountMeta::new(self.torosol_sink_ata, false),
            AccountMeta::new_readonly(self.torosol_stake_pool_program, false),
            AccountMeta::new(self.torosol_stake_pool, false),
            AccountMeta::new_readonly(self.torosol_withdraw_authority, false),
            AccountMeta::new(self.torosol_reserve_stake, false),
            AccountMeta::new(self.torosol_manager_fee_account, false),
            AccountMeta::new(self.torosol_mint, false),
            AccountMeta::new_readonly(self.torosol_token_program, false),
            AccountMeta::new_readonly(self.clock_sysvar, false),
        ]
    }
}

// =============================================================================
// Instruction Builders (100% PR #4 Ergonomics + Composed Routes)
// =============================================================================

/// Exact PR #4 `PermissionlessLstMint` account specification (`wSOL -> LST`).
#[derive(Clone, Debug)]
pub struct MintRouteAccounts {
    pub payer: Pubkey,
    pub swap_authority: Pubkey,
    pub wsol_source: Pubkey,
    pub lst_destination: Pubkey,
    pub wsol_mint: Pubkey,
    pub lst_mint: Pubkey,
    pub referral_token_account: Pubkey,
    pub native_token_program: Pubkey,
    pub lst_token_program: Pubkey,
    pub system_program: Pubkey,
    pub stake_pool_program: Pubkey,
    pub stake_pool: Pubkey,
    pub withdraw_authority: Pubkey,
    pub reserve_stake: Pubkey,
    pub manager_fee_account: Pubkey,
    pub sol_bridge: Pubkey,
    pub wsol_bridge: Pubkey,
}

/// Builds `lst_mint_from_wsol` (`tag = 34`) with optional burnt-toroSOL sink tail.
pub fn build_lst_mint_from_wsol_ix(
    router_program: Pubkey,
    acc: &MintRouteAccounts,
    amount_in: u64,
    minimum_out: u64,
    sink_tail: Option<&RouterSinkTailAccounts>,
) -> Result<Instruction, &'static str> {
    if !is_pinned_stake_pool_program(&acc.stake_pool_program) {
        return Err("stake_pool_program is not one of the 3 pinned SPL-family programs");
    }
    let (expected_withdraw, _) =
        derive_stake_pool_withdraw_authority(&acc.stake_pool, &acc.stake_pool_program);
    if acc.withdraw_authority != expected_withdraw {
        return Err("withdraw_authority does not match [stake_pool, \"withdraw\"] PDA");
    }
    let mut accounts = vec![
        AccountMeta::new(acc.payer, true),
        AccountMeta::new_readonly(acc.swap_authority, true),
        AccountMeta::new(acc.wsol_source, false),
        AccountMeta::new(acc.lst_destination, false),
        AccountMeta::new_readonly(acc.wsol_mint, false),
        AccountMeta::new(acc.lst_mint, false),
        AccountMeta::new(acc.referral_token_account, false),
        AccountMeta::new_readonly(acc.native_token_program, false),
        AccountMeta::new_readonly(acc.lst_token_program, false),
        AccountMeta::new_readonly(acc.system_program, false),
        AccountMeta::new_readonly(acc.stake_pool_program, false),
        AccountMeta::new(acc.stake_pool, false),
        AccountMeta::new_readonly(acc.withdraw_authority, false),
        AccountMeta::new(acc.reserve_stake, false),
        AccountMeta::new(acc.manager_fee_account, false),
        AccountMeta::new(acc.sol_bridge, false),
        AccountMeta::new(acc.wsol_bridge, false),
    ];
    if let Some(tail) = sink_tail {
        accounts.extend(tail.to_account_metas());
    }
    Ok(Instruction::new_with_bytes(
        router_program,
        &pack_two_u64_args(MINT_TAG, amount_in, minimum_out),
        accounts,
    ))
}

/// Exact PR #4 `PermissionlessLstRedeem` account specification (`LST -> wSOL`).
#[derive(Clone, Debug)]
pub struct RedeemRouteAccounts {
    pub swap_authority: Pubkey,
    pub lst_source: Pubkey,
    pub wsol_destination: Pubkey,
    pub wsol_mint: Pubkey,
    pub lst_mint: Pubkey,
    pub lst_token_program: Pubkey,
    pub native_token_program: Pubkey,
    pub stake_pool_program: Pubkey,
    pub stake_pool: Pubkey,
    pub withdraw_authority: Pubkey,
    pub reserve_stake: Pubkey,
    pub manager_fee_account: Pubkey,
    pub clock: Pubkey,
    pub stake_history: Pubkey,
    pub stake_program: Pubkey,
}

/// Builds `lst_redeem_to_wsol` (`tag = 35`) with optional burnt-toroSOL sink tail.
/// When `sink_tail` is `Some(_)`, appends `sol_bridge` + `system_program` + 13 sink accounts.
pub fn build_lst_redeem_to_wsol_ix(
    router_program: Pubkey,
    acc: &RedeemRouteAccounts,
    amount_in: u64,
    minimum_out: u64,
    sink_tail: Option<(&Pubkey, &Pubkey, &RouterSinkTailAccounts)>,
) -> Result<Instruction, &'static str> {
    if !is_pinned_stake_pool_program(&acc.stake_pool_program) {
        return Err("stake_pool_program is not one of the 3 pinned SPL-family programs");
    }
    let (expected_withdraw, _) =
        derive_stake_pool_withdraw_authority(&acc.stake_pool, &acc.stake_pool_program);
    if acc.withdraw_authority != expected_withdraw {
        return Err("withdraw_authority does not match [stake_pool, \"withdraw\"] PDA");
    }
    let mut accounts = vec![
        AccountMeta::new_readonly(acc.swap_authority, true),
        AccountMeta::new(acc.lst_source, false),
        AccountMeta::new(acc.wsol_destination, false),
        AccountMeta::new_readonly(acc.wsol_mint, false),
        AccountMeta::new(acc.lst_mint, false),
        AccountMeta::new_readonly(acc.lst_token_program, false),
        AccountMeta::new_readonly(acc.native_token_program, false),
        AccountMeta::new_readonly(acc.stake_pool_program, false),
        AccountMeta::new(acc.stake_pool, false),
        AccountMeta::new_readonly(acc.withdraw_authority, false),
        AccountMeta::new(acc.reserve_stake, false),
        AccountMeta::new(acc.manager_fee_account, false),
        AccountMeta::new_readonly(acc.clock, false),
        AccountMeta::new_readonly(acc.stake_history, false),
        AccountMeta::new_readonly(acc.stake_program, false),
    ];
    if let Some((sol_bridge, system_program, tail)) = sink_tail {
        accounts.push(AccountMeta::new(*sol_bridge, false));
        accounts.push(AccountMeta::new_readonly(*system_program, false));
        accounts.extend(tail.to_account_metas());
    }
    Ok(Instruction::new_with_bytes(
        router_program,
        &pack_two_u64_args(REDEEM_TAG, amount_in, minimum_out),
        accounts,
    ))
}

/// Atomic `LST_A -> SOL bridge -> LST_B` account specification (`tag = 36`).
#[derive(Clone, Debug)]
pub struct SwapLstToLstAccounts {
    pub swap_authority: Pubkey,
    pub lst_a_source: Pubkey,
    pub lst_b_destination: Pubkey,
    pub sol_bridge: Pubkey,
    pub system_program: Pubkey,
    pub clock: Pubkey,
    pub stake_history: Pubkey,
    pub stake_program: Pubkey,
    // Pool A (redeem leg)
    pub lst_a_mint: Pubkey,
    pub lst_a_token_program: Pubkey,
    pub pool_a_program: Pubkey,
    pub pool_a: Pubkey,
    pub pool_a_withdraw_authority: Pubkey,
    pub pool_a_reserve_stake: Pubkey,
    pub pool_a_manager_fee_account: Pubkey,
    // Pool B (mint leg)
    pub lst_b_mint: Pubkey,
    pub lst_b_token_program: Pubkey,
    pub pool_b_program: Pubkey,
    pub pool_b: Pubkey,
    pub pool_b_withdraw_authority: Pubkey,
    pub pool_b_reserve_stake: Pubkey,
    pub pool_b_manager_fee_account: Pubkey,
    pub pool_b_referral_token_account: Pubkey,
}

/// Builds `swap_lst_to_lst` (`tag = 36`).
pub fn build_swap_lst_to_lst_ix(
    router_program: Pubkey,
    acc: &SwapLstToLstAccounts,
    amount_in: u64,
    minimum_out: u64,
    sink_tail: Option<&RouterSinkTailAccounts>,
) -> Result<Instruction, &'static str> {
    if !is_pinned_stake_pool_program(&acc.pool_a_program)
        || !is_pinned_stake_pool_program(&acc.pool_b_program)
    {
        return Err("pool program is not one of the 3 pinned SPL-family programs");
    }
    let mut accounts = vec![
        AccountMeta::new_readonly(acc.swap_authority, true),
        AccountMeta::new(acc.lst_a_source, false),
        AccountMeta::new(acc.lst_b_destination, false),
        AccountMeta::new(acc.sol_bridge, false),
        AccountMeta::new_readonly(acc.system_program, false),
        AccountMeta::new_readonly(acc.clock, false),
        AccountMeta::new_readonly(acc.stake_history, false),
        AccountMeta::new_readonly(acc.stake_program, false),
        AccountMeta::new(acc.lst_a_mint, false),
        AccountMeta::new_readonly(acc.lst_a_token_program, false),
        AccountMeta::new_readonly(acc.pool_a_program, false),
        AccountMeta::new(acc.pool_a, false),
        AccountMeta::new_readonly(acc.pool_a_withdraw_authority, false),
        AccountMeta::new(acc.pool_a_reserve_stake, false),
        AccountMeta::new(acc.pool_a_manager_fee_account, false),
        AccountMeta::new(acc.lst_b_mint, false),
        AccountMeta::new_readonly(acc.lst_b_token_program, false),
        AccountMeta::new_readonly(acc.pool_b_program, false),
        AccountMeta::new(acc.pool_b, false),
        AccountMeta::new_readonly(acc.pool_b_withdraw_authority, false),
        AccountMeta::new(acc.pool_b_reserve_stake, false),
        AccountMeta::new(acc.pool_b_manager_fee_account, false),
        AccountMeta::new(acc.pool_b_referral_token_account, false),
    ];
    if let Some(tail) = sink_tail {
        accounts.extend(tail.to_account_metas());
    }
    Ok(Instruction::new_with_bytes(
        router_program,
        &pack_two_u64_args(SWAP_LST_TO_LST_TAG, amount_in, minimum_out),
        accounts,
    ))
}

/// Builds `router_init_referral` (`tag = 33`) to permissionlessly create `["fee", lst_mint]` PDA.
pub fn build_init_referral_ix(
    router_program: Pubkey,
    payer: Pubkey,
    lst_mint: Pubkey,
    lst_token_program: Pubkey,
) -> Instruction {
    let (referral_account, _) = derive_referral_account(&lst_mint, &router_program);
    let system_program: Pubkey = SYSTEM_PROGRAM_STR.parse().unwrap();
    Instruction::new_with_bytes(
        router_program,
        &[INIT_REFERRAL_TAG],
        vec![
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(lst_mint, false),
            AccountMeta::new(referral_account, false),
            AccountMeta::new_readonly(lst_token_program, false),
            AccountMeta::new_readonly(system_program, false),
        ],
    )
}

/// Builds `init_router_config` (`tag = 42`), funding `router_fee_vault` to rent-exempt
/// minimum (`Rent::get()?.try_minimum_balance(0)`, `650_240` lamports on SIMD-0437 mainnet)
/// and optionally pinning a canonical `toroSOL/wSOL` Orca Whirlpool oracle.
#[allow(clippy::too_many_arguments)]
pub fn build_init_router_config_ix(
    router_program: Pubkey,
    payer: Pubkey,
    aggro_preset: u8,
    mode: u8,
    initial_fee_bps: u16,
    min_fee_bps: u16,
    max_fee_bps: u16,
    crank_tip_bps: u16,
    reference_whirlpool: Option<Pubkey>,
) -> Instruction {
    let (router_config, _) = derive_router_config(&router_program);
    let (router_fee_vault, _) = derive_router_fee_vault(&router_program);
    let system_program: Pubkey = SYSTEM_PROGRAM_STR.parse().unwrap();
    let mut data = Vec::with_capacity(11);
    data.push(INIT_ROUTER_CONFIG_TAG);
    data.push(aggro_preset);
    data.push(mode);
    data.extend_from_slice(&initial_fee_bps.to_le_bytes());
    data.extend_from_slice(&min_fee_bps.to_le_bytes());
    data.extend_from_slice(&max_fee_bps.to_le_bytes());
    data.extend_from_slice(&crank_tip_bps.to_le_bytes());
    let mut accounts = vec![
        AccountMeta::new(payer, true),
        AccountMeta::new(router_config, false),
        AccountMeta::new(router_fee_vault, false),
        AccountMeta::new_readonly(system_program, false),
    ];
    if let Some(wp) = reference_whirlpool {
        accounts.push(AccountMeta::new_readonly(wp, false));
    }
    Instruction::new_with_bytes(router_program, &data, accounts)
}

/// Builds trustless permissionless `crank_router_fee_lever` (`tag = 43`, 1-byte payload `[43]`).
/// On-chain handler derives floor NAV from `TOROSOL_STAKE_POOL`, spot from pinned
/// `reference_whirlpool` (or `TOROSOL_STAKE_POOL` when unpinned), and volume from
/// `router_config.total_sol_routed`.
pub fn build_crank_router_fee_lever_ix(
    router_program: Pubkey,
    caller: Pubkey,
    reference_whirlpool: Option<Pubkey>,
) -> Instruction {
    let (router_config, _) = derive_router_config(&router_program);
    let (router_fee_vault, _) = derive_router_fee_vault(&router_program);
    let torosol_stake_pool: Pubkey = TOROSOL_STAKE_POOL_STR.parse().unwrap();
    let system_program: Pubkey = SYSTEM_PROGRAM_STR.parse().unwrap();
    Instruction::new_with_bytes(
        router_program,
        &[CRANK_ROUTER_FEE_LEVER_TAG],
        vec![
            AccountMeta::new(caller, true),
            AccountMeta::new(router_config, false),
            AccountMeta::new(router_fee_vault, false),
            AccountMeta::new_readonly(torosol_stake_pool, false),
            AccountMeta::new_readonly(reference_whirlpool.unwrap_or(torosol_stake_pool), false),
            AccountMeta::new_readonly(system_program, false),
        ],
    )
}

// =============================================================================
// Off-Chain Exact Quote Engine (SPL StakePool + PR #694 Wrap + T22 TransferFee)
// =============================================================================

/// Decoded SPL-family StakePool pricing snapshot (zero-dependency off-chain quote).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StakePoolQuoteState {
    pub total_lamports: u64,
    pub pool_token_supply: u64,
    /// `(numerator, denominator)` matching `spl_stake_pool::state::Fee`.
    pub sol_deposit_fee: (u64, u64),
    /// Percentage (`0..=100`) of deposit fee paid to `referrer_pool_tokens_account`.
    pub sol_referral_fee_pct: u8,
    /// `(numerator, denominator)` matching `spl_stake_pool::state::Fee`.
    pub sol_withdrawal_fee: (u64, u64),
    /// Active Token-2022 transfer fee bps on the LST mint (0 for legacy SPL).
    pub t22_transfer_fee_bps: u16,
    /// Active Token-2022 transfer fee max fee cap in atoms (0 for legacy SPL).
    pub t22_max_fee: u64,
}

impl StakePoolQuoteState {
    /// Decodes a live 611-byte SPL / Sanctum StakePool account buffer directly.
    /// Exact offsets verified against `spl-stake-pool` & `ngu-crank/program/src/cpi.rs`.
    pub fn decode_from_stake_pool_bytes(
        data: &[u8],
        t22_transfer_fee_bps: u16,
        t22_max_fee: u64,
    ) -> Result<Self, &'static str> {
        if data.len() < 331 || data[0] != 1 {
            return Err("invalid stake pool account header");
        }
        let u64_at = |o: usize| -> Result<u64, &'static str> {
            if o + 8 > data.len() {
                return Err("stake pool buffer truncated");
            }
            Ok(u64::from_le_bytes(data[o..o + 8].try_into().unwrap()))
        };
        let total_lamports = u64_at(258)?;
        let pool_token_supply = u64_at(266)?;

        let mut o = 330usize;
        let read_fee = |o: &mut usize| -> Result<(u64, u64), &'static str> {
            let den = u64_at(*o)?;
            let num = u64_at(*o + 8)?;
            *o += 16;
            Ok((num, den))
        };
        let skip_future = |o: &mut usize| -> Result<(), &'static str> {
            if *o >= data.len() {
                return Err("stake pool future fee truncated");
            }
            let tag = data[*o];
            *o += 1;
            if tag == 1 || tag == 2 {
                let _ = read_fee(o)?;
            }
            Ok(())
        };
        let skip_opt_pubkey = |o: &mut usize| -> Result<(), &'static str> {
            if *o >= data.len() {
                return Err("stake pool option pubkey truncated");
            }
            let tag = data[*o];
            *o += 1 + if tag == 1 { 32 } else { 0 };
            if *o > data.len() {
                return Err("stake pool pubkey payload truncated");
            }
            Ok(())
        };

        let _ = read_fee(&mut o)?; // epoch_fee
        skip_future(&mut o)?; // next_epoch_fee
        skip_opt_pubkey(&mut o)?; // preferred_deposit_validator_vote_address
        skip_opt_pubkey(&mut o)?; // preferred_withdraw_validator_vote_address
        let _ = read_fee(&mut o)?; // stake_deposit_fee
        let _ = read_fee(&mut o)?; // stake_withdrawal_fee
        skip_future(&mut o)?; // next_stake_withdrawal_fee
        if o >= data.len() {
            return Err("stake pool stake_referral_fee truncated");
        }
        o += 1; // stake_referral_fee
        skip_opt_pubkey(&mut o)?; // sol_deposit_authority
        let sol_deposit_fee = read_fee(&mut o)?;
        if o >= data.len() {
            return Err("stake pool sol_referral_fee truncated");
        }
        let sol_referral_fee_pct = data[o];
        o += 1;
        skip_opt_pubkey(&mut o)?; // sol_withdraw_authority
        let sol_withdrawal_fee = read_fee(&mut o)?;

        Ok(Self {
            total_lamports,
            pool_token_supply,
            sol_deposit_fee,
            sol_referral_fee_pct,
            sol_withdrawal_fee,
            t22_transfer_fee_bps,
            t22_max_fee,
        })
    }
}

/// Pricing snapshot for a `toro-wrap` PR #694 appreciating-floor vault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrapVaultQuoteState {
    pub escrow_balance: u64,
    pub wrapped_supply: u64,
    pub min_initial_wrap: u64,
    pub wrap_referral_bps: u16,
    pub unwrap_fee_bps: u16,
    pub underlying_t22_fee_bps: u16,
    pub underlying_t22_max_fee: u64,
}

/// Detailed quote breakdown returned by off-chain quote helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuoteBreakdown {
    pub amount_in: u64,
    pub amount_out: u64,
    pub router_fee_lamports: u64,
    pub referral_fee_tokens: u64,
    pub t22_transfer_fee_withheld: u64,
    pub intermediate_sol_lamports: u64,
}

/// Token-2022 exact transfer fee calculation (ceiling division, capped at `max_fee`).
pub fn calc_t22_transfer_fee(amount: u64, fee_bps: u16, max_fee: u64) -> u64 {
    if fee_bps == 0 || amount == 0 {
        return 0;
    }
    if fee_bps >= 10_000 {
        return amount.min(max_fee);
    }
    let raw = u128::from(amount)
        .saturating_mul(u128::from(fee_bps))
        .saturating_add(9_999)
        / 10_000;
    let fee = u64::try_from(raw).unwrap_or(u64::MAX);
    fee.min(max_fee).min(amount)
}

/// SPL StakePool `Fee::apply` (exact upstream formula: `ceil(amount * num / den)` or floor per SPL).
/// Upstream `spl_stake_pool::state::StakePool::calc_pool_tokens_sol_deposit_fee` uses floor division
/// for `calc_pool_tokens_for_deposit` and `calc_pool_tokens_sol_deposit_fee` uses `Fee::apply`
/// (ceiling division for withdrawal fee, floor for deposit fee -> checked below).
fn spl_fee_floor(amount: u64, (num, den): (u64, u64)) -> u64 {
    if den == 0 || num == 0 || amount == 0 {
        return 0;
    }
    let v = (u128::from(amount) * u128::from(num)) / u128::from(den);
    u64::try_from(v).unwrap_or(u64::MAX).min(amount)
}

fn spl_fee_ceil(amount: u64, (num, den): (u64, u64)) -> u64 {
    if den == 0 || num == 0 || amount == 0 {
        return 0;
    }
    let num128 = u128::from(amount) * u128::from(num);
    let den128 = u128::from(den);
    let v = (num128 + den128 - 1) / den128;
    u64::try_from(v).unwrap_or(u64::MAX).min(amount)
}

/// Quotes `lst_mint_from_wsol` (`wSOL -> SOL -> router_fee -> DepositSol -> LST`).
pub fn quote_lst_mint_from_wsol(
    amount_in_lamports: u64,
    pool: &StakePoolQuoteState,
    router_fee_bps: u16,
) -> Option<QuoteBreakdown> {
    if amount_in_lamports == 0 || router_fee_bps > 10_000 {
        return None;
    }
    let router_fee_lamports =
        u64::try_from(u128::from(amount_in_lamports) * u128::from(router_fee_bps) / 10_000).ok()?;
    let net_sol = amount_in_lamports.checked_sub(router_fee_lamports)?;
    if net_sol == 0 {
        return None;
    }
    let gross_lst = if pool.total_lamports == 0 || pool.pool_token_supply == 0 {
        net_sol
    } else {
        u64::try_from(
            u128::from(net_sol).checked_mul(u128::from(pool.pool_token_supply))?
                / u128::from(pool.total_lamports),
        )
        .ok()?
    };
    let deposit_fee = spl_fee_floor(gross_lst, pool.sol_deposit_fee);
    let referral_fee_tokens =
        u64::try_from(u128::from(deposit_fee) * u128::from(pool.sol_referral_fee_pct) / 100)
            .ok()?;
    let amount_out = gross_lst.checked_sub(deposit_fee)?;
    if amount_out == 0 {
        return None;
    }
    // StakePool mints directly to destination (`mint_to` incurs 0 T22 transfer fee).
    Some(QuoteBreakdown {
        amount_in: amount_in_lamports,
        amount_out,
        router_fee_lamports,
        referral_fee_tokens,
        t22_transfer_fee_withheld: 0,
        intermediate_sol_lamports: net_sol,
    })
}

/// Quotes `lst_redeem_to_wsol` (`LST -> WithdrawSol -> SOL -> router_fee -> wSOL`).
pub fn quote_lst_redeem_to_wsol(
    amount_in_lst: u64,
    pool: &StakePoolQuoteState,
    router_fee_bps: u16,
) -> Option<QuoteBreakdown> {
    if amount_in_lst == 0 || pool.pool_token_supply == 0 || router_fee_bps > 10_000 {
        return None;
    }
    let withdrawal_fee_tokens = spl_fee_ceil(amount_in_lst, pool.sol_withdrawal_fee);
    let burned_lst = amount_in_lst.checked_sub(withdrawal_fee_tokens)?;
    if burned_lst == 0 {
        return None;
    }
    // Note: StakePool transfers `withdrawal_fee_tokens` to manager_fee_account and burns `burned_lst`.
    // T22 transfer fee on fee transfer does not alter lamports returned for `burned_lst`.
    let gross_sol = u64::try_from(
        u128::from(burned_lst).checked_mul(u128::from(pool.total_lamports))?
            / u128::from(pool.pool_token_supply),
    )
    .ok()?;
    let router_fee_lamports =
        u64::try_from(u128::from(gross_sol) * u128::from(router_fee_bps) / 10_000).ok()?;
    let amount_out = gross_sol.checked_sub(router_fee_lamports)?;
    if amount_out == 0 {
        return None;
    }
    Some(QuoteBreakdown {
        amount_in: amount_in_lst,
        amount_out,
        router_fee_lamports,
        referral_fee_tokens: 0,
        t22_transfer_fee_withheld: 0,
        intermediate_sol_lamports: gross_sol,
    })
}

/// Quotes atomic `swap_lst_to_lst` (`LST_A -> SOL -> router_fee -> LST_B`).
pub fn quote_swap_lst_to_lst(
    amount_in_lst_a: u64,
    pool_a: &StakePoolQuoteState,
    pool_b: &StakePoolQuoteState,
    router_fee_bps: u16,
) -> Option<QuoteBreakdown> {
    let redeem = quote_lst_redeem_to_wsol(amount_in_lst_a, pool_a, router_fee_bps)?;
    let mint = quote_lst_mint_from_wsol(redeem.amount_out, pool_b, 0)?;
    Some(QuoteBreakdown {
        amount_in: amount_in_lst_a,
        amount_out: mint.amount_out,
        router_fee_lamports: redeem.router_fee_lamports,
        referral_fee_tokens: mint.referral_fee_tokens,
        t22_transfer_fee_withheld: 0,
        intermediate_sol_lamports: redeem.intermediate_sol_lamports,
    })
}

/// Quotes PR #694 `wrap_route` (`underlying -> wrapped`, accounting for underlying T22 fee + referral).
pub fn quote_wrap_route(amount_in: u64, vault: &WrapVaultQuoteState) -> Option<QuoteBreakdown> {
    if amount_in == 0 || vault.wrap_referral_bps > 100 {
        return None;
    }
    let t22_fee =
        calc_t22_transfer_fee(amount_in, vault.underlying_t22_fee_bps, vault.underlying_t22_max_fee);
    let actual_in = amount_in.checked_sub(t22_fee)?;
    if actual_in == 0 {
        return None;
    }
    let total_minted = if vault.wrapped_supply == 0 {
        if actual_in < vault.min_initial_wrap {
            return None;
        }
        actual_in
    } else {
        if vault.escrow_balance == 0 {
            return None;
        }
        u64::try_from(
            u128::from(actual_in).checked_mul(u128::from(vault.wrapped_supply))?
                / u128::from(vault.escrow_balance),
        )
        .ok()?
    };
    if total_minted == 0 {
        return None;
    }
    let referral_fee_tokens =
        u64::try_from(u128::from(total_minted) * u128::from(vault.wrap_referral_bps) / 10_000)
            .ok()?;
    let amount_out = total_minted.checked_sub(referral_fee_tokens)?;
    if amount_out == 0 {
        return None;
    }
    Some(QuoteBreakdown {
        amount_in,
        amount_out,
        router_fee_lamports: 0,
        referral_fee_tokens,
        t22_transfer_fee_withheld: t22_fee,
        intermediate_sol_lamports: 0,
    })
}

/// Quotes PR #694 `unwrap_route` (`wrapped -> underlying`, accounting for optional unwrap fee & underlying T22 fee).
pub fn quote_unwrap_route(amount_in: u64, vault: &WrapVaultQuoteState) -> Option<QuoteBreakdown> {
    if amount_in == 0 || vault.wrapped_supply == 0 || vault.escrow_balance == 0 {
        return None;
    }
    let gross_unwrapped = u64::try_from(
        u128::from(amount_in).checked_mul(u128::from(vault.escrow_balance))?
            / u128::from(vault.wrapped_supply),
    )
    .ok()?;
    let retained_fee =
        u64::try_from(u128::from(gross_unwrapped) * u128::from(vault.unwrap_fee_bps) / 10_000)
            .ok()?;
    let sent_from_escrow = gross_unwrapped.checked_sub(retained_fee)?;
    let t22_fee = calc_t22_transfer_fee(
        sent_from_escrow,
        vault.underlying_t22_fee_bps,
        vault.underlying_t22_max_fee,
    );
    let amount_out = sent_from_escrow.checked_sub(t22_fee)?;
    if amount_out == 0 {
        return None;
    }
    Some(QuoteBreakdown {
        amount_in,
        amount_out,
        router_fee_lamports: 0,
        referral_fee_tokens: 0,
        t22_transfer_fee_withheld: t22_fee,
        intermediate_sol_lamports: 0,
    })
}

/// Quotes composed `wsol_to_wrapped_lst` (`wSOL -> LST -> wrapped LST`).
pub fn quote_wsol_to_wrapped_lst(
    amount_in_lamports: u64,
    pool: &StakePoolQuoteState,
    vault: &WrapVaultQuoteState,
    router_fee_bps: u16,
) -> Option<QuoteBreakdown> {
    let mint = quote_lst_mint_from_wsol(amount_in_lamports, pool, router_fee_bps)?;
    let wrap = quote_wrap_route(mint.amount_out, vault)?;
    Some(QuoteBreakdown {
        amount_in: amount_in_lamports,
        amount_out: wrap.amount_out,
        router_fee_lamports: mint.router_fee_lamports,
        referral_fee_tokens: wrap.referral_fee_tokens,
        t22_transfer_fee_withheld: wrap.t22_transfer_fee_withheld,
        intermediate_sol_lamports: mint.intermediate_sol_lamports,
    })
}

/// Quotes composed `wrapped_lst_to_wsol` (`wrapped LST -> LST -> wSOL`).
pub fn quote_wrapped_lst_to_wsol(
    amount_in_wrapped: u64,
    vault: &WrapVaultQuoteState,
    pool: &StakePoolQuoteState,
    router_fee_bps: u16,
) -> Option<QuoteBreakdown> {
    let unwrap = quote_unwrap_route(amount_in_wrapped, vault)?;
    let redeem = quote_lst_redeem_to_wsol(unwrap.amount_out, pool, router_fee_bps)?;
    Some(QuoteBreakdown {
        amount_in: amount_in_wrapped,
        amount_out: redeem.amount_out,
        router_fee_lamports: redeem.router_fee_lamports,
        referral_fee_tokens: 0,
        t22_transfer_fee_withheld: unwrap.t22_transfer_fee_withheld,
        intermediate_sol_lamports: redeem.intermediate_sol_lamports,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pr4_wire_format_is_byte_exact() {
        let mint_data = pack_pr4_aggregator_args(MINT_TAG, 1_000_000_000);
        assert_eq!(mint_data.len(), PR4_ARGS_LEN);
        assert_eq!(mint_data[0], 34);
        assert_eq!(
            u64::from_le_bytes(mint_data[1..9].try_into().unwrap()),
            1_000_000_000
        );
        assert_eq!(u64::from_le_bytes(mint_data[9..17].try_into().unwrap()), 1);

        let redeem_data = pack_pr4_aggregator_args(REDEEM_TAG, 9_938);
        assert_eq!(redeem_data.len(), PR4_ARGS_LEN);
        assert_eq!(redeem_data[0], 35);
        assert_eq!(
            u64::from_le_bytes(redeem_data[1..9].try_into().unwrap()),
            9_938
        );
    }

    #[test]
    fn pinned_stake_pool_programs_reject_spoofs() {
        assert!(is_pinned_stake_pool_program(
            &SPL_STAKE_POOL_PROGRAM_STR.parse().unwrap()
        ));
        assert!(is_pinned_stake_pool_program(
            &SANCTUM_SPL_STAKE_POOL_PROGRAM_STR.parse().unwrap()
        ));
        assert!(is_pinned_stake_pool_program(
            &SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM_STR.parse().unwrap()
        ));
        assert!(!is_pinned_stake_pool_program(&toro_protocol_program_id()));
        assert!(!is_pinned_stake_pool_program(
            &PERMISSIONLESS_LST_LEGACY_ROUTER_STR.parse().unwrap()
        ));
    }

    #[test]
    fn quote_lst_swap_and_pr694_composition_math() {
        // Pool A: 2.0 SOL/LST, 0.5% withdrawal fee; Pool B: 1.0 SOL/LST, 0.25% deposit fee, 50% referral
        let pool_a = StakePoolQuoteState {
            total_lamports: 2_000_000_000,
            pool_token_supply: 1_000_000_000,
            sol_deposit_fee: (0, 10_000),
            sol_referral_fee_pct: 50,
            sol_withdrawal_fee: (50, 10_000),
            t22_transfer_fee_bps: 200,
            t22_max_fee: 100_000_000_000,
        };
        let pool_b = StakePoolQuoteState {
            total_lamports: 1_000_000_000,
            pool_token_supply: 1_000_000_000,
            sol_deposit_fee: (25, 10_000),
            sol_referral_fee_pct: 50,
            sol_withdrawal_fee: (0, 10_000),
            t22_transfer_fee_bps: 100,
            t22_max_fee: 100_000_000_000,
        };
        // Swap 1_000_000 LST_A -> LST_B with 10 bps router fee
        let q = quote_swap_lst_to_lst(1_000_000, &pool_a, &pool_b, 10).unwrap();
        // withdrawal_fee = ceil(1_000_000 * 50 / 10_000) = 5_000 -> burned = 995_000 -> gross_sol = 1_990_000
        // router_fee = floor(1_990_000 * 10 / 10_000) = 1_990 -> net_sol = 1_988_010
        // pool_b deposit_fee = floor(1_988_010 * 25 / 10_000) = 4_970 -> out = 1_983_040
        assert_eq!(q.intermediate_sol_lamports, 1_990_000);
        assert_eq!(q.router_fee_lamports, 1_990);
        assert_eq!(q.amount_out, 1_983_040);
        assert_eq!(q.referral_fee_tokens, 2_485);

        // PR #694 exact reference vector: supply=100_000, escrow=150_001, wrap(750) -> 499
        let vault = WrapVaultQuoteState {
            escrow_balance: 150_001,
            wrapped_supply: 100_000,
            min_initial_wrap: 1_000,
            wrap_referral_bps: 0,
            unwrap_fee_bps: 0,
            underlying_t22_fee_bps: 0,
            underlying_t22_max_fee: 0,
        };
        assert_eq!(quote_wrap_route(750, &vault).unwrap().amount_out, 499);
        assert_eq!(quote_unwrap_route(500, &vault).unwrap().amount_out, 750);
        assert!(quote_wrap_route(1, &vault).is_none()); // rounds to 0 -> rejected!
    }
}
