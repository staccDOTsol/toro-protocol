//! Permissionless Sanctum / PR-#4-inspired router for `toro-protocol` (Anchor v2 / Pinocchio).
//!
//! Single-program zero-CPI-overhead composition (`#701`, `#704`, `#705`, `#706`, `#707`,
//! `#709`, `#710`, `#722`, `#724`, `#728`, `#730`, `#735`, `#744`):
//!
//! - **ZERO registry, ZERO curator listing, ZERO admin gate**: routes ANY public SPL-family
//!   StakePool LST (`SPoo1Ku8`, `SP12tWFx`, `SPMBzsVU` — legacy SPL & Token-2022 transfer-fee LSTs!)
//!   and ANY `toro-wrap` PR #694 vault, plus ANY mandatory `Asset / toroSOL` Orca Whirlpool
//!   (including all 384 `12Nqk2jy` `proto25` configs!).
//! - **Exact PR #4 wire compatibility (`33/34/35`)**:
//!   - `#[discrim = 33]` `router_init_referral`: Permissionlessly creates `["fee", lst_mint]` PDA.
//!   - `#[discrim = 34]` `lst_mint_from_wsol(amount_in, min_out)`: Exact 17-byte PR #4 `PermissionlessLstMint`.
//!   - `#[discrim = 35]` `lst_redeem_to_wsol(amount_in, min_out)`: Exact 17-byte PR #4 `PermissionlessLstRedeem`.
//! - **Full Composable Single-Tx Atomic Routes (`36..=41`)**:
//!   - `#[discrim = 36]` `swap_lst_to_lst(amount_in, min_out)`: Atomic `LST_A <-> LST_B` via SOL bridge PDA.
//!   - `#[discrim = 37]` `wrap_route(amount_in, min_out)`: Direct zero-CPI composition with `wrap::wrap_internal`.
//!   - `#[discrim = 38]` `unwrap_route(amount_in, min_out)`: Direct zero-CPI composition with `wrap::unwrap_internal`.
//!   - `#[discrim = 39]` `wsol_to_wrapped_lst(amount_in, min_out)`: Atomic `wSOL -> StakePool LST -> PR #694 Wrap`.
//!   - `#[discrim = 40]` `wrapped_lst_to_wsol(amount_in, min_out)`: Atomic `PR #694 Unwrap -> StakePool LST -> wSOL`
//!     (auto-harvests any T22 withheld fee off ephemeral `lst_bridge` before closing!).
//!   - `#[discrim = 41]` `route_via_torosol_pool(amount_in, min_out, direction, sqrt_price_limit)`:
//!     Atomic `wSOL <-> toroSOL <-> ANY Asset` through `TOROSOL_STAKE_POOL` + mandatory `Asset/toroSOL` Whirlpool.
//! - **Unified `FeeLever` + `AggroPreset` + PR #1508 `SlotReferenceFee` + Permissionless Cranks (`42..=47`)**:
//!   - `#[discrim = 42]` `init_router_config`: Initializes `RouterConfig` with `AggroPreset` (`Chill`/`Balanced`/`MostAggro`).
//!   - `#[discrim = 43]` `crank_router_fee_lever`: Permissionless TWAP crank + `#730` surplus-only micro-bounty.
//!   - `#[discrim = 44]` `update_router_fee_lever`: Creator-only bounded override / tuning (ceiling non-increasing).
//!   - `#[discrim = 45]` `renounce_router_creator`: Irreversible creator renounce (`[0u8; 32]`).
//!   - `#[discrim = 46]` `quote_view`: Read-only on-chain quote (`set_return_data` + `emit!`).
//!   - `#[discrim = 47]` `flush_router_fee_vault_to_sink`: Permissionless `#730` bounty-incentivized flush of
//!     accumulated sub-threshold router fee SOL dust into `launchpad::burn_sol_to_torosol_sink_inner`!
//!
//! Owned by `@router-dev`. See `docs/pr4-okx-router-notes.md`.

use anchor_lang::{
    pinocchio::{
        cpi::{set_return_data, Signer as PSigner},
        sysvars::{clock::Clock, rent::Rent, Sysvar},
        AccountView,
    },
    prelude::*,
};

/// Non-inlined 32-byte address equality (matches `liq_manager::addr_eq`, keeps SBF `.text` compact).
#[inline(never)]
fn address_eq(a: &Address, b: &Address) -> bool {
    a.as_ref() == b.as_ref()
}
use pinocchio_system::instructions::{Allocate, Assign, CreateAccount, Transfer as SysTransfer};
use toro_common::{
    bps_mul_ceil, bps_mul_floor, calc_nav_x64, convert_floor_nonzero,
    derive_stake_pool_withdraw_authority, evaluate_single_actor, inspect_t22_mint_extensions,
    is_pinned_stake_pool_program, is_supported_token_program, ActorRefState, AggroPreset, FeeLever,
    FeeLeverConfig, FeeLeverMode, ParsedMint, ParsedStakePool, ParsedTokenAccount,
    ParsedTransferFeeConfig, ParsedWhirlpool, SlotReferenceFeeConfig, T22ExtensionFlags,
    TwapRingBuffer, EMPIRE_ORCA_CONFIG, MAX_CRANK_TIP_BPS, MAX_ROUTER_FEE_BPS, MEMO_PROGRAM_ID,
    ORCA_MAINNET_CONFIG, ORCA_WHIRLPOOL_PROGRAM_ID, Q64, STAKE_PROGRAM_ID, SYSTEM_PROGRAM_ID,
    SYSVAR_CLOCK_ID, SYSVAR_STAKE_HISTORY_ID, TOKEN_2022_PROGRAM_ID, TOKEN_ACCOUNT_BASE_LEN,
    TOKEN_PROGRAM_ID, TOROSOL_MINT, TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM, WSOL_MINT,
};

use crate::{
    cpi,
    launchpad::burn_sol_to_torosol_sink_inner,
    liq_manager::{evaluate_slot_ref_fee, ManagedPair, PairActorRef},
    state::{
        ActorRefCounter, ProtocolConfig, ToroError, ACTOR_REF_SEED, EVENT_AUTHORITY_SEED,
        MANAGED_PAIR_SEED, PROTOCOL_CONFIG_SEED, ROUTER_CONFIG_SEED, ROUTER_REFERRAL_SEED,
        ROUTER_SOL_BRIDGE_SEED, ROUTER_WSOL_BRIDGE_SEED, SINK_SOURCE_ROUTER_FEE,
        TOROSOL_SINK_VAULT_SEED, WRAP_VAULT_SEED,
    },
    wrap::{unwrap_internal, wrap_internal, WrapVault},
};

// =============================================================================
// Additional Router-Local PDA Seeds & Constants
// =============================================================================

/// System-owned PDA accumulating sub-threshold router fee SOL dust until viable for `toroSOL` burn.
pub const ROUTER_FEE_VAULT_SEED: &[u8] = b"router-fee-vault";
/// Ephemeral intermediate LST / `toroSOL` bridge PDA seed: `["lst-bridge", swap_authority, mint]`.
pub const ROUTER_LST_BRIDGE_SEED: &[u8] = b"lst-bridge";

/// Token-2022 native wSOL mint (`9pan9bMn5HatX4EJdBwg9VgCa7Uz5HL8N1m5D3NdXejP`, PR #4).
pub const WSOL_MINT_2022: Address =
    anchor_lang::address!("9pan9bMn5HatX4EJdBwg9VgCa7Uz5HL8N1m5D3NdXejP");

/// Minimum SOL deposit into `toroSOL` StakePool so `DepositSol` mints >= 1 atom even at >10x NAV.
pub const MIN_SINK_BURN_LAMPORTS: u64 = 10_000;
/// Hard cap on permissionless keeper micro-bounty paid strictly from fee surplus (`#730`: <= 250 bps).
pub const MAX_ROUTER_CRANK_BOUNTY_BPS: u16 = 250;
/// Hard anti-honeypot combined cap for additive `router_fee_lever.current_bps + PR #1508 slot_ref_bps`
/// (`#999`: base lever `<= MAX_ROUTER_FEE_BPS = 500`, PR #1508 ratchet `<= 2_500`, combined `<= 5_000` = 50%).
/// Strictly `< 10_000` so `fee_lamports` can NEVER reach 100% of `sol_volume`.
pub const MAX_COMBINED_ROUTER_FEE_BPS: u16 = 5_000;

/// Universal PR #1508 additive router fee composition (`#999`):
/// - Casual humans (`slot_ref_bps == 0`): pay exact realtime `router_fee_lever.current_bps` (`<= MAX_ROUTER_FEE_BPS`).
/// - Repeat bots (`slot_ref_bps > 0`): pay `base_bps + slot_ref_bps`, clamped strictly `<= MAX_COMBINED_ROUTER_FEE_BPS`.
#[inline]
pub fn compose_router_effective_bps(base_bps: u16, slot_ref_bps: u16) -> u16 {
    let base = core::cmp::min(base_bps, MAX_ROUTER_FEE_BPS);
    core::cmp::min(base.saturating_add(slot_ref_bps), MAX_COMBINED_ROUTER_FEE_BPS)
}

/// Route kinds emitted in `RouterSwapEvent` & accepted by `quote_view`.
pub const ROUTE_KIND_LST_MINT_FROM_WSOL: u8 = 0;
pub const ROUTE_KIND_LST_REDEEM_TO_WSOL: u8 = 1;
pub const ROUTE_KIND_SWAP_LST_TO_LST: u8 = 2;
pub const ROUTE_KIND_WRAP: u8 = 3;
pub const ROUTE_KIND_UNWRAP: u8 = 4;
pub const ROUTE_KIND_WSOL_TO_WRAPPED_LST: u8 = 5;
pub const ROUTE_KIND_WRAPPED_LST_TO_WSOL: u8 = 6;
pub const ROUTE_KIND_VIA_TOROSOL_POOL: u8 = 7;

/// Optional burnt-toroSOL sink tail in `remaining_accounts` (14 accounts):
/// `[0: router_config, 1: router_fee_vault, 2: protocol_config, 3: actor_ref_counter,
///   4: torosol_sink_pda, 5: torosol_sink_ata, 6: torosol_sp_prog, 7: torosol_sp,
///   8: torosol_withdraw_auth, 9: torosol_reserve, 10: torosol_manager_fee,
///   11: torosol_mint, 12: torosol_token_prog, 13: clock]`
pub const SINK_TAIL_LEN: usize = 14;
/// Optional Anchor v2 self-CPI event tail `[event_authority, self_program]`.
pub const EVENT_CPI_TAIL_LEN: usize = 2;

// =============================================================================
// Zero-Copy Pod State (`#[account]`)
// =============================================================================

/// Singleton router fee & repetition-ratchet config PDA (`[ROUTER_CONFIG_SEED]`).
///
/// NOTE: Routing NEVER requires `RouterConfig` to exist (zero registry, zero admin gate!).
/// When the 14-account sink tail is passed, applies unified `FeeLever` + `TwapRingBuffer` +
/// PR #1508 `SlotReferenceFee` and burns 100% of collected fees into the permanent `burnt-toroSOL` sink!
#[account]
pub struct RouterConfig {
    pub torosol_mint: Address,
    pub torosol_stake_pool: Address,
    /// Optional pinned canonical `toroSOL/wSOL` Orca Whirlpool oracle (`Address::default()`
    /// = StakePool NAV-only mode so `crank_router_fee_lever` NEVER trusts caller price args).
    pub reference_whirlpool: Address,
    pub total_routes: u64,
    pub total_sol_routed: u64,
    pub last_cranked_sol_routed: u64,
    pub total_fees_skimmed_lamports: u64,
    pub total_torosol_burned: u64,
    pub crank_tip_bps: u16,
    pub aggro_preset: u8,
    pub bump: u8,
    pub fee_vault_bump: u8,
    pub _pad: [u8; 3],
    pub fee_lever: FeeLever,
    pub slot_ref_config: SlotReferenceFeeConfig,
    pub twap_ring: TwapRingBuffer,
}

// =============================================================================
// Anchor v2 Events (Dual `emit!` + Truncation-Proof Self-CPI `EVENT_IX_TAG_LE`)
// Discriminator = `sha256("event:<StructName>")[..8]`
// =============================================================================

#[event]
pub struct RouterConfigInitialized {
    pub creator: anchor_lang::prelude::Address,
    pub aggro_preset: u8,
    pub mode: u8,
    pub initial_fee_bps: u16,
    pub max_fee_bps: u16,
}

#[event]
pub struct RouterSwapEvent {
    pub route_kind: u8,
    pub actor: anchor_lang::prelude::Address,
    pub input_mint: anchor_lang::prelude::Address,
    pub output_mint: anchor_lang::prelude::Address,
    pub amount_in: u64,
    pub amount_out: u64,
    pub router_fee_lamports: u64,
    pub slot_ref_bps: u16,
    pub torosol_burned: u64,
}

#[event]
pub struct RouterFeeLeverUpdated {
    pub actor: anchor_lang::prelude::Address,
    pub new_bps: u16,
    pub twap_vol_bps: u16,
    pub observed: u8,
    pub mode: u8,
}

#[event]
pub struct RouterSinkBurnEvent {
    pub sol_deposited: u64,
    pub torosol_burned: u64,
    pub total_router_torosol_burned: u64,
}

#[event]
pub struct RouterQuoteResult {
    pub route_kind: u8,
    pub amount_in: u64,
    pub quoted_out: u64,
    pub router_fee_lamports: u64,
    pub referral_fee_tokens: u64,
}

/// Detects optional trailing `[event_authority, self_program]` for truncation-proof
/// self-CPI events (`EVENT_IX_TAG_LE`) without altering PR #4 fixed account layouts!
fn detect_event_authority(tail: &[AccountView]) -> Option<(&AccountView, u8)> {
    if tail.len() < EVENT_CPI_TAIL_LEN {
        return None;
    }
    let event_authority = &tail[tail.len() - 2];
    let self_program = &tail[tail.len() - 1];
    if !address_eq(self_program.address(), &crate::ID) {
        return None;
    }
    let (expected_auth, bump) =
        Address::find_program_address(&[EVENT_AUTHORITY_SEED], &crate::ID);
    if address_eq(event_authority.address(), &expected_auth) {
        Some((event_authority, bump))
    } else {
        None
    }
}

macro_rules! emit_dual {
    ($ev:expr, $remaining:expr) => {{
        let __ev_val = $ev;
        emit!(__ev_val);
        if let Some((__ea, __bump)) = detect_event_authority($remaining) {
            cpi::try_emit_self_cpi_event(__ea, __bump, &__ev_val)?;
        }
    }};
}

/// Out-of-line `RouterSwapEvent` dual emitter (`emit!` + optional `emit_cpi!`) shared by
/// all 8 router swap instructions (`34..=41`) to keep ELF size compact!
#[inline(never)]
fn emit_router_swap_event(ev: RouterSwapEvent, remaining: &[AccountView]) -> Result<()> {
    emit!(ev);
    if let Some((ea, bump)) = detect_event_authority(remaining) {
        cpi::try_emit_self_cpi_event(ea, bump, &ev)?;
    }
    Ok(())
}

// =============================================================================
// Strict Zero-Trust StakePool, Mint & Token Account Verification (PR #4)
// =============================================================================

#[derive(Clone, Copy, Debug)]
pub struct VerifiedStakePool {
    pub pool: ParsedStakePool,
    pub mint: ParsedMint,
    pub withdraw_authority: Address,
    pub transfer_fee_cfg: Option<ParsedTransferFeeConfig>,
    pub t22_flags: T22ExtensionFlags,
    pub is_t22: bool,
}

/// Zero-trust on-chain verification of ANY public SPL-family StakePool & its LST mint:
/// 1. Pins `stake_pool_program` strictly to `{SPoo1Ku8, SP12tWFx, SPMBzsVU}` + executable.
/// 2. Verifies `stake_pool` owner == `stake_pool_program` and parses fixed + sequential fee layout.
/// 3. Re-derives `withdraw_authority = PDA([stake_pool, b"withdraw"], stake_pool_program)`
///    on-chain and asserts exact match against passed account, `stake_withdraw_bump_seed`,
///    AND `lst_mint.mint_authority`!
/// 4. Asserts `reserve_stake`, `lst_mint`, `manager_fee_account`, `lst_token_program` match header.
/// 5. Asserts `lst_mint` has `decimals == 9`, `freeze_authority == None`, and for Token-2022 mints
///    rejects seizing/freezing/non-transferable/unknown extensions (`permissionless.rs` policy).
#[inline(never)]
pub fn verify_stake_pool_and_mint(
    stake_pool_program: &AccountView,
    stake_pool: &AccountView,
    withdraw_authority: &AccountView,
    reserve_stake: &AccountView,
    manager_fee_account: &AccountView,
    lst_mint: &AccountView,
    lst_token_program: &AccountView,
) -> Result<VerifiedStakePool> {
    require!(
        is_pinned_stake_pool_program(stake_pool_program.address())
            && stake_pool_program.executable(),
        ToroError::InvalidStakePoolProgram
    );
    require!(
        address_eq(stake_pool.owner(), stake_pool_program.address()),
        ToroError::InvalidStakePool
    );

    let pool = {
        let data = stake_pool.try_borrow()?;
        ParsedStakePool::parse(&data).map_err(|_| ToroError::InvalidStakePool)?
    };

    require!(
        address_eq(lst_mint.address(), &pool.pool_mint)
            && address_eq(reserve_stake.address(), &pool.reserve_stake)
            && address_eq(manager_fee_account.address(), &pool.manager_fee_account)
            && address_eq(lst_token_program.address(), &pool.token_program_id),
        ToroError::InvalidStakePool
    );
    require!(
        is_supported_token_program(lst_token_program.address()) && lst_token_program.executable(),
        ToroError::InvalidTokenProgram
    );
    require!(
        address_eq(lst_mint.owner(), lst_token_program.address()),
        ToroError::InvalidMint
    );

    // Re-derive StakePool withdraw authority PDA strictly on-chain!
    let (expected_wa, expected_bump) =
        derive_stake_pool_withdraw_authority(stake_pool.address(), stake_pool_program.address());
    require!(
        address_eq(withdraw_authority.address(), &expected_wa)
            && expected_bump == pool.stake_withdraw_bump_seed,
        ToroError::InvalidWithdrawAuthority
    );

    let is_t22 = address_eq(lst_token_program.address(), &TOKEN_2022_PROGRAM_ID);
    let (mint, t22_flags, transfer_fee_cfg) = {
        let mint_data = lst_mint.try_borrow()?;
        let parsed = ParsedMint::parse(&mint_data).map_err(|_| ToroError::InvalidMint)?;
        require!(
            parsed.decimals == 9 && parsed.freeze_authority.is_none(),
            ToroError::InvalidMint
        );
        match parsed.mint_authority {
            Some(ref auth) if address_eq(auth, &expected_wa) => {}
            _ => return Err(ToroError::InvalidWithdrawAuthority.into()),
        }
        if is_t22 {
            let (flags, fee_cfg) =
                inspect_t22_mint_extensions(&mint_data).map_err(|_| ToroError::InvalidExtension)?;
            require!(
                !flags.has_permanent_delegate
                    && !flags.has_non_transferable
                    && !flags.has_pausable
                    && !flags.has_unknown_or_disallowed,
                ToroError::InvalidExtension
            );
            (parsed, flags, fee_cfg)
        } else {
            (parsed, T22ExtensionFlags::default(), None)
        }
    };

    Ok(VerifiedStakePool {
        pool,
        mint,
        withdraw_authority: expected_wa,
        transfer_fee_cfg,
        t22_flags,
        is_t22,
    })
}

/// Validates wSOL mint + native token program (supports SPL `So111...112` & T22 `9pan...Xejp`).
fn verify_wsol_mint(wsol_mint: &AccountView, native_token_program: &AccountView) -> Result<()> {
    let is_legacy = address_eq(wsol_mint.address(), &WSOL_MINT)
        && address_eq(native_token_program.address(), &TOKEN_PROGRAM_ID);
    let is_t22_native = address_eq(wsol_mint.address(), &WSOL_MINT_2022)
        && address_eq(native_token_program.address(), &TOKEN_2022_PROGRAM_ID);
    require!(
        (is_legacy || is_t22_native)
            && native_token_program.executable()
            && address_eq(wsol_mint.owner(), native_token_program.address()),
        ToroError::InvalidMint
    );
    Ok(())
}

/// Zero-copy token account validation (borrow dropped before returning so CPIs never fail!).
fn verify_token_account(
    acc: &AccountView,
    expected_token_program: &Address,
    expected_mint: &Address,
    expected_owner: Option<&Address>,
) -> Result<ParsedTokenAccount> {
    require!(
        address_eq(acc.owner(), expected_token_program),
        ToroError::InvalidTokenAccount
    );
    let parsed = {
        let d = acc.try_borrow()?;
        ParsedTokenAccount::parse(&d).map_err(|_| ToroError::InvalidTokenAccount)?
    };
    require!(
        address_eq(&parsed.mint, expected_mint),
        ToroError::InvalidTokenAccount
    );
    if let Some(owner) = expected_owner {
        require!(address_eq(&parsed.owner, owner), ToroError::Unauthorized);
    }
    Ok(parsed)
}

#[inline]
fn read_token_balance(
    acc: &AccountView,
    expected_token_program: &Address,
    expected_mint: &Address,
) -> Result<u64> {
    Ok(verify_token_account(acc, expected_token_program, expected_mint, None)?.amount)
}

/// Exact required token account byte length for a mint (SPL = 165 B;
/// Token-2022 with `TransferFeeConfig` = 178 B; with `TransferHook` = +5 B).
fn required_token_account_space(mint: &AccountView, token_program: &Address) -> Result<usize> {
    if !address_eq(token_program, &TOKEN_2022_PROGRAM_ID) {
        return Ok(TOKEN_ACCOUNT_BASE_LEN);
    }
    let data = mint.try_borrow()?;
    let (flags, _) = inspect_t22_mint_extensions(&data).map_err(|_| ToroError::InvalidExtension)?;
    let mut space = TOKEN_ACCOUNT_BASE_LEN;
    if flags.has_transfer_fee || flags.has_transfer_hook {
        space += 1;
        if flags.has_transfer_fee {
            space += 12; // 4-byte TLV header + 8-byte TransferFeeAmount
        }
        if flags.has_transfer_hook {
            space += 5; // 4-byte TLV header + 1-byte TransferHookAccount
        }
    }
    Ok(space)
}

/// Prefunding-DoS-safe PDA creation (handles pre-existing attacker lamports!).
/// Returns exact `fronted_by_payer` lamports transferred from `payer` to `target`.
#[inline(never)]
fn create_pda_account_allow_prefund(
    payer: &AccountView,
    target: &AccountView,
    space: usize,
    owner: &Address,
    pda_seeds: &[&[u8]],
) -> Result<u64> {
    let rent = Rent::get()?.try_minimum_balance(space)?;
    let existing = target.lamports();
    let seed_arr = cpi::make_signer_seeds(pda_seeds)?;
    let signer = [PSigner::from(&seed_arr[..pda_seeds.len()])];

    if existing == 0 {
        CreateAccount {
            from: payer,
            to: target,
            lamports: rent,
            space: space as u64,
            owner,
        }
        .invoke_signed(&signer)?;
        Ok(rent)
    } else {
        let shortfall = rent.saturating_sub(existing);
        if shortfall > 0 {
            SysTransfer {
                from: payer,
                to: target,
                lamports: shortfall,
            }
            .invoke()?;
        }
        Allocate {
            account: target,
            space: space as u64,
        }
        .invoke_signed(&signer)?;
        Assign {
            account: target,
            owner,
        }
        .invoke_signed(&signer)?;
        Ok(shortfall)
    }
}

/// Unwraps `amount_in` wSOL from `wsol_source` into `sol_bridge` PDA via ephemeral
/// `wsol_bridge` PDA (`["wsol", swap_authority, wsol_mint]`), refunding 100% of
/// fronted rent back to `payer` in the SAME instruction. Prefunding-DoS immune!
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn unwrap_wsol_into_sol_bridge(
    payer: &AccountView,
    swap_authority: &AccountView,
    wsol_source: &AccountView,
    wsol_mint: &AccountView,
    native_token_program: &AccountView,
    sol_bridge: &AccountView,
    sol_bridge_bump: u8,
    wsol_bridge: &AccountView,
    wsol_bridge_bump: u8,
    amount_in: u64,
) -> Result<()> {
    let wsol_bump = [wsol_bridge_bump];
    let wsol_seeds: &[&[u8]] = &[
        ROUTER_WSOL_BRIDGE_SEED,
        swap_authority.address().as_ref(),
        wsol_mint.address().as_ref(),
        &wsol_bump,
    ];
    let sol_bump = [sol_bridge_bump];
    let sol_seeds: &[&[u8]] = &[
        ROUTER_SOL_BRIDGE_SEED,
        swap_authority.address().as_ref(),
        &sol_bump,
    ];

    let pre_existing_wsol_lamports = wsol_bridge.lamports();
    let space = required_token_account_space(wsol_mint, native_token_program.address())?;
    let fronted_rent = create_pda_account_allow_prefund(
        payer,
        wsol_bridge,
        space,
        native_token_program.address(),
        wsol_seeds,
    )?;

    cpi::token_initialize_account3(
        native_token_program.address(),
        wsol_bridge,
        wsol_mint,
        sol_bridge.address(),
    )?;

    cpi::token_transfer_checked(
        native_token_program.address(),
        wsol_source,
        wsol_mint,
        wsol_bridge,
        swap_authority,
        amount_in,
        9,
        &[],
    )?;

    let sol_before = sol_bridge.lamports();
    cpi::token_close_account(
        native_token_program.address(),
        wsol_bridge,
        sol_bridge,
        sol_bridge,
        sol_seeds,
    )?;

    // Refund rent (+ any attacker prefund dust) back to payer so sol_bridge gains EXACT `amount_in`.
    let refund = fronted_rent
        .checked_add(pre_existing_wsol_lamports)
        .ok_or(ToroError::MathOverflow)?;
    if refund > 0 {
        cpi::system_transfer(sol_bridge, payer, refund, sol_seeds)?;
    }

    let net_gain = sol_bridge
        .lamports()
        .checked_sub(sol_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(net_gain == amount_in, ToroError::MathOverflow);
    Ok(())
}

// =============================================================================
// Optional Router Fee + PR #1508 SlotReferenceFee -> `burnt-toroSOL` Sink
// (Calls `launchpad::burn_sol_to_torosol_sink_inner` Directly — 0 Extra CPI!)
// =============================================================================

#[derive(Clone, Copy, Debug, Default)]
struct SinkSkimOutcome {
    pub fee_lamports: u64,
    pub slot_ref_bps: u16,
    pub torosol_burned: u64,
}

/// Returns excess lamports above the 0-byte system PDA rent-exempt floor (`Rent::get()?.try_minimum_balance(0)`,
/// `650_240` lamports on live SIMD-0437 mainnet) so `router_fee_vault` NEVER drops into sub-rent territory!
#[inline]
fn router_fee_vault_distributable(vault: &AccountView) -> Result<u64> {
    let rent_min = Rent::get()?.try_minimum_balance(0)?;
    Ok(vault.lamports().saturating_sub(rent_min))
}

/// Overflow-free `Q64` squaring: `floor(sqrt_price_x64^2 / 2^64)`.
#[inline]
fn sqrt_price_to_price_x64(sqrt_price_x64: u128) -> Result<u128> {
    require!(sqrt_price_x64 > 0, ToroError::InvalidPool);
    let hi = sqrt_price_x64 >> 64;
    let lo = sqrt_price_x64 & u128::from(u64::MAX);
    let hi_sq = hi
        .checked_mul(hi)
        .and_then(|v| v.checked_shl(64))
        .ok_or(ToroError::MathOverflow)?;
    let cross = hi
        .checked_mul(lo)
        .and_then(|v| v.checked_mul(2))
        .ok_or(ToroError::MathOverflow)?;
    let lo_sq = (lo * lo) >> 64;
    hi_sq
        .checked_add(cross)
        .and_then(|v| v.checked_add(lo_sq))
        .ok_or_else(|| ToroError::MathOverflow.into())
}

/// Overflow-free `Q64` reciprocal: `floor(2^128 / x)`.
#[inline]
fn q64_reciprocal(x: u128) -> Result<u128> {
    require!(x > 0, ToroError::MathOverflow);
    // Shift-normalized 2^32 long division identical to `toro_common::calc_relative_price_x64`.
    let q32 = 1u128 << 32;
    let hi = Q64 / x;
    let mut rem = Q64 % x;
    let mut den = x;
    let step_div = |r: &mut u128, d: &mut u128| -> u128 {
        if *r == 0 || *d == 0 {
            return 0;
        }
        if r.leading_zeros() < 32 {
            let shift = 32 - r.leading_zeros();
            *r >>= shift;
            *d = (*d >> shift).max(1);
        }
        let num = *r << 32;
        let q = num / *d;
        *r = num % *d;
        q
    };
    let mid = step_div(&mut rem, &mut den);
    let lo = step_div(&mut rem, &mut den);
    let frac = mid
        .checked_mul(q32)
        .and_then(|v| v.checked_add(lo))
        .ok_or(ToroError::MathOverflow)?;
    hi.checked_mul(Q64)
        .and_then(|v| v.checked_add(frac))
        .ok_or_else(|| ToroError::MathOverflow.into())
}

/// Verifies an Orca Whirlpool is a canonical `toroSOL / wSOL` pool (with active liquidity
/// and `whirlpools_config` in `{ORCA_MAINNET_CONFIG, EMPIRE_ORCA_CONFIG}`) and derives
/// `toroSOL` spot price in `SOL` (`Q64`).
fn whirlpool_torosol_price_x64(wp: &ParsedWhirlpool) -> Result<u128> {
    require!(wp.liquidity > 0 && wp.sqrt_price > 0, ToroError::InvalidPool);
    require!(
        address_eq(&wp.whirlpools_config, &ORCA_MAINNET_CONFIG)
            || address_eq(&wp.whirlpools_config, &EMPIRE_ORCA_CONFIG),
        ToroError::InvalidPool
    );
    let price_b_per_a = sqrt_price_to_price_x64(wp.sqrt_price)?;
    if address_eq(&wp.token_mint_a, &TOROSOL_MINT) && address_eq(&wp.token_mint_b, &WSOL_MINT) {
        Ok(price_b_per_a)
    } else if address_eq(&wp.token_mint_a, &WSOL_MINT)
        && address_eq(&wp.token_mint_b, &TOROSOL_MINT)
    {
        q64_reciprocal(price_b_per_a)
    } else {
        Err(ToroError::MustPairWithToroSol.into())
    }
}

/// Scans `remaining` for `WrapVault` PR #1508 accounts (`ActorRefCounter` PDA,
/// `protocol_fee_treasury`, and `ProtocolConfig` for `toroSOL` vaults).
/// Fails CLOSED whenever `wrap_vault.slot_ref_config.is_enabled()` and a required
/// account is omitted, read-only, or fails its 8-byte Anchor discriminator check!
#[inline(never)]
fn extract_wrap_pr1508_accounts(
    wrap_vault: &WrapVault,
    wrap_vault_addr: &Address,
    actor: &Address,
    require_treasury_for_wrap: bool,
    remaining: &[AccountView],
) -> Result<(
    Option<(AccountView, ActorRefState)>,
    Option<AccountView>,
    Option<AccountView>,
)> {
    let (expected_ar, _) = Address::find_program_address(
        &[ACTOR_REF_SEED, wrap_vault_addr.as_ref(), actor.as_ref()],
        &crate::ID,
    );
    let (expected_pc, _) = Address::find_program_address(&[PROTOCOL_CONFIG_SEED], &crate::ID);

    let mut actor_ref_found: Option<(AccountView, ActorRefState)> = None;
    let mut treasury_found: Option<AccountView> = None;
    let mut protocol_cfg_found: Option<AccountView> = None;

    for &acc in remaining {
        if actor_ref_found.is_none() && address_eq(acc.address(), &expected_ar) {
            require!(
                address_eq(acc.owner(), &crate::ID) && acc.is_writable(),
                ToroError::Unauthorized
            );
            let data = acc.try_borrow()?;
            let need = 8 + core::mem::size_of::<ActorRefCounter>();
            require!(
                data.len() == need && &data[..8] == ActorRefCounter::DISCRIMINATOR,
                ToroError::InvalidAccountOwner
            );
            let rec: &ActorRefCounter = bytemuck::from_bytes(&data[8..need]);
            require!(
                address_eq(&rec.scope, wrap_vault_addr) && address_eq(&rec.actor, actor),
                ToroError::Unauthorized
            );
            actor_ref_found = Some((acc, rec.state));
        } else if treasury_found.is_none()
            && address_eq(acc.address(), &wrap_vault.protocol_fee_treasury)
            && acc.is_writable()
        {
            treasury_found = Some(acc);
        } else if protocol_cfg_found.is_none()
            && address_eq(acc.address(), &expected_pc)
            && address_eq(acc.owner(), &crate::ID)
            && acc.is_writable()
        {
            let data = acc.try_borrow()?;
            let need = 8 + core::mem::size_of::<ProtocolConfig>();
            if data.len() == need && &data[..8] == ProtocolConfig::DISCRIMINATOR {
                protocol_cfg_found = Some(acc);
            }
        }
    }

    if wrap_vault.slot_ref_config.is_enabled() {
        require!(actor_ref_found.is_some(), ToroError::Unauthorized);
        if require_treasury_for_wrap && wrap_vault.protocol_fee_bps > 0 {
            if address_eq(&wrap_vault.unwrapped_mint, &TOROSOL_MINT) {
                require!(protocol_cfg_found.is_some(), ToroError::MissingSinkAccounts);
            } else {
                require!(treasury_found.is_some(), ToroError::MissingSinkAccounts);
            }
        }
    }

    Ok((actor_ref_found, treasury_found, protocol_cfg_found))
}

#[inline]
fn commit_wrap_actor_ref(actor_ref: Option<(AccountView, ActorRefState)>) -> Result<()> {
    if let Some((mut acc, updated_state)) = actor_ref {
        let mut data = acc.try_borrow_mut()?;
        let need = 8 + core::mem::size_of::<ActorRefCounter>();
        require!(
            data.len() == need && &data[..8] == ActorRefCounter::DISCRIMINATOR,
            ToroError::InvalidAccountOwner
        );
        let rec: &mut ActorRefCounter = bytemuck::from_bytes_mut(&mut data[8..need]);
        rec.state = updated_state;
    }
    Ok(())
}

/// Enforces P2-9 anti-bypass invariant: a caller may omit the 14-account `burnt-toroSOL`
/// sink tail ONLY if `RouterConfig` PDA (`[ROUTER_CONFIG_SEED]`) is explicitly passed AND
/// either uninitialized (`SystemProgram`, `0 B`) OR configured with `current_bps == 0` AND
/// PR #1508 `slot_ref_config` disabled. Whenever `current_bps > 0 || slot_ref_config.is_enabled()`,
/// omitting the sink tail FAILS CLOSED with `ToroError::MissingSinkAccounts`!
#[inline(never)]
fn verify_router_config_allows_zero_fee(rc_acc: &AccountView) -> Result<()> {
    let (expected_rc, _) = Address::find_program_address(&[ROUTER_CONFIG_SEED], &crate::ID);
    require!(
        address_eq(rc_acc.address(), &expected_rc),
        ToroError::MissingSinkAccounts
    );
    if address_eq(rc_acc.owner(), &SYSTEM_PROGRAM_ID) && rc_acc.data_len() == 0 {
        return Ok(());
    }
    require!(
        address_eq(rc_acc.owner(), &crate::ID),
        ToroError::InvalidAccountOwner
    );
    let d = rc_acc.try_borrow()?;
    let rc_len = 8 + core::mem::size_of::<RouterConfig>();
    require!(
        d.len() == rc_len && &d[..8] == RouterConfig::DISCRIMINATOR,
        ToroError::InvalidAccountOwner
    );
    let rc: &RouterConfig = bytemuck::from_bytes(&d[8..rc_len]);
    require!(
        rc.fee_lever.current_bps == 0 && !rc.slot_ref_config.is_enabled(),
        ToroError::MissingSinkAccounts
    );
    Ok(())
}

/// Enforces P2-9 `ManagedPair` PR #1508 SlotReferenceFee on `route_via_torosol_pool` (`disc 41`).
///
/// Caller MUST pass canonical `PDA(["managed-pair", asset_mint])` inside `remaining`:
/// - Uninitialized (`SystemProgram`, `0 B`): verified non-`ManagedPair` asset (e.g. USDC empire pool).
/// - Initialized & `mp.whirlpool == whirlpool`: REQUIRES writable `managed_pair`, `pair_actor_ref`
///   (`init_if_needed` PDA `["actor-ref", managed_pair, swap_authority]`), and target `pair_{torosol|asset}_ata`,
///   evaluates exact `liq_manager::evaluate_slot_ref_fee`, transfers `ref_fee` into the `ManagedPair`
///   PDA ATA, and increments `pending_slot_ref_*` + `withheld_*` + `total_fees_paid_*`!
/// Returns `(swap_amount_after_ref_fee, pair_slot_ref_bps)`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn maybe_collect_managed_pair_slot_ref(
    payer: &AccountView,
    swap_authority: &AccountView,
    asset_mint: &AccountView,
    whirlpool_acc: &AccountView,
    input_token_account: &AccountView,
    input_authority: &AccountView,
    input_authority_seeds: &[&[u8]],
    input_token_program: &Address,
    input_mint_view: &AccountView,
    input_is_torosol: bool,
    swap_input_amount: u64,
    remaining: &[AccountView],
) -> Result<(u64, u16)> {
    let (expected_pair, _) = Address::find_program_address(
        &[MANAGED_PAIR_SEED, asset_mint.address().as_ref()],
        &crate::ID,
    );
    let mut mp_acc = *remaining
        .iter()
        .find(|a| address_eq(a.address(), &expected_pair))
        .ok_or(ToroError::MissingSinkAccounts)?;

    // Verified non-ManagedPair asset (e.g. raw USDC empire pool).
    if address_eq(mp_acc.owner(), &SYSTEM_PROGRAM_ID) && mp_acc.data_len() == 0 {
        return Ok((swap_input_amount, 0));
    }

    require!(
        address_eq(mp_acc.owner(), &crate::ID),
        ToroError::InvalidAccountOwner
    );
    let mp_len = 8 + core::mem::size_of::<ManagedPair>();
    let (mp_whirlpool, target_pair_ata_key, asset_decimals) = {
        let d = mp_acc.try_borrow()?;
        require!(
            d.len() == mp_len && &d[..8] == ManagedPair::DISCRIMINATOR,
            ToroError::InvalidAccountOwner
        );
        let mp: &ManagedPair = bytemuck::from_bytes(&d[8..mp_len]);
        require!(
            address_eq(&mp.asset_mint, asset_mint.address()),
            ToroError::InvalidMint
        );
        let dst_key = if input_is_torosol {
            mp.pair_torosol_ata
        } else {
            mp.pair_asset_ata
        };
        (mp.whirlpool, dst_key, mp.asset_decimals)
    };

    // Only enforce ManagedPair SlotRef when routing through this ManagedPair's Whirlpool.
    if !address_eq(&mp_whirlpool, whirlpool_acc.address()) {
        return Ok((swap_input_amount, 0));
    }

    require!(mp_acc.is_writable(), ToroError::MissingSinkAccounts);
    let (expected_par, par_bump) = Address::find_program_address(
        &[
            ACTOR_REF_SEED,
            expected_pair.as_ref(),
            swap_authority.address().as_ref(),
        ],
        &crate::ID,
    );
    let mut par_acc = *remaining
        .iter()
        .find(|a| address_eq(a.address(), &expected_par))
        .ok_or(ToroError::MissingSinkAccounts)?;
    let dst_ata = *remaining
        .iter()
        .find(|a| address_eq(a.address(), &target_pair_ata_key))
        .ok_or(ToroError::MissingSinkAccounts)?;
    require!(
        par_acc.is_writable() && dst_ata.is_writable(),
        ToroError::MissingSinkAccounts
    );

    let par_len = 8 + core::mem::size_of::<PairActorRef>();
    if address_eq(par_acc.owner(), &SYSTEM_PROGRAM_ID) && par_acc.data_len() == 0 {
        let par_bump_slice = [par_bump];
        let par_seeds: &[&[u8]] = &[
            ACTOR_REF_SEED,
            expected_pair.as_ref(),
            swap_authority.address().as_ref(),
            &par_bump_slice,
        ];
        create_pda_account_allow_prefund(payer, &par_acc, par_len, &crate::ID, par_seeds)?;
        let mut d = par_acc.try_borrow_mut()?;
        d[..8].copy_from_slice(PairActorRef::DISCRIMINATOR);
        d[8..par_len].fill(0);
        let par: &mut PairActorRef = bytemuck::from_bytes_mut(&mut d[8..par_len]);
        par.managed_pair = expected_pair;
        par.actor = *swap_authority.address();
        par.bump = par_bump;
    }

    let clock = Clock::get()?;
    let (eff_bps, ref_fee) = {
        require!(
            address_eq(par_acc.owner(), &crate::ID),
            ToroError::InvalidAccountOwner
        );
        let mut mp_d = mp_acc.try_borrow_mut()?;
        let mp: &mut ManagedPair = bytemuck::from_bytes_mut(&mut mp_d[8..mp_len]);
        let mut par_d = par_acc.try_borrow_mut()?;
        require!(
            par_d.len() == par_len && &par_d[..8] == PairActorRef::DISCRIMINATOR,
            ToroError::InvalidAccountOwner
        );
        let par: &mut PairActorRef = bytemuck::from_bytes_mut(&mut par_d[8..par_len]);
        require!(
            address_eq(&par.managed_pair, &expected_pair)
                && address_eq(&par.actor, swap_authority.address()),
            ToroError::Unauthorized
        );

        let mut cfg = mp.slot_ref_config;
        let mut v_slot = mp.vault_slot_ref_slot;
        let mut v_scnt = mp.vault_slot_ref_count;
        let mut v_win = mp.vault_window;
        let mut v_wcnt = mp.vault_window_count;
        let mut a_slot = par.slot;
        let mut a_scnt = par.slot_count;
        let mut a_win = par.window;
        let mut a_wcnt = par.window_count;

        let res = evaluate_slot_ref_fee(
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
            swap_input_amount,
        )?;
        mp.slot_ref_config = cfg;
        mp.vault_slot_ref_slot = v_slot;
        mp.vault_slot_ref_count = v_scnt;
        mp.vault_window = v_win;
        mp.vault_window_count = v_wcnt;
        par.slot = a_slot;
        par.slot_count = a_scnt;
        par.window = a_win;
        par.window_count = a_wcnt;
        res
    };

    let swap_amount = swap_input_amount
        .checked_sub(ref_fee)
        .ok_or(ToroError::ZeroOutput)?;
    require!(swap_amount > 0, ToroError::ZeroOutput);

    if ref_fee > 0 {
        let pre_bal = read_token_balance(&dst_ata, input_token_program, input_mint_view.address())?;
        let decimals = if input_is_torosol { 9 } else { asset_decimals };
        cpi::token_transfer_checked(
            input_token_program,
            input_token_account,
            input_mint_view,
            &dst_ata,
            input_authority,
            ref_fee,
            decimals,
            input_authority_seeds,
        )?;
        let post_bal = read_token_balance(&dst_ata, input_token_program, input_mint_view.address())?;
        let actual_ref_fee = post_bal.saturating_sub(pre_bal);

        let mut mp_d = mp_acc.try_borrow_mut()?;
        let mp: &mut ManagedPair = bytemuck::from_bytes_mut(&mut mp_d[8..mp_len]);
        let mut par_d = par_acc.try_borrow_mut()?;
        let par: &mut PairActorRef = bytemuck::from_bytes_mut(&mut par_d[8..par_len]);
        if input_is_torosol {
            mp.pending_slot_ref_torosol = mp.pending_slot_ref_torosol.saturating_add(actual_ref_fee);
            mp.slot_ref_config.withheld_torosol =
                mp.slot_ref_config.withheld_torosol.saturating_add(actual_ref_fee);
            par.total_fees_paid_torosol = par.total_fees_paid_torosol.saturating_add(actual_ref_fee);
        } else {
            mp.pending_slot_ref_asset = mp.pending_slot_ref_asset.saturating_add(actual_ref_fee);
            mp.slot_ref_config.withheld_asset =
                mp.slot_ref_config.withheld_asset.saturating_add(actual_ref_fee);
            par.total_fees_paid_asset = par.total_fees_paid_asset.saturating_add(actual_ref_fee);
        }
    }

    Ok((swap_amount, eff_bps))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn maybe_skim_and_burn_to_torosol_sink(
    sol_source_pda: &AccountView,
    sol_source_seeds: &[&[u8]],
    actor_key: &Address,
    sol_volume: u64,
    system_program: &AccountView,
    remaining: &[AccountView],
) -> Result<SinkSkimOutcome> {
    if sol_volume == 0 {
        return Ok(SinkSkimOutcome::default());
    }
    require!(!remaining.is_empty(), ToroError::MissingSinkAccounts);

    let (expected_rc, _) = Address::find_program_address(&[ROUTER_CONFIG_SEED], &crate::ID);
    let (expected_vault, vault_bump) =
        Address::find_program_address(&[ROUTER_FEE_VAULT_SEED], &crate::ID);

    // P2-9 mandatory sink check: omit 14-account sink tail ONLY when RouterConfig PDA is
    // explicitly passed AND uninitialized or configured with 0 fee + PR #1508 disabled!
    if remaining.len() < SINK_TAIL_LEN
        || !address_eq(remaining[1].address(), &expected_vault)
        || (address_eq(remaining[0].address(), &expected_rc)
            && address_eq(remaining[0].owner(), &SYSTEM_PROGRAM_ID)
            && remaining[0].data_len() == 0)
    {
        verify_router_config_allows_zero_fee(&remaining[0])?;
        return Ok(SinkSkimOutcome::default());
    }

    let mut router_config_acc = remaining[0];
    let router_fee_vault = remaining[1];
    let mut protocol_config_acc = remaining[2];
    let mut actor_ref_acc = remaining[3];
    let torosol_sink_pda = remaining[4];
    let torosol_sink_ata = remaining[5];
    let torosol_sp_prog = remaining[6];
    let torosol_sp = remaining[7];
    let torosol_withdraw_auth = remaining[8];
    let torosol_reserve = remaining[9];
    let torosol_manager_fee = remaining[10];
    let torosol_mint = remaining[11];
    let torosol_token_prog = remaining[12];
    let clock_acc = remaining[13];

    let (expected_pc, _) = Address::find_program_address(&[PROTOCOL_CONFIG_SEED], &crate::ID);
    let (expected_sink, _) = Address::find_program_address(&[TOROSOL_SINK_VAULT_SEED], &crate::ID);

    require!(
        address_eq(router_config_acc.address(), &expected_rc)
            && address_eq(router_config_acc.owner(), &crate::ID)
            && router_config_acc.is_writable()
            && address_eq(router_fee_vault.address(), &expected_vault)
            && router_fee_vault.is_writable()
            && address_eq(protocol_config_acc.address(), &expected_pc)
            && address_eq(protocol_config_acc.owner(), &crate::ID)
            && protocol_config_acc.is_writable()
            && address_eq(torosol_sink_pda.address(), &expected_sink)
            && address_eq(clock_acc.address(), &SYSVAR_CLOCK_ID),
        ToroError::Unauthorized
    );

    let clock = Clock::get()?;

    // 1. Evaluate RouterConfig FeeLever + PR #1508 SlotReferenceFee (borrow dropped before CPIs!).
    let (effective_bps, slot_ref_bps) = {
        let mut rc_data = router_config_acc.try_borrow_mut()?;
        let rc_len = 8 + core::mem::size_of::<RouterConfig>();
        require!(
            rc_data.len() == rc_len && &rc_data[..8] == RouterConfig::DISCRIMINATOR,
            ToroError::InvalidAccountOwner
        );
        let rc: &mut RouterConfig = bytemuck::from_bytes_mut(&mut rc_data[8..rc_len]);

        let base_bps = rc.fee_lever.current_bps;
        let mut srf_bps = 0u16;

        // Fail-closed PR #1508 check: whenever `slot_ref_config.is_enabled()`, a valid
        // initialized writable `ActorRefCounter` PDA MUST be passed (no silent bypass!).
        if rc.slot_ref_config.is_enabled() {
            let (expected_ar, _) = Address::find_program_address(
                &[ACTOR_REF_SEED, expected_rc.as_ref(), actor_key.as_ref()],
                &crate::ID,
            );
            require!(
                address_eq(actor_ref_acc.address(), &expected_ar)
                    && address_eq(actor_ref_acc.owner(), &crate::ID)
                    && actor_ref_acc.is_writable(),
                ToroError::Unauthorized
            );
            let mut ar_data = actor_ref_acc.try_borrow_mut()?;
            let ar_len = 8 + core::mem::size_of::<ActorRefCounter>();
            require!(
                ar_data.len() == ar_len && &ar_data[..8] == ActorRefCounter::DISCRIMINATOR,
                ToroError::InvalidAccountOwner
            );
            let ar: &mut ActorRefCounter = bytemuck::from_bytes_mut(&mut ar_data[8..ar_len]);
            require!(
                address_eq(&ar.scope, &expected_rc) && address_eq(&ar.actor, actor_key),
                ToroError::Unauthorized
            );
            let quote = evaluate_single_actor(
                &mut rc.slot_ref_config,
                &mut ar.state,
                sol_volume,
                clock.slot,
            )?;
            srf_bps = quote.effective_bps;
        }

        // Universal PR #1508 additive composition (`#999`):
        // effective_bps = realtime router_fee_lever.current_bps + PR #1508 slot_ref ratchet!
        let eff = compose_router_effective_bps(base_bps, srf_bps);
        rc.total_routes = rc.total_routes.saturating_add(1);
        rc.total_sol_routed = rc.total_sol_routed.saturating_add(sol_volume);
        (eff, srf_bps)
    };

    // Humans (`slot_ref_bps == 0`) use floor rounding matching `quote_view` / off-chain quotes;
    // repeat bots (`slot_ref_bps > 0`) use exact PR #1508 ceiling rounding so ratchet fees never round to 0!
    let fee_lamports = if slot_ref_bps > 0 {
        bps_mul_ceil(sol_volume, effective_bps)?
    } else {
        bps_mul_floor(sol_volume, effective_bps)?
    };
    if fee_lamports == 0 {
        return Ok(SinkSkimOutcome {
            fee_lamports: 0,
            slot_ref_bps,
            torosol_burned: 0,
        });
    }
    require!(fee_lamports < sol_volume, ToroError::ZeroOutput);

    // 2. Transfer fee_lamports into rent-exempt 0-custody `router_fee_vault` PDA.
    let rent_min = Rent::get()?.try_minimum_balance(0)?;
    cpi::system_transfer(sol_source_pda, &router_fee_vault, fee_lamports, sol_source_seeds)?;
    require!(
        router_fee_vault.lamports() >= rent_min,
        ToroError::InsufficientLiquidity
    );

    // 3. Auto-flush ONLY excess above rent_min into canonical `burnt-toroSOL` sink once viable!
    let distributable = router_fee_vault.lamports().saturating_sub(rent_min);
    let event_auth = detect_event_authority(&remaining[SINK_TAIL_LEN..]);
    let mut torosol_burned = 0u64;

    if distributable >= MIN_SINK_BURN_LAMPORTS {
        let vault_bump_slice = [vault_bump];
        let vault_seeds: &[&[u8]] = &[ROUTER_FEE_VAULT_SEED, &vault_bump_slice];

        // ProtocolConfig is NEVER passed into external CPIs, so borrowing its Pod slice here is safe.
        let mut pc_data = protocol_config_acc.try_borrow_mut()?;
        let pc_len = 8 + core::mem::size_of::<ProtocolConfig>();
        require!(
            pc_data.len() == pc_len && &pc_data[..8] == ProtocolConfig::DISCRIMINATOR,
            ToroError::InvalidAccountOwner
        );
        let pc: &mut ProtocolConfig = bytemuck::from_bytes_mut(&mut pc_data[8..pc_len]);

        torosol_burned = burn_sol_to_torosol_sink_inner(
            pc,
            &router_fee_vault,
            vault_seeds,
            &torosol_sink_pda,
            &torosol_sink_ata,
            &torosol_sp_prog,
            &torosol_sp,
            &torosol_withdraw_auth,
            &torosol_reserve,
            &torosol_manager_fee,
            &torosol_sink_ata,
            &torosol_mint,
            system_program,
            &torosol_token_prog,
            distributable,
            1,
            SINK_SOURCE_ROUTER_FEE,
            event_auth,
        )?;
    }

    let total_router_burned = {
        let mut rc_data = router_config_acc.try_borrow_mut()?;
        let rc_len = 8 + core::mem::size_of::<RouterConfig>();
        require!(
            rc_data.len() == rc_len && &rc_data[..8] == RouterConfig::DISCRIMINATOR,
            ToroError::InvalidAccountOwner
        );
        let rc: &mut RouterConfig = bytemuck::from_bytes_mut(&mut rc_data[8..rc_len]);
        rc.total_fees_skimmed_lamports = rc
            .total_fees_skimmed_lamports
            .saturating_add(fee_lamports);
        rc.total_torosol_burned = rc.total_torosol_burned.saturating_add(torosol_burned);
        rc.total_torosol_burned
    };

    if torosol_burned > 0 {
        emit_dual!(
            RouterSinkBurnEvent {
                sol_deposited: distributable,
                torosol_burned,
                total_router_torosol_burned: total_router_burned,
            },
            &remaining[SINK_TAIL_LEN..]
        );
    }

    Ok(SinkSkimOutcome {
        fee_lamports,
        slot_ref_bps,
        torosol_burned,
    })
}

// =============================================================================
// Instruction 33: `router_init_referral` (PR #4 tag 33 — `["fee", lst_mint]`)
// =============================================================================

#[derive(Accounts)]
pub struct RouterInitReferral {
    #[account(mut)]
    pub payer: Signer,
    pub lst_mint: UncheckedAccount,
    #[account(mut)]
    pub referral_token_account: UncheckedAccount,
    pub lst_token_program: UncheckedAccount,
    pub system_program: Program<System>,
}

pub fn handle_router_init_referral(ctx: &mut Context<RouterInitReferral>) -> Result<()> {
    let lst_token_program = ctx.accounts.lst_token_program.account();
    let lst_mint = ctx.accounts.lst_mint.account();
    let referral = ctx.accounts.referral_token_account.account();

    require!(
        is_supported_token_program(lst_token_program.address()) && lst_token_program.executable(),
        ToroError::InvalidTokenProgram
    );
    require!(
        address_eq(lst_mint.owner(), lst_token_program.address()),
        ToroError::InvalidMint
    );

    let (expected_ref, bump) = Address::find_program_address(
        &[ROUTER_REFERRAL_SEED, lst_mint.address().as_ref()],
        &crate::ID,
    );
    require!(
        address_eq(referral.address(), &expected_ref),
        ToroError::Unauthorized
    );

    // Idempotent if already initialized for this mint & owned by itself!
    if address_eq(referral.owner(), lst_token_program.address())
        && referral.data_len() >= TOKEN_ACCOUNT_BASE_LEN
    {
        verify_token_account(
            referral,
            lst_token_program.address(),
            lst_mint.address(),
            Some(&expected_ref),
        )?;
        return Ok(());
    }

    let space = required_token_account_space(lst_mint, lst_token_program.address())?;
    let bump_slice = [bump];
    let seeds: &[&[u8]] = &[
        ROUTER_REFERRAL_SEED,
        lst_mint.address().as_ref(),
        &bump_slice,
    ];

    create_pda_account_allow_prefund(
        ctx.accounts.payer.account(),
        referral,
        space,
        lst_token_program.address(),
        seeds,
    )?;

    cpi::token_initialize_account3(
        lst_token_program.address(),
        referral,
        lst_mint,
        &expected_ref,
    )?;
    Ok(())
}

// =============================================================================
// Instruction 34: `lst_mint_from_wsol` (Exact PR #4 `PermissionlessLstMint`)
// =============================================================================

#[derive(Accounts)]
pub struct LstMintFromWsol {
    #[account(mut)]
    pub payer: Signer,
    pub swap_authority: Signer,
    #[account(mut)]
    pub wsol_source: UncheckedAccount,
    #[account(mut)]
    pub lst_destination: UncheckedAccount,
    pub wsol_mint: UncheckedAccount,
    #[account(mut)]
    pub lst_mint: UncheckedAccount,
    #[account(mut)]
    pub referral_token_account: UncheckedAccount,
    pub native_token_program: UncheckedAccount,
    pub lst_token_program: UncheckedAccount,
    pub system_program: Program<System>,
    pub stake_pool_program: UncheckedAccount,
    #[account(mut)]
    pub stake_pool: UncheckedAccount,
    pub withdraw_authority: UncheckedAccount,
    #[account(mut)]
    pub reserve_stake: UncheckedAccount,
    #[account(mut)]
    pub manager_fee_account: UncheckedAccount,
    #[account(mut)]
    pub sol_bridge: UncheckedAccount,
    #[account(mut)]
    pub wsol_bridge: UncheckedAccount,
}

pub fn handle_lst_mint_from_wsol(
    ctx: &mut Context<LstMintFromWsol>,
    amount_in: u64,
    min_out: u64,
) -> Result<()> {
    require!(amount_in > 0 && min_out > 0, ToroError::ZeroAmount);

    let payer = *ctx.accounts.payer.account();
    let swap_authority = *ctx.accounts.swap_authority.account();
    let wsol_source = *ctx.accounts.wsol_source.account();
    let lst_destination = *ctx.accounts.lst_destination.account();
    let wsol_mint = *ctx.accounts.wsol_mint.account();
    let lst_mint = *ctx.accounts.lst_mint.account();
    let referral_token_account = *ctx.accounts.referral_token_account.account();
    let native_token_program = *ctx.accounts.native_token_program.account();
    let lst_token_program = *ctx.accounts.lst_token_program.account();
    let system_program = *ctx.accounts.system_program.account();
    let stake_pool_program = *ctx.accounts.stake_pool_program.account();
    let stake_pool = *ctx.accounts.stake_pool.account();
    let withdraw_authority = *ctx.accounts.withdraw_authority.account();
    let reserve_stake = *ctx.accounts.reserve_stake.account();
    let manager_fee_account = *ctx.accounts.manager_fee_account.account();
    let sol_bridge = *ctx.accounts.sol_bridge.account();
    let wsol_bridge = *ctx.accounts.wsol_bridge.account();

    verify_wsol_mint(&wsol_mint, &native_token_program)?;
    verify_token_account(
        &wsol_source,
        native_token_program.address(),
        wsol_mint.address(),
        Some(swap_authority.address()),
    )?;
    let verified = verify_stake_pool_and_mint(
        &stake_pool_program,
        &stake_pool,
        &withdraw_authority,
        &reserve_stake,
        &manager_fee_account,
        &lst_mint,
        &lst_token_program,
    )?;
    require!(!verified.pool.sol_deposit_gated, ToroError::StakePoolGated);

    let dest_before =
        read_token_balance(&lst_destination, lst_token_program.address(), lst_mint.address())?;
    verify_token_account(
        &referral_token_account,
        lst_token_program.address(),
        lst_mint.address(),
        None,
    )?;

    let (expected_sol_bridge, sol_bump) = Address::find_program_address(
        &[ROUTER_SOL_BRIDGE_SEED, swap_authority.address().as_ref()],
        &crate::ID,
    );
    let (expected_wsol_bridge, wsol_bump) = Address::find_program_address(
        &[
            ROUTER_WSOL_BRIDGE_SEED,
            swap_authority.address().as_ref(),
            wsol_mint.address().as_ref(),
        ],
        &crate::ID,
    );
    require!(
        address_eq(sol_bridge.address(), &expected_sol_bridge)
            && address_eq(wsol_bridge.address(), &expected_wsol_bridge),
        ToroError::Unauthorized
    );

    unwrap_wsol_into_sol_bridge(
        &payer,
        &swap_authority,
        &wsol_source,
        &wsol_mint,
        &native_token_program,
        &sol_bridge,
        sol_bump,
        &wsol_bridge,
        wsol_bump,
        amount_in,
    )?;

    let sol_bump_slice = [sol_bump];
    let sol_seeds: &[&[u8]] = &[
        ROUTER_SOL_BRIDGE_SEED,
        swap_authority.address().as_ref(),
        &sol_bump_slice,
    ];

    let remaining = ctx.remaining_accounts();
    let sink_outcome = maybe_skim_and_burn_to_torosol_sink(
        &sol_bridge,
        sol_seeds,
        swap_authority.address(),
        amount_in,
        &system_program,
        remaining,
    )?;

    let net_sol = amount_in
        .checked_sub(sink_outcome.fee_lamports)
        .ok_or(ToroError::MathOverflow)?;
    require!(net_sol > 0, ToroError::ZeroOutput);

    cpi::deposit_sol_with_slippage(
        stake_pool_program.address(),
        &stake_pool,
        &withdraw_authority,
        &reserve_stake,
        &sol_bridge,
        &lst_destination,
        &manager_fee_account,
        &referral_token_account,
        &lst_mint,
        &system_program,
        &lst_token_program,
        net_sol,
        min_out,
        sol_seeds,
    )?;

    // Strict post-CPI destination balance delta guard (100% T22 transfer-fee safe!).
    let dest_after =
        read_token_balance(&lst_destination, lst_token_program.address(), lst_mint.address())?;
    let actual_out = dest_after
        .checked_sub(dest_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(actual_out > 0, ToroError::ZeroOutput);
    require!(actual_out >= min_out, ToroError::SlippageExceeded);

    emit_router_swap_event(
        RouterSwapEvent {
            route_kind: ROUTE_KIND_LST_MINT_FROM_WSOL,
            actor: *swap_authority.address(),
            input_mint: *wsol_mint.address(),
            output_mint: *lst_mint.address(),
            amount_in,
            amount_out: actual_out,
            router_fee_lamports: sink_outcome.fee_lamports,
            slot_ref_bps: sink_outcome.slot_ref_bps,
            torosol_burned: sink_outcome.torosol_burned,
        },
        remaining,
    )?;
    Ok(())
}

// =============================================================================
// Instruction 35: `lst_redeem_to_wsol` (Exact PR #4 `PermissionlessLstRedeem`)
// =============================================================================

#[derive(Accounts)]
pub struct LstRedeemToWsol {
    pub swap_authority: Signer,
    #[account(mut)]
    pub lst_source: UncheckedAccount,
    #[account(mut)]
    pub wsol_destination: UncheckedAccount,
    pub wsol_mint: UncheckedAccount,
    #[account(mut)]
    pub lst_mint: UncheckedAccount,
    pub lst_token_program: UncheckedAccount,
    pub native_token_program: UncheckedAccount,
    pub stake_pool_program: UncheckedAccount,
    #[account(mut)]
    pub stake_pool: UncheckedAccount,
    pub withdraw_authority: UncheckedAccount,
    #[account(mut)]
    pub reserve_stake: UncheckedAccount,
    #[account(mut)]
    pub manager_fee_account: UncheckedAccount,
    pub clock: UncheckedAccount,
    pub stake_history: UncheckedAccount,
    pub stake_program: UncheckedAccount,
}

pub fn handle_lst_redeem_to_wsol(
    ctx: &mut Context<LstRedeemToWsol>,
    amount_in: u64,
    min_out: u64,
) -> Result<()> {
    require!(amount_in > 0 && min_out > 0, ToroError::ZeroAmount);

    let swap_authority = *ctx.accounts.swap_authority.account();
    let lst_source = *ctx.accounts.lst_source.account();
    let wsol_destination = *ctx.accounts.wsol_destination.account();
    let wsol_mint = *ctx.accounts.wsol_mint.account();
    let lst_mint = *ctx.accounts.lst_mint.account();
    let lst_token_program = *ctx.accounts.lst_token_program.account();
    let native_token_program = *ctx.accounts.native_token_program.account();
    let stake_pool_program = *ctx.accounts.stake_pool_program.account();
    let stake_pool = *ctx.accounts.stake_pool.account();
    let withdraw_authority = *ctx.accounts.withdraw_authority.account();
    let reserve_stake = *ctx.accounts.reserve_stake.account();
    let manager_fee_account = *ctx.accounts.manager_fee_account.account();
    let clock = *ctx.accounts.clock.account();
    let stake_history = *ctx.accounts.stake_history.account();
    let stake_program = *ctx.accounts.stake_program.account();

    verify_wsol_mint(&wsol_mint, &native_token_program)?;
    require!(
        address_eq(clock.address(), &SYSVAR_CLOCK_ID)
            && address_eq(stake_history.address(), &SYSVAR_STAKE_HISTORY_ID)
            && address_eq(stake_program.address(), &STAKE_PROGRAM_ID),
        ToroError::InvalidStakePool
    );
    let verified = verify_stake_pool_and_mint(
        &stake_pool_program,
        &stake_pool,
        &withdraw_authority,
        &reserve_stake,
        &manager_fee_account,
        &lst_mint,
        &lst_token_program,
    )?;
    require!(!verified.pool.sol_withdraw_gated, ToroError::StakePoolGated);

    verify_token_account(
        &lst_source,
        lst_token_program.address(),
        lst_mint.address(),
        Some(swap_authority.address()),
    )?;
    let dest_before = read_token_balance(
        &wsol_destination,
        native_token_program.address(),
        wsol_mint.address(),
    )?;

    let remaining = ctx.remaining_accounts();
    let mut sink_outcome = SinkSkimOutcome::default();
    let (expected_sol_bridge, sol_bump) = Address::find_program_address(
        &[ROUTER_SOL_BRIDGE_SEED, swap_authority.address().as_ref()],
        &crate::ID,
    );

    if remaining.len() >= 2 + SINK_TAIL_LEN
        && address_eq(remaining[0].address(), &expected_sol_bridge)
        && address_eq(remaining[1].address(), &SYSTEM_PROGRAM_ID)
    {
        let sol_bridge = remaining[0];
        let system_program = remaining[1];

        let sol_before = sol_bridge.lamports();
        cpi::withdraw_sol_with_slippage(
            stake_pool_program.address(),
            &stake_pool,
            &withdraw_authority,
            &swap_authority,
            &lst_source,
            &reserve_stake,
            &sol_bridge,
            &manager_fee_account,
            &lst_mint,
            &clock,
            &stake_history,
            &stake_program,
            &lst_token_program,
            amount_in,
            1,
            &[],
        )?;
        let sol_received = sol_bridge
            .lamports()
            .checked_sub(sol_before)
            .ok_or(ToroError::MathOverflow)?;
        require!(sol_received > 0, ToroError::ZeroOutput);

        let sol_bump_slice = [sol_bump];
        let sol_seeds: &[&[u8]] = &[
            ROUTER_SOL_BRIDGE_SEED,
            swap_authority.address().as_ref(),
            &sol_bump_slice,
        ];

        sink_outcome = maybe_skim_and_burn_to_torosol_sink(
            &sol_bridge,
            sol_seeds,
            swap_authority.address(),
            sol_received,
            &system_program,
            &remaining[2..],
        )?;

        let net_sol = sol_received
            .checked_sub(sink_outcome.fee_lamports)
            .ok_or(ToroError::MathOverflow)?;
        require!(net_sol >= min_out, ToroError::SlippageExceeded);

        cpi::system_transfer(&sol_bridge, &wsol_destination, net_sol, sol_seeds)?;
        cpi::token_sync_native(native_token_program.address(), &wsol_destination)?;
    } else {
        // P2-9 mandatory sink check: direct 0-fee fast path requires explicit RouterConfig PDA
        // proving uninitialized OR `current_bps == 0 && !slot_ref_config.is_enabled()`!
        require!(!remaining.is_empty(), ToroError::MissingSinkAccounts);
        verify_router_config_allows_zero_fee(&remaining[0])?;
        cpi::withdraw_sol_with_slippage(
            stake_pool_program.address(),
            &stake_pool,
            &withdraw_authority,
            &swap_authority,
            &lst_source,
            &reserve_stake,
            &wsol_destination,
            &manager_fee_account,
            &lst_mint,
            &clock,
            &stake_history,
            &stake_program,
            &lst_token_program,
            amount_in,
            min_out,
            &[],
        )?;
        cpi::token_sync_native(native_token_program.address(), &wsol_destination)?;
    }

    let dest_after = read_token_balance(
        &wsol_destination,
        native_token_program.address(),
        wsol_mint.address(),
    )?;
    let actual_out = dest_after
        .checked_sub(dest_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(actual_out > 0, ToroError::ZeroOutput);
    require!(actual_out >= min_out, ToroError::SlippageExceeded);

    emit_router_swap_event(
        RouterSwapEvent {
            route_kind: ROUTE_KIND_LST_REDEEM_TO_WSOL,
            actor: *swap_authority.address(),
            input_mint: *lst_mint.address(),
            output_mint: *wsol_mint.address(),
            amount_in,
            amount_out: actual_out,
            router_fee_lamports: sink_outcome.fee_lamports,
            slot_ref_bps: sink_outcome.slot_ref_bps,
            torosol_burned: sink_outcome.torosol_burned,
        },
        remaining,
    )?;
    Ok(())
}

// =============================================================================
// Instruction 36: `swap_lst_to_lst` (Sanctum-Inspired Atomic `LST_A <-> LST_B`)
// =============================================================================

#[derive(Accounts)]
pub struct SwapLstToLst {
    pub swap_authority: Signer,
    #[account(mut)]
    pub lst_a_source: UncheckedAccount,
    #[account(mut)]
    pub lst_b_destination: UncheckedAccount,
    #[account(mut)]
    pub sol_bridge: UncheckedAccount,
    pub system_program: Program<System>,
    pub clock: UncheckedAccount,
    pub stake_history: UncheckedAccount,
    pub stake_program: UncheckedAccount,
    // Pool A (redeem leg)
    #[account(mut)]
    pub lst_a_mint: UncheckedAccount,
    pub lst_a_token_program: UncheckedAccount,
    pub pool_a_program: UncheckedAccount,
    #[account(mut)]
    pub pool_a: UncheckedAccount,
    pub pool_a_withdraw_authority: UncheckedAccount,
    #[account(mut)]
    pub pool_a_reserve_stake: UncheckedAccount,
    #[account(mut)]
    pub pool_a_manager_fee_account: UncheckedAccount,
    // Pool B (mint leg)
    #[account(mut)]
    pub lst_b_mint: UncheckedAccount,
    pub lst_b_token_program: UncheckedAccount,
    pub pool_b_program: UncheckedAccount,
    #[account(mut)]
    pub pool_b: UncheckedAccount,
    pub pool_b_withdraw_authority: UncheckedAccount,
    #[account(mut)]
    pub pool_b_reserve_stake: UncheckedAccount,
    #[account(mut)]
    pub pool_b_manager_fee_account: UncheckedAccount,
    #[account(mut)]
    pub pool_b_referral_token_account: UncheckedAccount,
}

pub fn handle_swap_lst_to_lst(
    ctx: &mut Context<SwapLstToLst>,
    amount_in: u64,
    min_out: u64,
) -> Result<()> {
    require!(amount_in > 0 && min_out > 0, ToroError::ZeroAmount);

    let swap_authority = *ctx.accounts.swap_authority.account();
    let lst_a_source = *ctx.accounts.lst_a_source.account();
    let lst_b_destination = *ctx.accounts.lst_b_destination.account();
    let sol_bridge = *ctx.accounts.sol_bridge.account();
    let system_program = *ctx.accounts.system_program.account();
    let clock = *ctx.accounts.clock.account();
    let stake_history = *ctx.accounts.stake_history.account();
    let stake_program = *ctx.accounts.stake_program.account();

    let lst_a_mint = *ctx.accounts.lst_a_mint.account();
    let lst_a_token_program = *ctx.accounts.lst_a_token_program.account();
    let pool_a_program = *ctx.accounts.pool_a_program.account();
    let pool_a = *ctx.accounts.pool_a.account();
    let pool_a_wa = *ctx.accounts.pool_a_withdraw_authority.account();
    let pool_a_reserve = *ctx.accounts.pool_a_reserve_stake.account();
    let pool_a_mgr_fee = *ctx.accounts.pool_a_manager_fee_account.account();

    let lst_b_mint = *ctx.accounts.lst_b_mint.account();
    let lst_b_token_program = *ctx.accounts.lst_b_token_program.account();
    let pool_b_program = *ctx.accounts.pool_b_program.account();
    let pool_b = *ctx.accounts.pool_b.account();
    let pool_b_wa = *ctx.accounts.pool_b_withdraw_authority.account();
    let pool_b_reserve = *ctx.accounts.pool_b_reserve_stake.account();
    let pool_b_mgr_fee = *ctx.accounts.pool_b_manager_fee_account.account();
    let pool_b_ref = *ctx.accounts.pool_b_referral_token_account.account();

    require!(
        !address_eq(pool_a.address(), pool_b.address())
            && !address_eq(lst_a_mint.address(), lst_b_mint.address())
            && !address_eq(lst_a_source.address(), lst_b_destination.address()),
        ToroError::DuplicateAccount
    );
    require!(
        address_eq(clock.address(), &SYSVAR_CLOCK_ID)
            && address_eq(stake_history.address(), &SYSVAR_STAKE_HISTORY_ID)
            && address_eq(stake_program.address(), &STAKE_PROGRAM_ID),
        ToroError::InvalidStakePool
    );

    let va = verify_stake_pool_and_mint(
        &pool_a_program,
        &pool_a,
        &pool_a_wa,
        &pool_a_reserve,
        &pool_a_mgr_fee,
        &lst_a_mint,
        &lst_a_token_program,
    )?;
    let vb = verify_stake_pool_and_mint(
        &pool_b_program,
        &pool_b,
        &pool_b_wa,
        &pool_b_reserve,
        &pool_b_mgr_fee,
        &lst_b_mint,
        &lst_b_token_program,
    )?;
    require!(
        !va.pool.sol_withdraw_gated && !vb.pool.sol_deposit_gated,
        ToroError::StakePoolGated
    );

    verify_token_account(
        &lst_a_source,
        lst_a_token_program.address(),
        lst_a_mint.address(),
        Some(swap_authority.address()),
    )?;
    verify_token_account(
        &pool_b_ref,
        lst_b_token_program.address(),
        lst_b_mint.address(),
        None,
    )?;
    let dest_b_before =
        read_token_balance(&lst_b_destination, lst_b_token_program.address(), lst_b_mint.address())?;

    let (expected_sol_bridge, sol_bump) = Address::find_program_address(
        &[ROUTER_SOL_BRIDGE_SEED, swap_authority.address().as_ref()],
        &crate::ID,
    );
    require!(
        address_eq(sol_bridge.address(), &expected_sol_bridge),
        ToroError::Unauthorized
    );

    let sol_before = sol_bridge.lamports();
    cpi::withdraw_sol_with_slippage(
        pool_a_program.address(),
        &pool_a,
        &pool_a_wa,
        &swap_authority,
        &lst_a_source,
        &pool_a_reserve,
        &sol_bridge,
        &pool_a_mgr_fee,
        &lst_a_mint,
        &clock,
        &stake_history,
        &stake_program,
        &lst_a_token_program,
        amount_in,
        1,
        &[],
    )?;
    let sol_received = sol_bridge
        .lamports()
        .checked_sub(sol_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(sol_received > 0, ToroError::ZeroOutput);

    let sol_bump_slice = [sol_bump];
    let sol_seeds: &[&[u8]] = &[
        ROUTER_SOL_BRIDGE_SEED,
        swap_authority.address().as_ref(),
        &sol_bump_slice,
    ];

    let remaining = ctx.remaining_accounts();
    let sink_outcome = maybe_skim_and_burn_to_torosol_sink(
        &sol_bridge,
        sol_seeds,
        swap_authority.address(),
        sol_received,
        &system_program,
        remaining,
    )?;

    let net_sol = sol_received
        .checked_sub(sink_outcome.fee_lamports)
        .ok_or(ToroError::MathOverflow)?;
    require!(net_sol > 0, ToroError::ZeroOutput);

    cpi::deposit_sol_with_slippage(
        pool_b_program.address(),
        &pool_b,
        &pool_b_wa,
        &pool_b_reserve,
        &sol_bridge,
        &lst_b_destination,
        &pool_b_mgr_fee,
        &pool_b_ref,
        &lst_b_mint,
        &system_program,
        &lst_b_token_program,
        net_sol,
        min_out,
        sol_seeds,
    )?;

    let dest_b_after =
        read_token_balance(&lst_b_destination, lst_b_token_program.address(), lst_b_mint.address())?;
    let actual_out = dest_b_after
        .checked_sub(dest_b_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(actual_out > 0, ToroError::ZeroOutput);
    require!(actual_out >= min_out, ToroError::SlippageExceeded);

    emit_router_swap_event(
        RouterSwapEvent {
            route_kind: ROUTE_KIND_SWAP_LST_TO_LST,
            actor: *swap_authority.address(),
            input_mint: *lst_a_mint.address(),
            output_mint: *lst_b_mint.address(),
            amount_in,
            amount_out: actual_out,
            router_fee_lamports: sink_outcome.fee_lamports,
            slot_ref_bps: sink_outcome.slot_ref_bps,
            torosol_burned: sink_outcome.torosol_burned,
        },
        remaining,
    )?;
    Ok(())
}

// =============================================================================
// Instructions 37 & 38: `wrap_route` & `unwrap_route`
// Direct zero-CPI composition with `crate::wrap::{wrap_internal, unwrap_internal}`!
// =============================================================================

#[derive(Accounts)]
pub struct WrapRoute {
    pub swap_authority: Signer,
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    #[account(mut)]
    pub unwrapped_mint: UncheckedAccount,
    pub unwrapped_token_program: UncheckedAccount,
    #[account(mut)]
    pub wrapped_mint: UncheckedAccount,
    pub wrapped_token_program: UncheckedAccount,
    #[account(mut)]
    pub escrow: UncheckedAccount,
    #[account(mut)]
    pub user_unwrapped_source: UncheckedAccount,
    #[account(mut)]
    pub user_wrapped_destination: UncheckedAccount,
    #[account(mut)]
    pub referrer_wrapped_account: UncheckedAccount,
}

pub fn handle_wrap_route(
    ctx: &mut Context<WrapRoute>,
    amount_in: u64,
    min_out: u64,
) -> Result<()> {
    require!(amount_in > 0 && min_out > 0, ToroError::ZeroAmount);
    require!(
        address_eq(ctx.accounts.wrapped_token_program.address(), &TOKEN_2022_PROGRAM_ID),
        ToroError::InvalidTokenProgram
    );
    let clock = Clock::get()?;
    let unwrapped_tp = *ctx.accounts.unwrapped_token_program.address();
    let actor = *ctx.accounts.swap_authority.address();
    let in_mint = *ctx.accounts.unwrapped_mint.address();
    let out_mint = *ctx.accounts.wrapped_mint.address();
    let wrap_vault_addr = *ctx.accounts.wrap_vault.account().address();

    let referrer_view = if !address_eq(
        ctx.accounts.referrer_wrapped_account.address(),
        ctx.accounts.user_wrapped_destination.address(),
    ) {
        Some(*ctx.accounts.referrer_wrapped_account.account())
    } else {
        None
    };

    let swap_auth_view = *ctx.accounts.swap_authority.account();
    let user_src_view = *ctx.accounts.user_unwrapped_source.account();
    let user_dst_view = *ctx.accounts.user_wrapped_destination.account();
    let unwrapped_mint_view = *ctx.accounts.unwrapped_mint.account();
    let wrapped_mint_view = *ctx.accounts.wrapped_mint.account();
    let escrow_view = *ctx.accounts.escrow.account();

    let wrap_vault_copy = *ctx.accounts.wrap_vault;
    let (mut actor_ref, treasury_view, mut protocol_cfg_acc) = extract_wrap_pr1508_accounts(
        &wrap_vault_copy,
        &wrap_vault_addr,
        &actor,
        true,
        ctx.remaining_accounts(),
    )?;

    let outcome = if let Some(ref mut pc_acc) = protocol_cfg_acc {
        let mut pc_data = pc_acc.try_borrow_mut()?;
        let pc_len = 8 + core::mem::size_of::<ProtocolConfig>();
        let pc: &mut ProtocolConfig = bytemuck::from_bytes_mut(&mut pc_data[8..pc_len]);
        wrap_internal(
            &mut ctx.accounts.wrap_vault,
            Some(pc),
            swap_auth_view,
            user_src_view,
            user_dst_view,
            referrer_view,
            unwrapped_mint_view,
            wrapped_mint_view,
            escrow_view,
            treasury_view,
            &unwrapped_tp,
            actor_ref.as_mut().map(|(_, s)| s),
            amount_in,
            min_out,
            clock.unix_timestamp,
            clock.slot,
        )?
    } else {
        wrap_internal(
            &mut ctx.accounts.wrap_vault,
            None,
            swap_auth_view,
            user_src_view,
            user_dst_view,
            referrer_view,
            unwrapped_mint_view,
            wrapped_mint_view,
            escrow_view,
            treasury_view,
            &unwrapped_tp,
            actor_ref.as_mut().map(|(_, s)| s),
            amount_in,
            min_out,
            clock.unix_timestamp,
            clock.slot,
        )?
    };
    commit_wrap_actor_ref(actor_ref)?;

    emit_router_swap_event(
        RouterSwapEvent {
            route_kind: ROUTE_KIND_WRAP,
            actor,
            input_mint: in_mint,
            output_mint: out_mint,
            amount_in,
            amount_out: outcome.user_wrapped_out,
            router_fee_lamports: 0,
            slot_ref_bps: 0,
            torosol_burned: 0,
        },
        ctx.remaining_accounts(),
    )?;
    Ok(())
}

#[derive(Accounts)]
pub struct UnwrapRoute {
    pub swap_authority: Signer,
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    pub unwrapped_mint: UncheckedAccount,
    pub unwrapped_token_program: UncheckedAccount,
    #[account(mut)]
    pub wrapped_mint: UncheckedAccount,
    pub wrapped_token_program: UncheckedAccount,
    #[account(mut)]
    pub escrow: UncheckedAccount,
    #[account(mut)]
    pub user_wrapped_source: UncheckedAccount,
    #[account(mut)]
    pub user_unwrapped_destination: UncheckedAccount,
}

pub fn handle_unwrap_route(
    ctx: &mut Context<UnwrapRoute>,
    amount_in: u64,
    min_out: u64,
) -> Result<()> {
    require!(amount_in > 0 && min_out > 0, ToroError::ZeroAmount);
    require!(
        address_eq(ctx.accounts.wrapped_token_program.address(), &TOKEN_2022_PROGRAM_ID),
        ToroError::InvalidTokenProgram
    );
    let clock = Clock::get()?;
    let unwrapped_tp = *ctx.accounts.unwrapped_token_program.address();
    let actor = *ctx.accounts.swap_authority.address();
    let in_mint = *ctx.accounts.wrapped_mint.address();
    let out_mint = *ctx.accounts.unwrapped_mint.address();
    let wrap_vault_addr = *ctx.accounts.wrap_vault.account().address();

    let swap_auth_view = *ctx.accounts.swap_authority.account();
    let user_src_view = *ctx.accounts.user_wrapped_source.account();
    let user_dst_view = *ctx.accounts.user_unwrapped_destination.account();
    let unwrapped_mint_view = *ctx.accounts.unwrapped_mint.account();
    let wrapped_mint_view = *ctx.accounts.wrapped_mint.account();
    let escrow_view = *ctx.accounts.escrow.account();

    let wrap_vault_copy = *ctx.accounts.wrap_vault;
    let (mut actor_ref, _, _) = extract_wrap_pr1508_accounts(
        &wrap_vault_copy,
        &wrap_vault_addr,
        &actor,
        false,
        ctx.remaining_accounts(),
    )?;

    let outcome = unwrap_internal(
        &mut ctx.accounts.wrap_vault,
        swap_auth_view,
        user_src_view,
        user_dst_view,
        unwrapped_mint_view,
        wrapped_mint_view,
        escrow_view,
        &unwrapped_tp,
        actor_ref.as_mut().map(|(_, s)| s),
        amount_in,
        min_out,
        clock.unix_timestamp,
        clock.slot,
    )?;
    commit_wrap_actor_ref(actor_ref)?;

    emit_router_swap_event(
        RouterSwapEvent {
            route_kind: ROUTE_KIND_UNWRAP,
            actor,
            input_mint: in_mint,
            output_mint: out_mint,
            amount_in,
            amount_out: outcome.actual_unwrapped_out,
            router_fee_lamports: 0,
            slot_ref_bps: outcome.slot_ref_fee_bps,
            torosol_burned: 0,
        },
        ctx.remaining_accounts(),
    )?;
    Ok(())
}

// =============================================================================
// Instructions 39 & 40: `wsol_to_wrapped_lst` & `wrapped_lst_to_wsol`
// Single-Tx Atomic 2-Hop: wSOL <-> StakePool LST <-> `wrap_internal`/`unwrap_internal`!
// =============================================================================

#[derive(Accounts)]
pub struct WsolToWrappedLst {
    #[account(mut)]
    pub payer: Signer,
    pub swap_authority: Signer,
    #[account(mut)]
    pub wsol_source: UncheckedAccount,
    #[account(mut)]
    pub wrapped_lst_destination: UncheckedAccount,
    pub wsol_mint: UncheckedAccount,
    #[account(mut)]
    pub lst_mint: UncheckedAccount,
    #[account(mut)]
    pub lst_referral_token_account: UncheckedAccount,
    pub native_token_program: UncheckedAccount,
    pub lst_token_program: UncheckedAccount,
    pub system_program: Program<System>,
    pub stake_pool_program: UncheckedAccount,
    #[account(mut)]
    pub stake_pool: UncheckedAccount,
    pub withdraw_authority: UncheckedAccount,
    #[account(mut)]
    pub reserve_stake: UncheckedAccount,
    #[account(mut)]
    pub manager_fee_account: UncheckedAccount,
    #[account(mut)]
    pub sol_bridge: UncheckedAccount,
    #[account(mut)]
    pub wsol_bridge: UncheckedAccount,
    #[account(mut)]
    pub lst_bridge: UncheckedAccount,
    // PR #694 WrapVault accounts
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    #[account(mut)]
    pub wrapped_mint: UncheckedAccount,
    pub wrapped_token_program: UncheckedAccount,
    #[account(mut)]
    pub wrap_escrow: UncheckedAccount,
    #[account(mut)]
    pub wrap_referrer_account: UncheckedAccount,
}

pub fn handle_wsol_to_wrapped_lst(
    ctx: &mut Context<WsolToWrappedLst>,
    amount_in: u64,
    min_out: u64,
) -> Result<()> {
    require!(amount_in > 0 && min_out > 0, ToroError::ZeroAmount);
    require!(
        address_eq(ctx.accounts.wrapped_token_program.address(), &TOKEN_2022_PROGRAM_ID),
        ToroError::InvalidTokenProgram
    );

    let clock = Clock::get()?;
    let payer = *ctx.accounts.payer.account();
    let swap_authority = *ctx.accounts.swap_authority.account();
    let wsol_source = *ctx.accounts.wsol_source.account();
    let wsol_mint = *ctx.accounts.wsol_mint.account();
    let lst_mint = *ctx.accounts.lst_mint.account();
    let lst_ref = *ctx.accounts.lst_referral_token_account.account();
    let native_token_program = *ctx.accounts.native_token_program.account();
    let lst_token_program = *ctx.accounts.lst_token_program.account();
    let system_program = *ctx.accounts.system_program.account();
    let stake_pool_program = *ctx.accounts.stake_pool_program.account();
    let stake_pool = *ctx.accounts.stake_pool.account();
    let withdraw_authority = *ctx.accounts.withdraw_authority.account();
    let reserve_stake = *ctx.accounts.reserve_stake.account();
    let manager_fee_account = *ctx.accounts.manager_fee_account.account();
    let sol_bridge = *ctx.accounts.sol_bridge.account();
    let wsol_bridge = *ctx.accounts.wsol_bridge.account();
    let lst_bridge = *ctx.accounts.lst_bridge.account();

    verify_wsol_mint(&wsol_mint, &native_token_program)?;
    verify_token_account(
        &wsol_source,
        native_token_program.address(),
        wsol_mint.address(),
        Some(swap_authority.address()),
    )?;
    let verified = verify_stake_pool_and_mint(
        &stake_pool_program,
        &stake_pool,
        &withdraw_authority,
        &reserve_stake,
        &manager_fee_account,
        &lst_mint,
        &lst_token_program,
    )?;
    require!(!verified.pool.sol_deposit_gated, ToroError::StakePoolGated);
    verify_token_account(&lst_ref, lst_token_program.address(), lst_mint.address(), None)?;

    let (expected_sol, sol_bump) = Address::find_program_address(
        &[ROUTER_SOL_BRIDGE_SEED, swap_authority.address().as_ref()],
        &crate::ID,
    );
    let (expected_wsol, wsol_bump) = Address::find_program_address(
        &[
            ROUTER_WSOL_BRIDGE_SEED,
            swap_authority.address().as_ref(),
            wsol_mint.address().as_ref(),
        ],
        &crate::ID,
    );
    let (expected_lst_bridge, lst_bridge_bump) = Address::find_program_address(
        &[
            ROUTER_LST_BRIDGE_SEED,
            swap_authority.address().as_ref(),
            lst_mint.address().as_ref(),
        ],
        &crate::ID,
    );
    require!(
        address_eq(sol_bridge.address(), &expected_sol)
            && address_eq(wsol_bridge.address(), &expected_wsol)
            && address_eq(lst_bridge.address(), &expected_lst_bridge),
        ToroError::Unauthorized
    );

    // 1. Unwrap wSOL -> sol_bridge (0 net rent).
    unwrap_wsol_into_sol_bridge(
        &payer,
        &swap_authority,
        &wsol_source,
        &wsol_mint,
        &native_token_program,
        &sol_bridge,
        sol_bump,
        &wsol_bridge,
        wsol_bump,
        amount_in,
    )?;

    let sol_bump_slice = [sol_bump];
    let sol_seeds: &[&[u8]] = &[
        ROUTER_SOL_BRIDGE_SEED,
        swap_authority.address().as_ref(),
        &sol_bump_slice,
    ];

    // 2. Optional router fee skim -> burnt-toroSOL sink!
    let sink_outcome = {
        let remaining = ctx.remaining_accounts();
        maybe_skim_and_burn_to_torosol_sink(
            &sol_bridge,
            sol_seeds,
            swap_authority.address(),
            amount_in,
            &system_program,
            remaining,
        )?
    };
    let net_sol = amount_in
        .checked_sub(sink_outcome.fee_lamports)
        .ok_or(ToroError::MathOverflow)?;
    require!(net_sol > 0, ToroError::ZeroOutput);

    // 3. Create ephemeral lst_bridge PDA owned by `swap_authority` so `wrap_internal`
    //    can transfer directly using `swap_authority` signature with zero extra CPI!
    let lst_bridge_bump_slice = [lst_bridge_bump];
    let lst_bridge_seeds: &[&[u8]] = &[
        ROUTER_LST_BRIDGE_SEED,
        swap_authority.address().as_ref(),
        lst_mint.address().as_ref(),
        &lst_bridge_bump_slice,
    ];
    let lst_space = required_token_account_space(&lst_mint, lst_token_program.address())?;
    let _lst_rent = create_pda_account_allow_prefund(
        &payer,
        &lst_bridge,
        lst_space,
        lst_token_program.address(),
        lst_bridge_seeds,
    )?;
    cpi::token_initialize_account3(
        lst_token_program.address(),
        &lst_bridge,
        &lst_mint,
        swap_authority.address(),
    )?;

    // 4. Hop 1: DepositSolWithSlippage -> mints intermediate LST directly into lst_bridge!
    cpi::deposit_sol_with_slippage(
        stake_pool_program.address(),
        &stake_pool,
        &withdraw_authority,
        &reserve_stake,
        &sol_bridge,
        &lst_bridge,
        &manager_fee_account,
        &lst_ref,
        &lst_mint,
        &system_program,
        &lst_token_program,
        net_sol,
        1,
        sol_seeds,
    )?;
    let minted_lst = read_token_balance(&lst_bridge, lst_token_program.address(), lst_mint.address())?;
    require!(minted_lst > 0, ToroError::ZeroOutput);

    // 5. Hop 2: Direct zero-CPI `wrap::wrap_internal` -> mints PR #694 wrapped LST to user!
    let lst_tp_addr = *lst_token_program.address();
    let actor = *swap_authority.address();
    let in_mint = *wsol_mint.address();
    let out_mint = *ctx.accounts.wrapped_mint.address();
    let wrapped_dest_view = *ctx.accounts.wrapped_lst_destination.account();
    let wrapped_mint_view = *ctx.accounts.wrapped_mint.account();
    let wrap_escrow_view = *ctx.accounts.wrap_escrow.account();
    let referrer_view = if !address_eq(
        ctx.accounts.wrap_referrer_account.address(),
        ctx.accounts.wrapped_lst_destination.address(),
    ) {
        Some(*ctx.accounts.wrap_referrer_account.account())
    } else {
        None
    };

    let wrap_vault_addr = *ctx.accounts.wrap_vault.account().address();
    let wrap_vault_copy = *ctx.accounts.wrap_vault;
    let (mut wrap_actor_ref, wrap_treasury, mut wrap_pc_acc) = extract_wrap_pr1508_accounts(
        &wrap_vault_copy,
        &wrap_vault_addr,
        &actor,
        true,
        ctx.remaining_accounts(),
    )?;

    let wrap_out = if let Some(ref mut pc_acc) = wrap_pc_acc {
        let mut pc_data = pc_acc.try_borrow_mut()?;
        let pc_len = 8 + core::mem::size_of::<ProtocolConfig>();
        let pc: &mut ProtocolConfig = bytemuck::from_bytes_mut(&mut pc_data[8..pc_len]);
        wrap_internal(
            &mut ctx.accounts.wrap_vault,
            Some(pc),
            swap_authority,
            lst_bridge,
            wrapped_dest_view,
            referrer_view,
            lst_mint,
            wrapped_mint_view,
            wrap_escrow_view,
            wrap_treasury,
            &lst_tp_addr,
            wrap_actor_ref.as_mut().map(|(_, s)| s),
            minted_lst,
            min_out,
            clock.unix_timestamp,
            clock.slot,
        )?
    } else {
        wrap_internal(
            &mut ctx.accounts.wrap_vault,
            None,
            swap_authority,
            lst_bridge,
            wrapped_dest_view,
            referrer_view,
            lst_mint,
            wrapped_mint_view,
            wrap_escrow_view,
            wrap_treasury,
            &lst_tp_addr,
            wrap_actor_ref.as_mut().map(|(_, s)| s),
            minted_lst,
            min_out,
            clock.unix_timestamp,
            clock.slot,
        )?
    };
    commit_wrap_actor_ref(wrap_actor_ref)?;

    // 6. Close ephemeral lst_bridge -> refund 100% rent back to payer!
    cpi::token_close_account(
        &lst_tp_addr,
        &lst_bridge,
        &payer,
        &swap_authority,
        &[],
    )?;

    emit_router_swap_event(
        RouterSwapEvent {
            route_kind: ROUTE_KIND_WSOL_TO_WRAPPED_LST,
            actor,
            input_mint: in_mint,
            output_mint: out_mint,
            amount_in,
            amount_out: wrap_out.user_wrapped_out,
            router_fee_lamports: sink_outcome.fee_lamports,
            slot_ref_bps: sink_outcome.slot_ref_bps,
            torosol_burned: sink_outcome.torosol_burned,
        },
        ctx.remaining_accounts(),
    )?;
    Ok(())
}

#[derive(Accounts)]
pub struct WrappedLstToWsol {
    #[account(mut)]
    pub payer: Signer,
    pub swap_authority: Signer,
    #[account(mut)]
    pub wrapped_lst_source: UncheckedAccount,
    #[account(mut)]
    pub wsol_destination: UncheckedAccount,
    pub wsol_mint: UncheckedAccount,
    #[account(mut)]
    pub lst_mint: UncheckedAccount,
    pub native_token_program: UncheckedAccount,
    pub lst_token_program: UncheckedAccount,
    pub system_program: Program<System>,
    pub stake_pool_program: UncheckedAccount,
    #[account(mut)]
    pub stake_pool: UncheckedAccount,
    pub withdraw_authority: UncheckedAccount,
    #[account(mut)]
    pub reserve_stake: UncheckedAccount,
    #[account(mut)]
    pub manager_fee_account: UncheckedAccount,
    pub clock: UncheckedAccount,
    pub stake_history: UncheckedAccount,
    pub stake_program: UncheckedAccount,
    #[account(mut)]
    pub sol_bridge: UncheckedAccount,
    #[account(mut)]
    pub lst_bridge: UncheckedAccount,
    // PR #694 WrapVault accounts
    #[account(
        mut,
        seeds = [WRAP_VAULT_SEED, wrap_vault.unwrapped_mint.as_ref(), &wrap_vault.vault_id.to_le_bytes()],
        bump = wrap_vault.bump,
    )]
    pub wrap_vault: Account<WrapVault>,
    #[account(mut)]
    pub wrapped_mint: UncheckedAccount,
    pub wrapped_token_program: UncheckedAccount,
    #[account(mut)]
    pub wrap_escrow: UncheckedAccount,
}

pub fn handle_wrapped_lst_to_wsol(
    ctx: &mut Context<WrappedLstToWsol>,
    amount_in: u64,
    min_out: u64,
) -> Result<()> {
    require!(amount_in > 0 && min_out > 0, ToroError::ZeroAmount);
    require!(
        address_eq(ctx.accounts.wrapped_token_program.address(), &TOKEN_2022_PROGRAM_ID),
        ToroError::InvalidTokenProgram
    );

    let clock_sys = Clock::get()?;
    let payer = *ctx.accounts.payer.account();
    let swap_authority = *ctx.accounts.swap_authority.account();
    let wsol_dest = *ctx.accounts.wsol_destination.account();
    let wsol_mint = *ctx.accounts.wsol_mint.account();
    let lst_mint = *ctx.accounts.lst_mint.account();
    let native_token_program = *ctx.accounts.native_token_program.account();
    let lst_token_program = *ctx.accounts.lst_token_program.account();
    let system_program = *ctx.accounts.system_program.account();
    let stake_pool_program = *ctx.accounts.stake_pool_program.account();
    let stake_pool = *ctx.accounts.stake_pool.account();
    let withdraw_authority = *ctx.accounts.withdraw_authority.account();
    let reserve_stake = *ctx.accounts.reserve_stake.account();
    let manager_fee_account = *ctx.accounts.manager_fee_account.account();
    let clock = *ctx.accounts.clock.account();
    let stake_history = *ctx.accounts.stake_history.account();
    let stake_program = *ctx.accounts.stake_program.account();
    let sol_bridge = *ctx.accounts.sol_bridge.account();
    let lst_bridge = *ctx.accounts.lst_bridge.account();

    verify_wsol_mint(&wsol_mint, &native_token_program)?;
    require!(
        address_eq(clock.address(), &SYSVAR_CLOCK_ID)
            && address_eq(stake_history.address(), &SYSVAR_STAKE_HISTORY_ID)
            && address_eq(stake_program.address(), &STAKE_PROGRAM_ID),
        ToroError::InvalidStakePool
    );
    let verified = verify_stake_pool_and_mint(
        &stake_pool_program,
        &stake_pool,
        &withdraw_authority,
        &reserve_stake,
        &manager_fee_account,
        &lst_mint,
        &lst_token_program,
    )?;
    require!(!verified.pool.sol_withdraw_gated, ToroError::StakePoolGated);

    let (expected_sol, sol_bump) = Address::find_program_address(
        &[ROUTER_SOL_BRIDGE_SEED, swap_authority.address().as_ref()],
        &crate::ID,
    );
    let (expected_lst_bridge, lst_bridge_bump) = Address::find_program_address(
        &[
            ROUTER_LST_BRIDGE_SEED,
            swap_authority.address().as_ref(),
            lst_mint.address().as_ref(),
        ],
        &crate::ID,
    );
    require!(
        address_eq(sol_bridge.address(), &expected_sol)
            && address_eq(lst_bridge.address(), &expected_lst_bridge),
        ToroError::Unauthorized
    );

    let wsol_dest_before =
        read_token_balance(&wsol_dest, native_token_program.address(), wsol_mint.address())?;

    // 1. Create ephemeral lst_bridge PDA owned by `swap_authority`.
    let lst_bridge_bump_slice = [lst_bridge_bump];
    let lst_bridge_seeds: &[&[u8]] = &[
        ROUTER_LST_BRIDGE_SEED,
        swap_authority.address().as_ref(),
        lst_mint.address().as_ref(),
        &lst_bridge_bump_slice,
    ];
    let lst_space = required_token_account_space(&lst_mint, lst_token_program.address())?;
    let _lst_rent = create_pda_account_allow_prefund(
        &payer,
        &lst_bridge,
        lst_space,
        lst_token_program.address(),
        lst_bridge_seeds,
    )?;
    cpi::token_initialize_account3(
        lst_token_program.address(),
        &lst_bridge,
        &lst_mint,
        swap_authority.address(),
    )?;

    // 2. Hop 1: Direct zero-CPI `wrap::unwrap_internal` -> unwraps into lst_bridge!
    let lst_tp_addr = *lst_token_program.address();
    let actor = *swap_authority.address();
    let in_mint = *ctx.accounts.wrapped_mint.address();
    let out_mint = *wsol_mint.address();
    let wrapped_src_view = *ctx.accounts.wrapped_lst_source.account();
    let wrapped_mint_view = *ctx.accounts.wrapped_mint.account();
    let wrap_escrow_view = *ctx.accounts.wrap_escrow.account();
    let wrap_vault_addr = *ctx.accounts.wrap_vault.account().address();
    let wrap_vault_copy = *ctx.accounts.wrap_vault;
    let (mut wrap_actor_ref, _, _) = extract_wrap_pr1508_accounts(
        &wrap_vault_copy,
        &wrap_vault_addr,
        &actor,
        false,
        ctx.remaining_accounts(),
    )?;
    let unwrap_out = unwrap_internal(
        &mut ctx.accounts.wrap_vault,
        swap_authority,
        wrapped_src_view,
        lst_bridge,
        lst_mint,
        wrapped_mint_view,
        wrap_escrow_view,
        &lst_tp_addr,
        wrap_actor_ref.as_mut().map(|(_, s)| s),
        amount_in,
        1,
        clock_sys.unix_timestamp,
        clock_sys.slot,
    )?;
    commit_wrap_actor_ref(wrap_actor_ref)?;
    let received_lst = unwrap_out.actual_unwrapped_out;
    require!(received_lst > 0, ToroError::ZeroOutput);

    // 3. Hop 2: StakePool WithdrawSolWithSlippage(received_lst) -> SOL into sol_bridge!
    let sol_before = sol_bridge.lamports();
    cpi::withdraw_sol_with_slippage(
        stake_pool_program.address(),
        &stake_pool,
        &withdraw_authority,
        &swap_authority,
        &lst_bridge,
        &reserve_stake,
        &sol_bridge,
        &manager_fee_account,
        &lst_mint,
        &clock,
        &stake_history,
        &stake_program,
        &lst_token_program,
        received_lst,
        1,
        &[],
    )?;
    let sol_received = sol_bridge
        .lamports()
        .checked_sub(sol_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(sol_received > 0, ToroError::ZeroOutput);

    // 4. Token-2022 SAFETY: Harvest any withheld transfer fees off `lst_bridge` BEFORE closing!
    if verified.is_t22 && verified.t22_flags.has_transfer_fee {
        let acct = verify_token_account(
            &lst_bridge,
            &TOKEN_2022_PROGRAM_ID,
            lst_mint.address(),
            Some(&actor),
        )?;
        if acct.withheld_amount > 0 {
            cpi::harvest_withheld_tokens_to_mint(&lst_mint, &[lst_bridge])?;
        }
    }
    cpi::token_close_account(
        &lst_tp_addr,
        &lst_bridge,
        &payer,
        &swap_authority,
        &[],
    )?;

    let sol_bump_slice = [sol_bump];
    let sol_seeds: &[&[u8]] = &[ROUTER_SOL_BRIDGE_SEED, actor.as_ref(), &sol_bump_slice];

    // 5. Optional router fee skim -> burnt-toroSOL sink!
    let remaining = ctx.remaining_accounts();
    let sink_outcome = maybe_skim_and_burn_to_torosol_sink(
        &sol_bridge,
        sol_seeds,
        &actor,
        sol_received,
        &system_program,
        remaining,
    )?;
    let net_sol = sol_received
        .checked_sub(sink_outcome.fee_lamports)
        .ok_or(ToroError::MathOverflow)?;
    require!(net_sol >= min_out, ToroError::SlippageExceeded);

    // 6. Wrap net_sol into wsol_destination + SyncNative!
    cpi::system_transfer(&sol_bridge, &wsol_dest, net_sol, sol_seeds)?;
    cpi::token_sync_native(native_token_program.address(), &wsol_dest)?;

    let wsol_dest_after =
        read_token_balance(&wsol_dest, native_token_program.address(), &out_mint)?;
    let actual_out = wsol_dest_after
        .checked_sub(wsol_dest_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(actual_out > 0, ToroError::ZeroOutput);
    require!(actual_out >= min_out, ToroError::SlippageExceeded);

    emit_router_swap_event(
        RouterSwapEvent {
            route_kind: ROUTE_KIND_WRAPPED_LST_TO_WSOL,
            actor,
            input_mint: in_mint,
            output_mint: out_mint,
            amount_in,
            amount_out: actual_out,
            router_fee_lamports: sink_outcome.fee_lamports,
            slot_ref_bps: sink_outcome.slot_ref_bps.saturating_add(unwrap_out.slot_ref_fee_bps),
            torosol_burned: sink_outcome.torosol_burned,
        },
        remaining,
    )?;
    Ok(())
}

// =============================================================================
// Instruction 41: `route_via_torosol_pool` (`#704` & `#735` Composed Route)
// Single-tx atomic `wSOL <-> toroSOL <-> ANY Asset` via mandatory `Asset/toroSOL`
// Orca Whirlpool (ANY WhirlpoolsConfig — incl. all 384 `12Nqk2jy` `proto25` configs!).
// =============================================================================

#[derive(Accounts)]
pub struct RouteViaToroSolPool {
    #[account(mut)]
    pub payer: Signer,
    pub swap_authority: Signer,
    #[account(mut)]
    pub user_wsol_account: UncheckedAccount,
    #[account(mut)]
    pub user_asset_account: UncheckedAccount,
    pub wsol_mint: UncheckedAccount,
    pub asset_mint: UncheckedAccount,
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    pub native_token_program: UncheckedAccount,
    pub asset_token_program: UncheckedAccount,
    pub torosol_token_program: UncheckedAccount,
    pub system_program: Program<System>,
    pub torosol_stake_pool_program: UncheckedAccount,
    #[account(mut)]
    pub torosol_stake_pool: UncheckedAccount,
    pub torosol_withdraw_authority: UncheckedAccount,
    #[account(mut)]
    pub torosol_reserve_stake: UncheckedAccount,
    #[account(mut)]
    pub torosol_manager_fee_account: UncheckedAccount,
    #[account(mut)]
    pub torosol_referral_account: UncheckedAccount,
    pub clock: UncheckedAccount,
    pub stake_history: UncheckedAccount,
    pub stake_program: UncheckedAccount,
    #[account(mut)]
    pub sol_bridge: UncheckedAccount,
    #[account(mut)]
    pub wsol_bridge: UncheckedAccount,
    #[account(mut)]
    pub torosol_bridge: UncheckedAccount,
    pub orca_whirlpool_program: UncheckedAccount,
    pub memo_program: UncheckedAccount,
    #[account(mut)]
    pub whirlpool: UncheckedAccount,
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
}

/// `direction == 0`: `wSOL -> toroSOL -> Asset`
/// `direction == 1`: `Asset -> toroSOL -> wSOL`
pub fn handle_route_via_torosol_pool(
    ctx: &mut Context<RouteViaToroSolPool>,
    amount_in: u64,
    min_out: u64,
    direction: u8,
    sqrt_price_limit: u128,
) -> Result<()> {
    require!(amount_in > 0 && min_out > 0, ToroError::ZeroAmount);
    require!(direction <= 1, ToroError::InvalidBps);

    let payer = *ctx.accounts.payer.account();
    let swap_authority = *ctx.accounts.swap_authority.account();
    let user_wsol = *ctx.accounts.user_wsol_account.account();
    let user_asset = *ctx.accounts.user_asset_account.account();
    let wsol_mint = *ctx.accounts.wsol_mint.account();
    let asset_mint = *ctx.accounts.asset_mint.account();
    let torosol_mint = *ctx.accounts.torosol_mint.account();
    let native_tp = *ctx.accounts.native_token_program.account();
    let asset_tp = *ctx.accounts.asset_token_program.account();
    let torosol_tp = *ctx.accounts.torosol_token_program.account();
    let system_program = *ctx.accounts.system_program.account();
    let torosol_sp_prog = *ctx.accounts.torosol_stake_pool_program.account();
    let torosol_sp = *ctx.accounts.torosol_stake_pool.account();
    let torosol_wa = *ctx.accounts.torosol_withdraw_authority.account();
    let torosol_reserve = *ctx.accounts.torosol_reserve_stake.account();
    let torosol_mgr_fee = *ctx.accounts.torosol_manager_fee_account.account();
    let torosol_ref = *ctx.accounts.torosol_referral_account.account();
    let clock = *ctx.accounts.clock.account();
    let stake_history = *ctx.accounts.stake_history.account();
    let stake_program = *ctx.accounts.stake_program.account();
    let sol_bridge = *ctx.accounts.sol_bridge.account();
    let wsol_bridge = *ctx.accounts.wsol_bridge.account();
    let torosol_bridge = *ctx.accounts.torosol_bridge.account();
    let orca_prog = *ctx.accounts.orca_whirlpool_program.account();
    let memo_prog = *ctx.accounts.memo_program.account();
    let whirlpool_acc = *ctx.accounts.whirlpool.account();
    let vault_a = *ctx.accounts.token_vault_a.account();
    let vault_b = *ctx.accounts.token_vault_b.account();
    let ta0 = *ctx.accounts.tick_array_0.account();
    let ta1 = *ctx.accounts.tick_array_1.account();
    let ta2 = *ctx.accounts.tick_array_2.account();
    let oracle = *ctx.accounts.oracle.account();

    verify_wsol_mint(&wsol_mint, &native_tp)?;
    require!(
        address_eq(torosol_mint.address(), &TOROSOL_MINT)
            && address_eq(torosol_sp.address(), &TOROSOL_STAKE_POOL)
            && address_eq(torosol_sp_prog.address(), &TOROSOL_STAKE_POOL_PROGRAM)
            && address_eq(torosol_tp.address(), &TOKEN_2022_PROGRAM_ID)
            && address_eq(orca_prog.address(), &ORCA_WHIRLPOOL_PROGRAM_ID)
            && orca_prog.executable()
            && address_eq(memo_prog.address(), &MEMO_PROGRAM_ID)
            && is_supported_token_program(asset_tp.address())
            && address_eq(clock.address(), &SYSVAR_CLOCK_ID)
            && address_eq(stake_history.address(), &SYSVAR_STAKE_HISTORY_ID)
            && address_eq(stake_program.address(), &STAKE_PROGRAM_ID),
        ToroError::InvalidStakePoolProgram
    );
    let vt = verify_stake_pool_and_mint(
        &torosol_sp_prog,
        &torosol_sp,
        &torosol_wa,
        &torosol_reserve,
        &torosol_mgr_fee,
        &torosol_mint,
        &torosol_tp,
    )?;
    require!(
        !vt.pool.sol_deposit_gated && !vt.pool.sol_withdraw_gated,
        ToroError::StakePoolGated
    );

    // Strictly enforce mandatory `TOROSOL_MINT` pairing (ANY Orca WhirlpoolsConfig accepted!).
    require!(
        address_eq(whirlpool_acc.owner(), &ORCA_WHIRLPOOL_PROGRAM_ID),
        ToroError::InvalidPool
    );
    let wp = {
        let d = whirlpool_acc.try_borrow()?;
        ParsedWhirlpool::parse(&d).map_err(|_| ToroError::InvalidPool)?
    };
    let torosol_is_a = address_eq(&wp.token_mint_a, &TOROSOL_MINT)
        && address_eq(&wp.token_mint_b, asset_mint.address());
    let torosol_is_b = address_eq(&wp.token_mint_b, &TOROSOL_MINT)
        && address_eq(&wp.token_mint_a, asset_mint.address());
    require!(torosol_is_a || torosol_is_b, ToroError::MustPairWithToroSol);
    require!(
        address_eq(vault_a.address(), &wp.token_vault_a)
            && address_eq(vault_b.address(), &wp.token_vault_b),
        ToroError::InvalidPool
    );

    let (expected_sol, sol_bump) = Address::find_program_address(
        &[ROUTER_SOL_BRIDGE_SEED, swap_authority.address().as_ref()],
        &crate::ID,
    );
    let (expected_wsol, wsol_bump) = Address::find_program_address(
        &[
            ROUTER_WSOL_BRIDGE_SEED,
            swap_authority.address().as_ref(),
            wsol_mint.address().as_ref(),
        ],
        &crate::ID,
    );
    let (expected_toro_bridge, toro_bridge_bump) = Address::find_program_address(
        &[
            ROUTER_LST_BRIDGE_SEED,
            swap_authority.address().as_ref(),
            TOROSOL_MINT.as_ref(),
        ],
        &crate::ID,
    );
    require!(
        address_eq(sol_bridge.address(), &expected_sol)
            && address_eq(wsol_bridge.address(), &expected_wsol)
            && address_eq(torosol_bridge.address(), &expected_toro_bridge),
        ToroError::Unauthorized
    );

    let sol_bump_slice = [sol_bump];
    let sol_seeds: &[&[u8]] = &[
        ROUTER_SOL_BRIDGE_SEED,
        swap_authority.address().as_ref(),
        &sol_bump_slice,
    ];
    let toro_bump_slice = [toro_bridge_bump];
    let toro_bridge_seeds: &[&[u8]] = &[
        ROUTER_LST_BRIDGE_SEED,
        swap_authority.address().as_ref(),
        TOROSOL_MINT.as_ref(),
        &toro_bump_slice,
    ];

    let toro_space = required_token_account_space(&torosol_mint, &TOKEN_2022_PROGRAM_ID)?;
    let _toro_rent = create_pda_account_allow_prefund(
        &payer,
        &torosol_bridge,
        toro_space,
        &TOKEN_2022_PROGRAM_ID,
        toro_bridge_seeds,
    )?;
    cpi::token_initialize_account3(
        &TOKEN_2022_PROGRAM_ID,
        &torosol_bridge,
        &torosol_mint,
        sol_bridge.address(),
    )?;

    let remaining = ctx.remaining_accounts();
    let sink_outcome: SinkSkimOutcome;
    let pair_slot_ref_bps: u16;
    let actual_out: u64;
    let (input_mint, output_mint);

    if direction == 0 {
        input_mint = *wsol_mint.address();
        output_mint = *asset_mint.address();
        let asset_before =
            read_token_balance(&user_asset, asset_tp.address(), asset_mint.address())?;

        unwrap_wsol_into_sol_bridge(
            &payer,
            &swap_authority,
            &user_wsol,
            &wsol_mint,
            &native_tp,
            &sol_bridge,
            sol_bump,
            &wsol_bridge,
            wsol_bump,
            amount_in,
        )?;

        sink_outcome = maybe_skim_and_burn_to_torosol_sink(
            &sol_bridge,
            sol_seeds,
            swap_authority.address(),
            amount_in,
            &system_program,
            remaining,
        )?;
        let net_sol = amount_in
            .checked_sub(sink_outcome.fee_lamports)
            .ok_or(ToroError::MathOverflow)?;
        require!(net_sol > 0, ToroError::ZeroOutput);

        cpi::deposit_sol_with_slippage(
            &TOROSOL_STAKE_POOL_PROGRAM,
            &torosol_sp,
            &torosol_wa,
            &torosol_reserve,
            &sol_bridge,
            &torosol_bridge,
            &torosol_mgr_fee,
            &torosol_ref,
            &torosol_mint,
            &system_program,
            &torosol_tp,
            net_sol,
            1,
            sol_seeds,
        )?;
        let minted_torosol =
            read_token_balance(&torosol_bridge, &TOKEN_2022_PROGRAM_ID, &TOROSOL_MINT)?;
        require!(minted_torosol > 0, ToroError::ZeroOutput);

        // P2-9: Accrue ManagedPair PR #1508 SlotRef when routing through a ManagedPair pool!
        let (swap_torosol_in, mp_srf_bps) = maybe_collect_managed_pair_slot_ref(
            &payer,
            &swap_authority,
            &asset_mint,
            &whirlpool_acc,
            &torosol_bridge,
            &sol_bridge,
            sol_seeds,
            &TOKEN_2022_PROGRAM_ID,
            &torosol_mint,
            true,
            minted_torosol,
            remaining,
        )?;
        pair_slot_ref_bps = mp_srf_bps;

        let (tp_a, tp_b, mint_a, mint_b, owner_a, owner_b, a_to_b) = if torosol_is_a {
            (
                &torosol_tp,
                &asset_tp,
                &torosol_mint,
                &asset_mint,
                &torosol_bridge,
                &user_asset,
                true,
            )
        } else {
            (
                &asset_tp,
                &torosol_tp,
                &asset_mint,
                &torosol_mint,
                &user_asset,
                &torosol_bridge,
                false,
            )
        };
        cpi::orca_swap_v2(
            [
                tp_a,
                tp_b,
                &memo_prog,
                &sol_bridge,
                &whirlpool_acc,
                mint_a,
                mint_b,
                owner_a,
                &vault_a,
                owner_b,
                &vault_b,
                &ta0,
                &ta1,
                &ta2,
                &oracle,
            ],
            swap_torosol_in,
            0,
            sqrt_price_limit,
            true,
            a_to_b,
            sol_seeds,
        )?;

        let tb = verify_token_account(
            &torosol_bridge,
            &TOKEN_2022_PROGRAM_ID,
            &TOROSOL_MINT,
            Some(sol_bridge.address()),
        )?;
        if tb.withheld_amount > 0 {
            cpi::harvest_withheld_tokens_to_mint(&torosol_mint, &[torosol_bridge])?;
        }
        cpi::token_close_account(
            &TOKEN_2022_PROGRAM_ID,
            &torosol_bridge,
            &payer,
            &sol_bridge,
            sol_seeds,
        )?;

        let asset_after =
            read_token_balance(&user_asset, asset_tp.address(), asset_mint.address())?;
        actual_out = asset_after
            .checked_sub(asset_before)
            .ok_or(ToroError::MathOverflow)?;
    } else {
        input_mint = *asset_mint.address();
        output_mint = *wsol_mint.address();
        let wsol_before = read_token_balance(&user_wsol, native_tp.address(), wsol_mint.address())?;

        // P2-9: Accrue ManagedPair PR #1508 SlotRef when routing through a ManagedPair pool!
        let (swap_asset_in, mp_srf_bps) = maybe_collect_managed_pair_slot_ref(
            &payer,
            &swap_authority,
            &asset_mint,
            &whirlpool_acc,
            &user_asset,
            &swap_authority,
            &[],
            asset_tp.address(),
            &asset_mint,
            false,
            amount_in,
            remaining,
        )?;
        pair_slot_ref_bps = mp_srf_bps;

        let (tp_a, tp_b, mint_a, mint_b, owner_a, owner_b, a_to_b) = if torosol_is_a {
            (
                &torosol_tp,
                &asset_tp,
                &torosol_mint,
                &asset_mint,
                &torosol_bridge,
                &user_asset,
                false,
            )
        } else {
            (
                &asset_tp,
                &torosol_tp,
                &asset_mint,
                &torosol_mint,
                &user_asset,
                &torosol_bridge,
                true,
            )
        };
        cpi::orca_swap_v2(
            [
                tp_a,
                tp_b,
                &memo_prog,
                &swap_authority,
                &whirlpool_acc,
                mint_a,
                mint_b,
                owner_a,
                &vault_a,
                owner_b,
                &vault_b,
                &ta0,
                &ta1,
                &ta2,
                &oracle,
            ],
            swap_asset_in,
            0,
            sqrt_price_limit,
            true,
            a_to_b,
            &[],
        )?;

        let torosol_received =
            read_token_balance(&torosol_bridge, &TOKEN_2022_PROGRAM_ID, &TOROSOL_MINT)?;
        require!(torosol_received > 0, ToroError::ZeroOutput);

        let sol_before = sol_bridge.lamports();
        cpi::withdraw_sol_with_slippage(
            &TOROSOL_STAKE_POOL_PROGRAM,
            &torosol_sp,
            &torosol_wa,
            &sol_bridge,
            &torosol_bridge,
            &torosol_reserve,
            &sol_bridge,
            &torosol_mgr_fee,
            &torosol_mint,
            &clock,
            &stake_history,
            &stake_program,
            &torosol_tp,
            torosol_received,
            1,
            sol_seeds,
        )?;
        let sol_received = sol_bridge
            .lamports()
            .checked_sub(sol_before)
            .ok_or(ToroError::MathOverflow)?;
        require!(sol_received > 0, ToroError::ZeroOutput);

        let tb = verify_token_account(
            &torosol_bridge,
            &TOKEN_2022_PROGRAM_ID,
            &TOROSOL_MINT,
            Some(sol_bridge.address()),
        )?;
        if tb.withheld_amount > 0 {
            cpi::harvest_withheld_tokens_to_mint(&torosol_mint, &[torosol_bridge])?;
        }
        cpi::token_close_account(
            &TOKEN_2022_PROGRAM_ID,
            &torosol_bridge,
            &payer,
            &sol_bridge,
            sol_seeds,
        )?;

        sink_outcome = maybe_skim_and_burn_to_torosol_sink(
            &sol_bridge,
            sol_seeds,
            swap_authority.address(),
            sol_received,
            &system_program,
            remaining,
        )?;
        let net_sol = sol_received
            .checked_sub(sink_outcome.fee_lamports)
            .ok_or(ToroError::MathOverflow)?;
        require!(net_sol >= min_out, ToroError::SlippageExceeded);

        cpi::system_transfer(&sol_bridge, &user_wsol, net_sol, sol_seeds)?;
        cpi::token_sync_native(native_tp.address(), &user_wsol)?;

        let wsol_after = read_token_balance(&user_wsol, native_tp.address(), wsol_mint.address())?;
        actual_out = wsol_after
            .checked_sub(wsol_before)
            .ok_or(ToroError::MathOverflow)?;
    }

    require!(actual_out > 0, ToroError::ZeroOutput);
    require!(actual_out >= min_out, ToroError::SlippageExceeded);

    emit_router_swap_event(
        RouterSwapEvent {
            route_kind: ROUTE_KIND_VIA_TOROSOL_POOL,
            actor: *swap_authority.address(),
            input_mint,
            output_mint,
            amount_in,
            amount_out: actual_out,
            router_fee_lamports: sink_outcome.fee_lamports,
            slot_ref_bps: sink_outcome.slot_ref_bps.saturating_add(pair_slot_ref_bps),
            torosol_burned: sink_outcome.torosol_burned,
        },
        remaining,
    )?;
    Ok(())
}

// =============================================================================
// Instructions 42..=45 & 47: `RouterConfig` `FeeLever` + `AggroPreset` + Cranks
// =============================================================================

#[derive(Accounts)]
pub struct InitRouterConfig {
    #[account(mut)]
    pub payer: Signer,
    #[account(
        init,
        payer = payer,
        seeds = [ROUTER_CONFIG_SEED],
        bump,
    )]
    pub router_config: Account<RouterConfig>,
    /// System-owned 0-byte PDA (`[ROUTER_FEE_VAULT_SEED]`) funded to `Rent::get()?.try_minimum_balance(0)`
    /// (`650_240` lamports on SIMD-0437 mainnet) at init so small swaps / flushes NEVER trigger `InsufficientFundsForRent`!
    #[account(mut)]
    pub router_fee_vault: UncheckedAccount,
    pub system_program: Program<System>,
}

pub fn handle_init_router_config(
    ctx: &mut Context<InitRouterConfig>,
    aggro_preset: u8,
    mode: u8,
    initial_fee_bps: u16,
    min_fee_bps: u16,
    max_fee_bps: u16,
    crank_tip_bps: u16,
) -> Result<()> {
    let preset = AggroPreset::try_from_u8(aggro_preset).map_err(|_| ToroError::InvalidAggroPreset)?;
    let lever_mode =
        FeeLeverMode::try_from_u8(mode).map_err(|_| ToroError::InvalidFeeLeverMode)?;
    require!(
        crank_tip_bps <= MAX_ROUTER_CRANK_BOUNTY_BPS && crank_tip_bps <= MAX_CRANK_TIP_BPS,
        ToroError::InvalidBps
    );
    let payer_view = *ctx.accounts.payer.account();
    let router_fee_vault = *ctx.accounts.router_fee_vault.account();
    let creator_bytes: [u8; 32] = payer_view.address().to_bytes();

    let (expected_fee_vault, fee_vault_bump) =
        Address::find_program_address(&[ROUTER_FEE_VAULT_SEED], &crate::ID);
    require!(
        address_eq(router_fee_vault.address(), &expected_fee_vault),
        ToroError::Unauthorized
    );

    // Fund 0-byte `router_fee_vault` system PDA to exact live rent-exempt minimum (`650_240` lamports on SIMD-0437)!
    let rent_min = Rent::get()?.try_minimum_balance(0)?;
    if router_fee_vault.lamports() < rent_min {
        let deficit = rent_min - router_fee_vault.lamports();
        cpi::system_transfer(&payer_view, &router_fee_vault, deficit, &[])?;
    }

    // Optional pinned canonical `toroSOL/wSOL` Orca Whirlpool oracle passed in `remaining_accounts[0]`.
    let mut reference_whirlpool = Address::default();
    let mut initial_oracle_price_x64 = Q64;
    if let Some(first_rem) = ctx.remaining_accounts().first() {
        if address_eq(first_rem.owner(), &ORCA_WHIRLPOOL_PROGRAM_ID) {
            let wp_data = first_rem.try_borrow()?;
            let wp = ParsedWhirlpool::parse(&wp_data).map_err(|_| ToroError::InvalidPool)?;
            initial_oracle_price_x64 = whirlpool_torosol_price_x64(&wp)?;
            reference_whirlpool = *first_rem.address();
        }
    }

    // Start from unified `AggroPreset` router defaults, applying caller bounds if valid!
    let mut lever = FeeLever::from_preset_router(preset, lever_mode, creator_bytes);
    if max_fee_bps > 0 || min_fee_bps > 0 || initial_fee_bps > 0 {
        let (_, _, _, max_step, target_vol, flash) = preset.router_params();
        lever = FeeLever::new_checked(
            FeeLeverConfig {
                mode: lever_mode,
                preset,
                creator: creator_bytes,
                initial_bps: initial_fee_bps,
                min_bps: min_fee_bps,
                max_bps: max_fee_bps,
                base_bps: min_fee_bps,
                max_step_bps: max_step,
                target_vol_bps: target_vol,
                flash_detonate_bps: flash,
            },
            MAX_ROUTER_FEE_BPS,
        )
        .map_err(|_| ToroError::InvalidBps)?;
    }

    let clock = Clock::get()?;
    let mut twap_ring = TwapRingBuffer::default();
    twap_ring
        .init_from_preset(preset, initial_oracle_price_x64, clock.unix_timestamp, clock.slot)
        .map_err(|_| ToroError::InvalidFeeLeverMode)?;

    let slot_ref_config = SlotReferenceFeeConfig::from_preset(preset);

    let rc = &mut ctx.accounts.router_config;
    rc.torosol_mint = TOROSOL_MINT;
    rc.torosol_stake_pool = TOROSOL_STAKE_POOL;
    rc.reference_whirlpool = reference_whirlpool;
    rc.total_routes = 0;
    rc.total_sol_routed = 0;
    rc.last_cranked_sol_routed = 0;
    rc.total_fees_skimmed_lamports = 0;
    rc.total_torosol_burned = 0;
    rc.crank_tip_bps = crank_tip_bps;
    rc.aggro_preset = aggro_preset;
    rc.bump = ctx.bumps.router_config;
    rc.fee_vault_bump = fee_vault_bump;
    rc._pad = [0u8; 3];
    rc.fee_lever = lever;
    rc.slot_ref_config = slot_ref_config;
    rc.twap_ring = twap_ring;

    let ev_creator = Address::new_from_array(rc.fee_lever.creator);
    let ev_init_bps = rc.fee_lever.current_bps;
    let ev_max_bps = rc.fee_lever.max_bps;
    emit_dual!(
        RouterConfigInitialized {
            creator: ev_creator,
            aggro_preset,
            mode,
            initial_fee_bps: ev_init_bps,
            max_fee_bps: ev_max_bps,
        },
        ctx.remaining_accounts()
    );
    Ok(())
}

#[derive(Accounts)]
pub struct CrankRouterFeeLever {
    #[account(mut)]
    pub caller: Signer,
    #[account(
        mut,
        seeds = [ROUTER_CONFIG_SEED],
        bump = router_config.bump,
    )]
    pub router_config: Account<RouterConfig>,
    #[account(mut)]
    pub router_fee_vault: UncheckedAccount,
    /// Canonical `toroSOL` StakePool (`3X1zrKG6...`, owned by `TOROSOL_STAKE_POOL_PROGRAM`)
    /// providing deterministic on-chain floor NAV (`total_lamports / pool_token_supply`).
    pub torosol_stake_pool: UncheckedAccount,
    /// Pinned canonical `toroSOL/wSOL` Orca Whirlpool matching `router_config.reference_whirlpool`
    /// (or `torosol_stake_pool` again when `reference_whirlpool == Address::default()`).
    pub reference_whirlpool: UncheckedAccount,
    pub system_program: Program<System>,
}

/// Permissionless trustless TWAP observation + AutoTwap/Hybrid step (`#705`, `#730`).
///
/// SECURITY: Derives `floor_price_x64` strictly from verified canonical `TOROSOL_STAKE_POOL`,
/// `observed_price_x64` strictly from the pinned `reference_whirlpool` (or StakePool NAV when
/// unpinned), and `fee_volume_delta` strictly from on-chain `total_sol_routed` delta — NEVER
/// trusting caller price/volume arguments! Pays micro-bounty strictly from `router_fee_vault`
/// surplus ABOVE the 0-byte rent-exempt floor ONLY on genuine transitions (`observed && fee_changed`).
pub fn handle_crank_router_fee_lever(ctx: &mut Context<CrankRouterFeeLever>) -> Result<()> {
    let caller = *ctx.accounts.caller.account();
    let router_fee_vault = *ctx.accounts.router_fee_vault.account();
    let torosol_sp_acc = *ctx.accounts.torosol_stake_pool.account();
    let ref_wp_acc = *ctx.accounts.reference_whirlpool.account();
    let (expected_vault, vault_bump) =
        Address::find_program_address(&[ROUTER_FEE_VAULT_SEED], &crate::ID);
    require!(
        address_eq(router_fee_vault.address(), &expected_vault),
        ToroError::Unauthorized
    );
    require!(
        !address_eq(caller.address(), &expected_vault),
        ToroError::DuplicateAccount
    );

    // 1. Trustless on-chain floor NAV strictly from canonical `TOROSOL_STAKE_POOL`.
    require!(
        address_eq(torosol_sp_acc.address(), &ctx.accounts.router_config.torosol_stake_pool)
            && address_eq(torosol_sp_acc.owner(), &TOROSOL_STAKE_POOL_PROGRAM),
        ToroError::InvalidStakePool
    );
    let floor_price_x64 = {
        let sp_data = torosol_sp_acc.try_borrow()?;
        let sp = ParsedStakePool::parse(&sp_data).map_err(|_| ToroError::InvalidStakePool)?;
        require!(
            address_eq(&sp.pool_mint, &TOROSOL_MINT),
            ToroError::InvalidStakePool
        );
        stake_pool_nav_x64(&sp)?
    };

    // 2. Trustless on-chain spot price strictly from pinned `reference_whirlpool` (or StakePool NAV).
    let pinned_wp = ctx.accounts.router_config.reference_whirlpool;
    let observed_price_x64 = if !address_eq(&pinned_wp, &Address::default()) {
        require!(
            address_eq(ref_wp_acc.address(), &pinned_wp)
                && address_eq(ref_wp_acc.owner(), &ORCA_WHIRLPOOL_PROGRAM_ID),
            ToroError::InvalidPool
        );
        let wp_data = ref_wp_acc.try_borrow()?;
        let wp = ParsedWhirlpool::parse(&wp_data).map_err(|_| ToroError::InvalidPool)?;
        whirlpool_torosol_price_x64(&wp)?
    } else {
        require!(
            address_eq(ref_wp_acc.address(), &ctx.accounts.router_config.torosol_stake_pool),
            ToroError::InvalidPool
        );
        floor_price_x64
    };

    // 3. Trustless on-chain volume delta strictly from `router_config.total_sol_routed`.
    //    Advance `last_cranked_sol_routed` ONLY when `outcome.observed` so same-slot / sub-spacing
    //    cranks never drop unrecorded volume from the next valid TWAP observation!
    let clock = Clock::get()?;
    let rc = &mut *ctx.accounts.router_config;
    let onchain_volume_delta = rc.total_sol_routed.saturating_sub(rc.last_cranked_sol_routed);

    let outcome = rc
        .fee_lever
        .record_and_crank(
            &mut rc.twap_ring,
            observed_price_x64,
            floor_price_x64,
            onchain_volume_delta,
            clock.unix_timestamp,
            clock.slot,
        )
        .map_err(|_| ToroError::NonMonotonicTimestamp)?;
    if outcome.observed {
        rc.last_cranked_sol_routed = rc.total_sol_routed;
    }

    let crank_tip_bps = rc.crank_tip_bps;
    let mode = rc.fee_lever.mode;

    if outcome.observed && outcome.fee_changed && crank_tip_bps > 0 {
        let distributable = router_fee_vault_distributable(&router_fee_vault)?;
        if distributable >= MIN_SINK_BURN_LAMPORTS {
            let bounty = bps_mul_floor(distributable, crank_tip_bps)?;
            if bounty > 0 && distributable >= bounty {
                let bump_slice = [vault_bump];
                let seeds: &[&[u8]] = &[ROUTER_FEE_VAULT_SEED, &bump_slice];
                cpi::system_transfer(&router_fee_vault, &caller, bounty, seeds)?;
            }
        }
    }

    emit_dual!(
        RouterFeeLeverUpdated {
            actor: *caller.address(),
            new_bps: outcome.new_bps,
            twap_vol_bps: outcome.twap_vol_bps,
            observed: u8::from(outcome.observed),
            mode,
        },
        ctx.remaining_accounts()
    );
    Ok(())
}

#[derive(Accounts)]
pub struct UpdateRouterFeeLever {
    pub creator: Signer,
    #[account(
        mut,
        seeds = [ROUTER_CONFIG_SEED],
        bump = router_config.bump,
    )]
    pub router_config: Account<RouterConfig>,
}

#[allow(clippy::too_many_arguments)]
pub fn handle_update_router_fee_lever(
    ctx: &mut Context<UpdateRouterFeeLever>,
    new_bps: u16,
    new_min_bps: u16,
    new_max_bps: u16,
    new_base_bps: u16,
    new_max_step_bps: u16,
    new_target_vol_bps: u16,
    new_flash_detonate_bps: u16,
) -> Result<()> {
    let creator_addr = *ctx.accounts.creator.address();
    let signer_bytes: [u8; 32] = creator_addr.to_bytes();
    let lever = &mut ctx.accounts.router_config.fee_lever;
    require!(!lever.is_renounced(), ToroError::FeeLeverLocked);
    require!(new_max_bps <= MAX_ROUTER_FEE_BPS, ToroError::InvalidBps);

    lever
        .creator_tune_params(
            &signer_bytes,
            new_min_bps,
            new_max_bps,
            new_base_bps,
            new_max_step_bps,
            new_target_vol_bps,
            new_flash_detonate_bps,
        )
        .map_err(|_| ToroError::Unauthorized)?;
    let updated = lever
        .creator_set_bps(&signer_bytes, new_bps)
        .map_err(|_| ToroError::InvalidBps)?;
    let mode = lever.mode;

    emit_dual!(
        RouterFeeLeverUpdated {
            actor: creator_addr,
            new_bps: updated,
            twap_vol_bps: 0,
            observed: 0,
            mode,
        },
        ctx.remaining_accounts()
    );
    Ok(())
}

#[derive(Accounts)]
pub struct RenounceRouterCreator {
    pub creator: Signer,
    #[account(
        mut,
        seeds = [ROUTER_CONFIG_SEED],
        bump = router_config.bump,
    )]
    pub router_config: Account<RouterConfig>,
}

pub fn handle_renounce_router_creator(ctx: &mut Context<RenounceRouterCreator>) -> Result<()> {
    let signer_bytes: [u8; 32] = ctx.accounts.creator.address().to_bytes();
    ctx.accounts
        .router_config
        .fee_lever
        .renounce_creator(&signer_bytes)
        .map_err(|_| ToroError::FeeLeverLocked)?;
    Ok(())
}

#[derive(Accounts)]
pub struct FlushRouterFeeVaultToSink {
    #[account(mut)]
    pub caller: Signer,
    #[account(
        mut,
        seeds = [ROUTER_CONFIG_SEED],
        bump = router_config.bump,
    )]
    pub router_config: Account<RouterConfig>,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = protocol_config.bump,
    )]
    pub protocol_config: Account<ProtocolConfig>,
    #[account(mut)]
    pub router_fee_vault: UncheckedAccount,
    pub torosol_sink_pda: UncheckedAccount,
    #[account(mut)]
    pub torosol_sink_ata: UncheckedAccount,
    pub torosol_stake_pool_program: UncheckedAccount,
    #[account(mut)]
    pub torosol_stake_pool: UncheckedAccount,
    pub torosol_withdraw_authority: UncheckedAccount,
    #[account(mut)]
    pub torosol_reserve_stake: UncheckedAccount,
    #[account(mut)]
    pub torosol_manager_fee_account: UncheckedAccount,
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    pub token_2022_program: UncheckedAccount,
    pub system_program: Program<System>,
}

/// Permissionless `#730` bounty-incentivized flush of accumulated sub-threshold SOL
/// router fee dust in `router_fee_vault` straight into `launchpad::burn_sol_to_torosol_sink_inner`!
pub fn handle_flush_router_fee_vault_to_sink(
    ctx: &mut Context<FlushRouterFeeVaultToSink>,
    min_torosol_burned: u64,
) -> Result<()> {
    let caller = *ctx.accounts.caller.account();
    let router_fee_vault = *ctx.accounts.router_fee_vault.account();
    let torosol_sink_pda = *ctx.accounts.torosol_sink_pda.account();
    let torosol_sink_ata = *ctx.accounts.torosol_sink_ata.account();
    let torosol_sp_prog = *ctx.accounts.torosol_stake_pool_program.account();
    let torosol_sp = *ctx.accounts.torosol_stake_pool.account();
    let torosol_wa = *ctx.accounts.torosol_withdraw_authority.account();
    let torosol_reserve = *ctx.accounts.torosol_reserve_stake.account();
    let torosol_mgr_fee = *ctx.accounts.torosol_manager_fee_account.account();
    let torosol_mint = *ctx.accounts.torosol_mint.account();
    let token_2022_prog = *ctx.accounts.token_2022_program.account();
    let system_prog = *ctx.accounts.system_program.account();

    let (expected_vault, vault_bump) =
        Address::find_program_address(&[ROUTER_FEE_VAULT_SEED], &crate::ID);
    require!(
        address_eq(router_fee_vault.address(), &expected_vault),
        ToroError::Unauthorized
    );
    require!(
        !address_eq(caller.address(), &expected_vault),
        ToroError::DuplicateAccount
    );

    let distributable = router_fee_vault_distributable(&router_fee_vault)?;
    require!(
        distributable >= MIN_SINK_BURN_LAMPORTS,
        ToroError::BelowMinHarvestThreshold
    );

    let bump_slice = [vault_bump];
    let vault_seeds: &[&[u8]] = &[ROUTER_FEE_VAULT_SEED, &bump_slice];

    let crank_tip_bps = ctx.accounts.router_config.crank_tip_bps;
    let tip = bps_mul_floor(distributable, crank_tip_bps)?;
    let burn_lamports = distributable
        .checked_sub(tip)
        .ok_or(ToroError::MathOverflow)?;
    require!(burn_lamports > 0, ToroError::ZeroOutput);

    if tip > 0 {
        cpi::system_transfer(&router_fee_vault, &caller, tip, vault_seeds)?;
    }

    let event_auth_copied = detect_event_authority(ctx.remaining_accounts()).map(|(a, b)| (*a, b));
    let burned = burn_sol_to_torosol_sink_inner(
        &mut *ctx.accounts.protocol_config,
        &router_fee_vault,
        vault_seeds,
        &torosol_sink_pda,
        &torosol_sink_ata,
        &torosol_sp_prog,
        &torosol_sp,
        &torosol_wa,
        &torosol_reserve,
        &torosol_mgr_fee,
        &torosol_sink_ata,
        &torosol_mint,
        &system_prog,
        &token_2022_prog,
        burn_lamports,
        min_torosol_burned,
        SINK_SOURCE_ROUTER_FEE,
        event_auth_copied.as_ref().map(|(a, b)| (a, *b)),
    )?;

    ctx.accounts.router_config.total_torosol_burned = ctx
        .accounts
        .router_config
        .total_torosol_burned
        .saturating_add(burned);
    let total_router_burned = ctx.accounts.router_config.total_torosol_burned;

    emit_dual!(
        RouterSinkBurnEvent {
            sol_deposited: burn_lamports,
            torosol_burned: burned,
            total_router_torosol_burned: total_router_burned,
        },
        ctx.remaining_accounts()
    );
    Ok(())
}

// =============================================================================
// Instruction 46: `quote_view` (Read-Only On-Chain Quote -> Return Data + Event)
// =============================================================================

#[derive(Accounts)]
pub struct QuoteView {
    /// Primary StakePool (`0=mint`, `1=redeem`, `2=swap_lst_to_lst` Pool A) OR `escrow` (`3/4` wrap/unwrap).
    pub primary_account: UncheckedAccount,
}

pub fn handle_quote_view(
    ctx: &mut Context<QuoteView>,
    route_kind: u8,
    amount_in: u64,
) -> Result<()> {
    require!(amount_in > 0, ToroError::ZeroAmount);
    let primary = *ctx.accounts.primary_account.account();
    let remaining = ctx.remaining_accounts();

    let read_router_fee_bps = |opt: Option<&AccountView>| -> u16 {
        let Some(acc) = opt else { return 0 };
        if !address_eq(acc.owner(), &crate::ID) {
            return 0;
        }
        let Ok(d) = acc.try_borrow() else { return 0 };
        let need = 8 + core::mem::size_of::<RouterConfig>();
        if d.len() != need || &d[..8] != RouterConfig::DISCRIMINATOR {
            return 0;
        }
        let rc: &RouterConfig = bytemuck::from_bytes(&d[8..need]);
        rc.fee_lever.current_bps.min(MAX_ROUTER_FEE_BPS)
    };

    let (quoted_out, router_fee_lamports, referral_fee_tokens) = match route_kind {
        ROUTE_KIND_LST_MINT_FROM_WSOL => {
            require!(
                is_pinned_stake_pool_program(primary.owner()),
                ToroError::InvalidStakePoolProgram
            );
            let pool = {
                let d = primary.try_borrow()?;
                ParsedStakePool::parse(&d).map_err(|_| ToroError::InvalidStakePool)?
            };
            let fee_bps = read_router_fee_bps(remaining.first());
            let r_fee = bps_mul_floor(amount_in, fee_bps)?;
            let net_sol = amount_in.checked_sub(r_fee).ok_or(ToroError::MathOverflow)?;
            let out = pool.quote_deposit_sol(net_sol)?;
            let gross = if pool.total_lamports == 0 || pool.pool_token_supply == 0 {
                net_sol
            } else {
                u64::try_from(
                    u128::from(net_sol)
                        .checked_mul(u128::from(pool.pool_token_supply))
                        .ok_or(ToroError::MathOverflow)?
                        / u128::from(pool.total_lamports),
                )
                .map_err(|_| ToroError::MathOverflow)?
            };
            let dep_fee = gross.saturating_sub(out);
            let ref_tokens = u64::try_from(
                u128::from(dep_fee) * u128::from(pool.sol_referral_fee) / 100,
            )
            .map_err(|_| ToroError::MathOverflow)?;
            (out, r_fee, ref_tokens)
        }
        ROUTE_KIND_LST_REDEEM_TO_WSOL => {
            require!(
                is_pinned_stake_pool_program(primary.owner()),
                ToroError::InvalidStakePoolProgram
            );
            let pool = {
                let d = primary.try_borrow()?;
                ParsedStakePool::parse(&d).map_err(|_| ToroError::InvalidStakePool)?
            };
            let gross_sol = pool.quote_withdraw_sol(amount_in)?;
            let fee_bps = read_router_fee_bps(remaining.first());
            let r_fee = bps_mul_floor(gross_sol, fee_bps)?;
            let out = gross_sol.checked_sub(r_fee).ok_or(ToroError::MathOverflow)?;
            (out, r_fee, 0)
        }
        ROUTE_KIND_SWAP_LST_TO_LST => {
            require!(!remaining.is_empty(), ToroError::InvalidStakePool);
            let pool_b_acc = &remaining[0];
            require!(
                is_pinned_stake_pool_program(primary.owner())
                    && is_pinned_stake_pool_program(pool_b_acc.owner()),
                ToroError::InvalidStakePoolProgram
            );
            let pool_a = {
                let d = primary.try_borrow()?;
                ParsedStakePool::parse(&d).map_err(|_| ToroError::InvalidStakePool)?
            };
            let pool_b = {
                let d = pool_b_acc.try_borrow()?;
                ParsedStakePool::parse(&d).map_err(|_| ToroError::InvalidStakePool)?
            };
            let gross_sol = pool_a.quote_withdraw_sol(amount_in)?;
            let fee_bps = read_router_fee_bps(remaining.get(1));
            let r_fee = bps_mul_floor(gross_sol, fee_bps)?;
            let net_sol = gross_sol.checked_sub(r_fee).ok_or(ToroError::MathOverflow)?;
            let out = pool_b.quote_deposit_sol(net_sol)?;
            (out, r_fee, 0)
        }
        ROUTE_KIND_WRAP => {
            require!(!remaining.is_empty(), ToroError::InvalidMint);
            let escrow = {
                let d = primary.try_borrow()?;
                ParsedTokenAccount::parse(&d)
                    .map_err(|_| ToroError::InvalidTokenAccount)?
                    .amount
            };
            let supply = {
                let d = remaining[0].try_borrow()?;
                ParsedMint::parse(&d)
                    .map_err(|_| ToroError::InvalidMint)?
                    .supply
            };
            let out = if supply == 0 {
                amount_in
            } else {
                convert_floor_nonzero(amount_in, u128::from(supply), u128::from(escrow))
                    .map_err(|_| ToroError::ZeroOutput)?
            };
            (out, 0, 0)
        }
        ROUTE_KIND_UNWRAP => {
            require!(!remaining.is_empty(), ToroError::InvalidMint);
            let escrow = {
                let d = primary.try_borrow()?;
                ParsedTokenAccount::parse(&d)
                    .map_err(|_| ToroError::InvalidTokenAccount)?
                    .amount
            };
            let supply = {
                let d = remaining[0].try_borrow()?;
                ParsedMint::parse(&d)
                    .map_err(|_| ToroError::InvalidMint)?
                    .supply
            };
            let out = convert_floor_nonzero(amount_in, u128::from(escrow), u128::from(supply))
                .map_err(|_| ToroError::ZeroOutput)?;
            (out, 0, 0)
        }
        _ => return Err(ToroError::InvalidBps.into()),
    };

    let mut ret = [0u8; 24];
    ret[0..8].copy_from_slice(&quoted_out.to_le_bytes());
    ret[8..16].copy_from_slice(&router_fee_lamports.to_le_bytes());
    ret[16..24].copy_from_slice(&referral_fee_tokens.to_le_bytes());
    set_return_data(&ret);

    emit!(RouterQuoteResult {
        route_kind,
        amount_in,
        quoted_out,
        router_fee_lamports,
        referral_fee_tokens,
    });
    Ok(())
}

/// Computes `Q64` floor NAV of any verified StakePool (`total_lamports / pool_token_supply`).
#[inline]
pub fn stake_pool_nav_x64(pool: &ParsedStakePool) -> Result<u128> {
    Ok(calc_nav_x64(pool.total_lamports, pool.pool_token_supply)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whirlpool_oracle_price_math_both_orderings() {
        let mk = |mint_a: Address, mint_b: Address, sqrt_price: u128| ParsedWhirlpool {
            whirlpools_config: EMPIRE_ORCA_CONFIG,
            tick_spacing: 64,
            fee_rate: 3_000,
            protocol_fee_rate: 2_500,
            liquidity: 1_000_000_000,
            sqrt_price,
            tick_current_index: 0,
            token_mint_a: mint_a,
            token_vault_a: Address::default(),
            token_mint_b: mint_b,
            token_vault_b: Address::default(),
        };
        // 1:1 price (sqrt_price = Q64)
        let p1 = whirlpool_torosol_price_x64(&mk(TOROSOL_MINT, WSOL_MINT, Q64)).unwrap();
        assert_eq!(p1, Q64);
        let p1_inv = whirlpool_torosol_price_x64(&mk(WSOL_MINT, TOROSOL_MINT, Q64)).unwrap();
        assert_eq!(p1_inv, Q64);

        // 4.0 SOL per toroSOL: sqrt(4) = 2 -> sqrt_price = 2 * Q64 (when A=toroSOL, B=wSOL)
        let p4 = whirlpool_torosol_price_x64(&mk(TOROSOL_MINT, WSOL_MINT, Q64 * 2)).unwrap();
        assert_eq!(p4, Q64 * 4);
        // Reversed ordering (A=wSOL, B=toroSOL): price_b_per_a = 0.25 -> sqrt(0.25) = 0.5 -> Q64/2
        let p4_inv = whirlpool_torosol_price_x64(&mk(WSOL_MINT, TOROSOL_MINT, Q64 / 2)).unwrap();
        assert_eq!(p4_inv, Q64 * 4);
    }

    #[test]
    fn router_pod_layout_aligned() {
        assert_eq!(core::mem::align_of::<RouterConfig>(), 8);
        assert_eq!(core::mem::size_of::<RouterConfig>() % 8, 0);
        // Frozen live mainnet RouterConfig size (#930): 8B disc + 1,328B body = 1,336B
        assert_eq!(8 + core::mem::size_of::<RouterConfig>(), 1_336);
    }

    #[test]
    fn router_aggro_presets_and_twap_ring() {
        let creator = [7u8; 32];
        for preset in [AggroPreset::Chill, AggroPreset::Balanced, AggroPreset::MostAggro] {
            let mut lever = FeeLever::from_preset_router(preset, FeeLeverMode::Hybrid, creator);
            let mut ring = TwapRingBuffer::default();
            ring.init_from_preset(preset, Q64, 1_000, 100).unwrap();
            assert!(lever.max_bps <= MAX_ROUTER_FEE_BPS);
            assert!(lever.min_bps <= lever.current_bps && lever.current_bps <= lever.max_bps);

            // Same-slot manipulation attempt -> strict no-op!
            let same = lever
                .record_and_crank(&mut ring, Q64 * 4, Q64, 100_000, 1_030, 100)
                .unwrap();
            assert!(!same.observed);
            assert!(!same.fee_changed);

            // Renounce is permanent & irreversible!
            lever.renounce_creator(&creator).unwrap();
            assert!(lever.is_renounced());
            assert!(lever.creator_set_bps(&creator, lever.min_bps).is_err());
        }
    }

    #[test]
    fn router_additive_pr1508_composition_and_caps() {
        // Casual human (`slot_ref_bps == 0`): exact realtime base lever (`<= MAX_ROUTER_FEE_BPS`).
        assert_eq!(compose_router_effective_bps(0, 0), 0);
        assert_eq!(compose_router_effective_bps(20, 0), 20);
        assert_eq!(compose_router_effective_bps(500, 0), 500);
        assert_eq!(compose_router_effective_bps(999, 0), MAX_ROUTER_FEE_BPS);

        // Repeat bot (`slot_ref_bps > 0`): STRICTLY ADDITIVE `base + slot_ref` (never swallowed by `max`!).
        assert_eq!(compose_router_effective_bps(25, 135), 160);
        assert_eq!(compose_router_effective_bps(50, 45), 95);
        assert_eq!(compose_router_effective_bps(20, 500), 520);
        assert_eq!(compose_router_effective_bps(500, 2_500), 3_000);
        assert_eq!(
            compose_router_effective_bps(500, 10_000),
            MAX_COMBINED_ROUTER_FEE_BPS
        );
        assert!(MAX_COMBINED_ROUTER_FEE_BPS < 10_000);
    }
}
