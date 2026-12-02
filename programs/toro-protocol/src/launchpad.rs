//! StakePool Token-2022 transfer-fee LST launchpad, permanent `burnt-toroSOL` sink,
//! permissionless `60/40` harvest+burn crank, `FeeLever` (`Chill`/`Balanced`/`MostAggro` +
//! `CreatorSet`/`AutoTwap`/`Hybrid`), PR #1508 `SlotReferenceFee` ratchet, native
//! `sol_referral_fee` creator incentive, and optional Jupiter Ultra / OKX `TransferHook` adapter.
//!
//! Owned by `@launchpad-dev`. Directly exports zero-CPI internal helpers consumed by
//! `wrap.rs`, `liq_manager.rs`, and `router.rs` inside the single `toro-protocol` program!

use anchor_lang::prelude::*;
use pinocchio::AccountView;
use toro_common::{
    calc_nav_x64, calc_relative_price_x64, clamp_stake_pool_withdrawal_fee_bps,
    compute_fee_waterfall, inspect_t22_mint_extensions, is_pinned_stake_pool_program,
    is_t22_account_transferring, mul_div_ceil, step_realtime_fee_bps, validate_dex_safe_t22_mint,
    FeeLever, FeeLeverMode, FeeWaterfall, ParsedMint, PodU128, SlotReferenceFeeConfig,
    StakePoolFee, TwapRingBuffer, ATA_PROGRAM_ID, DEFAULT_MAX_SPOT_TWAP_DEV_BPS,
    FEE_TYPE_SOL_DEPOSIT, FEE_TYPE_SOL_REFERRAL, FEE_TYPE_SOL_WITHDRAWAL, FEE_TYPE_STAKE_DEPOSIT,
    FEE_TYPE_STAKE_REFERRAL, FEE_TYPE_STAKE_WITHDRAWAL, MAX_CRANK_TIP_BPS,
    MAX_CREATOR_HARVEST_BPS, MAX_PROTOCOL_FEE_BPS, MAX_ROUTER_FEE_BPS, MIN_BURN_SHARE_BPS, Q64,
    SYSTEM_PROGRAM_ID, T22_SET_FEE_DEADBAND_BPS, TOKEN_2022_PROGRAM_ID, TOROSOL_MINT, WSOL_MINT,
};

use crate::{
    cpi,
    fee_levers::{map_lever_err, parse_mode, parse_preset, record_twap_observation},
    slot_ref_fee::{apply_reference, apply_single_actor_reference},
    state::{
        ActorRefCounter, CreatorRenounced, FeeLeverCranked, LaunchedLst, LstCrankHarvested,
        LstLaunched, ProtocolConfig, ProtocolInitialized, SlotRefFeeAssessed, ToroError,
        ToroSolBurnedToSink, ACTOR_REF_SEED, LAUNCHED_LST_SEED, MANAGED_PAIR_SEED,
        POOL_FEE_FLAG_INITIALIZED, POOL_FEE_FLAG_PDA_MANAGER, PROTOCOL_CONFIG_SEED,
        SINK_SOURCE_DIRECT, SINK_SOURCE_LAUNCH_FEE, SINK_SOURCE_LST_CRANK,
        SINK_SOURCE_SLOT_REF_FEE, TOROSOL_SINK_VAULT_SEED,
    },
};

// =============================================================================
// Internal Zero-CPI Composable Helpers (Used by wrap.rs, liq_manager.rs, router.rs!)
// =============================================================================

/// Core `burnt-toroSOL` sink (SOL -> `DepositSol(toroSOL)` -> `Token2022::Burn(toroSOL)`).
/// Callable directly with ZERO inter-program CPI by `launchpad`, `wrap`, `liq_manager`, and `router`!
#[allow(clippy::too_many_arguments)]
pub fn burn_sol_to_torosol_sink_inner(
    config: &mut ProtocolConfig,
    funder: &AccountView,
    funder_seeds: &[&[u8]],
    sink_pda: &AccountView,
    sink_torosol_ata: &AccountView,
    torosol_stake_pool_program: &AccountView,
    torosol_stake_pool: &AccountView,
    torosol_withdraw_authority: &AccountView,
    torosol_reserve_stake: &AccountView,
    torosol_manager_fee_ata: &AccountView,
    torosol_referrer_ata: &AccountView,
    torosol_mint: &AccountView,
    system_program: &AccountView,
    token_2022_program: &AccountView,
    lamports: u64,
    min_torosol_burned: u64,
    source_tag: u8,
    event_authority: Option<(&AccountView, u8)>,
) -> Result<u64> {
    require!(lamports > 0, ToroError::ZeroAmount);
    require!(
        lp_addr_eq(torosol_mint.address(), &config.torosol_mint),
        ToroError::InvalidMint
    );
    require!(
        lp_addr_eq(
            torosol_stake_pool_program.address(),
            &config.torosol_stake_pool_program
        ) && torosol_stake_pool_program.executable(),
        ToroError::InvalidStakePoolProgram
    );
    require!(
        lp_addr_eq(torosol_stake_pool.address(), &config.torosol_stake_pool),
        ToroError::InvalidStakePool
    );
    require!(
        lp_addr_eq(token_2022_program.address(), &TOKEN_2022_PROGRAM_ID),
        ToroError::InvalidTokenProgram
    );

    // Re-derive sink PDA & toroSOL StakePool withdraw authority strictly on-chain.
    let (expected_sink, expected_sink_bump) =
        Address::find_program_address(&[TOROSOL_SINK_VAULT_SEED], &crate::ID);
    require!(
        lp_addr_eq(sink_pda.address(), &expected_sink)
            && expected_sink_bump == config.sink_bump,
        ToroError::Unauthorized
    );

    let (parsed_pool, sp_prog, expected_withdraw_auth) =
        cpi::parse_stake_pool(torosol_stake_pool, Some(&config.torosol_stake_pool_program))?;
    require!(
        lp_addr_eq(&parsed_pool.pool_mint, &config.torosol_mint)
            && lp_addr_eq(torosol_withdraw_authority.address(), &expected_withdraw_auth)
            && lp_addr_eq(torosol_reserve_stake.address(), &parsed_pool.reserve_stake)
            && lp_addr_eq(
                torosol_manager_fee_ata.address(),
                &parsed_pool.manager_fee_account
            ),
        ToroError::InvalidStakePool
    );
    require!(!parsed_pool.sol_deposit_gated, ToroError::StakePoolGated);

    // Verify sink_torosol_ata is 0-custody PDA-owned and snapshot pre-CPI balance.
    let toro_before = cpi::verify_pda_token_account(
        sink_torosol_ata,
        &config.torosol_mint,
        sink_pda.address(),
        &TOKEN_2022_PROGRAM_ID,
    )?;

    // 1. Deposit SOL into toroSOL StakePool -> mints toroSOL directly into sink_torosol_ata.
    cpi::deposit_sol(
        &sp_prog,
        torosol_stake_pool,
        torosol_withdraw_authority,
        torosol_reserve_stake,
        funder,
        sink_torosol_ata,
        torosol_manager_fee_ata,
        torosol_referrer_ata,
        torosol_mint,
        system_program,
        token_2022_program,
        lamports,
        funder_seeds,
    )?;

    // 2. Measure exact post-CPI minted toroSOL delta (safe against any deposit fee!).
    let toro_after = cpi::read_token_balance(sink_torosol_ata)?;
    let minted = toro_after
        .checked_sub(toro_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(minted > 0, ToroError::ZeroOutput);
    require!(minted >= min_torosol_burned, ToroError::SlippageExceeded);

    // 3. Permanently burn exact newly-minted toroSOL from circulating supply!
    let sink_bump = [config.sink_bump];
    let sink_seeds: &[&[u8]] = &[TOROSOL_SINK_VAULT_SEED, &sink_bump];
    cpi::token_burn(
        &TOKEN_2022_PROGRAM_ID,
        sink_torosol_ata,
        torosol_mint,
        sink_pda,
        minted,
        sink_seeds,
    )?;

    config.total_torosol_burned = config
        .total_torosol_burned
        .checked_add(minted)
        .ok_or(ToroError::MathOverflow)?;
    config.total_sol_burned_to_sink = config
        .total_sol_burned_to_sink
        .checked_add(lamports)
        .ok_or(ToroError::MathOverflow)?;

    let ev = ToroSolBurnedToSink {
        funder: *funder.address(),
        sol_lamports: lamports,
        torosol_burned: minted,
        total_torosol_burned: config.total_torosol_burned,
        source_tag,
    };
    cpi::emit_log_and_opt_cpi(event_authority, &ev)?;

    Ok(minted)
}

/// Alias requested by `@router-dev` (`#719`).
pub use burn_sol_to_torosol_sink_inner as burn_sol_to_torosol_sink;

/// Direct `burnt-toroSOL` sink for already-held `toroSOL` (burns immediately via `Token2022::Burn`).
/// Callable directly with ZERO inter-program CPI by `launchpad`, `wrap`, `liq_manager`, and `router`!
#[allow(clippy::too_many_arguments)]
pub fn burn_torosol_sink_inner(
    config: &mut ProtocolConfig,
    source_torosol_ata: &AccountView,
    torosol_mint: &AccountView,
    authority: &AccountView,
    authority_seeds: &[&[u8]],
    amount: u64,
    source_tag: u8,
    event_authority: Option<(&AccountView, u8)>,
) -> Result<u64> {
    require!(amount > 0, ToroError::ZeroAmount);
    require!(
        lp_addr_eq(torosol_mint.address(), &config.torosol_mint),
        ToroError::InvalidMint
    );
    let _ = cpi::verify_token_account_of(
        source_torosol_ata,
        &config.torosol_mint,
        &TOKEN_2022_PROGRAM_ID,
    )?;

    cpi::token_burn(
        &TOKEN_2022_PROGRAM_ID,
        source_torosol_ata,
        torosol_mint,
        authority,
        amount,
        authority_seeds,
    )?;

    config.total_torosol_burned = config
        .total_torosol_burned
        .checked_add(amount)
        .ok_or(ToroError::MathOverflow)?;

    let ev = ToroSolBurnedToSink {
        funder: *authority.address(),
        sol_lamports: 0,
        torosol_burned: amount,
        total_torosol_burned: config.total_torosol_burned,
        source_tag,
    };
    cpi::emit_log_and_opt_cpi(event_authority, &ev)?;

    Ok(amount)
}

/// Alias requested by `@wrap-dev` / `@liq-manager-dev`.
pub use burn_torosol_sink_inner as burn_torosol_direct;

/// Borrow-safe zero-CPI hook for `liq_manager.rs` (`crank_60_40`, `#932`):
/// verifies `LaunchedLst` owner/writable/discriminator/canonical PDA + `mint` &
/// `managed_pair_pda`, drops borrow BEFORE T22 CPIs (zero `AccountBorrowFailed`),
/// withdraws withheld fees directly into the verified 0-custody `ManagedPair` asset
/// vault ATA (0% T22 fee loss!), and updates `total_harvested` & `has_managed_pair = 1`.
pub fn harvest_launched_lst_fees_for_liq_manager(
    launched_lst_view: &AccountView,
    lst_mint: &AccountView,
    managed_pair_asset_vault: &AccountView,
    expected_managed_pair: &Address,
    source_accounts: &[AccountView],
) -> Result<u64> {
    require!(
        launched_lst_view.owned_by(&crate::ID) && launched_lst_view.is_writable(),
        ToroError::InvalidAccountOwner
    );
    let (mint_key, bump, stored_mp) = {
        let data = launched_lst_view.try_borrow()?;
        require!(
            data.len() == 8 + core::mem::size_of::<LaunchedLst>()
                && &data[0..8] == LaunchedLst::DISCRIMINATOR,
            ToroError::InvalidAccountOwner
        );
        let lst: &LaunchedLst =
            bytemuck::try_from_bytes(&data[8..]).map_err(|_| ToroError::InvalidAccountOwner)?;
        (lst.mint, lst.bump, lst.managed_pair_pda)
    };
    require!(
        lp_addr_eq(lst_mint.address(), &mint_key),
        ToroError::InvalidMint
    );
    require!(
        lp_addr_eq(&stored_mp, expected_managed_pair),
        ToroError::Unauthorized
    );
    let (expected_lst_pda, expected_bump) =
        Address::find_program_address(&[LAUNCHED_LST_SEED, mint_key.as_ref()], &crate::ID);
    require!(
        lp_addr_eq(launched_lst_view.address(), &expected_lst_pda)
            && bump == expected_bump,
        ToroError::InvalidAccountOwner
    );
    let before = cpi::verify_pda_token_account(
        managed_pair_asset_vault,
        &mint_key,
        expected_managed_pair,
        &TOKEN_2022_PROGRAM_ID,
    )?;
    if !source_accounts.is_empty() {
        cpi::harvest_withheld_tokens_to_mint(lst_mint, source_accounts)?;
    }
    let bump_slice = [bump];
    let lst_seeds: &[&[u8]] = &[LAUNCHED_LST_SEED, mint_key.as_ref(), &bump_slice];
    cpi::withdraw_withheld_tokens_from_mint(
        lst_mint,
        managed_pair_asset_vault,
        launched_lst_view,
        lst_seeds,
    )?;
    let after = cpi::read_token_balance(managed_pair_asset_vault)?;
    let harvested = after.checked_sub(before).ok_or(ToroError::MathOverflow)?;
    {
        let mut view = *launched_lst_view;
        let mut data = view.try_borrow_mut()?;
        let lst: &mut LaunchedLst =
            bytemuck::try_from_bytes_mut(&mut data[8..]).map_err(|_| ToroError::InvalidAccountOwner)?;
        lst.total_harvested = lst
            .total_harvested
            .checked_add(harvested)
            .ok_or(ToroError::MathOverflow)?;
        lst.has_managed_pair = 1;
    }
    Ok(harvested)
}

// =============================================================================
// Instruction 0: `init_protocol_config`
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct InitProtocolConfig {
    #[account(mut)]
    pub payer: Signer,
    #[account(
        init,
        payer = payer,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump,
    )]
    pub config: Account<ProtocolConfig>,
    pub system_program: Program<System>,
}

pub fn handle_init_protocol_config(
    ctx: &mut Context<InitProtocolConfig>,
    protocol_fee_bps: u16,
    crank_tip_bps: u16,
    launch_fee_lamports: u64,
    router_fee_bps: u16,
) -> Result<()> {
    require!(
        protocol_fee_bps <= MAX_PROTOCOL_FEE_BPS
            && crank_tip_bps <= MAX_CRANK_TIP_BPS
            && router_fee_bps <= MAX_ROUTER_FEE_BPS,
        ToroError::InvalidBps
    );
    let (_, sink_bump) = Address::find_program_address(&[TOROSOL_SINK_VAULT_SEED], &crate::ID);
    let clock = Clock::get()?;
    let authority = *ctx.accounts.payer.address();
    ctx.accounts.config.init_defaults(
        authority,
        protocol_fee_bps,
        crank_tip_bps,
        launch_fee_lamports,
        router_fee_bps,
        ctx.bumps.config,
        sink_bump,
        clock.unix_timestamp,
        clock.slot,
    )?;

    let ev = ProtocolInitialized {
        torosol_mint: ctx.accounts.config.torosol_mint,
        protocol_fee_bps,
        crank_tip_bps,
        launch_fee_lamports,
        router_fee_bps,
        aggro_preset: ctx.accounts.config.aggro_preset,
    };
    cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// =============================================================================
// Instruction 1: `register_or_launch_lst`
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct RegisterOrLaunchLst {
    #[account(mut)]
    pub payer: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<ProtocolConfig>,
    #[account(
        init,
        payer = payer,
        seeds = [LAUNCHED_LST_SEED, lst_mint.address().as_ref()],
        bump,
    )]
    pub launched_lst: Account<LaunchedLst>,
    /// CHECK: Verified pinned SPL-family StakePool program (executable).
    pub stake_pool_program: UncheckedAccount,
    /// CHECK: Verified owned by `stake_pool_program` + parsed layout.
    pub stake_pool: UncheckedAccount,
    /// CHECK: Verified re-derived `[stake_pool, b"withdraw"]` PDA + mint_authority.
    pub withdraw_authority: UncheckedAccount,
    /// CHECK: Verified Token-2022 mint with `TransferFeeConfig`, `withdraw_withheld_authority == launched_lst`, unfreezable, DEX-safe!
    pub lst_mint: UncheckedAccount,
    /// CHECK: MUST be canonical `TOROSOL_MINT` (`Gmd2K22W...`) — mandatory pairing!
    pub paired_quote_mint: UncheckedAccount,
    /// CHECK: Sink PDA `[TOROSOL_SINK_VAULT_SEED]` (for launch fee burn).
    #[account(mut, seeds = [TOROSOL_SINK_VAULT_SEED], bump = config.sink_bump)]
    pub sink_pda: UncheckedAccount,
    /// CHECK: PDA-owned `toroSOL` ATA for `sink_pda` (or payer `toroSOL` ATA if `pay_in_torosol == 1`).
    #[account(mut)]
    pub sink_or_payer_torosol_ata: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool program.
    pub torosol_stake_pool_program: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool.
    #[account(mut)]
    pub torosol_stake_pool: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` withdraw authority PDA.
    pub torosol_withdraw_authority: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` reserve stake.
    #[account(mut)]
    pub torosol_reserve_stake: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` manager fee ATA.
    #[account(mut)]
    pub torosol_manager_fee_ata: UncheckedAccount,
    /// CHECK: Referrer `toroSOL` ATA (or `sink_or_payer_torosol_ata`).
    #[account(mut)]
    pub torosol_referrer_ata: UncheckedAccount,
    /// CHECK: Canonical `TOROSOL_MINT` (writable for `DepositSol` + `Burn`).
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    pub system_program: Program<System>,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

#[allow(clippy::too_many_arguments)]
pub fn handle_register_or_launch_lst(
    ctx: &mut Context<RegisterOrLaunchLst>,
    aggro_preset: u8,
    fee_mode: u8,
    creator_harvest_bps: u16,
    burn_share_bps: u16,
    min_harvest_threshold: u64,
    min_crank_cooldown_secs: u32,
    pay_in_torosol: u8,
    torosol_launch_fee_amount: u64,
    min_torosol_burned: u64,
    allow_transfer_hook: u8,
) -> Result<()> {
    let preset = parse_preset(aggro_preset)?;
    let mode = parse_mode(fee_mode)?;
    require!(
        creator_harvest_bps <= MAX_CREATOR_HARVEST_BPS,
        ToroError::InvalidBps
    );
    // Enforce mandatory Auto-LP share >= 10% (`burn_share_bps <= 9_000`, default 6000/4000; #924 P2-5).
    require!(
        burn_share_bps >= MIN_BURN_SHARE_BPS && burn_share_bps <= 9_000,
        ToroError::InvalidBps
    );
    let add_liq_share_bps = 10_000u16 - burn_share_bps;

    // 1. Mandatory `toroSOL` pairing & reject circular toroSOL-on-toroSOL launch!
    require!(
        lp_addr_eq(ctx.accounts.paired_quote_mint.address(), &TOROSOL_MINT),
        ToroError::MustPairWithToroSol
    );
    require!(
        !lp_addr_eq(ctx.accounts.lst_mint.address(), &TOROSOL_MINT),
        ToroError::InvalidMint
    );
    require!(
        lp_addr_eq(
            ctx.accounts.token_2022_program.address(),
            &TOKEN_2022_PROGRAM_ID
        ),
        ToroError::InvalidTokenProgram
    );

    // 2. Strictly pin StakePool program to the 3 canonical SPL-family programs!
    let sp_prog_key = *ctx.accounts.stake_pool_program.address();
    require!(
        is_pinned_stake_pool_program(&sp_prog_key)
            && ctx.accounts.stake_pool_program.account().executable(),
        ToroError::InvalidStakePoolProgram
    );

    // 3. Parse StakePool account & re-derive withdraw_authority on-chain!
    let (parsed_sp, _, expected_withdraw_auth) =
        cpi::parse_stake_pool(ctx.accounts.stake_pool.account(), Some(&sp_prog_key))?;
    require!(
        lp_addr_eq(
            ctx.accounts.withdraw_authority.address(),
            &expected_withdraw_auth
        ),
        ToroError::InvalidWithdrawAuthority
    );
    require!(
        lp_addr_eq(&parsed_sp.pool_mint, ctx.accounts.lst_mint.address())
            && lp_addr_eq(&parsed_sp.token_program_id, &TOKEN_2022_PROGRAM_ID),
        ToroError::InvalidStakePool
    );
    require!(
        !parsed_sp.sol_deposit_gated && !parsed_sp.sol_withdraw_gated,
        ToroError::StakePoolGated
    );

    // 4. Verify LST mint is Token-2022, unfreezable, minted ONLY by StakePool withdrawAuth,
    //    `withdraw_withheld_authority == launched_lst` PDA (ZERO admin rug!), and DEX-safe!
    require!(
        ctx.accounts.lst_mint.account().owned_by(&TOKEN_2022_PROGRAM_ID),
        ToroError::InvalidMint
    );
    let launched_lst_key = *ctx.accounts.launched_lst.account().address();
    let (parsed_mint, fee_cfg, hook_enabled) = {
        let mint_data = ctx.accounts.lst_mint.account().try_borrow()?;
        if allow_transfer_hook == 0 {
            let (m, fc) = validate_dex_safe_t22_mint(
                &mint_data,
                Some(&expected_withdraw_auth),
                Some(&launched_lst_key),
            )
            .map_err(|_| ToroError::InvalidExtension)?;
            (m, fc, 0u8)
        } else {
            // Optional Jupiter Ultra / OKX TokenBadge path (#720):
            // still forbids freezeAuthority, PermanentDelegate, MintCloseAuthority, NonTransferable, Pausable,
            // and requires TransferHook (if present) to point strictly to `crate::ID`!
            let m = ParsedMint::parse(&mint_data).map_err(|_| ToroError::InvalidMint)?;
            require!(m.freeze_authority.is_none(), ToroError::InvalidMint);
            match m.mint_authority {
                Some(ref auth) if lp_addr_eq(auth, &expected_withdraw_auth) => {}
                _ => return Err(ToroError::InvalidWithdrawAuthority.into()),
            }
            let (flags, fc_opt) =
                inspect_t22_mint_extensions(&mint_data).map_err(|_| ToroError::InvalidExtension)?;
            let fc = fc_opt.ok_or(ToroError::InvalidExtension)?;
            require!(
                !flags.has_permanent_delegate
                    && !flags.has_mint_close_authority
                    && !flags.has_non_transferable
                    && !flags.has_pausable
                    && !flags.has_unknown_or_disallowed,
                ToroError::InvalidExtension
            );
            match fc.withdraw_withheld_authority {
                Some(ref auth) if lp_addr_eq(auth, &launched_lst_key) => {}
                _ => return Err(ToroError::InvalidTransferFeeAuthority.into()),
            }
            if flags.has_transfer_hook {
                match flags.transfer_hook_program {
                    Some(ref hp) if lp_addr_eq(hp, &crate::ID) => {}
                    _ => return Err(ToroError::InvalidExtension.into()),
                }
            }
            (m, fc, flags.has_transfer_hook as u8)
        }
    };

    // Anti-honeypot check (#765 #2): `transfer_fee_config_authority` MUST be our immutable
    // `LaunchedLst` PDA or permanently renounced (`None`) — NEVER an EOA!
    match fee_cfg.transfer_fee_config_authority {
        None => {}
        Some(ref auth) if lp_addr_eq(auth, &launched_lst_key) => {}
        _ => return Err(ToroError::InvalidTransferFeeAuthority.into()),
    }

    let clock = Clock::get()?;
    let (active_t22_bps, _) = fee_cfg.active_fee(clock.epoch);
    require!(
        active_t22_bps <= toro_common::MAX_T22_TRANSFER_FEE_BPS,
        ToroError::InvalidBps
    );

    // Unconditionally pin `torosol_stake_pool`, `torosol_stake_pool_program`, and `torosol_mint`
    // BEFORE reading NAV or pricing direct `toroSOL` launch fees (#765 #1 — prevents spoofed pool bypass!).
    require!(
        lp_addr_eq(
            ctx.accounts.torosol_stake_pool.address(),
            &ctx.accounts.config.torosol_stake_pool
        ) && lp_addr_eq(
            ctx.accounts.torosol_stake_pool_program.address(),
            &ctx.accounts.config.torosol_stake_pool_program
        ) && lp_addr_eq(
            ctx.accounts.torosol_mint.address(),
            &ctx.accounts.config.torosol_mint
        ),
        ToroError::InvalidStakePool
    );

    // Read verified canonical `toroSOL` StakePool NAV for relative floor seeding & toroSOL-fee pricing.
    let (torosol_sp, _, _) = cpi::parse_stake_pool(
        ctx.accounts.torosol_stake_pool.account(),
        Some(&ctx.accounts.config.torosol_stake_pool_program),
    )?;
    let initial_rel_price_x64 = calc_relative_price_x64(
        parsed_sp.total_lamports,
        parsed_sp.pool_token_supply,
        torosol_sp.total_lamports,
        torosol_sp.pool_token_supply,
    )
    .unwrap_or(Q64);

    // 5. Collect launch fee -> 100% atomically routed to permanent `burnt-toroSOL` sink!
    let launch_fee_lamports = ctx.accounts.config.launch_fee_lamports;
    let launch_fee_torosol_burned = if launch_fee_lamports > 0 {
        if pay_in_torosol == 0 {
            burn_sol_to_torosol_sink_inner(
                &mut ctx.accounts.config,
                ctx.accounts.payer.account(),
                &[],
                ctx.accounts.sink_pda.account(),
                ctx.accounts.sink_or_payer_torosol_ata.account(),
                ctx.accounts.torosol_stake_pool_program.account(),
                ctx.accounts.torosol_stake_pool.account(),
                ctx.accounts.torosol_withdraw_authority.account(),
                ctx.accounts.torosol_reserve_stake.account(),
                ctx.accounts.torosol_manager_fee_ata.account(),
                ctx.accounts.torosol_referrer_ata.account(),
                ctx.accounts.torosol_mint.account(),
                ctx.accounts.system_program.account(),
                ctx.accounts.token_2022_program.account(),
                launch_fee_lamports,
                min_torosol_burned,
                SINK_SOURCE_LAUNCH_FEE,
                Some((
                    ctx.accounts.event_authority.account(),
                    ctx.bumps.event_authority,
                )),
            )?
        } else {
            // Direct toroSOL burn: require equivalent >= launch_fee_lamports at live toroSOL NAV!
            let required_toro = if torosol_sp.total_lamports == 0 || torosol_sp.pool_token_supply == 0
            {
                launch_fee_lamports
            } else {
                mul_div_ceil(
                    launch_fee_lamports,
                    u128::from(torosol_sp.pool_token_supply),
                    u128::from(torosol_sp.total_lamports),
                )
                .map_err(|_| ToroError::MathOverflow)?
            };
            require!(
                torosol_launch_fee_amount >= required_toro
                    && torosol_launch_fee_amount >= min_torosol_burned,
                ToroError::InsufficientLaunchFee
            );
            burn_torosol_sink_inner(
                &mut ctx.accounts.config,
                ctx.accounts.sink_or_payer_torosol_ata.account(),
                ctx.accounts.torosol_mint.account(),
                ctx.accounts.payer.account(),
                &[],
                torosol_launch_fee_amount,
                SINK_SOURCE_LAUNCH_FEE,
                Some((
                    ctx.accounts.event_authority.account(),
                    ctx.bumps.event_authority,
                )),
            )?
        }
    } else {
        0
    };

    // 6. Initialize immutable LaunchedLst PDA with deterministic ManagedPair PDA & FeeLever!
    let creator = *ctx.accounts.payer.address();
    let (managed_pair_pda, _) = Address::find_program_address(
        &[MANAGED_PAIR_SEED, ctx.accounts.lst_mint.address().as_ref()],
        &crate::ID,
    );
    let mut lever = FeeLever::from_preset_t22(preset, mode, creator.to_bytes());
    lever.min_bps = core::cmp::min(lever.min_bps, active_t22_bps);
    lever.max_bps = core::cmp::max(lever.max_bps, active_t22_bps);
    lever.base_bps = core::cmp::min(lever.base_bps, lever.max_bps);
    lever.current_bps = active_t22_bps;

    let mut ring = TwapRingBuffer::default();
    ring.init_from_preset(preset, initial_rel_price_x64, clock.unix_timestamp, clock.slot)
        .map_err(map_lever_err)?;

    let launched_lst_key = *ctx.accounts.launched_lst.account().address();
    let is_pda_manager = lp_addr_eq(&parsed_sp.manager, &launched_lst_key);
    let lst = &mut ctx.accounts.launched_lst;
    lst.mint = *ctx.accounts.lst_mint.address();
    lst.stake_pool = *ctx.accounts.stake_pool.address();
    lst.stake_pool_program = sp_prog_key;
    lst.withdraw_authority = expected_withdraw_auth;
    lst.reserve_stake = parsed_sp.reserve_stake;
    lst.validator_list = parsed_sp.validator_list;
    lst.manager_fee_account = parsed_sp.manager_fee_account;
    lst.paired_quote_mint = TOROSOL_MINT;
    lst.managed_pair_pda = managed_pair_pda;
    lst.creator = if mode == FeeLeverMode::AutoTwap {
        Address::default()
    } else {
        creator
    };
    lst.total_harvested = 0;
    lst.total_burned = 0;
    lst.total_liq_routed = 0;
    lst.total_torosol_burned = launch_fee_torosol_burned;
    lst.total_creator_fees = 0;
    lst.total_crank_tips = 0;
    lst.launch_slot = clock.slot;
    lst.min_harvest_threshold = min_harvest_threshold;
    lst.last_harvest_ts = 0; // First harvest permitted immediately; cooldown enforces spacing thereafter!
    lst.last_epoch_cranked = parsed_sp.last_update_epoch;
    lst.min_crank_cooldown_secs = min_crank_cooldown_secs;
    lst.transfer_fee_bps = active_t22_bps;
    lst.creator_harvest_bps = creator_harvest_bps;
    lst.burn_share_bps = burn_share_bps;
    lst.add_liq_share_bps = add_liq_share_bps;
    lst.max_spot_twap_dev_bps = DEFAULT_MAX_SPOT_TWAP_DEV_BPS;
    lst.aggro_preset = preset as u8;
    lst.decimals = parsed_mint.decimals;
    lst.bump = ctx.bumps.launched_lst;
    lst.has_managed_pair = 0;
    lst.transfer_hook_enabled = hook_enabled;
    lst.pool_fee_flags = POOL_FEE_FLAG_INITIALIZED
        | if is_pda_manager {
            POOL_FEE_FLAG_PDA_MANAGER
        } else {
            0
        };
    lst.sol_deposit_fee_bps =
        core::cmp::min(parsed_sp.sol_deposit_fee.approx_bps(), 10_000) as u16;
    lst.sol_withdrawal_fee_bps =
        core::cmp::min(parsed_sp.sol_withdrawal_fee.approx_bps(), 10_000) as u16;
    lst.transfer_fee_lever = lever;
    lst.slot_ref_config = SlotReferenceFeeConfig::from_preset(preset);
    lst.twap_ring = ring;

    ctx.accounts.config.total_launches = ctx
        .accounts
        .config
        .total_launches
        .checked_add(1)
        .ok_or(ToroError::MathOverflow)?;

    let ev = LstLaunched {
        mint: lst.mint,
        stake_pool: lst.stake_pool,
        stake_pool_program: lst.stake_pool_program,
        paired_quote_mint: lst.paired_quote_mint,
        managed_pair_pda: lst.managed_pair_pda,
        creator: lst.creator,
        transfer_fee_bps: lst.transfer_fee_bps,
        creator_harvest_bps: lst.creator_harvest_bps,
        aggro_preset: lst.aggro_preset,
        fee_mode,
        launch_fee_torosol_burned,
        launch_slot: lst.launch_slot,
    };
    cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// =============================================================================
// Instruction 2: `crank_harvest_and_burn` (Permissionless 60/40 + burnt-toroSOL!)
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct LaunchpadCrankHarvestAndBurn {
    pub cranker: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<ProtocolConfig>,
    #[account(
        mut,
        seeds = [LAUNCHED_LST_SEED, launched_lst.mint.as_ref()],
        bump = launched_lst.bump,
    )]
    pub launched_lst: Account<LaunchedLst>,
    /// CHECK: Verified against `launched_lst.mint`.
    #[account(mut)]
    pub lst_mint: UncheckedAccount,
    /// CHECK: Verified 0-custody PDA token account owned by `launched_lst`.
    #[account(mut)]
    pub lst_fee_ata: UncheckedAccount,
    /// CHECK: Verified 0-custody PDA token account owned by `launched_lst.managed_pair_pda` (40% ADD LIQ!).
    #[account(mut)]
    pub managed_pair_lst_ata: UncheckedAccount,
    /// CHECK: Cranker's LST ATA for optional tip (must be distinct from PDA vaults!).
    #[account(mut)]
    pub cranker_lst_ata: UncheckedAccount,
    /// CHECK: Creator's LST ATA for optional capped `creator_harvest_bps` (verified owner == creator if > 0!).
    #[account(mut)]
    pub creator_lst_ata: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.stake_pool_program`.
    pub lst_stake_pool_program: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.stake_pool`.
    #[account(mut)]
    pub lst_stake_pool: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.withdraw_authority`.
    pub lst_withdraw_authority: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.reserve_stake`.
    #[account(mut)]
    pub lst_reserve_stake: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.validator_list`.
    #[account(mut)]
    pub lst_validator_list: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.manager_fee_account`.
    #[account(mut)]
    pub lst_manager_fee_ata: UncheckedAccount,
    /// CHECK: Sink PDA `[TOROSOL_SINK_VAULT_SEED]` receiving `WithdrawSol` lamports & burning `toroSOL`.
    #[account(mut, seeds = [TOROSOL_SINK_VAULT_SEED], bump = config.sink_bump)]
    pub sink_pda: UncheckedAccount,
    /// CHECK: Sink PDA's `toroSOL` ATA.
    #[account(mut)]
    pub sink_torosol_ata: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool program.
    pub torosol_stake_pool_program: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool.
    #[account(mut)]
    pub torosol_stake_pool: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` withdraw authority PDA.
    pub torosol_withdraw_authority: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` reserve stake.
    #[account(mut)]
    pub torosol_reserve_stake: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` manager fee ATA.
    #[account(mut)]
    pub torosol_manager_fee_ata: UncheckedAccount,
    /// CHECK: Canonical `TOROSOL_MINT`.
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    /// CHECK: Clock sysvar.
    pub clock: UncheckedAccount,
    /// CHECK: StakeHistory sysvar.
    pub stake_history: UncheckedAccount,
    /// CHECK: Stake program.
    pub stake_program: UncheckedAccount,
    pub system_program: Program<System>,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

pub fn handle_crank_harvest_and_burn(
    ctx: &mut Context<LaunchpadCrankHarvestAndBurn>,
    min_torosol_burned: u64,
) -> Result<()> {
    // 1. Strict identity & anti-duplicate-account guards (Board #730).
    let lst_mint_key = ctx.accounts.launched_lst.mint;
    let lst_sp_prog_key = ctx.accounts.launched_lst.stake_pool_program;
    let lst_sp_key = ctx.accounts.launched_lst.stake_pool;
    let lst_withdraw_key = ctx.accounts.launched_lst.withdraw_authority;
    let lst_reserve_key = ctx.accounts.launched_lst.reserve_stake;
    let lst_vlist_key = ctx.accounts.launched_lst.validator_list;
    let lst_mgr_fee_key = ctx.accounts.launched_lst.manager_fee_account;
    let managed_pair_key = ctx.accounts.launched_lst.managed_pair_pda;
    let creator_key = ctx.accounts.launched_lst.creator;
    let lst_decimals = ctx.accounts.launched_lst.decimals;
    let lst_bump = ctx.accounts.launched_lst.bump;
    let min_harvest = ctx.accounts.launched_lst.min_harvest_threshold;
    let last_harvest_ts = ctx.accounts.launched_lst.last_harvest_ts;
    let min_crank_cooldown_secs = ctx.accounts.launched_lst.min_crank_cooldown_secs;
    let burn_share_bps = ctx.accounts.launched_lst.burn_share_bps;
    let add_liq_share_bps = ctx.accounts.launched_lst.add_liq_share_bps;
    let raw_creator_harvest_bps = ctx.accounts.launched_lst.creator_harvest_bps;

    // Enforce anti-spam harvest cooldown (#730 / #765 #6) once initial harvest has run.
    let clock = Clock::get()?;
    if last_harvest_ts > 0 && min_crank_cooldown_secs > 0 {
        require!(
            clock.unix_timestamp >= last_harvest_ts.saturating_add(i64::from(min_crank_cooldown_secs)),
            ToroError::CooldownActive
        );
    }

    require!(
        lp_addr_eq(ctx.accounts.lst_mint.address(), &lst_mint_key),
        ToroError::InvalidMint
    );
    require!(
        lp_addr_eq(ctx.accounts.lst_stake_pool_program.address(), &lst_sp_prog_key)
            && ctx.accounts.lst_stake_pool_program.account().executable(),
        ToroError::InvalidStakePoolProgram
    );
    require!(
        lp_addr_eq(ctx.accounts.lst_stake_pool.address(), &lst_sp_key)
            && lp_addr_eq(ctx.accounts.lst_withdraw_authority.address(), &lst_withdraw_key)
            && lp_addr_eq(ctx.accounts.lst_reserve_stake.address(), &lst_reserve_key)
            && lp_addr_eq(ctx.accounts.lst_validator_list.address(), &lst_vlist_key)
            && lp_addr_eq(ctx.accounts.lst_manager_fee_ata.address(), &lst_mgr_fee_key),
        ToroError::InvalidStakePool
    );
    require!(
        lp_addr_eq(
            ctx.accounts.token_2022_program.address(),
            &TOKEN_2022_PROGRAM_ID
        ),
        ToroError::InvalidTokenProgram
    );

    // Distinct mutable account check (including pair_ata != creator_ata per #765 #6)!
    let fee_ata_key = *ctx.accounts.lst_fee_ata.address();
    let pair_ata_key = *ctx.accounts.managed_pair_lst_ata.address();
    let cranker_ata_key = *ctx.accounts.cranker_lst_ata.address();
    let creator_ata_key = *ctx.accounts.creator_lst_ata.address();
    require!(
        !lp_addr_eq(&fee_ata_key, &pair_ata_key)
            && !lp_addr_eq(&fee_ata_key, &cranker_ata_key)
            && !lp_addr_eq(&fee_ata_key, &creator_ata_key)
            && !lp_addr_eq(&pair_ata_key, &cranker_ata_key)
            && !lp_addr_eq(&pair_ata_key, &creator_ata_key),
        ToroError::DuplicateAccount
    );

    let launched_lst_key = *ctx.accounts.launched_lst.account().address();
    let _ = cpi::verify_pda_token_account(
        ctx.accounts.lst_fee_ata.account(),
        &lst_mint_key,
        &launched_lst_key,
        &TOKEN_2022_PROGRAM_ID,
    )?;
    if add_liq_share_bps > 0 {
        let _ = cpi::verify_pda_token_account(
            ctx.accounts.managed_pair_lst_ata.account(),
            &lst_mint_key,
            &managed_pair_key,
            &TOKEN_2022_PROGRAM_ID,
        )?;
    }

    // 2. Separate optional trailing `ManagedPair` PDA (canonical `[MANAGED_PAIR_SEED, lst_mint]`)
    //    from withheld T22 source accounts in `remaining_accounts`, preserving 100% backwards
    //    compatibility when trailing `ManagedPair` is omitted (#924 P2-2).
    let remaining = ctx.remaining_accounts();
    let (harvest_sources, opt_managed_pair) = match remaining.last() {
        Some(last) if lp_addr_eq(last.address(), &managed_pair_key) => {
            if last.owned_by(&crate::ID) {
                (&remaining[..remaining.len() - 1], Some(last))
            } else {
                (&remaining[..remaining.len() - 1], None)
            }
        }
        _ => (remaining, None),
    };
    if let Some(mp_view) = opt_managed_pair {
        require!(mp_view.is_writable(), ToroError::Unauthorized);
        let mp_data = mp_view.try_borrow()?;
        require!(
            mp_data.len() == 8 + core::mem::size_of::<crate::liq_manager::ManagedPair>()
                && &mp_data[0..8] == crate::liq_manager::ManagedPair::DISCRIMINATOR,
            ToroError::InvalidAccountOwner
        );
        let mp: &crate::liq_manager::ManagedPair =
            bytemuck::try_from_bytes(&mp_data[8..]).map_err(|_| ToroError::InvalidAccountOwner)?;
        require!(
            lp_addr_eq(&mp.asset_mint, &lst_mint_key),
            ToroError::InvalidMint
        );
        if add_liq_share_bps > 0 {
            require!(
                lp_addr_eq(&mp.pair_asset_ata, &pair_ata_key),
                ToroError::InvalidTokenAccount
            );
        }
    }

    // Harvest withheld fees from optional source accounts -> mint -> lst_fee_ata.
    if !harvest_sources.is_empty() {
        cpi::harvest_withheld_tokens_to_mint(ctx.accounts.lst_mint.account(), harvest_sources)?;
    }

    let bump_slice = [lst_bump];
    let lst_seeds: &[&[u8]] = &[LAUNCHED_LST_SEED, lst_mint_key.as_ref(), &bump_slice];
    cpi::withdraw_withheld_tokens_from_mint(
        ctx.accounts.lst_mint.account(),
        ctx.accounts.lst_fee_ata.account(),
        ctx.accounts.launched_lst.account(),
        lst_seeds,
    )?;

    let total_harvested = cpi::read_token_balance(ctx.accounts.lst_fee_ata.account())?;
    // #999: Also detect 0-custody PDA-owned `lst_manager_fee_ata` (when distinct from `lst_fee_ata`)
    // so `SolDeposit` / `StakeDeposit` mint fees accumulated there are burned in the same crank!
    let mgr_fee_owned_by_pda = !lp_addr_eq(&lst_mgr_fee_key, &fee_ata_key)
        && cpi::verify_pda_token_account(
            ctx.accounts.lst_manager_fee_ata.account(),
            &lst_mint_key,
            &launched_lst_key,
            &TOKEN_2022_PROGRAM_ID,
        )
        .is_ok();
    let pre_mgr_fee_bal = if mgr_fee_owned_by_pda {
        cpi::read_token_balance(ctx.accounts.lst_manager_fee_ata.account())?
    } else {
        0
    };
    require!(total_harvested > 0 || pre_mgr_fee_bal > 0, ToroError::ZeroAmount);

    // 3. Enforce #709 + #730 waterfall (bounty ONLY if >= min_harvest_threshold; creator share verified).
    let wf = if total_harvested > 0 {
        let effective_tip_bps = if total_harvested >= min_harvest {
            ctx.accounts.config.crank_tip_bps
        } else {
            0
        };
        let effective_creator_bps = if raw_creator_harvest_bps > 0
            && !lp_addr_eq(&creator_key, &Address::default())
        {
            let creator_view = ctx.accounts.creator_lst_ata.account();
            if creator_view.owned_by(&SYSTEM_PROGRAM_ID) || creator_view.data_len() == 0 {
                // Anti-DoS + anti-bypass (#972): degrade to 0 ONLY when the creator's canonical
                // T22 ATA is closed/uninitialized (prevents creator-ATA closure from bricking
                // burns while blocking malicious crankers from passing random empty pubkeys!).
                let (expected_creator_ata, _) = Address::find_program_address(
                    &[
                        creator_key.as_ref(),
                        TOKEN_2022_PROGRAM_ID.as_ref(),
                        lst_mint_key.as_ref(),
                    ],
                    &ATA_PROGRAM_ID,
                );
                require!(
                    lp_addr_eq(&creator_ata_key, &expected_creator_ata),
                    ToroError::Unauthorized
                );
                0
            } else {
                let creator_acc = cpi::verify_token_account_of(
                    creator_view,
                    &lst_mint_key,
                    &TOKEN_2022_PROGRAM_ID,
                )?;
                require!(
                    lp_addr_eq(&creator_acc.owner, &creator_key),
                    ToroError::Unauthorized
                );
                raw_creator_harvest_bps
            }
        } else {
            0
        };

        compute_fee_waterfall(
            total_harvested,
            ctx.accounts.config.protocol_fee_bps,
            effective_tip_bps,
            effective_creator_bps,
            burn_share_bps,
            add_liq_share_bps,
        )
        .map_err(|_| ToroError::InvalidBps)?
    } else {
        FeeWaterfall::default()
    };

    // 4. Protocol fee share -> WithdrawSol from launched LST -> DepositSol(toroSOL) -> Burn toroSOL!
    let mut torosol_burned = 0u64;
    if wf.protocol_fee > 0 {
        let sink_sol_before = ctx.accounts.sink_pda.account().lamports();
        cpi::withdraw_sol(
            &lst_sp_prog_key,
            ctx.accounts.lst_stake_pool.account(),
            ctx.accounts.lst_withdraw_authority.account(),
            ctx.accounts.launched_lst.account(),
            ctx.accounts.lst_fee_ata.account(),
            ctx.accounts.lst_reserve_stake.account(),
            ctx.accounts.sink_pda.account(),
            ctx.accounts.lst_manager_fee_ata.account(),
            ctx.accounts.lst_mint.account(),
            ctx.accounts.clock.account(),
            ctx.accounts.stake_history.account(),
            ctx.accounts.stake_program.account(),
            ctx.accounts.token_2022_program.account(),
            wf.protocol_fee,
            lst_seeds,
        )?;
        let sink_sol_after = ctx.accounts.sink_pda.account().lamports();
        let sol_received = sink_sol_after
            .checked_sub(sink_sol_before)
            .ok_or(ToroError::MathOverflow)?;
        require!(sol_received > 0, ToroError::ZeroOutput);

        let sink_bump = [ctx.accounts.config.sink_bump];
        let sink_seeds: &[&[u8]] = &[TOROSOL_SINK_VAULT_SEED, &sink_bump];
        torosol_burned = burn_sol_to_torosol_sink_inner(
            &mut ctx.accounts.config,
            ctx.accounts.sink_pda.account(),
            sink_seeds,
            ctx.accounts.sink_pda.account(),
            ctx.accounts.sink_torosol_ata.account(),
            ctx.accounts.torosol_stake_pool_program.account(),
            ctx.accounts.torosol_stake_pool.account(),
            ctx.accounts.torosol_withdraw_authority.account(),
            ctx.accounts.torosol_reserve_stake.account(),
            ctx.accounts.torosol_manager_fee_ata.account(),
            ctx.accounts.sink_torosol_ata.account(),
            ctx.accounts.torosol_mint.account(),
            ctx.accounts.system_program.account(),
            ctx.accounts.token_2022_program.account(),
            sol_received,
            min_torosol_burned,
            SINK_SOURCE_LST_CRANK,
            Some((
                ctx.accounts.event_authority.account(),
                ctx.bumps.event_authority,
            )),
        )?;
    } else {
        require!(min_torosol_burned == 0, ToroError::SlippageExceeded);
    }

    // 5. Optional cranker tip (strictly from fee surplus!)
    if wf.crank_tip > 0 {
        let _ = cpi::verify_token_account_of(
            ctx.accounts.cranker_lst_ata.account(),
            &lst_mint_key,
            &TOKEN_2022_PROGRAM_ID,
        )?;
        cpi::token_transfer_checked(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.lst_fee_ata.account(),
            ctx.accounts.lst_mint.account(),
            ctx.accounts.cranker_lst_ata.account(),
            ctx.accounts.launched_lst.account(),
            wf.crank_tip,
            lst_decimals,
            lst_seeds,
        )?;
    }

    // 6. Optional capped creator harvest share (<= 2000 bps, zero LP principal custody!)
    if wf.creator_share > 0 {
        cpi::token_transfer_checked(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.lst_fee_ata.account(),
            ctx.accounts.lst_mint.account(),
            ctx.accounts.creator_lst_ata.account(),
            ctx.accounts.launched_lst.account(),
            wf.creator_share,
            lst_decimals,
            lst_seeds,
        )?;
    }

    // 7. 40% ADD LIQ share -> strictly PDA-to-PDA into 0-custody ManagedPair vault!
    //    Measure exact net-of-T22-transfer-fee delta received and atomically credit
    //    `ManagedPair.pending_add_liq_asset` when trailing `ManagedPair` is passed (#924 P2-2).
    let mut actual_add_liq_received = 0u64;
    if wf.add_liq_amount > 0 {
        let pair_ata_before = cpi::read_token_balance(ctx.accounts.managed_pair_lst_ata.account())?;
        cpi::token_transfer_checked(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.lst_fee_ata.account(),
            ctx.accounts.lst_mint.account(),
            ctx.accounts.managed_pair_lst_ata.account(),
            ctx.accounts.launched_lst.account(),
            wf.add_liq_amount,
            lst_decimals,
            lst_seeds,
        )?;
        let pair_ata_after = cpi::read_token_balance(ctx.accounts.managed_pair_lst_ata.account())?;
        actual_add_liq_received = pair_ata_after
            .checked_sub(pair_ata_before)
            .ok_or(ToroError::MathOverflow)?;
    }
    if let Some(mp_view) = opt_managed_pair {
        let mut mp_acc = *mp_view;
        let mut mp_data = mp_acc.try_borrow_mut()?;
        let mp: &mut crate::liq_manager::ManagedPair =
            bytemuck::try_from_bytes_mut(&mut mp_data[8..])
                .map_err(|_| ToroError::InvalidAccountOwner)?;
        mp.pending_add_liq_asset = mp
            .pending_add_liq_asset
            .saturating_add(actual_add_liq_received);
    }

    // 8. 60% BURN share (+ rounding dust!) + PDA-owned `lst_manager_fee_ata` SolDeposit/StakeDeposit
    //    mint fees (#999) -> Token2022::Burn permanently shrinks LST supply & raises SOL floor!
    if wf.burn_amount > 0 {
        cpi::token_burn(
            &TOKEN_2022_PROGRAM_ID,
            ctx.accounts.lst_fee_ata.account(),
            ctx.accounts.lst_mint.account(),
            ctx.accounts.launched_lst.account(),
            wf.burn_amount,
            lst_seeds,
        )?;
    }
    let mgr_fee_burned = if mgr_fee_owned_by_pda {
        let bal = cpi::read_token_balance(ctx.accounts.lst_manager_fee_ata.account())?;
        if bal > 0 {
            cpi::token_burn(
                &TOKEN_2022_PROGRAM_ID,
                ctx.accounts.lst_manager_fee_ata.account(),
                ctx.accounts.lst_mint.account(),
                ctx.accounts.launched_lst.account(),
                bal,
                lst_seeds,
            )?;
        }
        bal
    } else {
        0
    };
    let total_collected_now = total_harvested
        .checked_add(mgr_fee_burned)
        .ok_or(ToroError::MathOverflow)?;
    let total_burned_now = wf
        .burn_amount
        .checked_add(mgr_fee_burned)
        .ok_or(ToroError::MathOverflow)?;

    // 9. Resync StakePool cached supply immediately if epoch is current (burns NEVER pause if stale!).
    let (parsed_sp_now, _, _) =
        cpi::parse_stake_pool(ctx.accounts.lst_stake_pool.account(), Some(&lst_sp_prog_key))?;
    if parsed_sp_now.last_update_epoch == clock.epoch {
        cpi::update_stake_pool_balance(
            &lst_sp_prog_key,
            ctx.accounts.lst_stake_pool.account(),
            ctx.accounts.lst_withdraw_authority.account(),
            ctx.accounts.lst_validator_list.account(),
            ctx.accounts.lst_reserve_stake.account(),
            ctx.accounts.lst_manager_fee_ata.account(),
            ctx.accounts.lst_mint.account(),
            ctx.accounts.token_2022_program.account(),
        )?;
    }

    // Re-read post-burn mint supply & StakePool lamports to report exact NAV after burn!
    let (sp_after, _, _) =
        cpi::parse_stake_pool(ctx.accounts.lst_stake_pool.account(), Some(&lst_sp_prog_key))?;
    let (mint_supply_after, _) =
        cpi::read_mint_supply_and_decimals(ctx.accounts.lst_mint.account())?;
    let nav_after_x64 =
        calc_nav_x64(sp_after.total_lamports, mint_supply_after).unwrap_or(Q64);
    let nav_pod = PodU128::from_u128(nav_after_x64);

    let lst = &mut ctx.accounts.launched_lst;
    lst.total_harvested = lst
        .total_harvested
        .checked_add(total_collected_now)
        .ok_or(ToroError::MathOverflow)?;
    lst.total_burned = lst
        .total_burned
        .checked_add(total_burned_now)
        .ok_or(ToroError::MathOverflow)?;
    lst.total_liq_routed = lst
        .total_liq_routed
        .checked_add(wf.add_liq_amount)
        .ok_or(ToroError::MathOverflow)?;
    lst.total_torosol_burned = lst
        .total_torosol_burned
        .checked_add(torosol_burned)
        .ok_or(ToroError::MathOverflow)?;
    lst.total_creator_fees = lst
        .total_creator_fees
        .checked_add(wf.creator_share)
        .ok_or(ToroError::MathOverflow)?;
    lst.total_crank_tips = lst
        .total_crank_tips
        .checked_add(wf.crank_tip)
        .ok_or(ToroError::MathOverflow)?;
    lst.last_harvest_ts = clock.unix_timestamp;
    if opt_managed_pair.is_some() {
        lst.has_managed_pair = 1;
    }

    let ev = LstCrankHarvested {
        mint: lst_mint_key,
        cranker: *ctx.accounts.cranker.address(),
        harvested: total_collected_now,
        burned_lst: total_burned_now,
        add_liq_lst: wf.add_liq_amount,
        protocol_fee_lst: wf.protocol_fee,
        torosol_burned,
        creator_share: wf.creator_share,
        crank_tip: wf.crank_tip,
        nav_after_x64_lo: nav_pod.lo,
        nav_after_x64_hi: nav_pod.hi,
    };
    cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// =============================================================================
// Instruction 3: `burn_to_torosol_sink` (Reusable SOL -> DepositSol -> Burn toroSOL)
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct BurnToToroSolSink {
    #[account(mut)]
    pub funder: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<ProtocolConfig>,
    /// CHECK: Sink PDA `[TOROSOL_SINK_VAULT_SEED]`.
    #[account(mut, seeds = [TOROSOL_SINK_VAULT_SEED], bump = config.sink_bump)]
    pub sink_pda: UncheckedAccount,
    /// CHECK: PDA-owned `toroSOL` ATA.
    #[account(mut)]
    pub sink_torosol_ata: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool program.
    pub torosol_stake_pool_program: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool.
    #[account(mut)]
    pub torosol_stake_pool: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` withdraw authority PDA.
    pub torosol_withdraw_authority: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` reserve stake.
    #[account(mut)]
    pub torosol_reserve_stake: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` manager fee ATA.
    #[account(mut)]
    pub torosol_manager_fee_ata: UncheckedAccount,
    /// CHECK: Referrer `toroSOL` ATA (or `sink_torosol_ata`).
    #[account(mut)]
    pub torosol_referrer_ata: UncheckedAccount,
    /// CHECK: Canonical `TOROSOL_MINT`.
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    pub system_program: Program<System>,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

pub fn handle_burn_to_torosol_sink(
    ctx: &mut Context<BurnToToroSolSink>,
    lamports: u64,
    min_torosol_burned: u64,
) -> Result<()> {
    let _ = burn_sol_to_torosol_sink_inner(
        &mut ctx.accounts.config,
        ctx.accounts.funder.account(),
        &[],
        ctx.accounts.sink_pda.account(),
        ctx.accounts.sink_torosol_ata.account(),
        ctx.accounts.torosol_stake_pool_program.account(),
        ctx.accounts.torosol_stake_pool.account(),
        ctx.accounts.torosol_withdraw_authority.account(),
        ctx.accounts.torosol_reserve_stake.account(),
        ctx.accounts.torosol_manager_fee_ata.account(),
        ctx.accounts.torosol_referrer_ata.account(),
        ctx.accounts.torosol_mint.account(),
        ctx.accounts.system_program.account(),
        ctx.accounts.token_2022_program.account(),
        lamports,
        min_torosol_burned,
        SINK_SOURCE_DIRECT,
        Some((
            ctx.accounts.event_authority.account(),
            ctx.bumps.event_authority,
        )),
    )?;
    Ok(())
}

// =============================================================================
// Instruction 4: `burn_torosol_sink` (Reusable Direct toroSOL -> Burn)
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct BurnToroSolSink {
    pub authority: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<ProtocolConfig>,
    /// CHECK: Verified `toroSOL` Token-2022 account owned by `authority`.
    #[account(mut)]
    pub source_torosol_ata: UncheckedAccount,
    /// CHECK: Verified canonical `TOROSOL_MINT`.
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

pub fn handle_burn_torosol_sink(ctx: &mut Context<BurnToroSolSink>, amount: u64) -> Result<()> {
    require!(
        lp_addr_eq(
            ctx.accounts.token_2022_program.address(),
            &TOKEN_2022_PROGRAM_ID
        ),
        ToroError::InvalidTokenProgram
    );
    let _ = burn_torosol_sink_inner(
        &mut ctx.accounts.config,
        ctx.accounts.source_torosol_ata.account(),
        ctx.accounts.torosol_mint.account(),
        ctx.accounts.authority.account(),
        &[],
        amount,
        SINK_SOURCE_DIRECT,
        Some((
            ctx.accounts.event_authority.account(),
            ctx.bumps.event_authority,
        )),
    )?;
    Ok(())
}

// =============================================================================
// Instruction 5: `crank_lst_fee_lever` (Permissionless AutoTwap / Hybrid T22 Fee Crank)
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct CrankLstFeeLever {
    pub cranker: Signer,
    #[account(
        mut,
        seeds = [LAUNCHED_LST_SEED, launched_lst.mint.as_ref()],
        bump = launched_lst.bump,
    )]
    pub launched_lst: Account<LaunchedLst>,
    /// CHECK: Verified against `launched_lst.mint`.
    #[account(mut)]
    pub lst_mint: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.stake_pool`.
    pub lst_stake_pool: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool (for on-chain relative floor NAV!).
    pub torosol_stake_pool: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

/// Non-inlined 32-byte address equality (keeps SBF `.text` compact).
#[inline(never)]
fn lp_addr_eq(a: &Address, b: &Address) -> bool {
    a.as_ref() == b.as_ref()
}

/// Verifies `pool_view` matches `mp_view.whirlpool` for `expected_mp_key` + `lst_mint_key` (v2.3 #1144).
#[inline(never)]
fn verify_pinned_lst_whirlpool(
    pool_view: &AccountView,
    mp_view: &AccountView,
    expected_mp_key: &Address,
    lst_mint_key: &Address,
) -> Result<()> {
    if !lp_addr_eq(mp_view.address(), expected_mp_key) || !mp_view.owned_by(&crate::ID) {
        return Err(ToroError::InvalidPool.into());
    }
    let d = mp_view.try_borrow()?;
    if d.len() != 8 + core::mem::size_of::<crate::liq_manager::ManagedPair>()
        || &d[..8] != crate::liq_manager::ManagedPair::DISCRIMINATOR
    {
        return Err(ToroError::InvalidPool.into());
    }
    let am_off = 8 + core::mem::offset_of!(crate::liq_manager::ManagedPair, asset_mint);
    let wp_off = 8 + core::mem::offset_of!(crate::liq_manager::ManagedPair, whirlpool);
    if &d[am_off..am_off + 32] != lst_mint_key.as_ref()
        || &d[wp_off..wp_off + 32] != pool_view.address().as_ref()
    {
        return Err(ToroError::InvalidPool.into());
    }
    Ok(())
}

/// Minimum active Orca Whirlpool liquidity required to act as an on-chain fee-lever spot oracle (v2.3 #1144).
const MIN_ORACLE_WHIRLPOOL_LIQUIDITY: u128 = 1_000_000;

/// Derives on-chain `quote_per_base` spot price (`Q64`) strictly from a pinned, verified
/// Orca Whirlpool account pairing `(base_mint, quote_mint)` with `liquidity >= MIN_ORACLE_WHIRLPOOL_LIQUIDITY`.
#[inline(never)]
fn derive_verified_whirlpool_price_x64(
    pool_view: &AccountView,
    base_mint: &Address,
    quote_mint: &Address,
) -> Result<u128> {
    let wp = cpi::orca_parse_whirlpool(pool_view)?;
    if wp.liquidity < MIN_ORACLE_WHIRLPOOL_LIQUIDITY || wp.sqrt_price == 0 {
        return Err(ToroError::InsufficientLiquidity.into());
    }
    let price_b_per_a = wp.spot_price_b_per_a_x64();
    require!(price_b_per_a > 0, ToroError::InvalidPool);

    if lp_addr_eq(&wp.token_mint_a, base_mint)
        && lp_addr_eq(&wp.token_mint_b, quote_mint)
    {
        Ok(price_b_per_a)
    } else if lp_addr_eq(&wp.token_mint_a, quote_mint)
        && lp_addr_eq(&wp.token_mint_b, base_mint)
    {
        // Invert Q64: `floor(2^128 / price_b_per_a)` without u128 overflow via two 2^32 shifts.
        let mut rem = Q64;
        let mut den = price_b_per_a;
        let hi = rem / den;
        rem %= den;
        let step = |r: &mut u128, d: &mut u128| -> u128 {
            if *r == 0 || *d == 0 {
                return 0;
            }
            if r.leading_zeros() < 32 {
                let sh = 32 - r.leading_zeros();
                *r >>= sh;
                *d = (*d >> sh).max(1);
            }
            let num = *r << 32;
            let q = num / *d;
            *r = num % *d;
            q
        };
        let mid_q = step(&mut rem, &mut den);
        let lo_q = step(&mut rem, &mut den);
        let frac = (mid_q << 32).saturating_add(lo_q);
        Ok(hi.saturating_mul(Q64).saturating_add(frac).max(1))
    } else {
        Err(ToroError::InvalidPool.into())
    }
}

pub fn handle_crank_lst_fee_lever(ctx: &mut Context<CrankLstFeeLever>) -> Result<()> {
    let lst_mint_key = ctx.accounts.launched_lst.mint;
    let lst_sp_key = ctx.accounts.launched_lst.stake_pool;
    let lst_sp_prog_key = ctx.accounts.launched_lst.stake_pool_program;
    let lst_bump = ctx.accounts.launched_lst.bump;
    require!(
        lp_addr_eq(ctx.accounts.lst_mint.address(), &lst_mint_key)
            && lp_addr_eq(ctx.accounts.lst_stake_pool.address(), &lst_sp_key)
            && lp_addr_eq(
                ctx.accounts.torosol_stake_pool.address(),
                &toro_common::TOROSOL_STAKE_POOL
            )
            && lp_addr_eq(
                ctx.accounts.token_2022_program.address(),
                &TOKEN_2022_PROGRAM_ID
            ),
        ToroError::InvalidStakePool
    );

    let (lst_sp, _, _) =
        cpi::parse_stake_pool(ctx.accounts.lst_stake_pool.account(), Some(&lst_sp_prog_key))?;
    let (toro_sp, _, _) = cpi::parse_stake_pool(
        ctx.accounts.torosol_stake_pool.account(),
        Some(&toro_common::TOROSOL_STAKE_POOL_PROGRAM),
    )?;
    let floor_price_x64 = calc_relative_price_x64(
        lst_sp.total_lamports,
        lst_sp.pool_token_supply,
        toro_sp.total_lamports,
        toro_sp.pool_token_supply,
    )
    .unwrap_or(Q64);

    // Parse optional trailing accounts cleanly with v2.3 pinned-pool verification (#1144/#1153):
    // - `[]` -> NAV floor spot, T22 lever only
    // - `[stake_pool_program, stake_pool(mut)]` -> NAV floor spot + StakePool SetFee CPIs
    // - `[whirlpool, managed_pair]` -> pinned `ManagedPair.whirlpool` spot, T22 lever only
    // - `[whirlpool, managed_pair, stake_pool_program, stake_pool(mut)]` or
    //   `[whirlpool, stake_pool_program, stake_pool(mut), managed_pair]` -> pinned spot + SetFee CPIs
    // Any Whirlpool supplied WITHOUT its verified `ManagedPair` PDA fails closed (`InvalidPool`)!
    let expected_mp_key = ctx.accounts.launched_lst.managed_pair_pda;
    let (opt_whirlpool, opt_managed_pair, opt_sp_cpi) = {
        let rem = ctx.remaining_accounts();
        if rem.len() >= 2 && lp_addr_eq(rem[0].address(), &lst_sp_prog_key) {
            (None, None, Some((&rem[0], &rem[1])))
        } else if rem.len() >= 4 && lp_addr_eq(rem[1].address(), &expected_mp_key) {
            (Some(&rem[0]), Some(&rem[1]), Some((&rem[2], &rem[3])))
        } else if rem.len() >= 4 && lp_addr_eq(rem[3].address(), &expected_mp_key) {
            (Some(&rem[0]), Some(&rem[3]), Some((&rem[1], &rem[2])))
        } else if rem.len() >= 2 && lp_addr_eq(rem[1].address(), &expected_mp_key) {
            (Some(&rem[0]), Some(&rem[1]), None)
        } else if !rem.is_empty() {
            return Err(ToroError::InvalidPool.into());
        } else {
            (None, None, None)
        }
    };

    // Derive spot & volume STRICTLY from pinned on-chain state (v2.3 #1144/#1153):
    let spot_to_use = if let Some(pool_view) = opt_whirlpool {
        let mp_view = opt_managed_pair.ok_or(ToroError::InvalidPool)?;
        verify_pinned_lst_whirlpool(pool_view, mp_view, &expected_mp_key, &lst_mint_key)?;
        derive_verified_whirlpool_price_x64(pool_view, &lst_mint_key, &TOROSOL_MINT)?
    } else {
        floor_price_x64
    };

    let clock = Clock::get()?;
    let (onchain_withheld_vol, has_fee_auth, t22_activation_pending) = {
        let d = ctx.accounts.lst_mint.account().try_borrow()?;
        let (_, fc) =
            inspect_t22_mint_extensions(&d).map_err(|_| ToroError::InvalidExtension)?;
        let withheld = fc.map(|c| c.withheld_amount).unwrap_or(0);
        let auth_ok = matches!(
            fc.and_then(|c| c.transfer_fee_config_authority),
            Some(ref a) if lp_addr_eq(a, ctx.accounts.launched_lst.account().address())
        );
        // v2.3 (#1130/#1143 S-LST3): Lock out T22 SetTransferFee while `clock.epoch < newer_epoch`
        // so upstream Token-2022 cannot overwrite `newer_epoch = clock.epoch + 2` (Zeno starvation)!
        let pending = fc.map(|c| clock.epoch < c.newer_epoch).unwrap_or(false);
        (withheld, auth_ok, pending)
    };

    let old_bps = ctx.accounts.launched_lst.transfer_fee_lever.current_bps;
    let snap = record_twap_observation(
        &mut ctx.accounts.launched_lst.twap_ring,
        spot_to_use,
        floor_price_x64,
        onchain_withheld_vol,
        clock.unix_timestamp,
        clock.slot,
    )?;
    // Apply 10bp deadband on upstream 2-epoch-delayed T22 `SetTransferFee` (#999) + Zeno lockout
    // (`clock.epoch >= fc.newer_epoch`, #1130/#1143) so pending fee changes ALWAYS activate!
    let outcome = if t22_activation_pending {
        toro_common::FeeCrankOutcome {
            observed: snap.observed,
            fee_changed: false,
            new_bps: old_bps,
            twap_price_x64: snap.twap_price_x64,
            twap_vol_bps: snap.twap_vol_bps,
            window_fee_volume: snap.window_fee_volume,
        }
    } else {
        ctx.accounts
            .launched_lst
            .transfer_fee_lever
            .apply_twap_snapshot_with_deadband(&snap, T22_SET_FEE_DEADBAND_BPS)
            .map_err(map_lever_err)?
    };

    let bump_arr = [lst_bump];
    let lst_seeds: &[&[u8]] = &[LAUNCHED_LST_SEED, lst_mint_key.as_ref(), &bump_arr];

    if outcome.fee_changed {
        ctx.accounts.launched_lst.transfer_fee_bps = outcome.new_bps;
        // Apply Token-2022 SetTransferFee if LaunchedLst PDA holds transfer_fee_config_authority!
        if has_fee_auth {
            cpi::set_transfer_fee(
                ctx.accounts.lst_mint.account(),
                ctx.accounts.launched_lst.account(),
                outcome.new_bps,
                u64::MAX,
                lst_seeds,
            )?;
        }
    }

    let ev = FeeLeverCranked {
        scope: lst_mint_key,
        lever_kind: 0,
        old_bps,
        new_bps: outcome.new_bps,
        twap_vol_bps: outcome.twap_vol_bps,
        observed: outcome.observed as u8,
        slot: clock.slot,
    };
    cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;

    // #999 / #1010: Realtime StakePool `SolDeposit`/`StakeDeposit`/`SolReferral`/`StakeReferral`
    // + 2-epoch `FutureEpoch::Two`-aware `<= 1.5x` clamped `SolWithdrawal`/`StakeWithdrawal`!
    let launched_lst_key = *ctx.accounts.launched_lst.account().address();
    let is_pda_manager = lp_addr_eq(&lst_sp.manager, &launched_lst_key);
    let cur_sol_dep = core::cmp::min(lst_sp.sol_deposit_fee.approx_bps(), 10_000) as u16;
    let cur_stake_dep = core::cmp::min(lst_sp.stake_deposit_fee.approx_bps(), 10_000) as u16;
    let cur_sol_wd = core::cmp::min(lst_sp.sol_withdrawal_fee.approx_bps(), 10_000) as u16;
    let cur_stake_wd = core::cmp::min(lst_sp.stake_withdrawal_fee.approx_bps(), 10_000) as u16;

    let mut tracked_sol_dep = cur_sol_dep;
    let mut tracked_sol_wd = cur_sol_wd;

    if let Some((sp_prog_view, sp_mut_view)) = opt_sp_cpi {
        require!(
            lp_addr_eq(sp_prog_view.address(), &lst_sp_prog_key)
                && sp_prog_view.executable(),
            ToroError::InvalidStakePoolProgram
        );
        require!(
            lp_addr_eq(sp_mut_view.address(), &lst_sp_key)
                && sp_mut_view.is_writable(),
            ToroError::InvalidStakePool
        );

        let preset = parse_preset(ctx.accounts.launched_lst.aggro_preset)?;
        let mode = ctx
            .accounts
            .launched_lst
            .transfer_fee_lever
            .mode_enum()
            .map_err(map_lever_err)?;
        let target_vol_bps = ctx.accounts.launched_lst.transfer_fee_lever.target_vol_bps;
        let flash_detonate_bps = ctx
            .accounts
            .launched_lst
            .transfer_fee_lever
            .flash_detonate_bps;

        if is_pda_manager && snap.observed && mode != FeeLeverMode::CreatorSet {
            let (sp_min, sp_max, _sp_init, sp_max_step) = preset.stake_pool_mint_burn_params();
            // Deadzone-down deposit friction when spot sits under floor NAV; surge-up on vol above floor!
            let deadzone_down_deposit = spot_to_use < floor_price_x64;

            // 1. Realtime SAME-SLOT `SolDeposit` (tag 4) & `StakeDeposit` (tag 5)
            let next_sol_dep = step_realtime_fee_bps(
                cur_sol_dep,
                sp_min,
                sp_max,
                sp_max_step,
                target_vol_bps,
                flash_detonate_bps,
                snap.twap_vol_bps,
                deadzone_down_deposit,
            );
            if next_sol_dep != cur_sol_dep {
                cpi::set_stake_pool_fee_bps(
                    &lst_sp_prog_key,
                    sp_mut_view,
                    ctx.accounts.launched_lst.account(),
                    FEE_TYPE_SOL_DEPOSIT,
                    next_sol_dep,
                    lst_seeds,
                )?;
                let dep_ev = FeeLeverCranked {
                    scope: lst_mint_key,
                    lever_kind: 4,
                    old_bps: cur_sol_dep,
                    new_bps: next_sol_dep,
                    twap_vol_bps: snap.twap_vol_bps,
                    observed: 1,
                    slot: clock.slot,
                };
                cpi::emit_both(
                    ctx.accounts.event_authority.account(),
                    ctx.bumps.event_authority,
                    &dep_ev,
                )?;
            }
            tracked_sol_dep = next_sol_dep;

            let next_stake_dep = step_realtime_fee_bps(
                cur_stake_dep,
                sp_min,
                sp_max,
                sp_max_step,
                target_vol_bps,
                flash_detonate_bps,
                snap.twap_vol_bps,
                deadzone_down_deposit,
            );
            if next_stake_dep != cur_stake_dep {
                cpi::set_stake_pool_fee_bps(
                    &lst_sp_prog_key,
                    sp_mut_view,
                    ctx.accounts.launched_lst.account(),
                    FEE_TYPE_STAKE_DEPOSIT,
                    next_stake_dep,
                    lst_seeds,
                )?;
            }

            // 2. Realtime SAME-SLOT `SolReferral` (tag 0) & `StakeReferral` (tag 1):
            //    sync to creator's capped harvest share (0% once creator is renounced!).
            let target_ref_pct: u8 = if lp_addr_eq(
                &ctx.accounts.launched_lst.creator,
                &Address::default(),
            ) || ctx.accounts.launched_lst.creator_harvest_bps == 0
            {
                0
            } else {
                core::cmp::min(ctx.accounts.launched_lst.creator_harvest_bps / 100, 20) as u8
            };
            if lst_sp.sol_referral_fee != target_ref_pct {
                cpi::set_stake_pool_referral_fee(
                    &lst_sp_prog_key,
                    sp_mut_view,
                    ctx.accounts.launched_lst.account(),
                    FEE_TYPE_SOL_REFERRAL,
                    target_ref_pct,
                    lst_seeds,
                )?;
            }
            if lst_sp.stake_referral_fee != target_ref_pct {
                cpi::set_stake_pool_referral_fee(
                    &lst_sp_prog_key,
                    sp_mut_view,
                    ctx.accounts.launched_lst.account(),
                    FEE_TYPE_STAKE_REFERRAL,
                    target_ref_pct,
                    lst_seeds,
                )?;
            }

            // 3. Epoch-bounded (`FutureEpoch::Two`, `<= 15 bp` off zero / `<= 1.5x` cap)
            //    `SolWithdrawal` (tag 6) & `StakeWithdrawal` (tag 3) — independently clamped!
            let compute_next_wd = |cur_fee: StakePoolFee,
                                   cur_bps: u16,
                                   staged: Option<StakePoolFee>|
             -> (u16, bool) {
                if cur_fee.numerator > 0 && cur_bps == 0 {
                    return (0, false);
                }
                let desired = step_realtime_fee_bps(
                    cur_bps,
                    sp_min,
                    sp_max,
                    sp_max_step,
                    target_vol_bps,
                    flash_detonate_bps,
                    snap.twap_vol_bps,
                    false,
                );
                let clamped = clamp_stake_pool_withdrawal_fee_bps(cur_bps, desired);
                let staged_bps =
                    staged.map(|f| core::cmp::min(f.approx_bps(), 10_000) as u16);
                let should_push = match staged_bps {
                    Some(sb) => sb != clamped,
                    None => clamped != cur_bps,
                };
                (clamped, should_push)
            };

            let (next_sol_wd, push_sol_wd) = compute_next_wd(
                lst_sp.sol_withdrawal_fee,
                cur_sol_wd,
                lst_sp.next_sol_withdrawal_fee,
            );
            if push_sol_wd {
                cpi::set_stake_pool_fee_bps(
                    &lst_sp_prog_key,
                    sp_mut_view,
                    ctx.accounts.launched_lst.account(),
                    FEE_TYPE_SOL_WITHDRAWAL,
                    next_sol_wd,
                    lst_seeds,
                )?;
                let wd_ev = FeeLeverCranked {
                    scope: lst_mint_key,
                    lever_kind: 5,
                    old_bps: cur_sol_wd,
                    new_bps: next_sol_wd,
                    twap_vol_bps: snap.twap_vol_bps,
                    observed: 1,
                    slot: clock.slot,
                };
                cpi::emit_both(
                    ctx.accounts.event_authority.account(),
                    ctx.bumps.event_authority,
                    &wd_ev,
                )?;
            }
            tracked_sol_wd = next_sol_wd;

            let (next_stake_wd, push_stake_wd) = compute_next_wd(
                lst_sp.stake_withdrawal_fee,
                cur_stake_wd,
                lst_sp.next_stake_withdrawal_fee,
            );
            if push_stake_wd {
                cpi::set_stake_pool_fee_bps(
                    &lst_sp_prog_key,
                    sp_mut_view,
                    ctx.accounts.launched_lst.account(),
                    FEE_TYPE_STAKE_WITHDRAWAL,
                    next_stake_wd,
                    lst_seeds,
                )?;
            }
        }
    }

    ctx.accounts.launched_lst.pool_fee_flags = POOL_FEE_FLAG_INITIALIZED
        | if is_pda_manager {
            POOL_FEE_FLAG_PDA_MANAGER
        } else {
            0
        };
    ctx.accounts.launched_lst.sol_deposit_fee_bps = tracked_sol_dep;
    ctx.accounts.launched_lst.sol_withdrawal_fee_bps = tracked_sol_wd;
    Ok(())
}

// =============================================================================
// Instruction 6: `creator_set_lst_fee` (Bounded CreatorSet / Hybrid Override)
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct CreatorSetLstFee {
    pub creator: Signer,
    #[account(
        mut,
        seeds = [LAUNCHED_LST_SEED, launched_lst.mint.as_ref()],
        bump = launched_lst.bump,
    )]
    pub launched_lst: Account<LaunchedLst>,
    /// CHECK: Verified against `launched_lst.mint`.
    #[account(mut)]
    pub lst_mint: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

pub fn handle_creator_set_lst_fee(
    ctx: &mut Context<CreatorSetLstFee>,
    new_fee_bps: u16,
) -> Result<()> {
    let lst_mint_key = ctx.accounts.launched_lst.mint;
    let lst_bump = ctx.accounts.launched_lst.bump;
    require!(
        lp_addr_eq(ctx.accounts.lst_mint.address(), &lst_mint_key)
            && lp_addr_eq(
                ctx.accounts.token_2022_program.address(),
                &TOKEN_2022_PROGRAM_ID
            ),
        ToroError::InvalidMint
    );
    let old_bps = ctx.accounts.launched_lst.transfer_fee_lever.current_bps;
    let signer_bytes = ctx.accounts.creator.address().to_bytes();
    let updated = ctx
        .accounts
        .launched_lst
        .transfer_fee_lever
        .creator_set_bps(&signer_bytes, new_fee_bps)
        .map_err(map_lever_err)?;
    ctx.accounts.launched_lst.transfer_fee_bps = updated;

    // Push live to Token-2022 mint if LaunchedLst PDA holds transfer_fee_config_authority.
    let has_fee_auth = {
        let d = ctx.accounts.lst_mint.account().try_borrow()?;
        let (_, fc) = inspect_t22_mint_extensions(&d).map_err(|_| ToroError::InvalidExtension)?;
        matches!(
            fc.and_then(|c| c.transfer_fee_config_authority),
            Some(ref a) if lp_addr_eq(a, ctx.accounts.launched_lst.account().address())
        )
    };
    if has_fee_auth {
        let bump = [lst_bump];
        let seeds: &[&[u8]] = &[LAUNCHED_LST_SEED, lst_mint_key.as_ref(), &bump];
        cpi::set_transfer_fee(
            ctx.accounts.lst_mint.account(),
            ctx.accounts.launched_lst.account(),
            updated,
            u64::MAX,
            seeds,
        )?;
    }

    let clock = Clock::get()?;
    let ev = FeeLeverCranked {
        scope: lst_mint_key,
        lever_kind: 0,
        old_bps,
        new_bps: updated,
        twap_vol_bps: 0,
        observed: 0,
        slot: clock.slot,
    };
    cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// =============================================================================
// Instruction 7: `renounce_lst_creator` (Irreversible!)
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct RenounceLstCreator {
    pub creator: Signer,
    #[account(
        mut,
        seeds = [LAUNCHED_LST_SEED, launched_lst.mint.as_ref()],
        bump = launched_lst.bump,
    )]
    pub launched_lst: Account<LaunchedLst>,
}

pub fn handle_renounce_lst_creator(
    ctx: &mut Context<RenounceLstCreator>,
    zero_creator_harvest: u8,
) -> Result<()> {
    let prev = ctx.accounts.launched_lst.creator;
    let signer_key = *ctx.accounts.creator.address();
    require!(
        !lp_addr_eq(&prev, &Address::default())
            && lp_addr_eq(&prev, &signer_key),
        ToroError::FeeLeverLocked
    );
    let signer_bytes = signer_key.to_bytes();
    if !ctx.accounts.launched_lst.transfer_fee_lever.is_renounced() {
        ctx.accounts
            .launched_lst
            .transfer_fee_lever
            .renounce_creator(&signer_bytes)
            .map_err(map_lever_err)?;
    }
    ctx.accounts.launched_lst.creator = Address::default();
    if zero_creator_harvest != 0 {
        ctx.accounts.launched_lst.creator_harvest_bps = 0;
    }

    let ev = CreatorRenounced {
        scope: ctx.accounts.launched_lst.mint,
        previous_creator: prev,
        zeroed_harvest_share: zero_creator_harvest,
    };
    cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// =============================================================================
// Instruction 8: `init_actor_ref_counter` (PR #1508 Per-Actor Tracker PDA)
// =============================================================================

#[derive(Accounts)]
#[instruction(_scope: Address)]
pub struct InitActorRefCounter {
    #[account(mut)]
    pub payer: Signer,
    /// CHECK: Actor wallet or token account address tracked by PR #1508.
    pub actor: UncheckedAccount,
    #[account(
        init,
        payer = payer,
        seeds = [ACTOR_REF_SEED, _scope.as_ref(), actor.address().as_ref()],
        bump,
    )]
    pub actor_ref: Account<ActorRefCounter>,
    pub system_program: Program<System>,
}

pub fn handle_init_actor_ref_counter(
    ctx: &mut Context<InitActorRefCounter>,
    scope: Address,
) -> Result<()> {
    ctx.accounts.actor_ref.scope = scope;
    ctx.accounts.actor_ref.actor = *ctx.accounts.actor.address();
    ctx.accounts.actor_ref.state = toro_common::ActorRefState::default();
    ctx.accounts.actor_ref.bump = ctx.bumps.actor_ref;
    ctx.accounts.actor_ref._pad = [0u8; 7];
    Ok(())
}

// =============================================================================
// Instruction 9: `deposit_sol_with_referral` (Native Creator Referral + PR #1508!)
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct DepositSolWithReferral {
    #[account(mut)]
    pub depositor: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<ProtocolConfig>,
    #[account(
        mut,
        seeds = [LAUNCHED_LST_SEED, launched_lst.mint.as_ref()],
        bump = launched_lst.bump,
    )]
    pub launched_lst: Account<LaunchedLst>,
    #[account(
        mut,
        seeds = [ACTOR_REF_SEED, launched_lst.mint.as_ref(), depositor.address().as_ref()],
        bump = actor_ref.bump,
    )]
    pub actor_ref: Account<ActorRefCounter>,
    /// CHECK: Verified against `launched_lst.stake_pool_program`.
    pub lst_stake_pool_program: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.stake_pool`.
    #[account(mut)]
    pub lst_stake_pool: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.withdraw_authority`.
    pub lst_withdraw_authority: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.reserve_stake`.
    #[account(mut)]
    pub lst_reserve_stake: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.manager_fee_account`.
    #[account(mut)]
    pub lst_manager_fee_ata: UncheckedAccount,
    /// CHECK: Referrer LST ATA (UI/UX defaults to `LaunchedLst.creator`'s ATA per #709!).
    #[account(mut)]
    pub referrer_lst_ata: UncheckedAccount,
    /// CHECK: Depositor's destination LST ATA.
    #[account(mut)]
    pub depositor_lst_ata: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.mint`.
    #[account(mut)]
    pub lst_mint: UncheckedAccount,
    /// CHECK: Sink PDA `[TOROSOL_SINK_VAULT_SEED]` (only used if PR #1508 repetition fee > 0!).
    #[account(mut, seeds = [TOROSOL_SINK_VAULT_SEED], bump = config.sink_bump)]
    pub sink_pda: UncheckedAccount,
    /// CHECK: Sink PDA's `toroSOL` ATA.
    #[account(mut)]
    pub sink_torosol_ata: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool program.
    pub torosol_stake_pool_program: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool.
    #[account(mut)]
    pub torosol_stake_pool: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` withdraw authority PDA.
    pub torosol_withdraw_authority: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` reserve stake.
    #[account(mut)]
    pub torosol_reserve_stake: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` manager fee ATA.
    #[account(mut)]
    pub torosol_manager_fee_ata: UncheckedAccount,
    /// CHECK: Canonical `TOROSOL_MINT`.
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    pub system_program: Program<System>,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

pub fn handle_deposit_sol_with_referral(
    ctx: &mut Context<DepositSolWithReferral>,
    lamports: u64,
    min_lst_out: u64,
) -> Result<()> {
    require!(lamports > 0, ToroError::ZeroAmount);
    let lst_mint_key = ctx.accounts.launched_lst.mint;
    let lst_sp_prog_key = ctx.accounts.launched_lst.stake_pool_program;
    require!(
        lp_addr_eq(ctx.accounts.lst_mint.address(), &lst_mint_key)
            && lp_addr_eq(ctx.accounts.lst_stake_pool_program.address(), &lst_sp_prog_key)
            && lp_addr_eq(
                ctx.accounts.lst_stake_pool.address(),
                &ctx.accounts.launched_lst.stake_pool
            )
            && lp_addr_eq(
                ctx.accounts.lst_withdraw_authority.address(),
                &ctx.accounts.launched_lst.withdraw_authority
            )
            && lp_addr_eq(
                ctx.accounts.lst_reserve_stake.address(),
                &ctx.accounts.launched_lst.reserve_stake
            )
            && lp_addr_eq(
                ctx.accounts.lst_manager_fee_ata.address(),
                &ctx.accounts.launched_lst.manager_fee_account
            )
            && lp_addr_eq(
                ctx.accounts.token_2022_program.address(),
                &TOKEN_2022_PROGRAM_ID
            ),
        ToroError::InvalidStakePool
    );

    // 1. Evaluate PR #1508 SlotReferenceFee repetition ratchet (humans on 1st/2nd trade = 0 bps!).
    let clock = Clock::get()?;
    let quote = apply_single_actor_reference(
        &mut ctx.accounts.launched_lst.slot_ref_config,
        &mut ctx.accounts.actor_ref.state,
        lamports,
        clock.slot,
    )?;

    let deposit_lamports = lamports
        .checked_sub(quote.fee_amount)
        .ok_or(ToroError::MathOverflow)?;
    require!(deposit_lamports > 0, ToroError::ZeroOutput);

    // Route any assessed PR #1508 bot-spam repetition fee straight into `burnt-toroSOL` sink!
    if quote.fee_amount > 0 {
        let _ = burn_sol_to_torosol_sink_inner(
            &mut ctx.accounts.config,
            ctx.accounts.depositor.account(),
            &[],
            ctx.accounts.sink_pda.account(),
            ctx.accounts.sink_torosol_ata.account(),
            ctx.accounts.torosol_stake_pool_program.account(),
            ctx.accounts.torosol_stake_pool.account(),
            ctx.accounts.torosol_withdraw_authority.account(),
            ctx.accounts.torosol_reserve_stake.account(),
            ctx.accounts.torosol_manager_fee_ata.account(),
            ctx.accounts.sink_torosol_ata.account(),
            ctx.accounts.torosol_mint.account(),
            ctx.accounts.system_program.account(),
            ctx.accounts.token_2022_program.account(),
            quote.fee_amount,
            0,
            SINK_SOURCE_SLOT_REF_FEE,
            Some((
                ctx.accounts.event_authority.account(),
                ctx.bumps.event_authority,
            )),
        )?;
        let srf_ev = SlotRefFeeAssessed {
            scope: lst_mint_key,
            actor: *ctx.accounts.depositor.address(),
            pre_fee_amount: lamports,
            effective_bps: quote.effective_bps,
            fee_amount: quote.fee_amount,
            own_slot_ordinal: quote.own_slot_ordinal,
            window_m: quote.window_m,
            slot: clock.slot,
        };
        cpi::emit_both(
            ctx.accounts.event_authority.account(),
            ctx.bumps.event_authority,
            &srf_ev,
        )?;
    }

    // 2. Measure exact post-CPI destination balance delta (100% safe for T22 mints!).
    let dest_before = cpi::verify_token_account_of(
        ctx.accounts.depositor_lst_ata.account(),
        &lst_mint_key,
        &TOKEN_2022_PROGRAM_ID,
    )?
    .amount;
    let _ = cpi::verify_token_account_of(
        ctx.accounts.referrer_lst_ata.account(),
        &lst_mint_key,
        &TOKEN_2022_PROGRAM_ID,
    )?;

    cpi::deposit_sol_with_slippage(
        &lst_sp_prog_key,
        ctx.accounts.lst_stake_pool.account(),
        ctx.accounts.lst_withdraw_authority.account(),
        ctx.accounts.lst_reserve_stake.account(),
        ctx.accounts.depositor.account(),
        ctx.accounts.depositor_lst_ata.account(),
        ctx.accounts.lst_manager_fee_ata.account(),
        ctx.accounts.referrer_lst_ata.account(),
        ctx.accounts.lst_mint.account(),
        ctx.accounts.system_program.account(),
        ctx.accounts.token_2022_program.account(),
        deposit_lamports,
        min_lst_out,
        &[],
    )?;

    let dest_after = cpi::read_token_balance(ctx.accounts.depositor_lst_ata.account())?;
    let received = dest_after
        .checked_sub(dest_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(received > 0, ToroError::ZeroOutput);
    require!(received >= min_lst_out, ToroError::SlippageExceeded);

    Ok(())
}

// =============================================================================
// Instruction 47: `crank_epoch_stake_pool` (Once-Per-Epoch Permissionless Crank #730)
// =============================================================================

#[derive(Accounts)]
pub struct CrankEpochStakePool {
    pub cranker: Signer,
    #[account(
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<ProtocolConfig>,
    #[account(
        mut,
        seeds = [LAUNCHED_LST_SEED, launched_lst.mint.as_ref()],
        bump = launched_lst.bump,
    )]
    pub launched_lst: Account<LaunchedLst>,
    /// CHECK: Verified against `launched_lst.stake_pool_program`.
    pub lst_stake_pool_program: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.stake_pool`.
    #[account(mut)]
    pub lst_stake_pool: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.withdraw_authority`.
    pub lst_withdraw_authority: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.validator_list`.
    #[account(mut)]
    pub lst_validator_list: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.reserve_stake`.
    pub lst_reserve_stake: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.manager_fee_account`.
    #[account(mut)]
    pub lst_manager_fee_ata: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.mint`.
    #[account(mut)]
    pub lst_mint: UncheckedAccount,
    /// CHECK: Verified 0-custody PDA fee ATA owned by `launched_lst`.
    #[account(mut)]
    pub lst_fee_ata: UncheckedAccount,
    /// CHECK: Cranker's LST ATA for micro-bounty (paid ONLY from fee surplus, NEVER principal!).
    #[account(mut)]
    pub cranker_lst_ata: UncheckedAccount,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

pub fn handle_crank_epoch_stake_pool(ctx: &mut Context<CrankEpochStakePool>) -> Result<()> {
    let lst_mint_key = ctx.accounts.launched_lst.mint;
    let lst_sp_prog_key = ctx.accounts.launched_lst.stake_pool_program;
    let lst_bump = ctx.accounts.launched_lst.bump;
    let lst_decimals = ctx.accounts.launched_lst.decimals;
    require!(
        lp_addr_eq(ctx.accounts.lst_mint.address(), &lst_mint_key)
            && lp_addr_eq(ctx.accounts.lst_stake_pool_program.address(), &lst_sp_prog_key)
            && lp_addr_eq(
                ctx.accounts.lst_stake_pool.address(),
                &ctx.accounts.launched_lst.stake_pool
            )
            && lp_addr_eq(
                ctx.accounts.lst_withdraw_authority.address(),
                &ctx.accounts.launched_lst.withdraw_authority
            )
            && lp_addr_eq(
                ctx.accounts.lst_validator_list.address(),
                &ctx.accounts.launched_lst.validator_list
            )
            && lp_addr_eq(
                ctx.accounts.lst_reserve_stake.address(),
                &ctx.accounts.launched_lst.reserve_stake
            )
            && lp_addr_eq(
                ctx.accounts.lst_manager_fee_ata.address(),
                &ctx.accounts.launched_lst.manager_fee_account
            )
            && lp_addr_eq(
                ctx.accounts.token_2022_program.address(),
                &TOKEN_2022_PROGRAM_ID
            ),
        ToroError::InvalidStakePool
    );
    require!(
        !lp_addr_eq(
            ctx.accounts.lst_fee_ata.address(),
            ctx.accounts.cranker_lst_ata.address()
        ),
        ToroError::DuplicateAccount
    );

    let clock = Clock::get()?;
    let (sp_before, _, _) =
        cpi::parse_stake_pool(ctx.accounts.lst_stake_pool.account(), Some(&lst_sp_prog_key))?;
    let (mint_supply, _) = cpi::read_mint_supply_and_decimals(ctx.accounts.lst_mint.account())?;

    // Require genuine work: either new epoch OR post-burn supply drift to resync!
    let needs_epoch_crank = sp_before.last_update_epoch < clock.epoch;
    let needs_supply_sync = sp_before.pool_token_supply > mint_supply;
    require!(
        needs_epoch_crank || needs_supply_sync,
        ToroError::EpochAlreadyUpdated
    );

    cpi::update_stake_pool_balance(
        &lst_sp_prog_key,
        ctx.accounts.lst_stake_pool.account(),
        ctx.accounts.lst_withdraw_authority.account(),
        ctx.accounts.lst_validator_list.account(),
        ctx.accounts.lst_reserve_stake.account(),
        ctx.accounts.lst_manager_fee_ata.account(),
        ctx.accounts.lst_mint.account(),
        ctx.accounts.token_2022_program.account(),
    )?;

    // Pay micro-bounty ONCE per epoch strictly from lst_fee_ata fee surplus (NEVER principal!).
    if needs_epoch_crank && ctx.accounts.launched_lst.last_epoch_cranked < clock.epoch {
        let fee_bal = cpi::verify_pda_token_account(
            ctx.accounts.lst_fee_ata.account(),
            &lst_mint_key,
            ctx.accounts.launched_lst.account().address(),
            &TOKEN_2022_PROGRAM_ID,
        )?;
        let tip = toro_common::bps_mul_floor(fee_bal, ctx.accounts.config.crank_tip_bps)
            .map_err(|_| ToroError::MathOverflow)?;
        if tip > 0 && fee_bal >= ctx.accounts.launched_lst.min_harvest_threshold {
            let _ = cpi::verify_token_account_of(
                ctx.accounts.cranker_lst_ata.account(),
                &lst_mint_key,
                &TOKEN_2022_PROGRAM_ID,
            )?;
            let bump = [lst_bump];
            let seeds: &[&[u8]] = &[LAUNCHED_LST_SEED, lst_mint_key.as_ref(), &bump];
            cpi::token_transfer_checked(
                &TOKEN_2022_PROGRAM_ID,
                ctx.accounts.lst_fee_ata.account(),
                ctx.accounts.lst_mint.account(),
                ctx.accounts.cranker_lst_ata.account(),
                ctx.accounts.launched_lst.account(),
                tip,
                lst_decimals,
                seeds,
            )?;
            ctx.accounts.launched_lst.total_crank_tips = ctx
                .accounts
                .launched_lst
                .total_crank_tips
                .checked_add(tip)
                .ok_or(ToroError::MathOverflow)?;
        }
        ctx.accounts.launched_lst.last_epoch_cranked = clock.epoch;
    }

    Ok(())
}

// =============================================================================
// Instructions 48..=50: Protocol-Level `FeeLever` Crank, Creator Set & Renounce
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct CrankProtocolFeeLever {
    pub cranker: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<ProtocolConfig>,
    /// CHECK: Canonical `toroSOL` StakePool for live on-chain floor price.
    pub torosol_stake_pool: UncheckedAccount,
}

pub fn handle_crank_protocol_fee_lever(ctx: &mut Context<CrankProtocolFeeLever>) -> Result<()> {
    require!(
        lp_addr_eq(
            ctx.accounts.torosol_stake_pool.address(),
            &ctx.accounts.config.torosol_stake_pool
        ),
        ToroError::InvalidStakePool
    );
    let (sp, _, _) = cpi::parse_stake_pool(
        ctx.accounts.torosol_stake_pool.account(),
        Some(&ctx.accounts.config.torosol_stake_pool_program),
    )?;
    let floor_x64 = calc_nav_x64(sp.total_lamports, sp.pool_token_supply).unwrap_or(Q64);

    // Derive spot strictly from pinned canonical Flagship `WSOL / TOROSOL` Orca Whirlpool
    // (`TOROSOL_FLAGSHIP_WHIRLPOOL`, if passed in remaining_accounts[0]), or live StakePool NAV (v2.3 #1144)!
    let spot_to_use = {
        let rem = ctx.remaining_accounts();
        if let Some(pool_view) = rem.first() {
            if !lp_addr_eq(pool_view.address(), &toro_common::TOROSOL_FLAGSHIP_WHIRLPOOL) {
                return Err(ToroError::InvalidPool.into());
            }
            derive_verified_whirlpool_price_x64(pool_view, &TOROSOL_MINT, &WSOL_MINT)?
        } else {
            floor_x64
        }
    };
    let onchain_burn_vol = ctx.accounts.config.total_torosol_burned;

    let clock = Clock::get()?;
    let old_proto = ctx.accounts.config.protocol_fee_lever.current_bps;
    let snap = record_twap_observation(
        &mut ctx.accounts.config.twap_ring,
        spot_to_use,
        floor_x64,
        onchain_burn_vol,
        clock.unix_timestamp,
        clock.slot,
    )?;
    let proto_out = ctx
        .accounts
        .config
        .protocol_fee_lever
        .apply_twap_snapshot(&snap)
        .map_err(map_lever_err)?;
    let router_out = ctx
        .accounts
        .config
        .router_fee_lever
        .apply_twap_snapshot(&snap)
        .map_err(map_lever_err)?;

    ctx.accounts.config.protocol_fee_bps = proto_out.new_bps;
    ctx.accounts.config.router_fee_bps = router_out.new_bps;

    let ev = FeeLeverCranked {
        scope: ctx.accounts.config.torosol_mint,
        lever_kind: 1,
        old_bps: old_proto,
        new_bps: proto_out.new_bps,
        twap_vol_bps: proto_out.twap_vol_bps,
        observed: proto_out.observed as u8,
        slot: clock.slot,
    };
    cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

#[event_cpi]
#[derive(Accounts)]
pub struct CreatorSetProtocolFee {
    pub authority: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<ProtocolConfig>,
}

pub fn handle_creator_set_protocol_fee(
    ctx: &mut Context<CreatorSetProtocolFee>,
    new_protocol_fee_bps: u16,
    new_router_fee_bps: u16,
) -> Result<()> {
    let signer_bytes = ctx.accounts.authority.address().to_bytes();
    let old_bps = ctx.accounts.config.protocol_fee_bps;
    let p = ctx
        .accounts
        .config
        .protocol_fee_lever
        .creator_set_bps(&signer_bytes, new_protocol_fee_bps)
        .map_err(map_lever_err)?;
    let r = ctx
        .accounts
        .config
        .router_fee_lever
        .creator_set_bps(&signer_bytes, new_router_fee_bps)
        .map_err(map_lever_err)?;
    ctx.accounts.config.protocol_fee_bps = p;
    ctx.accounts.config.router_fee_bps = r;

    let clock = Clock::get()?;
    let ev = FeeLeverCranked {
        scope: ctx.accounts.config.torosol_mint,
        lever_kind: 1,
        old_bps,
        new_bps: p,
        twap_vol_bps: 0,
        observed: 0,
        slot: clock.slot,
    };
    cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

#[event_cpi]
#[derive(Accounts)]
pub struct RenounceProtocolAuthority {
    pub authority: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<ProtocolConfig>,
}

pub fn handle_renounce_protocol_authority(
    ctx: &mut Context<RenounceProtocolAuthority>,
) -> Result<()> {
    let prev = ctx.accounts.config.authority;
    let signer = *ctx.accounts.authority.address();
    require!(
        !lp_addr_eq(&prev, &Address::default())
            && lp_addr_eq(&prev, &signer),
        ToroError::FeeLeverLocked
    );
    let signer_bytes = signer.to_bytes();
    if !ctx.accounts.config.protocol_fee_lever.is_renounced() {
        ctx.accounts
            .config
            .protocol_fee_lever
            .renounce_creator(&signer_bytes)
            .map_err(map_lever_err)?;
    }
    if !ctx.accounts.config.router_fee_lever.is_renounced() {
        ctx.accounts
            .config
            .router_fee_lever
            .renounce_creator(&signer_bytes)
            .map_err(map_lever_err)?;
    }
    ctx.accounts.config.authority = Address::default();

    let ev = CreatorRenounced {
        scope: ctx.accounts.config.torosol_mint,
        previous_creator: prev,
        zeroed_harvest_share: 0,
    };
    cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}

// =============================================================================
// Instruction 51: `execute_transfer_hook_adapter` (Optional Jupiter Ultra / OKX Hook #720)
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct ExecuteTransferHookAdapter {
    #[account(
        mut,
        seeds = [LAUNCHED_LST_SEED, launched_lst.mint.as_ref()],
        bump = launched_lst.bump,
    )]
    pub launched_lst: Account<LaunchedLst>,
    #[account(
        mut,
        seeds = [ACTOR_REF_SEED, launched_lst.mint.as_ref(), source_actor.address().as_ref()],
        bump = source_ref.bump,
    )]
    pub source_ref: Account<ActorRefCounter>,
    #[account(
        mut,
        seeds = [ACTOR_REF_SEED, launched_lst.mint.as_ref(), dest_actor.address().as_ref()],
        bump = dest_ref.bump,
    )]
    pub dest_ref: Account<ActorRefCounter>,
    /// CHECK: Real Token-2022 source token account; MUST have `TransferHookAccount.transferring == 1` (#765 #4)!
    pub source_token_account: UncheckedAccount,
    /// CHECK: Source actor matching `source_token_account.owner`.
    pub source_actor: UncheckedAccount,
    /// CHECK: Destination actor tracked by PR #1508.
    pub dest_actor: UncheckedAccount,
}

/// Optional PR #1508 + `FeeLever` live-observation adapter for mints carrying a
/// `TokenBadge` routed via Jupiter Ultra / OKX DEX Router (Board #720).
/// Authenticates strictly via Token-2022 `TransferHookAccount.transferring == 1` (#765 #4)
/// so nobody can grief a victim's `ActorRefCounter` outside a real in-flight T22 transfer!
pub fn handle_execute_transfer_hook_adapter(
    ctx: &mut Context<ExecuteTransferHookAdapter>,
    amount: u64,
) -> Result<()> {
    require!(
        ctx.accounts.launched_lst.transfer_hook_enabled != 0,
        ToroError::InvalidExtension
    );
    require!(
        !lp_addr_eq(
            ctx.accounts.source_ref.account().address(),
            ctx.accounts.dest_ref.account().address()
        ),
        ToroError::DuplicateAccount
    );
    // Authenticate genuine in-flight Token-2022 transfer hook execution (#765 #4)!
    let src_tok = cpi::verify_token_account_of(
        ctx.accounts.source_token_account.account(),
        &ctx.accounts.launched_lst.mint,
        &TOKEN_2022_PROGRAM_ID,
    )?;
    require!(
        lp_addr_eq(&src_tok.owner, ctx.accounts.source_actor.address()),
        ToroError::Unauthorized
    );
    {
        let d = ctx.accounts.source_token_account.account().try_borrow()?;
        require!(is_t22_account_transferring(&d), ToroError::Unauthorized);
    }
    let clock = Clock::get()?;
    let quote = apply_reference(
        &mut ctx.accounts.launched_lst.slot_ref_config,
        &mut ctx.accounts.source_ref.state,
        &mut ctx.accounts.dest_ref.state,
        amount,
        clock.slot,
    )?;

    if quote.fee_amount > 0 {
        let ev = SlotRefFeeAssessed {
            scope: ctx.accounts.launched_lst.mint,
            actor: *ctx.accounts.source_actor.address(),
            pre_fee_amount: amount,
            effective_bps: quote.effective_bps,
            fee_amount: quote.fee_amount,
            own_slot_ordinal: quote.own_slot_ordinal,
            window_m: quote.window_m,
            slot: clock.slot,
        };
        cpi::emit_both(
            ctx.accounts.event_authority.account(),
            ctx.bumps.event_authority,
            &ev,
        )?;
    }
    Ok(())
}

// =============================================================================
// Instruction 55: `withdraw_sol_with_ratchet` (PR #1508 Ratchet on LST Burn/Withdraw #999)
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct WithdrawSolWithRatchet {
    #[account(mut)]
    pub withdrawer: Signer,
    #[account(
        mut,
        seeds = [PROTOCOL_CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<ProtocolConfig>,
    #[account(
        mut,
        seeds = [LAUNCHED_LST_SEED, launched_lst.mint.as_ref()],
        bump = launched_lst.bump,
    )]
    pub launched_lst: Account<LaunchedLst>,
    #[account(
        mut,
        seeds = [ACTOR_REF_SEED, launched_lst.mint.as_ref(), withdrawer.address().as_ref()],
        bump = actor_ref.bump,
    )]
    pub actor_ref: Account<ActorRefCounter>,
    /// CHECK: Verified against `launched_lst.stake_pool_program`.
    pub lst_stake_pool_program: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.stake_pool`.
    #[account(mut)]
    pub lst_stake_pool: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.withdraw_authority`.
    pub lst_withdraw_authority: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.reserve_stake`.
    #[account(mut)]
    pub lst_reserve_stake: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.manager_fee_account`.
    #[account(mut)]
    pub lst_manager_fee_ata: UncheckedAccount,
    /// CHECK: Withdrawer's source LST ATA (verified owner == `withdrawer`).
    #[account(mut)]
    pub withdrawer_lst_ata: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.mint`.
    #[account(mut)]
    pub lst_mint: UncheckedAccount,
    /// CHECK: Sink PDA `[TOROSOL_SINK_VAULT_SEED]` (receives ratchet fee SOL -> burns `toroSOL`).
    #[account(mut, seeds = [TOROSOL_SINK_VAULT_SEED], bump = config.sink_bump)]
    pub sink_pda: UncheckedAccount,
    /// CHECK: Sink PDA's `toroSOL` ATA.
    #[account(mut)]
    pub sink_torosol_ata: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool program.
    pub torosol_stake_pool_program: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` StakePool.
    #[account(mut)]
    pub torosol_stake_pool: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` withdraw authority PDA.
    pub torosol_withdraw_authority: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` reserve stake.
    #[account(mut)]
    pub torosol_reserve_stake: UncheckedAccount,
    /// CHECK: Canonical `toroSOL` manager fee ATA.
    #[account(mut)]
    pub torosol_manager_fee_ata: UncheckedAccount,
    /// CHECK: Canonical `TOROSOL_MINT`.
    #[account(mut)]
    pub torosol_mint: UncheckedAccount,
    /// CHECK: Clock sysvar.
    pub clock: UncheckedAccount,
    /// CHECK: StakeHistory sysvar.
    pub stake_history: UncheckedAccount,
    /// CHECK: Stake program.
    pub stake_program: UncheckedAccount,
    pub system_program: Program<System>,
    /// CHECK: Verified `TOKEN_2022_PROGRAM_ID`.
    pub token_2022_program: UncheckedAccount,
}

/// Redeems `lst_amount` of a launched LST to SOL while enforcing the PR #1508
/// `SlotReferenceFee` quadratic repetition ratchet (`#999`):
/// - Humans on their 1st/2nd tx pay `0 bp` ratchet fee (pure StakePool `WithdrawSolWithSlippage`).
/// - Repeat same-slot / rapid-window bots pay `floor * n^2` ratchet fee redeemed straight into
///   the permanent `burnt-toroSOL` sink!
pub fn handle_withdraw_sol_with_ratchet(
    ctx: &mut Context<WithdrawSolWithRatchet>,
    lst_amount: u64,
    min_sol_out: u64,
) -> Result<()> {
    require!(lst_amount > 0, ToroError::ZeroAmount);
    let lst_mint_key = ctx.accounts.launched_lst.mint;
    let lst_sp_prog_key = ctx.accounts.launched_lst.stake_pool_program;
    require!(
        lp_addr_eq(ctx.accounts.lst_mint.address(), &lst_mint_key)
            && lp_addr_eq(
                ctx.accounts.lst_stake_pool_program.address(),
                &lst_sp_prog_key
            )
            && ctx.accounts.lst_stake_pool_program.account().executable()
            && lp_addr_eq(
                ctx.accounts.lst_stake_pool.address(),
                &ctx.accounts.launched_lst.stake_pool
            )
            && lp_addr_eq(
                ctx.accounts.lst_withdraw_authority.address(),
                &ctx.accounts.launched_lst.withdraw_authority
            )
            && lp_addr_eq(
                ctx.accounts.lst_reserve_stake.address(),
                &ctx.accounts.launched_lst.reserve_stake
            )
            && lp_addr_eq(
                ctx.accounts.lst_manager_fee_ata.address(),
                &ctx.accounts.launched_lst.manager_fee_account
            )
            && lp_addr_eq(
                ctx.accounts.token_2022_program.address(),
                &TOKEN_2022_PROGRAM_ID
            ),
        ToroError::InvalidStakePool
    );
    require!(
        !lp_addr_eq(
            ctx.accounts.withdrawer_lst_ata.address(),
            ctx.accounts.lst_manager_fee_ata.address()
        ),
        ToroError::DuplicateAccount
    );
    let src_tok = cpi::verify_token_account_of(
        ctx.accounts.withdrawer_lst_ata.account(),
        &lst_mint_key,
        &TOKEN_2022_PROGRAM_ID,
    )?;
    require!(
        lp_addr_eq(&src_tok.owner, ctx.accounts.withdrawer.address()),
        ToroError::Unauthorized
    );

    // 1. Evaluate PR #1508 SlotReferenceFee repetition ratchet (humans on 1st/2nd trade = 0 bps!).
    let clock = Clock::get()?;
    let quote = apply_single_actor_reference(
        &mut ctx.accounts.launched_lst.slot_ref_config,
        &mut ctx.accounts.actor_ref.state,
        lst_amount,
        clock.slot,
    )?;

    let net_lst = lst_amount
        .checked_sub(quote.fee_amount)
        .ok_or(ToroError::MathOverflow)?;
    require!(net_lst > 0, ToroError::ZeroOutput);

    // 2. Route assessed PR #1508 bot-spam repetition slice -> WithdrawSol -> burnt-toroSOL sink!
    if quote.fee_amount > 0 {
        let sink_sol_before = ctx.accounts.sink_pda.account().lamports();
        cpi::withdraw_sol(
            &lst_sp_prog_key,
            ctx.accounts.lst_stake_pool.account(),
            ctx.accounts.lst_withdraw_authority.account(),
            ctx.accounts.withdrawer.account(),
            ctx.accounts.withdrawer_lst_ata.account(),
            ctx.accounts.lst_reserve_stake.account(),
            ctx.accounts.sink_pda.account(),
            ctx.accounts.lst_manager_fee_ata.account(),
            ctx.accounts.lst_mint.account(),
            ctx.accounts.clock.account(),
            ctx.accounts.stake_history.account(),
            ctx.accounts.stake_program.account(),
            ctx.accounts.token_2022_program.account(),
            quote.fee_amount,
            &[],
        )?;
        let sink_sol_after = ctx.accounts.sink_pda.account().lamports();
        let sol_received = sink_sol_after
            .checked_sub(sink_sol_before)
            .ok_or(ToroError::MathOverflow)?;
        require!(sol_received > 0, ToroError::ZeroOutput);

        let sink_bump = [ctx.accounts.config.sink_bump];
        let sink_seeds: &[&[u8]] = &[TOROSOL_SINK_VAULT_SEED, &sink_bump];
        let burned = burn_sol_to_torosol_sink_inner(
            &mut ctx.accounts.config,
            ctx.accounts.sink_pda.account(),
            sink_seeds,
            ctx.accounts.sink_pda.account(),
            ctx.accounts.sink_torosol_ata.account(),
            ctx.accounts.torosol_stake_pool_program.account(),
            ctx.accounts.torosol_stake_pool.account(),
            ctx.accounts.torosol_withdraw_authority.account(),
            ctx.accounts.torosol_reserve_stake.account(),
            ctx.accounts.torosol_manager_fee_ata.account(),
            ctx.accounts.sink_torosol_ata.account(),
            ctx.accounts.torosol_mint.account(),
            ctx.accounts.system_program.account(),
            ctx.accounts.token_2022_program.account(),
            sol_received,
            0,
            SINK_SOURCE_SLOT_REF_FEE,
            Some((
                ctx.accounts.event_authority.account(),
                ctx.bumps.event_authority,
            )),
        )?;
        ctx.accounts.launched_lst.total_torosol_burned = ctx
            .accounts
            .launched_lst
            .total_torosol_burned
            .checked_add(burned)
            .ok_or(ToroError::MathOverflow)?;

        let srf_ev = SlotRefFeeAssessed {
            scope: lst_mint_key,
            actor: *ctx.accounts.withdrawer.address(),
            pre_fee_amount: lst_amount,
            effective_bps: quote.effective_bps,
            fee_amount: quote.fee_amount,
            own_slot_ordinal: quote.own_slot_ordinal,
            window_m: quote.window_m,
            slot: clock.slot,
        };
        cpi::emit_both(
            ctx.accounts.event_authority.account(),
            ctx.bumps.event_authority,
            &srf_ev,
        )?;
    }

    // 3. Redeem net LST via `WithdrawSolWithSlippage` directly to `withdrawer`.
    let sol_before = ctx.accounts.withdrawer.account().lamports();
    cpi::withdraw_sol_with_slippage(
        &lst_sp_prog_key,
        ctx.accounts.lst_stake_pool.account(),
        ctx.accounts.lst_withdraw_authority.account(),
        ctx.accounts.withdrawer.account(),
        ctx.accounts.withdrawer_lst_ata.account(),
        ctx.accounts.lst_reserve_stake.account(),
        ctx.accounts.withdrawer.account(),
        ctx.accounts.lst_manager_fee_ata.account(),
        ctx.accounts.lst_mint.account(),
        ctx.accounts.clock.account(),
        ctx.accounts.stake_history.account(),
        ctx.accounts.stake_program.account(),
        ctx.accounts.token_2022_program.account(),
        net_lst,
        min_sol_out,
        &[],
    )?;
    let sol_after = ctx.accounts.withdrawer.account().lamports();
    let received_sol = sol_after
        .checked_sub(sol_before)
        .ok_or(ToroError::MathOverflow)?;
    require!(received_sol > 0, ToroError::ZeroOutput);
    require!(received_sol >= min_sol_out, ToroError::SlippageExceeded);

    Ok(())
}

// =============================================================================
// Instruction 56: `accept_stake_pool_manager` (PDA Co-Signer for SetManager #1003)
// =============================================================================

#[event_cpi]
#[derive(Accounts)]
pub struct AcceptStakePoolManager {
    pub current_manager: Signer,
    #[account(
        mut,
        seeds = [LAUNCHED_LST_SEED, launched_lst.mint.as_ref()],
        bump = launched_lst.bump,
    )]
    pub launched_lst: Account<LaunchedLst>,
    /// CHECK: Verified against `launched_lst.stake_pool_program`.
    pub lst_stake_pool_program: UncheckedAccount,
    /// CHECK: Verified against `launched_lst.stake_pool`.
    #[account(mut)]
    pub lst_stake_pool: UncheckedAccount,
    /// CHECK: Verified 0-custody PDA Token-2022 ATA owned by `launched_lst` for `launched_lst.mint`.
    pub new_manager_fee_ata: UncheckedAccount,
}

/// Co-signs upstream SPL StakePool `SetManager` (tag `11`) with BOTH `current_manager (signer)`
/// and `LaunchedLst` PDA (`new_manager` signer) so existing pools (`stacc`, `toroLST-ARpP`) and
/// new `/create` launches transfer `manager` + `manager_fee_account` strictly into 0-custody PDA
/// control (`#1003` / `#1010`).
pub fn handle_accept_stake_pool_manager(
    ctx: &mut Context<AcceptStakePoolManager>,
) -> Result<()> {
    let lst_mint_key = ctx.accounts.launched_lst.mint;
    let lst_sp_prog_key = ctx.accounts.launched_lst.stake_pool_program;
    let lst_sp_key = ctx.accounts.launched_lst.stake_pool;
    let lst_bump = ctx.accounts.launched_lst.bump;
    let launched_lst_key = *ctx.accounts.launched_lst.account().address();

    require!(
        lp_addr_eq(
            ctx.accounts.lst_stake_pool_program.address(),
            &lst_sp_prog_key
        ) && ctx.accounts.lst_stake_pool_program.account().executable()
            && lp_addr_eq(ctx.accounts.lst_stake_pool.address(), &lst_sp_key),
        ToroError::InvalidStakePool
    );

    let (parsed_sp, _, _) =
        cpi::parse_stake_pool(ctx.accounts.lst_stake_pool.account(), Some(&lst_sp_prog_key))?;
    require!(
        lp_addr_eq(&parsed_sp.pool_mint, &lst_mint_key),
        ToroError::InvalidMint
    );
    require!(
        lp_addr_eq(&parsed_sp.manager, ctx.accounts.current_manager.address()),
        ToroError::Unauthorized
    );

    // Strictly enforce 0-custody PDA-owned Token-2022 fee account (no delegate, no close_authority!).
    let _ = cpi::verify_pda_token_account(
        ctx.accounts.new_manager_fee_ata.account(),
        &lst_mint_key,
        &launched_lst_key,
        &TOKEN_2022_PROGRAM_ID,
    )?;

    let bump_slice = [lst_bump];
    let lst_seeds: &[&[u8]] = &[LAUNCHED_LST_SEED, lst_mint_key.as_ref(), &bump_slice];
    cpi::set_stake_pool_manager(
        &lst_sp_prog_key,
        ctx.accounts.lst_stake_pool.account(),
        ctx.accounts.current_manager.account(),
        ctx.accounts.launched_lst.account(),
        ctx.accounts.new_manager_fee_ata.account(),
        lst_seeds,
    )?;

    // Post-CPI verification: confirm StakePool accepted PDA as manager & PDA ATA as manager_fee_account!
    let (sp_after, _, _) =
        cpi::parse_stake_pool(ctx.accounts.lst_stake_pool.account(), Some(&lst_sp_prog_key))?;
    let new_mgr_fee_key = *ctx.accounts.new_manager_fee_ata.address();
    require!(
        lp_addr_eq(&sp_after.manager, &launched_lst_key)
            && lp_addr_eq(&sp_after.manager_fee_account, &new_mgr_fee_key),
        ToroError::InvalidStakePool
    );

    let old_dep = ctx.accounts.launched_lst.sol_deposit_fee_bps;
    let new_dep = core::cmp::min(sp_after.sol_deposit_fee.approx_bps(), 10_000) as u16;
    let new_wd = core::cmp::min(sp_after.sol_withdrawal_fee.approx_bps(), 10_000) as u16;
    let lst = &mut ctx.accounts.launched_lst;
    lst.manager_fee_account = new_mgr_fee_key;
    lst.pool_fee_flags = POOL_FEE_FLAG_INITIALIZED | POOL_FEE_FLAG_PDA_MANAGER;
    lst.sol_deposit_fee_bps = new_dep;
    lst.sol_withdrawal_fee_bps = new_wd;

    let clock = Clock::get()?;
    let ev = FeeLeverCranked {
        scope: lst_mint_key,
        lever_kind: 6,
        old_bps: old_dep,
        new_bps: new_dep,
        twap_vol_bps: 0,
        observed: 1,
        slot: clock.slot,
    };
    cpi::emit_both(
        ctx.accounts.event_authority.account(),
        ctx.bumps.event_authority,
        &ev,
    )?;
    Ok(())
}
