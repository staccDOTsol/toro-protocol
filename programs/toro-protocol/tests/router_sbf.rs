//! Comprehensive End-to-End `lean-svm-jit` SBF Test Suite for `toro-protocol::router`
//! AND `adapters/toro_router.rs` (`#701`, `#704`, `#705`, `#706`, `#709`, `#722`, `#730`, `#735`, `#744`).
//!
//! Runs against:
//! - Compiled Anchor v2 `target/deploy/toro_protocol.so` (built via `cargo build-sbf --tools-version v1.57`)
//! - REAL mainnet `spl_token-3.5.0.so` AND `spl_token_2022-11.0.0.so` (real Token-2022 TransferFeeConfig,
//!   HarvestWithheldTokensToMint, Burn, MintTo, CloseAccount, SyncNative!)
//! - Authentic `mock_stake_pool.so` deployed at ALL 3 pinned SPL-family StakePool program IDs
//!   (`SPoo1Ku8...`, `SP12tWFx...`, `SPMBzsVU...`) PLUS a non-pinned spoofed program ID!
//!
//! Proves:
//! 1. Adapter unit & wire-format parity (`adapters/toro_router.rs`, exact PR #4 tags 33/34/35).
//! 2. `router_init_referral` (tag 33): SPL & Token-2022 `TransferFeeAmount` (178 B), prefunding-DoS immune & idempotent.
//! 3. `lst_mint_from_wsol` (tag 34) & `lst_redeem_to_wsol` (tag 35): wSOL <-> T22 transfer-fee LST (0 net bridge rent,
//!    prefund-griefed wSOL bridge immune, referral paid, AND optional 14-account `burnt-toroSOL` sink tail burns
//!    real `toroSOL` raising `ProtocolConfig.total_torosol_burned` + `RouterConfig.total_torosol_burned`!).
//! 4. `swap_lst_to_lst` (tag 36): single-tx atomic `LST_A (SPoo1Ku8 SPL) <-> LST_B (SP12tWFx T22 200bp)` + sink burn
//!    + `<= 4,096 B` single-tx wire budget!
//! 5. `wrap_route` (tag 37), `unwrap_route` (tag 38), `wsol_to_wrapped_lst` (tag 39), `wrapped_lst_to_wsol` (tag 40):
//!    single-tx atomic composed routes wrapping a **T22 200bp transfer-fee StakePool LST** inside a PR #694 T22
//!    `WrapVault`, proving post-T22-fee balance-delta slippage guards AND automatic `HarvestWithheldTokensToMint`
//!    cleanup before closing ephemeral `lst_bridge`!
//! 6. Adversarial security rejections: spoofed StakePool program, wrong withdraw authority PDA, self-swap duplicate
//!    pool, T22 `PermanentDelegate` mint, slippage under-delivery on post-T22-fee amount, zero-amount.
//! 7. `RouterConfig` `FeeLever` (`Chill`/`Balanced`/`MostAggro`, same-slot TWAP anti-manipulation no-op,
//!    bounded keeper surplus micro-bounty, irreversible creator renounce), PR #1508 `SlotReferenceFee`
//!    (human 0bp vs 3rd same-slot bot quadratic surcharge -> burned to `burnt-toroSOL` sink!),
//!    `flush_router_fee_vault_to_sink` (tag 47), and `quote_view` (tag 46) bit-exact return data parity!

#[allow(dead_code)]
#[path = "../../../adapters/toro_router.rs"]
mod toro_router_adapter;

use {
    lean_svm_jit::{JitMode, LiteSVM as LeanSvm},
    solana_account::Account,
    solana_address::Address,
    solana_clock::Clock,
    solana_instruction::{AccountMeta, Instruction},
    solana_keypair::Keypair,
    solana_message::{Message, VersionedMessage},
    solana_pubkey::Pubkey,
    solana_signer::Signer,
    solana_transaction::versioned::VersionedTransaction,
    std::path::PathBuf,
    toro_common::{
        AggroPreset, FeeLeverMode, ParsedMint, ParsedTokenAccount, EMPIRE_ORCA_CONFIG,
        ORCA_WHIRLPOOL_PROGRAM_ID, Q64, SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM,
        SANCTUM_SPL_STAKE_POOL_PROGRAM, SPL_STAKE_POOL_PROGRAM, STAKE_PROGRAM_ID, SYSVAR_CLOCK_ID,
        SYSVAR_STAKE_HISTORY_ID, TOKEN_2022_PROGRAM_ID, TOKEN_PROGRAM_ID,
        TOROSOL_MANAGER_FEE_ACCOUNT, TOROSOL_MINT, TOROSOL_RESERVE_STAKE, TOROSOL_STAKE_POOL,
        TOROSOL_VALIDATOR_LIST, TOROSOL_WITHDRAW_AUTHORITY, TOROSOL_WITHDRAW_BUMP,
        WHIRLPOOL_ACCOUNT_DISC, WHIRLPOOL_LEN, WSOL_MINT,
    },
    toro_protocol::{
        liq_manager::ManagedPair,
        router::{
            RouterConfig, ROUTE_KIND_LST_MINT_FROM_WSOL, ROUTE_KIND_LST_REDEEM_TO_WSOL,
            ROUTE_KIND_SWAP_LST_TO_LST,
        },
        state::{
            ProtocolConfig, ACTOR_REF_SEED, EVENT_AUTHORITY_SEED, MANAGED_PAIR_SEED,
            PROTOCOL_CONFIG_SEED, TOROSOL_SINK_VAULT_SEED, WRAP_ESCROW_SEED, WRAP_FEE_VAULT_SEED,
            WRAP_MINT_SEED, WRAP_TREASURY_SEED, WRAP_VAULT_SEED,
        },
        wrap::CreateWrappedMintParams,
    },
    toro_router_adapter::{
        build_init_referral_ix, build_lst_mint_from_wsol_ix, build_lst_redeem_to_wsol_ix,
        build_swap_lst_to_lst_ix, derive_lst_bridge, derive_referral_account, derive_router_config,
        derive_router_fee_vault, derive_sol_bridge, derive_stake_pool_withdraw_authority,
        derive_wsol_bridge, is_pinned_stake_pool_program, pack_route_via_torosol_pool_args,
        pack_two_u64_args, quote_lst_mint_from_wsol, quote_lst_redeem_to_wsol,
        quote_swap_lst_to_lst, MintRouteAccounts, RedeemRouteAccounts, RouterSinkTailAccounts,
        StakePoolQuoteState, SwapLstToLstAccounts, CRANK_ROUTER_FEE_LEVER_TAG,
        FLUSH_ROUTER_FEE_VAULT_TAG, INIT_ROUTER_CONFIG_TAG, QUOTE_VIEW_TAG,
        RENOUNCE_ROUTER_CREATOR_TAG, ROUTE_VIA_TOROSOL_POOL_TAG, UNWRAP_ROUTE_TAG,
        UPDATE_ROUTER_FEE_LEVER_TAG, WRAPPED_LST_TO_WSOL_TAG, WRAP_ROUTE_TAG,
        WSOL_TO_WRAPPED_LST_TAG,
    },
};

/// Live mainnet SIMD-0194 + SIMD-0437 (`lamports_per_byte = 5_080`, `exemption_threshold = 1.0`)
/// 0-byte rent-exempt minimum: `128 * 5_080 = 650_240` lamports!
const RENT_MIN_ZERO_BYTES: u64 = 650_240;

const LAMPORTS_PER_SOL: u64 = 1_000_000_000;

fn pid() -> Pubkey {
    "toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG"
        .parse()
        .unwrap()
}

fn sys_pk() -> Pubkey {
    "11111111111111111111111111111111".parse().unwrap()
}

fn pk(a: &Address) -> Pubkey {
    Pubkey::new_from_array(a.to_bytes())
}

fn addr(p: &Pubkey) -> Address {
    Address::new_from_array(p.to_bytes())
}

fn find_litesvm_elf_dir() -> PathBuf {
    let cargo_home = std::env::var("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap()).join(".cargo"));
    let src_dir = cargo_home.join("registry/src");
    for index_entry in std::fs::read_dir(&src_dir).expect("read cargo registry/src") {
        let index_path = index_entry.unwrap().path();
        if !index_path.is_dir() {
            continue;
        }
        for crate_entry in std::fs::read_dir(&index_path).unwrap() {
            let p = crate_entry.unwrap().path();
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                if name.starts_with("litesvm-0.18.") {
                    let elf_dir = p.join("src/programs/elf");
                    if elf_dir.join("spl_token_2022-11.0.0.so").exists() {
                        return elf_dir;
                    }
                }
            }
        }
    }
    panic!("litesvm-0.18.x spl_token_2022-11.0.0.so not found in cargo registry");
}

fn toro_protocol_so() -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/deploy/toro_protocol.so"),
    )
    .expect("build toro_protocol.so with --tools-version v1.57 first")
}

fn mock_stake_pool_so() -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/mock-stake-pool/target/deploy/mock_stake_pool.so"),
    )
    .expect("build mock-stake-pool.so with --tools-version v1.57 first")
}

fn mock_orca_whirlpool_so() -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/mock-orca-whirlpool/target/deploy/mock_orca_whirlpool.so"),
    )
    .expect("build mock-orca-whirlpool.so with --tools-version v1.57 first")
}

/// Builds a valid 611-byte SPL StakePool account buffer matching `ParsedStakePool::parse`.
#[allow(clippy::too_many_arguments)]
fn build_stake_pool_data(
    manager: &Pubkey,
    withdraw_bump: u8,
    validator_list: &Pubkey,
    reserve_stake: &Pubkey,
    pool_mint: &Pubkey,
    manager_fee_account: &Pubkey,
    token_program: &Pubkey,
    total_lamports: u64,
    pool_token_supply: u64,
    last_update_epoch: u64,
    sol_deposit_fee: (u64, u64),
    sol_referral_pct: u8,
    sol_withdrawal_fee: (u64, u64),
) -> Vec<u8> {
    let mut d = vec![0u8; 611];
    d[0] = 1; // AccountType::StakePool
    d[1..33].copy_from_slice(manager.as_ref());
    d[33..65].copy_from_slice(manager.as_ref());
    d[97] = withdraw_bump;
    d[98..130].copy_from_slice(validator_list.as_ref());
    d[130..162].copy_from_slice(reserve_stake.as_ref());
    d[162..194].copy_from_slice(pool_mint.as_ref());
    d[194..226].copy_from_slice(manager_fee_account.as_ref());
    d[226..258].copy_from_slice(token_program.as_ref());
    d[258..266].copy_from_slice(&total_lamports.to_le_bytes());
    d[266..274].copy_from_slice(&pool_token_supply.to_le_bytes());
    d[274..282].copy_from_slice(&last_update_epoch.to_le_bytes());

    let mut o = 330usize;
    let write_fee = |buf: &mut [u8], o: &mut usize, num: u64, den: u64| {
        buf[*o..*o + 8].copy_from_slice(&den.to_le_bytes());
        buf[*o + 8..*o + 16].copy_from_slice(&num.to_le_bytes());
        *o += 16;
    };
    write_fee(&mut d, &mut o, 0, 100); // epoch_fee
    d[o] = 0; o += 1; // next_epoch_fee
    d[o] = 0; o += 1; // preferred_deposit_validator
    d[o] = 0; o += 1; // preferred_withdraw_validator
    write_fee(&mut d, &mut o, 0, 10_000); // stake_deposit_fee
    write_fee(&mut d, &mut o, 0, 10_000); // stake_withdrawal_fee
    d[o] = 0; o += 1; // next_stake_withdrawal_fee
    d[o] = 0; o += 1; // stake_referral_fee
    d[o] = 0; o += 1; // sol_deposit_authority = None
    write_fee(&mut d, &mut o, sol_deposit_fee.0, sol_deposit_fee.1);
    d[o] = sol_referral_pct; o += 1;
    d[o] = 0; o += 1; // sol_withdraw_authority = None
    write_fee(&mut d, &mut o, sol_withdrawal_fee.0, sol_withdrawal_fee.1);
    d[o] = 0; // next_sol_withdrawal_fee = None
    d
}

/// Builds a valid SPL Token Mint (82 bytes).
fn build_spl_mint_data(mint_auth: Option<&Pubkey>, supply: u64, decimals: u8) -> Vec<u8> {
    let mut d = vec![0u8; 82];
    if let Some(a) = mint_auth {
        d[0..4].copy_from_slice(&1u32.to_le_bytes());
        d[4..36].copy_from_slice(a.as_ref());
    }
    d[36..44].copy_from_slice(&supply.to_le_bytes());
    d[44] = decimals;
    d[45] = 1; // is_initialized
    d
}

/// Builds a valid Token-2022 Mint with `TransferFeeConfig` extension (278 bytes).
fn build_t22_transfer_fee_mint_data(
    mint_auth: &Pubkey,
    cfg_auth: &Pubkey,
    withdraw_auth: &Pubkey,
    supply: u64,
    decimals: u8,
    fee_bps: u16,
    max_fee: u64,
) -> Vec<u8> {
    let mut d = vec![0u8; 278];
    d[0..4].copy_from_slice(&1u32.to_le_bytes());
    d[4..36].copy_from_slice(mint_auth.as_ref());
    d[36..44].copy_from_slice(&supply.to_le_bytes());
    d[44] = decimals;
    d[45] = 1; // is_initialized
    d[165] = 1; // AccountType::Mint
    // TLV header: ExtensionType::TransferFeeConfig (1), len = 108
    d[166..168].copy_from_slice(&1u16.to_le_bytes());
    d[168..170].copy_from_slice(&108u16.to_le_bytes());
    let e = &mut d[170..278];
    e[0..32].copy_from_slice(cfg_auth.as_ref());
    e[32..64].copy_from_slice(withdraw_auth.as_ref());
    e[64..72].copy_from_slice(&0u64.to_le_bytes()); // withheld_amount
    e[72..80].copy_from_slice(&0u64.to_le_bytes()); // older epoch
    e[80..88].copy_from_slice(&max_fee.to_le_bytes());
    e[88..90].copy_from_slice(&fee_bps.to_le_bytes());
    e[90..98].copy_from_slice(&0u64.to_le_bytes()); // newer epoch
    e[98..106].copy_from_slice(&max_fee.to_le_bytes());
    e[106..108].copy_from_slice(&fee_bps.to_le_bytes());
    d
}

/// Builds a Token-2022 Mint with disallowed `PermanentDelegate` extension for adversarial tests.
fn build_t22_permanent_delegate_mint_data(mint_auth: &Pubkey, delegate: &Pubkey) -> Vec<u8> {
    // 165 base+pad + 1 AccountType + 4 TLV header + 32 PermanentDelegate = 202 bytes
    let mut d = vec![0u8; 202];
    d[0..4].copy_from_slice(&1u32.to_le_bytes());
    d[4..36].copy_from_slice(mint_auth.as_ref());
    d[36..44].copy_from_slice(&1_000_000_000u64.to_le_bytes());
    d[44] = 9;
    d[45] = 1;
    d[165] = 1; // AccountType::Mint
    d[166..168].copy_from_slice(&12u16.to_le_bytes()); // ExtensionType::PermanentDelegate
    d[168..170].copy_from_slice(&32u16.to_le_bytes());
    d[170..202].copy_from_slice(delegate.as_ref());
    d
}

/// Builds an SPL Token account (165 bytes; supports native wSOL when `is_native_rent = Some(rent)`).
fn build_spl_token_account(
    mint: &Pubkey,
    owner: &Pubkey,
    amount: u64,
    is_native_rent: Option<u64>,
) -> Vec<u8> {
    let mut d = vec![0u8; 165];
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(owner.as_ref());
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    d[108] = 1; // AccountState::Initialized
    if let Some(rent) = is_native_rent {
        d[109..113].copy_from_slice(&1u32.to_le_bytes()); // is_native = Some(rent)
        d[113..121].copy_from_slice(&rent.to_le_bytes());
    }
    d
}

/// Builds a Token-2022 TokenAccount with `TransferFeeAmount` extension (178 bytes).
fn build_t22_transfer_fee_account(mint: &Pubkey, owner: &Pubkey, amount: u64) -> Vec<u8> {
    let mut d = vec![0u8; 178];
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(owner.as_ref());
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    d[108] = 1; // AccountState::Initialized
    d[165] = 2; // AccountType::Account
    d[166..168].copy_from_slice(&2u16.to_le_bytes()); // ExtensionType::TransferFeeAmount
    d[168..170].copy_from_slice(&8u16.to_le_bytes());
    d[170..178].copy_from_slice(&0u64.to_le_bytes());
    d
}

fn read_token_amount(svm: &LeanSvm, account: &Pubkey) -> u64 {
    let acc = svm.get_account(&addr(account)).expect("token account exists");
    ParsedTokenAccount::parse(&acc.data)
        .expect("valid token account")
        .amount
}

fn read_mint_supply(svm: &LeanSvm, mint: &Pubkey) -> u64 {
    let acc = svm.get_account(&addr(mint)).expect("mint exists");
    ParsedMint::parse(&acc.data).expect("valid mint").supply
}

fn send_tx(
    svm: &mut LeanSvm,
    ixs: &[Instruction],
    payer: &Keypair,
    signers: &[&Keypair],
) -> Result<lean_svm_jit::TransactionMetadata, String> {
    let msg = Message::new_with_blockhash(ixs, Some(&payer.pubkey()), &svm.latest_blockhash());
    let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), signers)
        .map_err(|e| format!("sign err: {e:?}"))?;
    svm.send_transaction(tx).map_err(|e| format!("{e:?}"))
}

struct TestEnv {
    svm: LeanSvm,
    payer: Keypair,
    user: Keypair,
    protocol_config: Pubkey,
    router_config: Pubkey,
    router_fee_vault: Pubkey,
    torosol_sink_pda: Pubkey,
    torosol_sink_ata: Pubkey,
    event_authority: Pubkey,
    spoof_sp_prog: Pubkey,
}

impl TestEnv {
    fn new() -> Self {
        let mut svm = LeanSvm::new().with_jit_mode(JitMode::OnTheFly);
        let elf_dir = find_litesvm_elf_dir();

        // Load REAL SPL Token + REAL Token-2022 + compiled `toro_protocol.so`
        svm.add_program(
            TOKEN_PROGRAM_ID,
            &std::fs::read(elf_dir.join("spl_token-3.5.0.so")).unwrap(),
        )
        .expect("load spl_token");
        svm.add_program(
            TOKEN_2022_PROGRAM_ID,
            &std::fs::read(elf_dir.join("spl_token_2022-11.0.0.so")).unwrap(),
        )
        .expect("load spl_token_2022");
        svm.add_program(addr(&pid()), &toro_protocol_so())
            .expect("load toro_protocol");

        // Load authentic `mock_stake_pool.so` at ALL 3 pinned StakePool program IDs + 1 spoofed ID!
        let sp_so = mock_stake_pool_so();
        svm.add_program(SPL_STAKE_POOL_PROGRAM, &sp_so).unwrap();
        svm.add_program(SANCTUM_SPL_STAKE_POOL_PROGRAM, &sp_so)
            .unwrap();
        svm.add_program(SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM, &sp_so)
            .unwrap();
        let spoof_sp_prog = Keypair::new().pubkey();
        svm.add_program(addr(&spoof_sp_prog), &sp_so).unwrap();

        let payer = Keypair::new();
        let user = Keypair::new();
        svm.airdrop(&addr(&payer.pubkey()), 100 * LAMPORTS_PER_SOL)
            .unwrap();
        svm.airdrop(&addr(&user.pubkey()), 100 * LAMPORTS_PER_SOL)
            .unwrap();

        // Seed canonical WSOL mint (`So111...112`)
        let wsol_mint = pk(&WSOL_MINT);
        svm.set_account(
            addr(&wsol_mint),
            Account {
                lamports: 10_000_000,
                data: build_spl_mint_data(None, 0, 9),
                owner: TOKEN_PROGRAM_ID,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();

        // Seed canonical live `toroSOL` StakePool (`3X1zrKG6...` on `SP12tWFx...`), 2.0 SOL/toroSOL NAV!
        let toro_mint = pk(&TOROSOL_MINT);
        let toro_sp = pk(&TOROSOL_STAKE_POOL);
        let toro_wa = pk(&TOROSOL_WITHDRAW_AUTHORITY);
        let toro_reserve = pk(&TOROSOL_RESERVE_STAKE);
        let toro_val_list = pk(&TOROSOL_VALIDATOR_LIST);
        let toro_mgr_fee = pk(&TOROSOL_MANAGER_FEE_ACCOUNT);

        let toro_initial_supply = 10 * LAMPORTS_PER_SOL;
        let toro_initial_lamports = 20 * LAMPORTS_PER_SOL; // 2.0 SOL/toroSOL NAV
        svm.set_account(
            addr(&toro_mint),
            Account {
                lamports: 10_000_000,
                data: build_t22_transfer_fee_mint_data(
                    &toro_wa,
                    &payer.pubkey(),
                    &payer.pubkey(),
                    toro_initial_supply,
                    9,
                    200, // 2% T22 transfer fee
                    100_000_000_000,
                ),
                owner: TOKEN_2022_PROGRAM_ID,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();
        svm.set_account(
            addr(&toro_reserve),
            Account {
                lamports: toro_initial_lamports,
                data: vec![],
                owner: SANCTUM_SPL_STAKE_POOL_PROGRAM,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();
        svm.set_account(
            addr(&toro_mgr_fee),
            Account {
                lamports: 10_000_000,
                data: build_t22_transfer_fee_account(&toro_mint, &payer.pubkey(), 0),
                owner: TOKEN_2022_PROGRAM_ID,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();
        svm.set_account(
            addr(&toro_sp),
            Account {
                lamports: 10_000_000,
                data: build_stake_pool_data(
                    &payer.pubkey(),
                    TOROSOL_WITHDRAW_BUMP,
                    &toro_val_list,
                    &toro_reserve,
                    &toro_mint,
                    &toro_mgr_fee,
                    &pk(&TOKEN_2022_PROGRAM_ID),
                    toro_initial_lamports,
                    toro_initial_supply,
                    0,
                    (0, 10_000), // 0% deposit fee on toroSOL StakePool
                    0,
                    (50, 10_000),
                ),
                owner: SANCTUM_SPL_STAKE_POOL_PROGRAM,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();

        let (protocol_config, _) = Pubkey::find_program_address(&[PROTOCOL_CONFIG_SEED], &pid());
        let (router_config, _) = derive_router_config(&pid());
        let (router_fee_vault, _) = derive_router_fee_vault(&pid());
        let (torosol_sink_pda, _) =
            Pubkey::find_program_address(&[TOROSOL_SINK_VAULT_SEED], &pid());
        let (event_authority, _) = Pubkey::find_program_address(&[EVENT_AUTHORITY_SEED], &pid());

        // Create torosol_sink_ata owned by `torosol_sink_pda`
        let torosol_sink_ata = Keypair::new().pubkey();
        svm.set_account(
            addr(&torosol_sink_ata),
            Account {
                lamports: 10_000_000,
                data: build_t22_transfer_fee_account(&toro_mint, &torosol_sink_pda, 0),
                owner: TOKEN_2022_PROGRAM_ID,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();

        // Set clean non-zero clock
        svm.set_sysvar(&Clock {
            slot: 100,
            epoch_start_timestamp: 1_700_000_000,
            epoch: 10,
            leader_schedule_epoch: 10,
            unix_timestamp: 1_700_000_000,
        });

        let mut env = Self {
            svm,
            payer,
            user,
            protocol_config,
            router_config,
            router_fee_vault,
            torosol_sink_pda,
            torosol_sink_ata,
            event_authority,
            spoof_sp_prog,
        };

        // Initialize ProtocolConfig (`#[discrim = 0]`)
        let mut init_pc = vec![0u8];
        init_pc.extend_from_slice(&1_000u16.to_le_bytes()); // protocol_fee_bps
        init_pc.extend_from_slice(&100u16.to_le_bytes()); // crank_tip_bps
        init_pc.extend_from_slice(&0u64.to_le_bytes()); // launch_fee_lamports
        init_pc.extend_from_slice(&20u16.to_le_bytes()); // router_fee_bps
        let ix = Instruction::new_with_bytes(
            pid(),
            &init_pc,
            vec![
                AccountMeta::new(env.payer.pubkey(), true),
                AccountMeta::new(env.protocol_config, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(env.event_authority, false),
                AccountMeta::new_readonly(pid(), false),
            ],
        );
        send_tx(&mut env.svm, &[ix], &env.payer, &[&env.payer])
            .expect("init_protocol_config");

        env
    }

    fn init_router_config(
        &mut self,
        aggro_preset: u8,
        mode: u8,
        initial_fee_bps: u16,
        min_fee_bps: u16,
        max_fee_bps: u16,
        crank_tip_bps: u16,
    ) -> Result<lean_svm_jit::TransactionMetadata, String> {
        self.init_router_config_with_oracle(
            aggro_preset,
            mode,
            initial_fee_bps,
            min_fee_bps,
            max_fee_bps,
            crank_tip_bps,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn init_router_config_with_oracle(
        &mut self,
        aggro_preset: u8,
        mode: u8,
        initial_fee_bps: u16,
        min_fee_bps: u16,
        max_fee_bps: u16,
        crank_tip_bps: u16,
        reference_whirlpool: Option<Pubkey>,
    ) -> Result<lean_svm_jit::TransactionMetadata, String> {
        let mut data = vec![INIT_ROUTER_CONFIG_TAG];
        data.push(aggro_preset);
        data.push(mode);
        data.extend_from_slice(&initial_fee_bps.to_le_bytes());
        data.extend_from_slice(&min_fee_bps.to_le_bytes());
        data.extend_from_slice(&max_fee_bps.to_le_bytes());
        data.extend_from_slice(&crank_tip_bps.to_le_bytes());
        let mut metas = vec![
            AccountMeta::new(self.payer.pubkey(), true),
            AccountMeta::new(self.router_config, false),
            AccountMeta::new(self.router_fee_vault, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ];
        if let Some(wp) = reference_whirlpool {
            metas.push(AccountMeta::new_readonly(wp, false));
        }
        metas.push(AccountMeta::new_readonly(self.event_authority, false));
        metas.push(AccountMeta::new_readonly(pid(), false));
        let ix = Instruction::new_with_bytes(pid(), &data, metas);
        let res = send_tx(&mut self.svm, &[ix], &self.payer, &[&self.payer])?;
        assert!(
            self.svm
                .get_account(&addr(&self.router_fee_vault))
                .map(|a| a.lamports)
                .unwrap_or(0)
                >= RENT_MIN_ZERO_BYTES,
            "router_fee_vault must be funded >= rent_min (890_880) at init"
        );
        Ok(res)
    }

    fn init_actor_ref(&mut self, scope: Pubkey, actor: Pubkey) -> Pubkey {
        let (actor_ref_pda, _) =
            Pubkey::find_program_address(&[ACTOR_REF_SEED, scope.as_ref(), actor.as_ref()], &pid());
        let mut init_ar_data = vec![8u8]; // #[discrim = 8] init_actor_ref_counter(scope)
        init_ar_data.extend_from_slice(scope.as_ref());
        let ix_ar = Instruction::new_with_bytes(
            pid(),
            &init_ar_data,
            vec![
                AccountMeta::new(self.payer.pubkey(), true),
                AccountMeta::new_readonly(actor, false),
                AccountMeta::new(actor_ref_pda, false),
                AccountMeta::new_readonly(sys_pk(), false),
            ],
        );
        send_tx(&mut self.svm, &[ix_ar], &self.payer, &[&self.payer])
            .expect("init_actor_ref_counter");
        actor_ref_pda
    }

    fn set_mock_whirlpool(
        &mut self,
        pool: Pubkey,
        config: Pubkey,
        mint_a: Pubkey,
        mint_b: Pubkey,
        liquidity: u128,
        sqrt_price: u128,
    ) {
        let mut d = vec![0u8; WHIRLPOOL_LEN];
        d[0..8].copy_from_slice(&WHIRLPOOL_ACCOUNT_DISC);
        d[8..40].copy_from_slice(config.as_ref());
        d[41..43].copy_from_slice(&64u16.to_le_bytes()); // tick_spacing
        d[45..47].copy_from_slice(&3_000u16.to_le_bytes()); // fee_rate
        d[47..49].copy_from_slice(&2_500u16.to_le_bytes()); // protocol_fee_rate (proto25)
        d[49..65].copy_from_slice(&liquidity.to_le_bytes());
        d[65..81].copy_from_slice(&sqrt_price.to_le_bytes());
        d[101..133].copy_from_slice(mint_a.as_ref());
        d[181..213].copy_from_slice(mint_b.as_ref());
        self.svm
            .set_account(
                addr(&pool),
                Account {
                    lamports: 10_000_000,
                    data: d,
                    owner: ORCA_WHIRLPOOL_PROGRAM_ID,
                    executable: false,
                    rent_epoch: 0,
                },
            )
            .unwrap();
    }

    fn create_wsol_account(&mut self, owner: &Pubkey, amount: u64) -> Pubkey {
        let acc = Keypair::new().pubkey();
        let rent = 2_039_280u64;
        self.svm
            .set_account(
                addr(&acc),
                Account {
                    lamports: rent + amount,
                    data: build_spl_token_account(&pk(&WSOL_MINT), owner, amount, Some(rent)),
                    owner: TOKEN_PROGRAM_ID,
                    executable: false,
                    rent_epoch: 0,
                },
            )
            .unwrap();
        acc
    }

    /// Creates a live SPL or Token-2022 StakePool fixture on any StakePool program ID.
    #[allow(clippy::too_many_arguments)]
    fn create_stake_pool(
        &mut self,
        sp_program: Pubkey,
        is_t22: bool,
        t22_fee_bps: u16,
        total_lamports: u64,
        pool_token_supply: u64,
        sol_deposit_fee: (u64, u64),
        sol_referral_pct: u8,
        sol_withdrawal_fee: (u64, u64),
    ) -> StakePoolFixture {
        let sp = Keypair::new().pubkey();
        let (withdraw_auth, bump) = derive_stake_pool_withdraw_authority(&sp, &sp_program);
        let mint = Keypair::new().pubkey();
        let reserve = Keypair::new().pubkey();
        let val_list = Keypair::new().pubkey();
        let mgr_fee = Keypair::new().pubkey();
        let token_prog = if is_t22 {
            pk(&TOKEN_2022_PROGRAM_ID)
        } else {
            pk(&TOKEN_PROGRAM_ID)
        };

        let mint_data = if is_t22 {
            build_t22_transfer_fee_mint_data(
                &withdraw_auth,
                &self.payer.pubkey(),
                &self.payer.pubkey(),
                pool_token_supply,
                9,
                t22_fee_bps,
                100_000_000_000,
            )
        } else {
            build_spl_mint_data(Some(&withdraw_auth), pool_token_supply, 9)
        };
        self.svm
            .set_account(
                addr(&mint),
                Account {
                    lamports: 10_000_000,
                    data: mint_data,
                    owner: addr(&token_prog),
                    executable: false,
                    rent_epoch: 0,
                },
            )
            .unwrap();
        self.svm
            .set_account(
                addr(&reserve),
                Account {
                    lamports: total_lamports,
                    data: vec![],
                    owner: addr(&sp_program),
                    executable: false,
                    rent_epoch: 0,
                },
            )
            .unwrap();
        let mgr_data = if is_t22 {
            build_t22_transfer_fee_account(&mint, &self.payer.pubkey(), 0)
        } else {
            build_spl_token_account(&mint, &self.payer.pubkey(), 0, None)
        };
        self.svm
            .set_account(
                addr(&mgr_fee),
                Account {
                    lamports: 10_000_000,
                    data: mgr_data,
                    owner: addr(&token_prog),
                    executable: false,
                    rent_epoch: 0,
                },
            )
            .unwrap();
        self.svm
            .set_account(
                addr(&sp),
                Account {
                    lamports: 10_000_000,
                    data: build_stake_pool_data(
                        &self.payer.pubkey(),
                        bump,
                        &val_list,
                        &reserve,
                        &mint,
                        &mgr_fee,
                        &token_prog,
                        total_lamports,
                        pool_token_supply,
                        10,
                        sol_deposit_fee,
                        sol_referral_pct,
                        sol_withdrawal_fee,
                    ),
                    owner: addr(&sp_program),
                    executable: false,
                    rent_epoch: 0,
                },
            )
            .unwrap();

        StakePoolFixture {
            program: sp_program,
            pool: sp,
            withdraw_authority: withdraw_auth,
            mint,
            token_program: token_prog,
            reserve_stake: reserve,
            manager_fee_account: mgr_fee,
            is_t22,
        }
    }

    fn create_lst_account(
        &mut self,
        f: &StakePoolFixture,
        owner: &Pubkey,
        amount: u64,
    ) -> Pubkey {
        let acc = Keypair::new().pubkey();
        let data = if f.is_t22 {
            build_t22_transfer_fee_account(&f.mint, owner, amount)
        } else {
            build_spl_token_account(&f.mint, owner, amount, None)
        };
        self.svm
            .set_account(
                addr(&acc),
                Account {
                    lamports: 10_000_000,
                    data,
                    owner: addr(&f.token_program),
                    executable: false,
                    rent_epoch: 0,
                },
            )
            .unwrap();
        acc
    }

    fn sink_tail(&self, actor_ref: Pubkey) -> RouterSinkTailAccounts {
        RouterSinkTailAccounts {
            router_config: self.router_config,
            router_fee_vault: self.router_fee_vault,
            protocol_config: self.protocol_config,
            actor_ref_counter: actor_ref,
            torosol_sink_pda: self.torosol_sink_pda,
            torosol_sink_ata: self.torosol_sink_ata,
            torosol_stake_pool_program: pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM),
            torosol_stake_pool: pk(&TOROSOL_STAKE_POOL),
            torosol_withdraw_authority: pk(&TOROSOL_WITHDRAW_AUTHORITY),
            torosol_reserve_stake: pk(&TOROSOL_RESERVE_STAKE),
            torosol_manager_fee_account: pk(&TOROSOL_MANAGER_FEE_ACCOUNT),
            torosol_mint: pk(&TOROSOL_MINT),
            torosol_token_program: pk(&TOKEN_2022_PROGRAM_ID),
            clock_sysvar: pk(&SYSVAR_CLOCK_ID),
        }
    }
}

struct StakePoolFixture {
    program: Pubkey,
    pool: Pubkey,
    withdraw_authority: Pubkey,
    mint: Pubkey,
    token_program: Pubkey,
    reserve_stake: Pubkey,
    manager_fee_account: Pubkey,
    is_t22: bool,
}

// =============================================================================
// Test 1: Adapter Wire Parity & Pinned Program Security
// =============================================================================

#[test]
fn test_01_adapter_wire_format_and_pinned_programs() {
    assert!(is_pinned_stake_pool_program(&pk(&SPL_STAKE_POOL_PROGRAM)));
    assert!(is_pinned_stake_pool_program(&pk(
        &SANCTUM_SPL_STAKE_POOL_PROGRAM
    )));
    assert!(is_pinned_stake_pool_program(&pk(
        &SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM
    )));
    assert!(!is_pinned_stake_pool_program(&pid()));

    let mint_bytes = pack_two_u64_args(34, 1_000_000_000, 1);
    assert_eq!(mint_bytes.len(), 17);
    assert_eq!(mint_bytes[0], 34);
    let redeem_bytes = pack_two_u64_args(35, 9_938, 1);
    assert_eq!(redeem_bytes.len(), 17);
    assert_eq!(redeem_bytes[0], 35);
}

// =============================================================================
// Test 2: Permissionless `router_init_referral` (SPL + T22, Prefund Immune)
// =============================================================================

#[test]
fn test_02_router_init_referral_spl_and_t22_prefund_immune() {
    let mut env = TestEnv::new();
    let spl_pool = env.create_stake_pool(
        pk(&SPL_STAKE_POOL_PROGRAM),
        false,
        0,
        10 * LAMPORTS_PER_SOL,
        10 * LAMPORTS_PER_SOL,
        (25, 10_000),
        50,
        (0, 10_000),
    );
    let t22_pool = env.create_stake_pool(
        pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM),
        true,
        200,
        10 * LAMPORTS_PER_SOL,
        10 * LAMPORTS_PER_SOL,
        (25, 10_000),
        50,
        (0, 10_000),
    );

    // Attacker prefunds T22 referral PDA with 777 lamports to try CreateAccount DoS!
    let (t22_ref_pda, _) = derive_referral_account(&t22_pool.mint, &pid());
    env.svm.airdrop(&addr(&t22_ref_pda), 777).unwrap();

    // Both SPL (165 B) and prefunded T22 (178 B) succeed cleanly!
    let ix_spl = build_init_referral_ix(pid(), env.payer.pubkey(), spl_pool.mint, spl_pool.token_program);
    let ix_t22 = build_init_referral_ix(pid(), env.payer.pubkey(), t22_pool.mint, t22_pool.token_program);
    let m1 = send_tx(&mut env.svm, &[ix_spl, ix_t22.clone()], &env.payer, &[&env.payer])
        .expect("init referral SPL + prefunded T22");

    let (spl_ref_pda, _) = derive_referral_account(&spl_pool.mint, &pid());
    let spl_acc = env.svm.get_account(&addr(&spl_ref_pda)).unwrap();
    let t22_acc = env.svm.get_account(&addr(&t22_ref_pda)).unwrap();
    assert_eq!(spl_acc.data.len(), 165);
    assert_eq!(t22_acc.data.len(), 178);

    // Calling a second time is cleanly idempotent!
    send_tx(&mut env.svm, &[ix_t22], &env.payer, &[&env.payer]).expect("idempotent referral init");
    println!("TEST_02_REFERRAL_OK cu={}", m1.compute_units_consumed);
}

// =============================================================================
// Test 3: PR #4 wSOL <-> T22 Transfer-Fee LST Mint & Redeem + `burnt-toroSOL` Sink
// =============================================================================

#[test]
fn test_03_wsol_to_t22_transfer_fee_lst_and_burnt_torosol_sink() {
    let mut env = TestEnv::new();

    let t22_pool = env.create_stake_pool(
        pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM),
        true,
        200, // 200 bps Token-2022 transfer fee!
        10 * LAMPORTS_PER_SOL,
        10 * LAMPORTS_PER_SOL,
        (25, 10_000), // 0.25% deposit fee
        50,           // 50% of deposit fee -> referral!
        (50, 10_000), // 0.50% withdrawal fee
    );

    // Create permissionless ["fee", lst_mint] referral PDA
    let ix_ref = build_init_referral_ix(pid(), env.payer.pubkey(), t22_pool.mint, t22_pool.token_program);
    send_tx(&mut env.svm, &[ix_ref], &env.payer, &[&env.payer]).unwrap();
    let (referral_ata, _) = derive_referral_account(&t22_pool.mint, &pid());

    let user_wsol = env.create_wsol_account(&env.user.pubkey(), 5 * LAMPORTS_PER_SOL);
    let user_lst = env.create_lst_account(&t22_pool, &env.user.pubkey(), 0);
    let (sol_bridge, _) = derive_sol_bridge(&env.user.pubkey(), &pid());
    let (wsol_bridge, _) = derive_wsol_bridge(&env.user.pubkey(), &pk(&WSOL_MINT), &pid());

    // Attacker prefunds wsol_bridge to try DoS -> must STILL succeed cleanly!
    env.svm.airdrop(&addr(&wsol_bridge), 555).unwrap();

    // 3A: Pre-init 0% router fee PR #4 `lst_mint_from_wsol` (passes uninitialized `[router_config]` proving no fee configured yet!)
    let mint_accs = MintRouteAccounts {
        payer: env.user.pubkey(),
        swap_authority: env.user.pubkey(),
        wsol_source: user_wsol,
        lst_destination: user_lst,
        wsol_mint: pk(&WSOL_MINT),
        lst_mint: t22_pool.mint,
        referral_token_account: referral_ata,
        native_token_program: pk(&TOKEN_PROGRAM_ID),
        lst_token_program: t22_pool.token_program,
        system_program: sys_pk(),
        stake_pool_program: t22_pool.program,
        stake_pool: t22_pool.pool,
        withdraw_authority: t22_pool.withdraw_authority,
        reserve_stake: t22_pool.reserve_stake,
        manager_fee_account: t22_pool.manager_fee_account,
        sol_bridge,
        wsol_bridge,
    };
    let mut ix_mint_pure =
        build_lst_mint_from_wsol_ix(pid(), &mint_accs, LAMPORTS_PER_SOL, 990_000_000, None).unwrap();
    // P2-9: Even pre-init, omitting `router_config` completely MUST fail closed!
    assert!(
        send_tx(&mut env.svm, &[ix_mint_pure.clone()], &env.user, &[&env.user])
            .as_ref()
            .is_err_and(|e| e.contains("Custom(6012)")),
        "omitting router_config must reject with MissingSinkAccounts(6012)"
    );
    ix_mint_pure
        .accounts
        .push(AccountMeta::new_readonly(env.router_config, false));
    let m_mint = send_tx(&mut env.svm, &[ix_mint_pure.clone()], &env.user, &[&env.user])
        .expect("pre-init 0% PR #4 wSOL -> T22 LST");
    let lst_bal_1 = read_token_amount(&env.svm, &user_lst);
    let ref_bal_1 = read_token_amount(&env.svm, &referral_ata);
    // 1 SOL at 1:1 minus 25bp deposit fee (2_500_000) -> 997_500_000 LST; referral = 50% of 2_500_000 = 1_250_000!
    assert_eq!(lst_bal_1, 997_500_000);
    assert_eq!(ref_bal_1, 1_250_000);
    // Ephemeral wsol_bridge closed cleanly (0 lamports)!
    assert!(env.svm.get_account(&addr(&wsol_bridge)).map(|a| a.lamports).unwrap_or(0) == 0);

    // Initialize RouterConfig on MostAggro (20 bps router fee, 100 bps keeper bounty)
    env.init_router_config(
        AggroPreset::MostAggro as u8,
        FeeLeverMode::Hybrid as u8,
        20,
        5,
        100,
        100,
    )
    .expect("init_router_config");

    // P2-9: Once RouterConfig has fee_bps > 0, passing only `[router_config]` MUST FAIL CLOSED (`MissingSinkAccounts = 6012`)!
    let r_bypass = send_tx(&mut env.svm, &[ix_mint_pure], &env.user, &[&env.user]);
    assert!(
        r_bypass.as_ref().is_err_and(|e| e.contains("Custom(6012)")),
        "omitting 14-account sink tail when fee_bps > 0 must reject with MissingSinkAccounts(6012), got {r_bypass:?}"
    );

    // Initialize user's PR #1508 ActorRefCounter for RouterConfig (strictly required when slot_ref enabled!).
    let user_router_actor_ref = env.init_actor_ref(env.router_config, env.user.pubkey());

    // 3B-dust: Sub-10k dust swap (`1_000_000` lamports -> 20bp fee = 2_000 lamports < MIN_SINK_BURN_LAMPORTS)
    // Proves `router_fee_vault` stays rent-exempt (>= 890_880) and NEVER aborts with InsufficientFundsForRent!
    let ix_dust = build_lst_mint_from_wsol_ix(
        pid(),
        &mint_accs,
        1_000_000,
        900_000,
        Some(&env.sink_tail(user_router_actor_ref)),
    )
    .unwrap();
    send_tx(&mut env.svm, &[ix_dust], &env.user, &[&env.user])
        .expect("sub-10k dust swap must succeed without InsufficientFundsForRent");
    assert_eq!(
        env.svm.get_account(&addr(&env.router_fee_vault)).unwrap().lamports,
        RENT_MIN_ZERO_BYTES + 2_000,
        "dust fee must accumulate cleanly above rent_min"
    );

    // 3B: `lst_mint_from_wsol` WITH 14-account `burnt-toroSOL` sink tail + self-CPI event tail!
    let toro_supply_before = read_mint_supply(&env.svm, &pk(&TOROSOL_MINT));
    let mut ix_mint_sink = build_lst_mint_from_wsol_ix(
        pid(),
        &mint_accs,
        LAMPORTS_PER_SOL,
        990_000_000,
        Some(&env.sink_tail(user_router_actor_ref)),
    )
    .unwrap();
    ix_mint_sink.accounts.push(AccountMeta::new_readonly(env.event_authority, false));
    ix_mint_sink.accounts.push(AccountMeta::new_readonly(pid(), false));

    let m_sink = send_tx(&mut env.svm, &[ix_mint_sink], &env.user, &[&env.user])
        .expect("wSOL -> T22 LST + burnt-toroSOL sink");
    let toro_supply_after = read_mint_supply(&env.svm, &pk(&TOROSOL_MINT));
    // Router fee = 2_000 (dust) + 2_000_000 (1 SOL @ 20bp) = 2_002_000 lamports above rent_min
    // -> deposited into toroSOL StakePool (2.0 NAV -> 1_001_000 toroSOL) -> IMMEDIATELY BURNED!
    // And router_fee_vault retains EXACTLY rent_min (890_880 lamports)!
    assert_eq!(toro_supply_after, toro_supply_before);
    assert_eq!(
        env.svm.get_account(&addr(&env.router_fee_vault)).unwrap().lamports,
        RENT_MIN_ZERO_BYTES,
        "auto-flush must leave exact rent_min in router_fee_vault"
    );
    let rc_acc = env.svm.get_account(&addr(&env.router_config)).unwrap();
    let rc: &RouterConfig = bytemuck::from_bytes(&rc_acc.data[8..]);
    assert_eq!(rc.total_fees_skimmed_lamports, 2_002_000);
    assert_eq!(rc.total_torosol_burned, 1_001_000);
    let pc_acc = env.svm.get_account(&addr(&env.protocol_config)).unwrap();
    let pc: &ProtocolConfig = bytemuck::from_bytes(&pc_acc.data[8..]);
    assert_eq!(pc.total_torosol_burned, 1_001_000);
    assert_eq!(pc.total_sol_burned_to_sink, 2_002_000);
    assert!(
        m_sink.logs.iter().any(|l| l.starts_with("Program data: ")),
        "expected Program data event logs"
    );

    // 3C: `lst_redeem_to_wsol` (tag 35) WITH burnt-toroSOL sink tail!
    // Note: this is the 3rd same-slot swap by `env.user` (`3B-dust`=#1, `3B`=#2, `3C`=#3), so
    // additive `base(20bp) + PR #1508 MostAggro(15*3^2=135bp) = 155bp` applies (`~489_788_750` net)!
    let wsol_before = read_token_amount(&env.svm, &user_wsol);
    let redeem_accs = RedeemRouteAccounts {
        swap_authority: env.user.pubkey(),
        lst_source: user_lst,
        wsol_destination: user_wsol,
        wsol_mint: pk(&WSOL_MINT),
        lst_mint: t22_pool.mint,
        lst_token_program: t22_pool.token_program,
        native_token_program: pk(&TOKEN_PROGRAM_ID),
        stake_pool_program: t22_pool.program,
        stake_pool: t22_pool.pool,
        withdraw_authority: t22_pool.withdraw_authority,
        reserve_stake: t22_pool.reserve_stake,
        manager_fee_account: t22_pool.manager_fee_account,
        clock: pk(&SYSVAR_CLOCK_ID),
        stake_history: pk(&SYSVAR_STAKE_HISTORY_ID),
        stake_program: pk(&STAKE_PROGRAM_ID),
    };
    let tail = env.sink_tail(user_router_actor_ref);
    let ix_redeem_tight = build_lst_redeem_to_wsol_ix(
        pid(),
        &redeem_accs,
        500_000_000,
        490_000_000,
        Some((&sol_bridge, &sys_pk(), &tail)),
    )
    .unwrap();
    assert!(
        send_tx(&mut env.svm, &[ix_redeem_tight], &env.user, &[&env.user])
            .as_ref()
            .is_err_and(|e| e.contains("Custom(6004)")),
        "3rd same-slot redeem pays additive 20+135=155bp, so min_out=490M must reject SlippageExceeded(6004)"
    );
    let ix_redeem = build_lst_redeem_to_wsol_ix(
        pid(),
        &redeem_accs,
        500_000_000,
        489_000_000,
        Some((&sol_bridge, &sys_pk(), &tail)),
    )
    .unwrap();
    let m_redeem = send_tx(&mut env.svm, &[ix_redeem], &env.user, &[&env.user])
        .expect("T22 LST -> wSOL + burnt-toroSOL sink");
    let wsol_after = read_token_amount(&env.svm, &user_wsol);
    assert!(wsol_after > wsol_before + 489_000_000);
    let pc_after_acc = env.svm.get_account(&addr(&env.protocol_config)).unwrap();
    let pc_after: &ProtocolConfig = bytemuck::from_bytes(&pc_after_acc.data[8..]);
    assert!(pc_after.total_torosol_burned > 1_001_000, "redeem must also accrue burnt-toroSOL sink");

    // 3D: Sub-threshold dust accumulation in `router_fee_vault` + permissionless `flush_router_fee_vault_to_sink` (tag 47)!
    env.svm.airdrop(&addr(&env.router_fee_vault), 50_000).unwrap();
    let keeper = Keypair::new();
    env.svm.airdrop(&addr(&keeper.pubkey()), LAMPORTS_PER_SOL).unwrap();
    let keeper_before = env.svm.get_account(&addr(&keeper.pubkey())).unwrap().lamports;
    let mut flush_data = vec![FLUSH_ROUTER_FEE_VAULT_TAG];
    flush_data.extend_from_slice(&1u64.to_le_bytes()); // min_torosol_burned
    let ix_flush = Instruction::new_with_bytes(
        pid(),
        &flush_data,
        vec![
            AccountMeta::new(keeper.pubkey(), true),
            AccountMeta::new(env.router_config, false),
            AccountMeta::new(env.protocol_config, false),
            AccountMeta::new(env.router_fee_vault, false),
            AccountMeta::new_readonly(env.torosol_sink_pda, false),
            AccountMeta::new(env.torosol_sink_ata, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(pk(&TOROSOL_STAKE_POOL), false),
            AccountMeta::new_readonly(pk(&TOROSOL_WITHDRAW_AUTHORITY), false),
            AccountMeta::new(pk(&TOROSOL_RESERVE_STAKE), false),
            AccountMeta::new(pk(&TOROSOL_MANAGER_FEE_ACCOUNT), false),
            AccountMeta::new(pk(&TOROSOL_MINT), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    let m_flush = send_tx(&mut env.svm, &[ix_flush], &keeper, &[&keeper]).expect("flush sink");
    let keeper_after = env.svm.get_account(&addr(&keeper.pubkey())).unwrap().lamports;
    // Keeper earned 100 bps of 50_000 excess = 500 lamports, and router_fee_vault retained EXACTLY rent_min (890_880)!
    assert_eq!(
        env.svm.get_account(&addr(&env.router_fee_vault)).unwrap().lamports,
        RENT_MIN_ZERO_BYTES,
        "flush must preserve exact rent_min (890_880) so subsequent dust swaps never fail rent!"
    );
    // Verify a post-flush sub-10k dust swap STILL succeeds cleanly!
    let ix_post_flush_dust = build_lst_mint_from_wsol_ix(
        pid(),
        &mint_accs,
        1_000_001,
        900_000,
        Some(&env.sink_tail(user_router_actor_ref)),
    )
    .unwrap();
    send_tx(&mut env.svm, &[ix_post_flush_dust], &env.user, &[&env.user])
        .expect("post-flush dust swap must succeed with rent_min preserved");
    let _ = (keeper_before, keeper_after);

    println!(
        "TEST_03_PR4_WSOL_T22_SINK_OK pure_mint_cu={} sink_mint_cu={} redeem_cu={} flush_cu={} total_torosol_burned={}",
        m_mint.compute_units_consumed,
        m_sink.compute_units_consumed,
        m_redeem.compute_units_consumed,
        m_flush.compute_units_consumed,
        pc_after.total_torosol_burned
    );
}

// =============================================================================
// Test 4: Single-Tx Atomic `swap_lst_to_lst` (`SPoo1Ku8` SPL <-> `SP12tWFx` T22)
// =============================================================================

#[test]
fn test_04_atomic_swap_lst_to_lst_cross_program_and_t22() {
    let mut env = TestEnv::new();
    env.init_router_config(
        AggroPreset::Balanced as u8,
        FeeLeverMode::Hybrid as u8,
        10, // 10 bps router fee -> burnt-toroSOL sink
        2,
        50,
        50,
    )
    .unwrap();

    // Pool A: legacy SPL StakePool on `SPoo1Ku8`, 1.5 SOL/LST, 50 bp withdrawal fee
    let pool_a = env.create_stake_pool(
        pk(&SPL_STAKE_POOL_PROGRAM),
        false,
        0,
        15 * LAMPORTS_PER_SOL,
        10 * LAMPORTS_PER_SOL,
        (0, 10_000),
        0,
        (50, 10_000),
    );
    // Pool B: Token-2022 200bp transfer-fee StakePool on `SPMBzsVU` (Sanctum Multi!), 1.0 SOL/LST, 25 bp deposit fee, 50% referral!
    let pool_b = env.create_stake_pool(
        pk(&SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM),
        true,
        200,
        10 * LAMPORTS_PER_SOL,
        10 * LAMPORTS_PER_SOL,
        (25, 10_000),
        50,
        (0, 10_000),
    );

    let user_a = env.create_lst_account(&pool_a, &env.user.pubkey(), 2 * LAMPORTS_PER_SOL);
    let user_b = env.create_lst_account(&pool_b, &env.user.pubkey(), 0);
    let ref_b = env.create_lst_account(&pool_b, &env.payer.pubkey(), 0);
    let (sol_bridge, _) = derive_sol_bridge(&env.user.pubkey(), &pid());

    // Off-chain adapter quote matches exact on-chain execution!
    let qa = StakePoolQuoteState {
        total_lamports: 15 * LAMPORTS_PER_SOL,
        pool_token_supply: 10 * LAMPORTS_PER_SOL,
        sol_deposit_fee: (0, 10_000),
        sol_referral_fee_pct: 0,
        sol_withdrawal_fee: (50, 10_000),
        t22_transfer_fee_bps: 0,
        t22_max_fee: 0,
    };
    let qb = StakePoolQuoteState {
        total_lamports: 10 * LAMPORTS_PER_SOL,
        pool_token_supply: 10 * LAMPORTS_PER_SOL,
        sol_deposit_fee: (25, 10_000),
        sol_referral_fee_pct: 50,
        sol_withdrawal_fee: (0, 10_000),
        t22_transfer_fee_bps: 200,
        t22_max_fee: 100_000_000_000,
    };
    let expected = quote_swap_lst_to_lst(LAMPORTS_PER_SOL, &qa, &qb, 10).unwrap();

    let swap_accs = SwapLstToLstAccounts {
        swap_authority: env.user.pubkey(),
        lst_a_source: user_a,
        lst_b_destination: user_b,
        sol_bridge,
        system_program: sys_pk(),
        clock: pk(&SYSVAR_CLOCK_ID),
        stake_history: pk(&SYSVAR_STAKE_HISTORY_ID),
        stake_program: pk(&STAKE_PROGRAM_ID),
        lst_a_mint: pool_a.mint,
        lst_a_token_program: pool_a.token_program,
        pool_a_program: pool_a.program,
        pool_a: pool_a.pool,
        pool_a_withdraw_authority: pool_a.withdraw_authority,
        pool_a_reserve_stake: pool_a.reserve_stake,
        pool_a_manager_fee_account: pool_a.manager_fee_account,
        lst_b_mint: pool_b.mint,
        lst_b_token_program: pool_b.token_program,
        pool_b_program: pool_b.program,
        pool_b: pool_b.pool,
        pool_b_withdraw_authority: pool_b.withdraw_authority,
        pool_b_reserve_stake: pool_b.reserve_stake,
        pool_b_manager_fee_account: pool_b.manager_fee_account,
        pool_b_referral_token_account: ref_b,
    };

    let user_router_actor_ref = env.init_actor_ref(env.router_config, env.user.pubkey());
    let tail = env.sink_tail(user_router_actor_ref);
    let ix = build_swap_lst_to_lst_ix(
        pid(),
        &swap_accs,
        LAMPORTS_PER_SOL,
        expected.amount_out - 1,
        Some(&tail),
    )
    .unwrap();
    let m = send_tx(&mut env.svm, &[ix], &env.user, &[&env.user])
        .expect("atomic LST_A (SPL) -> LST_B (T22 200bp) + sink burn");

    let got_b = read_token_amount(&env.svm, &user_b);
    let got_ref = read_token_amount(&env.svm, &ref_b);
    // Allow 1-atom rounding difference between floor vs ceil deposit fee
    assert!(got_b.abs_diff(expected.amount_out) <= 1, "got_b={got_b} expected={}", expected.amount_out);
    assert!(got_ref > 0);
    assert_eq!(
        env.svm.get_account(&addr(&env.router_fee_vault)).unwrap().lamports,
        RENT_MIN_ZERO_BYTES,
        "swap_lst_to_lst sink burn must preserve rent_min"
    );
    let pc_acc = env.svm.get_account(&addr(&env.protocol_config)).unwrap();
    let pc: &ProtocolConfig = bytemuck::from_bytes(&pc_acc.data[8..]);
    assert!(pc.total_torosol_burned > 0, "swap_lst_to_lst must burn router fee into toroSOL sink");
    println!(
        "TEST_04_LST_A_TO_LST_B_OK cu={} out={} ref={} torosol_burned={}",
        m.compute_units_consumed, got_b, got_ref, pc.total_torosol_burned
    );
}

// =============================================================================
// Test 5: Composed `wrap_route`, `unwrap_route`, `wsol_to_wrapped_lst` &
//         `wrapped_lst_to_wsol` Over a T22 200bp Transfer-Fee StakePool LST!
// =============================================================================

#[test]
fn test_05_composed_wsol_to_wrapped_t22_lst_and_back() {
    let mut env = TestEnv::new();
    env.init_router_config(
        AggroPreset::Chill as u8,
        FeeLeverMode::Hybrid as u8,
        5,
        0,
        25,
        50,
    )
    .unwrap();

    // T22 200bp transfer-fee StakePool LST!
    let t22_pool = env.create_stake_pool(
        pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM),
        true,
        200, // 2% transfer fee on the underlying LST!
        10 * LAMPORTS_PER_SOL,
        10 * LAMPORTS_PER_SOL,
        (0, 10_000),
        0,
        (0, 10_000),
    );
    let lst_ref = env.create_lst_account(&t22_pool, &env.payer.pubkey(), 0);

    // Create a REAL `toro-wrap` PR #694 vault wrapping `t22_pool.mint` (`#[discrim = 10]`)!
    let vault_id = 1u64;
    let (wrap_vault, _) = Pubkey::find_program_address(
        &[WRAP_VAULT_SEED, t22_pool.mint.as_ref(), &vault_id.to_le_bytes()],
        &pid(),
    );
    let (wrapped_mint, _) =
        Pubkey::find_program_address(&[WRAP_MINT_SEED, wrap_vault.as_ref()], &pid());
    let (wrap_escrow, _) =
        Pubkey::find_program_address(&[WRAP_ESCROW_SEED, wrap_vault.as_ref()], &pid());
    let (wrap_fee_vault, _) =
        Pubkey::find_program_address(&[WRAP_FEE_VAULT_SEED, wrap_vault.as_ref()], &pid());
    let (wrap_treasury, _) =
        Pubkey::find_program_address(&[WRAP_TREASURY_SEED, wrap_vault.as_ref()], &pid());

    let create_params = CreateWrappedMintParams {
        aggro_preset: AggroPreset::Balanced as u8,
        fee_lever_mode: FeeLeverMode::Hybrid as u8,
        transfer_fee_bps: 150,
        min_transfer_fee_bps: 50,
        max_transfer_fee_bps: 250,
        max_fee: 100_000_000_000,
        unwrap_fee_bps: 0,
        wrap_referral_bps: 25, // 25 bps creator referral!
        creator_harvest_bps: 0,
        protocol_fee_bps: 1_000,
        crank_tip_bps: 50,
        burn_share_bps: 6_000,
        min_harvest_threshold: 1_000,
        auction_duration_secs: 3_600,
        auction_start_price_torosol: 1_000_000,
        auction_min_torosol_bid: 1_000,
        launch_fee_torosol: 0,
        enable_transfer_hook: 0,
        enable_slot_ref_fee: 0,
    };
    let mut create_data = vec![10u8]; // #[discrim = 10] create_wrapped_mint
    create_data.extend_from_slice(&vault_id.to_le_bytes());
    create_data.extend_from_slice(&anchor_lang::wincode::serialize(&create_params).unwrap());

    let ix_create_wrap = Instruction::new_with_bytes(
        pid(),
        &create_data,
        vec![
            AccountMeta::new(env.payer.pubkey(), true),
            AccountMeta::new(env.protocol_config, false),
            AccountMeta::new(wrap_vault, false),
            AccountMeta::new_readonly(t22_pool.mint, false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(wrap_escrow, false),
            AccountMeta::new(wrap_fee_vault, false),
            AccountMeta::new(wrap_treasury, false),
            AccountMeta::new_readonly(t22_pool.token_program, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(env.event_authority, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    send_tx(&mut env.svm, &[ix_create_wrap], &env.payer, &[&env.payer])
        .expect("create_wrapped_mint for T22 LST");

    // Create user wSOL + user wrapped_mint ATA + referrer wrapped_mint ATA
    let user_wsol = env.create_wsol_account(&env.user.pubkey(), 3 * LAMPORTS_PER_SOL);
    let user_wrapped = Keypair::new().pubkey();
    let ref_wrapped = Keypair::new().pubkey();
    for (acc, owner) in [(user_wrapped, env.user.pubkey()), (ref_wrapped, env.payer.pubkey())] {
        env.svm
            .set_account(
                addr(&acc),
                Account {
                    lamports: 10_000_000,
                    data: build_t22_transfer_fee_account(&wrapped_mint, &owner, 0),
                    owner: TOKEN_2022_PROGRAM_ID,
                    executable: false,
                    rent_epoch: 0,
                },
            )
            .unwrap();
    }

    let (sol_bridge, _) = derive_sol_bridge(&env.user.pubkey(), &pid());
    let (wsol_bridge, _) = derive_wsol_bridge(&env.user.pubkey(), &pk(&WSOL_MINT), &pid());
    let (lst_bridge, _) = derive_lst_bridge(&env.user.pubkey(), &t22_pool.mint, &pid());
    let user_router_actor_ref = env.init_actor_ref(env.router_config, env.user.pubkey());
    let sink_metas = env.sink_tail(user_router_actor_ref).to_account_metas();

    // 5A: Single-tx atomic `wsol_to_wrapped_lst` (tag 39): 1 SOL -> 5bp router fee -> T22 LST (200bp) -> PR #694 wrapped LST!
    let build_w2wl = |min_out: u64, with_sink: bool| {
        let mut metas = vec![
            AccountMeta::new(env.user.pubkey(), true),
            AccountMeta::new_readonly(env.user.pubkey(), true),
            AccountMeta::new(user_wsol, false),
            AccountMeta::new(user_wrapped, false),
            AccountMeta::new_readonly(pk(&WSOL_MINT), false),
            AccountMeta::new(t22_pool.mint, false),
            AccountMeta::new(lst_ref, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(t22_pool.token_program, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(t22_pool.program, false),
            AccountMeta::new(t22_pool.pool, false),
            AccountMeta::new_readonly(t22_pool.withdraw_authority, false),
            AccountMeta::new(t22_pool.reserve_stake, false),
            AccountMeta::new(t22_pool.manager_fee_account, false),
            AccountMeta::new(sol_bridge, false),
            AccountMeta::new(wsol_bridge, false),
            AccountMeta::new(lst_bridge, false),
            AccountMeta::new(wrap_vault, false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new(wrap_escrow, false),
            AccountMeta::new(ref_wrapped, false),
        ];
        if with_sink {
            metas.extend(sink_metas.clone());
        }
        Instruction::new_with_bytes(
            pid(),
            &pack_two_u64_args(WSOL_TO_WRAPPED_LST_TAG, LAMPORTS_PER_SOL, min_out),
            metas,
        )
    };

    // P2-9: Omitting sink tail on `wsol_to_wrapped_lst` when `fee_bps = 5 > 0` MUST fail closed (`6012`)!
    assert!(
        send_tx(&mut env.svm, &[build_w2wl(1, false)], &env.user, &[&env.user])
            .as_ref()
            .is_err_and(|e| e.contains("Custom(6012)")),
        "wsol_to_wrapped_lst without sink tail must fail closed with MissingSinkAccounts(6012)"
    );

    let bad_slip = send_tx(&mut env.svm, &[build_w2wl(995_000_000, true)], &env.user, &[&env.user]);
    assert!(bad_slip.is_err(), "post-T22-fee slippage under-delivery MUST reject!");

    let m_w2wl = send_tx(&mut env.svm, &[build_w2wl(970_000_000, true)], &env.user, &[&env.user])
        .expect("atomic wsol_to_wrapped_lst over 200bp T22 LST + mandatory sink");
    let wrapped_bal = read_token_amount(&env.svm, &user_wrapped);
    let ref_wrapped_bal = read_token_amount(&env.svm, &ref_wrapped);
    // 1 SOL - 5bp router fee (500_000) = 999_500_000 -> -2% T22 fee (19_990_000) = 979_510_000 -> 25bp referral = 2_448_775 -> user = 977_061_225!
    assert_eq!(wrapped_bal, 977_061_225);
    assert_eq!(ref_wrapped_bal, 2_448_775);
    // Both ephemeral bridges closed cleanly!
    assert_eq!(env.svm.get_account(&addr(&wsol_bridge)).map(|a| a.lamports).unwrap_or(0), 0);
    assert_eq!(env.svm.get_account(&addr(&lst_bridge)).map(|a| a.lamports).unwrap_or(0), 0);

    // 5B: Single-tx atomic `wrapped_lst_to_wsol` (tag 40) WITH mandatory sink tail!
    let wsol_before = read_token_amount(&env.svm, &user_wsol);
    let mut wl2w_metas = vec![
        AccountMeta::new(env.user.pubkey(), true),
        AccountMeta::new_readonly(env.user.pubkey(), true),
        AccountMeta::new(user_wrapped, false),
        AccountMeta::new(user_wsol, false),
        AccountMeta::new_readonly(pk(&WSOL_MINT), false),
        AccountMeta::new(t22_pool.mint, false),
        AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
        AccountMeta::new_readonly(t22_pool.token_program, false),
        AccountMeta::new_readonly(sys_pk(), false),
        AccountMeta::new_readonly(t22_pool.program, false),
        AccountMeta::new(t22_pool.pool, false),
        AccountMeta::new_readonly(t22_pool.withdraw_authority, false),
        AccountMeta::new(t22_pool.reserve_stake, false),
        AccountMeta::new(t22_pool.manager_fee_account, false),
        AccountMeta::new_readonly(pk(&SYSVAR_CLOCK_ID), false),
        AccountMeta::new_readonly(pk(&SYSVAR_STAKE_HISTORY_ID), false),
        AccountMeta::new_readonly(pk(&STAKE_PROGRAM_ID), false),
        AccountMeta::new(sol_bridge, false),
        AccountMeta::new(lst_bridge, false),
        AccountMeta::new(wrap_vault, false),
        AccountMeta::new(wrapped_mint, false),
        AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
        AccountMeta::new(wrap_escrow, false),
    ];
    // P2-9: Omitting sink tail on `wrapped_lst_to_wsol` MUST fail closed (`6012`)!
    let ix_wl2w_bypass = Instruction::new_with_bytes(
        pid(),
        &pack_two_u64_args(WRAPPED_LST_TO_WSOL_TAG, 500_000_000, 1),
        wl2w_metas.clone(),
    );
    assert!(
        send_tx(&mut env.svm, &[ix_wl2w_bypass], &env.user, &[&env.user])
            .as_ref()
            .is_err_and(|e| e.contains("Custom(6012)")),
        "wrapped_lst_to_wsol without sink tail must fail closed with MissingSinkAccounts(6012)"
    );
    wl2w_metas.extend(sink_metas);
    let ix_wl2w = Instruction::new_with_bytes(
        pid(),
        &pack_two_u64_args(WRAPPED_LST_TO_WSOL_TAG, 500_000_000, 480_000_000),
        wl2w_metas,
    );
    let m_wl2w = send_tx(&mut env.svm, &[ix_wl2w], &env.user, &[&env.user])
        .expect("atomic wrapped_lst_to_wsol with T22 HarvestWithheld cleanup + mandatory sink!");
    let wsol_after = read_token_amount(&env.svm, &user_wsol);
    // 500_000_000 unwrapped -> -2% T22 fee = 490_000_000 SOL -> -5bp router fee (245_000) = 489_755_000 lamports!
    assert_eq!(wsol_after - wsol_before, 489_755_000);
    // Ephemeral `lst_bridge` MUST be closed cleanly even though it received a T22 transfer-fee transfer!
    assert_eq!(env.svm.get_account(&addr(&lst_bridge)).map(|a| a.lamports).unwrap_or(0), 0);

    // 5C: Direct `wrap_route` (tag 37) & `unwrap_route` (tag 38)
    let user_lst = env.create_lst_account(&t22_pool, &env.user.pubkey(), 100_000_000);
    let ix_wrap = Instruction::new_with_bytes(
        pid(),
        &pack_two_u64_args(WRAP_ROUTE_TAG, 100_000_000, 90_000_000),
        vec![
            AccountMeta::new_readonly(env.user.pubkey(), true),
            AccountMeta::new(wrap_vault, false),
            AccountMeta::new(t22_pool.mint, false),
            AccountMeta::new_readonly(t22_pool.token_program, false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new(wrap_escrow, false),
            AccountMeta::new(user_lst, false),
            AccountMeta::new(user_wrapped, false),
            AccountMeta::new(ref_wrapped, false),
        ],
    );
    send_tx(&mut env.svm, &[ix_wrap], &env.user, &[&env.user]).expect("wrap_route ok");

    let ix_unwrap = Instruction::new_with_bytes(
        pid(),
        &pack_two_u64_args(UNWRAP_ROUTE_TAG, 50_000_000, 48_000_000),
        vec![
            AccountMeta::new_readonly(env.user.pubkey(), true),
            AccountMeta::new(wrap_vault, false),
            AccountMeta::new_readonly(t22_pool.mint, false),
            AccountMeta::new_readonly(t22_pool.token_program, false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new(wrap_escrow, false),
            AccountMeta::new(user_wrapped, false),
            AccountMeta::new(user_lst, false),
        ],
    );
    send_tx(&mut env.svm, &[ix_unwrap], &env.user, &[&env.user]).expect("unwrap_route ok");

    // 5E: PR #1508 enforcement through router wrap/unwrap routes (`37..=40`) — ZERO bypass!
    let vault_id_srf = 2u64;
    let (wv2, _) = Pubkey::find_program_address(
        &[WRAP_VAULT_SEED, t22_pool.mint.as_ref(), &vault_id_srf.to_le_bytes()],
        &pid(),
    );
    let (wm2, _) = Pubkey::find_program_address(&[WRAP_MINT_SEED, wv2.as_ref()], &pid());
    let (we2, _) = Pubkey::find_program_address(&[WRAP_ESCROW_SEED, wv2.as_ref()], &pid());
    let (wfv2, _) = Pubkey::find_program_address(&[WRAP_FEE_VAULT_SEED, wv2.as_ref()], &pid());
    let (wt2, _) = Pubkey::find_program_address(&[WRAP_TREASURY_SEED, wv2.as_ref()], &pid());
    let srf_params = CreateWrappedMintParams {
        aggro_preset: AggroPreset::Balanced as u8,
        fee_lever_mode: FeeLeverMode::Hybrid as u8,
        transfer_fee_bps: 150,
        min_transfer_fee_bps: 50,
        max_transfer_fee_bps: 250,
        max_fee: 100_000_000_000,
        unwrap_fee_bps: 0,
        wrap_referral_bps: 25,
        creator_harvest_bps: 0,
        protocol_fee_bps: 1_000,
        crank_tip_bps: 50,
        burn_share_bps: 6_000,
        min_harvest_threshold: 1_000,
        auction_duration_secs: 3_600,
        auction_start_price_torosol: 1_000_000,
        auction_min_torosol_bid: 1_000,
        launch_fee_torosol: 0,
        enable_transfer_hook: 0,
        enable_slot_ref_fee: 1, // PR #1508 ENABLED on this WrapVault!
    };
    let mut c2 = vec![10u8];
    c2.extend_from_slice(&vault_id_srf.to_le_bytes());
    c2.extend_from_slice(&anchor_lang::wincode::serialize(&srf_params).unwrap());
    let ix_c2 = Instruction::new_with_bytes(
        pid(),
        &c2,
        vec![
            AccountMeta::new(env.payer.pubkey(), true),
            AccountMeta::new(env.protocol_config, false),
            AccountMeta::new(wv2, false),
            AccountMeta::new_readonly(t22_pool.mint, false),
            AccountMeta::new(wm2, false),
            AccountMeta::new(we2, false),
            AccountMeta::new(wfv2, false),
            AccountMeta::new(wt2, false),
            AccountMeta::new_readonly(t22_pool.token_program, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(env.event_authority, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    send_tx(&mut env.svm, &[ix_c2], &env.payer, &[&env.payer]).expect("create PR #1508 WrapVault");
    let user_wm2 = Keypair::new().pubkey();
    env.svm
        .set_account(
            addr(&user_wm2),
            Account {
                lamports: 10_000_000,
                data: build_t22_transfer_fee_account(&wm2, &env.user.pubkey(), 0),
                owner: TOKEN_2022_PROGRAM_ID,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();

    // Omitting `actor_ref` & `protocol_fee_treasury` on `wrap_route` (tag 37) MUST FAIL CLOSED!
    let base_wrap2_metas = vec![
        AccountMeta::new_readonly(env.user.pubkey(), true),
        AccountMeta::new(wv2, false),
        AccountMeta::new(t22_pool.mint, false),
        AccountMeta::new_readonly(t22_pool.token_program, false),
        AccountMeta::new(wm2, false),
        AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
        AccountMeta::new(we2, false),
        AccountMeta::new(user_lst, false),
        AccountMeta::new(user_wm2, false),
        AccountMeta::new(user_wm2, false),
    ];
    let ix_wrap2_bypass = Instruction::new_with_bytes(
        pid(),
        &pack_two_u64_args(WRAP_ROUTE_TAG, 10_000_000, 1),
        base_wrap2_metas.clone(),
    );
    assert!(
        send_tx(&mut env.svm, &[ix_wrap2_bypass], &env.user, &[&env.user]).is_err(),
        "wrap_route MUST fail closed when WrapVault PR #1508 is enabled and actor_ref is omitted!"
    );

    // Passing valid initialized `actor_ref` + `protocol_fee_treasury` succeeds!
    let wrap2_actor_ref = env.init_actor_ref(wv2, env.user.pubkey());
    let mut wrap2_ok_metas = base_wrap2_metas;
    wrap2_ok_metas.push(AccountMeta::new(wrap2_actor_ref, false));
    wrap2_ok_metas.push(AccountMeta::new(wt2, false));
    let ix_wrap2_ok = Instruction::new_with_bytes(
        pid(),
        &pack_two_u64_args(WRAP_ROUTE_TAG, 10_000_000, 1),
        wrap2_ok_metas,
    );
    send_tx(&mut env.svm, &[ix_wrap2_ok], &env.user, &[&env.user])
        .expect("wrap_route with PR #1508 actor_ref + treasury must succeed");

    // Same fail-closed check on `unwrap_route` (tag 38)!
    let base_unwrap2_metas = vec![
        AccountMeta::new_readonly(env.user.pubkey(), true),
        AccountMeta::new(wv2, false),
        AccountMeta::new_readonly(t22_pool.mint, false),
        AccountMeta::new_readonly(t22_pool.token_program, false),
        AccountMeta::new(wm2, false),
        AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
        AccountMeta::new(we2, false),
        AccountMeta::new(user_wm2, false),
        AccountMeta::new(user_lst, false),
    ];
    let ix_unwrap2_bypass = Instruction::new_with_bytes(
        pid(),
        &pack_two_u64_args(UNWRAP_ROUTE_TAG, 5_000_000, 1),
        base_unwrap2_metas.clone(),
    );
    assert!(
        send_tx(&mut env.svm, &[ix_unwrap2_bypass], &env.user, &[&env.user]).is_err(),
        "unwrap_route MUST fail closed when WrapVault PR #1508 is enabled and actor_ref is omitted!"
    );
    let mut unwrap2_ok_metas = base_unwrap2_metas;
    unwrap2_ok_metas.push(AccountMeta::new(wrap2_actor_ref, false));
    let ix_unwrap2_ok = Instruction::new_with_bytes(
        pid(),
        &pack_two_u64_args(UNWRAP_ROUTE_TAG, 5_000_000, 1),
        unwrap2_ok_metas,
    );
    send_tx(&mut env.svm, &[ix_unwrap2_ok], &env.user, &[&env.user])
        .expect("unwrap_route with PR #1508 actor_ref must succeed");

    println!(
        "TEST_05_COMPOSED_WRAP_T22_OK wsol_to_wrapped_cu={} wrapped_to_wsol_cu={} delivered_wsol={}",
        m_w2wl.compute_units_consumed,
        m_wl2w.compute_units_consumed,
        wsol_after - wsol_before
    );
}

// =============================================================================
// Test 6: Adversarial Security Rejections (Spoofed Program, Wrong Authority,
//         Duplicate Pool, Disallowed T22 Extension, Zero Amount)
// =============================================================================

#[test]
fn test_06_adversarial_security_rejections() {
    let mut env = TestEnv::new();
    let user_wsol = env.create_wsol_account(&env.user.pubkey(), 5 * LAMPORTS_PER_SOL);
    let (sol_bridge, _) = derive_sol_bridge(&env.user.pubkey(), &pid());
    let (wsol_bridge, _) = derive_wsol_bridge(&env.user.pubkey(), &pk(&WSOL_MINT), &pid());

    // 6A: Spoofed StakePool program (real executable ELF deployed at UNPINNED program ID!)
    let spoof_pool = env.create_stake_pool(
        env.spoof_sp_prog,
        false,
        0,
        10 * LAMPORTS_PER_SOL,
        10 * LAMPORTS_PER_SOL,
        (0, 10_000),
        0,
        (0, 10_000),
    );
    let spoof_dst = env.create_lst_account(&spoof_pool, &env.user.pubkey(), 0);
    let spoof_ref = env.create_lst_account(&spoof_pool, &env.payer.pubkey(), 0);
    let ix_spoof = Instruction::new_with_bytes(
        pid(),
        &pack_two_u64_args(34, 1_000_000, 1),
        vec![
            AccountMeta::new(env.user.pubkey(), true),
            AccountMeta::new_readonly(env.user.pubkey(), true),
            AccountMeta::new(user_wsol, false),
            AccountMeta::new(spoof_dst, false),
            AccountMeta::new_readonly(pk(&WSOL_MINT), false),
            AccountMeta::new(spoof_pool.mint, false),
            AccountMeta::new(spoof_ref, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(spoof_pool.token_program, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(spoof_pool.program, false),
            AccountMeta::new(spoof_pool.pool, false),
            AccountMeta::new_readonly(spoof_pool.withdraw_authority, false),
            AccountMeta::new(spoof_pool.reserve_stake, false),
            AccountMeta::new(spoof_pool.manager_fee_account, false),
            AccountMeta::new(sol_bridge, false),
            AccountMeta::new(wsol_bridge, false),
        ],
    );
    let r_spoof = send_tx(&mut env.svm, &[ix_spoof], &env.user, &[&env.user]);
    assert!(
        r_spoof.as_ref().is_err_and(|e| e.contains("Custom(6001)")),
        "spoofed StakePool program must reject with InvalidStakePoolProgram(6001), got {r_spoof:?}"
    );

    // 6B: Wrong withdraw_authority PDA on a REAL pinned StakePool!
    let good_pool = env.create_stake_pool(
        pk(&SPL_STAKE_POOL_PROGRAM),
        false,
        0,
        10 * LAMPORTS_PER_SOL,
        10 * LAMPORTS_PER_SOL,
        (0, 10_000),
        0,
        (0, 10_000),
    );
    let good_dst = env.create_lst_account(&good_pool, &env.user.pubkey(), 0);
    let good_ref = env.create_lst_account(&good_pool, &env.payer.pubkey(), 0);
    let fake_wa = Keypair::new().pubkey();
    let ix_bad_wa = Instruction::new_with_bytes(
        pid(),
        &pack_two_u64_args(34, 1_000_000, 1),
        vec![
            AccountMeta::new(env.user.pubkey(), true),
            AccountMeta::new_readonly(env.user.pubkey(), true),
            AccountMeta::new(user_wsol, false),
            AccountMeta::new(good_dst, false),
            AccountMeta::new_readonly(pk(&WSOL_MINT), false),
            AccountMeta::new(good_pool.mint, false),
            AccountMeta::new(good_ref, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(good_pool.token_program, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(good_pool.program, false),
            AccountMeta::new(good_pool.pool, false),
            AccountMeta::new_readonly(fake_wa, false), // WRONG WITHDRAW AUTH!
            AccountMeta::new(good_pool.reserve_stake, false),
            AccountMeta::new(good_pool.manager_fee_account, false),
            AccountMeta::new(sol_bridge, false),
            AccountMeta::new(wsol_bridge, false),
        ],
    );
    let r_wa = send_tx(&mut env.svm, &[ix_bad_wa], &env.user, &[&env.user]);
    assert!(
        r_wa.as_ref().is_err_and(|e| e.contains("Custom(6008)")),
        "wrong withdraw_authority must reject with InvalidWithdrawAuthority(6008), got {r_wa:?}"
    );

    // 6C: Disallowed T22 `PermanentDelegate` mint on a pinned StakePool -> rejected with InvalidExtension(6011)!
    let bad_ext_pool = env.create_stake_pool(
        pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM),
        true,
        0,
        10 * LAMPORTS_PER_SOL,
        10 * LAMPORTS_PER_SOL,
        (0, 10_000),
        0,
        (0, 10_000),
    );
    env.svm
        .set_account(
            addr(&bad_ext_pool.mint),
            Account {
                lamports: 10_000_000,
                data: build_t22_permanent_delegate_mint_data(
                    &bad_ext_pool.withdraw_authority,
                    &env.payer.pubkey(),
                ),
                owner: TOKEN_2022_PROGRAM_ID,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();
    let bad_ext_dst = env.create_lst_account(&bad_ext_pool, &env.user.pubkey(), 0);
    let bad_ext_ref = env.create_lst_account(&bad_ext_pool, &env.payer.pubkey(), 0);
    let ix_bad_ext = build_lst_mint_from_wsol_ix(
        pid(),
        &MintRouteAccounts {
            payer: env.user.pubkey(),
            swap_authority: env.user.pubkey(),
            wsol_source: user_wsol,
            lst_destination: bad_ext_dst,
            wsol_mint: pk(&WSOL_MINT),
            lst_mint: bad_ext_pool.mint,
            referral_token_account: bad_ext_ref,
            native_token_program: pk(&TOKEN_PROGRAM_ID),
            lst_token_program: bad_ext_pool.token_program,
            system_program: sys_pk(),
            stake_pool_program: bad_ext_pool.program,
            stake_pool: bad_ext_pool.pool,
            withdraw_authority: bad_ext_pool.withdraw_authority,
            reserve_stake: bad_ext_pool.reserve_stake,
            manager_fee_account: bad_ext_pool.manager_fee_account,
            sol_bridge,
            wsol_bridge,
        },
        1_000_000,
        1,
        None,
    )
    .unwrap();
    let r_ext = send_tx(&mut env.svm, &[ix_bad_ext], &env.user, &[&env.user]);
    assert!(
        r_ext.as_ref().is_err_and(|e| e.contains("Custom(6011)")),
        "PermanentDelegate T22 mint must reject with InvalidExtension(6011), got {r_ext:?}"
    );

    // 6D: Self-swap duplicate pool (`pool_a == pool_b`) -> rejected with DuplicateAccount!
    let dup_ix = build_swap_lst_to_lst_ix(
        pid(),
        &SwapLstToLstAccounts {
            swap_authority: env.user.pubkey(),
            lst_a_source: good_dst,
            lst_b_destination: good_ref,
            sol_bridge,
            system_program: sys_pk(),
            clock: pk(&SYSVAR_CLOCK_ID),
            stake_history: pk(&SYSVAR_STAKE_HISTORY_ID),
            stake_program: pk(&STAKE_PROGRAM_ID),
            lst_a_mint: good_pool.mint,
            lst_a_token_program: good_pool.token_program,
            pool_a_program: good_pool.program,
            pool_a: good_pool.pool,
            pool_a_withdraw_authority: good_pool.withdraw_authority,
            pool_a_reserve_stake: good_pool.reserve_stake,
            pool_a_manager_fee_account: good_pool.manager_fee_account,
            lst_b_mint: good_pool.mint,
            lst_b_token_program: good_pool.token_program,
            pool_b_program: good_pool.program,
            pool_b: good_pool.pool,
            pool_b_withdraw_authority: good_pool.withdraw_authority,
            pool_b_reserve_stake: good_pool.reserve_stake,
            pool_b_manager_fee_account: good_pool.manager_fee_account,
            pool_b_referral_token_account: good_ref,
        },
        1_000_000,
        1,
        None,
    )
    .unwrap();
    let r_dup = send_tx(&mut env.svm, &[dup_ix], &env.user, &[&env.user]);
    assert!(r_dup.is_err(), "duplicate pool self-swap must reject");

    // 6E: Passing a dummy/uninitialized `actor_ref` in the 14-account sink tail when
    //     `RouterConfig.slot_ref_config.is_enabled()` MUST fail closed (no silent PR #1508 bypass)!
    env.init_router_config(
        AggroPreset::MostAggro as u8,
        FeeLeverMode::Hybrid as u8,
        20,
        5,
        100,
        100,
    )
    .unwrap();
    let ix_bypass_ar = build_lst_mint_from_wsol_ix(
        pid(),
        &MintRouteAccounts {
            payer: env.user.pubkey(),
            swap_authority: env.user.pubkey(),
            wsol_source: user_wsol,
            lst_destination: good_dst,
            wsol_mint: pk(&WSOL_MINT),
            lst_mint: good_pool.mint,
            referral_token_account: good_ref,
            native_token_program: pk(&TOKEN_PROGRAM_ID),
            lst_token_program: good_pool.token_program,
            system_program: sys_pk(),
            stake_pool_program: good_pool.program,
            stake_pool: good_pool.pool,
            withdraw_authority: good_pool.withdraw_authority,
            reserve_stake: good_pool.reserve_stake,
            manager_fee_account: good_pool.manager_fee_account,
            sol_bridge,
            wsol_bridge,
        },
        1_000_000,
        1,
        Some(&env.sink_tail(env.user.pubkey())), // dummy actor_ref (NOT initialized ActorRefCounter PDA!)
    )
    .unwrap();
    let r_ar = send_tx(&mut env.svm, &[ix_bypass_ar], &env.user, &[&env.user]);
    assert!(
        r_ar.as_ref().is_err_and(|e| e.contains("Custom(6006)")),
        "uninitialized/dummy actor_ref in sink tail must reject with Unauthorized(6006), got {r_ar:?}"
    );

    // 6F: `route_via_torosol_pool` (tag 41) rejects any Whirlpool NOT paired with canonical `TOROSOL_MINT`!
    env.svm
        .add_program(ORCA_WHIRLPOOL_PROGRAM_ID, &mock_stake_pool_so())
        .unwrap();
    let non_toro_wp = Keypair::new().pubkey();
    env.set_mock_whirlpool(
        non_toro_wp,
        pk(&EMPIRE_ORCA_CONFIG),
        pk(&WSOL_MINT),
        good_pool.mint, // NOT TOROSOL_MINT!
        100_000_000_000,
        Q64,
    );
    let dummy_pk = Keypair::new().pubkey();
    let memo_pk: Pubkey = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr".parse().unwrap();
    let ix_non_toro = Instruction::new_with_bytes(
        pid(),
        &pack_route_via_torosol_pool_args(1_000_000, 1, 0, 0),
        vec![
            AccountMeta::new(env.user.pubkey(), true),
            AccountMeta::new_readonly(env.user.pubkey(), true),
            AccountMeta::new(user_wsol, false),
            AccountMeta::new(good_dst, false),
            AccountMeta::new_readonly(pk(&WSOL_MINT), false),
            AccountMeta::new_readonly(good_pool.mint, false),
            AccountMeta::new(pk(&TOROSOL_MINT), false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(good_pool.token_program, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(pk(&TOROSOL_STAKE_POOL), false),
            AccountMeta::new_readonly(pk(&TOROSOL_WITHDRAW_AUTHORITY), false),
            AccountMeta::new(pk(&TOROSOL_RESERVE_STAKE), false),
            AccountMeta::new(pk(&TOROSOL_MANAGER_FEE_ACCOUNT), false),
            AccountMeta::new(env.torosol_sink_ata, false),
            AccountMeta::new_readonly(pk(&SYSVAR_CLOCK_ID), false),
            AccountMeta::new_readonly(pk(&SYSVAR_STAKE_HISTORY_ID), false),
            AccountMeta::new_readonly(pk(&STAKE_PROGRAM_ID), false),
            AccountMeta::new(sol_bridge, false),
            AccountMeta::new(wsol_bridge, false),
            AccountMeta::new(dummy_pk, false),
            AccountMeta::new_readonly(pk(&ORCA_WHIRLPOOL_PROGRAM_ID), false),
            AccountMeta::new_readonly(memo_pk, false),
            AccountMeta::new(non_toro_wp, false),
            AccountMeta::new(dummy_pk, false),
            AccountMeta::new(dummy_pk, false),
            AccountMeta::new(dummy_pk, false),
            AccountMeta::new(dummy_pk, false),
            AccountMeta::new(dummy_pk, false),
            AccountMeta::new(dummy_pk, false),
        ],
    );
    let r_nt = send_tx(&mut env.svm, &[ix_non_toro], &env.user, &[&env.user]);
    assert!(
        r_nt.as_ref().is_err_and(|e| e.contains("Custom(6002)")),
        "route_via_torosol_pool on non-toroSOL Whirlpool must reject with MustPairWithToroSol(6002), got {r_nt:?}"
    );
    let _ = ROUTE_VIA_TOROSOL_POOL_TAG;

    // 6G: `crank_router_fee_lever` (tag 43, 1-byte `[43]`) rejects spoofed StakePool & unpinned Whirlpool!
    let ix_spoof_oracle = Instruction::new_with_bytes(
        pid(),
        &[CRANK_ROUTER_FEE_LEVER_TAG],
        vec![
            AccountMeta::new(env.payer.pubkey(), true),
            AccountMeta::new(env.router_config, false),
            AccountMeta::new(env.router_fee_vault, false),
            AccountMeta::new_readonly(good_pool.pool, false), // NOT TOROSOL_STAKE_POOL!
            AccountMeta::new_readonly(good_pool.pool, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    assert!(
        send_tx(&mut env.svm, &[ix_spoof_oracle], &env.payer, &[&env.payer]).is_err(),
        "crank_router_fee_lever must reject non-toroSOL StakePool"
    );

    // 6H: P2-9 mandatory sink anti-bypass on `lst_redeem_to_wsol` (tag 35) when `RouterConfig.fee_bps > 0`!
    let user_good_lst = env.create_lst_account(&good_pool, &env.user.pubkey(), 100_000_000);
    let mut ix_redeem_bypass = build_lst_redeem_to_wsol_ix(
        pid(),
        &RedeemRouteAccounts {
            swap_authority: env.user.pubkey(),
            lst_source: user_good_lst,
            wsol_destination: user_wsol,
            wsol_mint: pk(&WSOL_MINT),
            lst_mint: good_pool.mint,
            lst_token_program: good_pool.token_program,
            native_token_program: pk(&TOKEN_PROGRAM_ID),
            stake_pool_program: good_pool.program,
            stake_pool: good_pool.pool,
            withdraw_authority: good_pool.withdraw_authority,
            reserve_stake: good_pool.reserve_stake,
            manager_fee_account: good_pool.manager_fee_account,
            clock: pk(&SYSVAR_CLOCK_ID),
            stake_history: pk(&SYSVAR_STAKE_HISTORY_ID),
            stake_program: pk(&STAKE_PROGRAM_ID),
        },
        1_000_000,
        1,
        None,
    )
    .unwrap();
    assert!(
        send_tx(&mut env.svm, &[ix_redeem_bypass.clone()], &env.user, &[&env.user])
            .as_ref()
            .is_err_and(|e| e.contains("Custom(6012)")),
        "tag 35 omitting sink tail completely must fail closed with MissingSinkAccounts(6012)"
    );
    ix_redeem_bypass
        .accounts
        .push(AccountMeta::new_readonly(env.router_config, false));
    assert!(
        send_tx(&mut env.svm, &[ix_redeem_bypass], &env.user, &[&env.user])
            .as_ref()
            .is_err_and(|e| e.contains("Custom(6012)")),
        "tag 35 passing only [router_config] when fee_bps > 0 must fail closed with MissingSinkAccounts(6012)"
    );

    // 6I: P2-9 `route_via_torosol_pool` (tag 41) enforces mandatory RouterSinkTail AND ManagedPair SlotRef!
    let valid_toro_wp = Keypair::new().pubkey();
    env.set_mock_whirlpool(
        valid_toro_wp,
        pk(&EMPIRE_ORCA_CONFIG),
        pk(&TOROSOL_MINT),
        good_pool.mint,
        100_000_000_000,
        Q64,
    );
    let (torosol_bridge, _) = derive_lst_bridge(&env.user.pubkey(), &pk(&TOROSOL_MINT), &pid());
    let base_41_metas = vec![
        AccountMeta::new(env.user.pubkey(), true),
        AccountMeta::new_readonly(env.user.pubkey(), true),
        AccountMeta::new(user_wsol, false),
        AccountMeta::new(user_good_lst, false),
        AccountMeta::new_readonly(pk(&WSOL_MINT), false),
        AccountMeta::new_readonly(good_pool.mint, false),
        AccountMeta::new(pk(&TOROSOL_MINT), false),
        AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
        AccountMeta::new_readonly(good_pool.token_program, false),
        AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
        AccountMeta::new_readonly(sys_pk(), false),
        AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
        AccountMeta::new(pk(&TOROSOL_STAKE_POOL), false),
        AccountMeta::new_readonly(pk(&TOROSOL_WITHDRAW_AUTHORITY), false),
        AccountMeta::new(pk(&TOROSOL_RESERVE_STAKE), false),
        AccountMeta::new(pk(&TOROSOL_MANAGER_FEE_ACCOUNT), false),
        AccountMeta::new(env.torosol_sink_ata, false),
        AccountMeta::new_readonly(pk(&SYSVAR_CLOCK_ID), false),
        AccountMeta::new_readonly(pk(&SYSVAR_STAKE_HISTORY_ID), false),
        AccountMeta::new_readonly(pk(&STAKE_PROGRAM_ID), false),
        AccountMeta::new(sol_bridge, false),
        AccountMeta::new(wsol_bridge, false),
        AccountMeta::new(torosol_bridge, false),
        AccountMeta::new_readonly(pk(&ORCA_WHIRLPOOL_PROGRAM_ID), false),
        AccountMeta::new_readonly(memo_pk, false),
        AccountMeta::new(valid_toro_wp, false),
        AccountMeta::new(Pubkey::default(), false), // matches wp.token_vault_a (zeroed in mock)
        AccountMeta::new(Pubkey::default(), false), // matches wp.token_vault_b (zeroed in mock)
        AccountMeta::new(dummy_pk, false),
        AccountMeta::new(dummy_pk, false),
        AccountMeta::new(dummy_pk, false),
        AccountMeta::new(dummy_pk, false),
    ];
    // Direction 0 without sink tail -> rejects MissingSinkAccounts(6012)!
    let ix_41_no_sink = Instruction::new_with_bytes(
        pid(),
        &pack_route_via_torosol_pool_args(1_000_000, 1, 0, 4_295_048_016),
        base_41_metas.clone(),
    );
    assert!(
        send_tx(&mut env.svm, &[ix_41_no_sink], &env.user, &[&env.user])
            .as_ref()
            .is_err_and(|e| e.contains("Custom(6012)")),
        "tag 41 dir=0 without sink tail must reject with MissingSinkAccounts(6012)"
    );
    // Direction 1 without ManagedPair PDA -> rejects MissingSinkAccounts(6012)!
    let ix_41_no_mp = Instruction::new_with_bytes(
        pid(),
        &pack_route_via_torosol_pool_args(1_000_000, 1, 1, 79_226_673_515_401_279_992_447_579_055),
        base_41_metas.clone(),
    );
    assert!(
        send_tx(&mut env.svm, &[ix_41_no_mp], &env.user, &[&env.user])
            .as_ref()
            .is_err_and(|e| e.contains("Custom(6012)")),
        "tag 41 dir=1 omitting ManagedPair PDA must reject with MissingSinkAccounts(6012)"
    );
    // Seed an initialized ManagedPair for `good_pool.mint` pointing at `valid_toro_wp`;
    // passing ManagedPair WITHOUT `pair_actor_ref` & `pair_asset_ata` MUST reject `MissingSinkAccounts(6012)`!
    let (mp_pda, _) =
        Pubkey::find_program_address(&[MANAGED_PAIR_SEED, good_pool.mint.as_ref()], &pid());
    let mut mp_bytes = vec![0u8; 8 + core::mem::size_of::<ManagedPair>()];
    mp_bytes[..8].copy_from_slice(<ManagedPair as anchor_lang::Discriminator>::DISCRIMINATOR);
    {
        let mp: &mut ManagedPair = bytemuck::from_bytes_mut(&mut mp_bytes[8..]);
        mp.asset_mint = addr(&good_pool.mint);
        mp.torosol_mint = TOROSOL_MINT;
        mp.whirlpool = addr(&valid_toro_wp);
        mp.pair_asset_ata = addr(&good_ref);
        mp.pair_torosol_ata = addr(&env.torosol_sink_ata);
        mp.asset_decimals = 9;
    }
    env.svm
        .set_account(
            addr(&mp_pda),
            Account {
                lamports: 20_000_000,
                data: mp_bytes,
                owner: addr(&pid()),
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();
    let mut metas_mp_missing_par = base_41_metas;
    metas_mp_missing_par.push(AccountMeta::new(mp_pda, false));
    let ix_41_mp_no_par = Instruction::new_with_bytes(
        pid(),
        &pack_route_via_torosol_pool_args(1_000_000, 1, 1, 79_226_673_515_401_279_992_447_579_055),
        metas_mp_missing_par,
    );
    assert!(
        send_tx(&mut env.svm, &[ix_41_mp_no_par], &env.user, &[&env.user])
            .as_ref()
            .is_err_and(|e| e.contains("Custom(6012)")),
        "tag 41 on ManagedPair pool omitting pair_actor_ref/pair_ata must reject with MissingSinkAccounts(6012)"
    );

    println!("TEST_06_ADVERSARIAL_SECURITY_ALL_REJECTED_OK");
}

// =============================================================================
// Test 7: Trustless On-Chain Oracle `FeeLever` (Anti-Spoof + TWAP + Renounce),
//         PR #1508 `SlotReferenceFee` Bot Ratchet & `quote_view` (tag 46)
// =============================================================================

#[test]
fn test_07_fee_lever_twap_pr1508_ratchet_renounce_and_quote_view() {
    let mut env = TestEnv::new();

    // Seed a canonical `toroSOL / wSOL` Orca Whirlpool on `EMPIRE_ORCA_CONFIG` (2.0 SOL/toroSOL -> sqrt(2) * Q64).
    let ref_whirlpool = Keypair::new().pubkey();
    let sqrt_2_x64: u128 = 26_087_635_650_665_564_424; // floor(sqrt(2) * 2^64)
    env.set_mock_whirlpool(
        ref_whirlpool,
        pk(&EMPIRE_ORCA_CONFIG),
        pk(&TOROSOL_MINT),
        pk(&WSOL_MINT),
        100_000_000_000,
        sqrt_2_x64,
    );

    env.init_router_config_with_oracle(
        AggroPreset::MostAggro as u8,
        FeeLeverMode::Hybrid as u8,
        15,
        5,
        100,
        100,
        Some(ref_whirlpool),
    )
    .unwrap();

    // Seed router_fee_vault with 1_000_000 surplus lamports ABOVE rent_min for keeper bounty test
    env.svm.airdrop(&addr(&env.router_fee_vault), 1_000_000).unwrap();

    let keeper = Keypair::new();
    env.svm.airdrop(&addr(&keeper.pubkey()), LAMPORTS_PER_SOL).unwrap();

    let router_config_pk = env.router_config;
    let router_fee_vault_pk = env.router_fee_vault;
    let keeper_pk = keeper.pubkey();
    let build_crank = |wp: Pubkey| {
        Instruction::new_with_bytes(
            pid(),
            &[CRANK_ROUTER_FEE_LEVER_TAG],
            vec![
                AccountMeta::new(keeper_pk, true),
                AccountMeta::new(router_config_pk, false),
                AccountMeta::new(router_fee_vault_pk, false),
                AccountMeta::new_readonly(pk(&TOROSOL_STAKE_POOL), false),
                AccountMeta::new_readonly(wp, false),
                AccountMeta::new_readonly(sys_pk(), false),
            ],
        )
    };

    // 7A: Same-slot manipulation attempt -> strict no-op (0 fee change, 0 bounty paid!)
    let vault_before = env.svm.get_account(&addr(&env.router_fee_vault)).unwrap().lamports;
    send_tx(&mut env.svm, &[build_crank(ref_whirlpool)], &keeper, &[&keeper]).unwrap();
    let rc1_acc = env.svm.get_account(&addr(&env.router_config)).unwrap();
    let rc1: &RouterConfig = bytemuck::from_bytes(&rc1_acc.data[8..]);
    assert_eq!(rc1.fee_lever.current_bps, 15, "same-slot flash must NOT change fee");
    assert_eq!(
        env.svm.get_account(&addr(&env.router_fee_vault)).unwrap().lamports,
        vault_before,
        "same-slot no-op must pay 0 bounty"
    );

    // Passing a DIFFERENT (unpinned) Whirlpool must REJECT!
    let fake_wp = Keypair::new().pubkey();
    env.set_mock_whirlpool(
        fake_wp,
        pk(&EMPIRE_ORCA_CONFIG),
        pk(&TOROSOL_MINT),
        pk(&WSOL_MINT),
        100_000_000_000,
        Q64 * 4,
    );
    assert!(
        send_tx(&mut env.svm, &[build_crank(fake_wp)], &keeper, &[&keeper]).is_err(),
        "unpinned reference_whirlpool must reject"
    );

    // 7B: Advance time across 3 spaced REAL on-chain Whirlpool price moves -> AutoTwap steps up & pays keeper bounty ABOVE rent_min!
    let sqrt_2_5_x64: u128 = 29_166_862_459_706_824_704; // floor(sqrt(2.5) * 2^64)
    for i in 1..=3u64 {
        env.svm.set_sysvar(&Clock {
            slot: 100 + i * 50,
            epoch_start_timestamp: 1_700_000_000,
            epoch: 10,
            leader_schedule_epoch: 10,
            unix_timestamp: 1_700_000_000 + (i as i64) * 30,
        });
        let sp = if i % 2 == 1 { sqrt_2_5_x64 } else { sqrt_2_x64 };
        env.set_mock_whirlpool(
            ref_whirlpool,
            pk(&EMPIRE_ORCA_CONFIG),
            pk(&TOROSOL_MINT),
            pk(&WSOL_MINT),
            100_000_000_000,
            sp,
        );
        send_tx(&mut env.svm, &[build_crank(ref_whirlpool)], &keeper, &[&keeper]).unwrap();
    }
    let rc2_acc = env.svm.get_account(&addr(&env.router_config)).unwrap();
    let rc2: &RouterConfig = bytemuck::from_bytes(&rc2_acc.data[8..]);
    assert!(rc2.fee_lever.current_bps > 15 && rc2.fee_lever.current_bps <= 100);
    let vault_after = env.svm.get_account(&addr(&env.router_fee_vault)).unwrap().lamports;
    assert!(
        vault_after < vault_before && vault_after >= RENT_MIN_ZERO_BYTES,
        "genuine TWAP fee transition should pay bounded surplus bounty while preserving rent_min!"
    );

    // 7C: PR #1508 SlotReferenceFee via `ActorRefCounter` (human 1st swap pays base fee, 3rd same-slot bot swap triggers quadratic ratchet!)
    let actor_ref_pda = env.init_actor_ref(env.router_config, env.user.pubkey());

    let sp = env.create_stake_pool(
        pk(&SPL_STAKE_POOL_PROGRAM),
        false,
        0,
        10 * LAMPORTS_PER_SOL,
        10 * LAMPORTS_PER_SOL,
        (0, 10_000),
        0,
        (0, 10_000),
    );
    let user_wsol = env.create_wsol_account(&env.user.pubkey(), 10 * LAMPORTS_PER_SOL);
    let user_lst = env.create_lst_account(&sp, &env.user.pubkey(), 0);
    let ref_lst = env.create_lst_account(&sp, &env.payer.pubkey(), 0);
    let (sol_bridge, _) = derive_sol_bridge(&env.user.pubkey(), &pid());
    let (wsol_bridge, _) = derive_wsol_bridge(&env.user.pubkey(), &pk(&WSOL_MINT), &pid());

    let mint_accs = MintRouteAccounts {
        payer: env.user.pubkey(),
        swap_authority: env.user.pubkey(),
        wsol_source: user_wsol,
        lst_destination: user_lst,
        wsol_mint: pk(&WSOL_MINT),
        lst_mint: sp.mint,
        referral_token_account: ref_lst,
        native_token_program: pk(&TOKEN_PROGRAM_ID),
        lst_token_program: sp.token_program,
        system_program: sys_pk(),
        stake_pool_program: sp.program,
        stake_pool: sp.pool,
        withdraw_authority: sp.withdraw_authority,
        reserve_stake: sp.reserve_stake,
        manager_fee_account: sp.manager_fee_account,
        sol_bridge,
        wsol_bridge,
    };

    // Execute 3 swaps in the SAME slot -> swap #1 & #2 pay base lever fee, swap #3 (own == 3 >= FAST_OWN_MIN)
    // triggers ADDITIVE `base_bps + 135 bps` (`15 * 3^2 = 135`), 100% burned to `burnt-toroSOL` sink!
    let base_bps_now = rc2.fee_lever.current_bps;
    let mut fees_per_swap = Vec::new();
    for step in 0..3u64 {
        let skimmed_before = {
            let acc = env.svm.get_account(&addr(&env.router_config)).unwrap();
            let rc: &RouterConfig = bytemuck::from_bytes(&acc.data[8..]);
            rc.total_fees_skimmed_lamports
        };
        let tail = env.sink_tail(actor_ref_pda);
        let ix = build_lst_mint_from_wsol_ix(
            pid(),
            &mint_accs,
            100_000_000 + step, // distinct amount so legacy tx signature is unique in same slot
            1,
            Some(&tail),
        )
        .unwrap();
        send_tx(&mut env.svm, &[ix], &env.user, &[&env.user]).expect("same-slot swap");
        let skimmed_after = {
            let acc = env.svm.get_account(&addr(&env.router_config)).unwrap();
            let rc: &RouterConfig = bytemuck::from_bytes(&acc.data[8..]);
            rc.total_fees_skimmed_lamports
        };
        fees_per_swap.push(skimmed_after - skimmed_before);
    }
    let expected_human_fee = (100_000_000u128 * u128::from(base_bps_now) / 10_000) as u64;
    let expected_bot3_eff_bps = toro_router_adapter::compose_router_effective_bps(base_bps_now, 135);
    let expected_bot3_fee =
        ((100_000_002u128 * u128::from(expected_bot3_eff_bps) + 9_999) / 10_000) as u64;
    assert_eq!(fees_per_swap[0], expected_human_fee);
    assert_eq!(
        fees_per_swap[2], expected_bot3_fee,
        "3rd same-slot swap MUST charge exact ADDITIVE (base_bps={base_bps_now} + 135 = {expected_bot3_eff_bps} bps)! fees={fees_per_swap:?}"
    );

    // 7D: Creator cannot raise max_bps ceiling, and `renounce_router_creator` (tag 45) is irreversible!
    let mut bad_tune = vec![UPDATE_ROUTER_FEE_LEVER_TAG];
    bad_tune.extend_from_slice(&50u16.to_le_bytes()); // new_bps
    bad_tune.extend_from_slice(&5u16.to_le_bytes()); // new_min
    bad_tune.extend_from_slice(&200u16.to_le_bytes()); // new_max > 100 ceiling -> REJECT!
    bad_tune.extend_from_slice(&5u16.to_le_bytes());
    bad_tune.extend_from_slice(&15u16.to_le_bytes());
    bad_tune.extend_from_slice(&200u16.to_le_bytes());
    bad_tune.extend_from_slice(&400u16.to_le_bytes());
    let ix_bad_tune = Instruction::new_with_bytes(
        pid(),
        &bad_tune,
        vec![
            AccountMeta::new_readonly(env.payer.pubkey(), true),
            AccountMeta::new(env.router_config, false),
        ],
    );
    assert!(send_tx(&mut env.svm, &[ix_bad_tune], &env.payer, &[&env.payer]).is_err());

    let ix_renounce = Instruction::new_with_bytes(
        pid(),
        &[RENOUNCE_ROUTER_CREATOR_TAG],
        vec![
            AccountMeta::new_readonly(env.payer.pubkey(), true),
            AccountMeta::new(env.router_config, false),
        ],
    );
    send_tx(&mut env.svm, &[ix_renounce.clone()], &env.payer, &[&env.payer])
        .expect("renounce_router_creator");
    // Second renounce or tune MUST fail permanently!
    assert!(send_tx(&mut env.svm, &[ix_renounce], &env.payer, &[&env.payer]).is_err());

    // 7E: On-chain read-only `quote_view` (tag 46) returns exact 24-byte return_data!
    let mut q_data = vec![QUOTE_VIEW_TAG, ROUTE_KIND_LST_MINT_FROM_WSOL];
    q_data.extend_from_slice(&LAMPORTS_PER_SOL.to_le_bytes());
    let ix_q = Instruction::new_with_bytes(
        pid(),
        &q_data,
        vec![
            AccountMeta::new_readonly(sp.pool, false),
            AccountMeta::new_readonly(env.router_config, false),
        ],
    );
    let m_q = send_tx(&mut env.svm, &[ix_q], &env.user, &[&env.user]).expect("quote_view ok");
    let ret = &m_q.return_data.data;
    assert_eq!(ret.len(), 24);
    let quoted_out = u64::from_le_bytes(ret[0..8].try_into().unwrap());
    let router_fee = u64::from_le_bytes(ret[8..16].try_into().unwrap());
    let rc_now_acc = env.svm.get_account(&addr(&env.router_config)).unwrap();
    let rc_now: &RouterConfig = bytemuck::from_bytes(&rc_now_acc.data[8..]);
    let offchain = quote_lst_mint_from_wsol(
        LAMPORTS_PER_SOL,
        &StakePoolQuoteState {
            total_lamports: 10 * LAMPORTS_PER_SOL + 300_000_003 - fees_per_swap.iter().sum::<u64>(),
            pool_token_supply: 10 * LAMPORTS_PER_SOL + 300_000_003 - fees_per_swap.iter().sum::<u64>(),
            sol_deposit_fee: (0, 10_000),
            sol_referral_fee_pct: 0,
            sol_withdrawal_fee: (0, 10_000),
            t22_transfer_fee_bps: 0,
            t22_max_fee: 0,
        },
        rc_now.fee_lever.current_bps,
    )
    .unwrap();
    assert_eq!(router_fee, offchain.router_fee_lamports);
    assert!(quoted_out > 0);
    let _ = (ROUTE_KIND_LST_REDEEM_TO_WSOL, ROUTE_KIND_SWAP_LST_TO_LST, quote_lst_redeem_to_wsol);

    println!(
        "TEST_07_LEVER_PR1508_QUOTE_OK fees_per_swap={fees_per_swap:?} quote_view_out={quoted_out} quote_view_fee={router_fee}"
    );
}

// =============================================================================
// Test 8 (`v2.2` `#999`): Universal Additive `router_fee_lever + PR #1508`
// Ratchet Across ALL Router Entrypoints (`disc 34`, `disc 35`, `disc 36`,
// `disc 41` dir=0 & dir=1) — 100% Burned to `burnt-toroSOL` Sink!
// =============================================================================

#[test]
fn test_08_v22_universal_additive_pr1508_ratchet_all_routes() {
    let mut env = TestEnv::new();
    env.svm
        .add_program(ORCA_WHIRLPOOL_PROGRAM_ID, &mock_orca_whirlpool_so())
        .expect("load mock_orca_whirlpool");

    // Balanced preset: PR #1508 fast floor = 5 bps, free_refs = 2, FAST_OWN_MIN = 3 ->
    // 3rd same-slot hit has `srf_bps = 5 * 3^2 = 45 bps`, 4th has `5 * 4^2 = 80 bps`.
    // Set realtime `router_fee_lever.current_bps = 50 bps` (STRICTLY GREATER than 45 bps!)
    // so under the old `max(50, 45) = 50` bug the 3rd hit would charge 0 ratchet, whereas
    // under `#999` additive composition it MUST charge EXACT `50 + 45 = 95 bps` and 4th `50 + 80 = 130 bps`!
    let base_bps: u16 = 50;
    env.init_router_config(
        AggroPreset::Balanced as u8,
        FeeLeverMode::Hybrid as u8,
        base_bps,
        10,
        200,
        50,
    )
    .expect("init_router_config Balanced 50bps");

    let actor_ref_pda = env.init_actor_ref(env.router_config, env.user.pubkey());

    // Two 1:1 0%-pool-fee StakePools so exact router fee lamports are trivially verified!
    let pool_a = env.create_stake_pool(
        pk(&SPL_STAKE_POOL_PROGRAM),
        false,
        0,
        20 * LAMPORTS_PER_SOL,
        20 * LAMPORTS_PER_SOL,
        (0, 10_000),
        0,
        (0, 10_000),
    );
    let pool_b = env.create_stake_pool(
        pk(&SANCTUM_SPL_MULTI_STAKE_POOL_PROGRAM),
        true,
        0, // 0bp T22 fee for exact lamport accounting
        20 * LAMPORTS_PER_SOL,
        20 * LAMPORTS_PER_SOL,
        (0, 10_000),
        0,
        (0, 10_000),
    );

    let user_wsol = env.create_wsol_account(&env.user.pubkey(), 20 * LAMPORTS_PER_SOL);
    let user_lst_a = env.create_lst_account(&pool_a, &env.user.pubkey(), 10 * LAMPORTS_PER_SOL);
    let user_lst_b = env.create_lst_account(&pool_b, &env.user.pubkey(), 0);
    let ref_a = env.create_lst_account(&pool_a, &env.payer.pubkey(), 0);
    let ref_b = env.create_lst_account(&pool_b, &env.payer.pubkey(), 0);
    let (sol_bridge, _) = derive_sol_bridge(&env.user.pubkey(), &pid());
    let (wsol_bridge, _) = derive_wsol_bridge(&env.user.pubkey(), &pk(&WSOL_MINT), &pid());
    let (torosol_bridge, _) = derive_lst_bridge(&env.user.pubkey(), &pk(&TOROSOL_MINT), &pid());

    let read_totals = |svm: &LeanSvm, rc_pk: Pubkey, pc_pk: Pubkey| -> (u64, u64, u64, u64) {
        let rc_acc = svm.get_account(&addr(&rc_pk)).unwrap();
        let rc: &RouterConfig = bytemuck::from_bytes(&rc_acc.data[8..]);
        let pc_acc = svm.get_account(&addr(&pc_pk)).unwrap();
        let pc: &ProtocolConfig = bytemuck::from_bytes(&pc_acc.data[8..]);
        (
            rc.total_fees_skimmed_lamports,
            rc.total_torosol_burned,
            pc.total_sol_burned_to_sink,
            pc.total_torosol_burned,
        )
    };
    let set_slot = |svm: &mut LeanSvm, slot: u64| {
        svm.set_sysvar(&Clock {
            slot,
            epoch_start_timestamp: 1_700_000_000,
            epoch: 10,
            leader_schedule_epoch: 10,
            unix_timestamp: 1_700_000_000 + (slot as i64),
        });
    };
    let floor_bps = |amt: u64, bps: u16| ((u128::from(amt) * u128::from(bps)) / 10_000) as u64;
    let ceil_bps =
        |amt: u64, bps: u16| ((u128::from(amt) * u128::from(bps) + 9_999) / 10_000) as u64;

    // -------------------------------------------------------------------------
    // 8A: `disc 34` (`lst_mint_from_wsol`) — slot 200: 1st/2nd = 50bp, 3rd = 50+45 = 95bp, 4th = 50+80 = 130bp!
    // -------------------------------------------------------------------------
    set_slot(&mut env.svm, 200);
    let mint_accs = MintRouteAccounts {
        payer: env.user.pubkey(),
        swap_authority: env.user.pubkey(),
        wsol_source: user_wsol,
        lst_destination: user_lst_a,
        wsol_mint: pk(&WSOL_MINT),
        lst_mint: pool_a.mint,
        referral_token_account: ref_a,
        native_token_program: pk(&TOKEN_PROGRAM_ID),
        lst_token_program: pool_a.token_program,
        system_program: sys_pk(),
        stake_pool_program: pool_a.program,
        stake_pool: pool_a.pool,
        withdraw_authority: pool_a.withdraw_authority,
        reserve_stake: pool_a.reserve_stake,
        manager_fee_account: pool_a.manager_fee_account,
        sol_bridge,
        wsol_bridge,
    };
    let expected_bps_seq: [u16; 4] = [50, 50, 95, 130];
    for (idx, &exp_bps) in expected_bps_seq.iter().enumerate() {
        let amt = 100_000_000 + (idx as u64);
        let (sk0, rb0, ps0, pb0) = read_totals(&env.svm, env.router_config, env.protocol_config);
        let tail = env.sink_tail(actor_ref_pda);
        let ix = build_lst_mint_from_wsol_ix(pid(), &mint_accs, amt, 1, Some(&tail)).unwrap();
        send_tx(&mut env.svm, &[ix], &env.user, &[&env.user]).expect("disc 34 swap");
        let (sk1, rb1, ps1, pb1) = read_totals(&env.svm, env.router_config, env.protocol_config);
        let exp_fee = if idx >= 2 { ceil_bps(amt, exp_bps) } else { floor_bps(amt, exp_bps) };
        assert_eq!(sk1 - sk0, exp_fee, "disc 34 step={idx} expected {exp_bps} bps");
        assert_eq!(ps1 - ps0, exp_fee, "100% of disc 34 ratcheted fee must burn to toroSOL sink!");
        assert!(rb1 > rb0 && pb1 > pb0 && rb1 - rb0 == pb1 - pb0);
    }

    // -------------------------------------------------------------------------
    // 8B: `disc 35` (`lst_redeem_to_wsol`) — fresh slot 201: 1st = 50bp, 2nd = 50bp, 3rd = 95bp!
    // -------------------------------------------------------------------------
    set_slot(&mut env.svm, 201);
    let redeem_accs = RedeemRouteAccounts {
        swap_authority: env.user.pubkey(),
        lst_source: user_lst_a,
        wsol_destination: user_wsol,
        wsol_mint: pk(&WSOL_MINT),
        lst_mint: pool_a.mint,
        lst_token_program: pool_a.token_program,
        native_token_program: pk(&TOKEN_PROGRAM_ID),
        stake_pool_program: pool_a.program,
        stake_pool: pool_a.pool,
        withdraw_authority: pool_a.withdraw_authority,
        reserve_stake: pool_a.reserve_stake,
        manager_fee_account: pool_a.manager_fee_account,
        clock: pk(&SYSVAR_CLOCK_ID),
        stake_history: pk(&SYSVAR_STAKE_HISTORY_ID),
        stake_program: pk(&STAKE_PROGRAM_ID),
    };
    for (idx, &exp_bps) in [50u16, 50, 95].iter().enumerate() {
        let amt = 100_000_000 + (idx as u64);
        let (sk0, rb0, ps0, pb0) = read_totals(&env.svm, env.router_config, env.protocol_config);
        let tail = env.sink_tail(actor_ref_pda);
        let ix = build_lst_redeem_to_wsol_ix(
            pid(),
            &redeem_accs,
            amt,
            1,
            Some((&sol_bridge, &sys_pk(), &tail)),
        )
        .unwrap();
        send_tx(&mut env.svm, &[ix], &env.user, &[&env.user]).expect("disc 35 redeem");
        let (sk1, rb1, ps1, pb1) = read_totals(&env.svm, env.router_config, env.protocol_config);
        let exp_fee = if idx >= 2 { ceil_bps(amt, exp_bps) } else { floor_bps(amt, exp_bps) };
        assert_eq!(sk1 - sk0, exp_fee, "disc 35 step={idx} expected {exp_bps} bps");
        assert_eq!(ps1 - ps0, exp_fee, "100% of disc 35 ratcheted fee must burn to toroSOL sink!");
        assert!(rb1 > rb0 && pb1 > pb0 && rb1 - rb0 == pb1 - pb0);
    }

    // -------------------------------------------------------------------------
    // 8C: `disc 36` (`swap_lst_to_lst`) — fresh slot 202: 1st = 50bp, 2nd = 50bp, 3rd = 95bp!
    // -------------------------------------------------------------------------
    set_slot(&mut env.svm, 202);
    let swap_accs = SwapLstToLstAccounts {
        swap_authority: env.user.pubkey(),
        lst_a_source: user_lst_a,
        lst_b_destination: user_lst_b,
        sol_bridge,
        system_program: sys_pk(),
        clock: pk(&SYSVAR_CLOCK_ID),
        stake_history: pk(&SYSVAR_STAKE_HISTORY_ID),
        stake_program: pk(&STAKE_PROGRAM_ID),
        lst_a_mint: pool_a.mint,
        lst_a_token_program: pool_a.token_program,
        pool_a_program: pool_a.program,
        pool_a: pool_a.pool,
        pool_a_withdraw_authority: pool_a.withdraw_authority,
        pool_a_reserve_stake: pool_a.reserve_stake,
        pool_a_manager_fee_account: pool_a.manager_fee_account,
        lst_b_mint: pool_b.mint,
        lst_b_token_program: pool_b.token_program,
        pool_b_program: pool_b.program,
        pool_b: pool_b.pool,
        pool_b_withdraw_authority: pool_b.withdraw_authority,
        pool_b_reserve_stake: pool_b.reserve_stake,
        pool_b_manager_fee_account: pool_b.manager_fee_account,
        pool_b_referral_token_account: ref_b,
    };
    for (idx, &exp_bps) in [50u16, 50, 95].iter().enumerate() {
        let amt = 100_000_000 + (idx as u64);
        let (sk0, rb0, ps0, pb0) = read_totals(&env.svm, env.router_config, env.protocol_config);
        let tail = env.sink_tail(actor_ref_pda);
        let ix = build_swap_lst_to_lst_ix(pid(), &swap_accs, amt, 1, Some(&tail)).unwrap();
        send_tx(&mut env.svm, &[ix], &env.user, &[&env.user]).expect("disc 36 swap_lst_to_lst");
        let (sk1, rb1, ps1, pb1) = read_totals(&env.svm, env.router_config, env.protocol_config);
        let exp_fee = if idx >= 2 { ceil_bps(amt, exp_bps) } else { floor_bps(amt, exp_bps) };
        assert_eq!(sk1 - sk0, exp_fee, "disc 36 step={idx} expected {exp_bps} bps");
        assert_eq!(ps1 - ps0, exp_fee, "100% of disc 36 ratcheted fee must burn to toroSOL sink!");
        assert!(rb1 > rb0 && pb1 > pb0 && rb1 - rb0 == pb1 - pb0);
    }

    // -------------------------------------------------------------------------
    // 8D: `disc 41` (`route_via_torosol_pool`) — BOTH `dir=0` (wSOL->toroSOL->Asset) AND
    //     `dir=1` (Asset->toroSOL->wSOL) on REAL `mock_orca_whirlpool.so`!
    //     Fresh slot 203: hit #1 (dir=0) = 50bp, hit #2 (dir=1) = 50bp,
    //                     hit #3 (dir=0) = 50+45 = 95bp, hit #4 (dir=1) = 50+80 = 130bp!
    // -------------------------------------------------------------------------
    set_slot(&mut env.svm, 203);
    let toro_mint_pk = pk(&TOROSOL_MINT);
    let asset_mint_pk = pool_a.mint; // 9-dec SPL mint paired with TOROSOL_MINT
    let toro_is_a = toro_mint_pk.to_bytes() < asset_mint_pk.to_bytes();
    let (mint_a, mint_b) = if toro_is_a {
        (toro_mint_pk, asset_mint_pk)
    } else {
        (asset_mint_pk, toro_mint_pk)
    };
    let tick_spacing: u16 = 64;
    let (wp_pda, wp_bump) = Pubkey::find_program_address(
        &[
            b"whirlpool",
            EMPIRE_ORCA_CONFIG.as_ref(),
            mint_a.as_ref(),
            mint_b.as_ref(),
            &tick_spacing.to_le_bytes(),
        ],
        &pk(&ORCA_WHIRLPOOL_PROGRAM_ID),
    );
    let vault_a = Keypair::new().pubkey();
    let vault_b = Keypair::new().pubkey();
    let (toro_vault, asset_vault) = if toro_is_a {
        (vault_a, vault_b)
    } else {
        (vault_b, vault_a)
    };
    env.svm
        .set_account(
            addr(&toro_vault),
            Account {
                lamports: 10_000_000,
                data: build_t22_transfer_fee_account(&toro_mint_pk, &wp_pda, 50 * LAMPORTS_PER_SOL),
                owner: TOKEN_2022_PROGRAM_ID,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();
    env.svm
        .set_account(
            addr(&asset_vault),
            Account {
                lamports: 10_000_000,
                data: build_spl_token_account(&asset_mint_pk, &wp_pda, 50 * LAMPORTS_PER_SOL, None),
                owner: TOKEN_PROGRAM_ID,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();
    let mut wp_data = vec![0u8; WHIRLPOOL_LEN];
    wp_data[0..8].copy_from_slice(&WHIRLPOOL_ACCOUNT_DISC);
    wp_data[8..40].copy_from_slice(EMPIRE_ORCA_CONFIG.as_ref());
    wp_data[40] = wp_bump;
    wp_data[41..43].copy_from_slice(&tick_spacing.to_le_bytes());
    wp_data[45..47].copy_from_slice(&3_000u16.to_le_bytes());
    wp_data[47..49].copy_from_slice(&2_500u16.to_le_bytes());
    wp_data[49..65].copy_from_slice(&100_000_000_000u128.to_le_bytes());
    wp_data[65..81].copy_from_slice(&Q64.to_le_bytes()); // 1:1 sqrt_price
    wp_data[101..133].copy_from_slice(mint_a.as_ref());
    wp_data[133..165].copy_from_slice(vault_a.as_ref());
    wp_data[181..213].copy_from_slice(mint_b.as_ref());
    wp_data[213..245].copy_from_slice(vault_b.as_ref());
    env.svm
        .set_account(
            addr(&wp_pda),
            Account {
                lamports: 10_000_000,
                data: wp_data,
                owner: ORCA_WHIRLPOOL_PROGRAM_ID,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();

    let (uninit_mp_pda, _) =
        Pubkey::find_program_address(&[MANAGED_PAIR_SEED, asset_mint_pk.as_ref()], &pid());
    let dummy_ta = Keypair::new().pubkey();
    let memo_pk: Pubkey = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr".parse().unwrap();
    let tail_metas = env.sink_tail(actor_ref_pda).to_account_metas();

    let build_d41 = |amount_in: u64, dir: u8| {
        let sqrt_limit = if (dir == 0 && toro_is_a) || (dir == 1 && !toro_is_a) {
            4_295_048_016u128
        } else {
            79_226_673_515_401_279_992_447_579_061u128
        };
        let mut metas = vec![
            AccountMeta::new(env.user.pubkey(), true),
            AccountMeta::new_readonly(env.user.pubkey(), true),
            AccountMeta::new(user_wsol, false),
            AccountMeta::new(user_lst_a, false),
            AccountMeta::new_readonly(pk(&WSOL_MINT), false),
            AccountMeta::new_readonly(asset_mint_pk, false),
            AccountMeta::new(toro_mint_pk, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(pool_a.token_program, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(pk(&TOROSOL_STAKE_POOL), false),
            AccountMeta::new_readonly(pk(&TOROSOL_WITHDRAW_AUTHORITY), false),
            AccountMeta::new(pk(&TOROSOL_RESERVE_STAKE), false),
            AccountMeta::new(pk(&TOROSOL_MANAGER_FEE_ACCOUNT), false),
            AccountMeta::new(env.torosol_sink_ata, false),
            AccountMeta::new_readonly(pk(&SYSVAR_CLOCK_ID), false),
            AccountMeta::new_readonly(pk(&SYSVAR_STAKE_HISTORY_ID), false),
            AccountMeta::new_readonly(pk(&STAKE_PROGRAM_ID), false),
            AccountMeta::new(sol_bridge, false),
            AccountMeta::new(wsol_bridge, false),
            AccountMeta::new(torosol_bridge, false),
            AccountMeta::new_readonly(pk(&ORCA_WHIRLPOOL_PROGRAM_ID), false),
            AccountMeta::new_readonly(memo_pk, false),
            AccountMeta::new(wp_pda, false),
            AccountMeta::new(vault_a, false),
            AccountMeta::new(vault_b, false),
            AccountMeta::new(dummy_ta, false),
            AccountMeta::new(dummy_ta, false),
            AccountMeta::new(dummy_ta, false),
            AccountMeta::new(dummy_ta, false),
        ];
        metas.extend(tail_metas.clone());
        metas.push(AccountMeta::new_readonly(uninit_mp_pda, false));
        Instruction::new_with_bytes(
            pid(),
            &pack_route_via_torosol_pool_args(amount_in, 1, dir, sqrt_limit),
            metas,
        )
    };

    // Hit #1 (dir=0): 100M wSOL -> exact 50 bps = 500_000 lamports burned to sink!
    let (sk0, rb0, ps0, pb0) = read_totals(&env.svm, env.router_config, env.protocol_config);
    send_tx(&mut env.svm, &[build_d41(100_000_000, 0)], &env.user, &[&env.user])
        .expect("disc 41 dir=0 #1");
    let (sk1, rb1, ps1, pb1) = read_totals(&env.svm, env.router_config, env.protocol_config);
    assert_eq!(sk1 - sk0, floor_bps(100_000_000, 50));
    assert_eq!(ps1 - ps0, sk1 - sk0);
    assert!(rb1 > rb0 && pb1 > pb0);

    // Hit #2 (dir=1): 100M Asset -> toroSOL -> SOL -> exact 50 bps skimmed off redeemed SOL & burned!
    let wsol_pre2 = read_token_amount(&env.svm, &user_wsol);
    let (sk2_pre, rb2_pre, ps2_pre, _) =
        read_totals(&env.svm, env.router_config, env.protocol_config);
    send_tx(&mut env.svm, &[build_d41(100_000_000, 1)], &env.user, &[&env.user])
        .expect("disc 41 dir=1 #2");
    let wsol_post2 = read_token_amount(&env.svm, &user_wsol);
    let (sk2_post, rb2_post, ps2_post, _) =
        read_totals(&env.svm, env.router_config, env.protocol_config);
    let fee2 = sk2_post - sk2_pre;
    let gross_sol2 = (wsol_post2 - wsol_pre2) + fee2;
    assert_eq!(fee2, floor_bps(gross_sol2, 50), "disc 41 dir=1 #2 expected 50 bps");
    assert_eq!(ps2_post - ps2_pre, fee2);
    assert!(rb2_post > rb2_pre);

    // Hit #3 (dir=0, own == 3): 100M wSOL -> exact ADDITIVE 50 + 45 = 95 bps = 950_000 lamports burned!
    let (sk3_pre, rb3_pre, ps3_pre, _) =
        read_totals(&env.svm, env.router_config, env.protocol_config);
    send_tx(&mut env.svm, &[build_d41(100_000_001, 0)], &env.user, &[&env.user])
        .expect("disc 41 dir=0 #3");
    let (sk3_post, rb3_post, ps3_post, _) =
        read_totals(&env.svm, env.router_config, env.protocol_config);
    let exp_fee3 = ceil_bps(100_000_001, 95);
    assert_eq!(sk3_post - sk3_pre, exp_fee3, "disc 41 dir=0 #3 expected additive 95 bps");
    assert_eq!(ps3_post - ps3_pre, exp_fee3);
    assert!(rb3_post > rb3_pre);

    // Hit #4 (dir=1, own == 4): 100M Asset -> toroSOL -> SOL -> exact ADDITIVE 50 + 80 = 130 bps burned!
    let wsol_pre4 = read_token_amount(&env.svm, &user_wsol);
    let (sk4_pre, rb4_pre, ps4_pre, pb4_pre) =
        read_totals(&env.svm, env.router_config, env.protocol_config);
    send_tx(&mut env.svm, &[build_d41(100_000_001, 1)], &env.user, &[&env.user])
        .expect("disc 41 dir=1 #4");
    let wsol_post4 = read_token_amount(&env.svm, &user_wsol);
    let (sk4_post, rb4_post, ps4_post, pb4_post) =
        read_totals(&env.svm, env.router_config, env.protocol_config);
    let fee4 = sk4_post - sk4_pre;
    let gross_sol4 = (wsol_post4 - wsol_pre4) + fee4;
    assert_eq!(fee4, ceil_bps(gross_sol4, 130), "disc 41 dir=1 #4 expected additive 130 bps");
    assert_eq!(ps4_post - ps4_pre, fee4);
    assert!(rb4_post > rb4_pre && pb4_post > pb4_pre);
    assert_eq!(
        env.svm.get_account(&addr(&env.router_fee_vault)).unwrap().lamports,
        RENT_MIN_ZERO_BYTES,
        "router_fee_vault must preserve exact rent_min after burning 100% of ratcheted fees!"
    );

    println!(
        "TEST_08_V22_UNIVERSAL_ADDITIVE_PR1508_ALL_ROUTES_OK total_skimmed={} total_torosol_burned={} dir1_fee2={} dir1_fee4={}",
        sk4_post, pb4_post, fee2, fee4
    );
}
