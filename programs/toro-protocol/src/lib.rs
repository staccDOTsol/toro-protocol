//! `toro-protocol` — Single Composable Anchor v2 (Pinocchio) Program.
//!
//! Unifies:
//! - `launchpad` (`0..=9`, `50..=56`): StakePool Token-2022 transfer-fee LST launcher + realtime Pool fees + `burnt-toroSOL` sink (`@launchpad-dev`)
//! - `wrap` (`10..=19`): Any-SPL / Any-T22 PR #694 `escrow / wrapped_supply` wrapper (`@wrap-dev`)
//! - `liq_manager` (`20..=31`): 0-custody mandatory `Asset / toroSOL` `60/40` burn-vs-add-liq, `manage_liq`, `handle_graph` & Width fee collection (`@liq-manager-dev`)
//! - `router` (`33..=47`): Permissionless PR #4 `wSOL <-> LST`, `LST_A <-> LST_B`, composed wrap/toroSOL routing (`@router-dev`)
//! - `fee_levers`: Unified `FeeLever` + reusable 16-slot `TwapRingBuffer` + 3-tier `AggroPreset` (`@launchpad-dev`)
//! - `slot_ref_fee`: Native PR #1508 `SlotReferenceFee` quadratic repetition ratchet (`@launchpad-dev`)

#![cfg_attr(not(feature = "idl-build"), no_std)]

use anchor_lang::prelude::*;

pub mod cpi;
pub mod fee_levers;
pub mod launchpad;
pub mod liq_manager;
pub mod router;
pub mod slot_ref_fee;
pub mod state;
pub mod wrap;

#[allow(ambiguous_glob_reexports)]
pub use launchpad::*;
#[allow(ambiguous_glob_reexports)]
pub use liq_manager::*;
#[allow(ambiguous_glob_reexports)]
pub use router::*;
#[allow(ambiguous_glob_reexports)]
pub use wrap::*;

declare_id!("toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG");

#[program]
pub mod toro_protocol {
    use super::*;

    // =========================================================================
    // Launchpad & `burnt-toroSOL` Sink (`0..=9`, `50..=54`) — `@launchpad-dev`
    // =========================================================================

    #[discrim = 0]
    pub fn init_protocol_config(
        ctx: &mut Context<InitProtocolConfig>,
        protocol_fee_bps: u16,
        crank_tip_bps: u16,
        launch_fee_lamports: u64,
        router_fee_bps: u16,
    ) -> Result<()> {
        launchpad::handle_init_protocol_config(
            ctx,
            protocol_fee_bps,
            crank_tip_bps,
            launch_fee_lamports,
            router_fee_bps,
        )
    }

    #[discrim = 1]
    #[allow(clippy::too_many_arguments)]
    pub fn register_or_launch_lst(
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
        launchpad::handle_register_or_launch_lst(
            ctx,
            aggro_preset,
            fee_mode,
            creator_harvest_bps,
            burn_share_bps,
            min_harvest_threshold,
            min_crank_cooldown_secs,
            pay_in_torosol,
            torosol_launch_fee_amount,
            min_torosol_burned,
            allow_transfer_hook,
        )
    }

    #[discrim = 2]
    pub fn crank_harvest_and_burn(
        ctx: &mut Context<LaunchpadCrankHarvestAndBurn>,
        min_torosol_burned: u64,
    ) -> Result<()> {
        launchpad::handle_crank_harvest_and_burn(ctx, min_torosol_burned)
    }

    #[discrim = 3]
    pub fn burn_to_torosol_sink(
        ctx: &mut Context<BurnToToroSolSink>,
        lamports: u64,
        min_torosol_burned: u64,
    ) -> Result<()> {
        launchpad::handle_burn_to_torosol_sink(ctx, lamports, min_torosol_burned)
    }

    #[discrim = 4]
    pub fn burn_torosol_sink(ctx: &mut Context<BurnToroSolSink>, amount: u64) -> Result<()> {
        launchpad::handle_burn_torosol_sink(ctx, amount)
    }

    #[discrim = 5]
    pub fn crank_lst_fee_lever(ctx: &mut Context<CrankLstFeeLever>) -> Result<()> {
        launchpad::handle_crank_lst_fee_lever(ctx)
    }

    #[discrim = 6]
    pub fn creator_set_lst_fee(
        ctx: &mut Context<CreatorSetLstFee>,
        new_fee_bps: u16,
    ) -> Result<()> {
        launchpad::handle_creator_set_lst_fee(ctx, new_fee_bps)
    }

    #[discrim = 7]
    pub fn renounce_lst_creator(
        ctx: &mut Context<RenounceLstCreator>,
        zero_creator_harvest: u8,
    ) -> Result<()> {
        launchpad::handle_renounce_lst_creator(ctx, zero_creator_harvest)
    }

    #[discrim = 8]
    pub fn init_actor_ref_counter(
        ctx: &mut Context<InitActorRefCounter>,
        scope: Address,
    ) -> Result<()> {
        launchpad::handle_init_actor_ref_counter(ctx, scope)
    }

    #[discrim = 9]
    pub fn deposit_sol_with_referral(
        ctx: &mut Context<DepositSolWithReferral>,
        lamports: u64,
        min_lst_out: u64,
    ) -> Result<()> {
        launchpad::handle_deposit_sol_with_referral(ctx, lamports, min_lst_out)
    }

    // =========================================================================
    // Any-SPL / Any-T22 PR #694 Appreciating Wrapper (`10..=19`) — `@wrap-dev`
    // =========================================================================

    #[discrim = 10]
    pub fn create_wrapped_mint(
        ctx: &mut Context<CreateWrappedMint>,
        vault_id: u64,
        params: CreateWrappedMintParams,
    ) -> Result<()> {
        wrap::handle_create_wrapped_mint(ctx, vault_id, params)
    }

    #[discrim = 11]
    pub fn wrap(
        ctx: &mut Context<WrapTokens>,
        amount: u64,
        min_wrapped_out: u64,
    ) -> Result<()> {
        wrap::handle_wrap(ctx, amount, min_wrapped_out)
    }

    #[discrim = 12]
    pub fn unwrap(
        ctx: &mut Context<UnwrapTokens>,
        amount: u64,
        min_unwrapped_out: u64,
    ) -> Result<()> {
        wrap::handle_unwrap(ctx, amount, min_unwrapped_out)
    }

    #[discrim = 13]
    pub fn wrap_crank_harvest_and_burn(ctx: &mut Context<CrankHarvestAndBurn>) -> Result<()> {
        wrap::handle_crank_harvest_and_burn(ctx)
    }

    #[discrim = 14]
    pub fn flush_wsol_protocol_fees(
        ctx: &mut Context<FlushWsolProtocolFees>,
        min_torosol_burned: u64,
    ) -> Result<()> {
        wrap::handle_flush_wsol_protocol_fees(ctx, min_torosol_burned)
    }

    #[discrim = 15]
    pub fn buy_protocol_fees_with_torosol(
        ctx: &mut Context<BuyProtocolFeesWithToroSol>,
        max_torosol_in: u64,
        min_tokens_out: u64,
    ) -> Result<()> {
        wrap::handle_buy_protocol_fees_with_torosol(ctx, max_torosol_in, min_tokens_out)
    }

    #[discrim = 16]
    pub fn crank_wrap_fee_levers(ctx: &mut Context<CrankWrapFeeLevers>) -> Result<()> {
        wrap::handle_crank_wrap_fee_levers(ctx)
    }

    #[discrim = 17]
    pub fn creator_set_wrap_fee_levers(
        ctx: &mut Context<CreatorSetWrapFeeLevers>,
        params: CreatorSetWrapLeversParams,
    ) -> Result<()> {
        wrap::handle_creator_set_wrap_fee_levers(ctx, params)
    }

    #[discrim = 18]
    pub fn renounce_wrap_creator(
        ctx: &mut Context<RenounceWrapCreator>,
        zero_creator_harvest: u8,
    ) -> Result<()> {
        wrap::handle_renounce_wrap_creator(ctx, zero_creator_harvest)
    }

    #[discrim = 19]
    pub fn init_wrap_actor_ref(ctx: &mut Context<InitWrapActorRef>) -> Result<()> {
        wrap::handle_init_wrap_actor_ref(ctx)
    }

    // =========================================================================
    // 0-Custody `Asset/toroSOL` 60/40 & `manage_liq` (`20..=29`) — `@liq-manager-dev`
    // =========================================================================

    #[discrim = 20]
    pub fn bootstrap_mandatory_torosol_pool(
        ctx: &mut Context<BootstrapMandatoryToroSolPool>,
        args: BootstrapPairArgs,
    ) -> Result<()> {
        liq_manager::handle_bootstrap_mandatory_torosol_pool(ctx, args)
    }

    #[discrim = 21]
    pub fn crank_60_40(
        ctx: &mut Context<Crank6040>,
        harvest_withheld_mint: bool,
        collect_lp_fees: bool,
        withheld_source_count: u8,
        hook_a_len: u8,
        hook_b_len: u8,
    ) -> Result<()> {
        liq_manager::handle_crank_60_40(
            ctx,
            harvest_withheld_mint,
            collect_lp_fees,
            withheld_source_count,
            hook_a_len,
            hook_b_len,
        )
    }

    #[discrim = 22]
    pub fn rebalance_range(
        ctx: &mut Context<RebalanceRange>,
        hook_a_len: u8,
        hook_b_len: u8,
    ) -> Result<()> {
        liq_manager::handle_rebalance_range(ctx, hook_a_len, hook_b_len)
    }

    #[discrim = 23]
    pub fn recenter_to_floor(
        ctx: &mut Context<RecenterToFloor>,
        hook_a_len: u8,
        hook_b_len: u8,
    ) -> Result<()> {
        liq_manager::handle_recenter_to_floor(ctx, hook_a_len, hook_b_len)
    }

    #[discrim = 24]
    pub fn crank_adaptive_fee(ctx: &mut Context<CrankAdaptiveFee>) -> Result<()> {
        liq_manager::handle_crank_adaptive_fee(ctx)
    }

    #[discrim = 25]
    pub fn creator_tune_pair_levers(
        ctx: &mut Context<CreatorTunePairLevers>,
        args: CreatorTuneLeversArgs,
    ) -> Result<()> {
        liq_manager::handle_creator_tune_pair_levers(ctx, args)
    }

    #[discrim = 26]
    pub fn renounce_pair_creator(ctx: &mut Context<RenouncePairCreator>) -> Result<()> {
        liq_manager::handle_renounce_pair_creator(ctx)
    }

    #[discrim = 27]
    pub fn swap_managed_pair(
        ctx: &mut Context<SwapManagedPair>,
        amount_in: u64,
        min_amount_out: u64,
        sqrt_price_limit: u128,
        a_to_b: bool,
        hook_a_len: u8,
        hook_b_len: u8,
    ) -> Result<()> {
        liq_manager::handle_swap_managed_pair(
            ctx,
            amount_in,
            min_amount_out,
            sqrt_price_limit,
            a_to_b,
            hook_a_len,
            hook_b_len,
        )
    }

    #[discrim = 28]
    pub fn flush_protocol_sink(
        ctx: &mut Context<FlushProtocolSink>,
        min_torosol_burned: u64,
        sqrt_price_limit: u128,
        hook_a_len: u8,
        hook_b_len: u8,
    ) -> Result<()> {
        liq_manager::handle_flush_protocol_sink(
            ctx,
            min_torosol_burned,
            sqrt_price_limit,
            hook_a_len,
            hook_b_len,
        )
    }

    #[discrim = 29]
    pub fn rebalance_inventory(
        ctx: &mut Context<RebalanceInventory>,
        min_torosol_out: u64,
    ) -> Result<()> {
        liq_manager::handle_rebalance_inventory(ctx, min_torosol_out)
    }

    #[discrim = 30]
    pub fn handle_graph(
        ctx: &mut Context<HandleGraph>,
        expand_width: bool,
        is_new_edge: bool,
        max_oracle_age_secs: i64,
        hook_a_len: u8,
        hook_b_len: u8,
    ) -> Result<()> {
        liq_manager::handle_handle_graph(
            ctx,
            expand_width,
            is_new_edge,
            max_oracle_age_secs,
            hook_a_len,
            hook_b_len,
        )
    }

    #[discrim = 31]
    pub fn collect_graph_edge_fees(
        ctx: &mut Context<CollectGraphEdgeFees>,
        hook_a_len: u8,
        hook_b_len: u8,
    ) -> Result<()> {
        liq_manager::handle_collect_graph_edge_fees(ctx, hook_a_len, hook_b_len)
    }

    // =========================================================================
    // Permissionless PR #4 & Composed Router (`33..=47`) — `@router-dev`
    // =========================================================================

    #[discrim = 33]
    pub fn router_init_referral(ctx: &mut Context<RouterInitReferral>) -> Result<()> {
        router::handle_router_init_referral(ctx)
    }

    #[discrim = 34]
    pub fn lst_mint_from_wsol(
        ctx: &mut Context<LstMintFromWsol>,
        amount_in: u64,
        min_out: u64,
    ) -> Result<()> {
        router::handle_lst_mint_from_wsol(ctx, amount_in, min_out)
    }

    #[discrim = 35]
    pub fn lst_redeem_to_wsol(
        ctx: &mut Context<LstRedeemToWsol>,
        amount_in: u64,
        min_out: u64,
    ) -> Result<()> {
        router::handle_lst_redeem_to_wsol(ctx, amount_in, min_out)
    }

    #[discrim = 36]
    pub fn swap_lst_to_lst(
        ctx: &mut Context<SwapLstToLst>,
        amount_in: u64,
        min_out: u64,
    ) -> Result<()> {
        router::handle_swap_lst_to_lst(ctx, amount_in, min_out)
    }

    #[discrim = 37]
    pub fn wrap_route(
        ctx: &mut Context<WrapRoute>,
        amount_in: u64,
        min_out: u64,
    ) -> Result<()> {
        router::handle_wrap_route(ctx, amount_in, min_out)
    }

    #[discrim = 38]
    pub fn unwrap_route(
        ctx: &mut Context<UnwrapRoute>,
        amount_in: u64,
        min_out: u64,
    ) -> Result<()> {
        router::handle_unwrap_route(ctx, amount_in, min_out)
    }

    #[discrim = 39]
    pub fn wsol_to_wrapped_lst(
        ctx: &mut Context<WsolToWrappedLst>,
        amount_in: u64,
        min_out: u64,
    ) -> Result<()> {
        router::handle_wsol_to_wrapped_lst(ctx, amount_in, min_out)
    }

    #[discrim = 40]
    pub fn wrapped_lst_to_wsol(
        ctx: &mut Context<WrappedLstToWsol>,
        amount_in: u64,
        min_out: u64,
    ) -> Result<()> {
        router::handle_wrapped_lst_to_wsol(ctx, amount_in, min_out)
    }

    #[discrim = 41]
    pub fn route_via_torosol_pool(
        ctx: &mut Context<RouteViaToroSolPool>,
        amount_in: u64,
        min_out: u64,
        direction: u8,
        sqrt_price_limit: u128,
    ) -> Result<()> {
        router::handle_route_via_torosol_pool(ctx, amount_in, min_out, direction, sqrt_price_limit)
    }

    #[discrim = 42]
    pub fn init_router_config(
        ctx: &mut Context<InitRouterConfig>,
        aggro_preset: u8,
        mode: u8,
        initial_fee_bps: u16,
        min_fee_bps: u16,
        max_fee_bps: u16,
        crank_tip_bps: u16,
    ) -> Result<()> {
        router::handle_init_router_config(
            ctx,
            aggro_preset,
            mode,
            initial_fee_bps,
            min_fee_bps,
            max_fee_bps,
            crank_tip_bps,
        )
    }

    #[discrim = 43]
    pub fn crank_router_fee_lever(ctx: &mut Context<CrankRouterFeeLever>) -> Result<()> {
        router::handle_crank_router_fee_lever(ctx)
    }

    #[discrim = 44]
    #[allow(clippy::too_many_arguments)]
    pub fn update_router_fee_lever(
        ctx: &mut Context<UpdateRouterFeeLever>,
        new_bps: u16,
        new_min_bps: u16,
        new_max_bps: u16,
        new_base_bps: u16,
        new_max_step_bps: u16,
        new_target_vol_bps: u16,
        new_flash_detonate_bps: u16,
    ) -> Result<()> {
        router::handle_update_router_fee_lever(
            ctx,
            new_bps,
            new_min_bps,
            new_max_bps,
            new_base_bps,
            new_max_step_bps,
            new_target_vol_bps,
            new_flash_detonate_bps,
        )
    }

    #[discrim = 45]
    pub fn renounce_router_creator(ctx: &mut Context<RenounceRouterCreator>) -> Result<()> {
        router::handle_renounce_router_creator(ctx)
    }

    #[discrim = 46]
    pub fn quote_view(
        ctx: &mut Context<QuoteView>,
        route_kind: u8,
        amount_in: u64,
    ) -> Result<()> {
        router::handle_quote_view(ctx, route_kind, amount_in)
    }

    #[discrim = 47]
    pub fn flush_router_fee_vault_to_sink(
        ctx: &mut Context<FlushRouterFeeVaultToSink>,
        min_torosol_burned: u64,
    ) -> Result<()> {
        router::handle_flush_router_fee_vault_to_sink(ctx, min_torosol_burned)
    }

    // =========================================================================
    // Launchpad Extended Protocol & Hook Cranks (`50..=54`) — `@launchpad-dev`
    // =========================================================================

    #[discrim = 50]
    pub fn crank_epoch_stake_pool(ctx: &mut Context<CrankEpochStakePool>) -> Result<()> {
        launchpad::handle_crank_epoch_stake_pool(ctx)
    }

    #[discrim = 51]
    pub fn crank_protocol_fee_lever(ctx: &mut Context<CrankProtocolFeeLever>) -> Result<()> {
        launchpad::handle_crank_protocol_fee_lever(ctx)
    }

    #[discrim = 52]
    pub fn creator_set_protocol_fee(
        ctx: &mut Context<CreatorSetProtocolFee>,
        new_protocol_fee_bps: u16,
        new_router_fee_bps: u16,
    ) -> Result<()> {
        launchpad::handle_creator_set_protocol_fee(ctx, new_protocol_fee_bps, new_router_fee_bps)
    }

    #[discrim = 53]
    pub fn renounce_protocol_authority(
        ctx: &mut Context<RenounceProtocolAuthority>,
    ) -> Result<()> {
        launchpad::handle_renounce_protocol_authority(ctx)
    }

    #[discrim = 54]
    pub fn execute_transfer_hook_adapter(
        ctx: &mut Context<ExecuteTransferHookAdapter>,
        amount: u64,
    ) -> Result<()> {
        launchpad::handle_execute_transfer_hook_adapter(ctx, amount)
    }

    #[discrim = 55]
    pub fn withdraw_sol_with_ratchet(
        ctx: &mut Context<WithdrawSolWithRatchet>,
        lst_amount: u64,
        min_sol_out: u64,
    ) -> Result<()> {
        launchpad::handle_withdraw_sol_with_ratchet(ctx, lst_amount, min_sol_out)
    }

    #[discrim = 56]
    pub fn accept_stake_pool_manager(ctx: &mut Context<AcceptStakePoolManager>) -> Result<()> {
        launchpad::handle_accept_stake_pool_manager(ctx)
    }
}
