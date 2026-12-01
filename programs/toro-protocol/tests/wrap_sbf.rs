//! End-to-end Anchor v2 SBF test suite for `toro-wrap` (`programs/toro-protocol/src/wrap.rs`)
//! executing the real compiled `toro_protocol.so`, real `spl_token-3.5.0.so`, and real
//! `spl_token_2022-11.0.0.so` inside Toly's **`lean-svm-jit`** (`JitMode::OnTheFly`)
//! + Agave `litesvm` parity verification!
//!
//! Proves all `#700`, `#705`, `#706`, `#707`, `#709`, `#720`, `#722`, `#730` invariants:
//! 1. Permissionless `create_wrapped_mint` for BOTH legacy SPL (`Tokenkeg`) AND Token-2022
//!    transfer-fee underlying mints (auto-sized escrow/treasury, DEX-safe `{TransferFeeConfig}`
//!    mint, `freeze_authority = None`, `mint_authority = withdraw_withheld_authority = vault_pda`).
//! 2. Exact PR #694 math: 1:1 parity before burns, anti-inflation `min_initial_wrap` guard,
//!    strict monotonic `escrow / wrapped_supply` floor appreciation after transfer-fee
//!    harvest + burn, rounding ALWAYS favoring remaining holders, zero-out rejection, and
//!    bounded `wrap_referral_bps` never diluting floor!
//! 3. Underlying Token-2022 transfer-fee safety: `wrap` measures exact `escrow_after - escrow_before`,
//!    `unwrap` enforces `min_unwrapped_out` against exact `recipient_after - recipient_before`!
//! 4. Permanent `burnt-toroSOL` sink accounting across ALL paths:
//!    - Optional launch fee burn (`create_wrapped_mint`)
//!    - Direct zero-fee `toroSOL` burn from escrow (`crank_harvest_and_burn` on `TOROSOL_MINT`)
//!    - Permissionless self-calibrating Dutch auction (`buy_protocol_fees_with_torosol` for ANY SPL/T22!)
//! 5. Unified `FeeLever` (`CreatorSet`/`AutoTwap`/`Hybrid` + `AggroPreset`), creator bounded override,
//!    irreversible `renounce_wrap_creator`, and PR #1508 `SlotReferenceFee` quadratic repetition ratchet
//!    (casual human = 0 fee, 3rd same-slot bot wrap pays quadratically -> boosts holder floor)!

use {
    anchor_lang::InstructionData,
    lean_svm_jit::{JitMode, LiteSVM as LeanSvm},
    litesvm::LiteSVM as AgaveLiteSvm,
    solana_account::Account,
    solana_address::Address,
    solana_instruction::{AccountMeta, Instruction},
    solana_keypair::Keypair,
    solana_message::{Message, VersionedMessage},
    solana_pubkey::Pubkey,
    solana_signer::Signer,
    solana_transaction::versioned::VersionedTransaction,
    std::path::PathBuf,
    toro_common::{
        AggroPreset, FeeLeverMode, ParsedMint, ParsedStakePool, ParsedTokenAccount,
        T22_TLV_START, TOKEN_2022_PROGRAM_ID, TOKEN_PROGRAM_ID, TOROSOL_MANAGER_FEE_ACCOUNT,
        TOROSOL_MINT, TOROSOL_RESERVE_STAKE, TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM,
        TOROSOL_VALIDATOR_LIST, TOROSOL_WITHDRAW_AUTHORITY, TOROSOL_WITHDRAW_BUMP, WSOL_MINT,
    },
    toro_protocol::{
        instruction as toro_ix,
        liq_manager::ManagedPair,
        state::{
            ActorRefCounter, ProtocolConfig, ACTOR_REF_SEED, MANAGED_PAIR_SEED,
            PROTOCOL_CONFIG_SEED, WRAP_ESCROW_SEED, WRAP_FEE_VAULT_SEED, WRAP_MINT_SEED,
            WRAP_TREASURY_SEED, WRAP_VAULT_SEED,
        },
        wrap::{
            CreateWrappedMintParams, CreatorSetWrapLeversParams, WrapVault,
            T22_ACCOUNT_TRANSFER_FEE_HOOK_LEN, T22_ACCOUNT_TRANSFER_FEE_LEN,
            T22_MINT_TRANSFER_FEE_HOOK_LEN, T22_MINT_TRANSFER_FEE_LEN, WRAP_FEE_FLAG_AUTO_STEP,
            WRAP_FEE_FLAG_ENABLED, WRAP_SOL_BRIDGE_SEED, WRAP_WSOL_UNWRAP_SEED,
        },
    },
};

const SYSTEM_PROGRAM_PK: Pubkey = Pubkey::from_str_const("11111111111111111111111111111111");
const TOKEN_PROGRAM_PK: Pubkey =
    Pubkey::from_str_const("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
const TOKEN_2022_PK: Pubkey =
    Pubkey::from_str_const("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");
const TORO_PROTOCOL_PK: Pubkey =
    Pubkey::from_str_const("toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG");
const TOROSOL_MINT_PK: Pubkey =
    Pubkey::from_str_const("Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt");

fn so_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/deploy/toro_protocol.so")
}

fn addr(pk: &Pubkey) -> Address {
    Address::new_from_array(pk.to_bytes())
}

fn extract_elf_from_agave(agave: &AgaveLiteSvm, program_id: &Pubkey) -> Vec<u8> {
    let acc = agave
        .get_account(program_id)
        .expect("builtin program exists in litesvm");
    if acc.owner.to_string() == "BPFLoaderUpgradeab1e11111111111111111111111" {
        let pd_bytes: [u8; 32] = acc.data[4..36].try_into().unwrap();
        let pd_pk = Pubkey::new_from_array(pd_bytes);
        let pd_acc = agave.get_account(&pd_pk).expect("programdata exists");
        pd_acc.data[45..].to_vec()
    } else {
        acc.data.clone()
    }
}

/// Boots `lean-svm-jit` loaded with REAL `toro_protocol.so`, `spl_token`, and `spl_token_2022`.
fn setup_lean_svm() -> LeanSvm {
    let toro_so = std::fs::read(so_path()).expect(
        "run `cargo build-sbf --tools-version v1.57 --manifest-path programs/toro-protocol/Cargo.toml` first",
    );
    let agave = AgaveLiteSvm::new();
    let spl_token_so = extract_elf_from_agave(&agave, &TOKEN_PROGRAM_PK);
    let spl_t22_so = extract_elf_from_agave(&agave, &TOKEN_2022_PK);

    let mut svm = LeanSvm::new()
        .with_jit_mode(JitMode::OnTheFly)
        .with_compute_budget(1_400_000);
    svm.add_program(addr(&TOKEN_PROGRAM_PK), &spl_token_so)
        .expect("add spl-token");
    svm.add_program(addr(&TOKEN_2022_PK), &spl_t22_so)
        .expect("add spl-token-2022");
    svm.add_program(addr(&TORO_PROTOCOL_PK), &toro_so)
        .expect("add toro-protocol");

    // Set deterministic non-zero clock timestamp & slot for TWAP / auction / PR #1508 tests
    svm.engine.clock.unix_timestamp = 1_700_000_000;
    svm.engine.clock.epoch = 10;
    svm.warp_to_slot(1_000);
    svm
}

fn pk(a: &Address) -> Pubkey {
    Pubkey::new_from_array(a.to_bytes())
}

fn mock_stake_pool_so() -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/mock-stake-pool/target/deploy/mock_stake_pool.so"),
    )
    .expect("mock_stake_pool.so exists")
}

/// Counts `Program data:` Anchor event emissions in `lean-svm-jit` `meta.logs`.
/// (Every handler invokes BOTH `emit!` and `emit_cpi!` using the verified `event_authority` PDA.)
fn count_emit_cpi_events(meta: &lean_svm_jit::TransactionMetadata) -> usize {
    meta.logs
        .iter()
        .filter(|l| l.starts_with("Program data: "))
        .count()
}

fn send_ix(
    svm: &mut LeanSvm,
    payer: &Keypair,
    signers: &[&Keypair],
    ixs: &[Instruction],
) -> Result<lean_svm_jit::TransactionMetadata, String> {
    svm.expire_blockhash();
    let msg = Message::new_with_blockhash(ixs, Some(&payer.pubkey()), &svm.latest_blockhash());
    let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), signers)
        .map_err(|e| format!("sign err: {e:?}"))?;
    let wire_len = 1 + 64 * tx.signatures.len() + tx.message.serialize().len();
    assert!(
        wire_len <= 4_096,
        "single-tx wire budget exceeded: {wire_len} > 4096"
    );
    svm.send_transaction(tx).map_err(|e| format!("{e:?}"))
}

// --- Raw System / SPL Token / Token-2022 Instruction Builders ---

fn ix_system_create_account(
    payer: Pubkey,
    new_account: Pubkey,
    lamports: u64,
    space: u64,
    owner: Pubkey,
) -> Instruction {
    let mut data = Vec::with_capacity(52);
    data.extend_from_slice(&0u32.to_le_bytes()); // CreateAccount
    data.extend_from_slice(&lamports.to_le_bytes());
    data.extend_from_slice(&space.to_le_bytes());
    data.extend_from_slice(owner.as_ref());
    Instruction::new_with_bytes(
        SYSTEM_PROGRAM_PK,
        &data,
        vec![
            AccountMeta::new(payer, true),
            AccountMeta::new(new_account, true),
        ],
    )
}

fn ix_init_mint2(
    token_program: Pubkey,
    mint: Pubkey,
    decimals: u8,
    mint_authority: Pubkey,
) -> Instruction {
    let mut data = vec![20u8, decimals];
    data.extend_from_slice(mint_authority.as_ref());
    data.push(0u8); // freeze_authority = None
    Instruction::new_with_bytes(token_program, &data, vec![AccountMeta::new(mint, false)])
}

fn ix_sync_native(account: Pubkey) -> Instruction {
    Instruction::new_with_bytes(TOKEN_PROGRAM_PK, &[17u8], vec![AccountMeta::new(account, false)])
}

fn ix_system_transfer(from: Pubkey, to: Pubkey, lamports: u64) -> Instruction {
    let mut data = Vec::with_capacity(12);
    data.extend_from_slice(&2u32.to_le_bytes());
    data.extend_from_slice(&lamports.to_le_bytes());
    Instruction::new_with_bytes(
        SYSTEM_PROGRAM_PK,
        &data,
        vec![AccountMeta::new(from, true), AccountMeta::new(to, false)],
    )
}

fn ix_init_account3(
    token_program: Pubkey,
    account: Pubkey,
    mint: Pubkey,
    owner: Pubkey,
) -> Instruction {
    let mut data = vec![18u8];
    data.extend_from_slice(owner.as_ref());
    Instruction::new_with_bytes(
        token_program,
        &data,
        vec![
            AccountMeta::new(account, false),
            AccountMeta::new_readonly(mint, false),
        ],
    )
}

fn ix_mint_to(
    token_program: Pubkey,
    mint: Pubkey,
    dest: Pubkey,
    authority: Pubkey,
    amount: u64,
) -> Instruction {
    let mut data = vec![7u8];
    data.extend_from_slice(&amount.to_le_bytes());
    Instruction::new_with_bytes(
        token_program,
        &data,
        vec![
            AccountMeta::new(mint, false),
            AccountMeta::new(dest, false),
            AccountMeta::new_readonly(authority, true),
        ],
    )
}

fn ix_transfer_checked(
    token_program: Pubkey,
    source: Pubkey,
    mint: Pubkey,
    dest: Pubkey,
    authority: Pubkey,
    amount: u64,
    decimals: u8,
) -> Instruction {
    let mut data = vec![12u8];
    data.extend_from_slice(&amount.to_le_bytes());
    data.push(decimals);
    Instruction::new_with_bytes(
        token_program,
        &data,
        vec![
            AccountMeta::new(source, false),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new(dest, false),
            AccountMeta::new_readonly(authority, true),
        ],
    )
}

fn create_spl_mint(svm: &mut LeanSvm, payer: &Keypair, decimals: u8) -> Keypair {
    let mint = Keypair::new();
    let ixs = [
        ix_system_create_account(payer.pubkey(), mint.pubkey(), 10_000_000, 82, TOKEN_PROGRAM_PK),
        ix_init_mint2(TOKEN_PROGRAM_PK, mint.pubkey(), decimals, payer.pubkey()),
    ];
    send_ix(svm, payer, &[payer, &mint], &ixs).expect("create spl mint");
    mint
}

/// Injects a valid Token-2022 mint with `TransferFeeConfig` at any exact address (e.g. `TOROSOL_MINT`).
fn seed_t22_fee_mint_at(
    svm: &mut LeanSvm,
    mint_pk: Pubkey,
    mint_authority: Pubkey,
    decimals: u8,
    supply: u64,
    fee_bps: u16,
    max_fee: u64,
) {
    let mut data = vec![0u8; T22_MINT_TRANSFER_FEE_LEN];
    // Base Mint (0..82)
    data[0..4].copy_from_slice(&[1, 0, 0, 0]);
    data[4..36].copy_from_slice(mint_authority.as_ref());
    data[36..44].copy_from_slice(&supply.to_le_bytes());
    data[44] = decimals;
    data[45] = 1; // is_initialized
    // freeze_authority = None (46..50 = 0)
    // AccountType::Mint = 1 at offset 165
    data[165] = 1;
    // TLV header at offset 166: ExtensionType::TransferFeeConfig (1), len (108)
    data[T22_TLV_START..T22_TLV_START + 2].copy_from_slice(&1u16.to_le_bytes());
    data[T22_TLV_START + 2..T22_TLV_START + 4].copy_from_slice(&108u16.to_le_bytes());
    let ext = T22_TLV_START + 4;
    // transfer_fee_config_authority (0..32) + withdraw_withheld_authority (32..64)
    data[ext..ext + 32].copy_from_slice(mint_authority.as_ref());
    data[ext + 32..ext + 64].copy_from_slice(mint_authority.as_ref());
    // withheld_amount (64..72) = 0
    // older_transfer_fee (72..90): epoch=0, max_fee, bps
    data[ext + 72..ext + 80].copy_from_slice(&0u64.to_le_bytes());
    data[ext + 80..ext + 88].copy_from_slice(&max_fee.to_le_bytes());
    data[ext + 88..ext + 90].copy_from_slice(&fee_bps.to_le_bytes());
    // newer_transfer_fee (90..108): epoch=0, max_fee, bps
    data[ext + 90..ext + 98].copy_from_slice(&0u64.to_le_bytes());
    data[ext + 98..ext + 106].copy_from_slice(&max_fee.to_le_bytes());
    data[ext + 106..ext + 108].copy_from_slice(&fee_bps.to_le_bytes());

    svm.set_account(
        addr(&mint_pk),
        Account {
            lamports: 10_000_000,
            data,
            owner: TOKEN_2022_PROGRAM_ID,
            executable: false,
            rent_epoch: 0,
        },
    )
    .expect("seed t22 fee mint");
}

fn create_token_account(
    svm: &mut LeanSvm,
    payer: &Keypair,
    token_program: Pubkey,
    mint: Pubkey,
    owner: Pubkey,
    space: u64,
) -> Keypair {
    let acc = Keypair::new();
    let ixs = [
        ix_system_create_account(payer.pubkey(), acc.pubkey(), 10_000_000, space, token_program),
        ix_init_account3(token_program, acc.pubkey(), mint, owner),
    ];
    send_ix(svm, payer, &[payer, &acc], &ixs).expect("create token account");
    acc
}

fn read_token_amount(svm: &LeanSvm, pk: &Pubkey) -> u64 {
    let acc = svm.get_account(&addr(pk)).expect("token account exists");
    ParsedTokenAccount::parse(&acc.data)
        .expect("parse token account")
        .amount
}

fn read_mint_supply(svm: &LeanSvm, pk: &Pubkey) -> u64 {
    let acc = svm.get_account(&addr(pk)).expect("mint exists");
    ParsedMint::parse(&acc.data).expect("parse mint").supply
}

fn read_protocol_config(svm: &LeanSvm, config_pda: &Pubkey) -> ProtocolConfig {
    let acc = svm.get_account(&addr(config_pda)).expect("config exists");
    *bytemuck::from_bytes::<ProtocolConfig>(&acc.data[8..])
}

fn read_wrap_vault(svm: &LeanSvm, vault_pda: &Pubkey) -> WrapVault {
    let acc = svm.get_account(&addr(vault_pda)).expect("wrap_vault exists");
    *bytemuck::from_bytes::<WrapVault>(&acc.data[8..])
}

fn init_protocol_with_launch_fee(
    svm: &mut LeanSvm,
    payer: &Keypair,
    launch_fee_lamports: u64,
) -> (Pubkey, Pubkey) {
    let (config_pda, _) = Pubkey::find_program_address(&[PROTOCOL_CONFIG_SEED], &TORO_PROTOCOL_PK);
    let (event_auth, _) = Pubkey::find_program_address(&[b"__event_authority"], &TORO_PROTOCOL_PK);
    let mut data = vec![0u8]; // #[discrim = 0] init_protocol_config
    data.extend_from_slice(&1_000u16.to_le_bytes()); // protocol_fee_bps = 10%
    data.extend_from_slice(&50u16.to_le_bytes()); // crank_tip_bps = 0.5%
    data.extend_from_slice(&launch_fee_lamports.to_le_bytes());
    data.extend_from_slice(&10u16.to_le_bytes()); // router_fee_bps
    let ix = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &data,
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
        ],
    );
    send_ix(svm, payer, &[payer], &[ix]).expect("init_protocol_config");
    (config_pda, event_auth)
}

fn init_protocol(svm: &mut LeanSvm, payer: &Keypair) -> (Pubkey, Pubkey) {
    init_protocol_with_launch_fee(svm, payer, 0)
}

fn derive_wrap_pdas(unwrapped_mint: &Pubkey, vault_id: u64) -> (Pubkey, Pubkey, Pubkey, Pubkey, Pubkey) {
    let (vault, _) = Pubkey::find_program_address(
        &[WRAP_VAULT_SEED, unwrapped_mint.as_ref(), &vault_id.to_le_bytes()],
        &TORO_PROTOCOL_PK,
    );
    let (wrapped_mint, _) =
        Pubkey::find_program_address(&[WRAP_MINT_SEED, vault.as_ref()], &TORO_PROTOCOL_PK);
    let (escrow, _) =
        Pubkey::find_program_address(&[WRAP_ESCROW_SEED, vault.as_ref()], &TORO_PROTOCOL_PK);
    let (fee_vault, _) =
        Pubkey::find_program_address(&[WRAP_FEE_VAULT_SEED, vault.as_ref()], &TORO_PROTOCOL_PK);
    let (treasury, _) =
        Pubkey::find_program_address(&[WRAP_TREASURY_SEED, vault.as_ref()], &TORO_PROTOCOL_PK);
    (vault, wrapped_mint, escrow, fee_vault, treasury)
}

fn default_wrap_params() -> CreateWrappedMintParams {
    CreateWrappedMintParams {
        aggro_preset: AggroPreset::Balanced as u8, // 150 bps T22 transfer fee (50..250)
        fee_lever_mode: FeeLeverMode::Hybrid as u8,
        transfer_fee_bps: 0,
        min_transfer_fee_bps: 0,
        max_transfer_fee_bps: 0,
        max_fee: u64::MAX,
        unwrap_fee_bps: 0,
        wrap_referral_bps: 25,     // 0.25% creator/frontend referral
        creator_harvest_bps: 500,  // 5% creator harvest cut
        protocol_fee_bps: 1_000,   // 10% mandatory burnt-toroSOL sink cut
        crank_tip_bps: 50,         // 0.5% permissionless keeper bounty
        burn_share_bps: 6_000,     // 60/40 default
        min_harvest_threshold: 1_000,
        auction_duration_secs: 100,
        auction_start_price_torosol: 10_000_000,
        auction_min_torosol_bid: 1_000,
        launch_fee_torosol: 0,
        enable_transfer_hook: 0, // DEX-safe {TransferFeeConfig} only (#707)
        enable_slot_ref_fee: 0,  // Pure PR #694 default; explicitly enabled in PR #1508 tests!
    }
}

#[test]
fn wrap_pr694_legacy_spl_full_lifecycle_and_dutch_auction_sink_on_lean_svm_jit() {
    let mut svm = setup_lean_svm();
    let creator = Keypair::new();
    let alice = Keypair::new();
    let bob = Keypair::new();
    let cranker = Keypair::new();
    let buyer = Keypair::new();
    for kp in [&creator, &alice, &bob, &cranker, &buyer] {
        svm.airdrop(&addr(&kp.pubkey()), 10_000_000_000).unwrap();
    }

    let (config_pda, event_auth) = init_protocol(&mut svm, &creator);

    // Seed canonical TOROSOL_MINT (T22, 200 bps fee) & buyer's toroSOL ATA for Dutch auction burn!
    seed_t22_fee_mint_at(&mut svm, TOROSOL_MINT_PK, creator.pubkey(), 9, 0, 200, u64::MAX);
    let buyer_torosol = create_token_account(
        &mut svm,
        &creator,
        TOKEN_2022_PK,
        TOROSOL_MINT_PK,
        buyer.pubkey(),
        T22_ACCOUNT_TRANSFER_FEE_LEN as u64,
    );
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[ix_mint_to(
            TOKEN_2022_PK,
            TOROSOL_MINT_PK,
            buyer_torosol.pubkey(),
            creator.pubkey(),
            20_000_000,
        )],
    )
    .expect("mint toroSOL to buyer");

    // 1. Create a legacy SPL (`Tokenkeg`) underlying mint (6 decimals, like USDC)
    let usdc_mint = create_spl_mint(&mut svm, &creator, 6);
    let (vault_pda, wrapped_mint, escrow, fee_vault, treasury) =
        derive_wrap_pdas(&usdc_mint.pubkey(), 0);

    // 2. Call `create_wrapped_mint` (#[discrim = 10])
    let params = default_wrap_params();
    let create_data = toro_ix::CreateWrappedMint {
        vault_id: 0,
        params,
    }
    .data();

    // First create creator's wrapped-mint ATA? We can pass creator_fee_account after creating wrapped_mint,
    // OR let creator_fee_account be deterministic? Wait: wrapped_mint doesn't exist before create_wrapped_mint,
    // so test creator_fee_account = Keypair::new() pre-derived or 0 (none) -> here we test creator_harvest_bps = 0
    // on vault 0 or pre-pass a keypair we initialize right after! Let's pre-create a keypair address and init it right after!
    let creator_wrapped_kp = Keypair::new();
    let create_ix = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &create_data,
        vec![
            AccountMeta::new(creator.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new_readonly(usdc_mint.pubkey(), false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new(fee_vault, false),
            AccountMeta::new(treasury, false),
            AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            // optional remaining[0] = creator_fee_account
            AccountMeta::new_readonly(creator_wrapped_kp.pubkey(), false),
        ],
    );
    let create_meta = send_ix(&mut svm, &creator, &[&creator], &[create_ix])
        .expect("create_wrapped_mint ok");
    assert!(
        create_meta
            .logs
            .iter()
            .any(|l| l.starts_with("Program data: ")),
        "expected Program data event log"
    );

    // Verify wrapped_mint is DEX-safe T22 TransferFeeConfig with freeze_authority = None!
    let wm_acc = svm.get_account(&addr(&wrapped_mint)).unwrap();
    assert_eq!(wm_acc.owner, TOKEN_2022_PROGRAM_ID);
    assert_eq!(wm_acc.data.len(), T22_MINT_TRANSFER_FEE_LEN);
    let parsed_wm = ParsedMint::parse(&wm_acc.data).unwrap();
    assert_eq!(parsed_wm.decimals, 6);
    assert_eq!(parsed_wm.freeze_authority, None);
    assert_eq!(parsed_wm.mint_authority, Some(addr(&vault_pda)));

    // Verify escrow & treasury are 165-byte Tokenkeg accounts!
    assert_eq!(svm.get_account(&addr(&escrow)).unwrap().data.len(), 165);
    assert_eq!(svm.get_account(&addr(&treasury)).unwrap().data.len(), 165);
    assert_eq!(
        svm.get_account(&addr(&fee_vault)).unwrap().data.len(),
        T22_ACCOUNT_TRANSFER_FEE_LEN
    );

    // Initialize creator, alice, bob, cranker, buyer token accounts!
    send_ix(
        &mut svm,
        &creator,
        &[&creator, &creator_wrapped_kp],
        &[
            ix_system_create_account(
                creator.pubkey(),
                creator_wrapped_kp.pubkey(),
                10_000_000,
                T22_ACCOUNT_TRANSFER_FEE_LEN as u64,
                TOKEN_2022_PK,
            ),
            ix_init_account3(
                TOKEN_2022_PK,
                creator_wrapped_kp.pubkey(),
                wrapped_mint,
                creator.pubkey(),
            ),
        ],
    )
    .expect("init creator wrapped ata");

    let alice_usdc = create_token_account(&mut svm, &creator, TOKEN_PROGRAM_PK, usdc_mint.pubkey(), alice.pubkey(), 165);
    let bob_usdc = create_token_account(&mut svm, &creator, TOKEN_PROGRAM_PK, usdc_mint.pubkey(), bob.pubkey(), 165);
    let buyer_usdc = create_token_account(&mut svm, &creator, TOKEN_PROGRAM_PK, usdc_mint.pubkey(), buyer.pubkey(), 165);
    let alice_wrapped = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, alice.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let bob_wrapped = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, bob.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let cranker_wrapped = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, cranker.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);

    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[
            ix_mint_to(TOKEN_PROGRAM_PK, usdc_mint.pubkey(), alice_usdc.pubkey(), creator.pubkey(), 2_000_000),
            ix_mint_to(TOKEN_PROGRAM_PK, usdc_mint.pubkey(), bob_usdc.pubkey(), creator.pubkey(), 1_000_000),
        ],
    )
    .unwrap();

    let build_wrap_ix = |user: Pubkey,
                         user_in: Pubkey,
                         user_out: Pubkey,
                         referrer: Option<Pubkey>,
                         amount: u64,
                         min_out: u64| {
        let mut data = vec![11u8]; // #[discrim = 11] wrap
        data.extend_from_slice(&amount.to_le_bytes());
        data.extend_from_slice(&min_out.to_le_bytes());
        let mut metas = vec![
            AccountMeta::new_readonly(user, true),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(usdc_mint.pubkey(), false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new(user_in, false),
            AccountMeta::new(user_out, false),
            AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
        ];
        if let Some(r) = referrer {
            metas.push(AccountMeta::new(r, false));
        }
        Instruction::new_with_bytes(TORO_PROTOCOL_PK, &data, metas)
    };

    // 3. Anti-inflation first-depositor guard: wrap(999) < min_initial_wrap(1_000) MUST FAIL!
    let tiny_err = send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[build_wrap_ix(alice.pubkey(), alice_usdc.pubkey(), alice_wrapped.pubkey(), None, 999, 1)],
    );
    assert!(tiny_err.is_err(), "expected InitialWrapTooSmall rejection");

    // 4. Alice wraps 1_000_000 with creator as referrer (25 bps = 2_500 wrapped to creator, 997_500 to Alice)!
    let wrap1_meta = send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[build_wrap_ix(
            alice.pubkey(),
            alice_usdc.pubkey(),
            alice_wrapped.pubkey(),
            Some(creator_wrapped_kp.pubkey()),
            1_000_000,
            997_500,
        )],
    )
    .expect("alice initial wrap ok");
    assert_eq!(read_token_amount(&svm, &alice_wrapped.pubkey()), 997_500);
    assert_eq!(read_token_amount(&svm, &creator_wrapped_kp.pubkey()), 2_500);
    assert_eq!(read_token_amount(&svm, &escrow), 1_000_000);
    assert_eq!(read_mint_supply(&svm, &wrapped_mint), 1_000_000); // EXACT 1:1 parity!

    // 5. Bob wraps 500_000 without referrer -> exact 1:1 = 500_000
    send_ix(
        &mut svm,
        &bob,
        &[&bob],
        &[build_wrap_ix(bob.pubkey(), bob_usdc.pubkey(), bob_wrapped.pubkey(), None, 500_000, 500_000)],
    )
    .expect("bob 1:1 wrap ok");
    assert_eq!(read_token_amount(&svm, &escrow), 1_500_000);
    assert_eq!(read_mint_supply(&svm, &wrapped_mint), 1_500_000);

    // 6. Real Token-2022 transfer (Alice -> Bob 500_000 wrapped) accrues 150 bps = 7_500 withheld fees!
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[ix_transfer_checked(
            TOKEN_2022_PK,
            alice_wrapped.pubkey(),
            wrapped_mint,
            bob_wrapped.pubkey(),
            alice.pubkey(),
            500_000,
            6,
        )],
    )
    .expect("t22 transfer_checked ok");

    // 7. Adversarial #766 #4: cranker CANNOT bypass creator_harvest_bps by substituting `fee_vault`!
    let spoof_crank_ix = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &[13u8],
        vec![
            AccountMeta::new_readonly(cranker.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(usdc_mint.pubkey(), false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new(fee_vault, false),
            AccountMeta::new(treasury, false),
            AccountMeta::new(cranker_wrapped.pubkey(), false),
            AccountMeta::new(fee_vault, false), // spoofed creator_fee_ata -> MUST reject!
            AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            AccountMeta::new(bob_wrapped.pubkey(), false),
        ],
    );
    assert!(
        send_ix(&mut svm, &cranker, &[&cranker], &[spoof_crank_ix]).is_err(),
        "cranker must not be able to bypass creator_harvest_bps!"
    );

    // 7b. Permissionless `wrap_crank_harvest_and_burn` (#[discrim = 13]) harvests + burns + splits waterfall!
    let crank_ix = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &[13u8],
        vec![
            AccountMeta::new_readonly(cranker.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(usdc_mint.pubkey(), false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new(fee_vault, false),
            AccountMeta::new(treasury, false),
            AccountMeta::new(cranker_wrapped.pubkey(), false),
            AccountMeta::new(creator_wrapped_kp.pubkey(), false),
            AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            // remaining[0]: bob_wrapped holds the 7_500 withheld fees!
            AccountMeta::new(bob_wrapped.pubkey(), false),
        ],
    );
    let crank_meta = send_ix(&mut svm, &cranker, &[&cranker], &[crank_ix])
        .expect("wrap_crank_harvest_and_burn ok");
    assert!(count_emit_cpi_events(&crank_meta) >= 1, "crank emit_cpi!");

    // Verify exact waterfall math & STRICT MONOTONIC FLOOR APPRECIATION!
    // harvested=7_500: protocol=750, crank_tip=37, creator=375, burn=6_338 (total supply burn = 7_088)
    let escrow_after_crank = read_token_amount(&svm, &escrow);
    let supply_after_crank = read_mint_supply(&svm, &wrapped_mint);
    assert_eq!(escrow_after_crank, 1_500_000 - 750); // 1_499_250
    assert_eq!(supply_after_crank, 1_500_000 - 7_088); // 1_492_912
    assert_eq!(read_token_amount(&svm, &treasury), 750);
    assert!(
        u128::from(escrow_after_crank) * 1_500_000u128 > 1_500_000u128 * u128::from(supply_after_crank),
        "backing floor MUST strictly increase after harvest+burn!"
    );

    // 8. PR #694 non-1:1 wrap: zero-out rejected (`1` -> floor(1 * 1_492_912 / 1_499_250) == 0)!
    let zero_out_err = send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[build_wrap_ix(alice.pubkey(), alice_usdc.pubkey(), alice_wrapped.pubkey(), None, 1, 0)],
    );
    assert!(zero_out_err.is_err(), "expected ZeroOutput rejection on 1-atom wrap above 1:1");

    // Non-1:1 wrap of 10_000 -> floor(10_000 * 1_492_912 / 1_499_250) = 9_957 (< 10_000!)
    let alice_w_before = read_token_amount(&svm, &alice_wrapped.pubkey());
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[build_wrap_ix(alice.pubkey(), alice_usdc.pubkey(), alice_wrapped.pubkey(), None, 10_000, 9_957)],
    )
    .expect("non-1:1 wrap ok");
    let alice_w_minted = read_token_amount(&svm, &alice_wrapped.pubkey()) - alice_w_before;
    assert_eq!(alice_w_minted, 9_957);

    // 9. PR #694 non-1:1 unwrap (#[discrim = 12]): Bob unwraps 100_000 wrapped and receives > 100_000 USDC!
    let esc_pre_u = read_token_amount(&svm, &escrow);
    let sup_pre_u = read_mint_supply(&svm, &wrapped_mint);
    let expected_out = (100_000u128 * u128::from(esc_pre_u) / u128::from(sup_pre_u)) as u64;
    assert!(expected_out > 100_000, "unwrap must reflect appreciated backing floor");

    let build_unwrap_ix = |amount: u64, min_out: u64| {
        let mut data = vec![12u8]; // #[discrim = 12] unwrap
        data.extend_from_slice(&amount.to_le_bytes());
        data.extend_from_slice(&min_out.to_le_bytes());
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &data,
            vec![
                AccountMeta::new_readonly(bob.pubkey(), true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new_readonly(usdc_mint.pubkey(), false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(bob_wrapped.pubkey(), false),
                AccountMeta::new(bob_usdc.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )
    };
    // Slippage guard rejects min_out > expected_out
    assert!(send_ix(&mut svm, &bob, &[&bob], &[build_unwrap_ix(100_000, expected_out + 1)]).is_err());

    let bob_usdc_before = read_token_amount(&svm, &bob_usdc.pubkey());
    let unwrap_meta = send_ix(&mut svm, &bob, &[&bob], &[build_unwrap_ix(100_000, expected_out)])
        .expect("non-1:1 unwrap ok");
    assert_eq!(
        read_token_amount(&svm, &bob_usdc.pubkey()) - bob_usdc_before,
        expected_out
    );

    // 10. Permissionless Dutch Auction `buy_protocol_fees_with_torosol` (#[discrim = 15])!
    // Advance clock +50s (halfway through 100s auction): price decays from 100_000 -> 50_500 toroSOL!
    svm.engine.clock.unix_timestamp += 50;
    svm.warp_to_slot(1_125);

    let build_buy_ix = |max_toro: u64, min_tokens: u64| {
        let mut data = vec![15u8]; // #[discrim = 15] buy_protocol_fees_with_torosol
        data.extend_from_slice(&max_toro.to_le_bytes());
        data.extend_from_slice(&min_tokens.to_le_bytes());
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &data,
            vec![
                AccountMeta::new_readonly(buyer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new_readonly(usdc_mint.pubkey(), false),
                AccountMeta::new(treasury, false),
                AccountMeta::new(buyer_usdc.pubkey(), false),
                AccountMeta::new(TOROSOL_MINT_PK, false),
                AccountMeta::new(buyer_torosol.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )
    };

    // Reject if max_torosol_in < 5_000_500 (halfway from 10_000_000 -> 1_000!)
    assert!(send_ix(&mut svm, &buyer, &[&buyer], &[build_buy_ix(5_000_499, 750)]).is_err());

    let toro_supply_before = read_mint_supply(&svm, &TOROSOL_MINT_PK);
    let auction_meta = send_ix(&mut svm, &buyer, &[&buyer], &[build_buy_ix(6_000_000, 750)])
        .expect("buy_protocol_fees_with_torosol ok");
    let toro_supply_after = read_mint_supply(&svm, &TOROSOL_MINT_PK);

    // Exact 5_000_500 toroSOL permanently burned + BOTH ToroSolBurnedToSink & auction emit_cpi!
    assert_eq!(count_emit_cpi_events(&auction_meta), 2, "must emit_cpi! ToroSolBurnedToSink + Auction");
    assert_eq!(toro_supply_before - toro_supply_after, 5_000_500);
    assert_eq!(read_token_amount(&svm, &buyer_usdc.pubkey()), 750);
    assert_eq!(read_token_amount(&svm, &treasury), 0);
    assert_eq!(read_protocol_config(&svm, &config_pda).total_torosol_burned, 5_000_500);
    let v_after = read_wrap_vault(&svm, &vault_pda);
    assert_eq!(v_after.total_torosol_burned, 5_000_500);
    assert_eq!(v_after.auction_start_price_torosol, 10_001_000); // self-calibrated 2x!

    // 11. Adversarial #766 #2: Dust-griefing `protocol_fee_treasury` with 1 atom + waiting > auction_duration
    //     MUST STILL reset `auction_start_ts` on real harvest so attacker CANNOT drain at floor in same slot!
    svm.engine.clock.unix_timestamp += 500;
    svm.warp_to_slot(2_500);
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[ix_transfer_checked(TOKEN_PROGRAM_PK, alice_usdc.pubkey(), usdc_mint.pubkey(), treasury, alice.pubkey(), 1, 6)],
    )
    .expect("troll 1-atom treasury dust");
    send_ix(
        &mut svm,
        &bob,
        &[&bob],
        &[ix_transfer_checked(TOKEN_2022_PK, bob_wrapped.pubkey(), wrapped_mint, alice_wrapped.pubkey(), bob.pubkey(), 100_000, 6)],
    )
    .expect("accrue fresh fees");
    let crank2_ix = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &[13u8],
        vec![
            AccountMeta::new_readonly(cranker.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(usdc_mint.pubkey(), false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new(fee_vault, false),
            AccountMeta::new(treasury, false),
            AccountMeta::new(cranker_wrapped.pubkey(), false),
            AccountMeta::new(creator_wrapped_kp.pubkey(), false),
            AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            AccountMeta::new(alice_wrapped.pubkey(), false),
        ],
    );
    send_ix(&mut svm, &cranker, &[&cranker], &[crank2_ix]).expect("2nd crank ok");
    assert_eq!(
        read_wrap_vault(&svm, &vault_pda).auction_start_ts,
        svm.engine.clock.unix_timestamp,
        "dust-proof auction_start_ts MUST reset to current ts!"
    );
    // Same-slot buy at dust floor (1_000) MUST be rejected because price reset to 101_000!
    assert!(
        send_ix(&mut svm, &buyer, &[&buyer], &[build_buy_ix(1_000, 1)]).is_err(),
        "attacker must not drain newly arrived fees at stale floor price!"
    );

    println!(
        "WRAP_LEGACY_SPL_LEAN_SVM_OK create_cu={} wrap_cu={} crank_cu={} unwrap_cu={} auction_cu={} floor_gain={}/{}",
        create_meta.compute_units_consumed,
        wrap1_meta.compute_units_consumed,
        crank_meta.compute_units_consumed,
        unwrap_meta.compute_units_consumed,
        auction_meta.compute_units_consumed,
        escrow_after_crank,
        supply_after_crank
    );
}

#[test]
fn wrap_underlying_t22_transfer_fee_safety_and_direct_torosol_burn_sink() {
    let mut svm = setup_lean_svm();
    let creator = Keypair::new();
    let alice = Keypair::new();
    let bob = Keypair::new();
    for kp in [&creator, &alice, &bob] {
        svm.airdrop(&addr(&kp.pubkey()), 10_000_000_000).unwrap();
    }

    // Enforce non-zero launch_fee_lamports = 5_000 (#766 #3)!
    let (config_pda, event_auth) = init_protocol_with_launch_fee(&mut svm, &creator, 5_000);

    // Seed canonical TOROSOL_MINT with 200 bps (2%) underlying Token-2022 transfer fee!
    seed_t22_fee_mint_at(&mut svm, TOROSOL_MINT_PK, creator.pubkey(), 9, 0, 200, u64::MAX);
    let creator_toro = create_token_account(
        &mut svm,
        &creator,
        TOKEN_2022_PK,
        TOROSOL_MINT_PK,
        creator.pubkey(),
        T22_ACCOUNT_TRANSFER_FEE_LEN as u64,
    );
    let alice_toro = create_token_account(
        &mut svm,
        &creator,
        TOKEN_2022_PK,
        TOROSOL_MINT_PK,
        alice.pubkey(),
        T22_ACCOUNT_TRANSFER_FEE_LEN as u64,
    );
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[
            ix_mint_to(TOKEN_2022_PK, TOROSOL_MINT_PK, creator_toro.pubkey(), creator.pubkey(), 100_000),
            ix_mint_to(TOKEN_2022_PK, TOROSOL_MINT_PK, alice_toro.pubkey(), creator.pubkey(), 1_000_000),
        ],
    )
    .unwrap();

    // Create MostAggro wrapper directly on TOROSOL_MINT (300 bps wrapped T22 fee + 5_000 launch fee burn!)
    let (vault_pda, wrapped_mint, escrow, fee_vault, treasury) =
        derive_wrap_pdas(&TOROSOL_MINT_PK, 0);
    let mut params = default_wrap_params();
    params.aggro_preset = AggroPreset::MostAggro as u8; // 300 bps init
    params.wrap_referral_bps = 0;
    params.creator_harvest_bps = 0;
    params.crank_tip_bps = 0;
    params.launch_fee_torosol = 5_000;

    let build_toro_create = |launch_fee: u64| {
        let mut p = params;
        p.launch_fee_torosol = launch_fee;
        let data = toro_ix::CreateWrappedMint {
            vault_id: 0,
            params: p,
        }
        .data();
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &data,
            vec![
                AccountMeta::new(creator.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new_readonly(TOROSOL_MINT_PK, false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(fee_vault, false),
                AccountMeta::new(treasury, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                // remaining[0..2]: launch_fee_torosol burn accounts!
                AccountMeta::new(creator_toro.pubkey(), false),
                AccountMeta::new(TOROSOL_MINT_PK, false),
            ],
        )
    };
    // Adversarial #766 #3: bypassing launch_fee_lamports (0 or 4_999 < 5_000) MUST reject!
    assert!(
        send_ix(&mut svm, &creator, &[&creator], &[build_toro_create(0)]).is_err(),
        "launch_fee_torosol=0 must fail when protocol launch_fee_lamports=5_000"
    );
    assert!(
        send_ix(&mut svm, &creator, &[&creator], &[build_toro_create(4_999)]).is_err(),
        "underpaid launch_fee_torosol must fail"
    );
    let create_toro_meta = send_ix(&mut svm, &creator, &[&creator], &[build_toro_create(5_000)])
        .expect("create toroSOL wrap ok");
    assert_eq!(
        count_emit_cpi_events(&create_toro_meta),
        2,
        "must emit_cpi! ToroSolBurnedToSink + WrappedMintCreated"
    );

    // Verify escrow & treasury auto-sized to exact 178 bytes for T22 TransferFee underlying!
    assert_eq!(
        svm.get_account(&addr(&escrow)).unwrap().data.len(),
        T22_ACCOUNT_TRANSFER_FEE_LEN
    );
    // Verify launch_fee_torosol (5_000) burned atomically into burnt-toroSOL sink!
    assert_eq!(read_protocol_config(&svm, &config_pda).total_torosol_burned, 5_000);
    assert_eq!(read_mint_supply(&svm, &TOROSOL_MINT_PK), 1_100_000 - 5_000);

    let alice_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, alice.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let bob_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, bob.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);

    // 1. Alice wraps 100_000 toroSOL -> underlying 200 bps T22 fee withholds 2_000 -> escrow receives EXACT 98_000!
    let mut wrap_data = vec![11u8];
    wrap_data.extend_from_slice(&100_000u64.to_le_bytes());
    wrap_data.extend_from_slice(&98_000u64.to_le_bytes());
    let wrap_ix = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &wrap_data,
        vec![
            AccountMeta::new_readonly(alice.pubkey(), true),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(TOROSOL_MINT_PK, false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new(alice_toro.pubkey(), false),
            AccountMeta::new(alice_w.pubkey(), false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
        ],
    );
    send_ix(&mut svm, &alice, &[&alice], &[wrap_ix]).expect("t22 underlying wrap ok");
    assert_eq!(read_token_amount(&svm, &escrow), 98_000);
    assert_eq!(read_token_amount(&svm, &alice_w.pubkey()), 98_000); // Exact net received, zero insolvency!

    // 2. Unwrap slippage check on underlying T22 fee: unwrapping 50_000 -> gross 50_000, user gets 49_000 after 200 bps fee!
    let make_unwrap_ix = |min_out: u64| {
        let mut d = vec![12u8];
        d.extend_from_slice(&50_000u64.to_le_bytes());
        d.extend_from_slice(&min_out.to_le_bytes());
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &d,
            vec![
                AccountMeta::new_readonly(alice.pubkey(), true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new_readonly(TOROSOL_MINT_PK, false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(alice_w.pubkey(), false),
                AccountMeta::new(alice_toro.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )
    };
    assert!(
        send_ix(&mut svm, &alice, &[&alice], &[make_unwrap_ix(49_500)]).is_err(),
        "must reject when post-T22-fee received (49_000) < min_unwrapped_out (49_500)"
    );
    let alice_toro_pre = read_token_amount(&svm, &alice_toro.pubkey());
    send_ix(&mut svm, &alice, &[&alice], &[make_unwrap_ix(49_000)]).expect("unwrap with exact post-fee min_out ok");
    assert_eq!(read_token_amount(&svm, &alice_toro.pubkey()) - alice_toro_pre, 49_000);

    // 3. Direct zero-fee `toroSOL` burn path in `wrap_crank_harvest_and_burn`!
    // Transfer 40_000 wrapped toroSOL (MostAggro 300 bps = 1_200 withheld!)
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[ix_transfer_checked(
            TOKEN_2022_PK,
            alice_w.pubkey(),
            wrapped_mint,
            bob_w.pubkey(),
            alice.pubkey(),
            40_000,
            9,
        )],
    )
    .unwrap();

    let toro_supply_pre_crank = read_mint_supply(&svm, &TOROSOL_MINT_PK);
    let crank_ix = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &[13u8],
        vec![
            AccountMeta::new_readonly(creator.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(TOROSOL_MINT_PK, false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new(fee_vault, false),
            AccountMeta::new(treasury, false),
            AccountMeta::new(fee_vault, false), // waive tip
            AccountMeta::new(fee_vault, false), // creator cut = 0
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            AccountMeta::new(bob_w.pubkey(), false),
        ],
    );
    let toro_crank_meta = send_ix(&mut svm, &creator, &[&creator], &[crank_ix])
        .expect("direct toroSOL burn crank ok");
    assert_eq!(
        count_emit_cpi_events(&toro_crank_meta),
        2,
        "direct toroSOL crank must emit_cpi! ToroSolBurnedToSink + WrappedFeesHarvestedAndBurned"
    );

    // protocol_wrapped = 10% of 1_200 = 120 -> directly burned from escrow! (0% T22 fee loss!)
    assert_eq!(toro_supply_pre_crank - read_mint_supply(&svm, &TOROSOL_MINT_PK), 120);
    assert_eq!(read_protocol_config(&svm, &config_pda).total_torosol_burned, 5_000 + 120);
    assert_eq!(read_wrap_vault(&svm, &vault_pda).total_torosol_burned, 5_000 + 120);
    // Remaining 1_080 wrapped burned -> escrow=47_880, supply=46_800 -> floor strictly raised!
    assert_eq!(read_token_amount(&svm, &escrow), 48_000 - 120);
    assert_eq!(read_mint_supply(&svm, &wrapped_mint), 48_000 - 1_200);

    // 4. Adversarial #766 #5: Partial unwrap attempting to leave `1` atom (< min_initial_wrap=1000) MUST reject;
    //    exact 100% exit to `0` supply MUST succeed!
    // Transfer Bob's wrapped tokens back to Alice or unwrap Alice's + Bob's cleanly:
    // Alice holds 8_000 wrapped, Bob holds 38_800 wrapped (total supply = 46_800).
    let make_unwrap_for = |user: Pubkey, src_w: Pubkey, dst_u: Pubkey, amt: u64| {
        let mut d = vec![12u8];
        d.extend_from_slice(&amt.to_le_bytes());
        d.extend_from_slice(&1u64.to_le_bytes());
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &d,
            vec![
                AccountMeta::new_readonly(user, true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new_readonly(TOROSOL_MINT_PK, false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(src_w, false),
                AccountMeta::new(dst_u, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )
    };
    let bob_toro = create_token_account(&mut svm, &creator, TOKEN_2022_PK, TOROSOL_MINT_PK, bob.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    // Bob unwraps all 38_800 -> supply becomes 8_000 (>= 1_000, OK!)
    send_ix(&mut svm, &bob, &[&bob], &[make_unwrap_for(bob.pubkey(), bob_w.pubkey(), bob_toro.pubkey(), 38_800)])
        .expect("bob unwrap ok");
    // Alice tries to unwrap 7_999 (would leave supply = 1 < 1_000) -> MUST REJECT!
    assert!(
        send_ix(&mut svm, &alice, &[&alice], &[make_unwrap_for(alice.pubkey(), alice_w.pubkey(), alice_toro.pubkey(), 7_999)]).is_err(),
        "partial unwrap leaving 1-atom dust supply must reject!"
    );
    // Alice unwraps all 8_000 (100% final exit -> supply = 0) -> MUST SUCCEED!
    send_ix(&mut svm, &alice, &[&alice], &[make_unwrap_for(alice.pubkey(), alice_w.pubkey(), alice_toro.pubkey(), 8_000)])
        .expect("100% final exit ok");
    assert_eq!(read_mint_supply(&svm, &wrapped_mint), 0);
    println!("WRAP_T22_UNDERLYING_AND_DIRECT_TOROSOL_BURN_OK");
}

#[test]
fn wrap_fee_levers_renounce_and_pr1508_slot_reference_fee_on_lean_svm_jit() {
    let mut svm = setup_lean_svm();
    let creator = Keypair::new();
    let bot = Keypair::new();
    for kp in [&creator, &bot] {
        svm.airdrop(&addr(&kp.pubkey()), 10_000_000_000).unwrap();
    }
    let (config_pda, event_auth) = init_protocol(&mut svm, &creator);
    let spl_mint = create_spl_mint(&mut svm, &creator, 6);
    let (vault_pda, wrapped_mint, escrow, fee_vault, treasury) =
        derive_wrap_pdas(&spl_mint.pubkey(), 7);

    // Create MostAggro Hybrid vault with PR #1508 enabled!
    let mut params = default_wrap_params();
    params.aggro_preset = AggroPreset::MostAggro as u8; // T22 150..500 (init 300), PR #1508 fast_floor=15
    params.fee_lever_mode = FeeLeverMode::Hybrid as u8;
    params.wrap_referral_bps = 0;
    params.creator_harvest_bps = 500;
    params.enable_slot_ref_fee = 1;

    let create_data = toro_ix::CreateWrappedMint {
        vault_id: 7,
        params,
    }
    .data();
    let create_ix = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &create_data,
        vec![
            AccountMeta::new(creator.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new_readonly(spl_mint.pubkey(), false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new(fee_vault, false),
            AccountMeta::new(treasury, false),
            AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
        ],
    );
    send_ix(&mut svm, &creator, &[&creator], &[create_ix]).expect("create most-aggro vault ok");

    // 1. Creator bounded update (#[discrim = 17]): within [150, 500] OK; > 500 REJECTED; raising creator_harvest REJECTED!
    let build_set_levers = |t22_bps: u16, creator_harvest: u16| {
        let d = toro_ix::CreatorSetWrapFeeLevers {
            params: CreatorSetWrapLeversParams {
                transfer_fee_bps: t22_bps,
                unwrap_fee_bps: u16::MAX,
                referral_fee_bps: u16::MAX,
                creator_harvest_bps: creator_harvest,
            },
        }
        .data();
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &d,
            vec![
                AccountMeta::new_readonly(creator.pubkey(), true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )
    };
    assert!(send_ix(&mut svm, &creator, &[&creator], &[build_set_levers(501, u16::MAX)]).is_err());
    assert!(send_ix(&mut svm, &creator, &[&creator], &[build_set_levers(u16::MAX, 501)]).is_err());
    send_ix(&mut svm, &creator, &[&creator], &[build_set_levers(400, 250)])
        .expect("creator bounded update ok");
    let v = read_wrap_vault(&svm, &vault_pda);
    assert_eq!(v.transfer_fee_lever.current_bps, 400);
    assert_eq!(v.creator_harvest_bps, 250);

    // 2. Irreversible creator renounce (#[discrim = 18]) -> subsequent creator updates REJECTED!
    let renounce_ix = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &[18u8, 1u8], // zero_creator_harvest = 1
        vec![
            AccountMeta::new_readonly(creator.pubkey(), true),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
        ],
    );
    send_ix(&mut svm, &creator, &[&creator], &[renounce_ix]).expect("renounce ok");
    let v_ren = read_wrap_vault(&svm, &vault_pda);
    assert_eq!(v_ren.creator, Address::default());
    assert_eq!(v_ren.creator_harvest_bps, 0);
    assert!(send_ix(&mut svm, &creator, &[&creator], &[build_set_levers(300, u16::MAX)]).is_err());

    // 3. PR #1508 `SlotReferenceFee` quadratic ratchet on `wrap`!
    let (actor_ref_pda, _) = Pubkey::find_program_address(
        &[ACTOR_REF_SEED, vault_pda.as_ref(), bot.pubkey().as_ref()],
        &TORO_PROTOCOL_PK,
    );
    let init_ref_ix = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &[19u8], // #[discrim = 19] init_wrap_actor_ref
        vec![
            AccountMeta::new(bot.pubkey(), true),
            AccountMeta::new_readonly(vault_pda, false),
            AccountMeta::new_readonly(bot.pubkey(), false),
            AccountMeta::new(actor_ref_pda, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
        ],
    );
    send_ix(&mut svm, &bot, &[&bot], &[init_ref_ix]).expect("init_wrap_actor_ref ok");

    let bot_in = create_token_account(&mut svm, &creator, TOKEN_PROGRAM_PK, spl_mint.pubkey(), bot.pubkey(), 165);
    let bot_out = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, bot.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[ix_mint_to(TOKEN_PROGRAM_PK, spl_mint.pubkey(), bot_in.pubkey(), creator.pubkey(), 1_000_000)],
    )
    .unwrap();

    let build_tracked_wrap = |amt: u64| {
        let mut d = vec![11u8];
        d.extend_from_slice(&amt.to_le_bytes());
        d.extend_from_slice(&1u64.to_le_bytes());
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &d,
            vec![
                AccountMeta::new_readonly(bot.pubkey(), true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new(spl_mint.pubkey(), false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(bot_in.pubkey(), false),
                AccountMeta::new(bot_out.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                // remaining[0]=bot_out (skip referral), remaining[1]=actor_ref_pda, remaining[2]=treasury
                AccountMeta::new(bot_out.pubkey(), false),
                AccountMeta::new(actor_ref_pda, false),
                AccountMeta::new(treasury, false),
            ],
        )
    };

    // 3b. Adversarial #766 #1: PR #1508 enabled -> omitting `actor_ref`, passing readonly `actor_ref`,
    //     or passing wrong-discriminator account (`vault_pda` instead of `actor_ref_pda`) MUST REJECT!
    {
        let mut d = vec![11u8];
        d.extend_from_slice(&100_000u64.to_le_bytes());
        d.extend_from_slice(&1u64.to_le_bytes());
        let base_accounts = vec![
            AccountMeta::new_readonly(bot.pubkey(), true),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(spl_mint.pubkey(), false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new(bot_in.pubkey(), false),
            AccountMeta::new(bot_out.pubkey(), false),
            AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
        ];
        // Omitting actor_ref
        assert!(
            send_ix(&mut svm, &bot, &[&bot], &[Instruction::new_with_bytes(TORO_PROTOCOL_PK, &d, base_accounts.clone())]).is_err(),
            "omitting actor_ref on PR #1508-enabled vault must fail!"
        );
        // Readonly actor_ref
        let mut ro_accounts = base_accounts.clone();
        ro_accounts.push(AccountMeta::new(bot_out.pubkey(), false));
        ro_accounts.push(AccountMeta::new_readonly(actor_ref_pda, false));
        assert!(
            send_ix(&mut svm, &bot, &[&bot], &[Instruction::new_with_bytes(TORO_PROTOCOL_PK, &d, ro_accounts)]).is_err(),
            "readonly actor_ref must fail!"
        );
        // Wrong discriminator / PDA (pass `vault_pda` as actor_ref)
        let mut bad_disc = base_accounts;
        bad_disc.push(AccountMeta::new(bot_out.pubkey(), false));
        bad_disc.push(AccountMeta::new(vault_pda, false));
        assert!(
            send_ix(&mut svm, &bot, &[&bot], &[Instruction::new_with_bytes(TORO_PROTOCOL_PK, &d, bad_disc)]).is_err(),
            "wrong PDA/discriminator as actor_ref must fail!"
        );
    }

    // Same slot (1_000): 1st & 2nd wraps pay 0 PR #1508 fee (own < FAST_OWN_MIN = 3)
    send_ix(&mut svm, &bot, &[&bot], &[build_tracked_wrap(100_000)]).expect("1st wrap in slot");
    assert_eq!(read_token_amount(&svm, &bot_out.pubkey()), 100_000);
    assert_eq!(read_wrap_vault(&svm, &vault_pda).total_slot_ref_fees, 0);

    send_ix(&mut svm, &bot, &[&bot], &[build_tracked_wrap(100_000)]).expect("2nd wrap in slot");
    assert_eq!(read_token_amount(&svm, &bot_out.pubkey()), 200_000);
    assert_eq!(read_wrap_vault(&svm, &vault_pda).total_slot_ref_fees, 0);

    // 3rd wrap in the SAME slot -> own == 3 == FAST_OWN_MIN -> quadratic fee (15 * 3^2 = 135 bps) FIRES!
    let out_before_3rd = read_token_amount(&svm, &bot_out.pubkey());
    send_ix(&mut svm, &bot, &[&bot], &[build_tracked_wrap(100_000)]).expect("3rd wrap in slot triggers PR #1508");
    let v_after_3rd = read_wrap_vault(&svm, &vault_pda);
    assert_eq!(v_after_3rd.total_slot_ref_fees, 1_350); // 135 bps of 100_000!
    let minted_3rd = read_token_amount(&svm, &bot_out.pubkey()) - out_before_3rd;
    assert_eq!(minted_3rd, 100_000 - 1_350);
    // Protocol cut (10% of 1_350 = 135) staged to treasury -> remaining 1_215 STAYS in escrow lifting floor!
    assert_eq!(read_token_amount(&svm, &treasury), 135);
    let esc_3rd = read_token_amount(&svm, &escrow);
    let sup_3rd = read_mint_supply(&svm, &wrapped_mint);
    assert_eq!(esc_3rd, 300_000 - 135);
    assert_eq!(sup_3rd, 300_000 - 1_350);
    assert!(esc_3rd > sup_3rd, "PR #1508 bot penalty strictly raised holder backing floor!");

    // 4. Adversarial #766 #1 on `unwrap`: omitting `actor_ref` MUST REJECT; valid writable `actor_ref` fires 4th same-slot PR #1508 penalty!
    let mut unwrap_d = vec![12u8];
    unwrap_d.extend_from_slice(&50_000u64.to_le_bytes());
    unwrap_d.extend_from_slice(&1u64.to_le_bytes());
    let unwrap_base = vec![
        AccountMeta::new_readonly(bot.pubkey(), true),
        AccountMeta::new(vault_pda, false),
        AccountMeta::new_readonly(spl_mint.pubkey(), false),
        AccountMeta::new(wrapped_mint, false),
        AccountMeta::new(escrow, false),
        AccountMeta::new(bot_out.pubkey(), false),
        AccountMeta::new(bot_in.pubkey(), false),
        AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
        AccountMeta::new_readonly(TOKEN_2022_PK, false),
        AccountMeta::new_readonly(event_auth, false),
        AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
    ];
    assert!(
        send_ix(&mut svm, &bot, &[&bot], &[Instruction::new_with_bytes(TORO_PROTOCOL_PK, &unwrap_d, unwrap_base.clone())]).is_err(),
        "omitting actor_ref on PR #1508-enabled unwrap must fail!"
    );
    let mut unwrap_with_ref = unwrap_base;
    unwrap_with_ref.push(AccountMeta::new(actor_ref_pda, false));
    send_ix(&mut svm, &bot, &[&bot], &[Instruction::new_with_bytes(TORO_PROTOCOL_PK, &unwrap_d, unwrap_with_ref)])
        .expect("unwrap with valid actor_ref ok");

    // Verify ActorRefCounter persisted slot_count == 4 (3 wraps + 1 unwrap in slot 1_000)
    let actor_acc = svm.get_account(&addr(&actor_ref_pda)).unwrap();
    let rec: &ActorRefCounter = bytemuck::from_bytes(&actor_acc.data[8..]);
    assert_eq!(rec.state.slot_count, 4);
    println!("WRAP_FEE_LEVERS_RENOUNCE_AND_PR1508_LEAN_SVM_OK");
}

/// Builds a valid 611-byte SPL StakePool account matching `ParsedStakePool::parse`.
fn build_mock_torosol_stake_pool_data(manager: &Pubkey, total_lamports: u64, pool_supply: u64) -> Vec<u8> {
    let mut d = vec![0u8; 611];
    d[0] = 1; // AccountType::StakePool
    d[1..33].copy_from_slice(manager.as_ref());
    d[33..65].copy_from_slice(manager.as_ref());
    d[97] = TOROSOL_WITHDRAW_BUMP;
    d[98..130].copy_from_slice(TOROSOL_VALIDATOR_LIST.as_ref());
    d[130..162].copy_from_slice(TOROSOL_RESERVE_STAKE.as_ref());
    d[162..194].copy_from_slice(TOROSOL_MINT.as_ref());
    d[194..226].copy_from_slice(TOROSOL_MANAGER_FEE_ACCOUNT.as_ref());
    d[226..258].copy_from_slice(TOKEN_2022_PROGRAM_ID.as_ref());
    d[258..266].copy_from_slice(&total_lamports.to_le_bytes());
    d[266..274].copy_from_slice(&pool_supply.to_le_bytes());
    d[274..282].copy_from_slice(&10u64.to_le_bytes()); // last_update_epoch == clock.epoch
    let mut o = 330usize;
    let write_fee = |buf: &mut [u8], o: &mut usize, num: u64, den: u64| {
        buf[*o..*o + 8].copy_from_slice(&den.to_le_bytes());
        buf[*o + 8..*o + 16].copy_from_slice(&num.to_le_bytes());
        *o += 16;
    };
    write_fee(&mut d, &mut o, 0, 100);
    d[o] = 0; o += 1;
    d[o] = 0; o += 1;
    d[o] = 0; o += 1;
    write_fee(&mut d, &mut o, 0, 10_000);
    write_fee(&mut d, &mut o, 0, 10_000);
    d[o] = 0; o += 1;
    d[o] = 0; o += 1;
    d[o] = 0; o += 1;
    write_fee(&mut d, &mut o, 0, 10_000); // sol_deposit_fee = 0
    d[o] = 0; o += 1;
    d[o] = 0; o += 1;
    write_fee(&mut d, &mut o, 0, 10_000);
    d[o] = 0;
    let parsed = ParsedStakePool::parse(&d).expect("valid mock stake pool");
    assert_eq!(parsed.total_lamports, total_lamports);
    d
}

#[test]
fn wrap_flush_wsol_to_burnt_torosol_crank_levers_and_transfer_hook_sizing_on_lean_svm_jit() {
    let mut svm = setup_lean_svm();
    let sp_so = mock_stake_pool_so();
    svm.add_program(TOROSOL_STAKE_POOL_PROGRAM, &sp_so)
        .expect("load mock_stake_pool at TOROSOL_STAKE_POOL_PROGRAM");
    let spoof_sp_prog = Keypair::new().pubkey();
    svm.add_program(addr(&spoof_sp_prog), &sp_so)
        .expect("load spoof stake pool");

    let creator = Keypair::new();
    let alice = Keypair::new();
    let bob = Keypair::new();
    let cranker = Keypair::new();
    for kp in [&creator, &alice, &bob, &cranker] {
        svm.airdrop(&addr(&kp.pubkey()), 20_000_000_000).unwrap();
    }
    let (config_pda, event_auth) = init_protocol(&mut svm, &creator);

    // Seed native WSOL_MINT (`So11111111111111111111111111111111111111112`)
    let wsol_pk = pk(&WSOL_MINT);
    let mut wsol_mint_data = vec![0u8; 82];
    wsol_mint_data[44] = 9; // decimals = 9
    wsol_mint_data[45] = 1; // is_initialized = true
    svm.set_account(
        WSOL_MINT,
        Account {
            lamports: 10_000_000,
            data: wsol_mint_data,
            owner: TOKEN_PROGRAM_ID,
            executable: false,
            rent_epoch: 0,
        },
    )
    .expect("seed WSOL_MINT");

    // Seed canonical TOROSOL StakePool + TOROSOL_MINT (mint_authority = TOROSOL_WITHDRAW_AUTHORITY!)
    let sp_total_lamports = 1_100_000_000_000u64; // 1.1 SOL per toroSOL!
    let sp_supply = 1_000_000_000_000u64;
    seed_t22_fee_mint_at(
        &mut svm,
        TOROSOL_MINT_PK,
        pk(&TOROSOL_WITHDRAW_AUTHORITY),
        9,
        sp_supply,
        200,
        u64::MAX,
    );
    svm.set_account(
        TOROSOL_RESERVE_STAKE,
        Account {
            lamports: sp_total_lamports,
            data: vec![],
            owner: Address::new_from_array(SYSTEM_PROGRAM_PK.to_bytes()),
            executable: false,
            rent_epoch: 0,
        },
    )
    .expect("seed reserve stake");
    let mut mgr_fee_data = vec![0u8; T22_ACCOUNT_TRANSFER_FEE_LEN];
    mgr_fee_data[0..32].copy_from_slice(TOROSOL_MINT.as_ref());
    mgr_fee_data[32..64].copy_from_slice(creator.pubkey().as_ref());
    mgr_fee_data[108] = 1;
    mgr_fee_data[165] = 2;
    mgr_fee_data[166..168].copy_from_slice(&2u16.to_le_bytes());
    mgr_fee_data[168..170].copy_from_slice(&8u16.to_le_bytes());
    svm.set_account(
        TOROSOL_MANAGER_FEE_ACCOUNT,
        Account {
            lamports: 10_000_000,
            data: mgr_fee_data,
            owner: TOKEN_2022_PROGRAM_ID,
            executable: false,
            rent_epoch: 0,
        },
    )
    .expect("seed manager fee account");
    svm.set_account(
        TOROSOL_STAKE_POOL,
        Account {
            lamports: 10_000_000,
            data: build_mock_torosol_stake_pool_data(&creator.pubkey(), sp_total_lamports, sp_supply),
            owner: TOROSOL_STAKE_POOL_PROGRAM,
            executable: false,
            rent_epoch: 0,
        },
    )
    .expect("seed TOROSOL_STAKE_POOL");

    // 1. Create wSOL PR #694 WrapVault (vault_id = 0, MostAggro AutoTwap, DEX-safe `{TransferFeeConfig}`)
    let (vault_pda, wrapped_mint, escrow, fee_vault, treasury) = derive_wrap_pdas(&wsol_pk, 0);
    let mut params = default_wrap_params();
    params.aggro_preset = AggroPreset::MostAggro as u8;
    params.fee_lever_mode = FeeLeverMode::AutoTwap as u8;
    params.wrap_referral_bps = 0;
    params.creator_harvest_bps = 0;
    params.crank_tip_bps = 0;
    let create_data = toro_ix::CreateWrappedMint {
        vault_id: 0,
        params,
    }
    .data();
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &create_data,
            vec![
                AccountMeta::new(creator.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new_readonly(wsol_pk, false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(fee_vault, false),
                AccountMeta::new(treasury, false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("create wSOL wrap vault ok");

    // 2. Fund Alice's wSOL account with 2 SOL -> wrap -> transfer 1 SOL wrapped (300bp = 0.03 SOL withheld)
    let alice_wsol = create_token_account(&mut svm, &alice, TOKEN_PROGRAM_PK, wsol_pk, alice.pubkey(), 165);
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[
            ix_system_transfer(alice.pubkey(), alice_wsol.pubkey(), 2_000_000_000),
            ix_sync_native(alice_wsol.pubkey()),
        ],
    )
    .expect("fund alice wSOL");

    let alice_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, alice.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let bob_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, bob.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);

    let mut wrap_d = vec![11u8];
    wrap_d.extend_from_slice(&2_000_000_000u64.to_le_bytes());
    wrap_d.extend_from_slice(&2_000_000_000u64.to_le_bytes());
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &wrap_d,
            vec![
                AccountMeta::new_readonly(alice.pubkey(), true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new(wsol_pk, false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(alice_wsol.pubkey(), false),
                AccountMeta::new(alice_w.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("wrap 2 SOL ok");

    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[ix_transfer_checked(TOKEN_2022_PK, alice_w.pubkey(), wrapped_mint, bob_w.pubkey(), alice.pubkey(), 1_000_000_000, 9)],
    )
    .expect("transfer wrapped wSOL");

    // Crank harvest + burn -> stages 10% of 30_000_000 = 3_000_000 wSOL in `treasury`!
    send_ix(
        &mut svm,
        &cranker,
        &[&cranker],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &[13u8],
            vec![
                AccountMeta::new_readonly(cranker.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new(wsol_pk, false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(fee_vault, false),
                AccountMeta::new(treasury, false),
                AccountMeta::new(fee_vault, false),
                AccountMeta::new(fee_vault, false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                AccountMeta::new(bob_w.pubkey(), false),
            ],
        )],
    )
    .expect("wSOL harvest crank ok");
    assert_eq!(read_token_amount(&svm, &treasury), 3_000_000);

    // 3. Test `flush_wsol_protocol_fees` (#[discrim = 14]) with ADVERSARIAL prefund dust on BOTH PDAs (#766 #5)!
    let (wsol_buf, _) = Pubkey::find_program_address(&[WRAP_WSOL_UNWRAP_SEED, vault_pda.as_ref()], &TORO_PROTOCOL_PK);
    let (sol_bridge, _) = Pubkey::find_program_address(&[WRAP_SOL_BRIDGE_SEED, vault_pda.as_ref()], &TORO_PROTOCOL_PK);
    let vault_toro_sink = create_token_account(
        &mut svm,
        &creator,
        TOKEN_2022_PK,
        TOROSOL_MINT_PK,
        vault_pda,
        T22_ACCOUNT_TRANSFER_FEE_LEN as u64,
    );

    // Troll pre-funds `wsol_unwrap_buffer` with 500_000 lamports AND `sol_bridge` with 1 lamport!
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[
            ix_system_transfer(creator.pubkey(), wsol_buf, 500_000),
            ix_system_transfer(creator.pubkey(), sol_bridge, 1),
        ],
    )
    .expect("troll prefund dust");

    let build_flush_ix = |sp_prog: Pubkey, min_burned: u64| {
        let mut d = vec![14u8];
        d.extend_from_slice(&min_burned.to_le_bytes());
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &d,
            vec![
                AccountMeta::new(cranker.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new_readonly(wsol_pk, false),
                AccountMeta::new(treasury, false),
                AccountMeta::new(wsol_buf, false),
                AccountMeta::new(sol_bridge, false),
                AccountMeta::new_readonly(sp_prog, false),
                AccountMeta::new(pk(&TOROSOL_STAKE_POOL), false),
                AccountMeta::new_readonly(pk(&TOROSOL_WITHDRAW_AUTHORITY), false),
                AccountMeta::new(pk(&TOROSOL_RESERVE_STAKE), false),
                AccountMeta::new(pk(&TOROSOL_MANAGER_FEE_ACCOUNT), false),
                AccountMeta::new(TOROSOL_MINT_PK, false),
                AccountMeta::new(vault_toro_sink.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )
    };
    // Adversarial: spoofed StakePool program REJECTED!
    assert!(
        send_ix(&mut svm, &cranker, &[&cranker], &[build_flush_ix(spoof_sp_prog, 1)]).is_err(),
        "spoofed StakePool program must reject!"
    );

    let cranker_lamports_pre = svm.get_account(&addr(&cranker.pubkey())).unwrap().lamports;
    let toro_supply_pre = read_mint_supply(&svm, &TOROSOL_MINT_PK);
    let flush_meta = send_ix(&mut svm, &cranker, &[&cranker], &[build_flush_ix(pk(&TOROSOL_STAKE_POOL_PROGRAM), 1)])
        .expect("flush_wsol_protocol_fees ok");
    assert_eq!(
        count_emit_cpi_events(&flush_meta),
        2,
        "flush_wsol_protocol_fees must emit_cpi! ToroSolBurnedToSink + WsolProtocolFeesFlushed"
    );

    // Exact total SOL swept = 3_000_000 wSOL + 500_000 prefund troll dust + 1 sol_bridge troll dust = 3_500_001!
    let expected_toro_burned = (3_500_001u128 * u128::from(sp_supply) / u128::from(sp_total_lamports)) as u64;
    assert_eq!(read_token_amount(&svm, &treasury), 0);
    assert_eq!(
        svm.get_account(&addr(&sol_bridge)).map(|a| a.lamports).unwrap_or(0),
        0,
        "sol_bridge must exit at exact 0 lamports!"
    );
    // Cranker only paid base tx fee (5_000 lamports), NEVER over-credited troll dust and NEVER lost rent!
    let cranker_lamports_post = svm.get_account(&addr(&cranker.pubkey())).unwrap().lamports;
    assert!(
        cranker_lamports_post <= cranker_lamports_pre && cranker_lamports_pre - cranker_lamports_post <= 10_000,
        "cranker exact-fronted rent invariant violated: pre={} post={}",
        cranker_lamports_pre,
        cranker_lamports_post
    );
    assert_eq!(read_protocol_config(&svm, &config_pda).total_torosol_burned, expected_toro_burned);
    assert_eq!(read_protocol_config(&svm, &config_pda).total_sol_burned_to_sink, 3_500_001);
    assert_eq!(read_mint_supply(&svm, &TOROSOL_MINT_PK), toro_supply_pre); // minted & immediately burned net 0 supply delta, reserve stake grew by +3_500_001 -> toroSOL NAV strictly rose!

    // 4. Test `crank_wrap_fee_levers` (#[discrim = 16]): same-slot TWAP no-op + multi-slot observation!
    let build_lever_crank = || {
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &[16u8],
            vec![
                AccountMeta::new_readonly(cranker.pubkey(), true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new_readonly(escrow, false),
                AccountMeta::new(fee_vault, false),
                AccountMeta::new(fee_vault, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )
    };
    let lc1 = send_ix(&mut svm, &cranker, &[&cranker], &[build_lever_crank()]).expect("same-slot lever crank ok");
    assert_eq!(count_emit_cpi_events(&lc1), 1);
    svm.engine.clock.unix_timestamp += 30;
    svm.warp_to_slot(1_075);
    let lc2 = send_ix(&mut svm, &cranker, &[&cranker], &[build_lever_crank()]).expect("advanced-slot lever crank ok");
    assert_eq!(count_emit_cpi_events(&lc2), 1);

    // 5. Test optional `enable_transfer_hook == 1` mint creation sizing (346 B mint / 183 B fee_vault)!
    let (v_hook, m_hook, _, fv_hook, tr_hook) = derive_wrap_pdas(&wsol_pk, 1);
    let (_, _, esc_hook, _, _) = derive_wrap_pdas(&wsol_pk, 1);
    let mut hook_params = params;
    hook_params.enable_transfer_hook = 1;
    let hook_create_data = toro_ix::CreateWrappedMint {
        vault_id: 1,
        params: hook_params,
    }
    .data();
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &hook_create_data,
            vec![
                AccountMeta::new(creator.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(v_hook, false),
                AccountMeta::new_readonly(wsol_pk, false),
                AccountMeta::new(m_hook, false),
                AccountMeta::new(esc_hook, false),
                AccountMeta::new(fv_hook, false),
                AccountMeta::new(tr_hook, false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("create_wrapped_mint with enable_transfer_hook=1 ok");
    assert_eq!(svm.get_account(&addr(&m_hook)).unwrap().data.len(), T22_MINT_TRANSFER_FEE_HOOK_LEN);
    assert_eq!(svm.get_account(&addr(&fv_hook)).unwrap().data.len(), T22_ACCOUNT_TRANSFER_FEE_HOOK_LEN);

    println!(
        "WRAP_FLUSH_WSOL_AND_LEVERS_LEAN_SVM_OK flush_cu={} lever_cu={} torosol_burned={}",
        flush_meta.compute_units_consumed,
        lc2.compute_units_consumed,
        expected_toro_burned
    );
}

#[test]
fn wrap_recursive_pr694_shield_stacking_base_to_wrap1_to_wrap2_on_lean_svm_jit() {
    let mut svm = setup_lean_svm();
    let creator = Keypair::new();
    let alice = Keypair::new();
    let bob = Keypair::new();
    let buyer = Keypair::new();
    for kp in [&creator, &alice, &bob, &buyer] {
        svm.airdrop(&addr(&kp.pubkey()), 10_000_000_000).unwrap();
    }
    let (config_pda, event_auth) = init_protocol(&mut svm, &creator);

    // Seed Base Layer: canonical TOROSOL_MINT (200 bps T22 transfer fee)
    seed_t22_fee_mint_at(&mut svm, TOROSOL_MINT_PK, creator.pubkey(), 9, 0, 200, u64::MAX);
    let alice_toro = create_token_account(
        &mut svm,
        &creator,
        TOKEN_2022_PK,
        TOROSOL_MINT_PK,
        alice.pubkey(),
        T22_ACCOUNT_TRANSFER_FEE_LEN as u64,
    );
    let buyer_toro = create_token_account(
        &mut svm,
        &creator,
        TOKEN_2022_PK,
        TOROSOL_MINT_PK,
        buyer.pubkey(),
        T22_ACCOUNT_TRANSFER_FEE_LEN as u64,
    );
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[
            ix_mint_to(TOKEN_2022_PK, TOROSOL_MINT_PK, alice_toro.pubkey(), creator.pubkey(), 2_000_000),
            ix_mint_to(TOKEN_2022_PK, TOROSOL_MINT_PK, buyer_toro.pubkey(), creator.pubkey(), 500_000),
        ],
    )
    .expect("mint toroSOL");

    // 1. Shield x1 (`WrapVault1`, depth = 1): `toroSOL -> wToroSOL` (Balanced 150 bps T22)
    let (v1, m1, esc1, fv1, tr1) = derive_wrap_pdas(&TOROSOL_MINT_PK, 0);
    let mut p1 = default_wrap_params();
    p1.aggro_preset = AggroPreset::Balanced as u8; // 150 bps
    p1.wrap_referral_bps = 0;
    p1.creator_harvest_bps = 0;
    p1.crank_tip_bps = 0;
    let d1 = toro_ix::CreateWrappedMint {
        vault_id: 0,
        params: p1,
    }
    .data();
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &d1,
            vec![
                AccountMeta::new(creator.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(v1, false),
                AccountMeta::new_readonly(TOROSOL_MINT_PK, false),
                AccountMeta::new(m1, false),
                AccountMeta::new(esc1, false),
                AccountMeta::new(fv1, false),
                AccountMeta::new(tr1, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("create WrapVault1 (Shield x1) ok");
    assert_eq!(read_wrap_vault(&svm, &v1).wrap_depth, 1);

    // 2. Shield x2 (`WrapVault2`, depth = 2): `wToroSOL -> wwToroSOL` (MostAggro 300 bps T22)!
    //    Pass verified parent `v1` in `remaining_accounts` -> auto-detects `wrap_depth = 2`!
    let (v2, m2, esc2, fv2, tr2) = derive_wrap_pdas(&m1, 0);
    let mut p2 = p1;
    p2.aggro_preset = AggroPreset::MostAggro as u8; // 300 bps
    let d2 = toro_ix::CreateWrappedMint {
        vault_id: 0,
        params: p2,
    }
    .data();
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &d2,
            vec![
                AccountMeta::new(creator.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(v2, false),
                AccountMeta::new_readonly(m1, false),
                AccountMeta::new(m2, false),
                AccountMeta::new(esc2, false),
                AccountMeta::new(fv2, false),
                AccountMeta::new(tr2, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                AccountMeta::new_readonly(v1, false), // parent WrapVault -> verified depth=2!
            ],
        )],
    )
    .expect("create WrapVault2 (Shield x2) ok");
    assert_eq!(read_wrap_vault(&svm, &v2).wrap_depth, 2);
    assert_eq!(svm.get_account(&addr(&esc2)).unwrap().data.len(), T22_ACCOUNT_TRANSFER_FEE_LEN);

    // 3. Alice wraps 1_000_000 toroSOL -> receives 980_000 wToroSOL (200bp underlying T22 fee safe!)
    let alice_w1 = create_token_account(&mut svm, &creator, TOKEN_2022_PK, m1, alice.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let buyer_w1 = create_token_account(&mut svm, &creator, TOKEN_2022_PK, m1, buyer.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let alice_w2 = create_token_account(&mut svm, &creator, TOKEN_2022_PK, m2, alice.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let bob_w2 = create_token_account(&mut svm, &creator, TOKEN_2022_PK, m2, bob.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);

    let mut w1_data = vec![11u8];
    w1_data.extend_from_slice(&1_000_000u64.to_le_bytes());
    w1_data.extend_from_slice(&980_000u64.to_le_bytes());
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &w1_data,
            vec![
                AccountMeta::new_readonly(alice.pubkey(), true),
                AccountMeta::new(v1, false),
                AccountMeta::new(TOROSOL_MINT_PK, false),
                AccountMeta::new(m1, false),
                AccountMeta::new(esc1, false),
                AccountMeta::new(alice_toro.pubkey(), false),
                AccountMeta::new(alice_w1.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("wrap Layer 1 (toroSOL -> wToroSOL) ok");
    assert_eq!(read_token_amount(&svm, &alice_w1.pubkey()), 980_000);

    // 4. Alice recursively wraps 800_000 wToroSOL -> wwToroSOL!
    //    Layer 1's 150bp T22 fee withholds 12_000 wToroSOL on `esc2` -> exact `actual_in = 788_000` minted!
    let mut w2_data = vec![11u8];
    w2_data.extend_from_slice(&800_000u64.to_le_bytes());
    w2_data.extend_from_slice(&788_000u64.to_le_bytes());
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &w2_data,
            vec![
                AccountMeta::new_readonly(alice.pubkey(), true),
                AccountMeta::new(v2, false),
                AccountMeta::new(m1, false),
                AccountMeta::new(m2, false),
                AccountMeta::new(esc2, false),
                AccountMeta::new(alice_w1.pubkey(), false),
                AccountMeta::new(alice_w2.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("recursive wrap Layer 2 (wToroSOL -> wwToroSOL) ok");
    assert_eq!(read_token_amount(&svm, &esc2), 788_000);
    assert_eq!(read_token_amount(&svm, &alice_w2.pubkey()), 788_000);

    // 5. Crank Layer 1 harvesting the 12_000 wToroSOL withheld right off `esc2`!!
    //    -> Burns 10_800 wToroSOL (lifting `floor_1`) AND directly burns 1_200 `toroSOL` from `esc1` into `burnt-toroSOL`!
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &[13u8],
            vec![
                AccountMeta::new_readonly(creator.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(v1, false),
                AccountMeta::new(TOROSOL_MINT_PK, false),
                AccountMeta::new(m1, false),
                AccountMeta::new(esc1, false),
                AccountMeta::new(fv1, false),
                AccountMeta::new(tr1, false),
                AccountMeta::new(fv1, false),
                AccountMeta::new(fv1, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                AccountMeta::new(esc2, false), // Harvest wToroSOL fees withheld on Layer 2's escrow!
            ],
        )],
    )
    .expect("crank Layer 1 from Layer 2 escrow ok");

    // 6. Transfer 500_000 wwToroSOL (Alice -> Bob: MostAggro 300bp = 15_000 withheld) & crank Layer 2!
    //    -> Burns 13_500 wwToroSOL (lifting `floor_2`) AND stages 1_500 wToroSOL into `tr2`!
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[ix_transfer_checked(TOKEN_2022_PK, alice_w2.pubkey(), m2, bob_w2.pubkey(), alice.pubkey(), 500_000, 9)],
    )
    .expect("transfer wwToroSOL");
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &[13u8],
            vec![
                AccountMeta::new_readonly(creator.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(v2, false),
                AccountMeta::new(m1, false),
                AccountMeta::new(m2, false),
                AccountMeta::new(esc2, false),
                AccountMeta::new(fv2, false),
                AccountMeta::new(tr2, false),
                AccountMeta::new(fv2, false),
                AccountMeta::new(fv2, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                AccountMeta::new(bob_w2.pubkey(), false),
            ],
        )],
    )
    .expect("crank Layer 2 ok");

    // 7. Buyer claims Layer 2's `wToroSOL` protocol fees via Dutch auction burning MORE `toroSOL`!
    svm.engine.clock.unix_timestamp += 100;
    svm.warp_to_slot(1_250);
    let mut buy_d = vec![15u8];
    buy_d.extend_from_slice(&1_000u64.to_le_bytes());
    buy_d.extend_from_slice(&1u64.to_le_bytes());
    send_ix(
        &mut svm,
        &buyer,
        &[&buyer],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &buy_d,
            vec![
                AccountMeta::new_readonly(buyer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(v2, false),
                AccountMeta::new_readonly(m1, false),
                AccountMeta::new(tr2, false),
                AccountMeta::new(buyer_w1.pubkey(), false),
                AccountMeta::new(TOROSOL_MINT_PK, false),
                AccountMeta::new(buyer_toro.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("Layer 2 Dutch auction toroSOL burn ok");

    // 8. Verify STACKED MONOTONIC FLOOR (`floor_1 * floor_2 > floor_1 > 1.0` & `> floor_2 > 1.0`) + dual `burnt-toroSOL`!
    let e1 = read_token_amount(&svm, &esc1) as u128;
    let s1 = read_mint_supply(&svm, &m1) as u128;
    let e2 = read_token_amount(&svm, &esc2) as u128;
    let s2 = read_mint_supply(&svm, &m2) as u128;
    assert!(e1 > s1, "Layer 1 floor strictly > 1.0 ({e1}/{s1})");
    assert!(e2 > s2, "Layer 2 floor strictly > 1.0 ({e2}/{s2})");
    // Exact cross-multiplied stacked floor proof: (e1 * e2) / (s1 * s2) > e1/s1 AND > e2/s2!
    assert!(e1 * e2 > s1 * s2 && (e1 * e2) * s1 > e1 * (s1 * s2));
    assert_eq!(
        read_protocol_config(&svm, &config_pda).total_torosol_burned,
        1_200 + 1_000,
        "BOTH Layer 1 direct burn (1_200) AND Layer 2 auction burn (1_000) hit burnt-toroSOL sink!"
    );

    // 9. Unwind Layer 2 -> Layer 1 -> Base (`wwToroSOL -> wToroSOL -> toroSOL`) and confirm appreciated gross rates!
    let mut u2_d = vec![12u8];
    u2_d.extend_from_slice(&100_000u64.to_le_bytes());
    u2_d.extend_from_slice(&1u64.to_le_bytes());
    let alice_w1_pre = read_token_amount(&svm, &alice_w1.pubkey());
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &u2_d,
            vec![
                AccountMeta::new_readonly(alice.pubkey(), true),
                AccountMeta::new(v2, false),
                AccountMeta::new_readonly(m1, false),
                AccountMeta::new(m2, false),
                AccountMeta::new(esc2, false),
                AccountMeta::new(alice_w2.pubkey(), false),
                AccountMeta::new(alice_w1.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("unwrap Layer 2 ok");
    let w1_from_u2 = read_token_amount(&svm, &alice_w1.pubkey()) - alice_w1_pre;
    assert!(w1_from_u2 > 98_500, "Layer 2 unwrap delivered appreciated wToroSOL (net post 150bp fee = {w1_from_u2})");

    let mut u1_d = vec![12u8];
    u1_d.extend_from_slice(&w1_from_u2.to_le_bytes());
    u1_d.extend_from_slice(&1u64.to_le_bytes());
    let alice_toro_pre = read_token_amount(&svm, &alice_toro.pubkey());
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &u1_d,
            vec![
                AccountMeta::new_readonly(alice.pubkey(), true),
                AccountMeta::new(v1, false),
                AccountMeta::new_readonly(TOROSOL_MINT_PK, false),
                AccountMeta::new(m1, false),
                AccountMeta::new(esc1, false),
                AccountMeta::new(alice_w1.pubkey(), false),
                AccountMeta::new(alice_toro.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("unwrap Layer 1 ok");
    let toro_from_u1 = read_token_amount(&svm, &alice_toro.pubkey()) - alice_toro_pre;
    assert!(toro_from_u1 > 0);
    println!(
        "WRAP_RECURSIVE_SHIELD_STACKING_OK depth1=1 depth2=2 floor1={e1}/{s1} floor2={e2}/{s2} stacked_bps={} torosol_burned=2200",
        ((e1 * e2 * 10_000) / (s1 * s2))
    );
}

#[test]
fn wrap_v21_60_40_auto_lp_credit_and_burn_share_cap_on_lean_svm_jit() {
    use anchor_lang::Discriminator;

    let mut svm = setup_lean_svm();
    let creator = Keypair::new();
    let alice = Keypair::new();
    let bob = Keypair::new();
    let cranker = Keypair::new();
    for kp in [&creator, &alice, &bob, &cranker] {
        svm.airdrop(&addr(&kp.pubkey()), 10_000_000_000).unwrap();
    }
    let (config_pda, event_auth) = init_protocol(&mut svm, &creator);
    let usdc_mint = create_spl_mint(&mut svm, &creator, 6);
    let (vault_pda, wrapped_mint, escrow, fee_vault, treasury) =
        derive_wrap_pdas(&usdc_mint.pubkey(), 42);

    // 1. P2-5 (#924): `burn_share_bps > 9_000` (e.g. 9_001 or 10_000 = 0% Auto-LP) MUST REJECT!
    let make_create = |burn_bps: u16| {
        let mut p = default_wrap_params();
        p.aggro_preset = AggroPreset::MostAggro as u8; // 300 bps T22 transfer fee
        p.wrap_referral_bps = 0;
        p.creator_harvest_bps = 0;
        p.crank_tip_bps = 50;
        p.burn_share_bps = burn_bps;
        let data = toro_ix::CreateWrappedMint {
            vault_id: 42,
            params: p,
        }
        .data();
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &data,
            vec![
                AccountMeta::new(creator.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new_readonly(usdc_mint.pubkey(), false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(fee_vault, false),
                AccountMeta::new(treasury, false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )
    };
    assert!(
        send_ix(&mut svm, &creator, &[&creator], &[make_create(9_001)]).is_err(),
        "P2-5: burn_share_bps = 9_001 must reject!"
    );
    assert!(
        send_ix(&mut svm, &creator, &[&creator], &[make_create(10_000)]).is_err(),
        "P2-5: burn_share_bps = 10_000 (0% Auto-LP) must reject!"
    );
    send_ix(&mut svm, &creator, &[&creator], &[make_create(6_000)])
        .expect("create WrapVault with 60/40 burn_share_bps=6000 ok");
    assert_eq!(read_wrap_vault(&svm, &vault_pda).burn_share_bps, 6_000);
    assert_eq!(read_wrap_vault(&svm, &vault_pda).managed_pair, Address::default());

    // 2. Seed canonical ManagedPair PDA `["managed-pair", wrapped_mint]` + its PDA-owned `pair_asset_ata`
    //    AND a spoofed auxiliary PDA-owned token account (#936 regression!).
    let (managed_pair_pda, mp_bump) =
        Pubkey::find_program_address(&[MANAGED_PAIR_SEED, wrapped_mint.as_ref()], &TORO_PROTOCOL_PK);
    let pair_asset_ata = create_token_account(
        &mut svm,
        &creator,
        TOKEN_2022_PK,
        wrapped_mint,
        managed_pair_pda,
        T22_ACCOUNT_TRANSFER_FEE_LEN as u64,
    );
    let spoof_pair_ata = create_token_account(
        &mut svm,
        &creator,
        TOKEN_2022_PK,
        wrapped_mint,
        managed_pair_pda,
        T22_ACCOUNT_TRANSFER_FEE_LEN as u64,
    );
    let mut mp_bytes = vec![0u8; 8 + core::mem::size_of::<ManagedPair>()];
    mp_bytes[0..8].copy_from_slice(ManagedPair::DISCRIMINATOR);
    {
        let mp: &mut ManagedPair = bytemuck::from_bytes_mut(&mut mp_bytes[8..]);
        mp.asset_mint = addr(&wrapped_mint);
        mp.torosol_mint = TOROSOL_MINT;
        mp.backing_account = addr(&vault_pda);
        mp.backing_program = addr(&TORO_PROTOCOL_PK);
        mp.pair_asset_ata = addr(&pair_asset_ata.pubkey());
        mp.asset_decimals = 6;
        mp.bump = mp_bump;
    }
    svm.set_account(
        addr(&managed_pair_pda),
        Account {
            lamports: 20_000_000,
            data: mp_bytes,
            owner: addr(&TORO_PROTOCOL_PK),
            executable: false,
            rent_epoch: 0,
        },
    )
    .expect("seed canonical ManagedPair");

    // 3. Alice wraps 1_000_000 USDC and transfers 500_000 wrapped -> Bob (300bp = 15_000 withheld!)
    let alice_usdc = create_token_account(&mut svm, &creator, TOKEN_PROGRAM_PK, usdc_mint.pubkey(), alice.pubkey(), 165);
    let alice_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, alice.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let bob_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, bob.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let cranker_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, cranker.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[ix_mint_to(TOKEN_PROGRAM_PK, usdc_mint.pubkey(), alice_usdc.pubkey(), creator.pubkey(), 2_000_000)],
    )
    .unwrap();

    let mut wrap_d = vec![11u8];
    wrap_d.extend_from_slice(&1_000_000u64.to_le_bytes());
    wrap_d.extend_from_slice(&1_000_000u64.to_le_bytes());
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &wrap_d,
            vec![
                AccountMeta::new_readonly(alice.pubkey(), true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new(usdc_mint.pubkey(), false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(alice_usdc.pubkey(), false),
                AccountMeta::new(alice_w.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("wrap 1_000_000 ok");
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[ix_transfer_checked(TOKEN_2022_PK, alice_w.pubkey(), wrapped_mint, bob_w.pubkey(), alice.pubkey(), 500_000, 6)],
    )
    .expect("transfer 500_000 wrapped ok");

    let build_crank_with_tail = |tail: Vec<AccountMeta>| {
        let mut metas = vec![
            AccountMeta::new_readonly(cranker.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(usdc_mint.pubkey(), false),
            AccountMeta::new(wrapped_mint, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new(fee_vault, false),
            AccountMeta::new(treasury, false),
            AccountMeta::new(cranker_w.pubkey(), false),
            AccountMeta::new(fee_vault, false),
            AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
        ];
        metas.extend(tail);
        Instruction::new_with_bytes(TORO_PROTOCOL_PK, &[13u8], metas)
    };

    // 4a. Adversarial: readonly ManagedPair MUST reject!
    assert!(
        send_ix(
            &mut svm,
            &cranker,
            &[&cranker],
            &[build_crank_with_tail(vec![
                AccountMeta::new(bob_w.pubkey(), false),
                AccountMeta::new_readonly(managed_pair_pda, false),
                AccountMeta::new(pair_asset_ata.pubkey(), false),
            ])],
        )
        .is_err(),
        "readonly ManagedPair must reject!"
    );

    // 4b. Adversarial #936: spoofed auxiliary PDA-owned ATA (`!= mp.pair_asset_ata`) MUST reject!
    assert!(
        send_ix(
            &mut svm,
            &cranker,
            &[&cranker],
            &[build_crank_with_tail(vec![
                AccountMeta::new(bob_w.pubkey(), false),
                AccountMeta::new(managed_pair_pda, false),
                AccountMeta::new(spoof_pair_ata.pubkey(), false),
            ])],
        )
        .is_err(),
        "spoofed auxiliary PDA-owned ATA (!= mp.pair_asset_ata) must reject!"
    );

    // 4c. Real P2-1 60/40 Auto-LP crank!
    //     harvested = 15_000:
    //       protocol (10%) = 1_500 -> unwrapped 1_500 to treasury
    //       crank_tip (0.5%) = 75 -> transferred to cranker_w
    //       remainder = 13_425 -> 60% Burn = 8_055 (+ 1_500 proto = 9_555 total supply burned!)
    //                          -> 40% Auto-LP = 5_370 transferred to pair_asset_ata!
    //       T22 transfer fee (300bp) on 5_370 = ceil(5_370 * 300 / 10_000) = 162 withheld on pair_asset_ata!
    //       Exact net received = 5_370 - 162 = 5_208 -> atomically credited to `mp.pending_add_liq_asset`!
    let crank_meta = send_ix(
        &mut svm,
        &cranker,
        &[&cranker],
        &[build_crank_with_tail(vec![
            AccountMeta::new(bob_w.pubkey(), false),
            AccountMeta::new(managed_pair_pda, false),
            AccountMeta::new(pair_asset_ata.pubkey(), false),
        ])],
    )
    .expect("v2.1 60/40 wrap_crank_harvest_and_burn ok");

    let esc_after = read_token_amount(&svm, &escrow);
    let sup_after = read_mint_supply(&svm, &wrapped_mint);
    assert_eq!(esc_after, 1_000_000 - 1_500);
    assert_eq!(sup_after, 1_000_000 - 9_555);
    assert!(
        u128::from(esc_after) * 1_000_000u128 > 1_000_000u128 * u128::from(sup_after),
        "60/40 crank MUST still strictly appreciate PR #694 backing floor!"
    );
    let pair_ata_bal = read_token_amount(&svm, &pair_asset_ata.pubkey());
    assert_eq!(pair_ata_bal, 5_208, "exact net-of-300bp-T22-fee balance in pair_asset_ata");
    let mp_acc = svm.get_account(&addr(&managed_pair_pda)).unwrap();
    let mp_after: &ManagedPair = bytemuck::from_bytes(&mp_acc.data[8..]);
    assert_eq!(
        mp_after.pending_add_liq_asset, 5_208,
        "ManagedPair.pending_add_liq_asset MUST equal exact net-of-T22 delta (zero phantom over-credit!)"
    );
    assert_eq!(
        read_wrap_vault(&svm, &vault_pda).managed_pair,
        addr(&managed_pair_pda),
        "WrapVault.managed_pair MUST bind to canonical ManagedPair PDA!"
    );

    // 4d. Second crank in reverse trailing order `[pair_asset_ata, managed_pair]` automatically
    //     harvests the 162 withheld tokens sitting on `pair_asset_ata` from the 1st 40% transfer!
    let crank2_meta = send_ix(
        &mut svm,
        &cranker,
        &[&cranker],
        &[build_crank_with_tail(vec![
            AccountMeta::new(pair_asset_ata.pubkey(), false),
            AccountMeta::new(managed_pair_pda, false),
        ])],
    )
    .expect("2nd crank harvesting withheld fee off pair_asset_ata ok");
    let mp_acc2 = svm.get_account(&addr(&managed_pair_pda)).unwrap();
    let mp_after2: &ManagedPair = bytemuck::from_bytes(&mp_acc2.data[8..]);
    assert!(
        mp_after2.pending_add_liq_asset > 5_208,
        "2nd crank must compound withheld fee off pair_asset_ata back into pending_add_liq_asset!"
    );
    assert_eq!(
        mp_after2.pending_add_liq_asset,
        read_token_amount(&svm, &pair_asset_ata.pubkey()),
        "pending_add_liq_asset MUST stay 100% 1:1 solvent with pair_asset_ata balance!"
    );

    println!(
        "WRAP_V21_60_40_AUTO_LP_OK crank1_cu={} crank2_cu={} credited_1=5208 credited_2={} floor={}/{}",
        crank_meta.compute_units_consumed,
        crank2_meta.compute_units_consumed,
        mp_after2.pending_add_liq_asset,
        esc_after,
        sup_after
    );
}

#[test]
fn wrap_v21_safety_invariants_972_hostile_extensions_creator_ata_fallback_and_auction_floor() {
    use toro_protocol::wrap::{DEFAULT_AUCTION_START_PRICE_TOROSOL, PYUSD_MINT};

    let mut svm = setup_lean_svm();
    let creator = Keypair::new();
    let alice = Keypair::new();
    let bob = Keypair::new();
    let buyer = Keypair::new();
    for kp in [&creator, &alice, &bob, &buyer] {
        svm.airdrop(&addr(&kp.pubkey()), 10_000_000_000).unwrap();
    }
    let (config_pda, event_auth) = init_protocol(&mut svm, &creator);
    seed_t22_fee_mint_at(&mut svm, TOROSOL_MINT_PK, creator.pubkey(), 9, 0, 200, u64::MAX);
    let buyer_toro = create_token_account(
        &mut svm,
        &creator,
        TOKEN_2022_PK,
        TOROSOL_MINT_PK,
        buyer.pubkey(),
        T22_ACCOUNT_TRANSFER_FEE_LEN as u64,
    );
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[ix_mint_to(TOKEN_2022_PK, TOROSOL_MINT_PK, buyer_toro.pubkey(), creator.pubkey(), 50_000_000)],
    )
    .unwrap();

    // Helper to seed a Token-2022 mint with a single TLV extension.
    let seed_t22_ext_mint = |svm: &mut LeanSvm, mint_pk: Pubkey, ext_type: u16, ext_payload: &[u8]| {
        let mut data = vec![0u8; T22_TLV_START + 4 + ext_payload.len()];
        data[0..4].copy_from_slice(&[1, 0, 0, 0]);
        data[4..36].copy_from_slice(creator.pubkey().as_ref());
        data[44] = 6;
        data[45] = 1;
        data[165] = 1; // AccountType::Mint
        data[T22_TLV_START..T22_TLV_START + 2].copy_from_slice(&ext_type.to_le_bytes());
        data[T22_TLV_START + 2..T22_TLV_START + 4].copy_from_slice(&(ext_payload.len() as u16).to_le_bytes());
        data[T22_TLV_START + 4..].copy_from_slice(ext_payload);
        svm.set_account(
            addr(&mint_pk),
            Account {
                lamports: 10_000_000,
                data,
                owner: TOKEN_2022_PROGRAM_ID,
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();
    };

    let try_create_for_mint = |svm: &mut LeanSvm, underlying: Pubkey, tp: Pubkey, extra_rem: Vec<AccountMeta>| {
        let (v, wm, esc, fv, tr) = derive_wrap_pdas(&underlying, 0);
        let mut p = default_wrap_params();
        p.wrap_referral_bps = 0;
        p.crank_tip_bps = 0;
        p.creator_harvest_bps = 500;
        let data = toro_ix::CreateWrappedMint { vault_id: 0, params: p }.data();
        let mut metas = vec![
            AccountMeta::new(creator.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(v, false),
            AccountMeta::new_readonly(underlying, false),
            AccountMeta::new(wm, false),
            AccountMeta::new(esc, false),
            AccountMeta::new(fv, false),
            AccountMeta::new(tr, false),
            AccountMeta::new_readonly(tp, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
        ];
        metas.extend(extra_rem);
        send_ix(svm, &creator, &[&creator], &[Instruction::new_with_bytes(TORO_PROTOCOL_PK, &data, metas)])
    };

    // 1. Hostile underlying T22 extension gate (#972):
    // 1a. Non-PYUSD/USDG PermanentDelegate (ext 12, 32B delegate) -> MUST REJECT!
    let hostile_pd = Keypair::new().pubkey();
    seed_t22_ext_mint(&mut svm, hostile_pd, 12, creator.pubkey().as_ref());
    assert!(
        try_create_for_mint(&mut svm, hostile_pd, TOKEN_2022_PK, vec![]).is_err(),
        "hostile PermanentDelegate underlying must reject!"
    );

    // 1b. DefaultAccountState=Frozen (ext 6, byte 2) -> MUST REJECT!
    let hostile_frozen = Keypair::new().pubkey();
    seed_t22_ext_mint(&mut svm, hostile_frozen, 6, &[2u8]);
    assert!(
        try_create_for_mint(&mut svm, hostile_frozen, TOKEN_2022_PK, vec![]).is_err(),
        "DefaultAccountState=Frozen underlying must reject!"
    );

    // 1c. External TransferHook != crate::ID (ext 36, 32B auth + 32B foreign prog) -> MUST REJECT!
    let hostile_hook = Keypair::new().pubkey();
    let mut hook_payload = [0u8; 64];
    hook_payload[0..32].copy_from_slice(creator.pubkey().as_ref());
    hook_payload[32..64].copy_from_slice(Keypair::new().pubkey().as_ref());
    seed_t22_ext_mint(&mut svm, hostile_hook, 36, &hook_payload);
    assert!(
        try_create_for_mint(&mut svm, hostile_hook, TOKEN_2022_PK, vec![]).is_err(),
        "external TransferHook != crate::ID must reject!"
    );

    // 1d. Verified Paxos PYUSD with PermanentDelegate -> MUST SUCCEED (#972 / #848)!
    let pyusd_pk = pk(&PYUSD_MINT);
    seed_t22_ext_mint(&mut svm, pyusd_pk, 12, creator.pubkey().as_ref());
    try_create_for_mint(&mut svm, pyusd_pk, TOKEN_2022_PK, vec![])
        .expect("verified PYUSD with PermanentDelegate must be allowed!");

    // 2. Graceful creator_fee_ata fallback (uninitialized SystemProgram ATA never bricks burns!)
    //    + Dutch auction quiet-day `min_bid` collapse recovery (`2_000 -> >= 10_000_000`)!
    let usdc_mint = create_spl_mint(&mut svm, &creator, 6);
    let uninit_creator_ata = Keypair::new().pubkey(); // NEVER initialized (SystemProgram, 0 bytes!)
    try_create_for_mint(
        &mut svm,
        usdc_mint.pubkey(),
        TOKEN_PROGRAM_PK,
        vec![AccountMeta::new_readonly(uninit_creator_ata, false)],
    )
    .expect("create vault with uninitialized creator_fee_account ok");
    let (v, wm, esc, fv, tr) = derive_wrap_pdas(&usdc_mint.pubkey(), 0);

    let alice_u = create_token_account(&mut svm, &creator, TOKEN_PROGRAM_PK, usdc_mint.pubkey(), alice.pubkey(), 165);
    let buyer_u = create_token_account(&mut svm, &creator, TOKEN_PROGRAM_PK, usdc_mint.pubkey(), buyer.pubkey(), 165);
    let alice_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wm, alice.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let bob_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wm, bob.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    send_ix(&mut svm, &creator, &[&creator], &[ix_mint_to(TOKEN_PROGRAM_PK, usdc_mint.pubkey(), alice_u.pubkey(), creator.pubkey(), 2_000_000)]).unwrap();

    let mut w_d = vec![11u8];
    w_d.extend_from_slice(&1_000_000u64.to_le_bytes());
    w_d.extend_from_slice(&1_000_000u64.to_le_bytes());
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &w_d,
            vec![
                AccountMeta::new_readonly(alice.pubkey(), true),
                AccountMeta::new(v, false),
                AccountMeta::new(usdc_mint.pubkey(), false),
                AccountMeta::new(wm, false),
                AccountMeta::new(esc, false),
                AccountMeta::new(alice_u.pubkey(), false),
                AccountMeta::new(alice_w.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .unwrap();
    send_ix(&mut svm, &alice, &[&alice], &[ix_transfer_checked(TOKEN_2022_PK, alice_w.pubkey(), wm, bob_w.pubkey(), alice.pubkey(), 200_000, 6)]).unwrap();

    // Crank with uninitialized `uninit_creator_ata`: MUST SUCCEED with `eff_creator_bps = 0` (never bricks burns!)
    let crank_uninit = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &[13u8],
        vec![
            AccountMeta::new_readonly(creator.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(v, false),
            AccountMeta::new(usdc_mint.pubkey(), false),
            AccountMeta::new(wm, false),
            AccountMeta::new(esc, false),
            AccountMeta::new(fv, false),
            AccountMeta::new(tr, false),
            AccountMeta::new(fv, false),
            AccountMeta::new(uninit_creator_ata, false), // uninitialized -> gracefully degrades to 0!
            AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            AccountMeta::new(bob_w.pubkey(), false),
        ],
    );
    send_ix(&mut svm, &creator, &[&creator], &[crank_uninit])
        .expect("uninitialized creator_fee_ata MUST degrade gracefully instead of bricking burns!");
    assert_eq!(read_wrap_vault(&svm, &v).total_creator_harvested, 0);
    assert!(read_token_amount(&svm, &tr) > 0);

    // 3. Simulate quiet-day drain at `min_bid` (1_000 -> `auction_start_price_torosol` drops to `2_000`!),
    //    then trigger a fresh harvest -> `reset_auction_clock_and_price` MUST restore `>= 10_000_000`!
    svm.engine.clock.unix_timestamp += 200; // past auction_duration_secs (100) -> decays to min_bid = 1_000
    svm.warp_to_slot(2_000);
    let mut buy_d = vec![15u8];
    buy_d.extend_from_slice(&1_000u64.to_le_bytes());
    buy_d.extend_from_slice(&1u64.to_le_bytes());
    send_ix(
        &mut svm,
        &buyer,
        &[&buyer],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &buy_d,
            vec![
                AccountMeta::new_readonly(buyer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(v, false),
                AccountMeta::new_readonly(usdc_mint.pubkey(), false),
                AccountMeta::new(tr, false),
                AccountMeta::new(buyer_u.pubkey(), false),
                AccountMeta::new(TOROSOL_MINT_PK, false),
                AccountMeta::new(buyer_toro.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("quiet-day min_bid clear ok");
    assert_eq!(read_wrap_vault(&svm, &v).auction_start_price_torosol, 2_000);

    // Next real harvest arrives (treasury 0 -> >0): auction start price MUST snap back to >= 10_000_000!
    send_ix(&mut svm, &bob, &[&bob], &[ix_transfer_checked(TOKEN_2022_PK, bob_w.pubkey(), wm, alice_w.pubkey(), bob.pubkey(), 100_000, 6)]).unwrap();
    let crank_after_quiet = Instruction::new_with_bytes(
        TORO_PROTOCOL_PK,
        &[13u8],
        vec![
            AccountMeta::new_readonly(creator.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(v, false),
            AccountMeta::new(usdc_mint.pubkey(), false),
            AccountMeta::new(wm, false),
            AccountMeta::new(esc, false),
            AccountMeta::new(fv, false),
            AccountMeta::new(tr, false),
            AccountMeta::new(fv, false),
            AccountMeta::new(uninit_creator_ata, false),
            AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
            AccountMeta::new_readonly(TOKEN_2022_PK, false),
            AccountMeta::new_readonly(event_auth, false),
            AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            AccountMeta::new(alice_w.pubkey(), false),
        ],
    );
    send_ix(&mut svm, &creator, &[&creator], &[crank_after_quiet]).expect("post-quiet harvest ok");
    let restored_price = read_wrap_vault(&svm, &v).auction_start_price_torosol;
    assert!(
        restored_price >= DEFAULT_AUCTION_START_PRICE_TOROSOL,
        "auction_start_price_torosol MUST restore >= 10_000_000 after quiet-day collapse (got {restored_price})"
    );
    println!("WRAP_V21_SAFETY_972_OK restored_auction_start={restored_price}");
}

#[test]
fn wrap_v22_realtime_wrap_fee_twap_stepping_and_stacked_pr1508_ratchet() {
    let mut svm = setup_lean_svm();
    let creator = Keypair::new();
    let bot = Keypair::new();
    let alice = Keypair::new();
    for kp in [&creator, &bot, &alice] {
        svm.airdrop(&addr(&kp.pubkey()), 10_000_000_000).unwrap();
    }
    let (config_pda, event_auth) = init_protocol(&mut svm, &creator);
    let spl_mint = create_spl_mint(&mut svm, &creator, 6);
    let (vault_pda, wrapped_mint, escrow, fee_vault, treasury) =
        derive_wrap_pdas(&spl_mint.pubkey(), 22);

    // Create MostAggro Hybrid vault with dynamic realtime wrap/unwrap fee (`50..200 bps`) + PR #1508!
    let mut params = default_wrap_params();
    params.aggro_preset = AggroPreset::MostAggro as u8;
    params.fee_lever_mode = FeeLeverMode::Hybrid as u8;
    params.unwrap_fee_bps = 50;
    params.wrap_referral_bps = 0;
    params.creator_harvest_bps = 0;
    params.crank_tip_bps = 0;
    params.protocol_fee_bps = 1_000;
    params.enable_slot_ref_fee = 1;

    let create_data = toro_ix::CreateWrappedMint {
        vault_id: 22,
        params,
    }
    .data();
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &create_data,
            vec![
                AccountMeta::new(creator.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new_readonly(spl_mint.pubkey(), false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(fee_vault, false),
                AccountMeta::new(treasury, false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("create v2.2 MostAggro vault ok");

    // Verify FROZEN 1,744 B mainnet account layout (8 B disc + 1,736 B body) & exact v2.2 tail fields!
    let vault_acc = svm.get_account(&addr(&vault_pda)).unwrap();
    assert_eq!(vault_acc.data.len(), 1_744, "WrapVault account MUST remain 1,744 B frozen!");
    let v0 = read_wrap_vault(&svm, &vault_pda);
    assert_eq!(v0.wrap_fee_flags, WRAP_FEE_FLAG_ENABLED | WRAP_FEE_FLAG_AUTO_STEP);
    assert_eq!((v0.wrap_fee_bps, v0.wrap_fee_min_bps, v0.wrap_fee_max_bps), (50, 50, 200));
    assert_eq!(
        (
            v0.unwrap_fee_lever.min_bps,
            v0.unwrap_fee_lever.current_bps,
            v0.unwrap_fee_lever.max_bps,
            v0.unwrap_fee_lever.max_step_bps
        ),
        (50, 50, 200, 35)
    );

    // Init ActorRefCounter PDA for bot (`disc 19`)
    let (actor_ref_pda, _) = Pubkey::find_program_address(
        &[ACTOR_REF_SEED, vault_pda.as_ref(), bot.pubkey().as_ref()],
        &TORO_PROTOCOL_PK,
    );
    send_ix(
        &mut svm,
        &bot,
        &[&bot],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &[19u8],
            vec![
                AccountMeta::new(bot.pubkey(), true),
                AccountMeta::new_readonly(vault_pda, false),
                AccountMeta::new_readonly(bot.pubkey(), false),
                AccountMeta::new(actor_ref_pda, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
            ],
        )],
    )
    .expect("init_wrap_actor_ref ok");

    let bot_in = create_token_account(&mut svm, &creator, TOKEN_PROGRAM_PK, spl_mint.pubkey(), bot.pubkey(), 165);
    let bot_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, bot.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let alice_w = create_token_account(&mut svm, &creator, TOKEN_2022_PK, wrapped_mint, alice.pubkey(), T22_ACCOUNT_TRANSFER_FEE_LEN as u64);
    let alice_u = create_token_account(&mut svm, &creator, TOKEN_PROGRAM_PK, spl_mint.pubkey(), alice.pubkey(), 165);
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[ix_mint_to(TOKEN_PROGRAM_PK, spl_mint.pubkey(), bot_in.pubkey(), creator.pubkey(), 2_000_000)],
    )
    .unwrap();

    let build_wrap = |amt: u64| {
        let mut d = vec![11u8];
        d.extend_from_slice(&amt.to_le_bytes());
        d.extend_from_slice(&1u64.to_le_bytes());
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &d,
            vec![
                AccountMeta::new_readonly(bot.pubkey(), true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new(spl_mint.pubkey(), false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(bot_in.pubkey(), false),
                AccountMeta::new(bot_w.pubkey(), false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                AccountMeta::new(bot_w.pubkey(), false),
                AccountMeta::new(actor_ref_pda, false),
                AccountMeta::new(treasury, false),
            ],
        )
    };
    let build_unwrap = |user: Pubkey, src_w: Pubkey, dst_u: Pubkey, amt: u64, actor_pda: Pubkey| {
        let mut d = vec![12u8];
        d.extend_from_slice(&amt.to_le_bytes());
        d.extend_from_slice(&1u64.to_le_bytes());
        Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &d,
            vec![
                AccountMeta::new_readonly(user, true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new_readonly(spl_mint.pubkey(), false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new(escrow, false),
                AccountMeta::new(src_w, false),
                AccountMeta::new(dst_u, false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                AccountMeta::new(actor_pda, false),
            ],
        )
    };

    // 1. First wrap (1_000_000): 50 bps realtime wrap fee (5_000) stays 100% in escrow -> instant floor > 1.0!
    send_ix(&mut svm, &bot, &[&bot], &[build_wrap(1_000_000)]).expect("1st wrap ok");
    assert_eq!(read_token_amount(&svm, &bot_w.pubkey()), 995_000);
    assert_eq!(read_token_amount(&svm, &escrow), 1_000_000);
    assert_eq!(read_mint_supply(&svm, &wrapped_mint), 995_000);
    assert_eq!(read_wrap_vault(&svm, &vault_pda).total_slot_ref_fees, 0);

    // 2. Second wrap in SAME slot (100_000, n=2 < 3 -> 0 PR #1508): pays 50 bps base wrap fee (500) -> floor lifts again!
    send_ix(&mut svm, &bot, &[&bot], &[build_wrap(100_000)]).expect("2nd wrap ok");
    assert_eq!(read_token_amount(&svm, &bot_w.pubkey()), 995_000 + 99_002);
    assert_eq!(read_token_amount(&svm, &escrow), 1_100_000);
    assert_eq!(read_mint_supply(&svm, &wrapped_mint), 1_094_002);
    assert_eq!(read_wrap_vault(&svm, &vault_pda).total_slot_ref_fees, 0);

    // 3. Third wrap in SAME slot (100_000, n=3 == FAST_OWN_MIN):
    //    ADDITIVE STACK: 50 bps base + 135 bps PR #1508 = 185 bps (1_850 total = 500 base + 1_350 PR #1508)!
    let bot_w_before_3rd = read_token_amount(&svm, &bot_w.pubkey());
    send_ix(&mut svm, &bot, &[&bot], &[build_wrap(100_000)]).expect("3rd wrap stacked ratchet ok");
    let minted_3rd = read_token_amount(&svm, &bot_w.pubkey()) - bot_w_before_3rd;
    assert_eq!(minted_3rd, 97_614); // floor(98_150 * 1_094_002 / 1_100_000)
    assert_eq!(read_token_amount(&svm, &treasury), 135); // 10% of 1_350 PR #1508 fee
    assert_eq!(read_wrap_vault(&svm, &vault_pda).total_slot_ref_fees, 1_350);
    assert_eq!(read_token_amount(&svm, &escrow), 1_199_865);
    assert_eq!(read_mint_supply(&svm, &wrapped_mint), 1_191_616);

    // 4. Fourth action in SAME slot: unwrap(50_000, n=4):
    //    ADDITIVE STACK: 50 bps lever + 240 bps PR #1508 (15*4^2) = 290 bps!
    //    gross = floor(50_000 * 1_199_865 / 1_191_616) = 50_346
    //    retained = ceil(50_346 * 290 / 10_000) = 1_461 (base=252, slot_ref_part=1_209), net = 48_885!
    let bot_in_before_u = read_token_amount(&svm, &bot_in.pubkey());
    send_ix(
        &mut svm,
        &bot,
        &[&bot],
        &[build_unwrap(bot.pubkey(), bot_w.pubkey(), bot_in.pubkey(), 50_000, actor_ref_pda)],
    )
    .expect("4th action stacked unwrap ok");
    assert_eq!(read_token_amount(&svm, &bot_in.pubkey()) - bot_in_before_u, 48_885);
    let v_after_4th = read_wrap_vault(&svm, &vault_pda);
    assert_eq!(v_after_4th.total_unwrap_fees_retained, 1_461);
    assert_eq!(v_after_4th.total_slot_ref_fees, 1_350 + 1_209);

    // 5. Realtime TWAP stepping UP on `crank_wrap_fee_levers` (`disc 16`):
    //    Generate ~5% floor jump via real wrapped transfers + harvest & burn, then observe across
    //    two >=15s spaced cranks (proving lag-integrated TWAP rejects single-slot flash and steps on sustained move!).
    send_ix(
        &mut svm,
        &bot,
        &[&bot],
        &[ix_transfer_checked(TOKEN_2022_PK, bot_w.pubkey(), wrapped_mint, alice_w.pubkey(), bot.pubkey(), 1_000_000, 6)],
    )
    .unwrap();
    let run_harvest = |svm: &mut LeanSvm, src: Pubkey| {
        send_ix(
            svm,
            &creator,
            &[&creator],
            &[Instruction::new_with_bytes(
                TORO_PROTOCOL_PK,
                &[13u8],
                vec![
                    AccountMeta::new_readonly(creator.pubkey(), true),
                    AccountMeta::new(config_pda, false),
                    AccountMeta::new(vault_pda, false),
                    AccountMeta::new(spl_mint.pubkey(), false),
                    AccountMeta::new(wrapped_mint, false),
                    AccountMeta::new(escrow, false),
                    AccountMeta::new(fee_vault, false),
                    AccountMeta::new(treasury, false),
                    AccountMeta::new(fee_vault, false),
                    AccountMeta::new(fee_vault, false),
                    AccountMeta::new_readonly(TOKEN_PROGRAM_PK, false),
                    AccountMeta::new_readonly(TOKEN_2022_PK, false),
                    AccountMeta::new_readonly(event_auth, false),
                    AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                    AccountMeta::new(src, false),
                ],
            )],
        )
        .expect("harvest_and_burn ok");
    };
    run_harvest(&mut svm, alice_w.pubkey());
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[ix_transfer_checked(TOKEN_2022_PK, alice_w.pubkey(), wrapped_mint, bot_w.pubkey(), alice.pubkey(), 900_000, 6)],
    )
    .unwrap();
    run_harvest(&mut svm, bot_w.pubkey());

    let run_crank_levers = |svm: &mut LeanSvm| {
        send_ix(
            svm,
            &creator,
            &[&creator],
            &[Instruction::new_with_bytes(
                TORO_PROTOCOL_PK,
                &[16u8],
                vec![
                    AccountMeta::new_readonly(creator.pubkey(), true),
                    AccountMeta::new(vault_pda, false),
                    AccountMeta::new(wrapped_mint, false),
                    AccountMeta::new_readonly(escrow, false),
                    AccountMeta::new(fee_vault, false),
                    AccountMeta::new(fee_vault, false),
                    AccountMeta::new_readonly(TOKEN_2022_PK, false),
                    AccountMeta::new_readonly(event_auth, false),
                    AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                ],
            )],
        )
        .expect("crank_wrap_fee_levers ok");
    };

    // Obs 1 (+20s, slot 1_050): lag-integrated prev vol = 0 -> wrap_fee_bps stays 50, records ~550 bp delta!
    svm.engine.clock.unix_timestamp += 20;
    svm.warp_to_slot(1_050);
    run_crank_levers(&mut svm);
    let v_obs1 = read_wrap_vault(&svm, &vault_pda);
    assert_eq!(v_obs1.wrap_fee_bps, 50, "single-slot flash MUST get 0 immediate TWAP weight");
    assert!(v_obs1.twap_ring.last_abs_delta_bps >= 450, "realized floor jump recorded in ring");

    // Obs 2 (+20s, slot 1_100): sustained vol integrates (~275 bps >= target_vol 200) ->
    // `wrap_fee_bps` AND `unwrap_fee_lever` step UP in real time (`50 -> 85`)!
    svm.engine.clock.unix_timestamp += 20;
    svm.warp_to_slot(1_100);
    run_crank_levers(&mut svm);
    let v_obs2 = read_wrap_vault(&svm, &vault_pda);
    assert_eq!(v_obs2.wrap_fee_bps, 85, "wrap_fee_bps MUST step UP +35 on sustained TWAP vol");
    assert_eq!(v_obs2.unwrap_fee_lever.current_bps, 85);

    // 6. Realtime TWAP stepping DOWN right inside `wrap` (`disc 11`) WITHOUT calling `crank_wrap_fee_levers`!
    //    Advance past calm 120s TWAP window (+130s, slot 1_500): `wrap` steps `wrap_fee_bps` `85 -> 50`
    //    BEFORE pricing this exact wrap!
    svm.engine.clock.unix_timestamp += 130;
    svm.warp_to_slot(1_500);
    let esc_pre = read_token_amount(&svm, &escrow);
    let sup_pre = read_mint_supply(&svm, &wrapped_mint);
    let bot_w_pre = read_token_amount(&svm, &bot_w.pubkey());
    send_ix(&mut svm, &bot, &[&bot], &[build_wrap(100_000)]).expect("calm realtime wrap step-down ok");
    let v_after_calm = read_wrap_vault(&svm, &vault_pda);
    assert_eq!(v_after_calm.wrap_fee_bps, 50, "wrap_fee_bps MUST step DOWN in real time inside wrap (disc 11)!");
    assert_eq!(v_after_calm.unwrap_fee_lever.current_bps, 50);
    // Verify wrap itself was priced at freshly-stepped 50 bps (net_in = 99_500), NOT stale 85 bps (99_150)!
    let expected_calm_out = ((99_500u128 * u128::from(sup_pre)) / u128::from(esc_pre)) as u64;
    assert_eq!(read_token_amount(&svm, &bot_w.pubkey()) - bot_w_pre, expected_calm_out);

    // 6b. `#1010` Live `ProtocolConfig.protocol_fee_bps` tracking + TWAP-calibrated Dutch auction start price!
    //     Raise `ProtocolConfig.protocol_fee_bps` `1_000 -> 1_500` via `disc 7` AFTER vault creation,
    //     then transfer + `crank_harvest_and_burn` (`disc 13`): MUST immediately take 15% (not frozen 10%)
    //     AND calibrate `auction_start_price_torosol` strictly above static `10_000_000` from `twap_ring`!
    {
        let mut set_proto_d = vec![52u8]; // #[discrim = 52] creator_set_protocol_fee
        set_proto_d.extend_from_slice(&1_500u16.to_le_bytes()); // 15%
        set_proto_d.extend_from_slice(&10u16.to_le_bytes()); // keep router_fee_bps = 10 bps
        send_ix(
            &mut svm,
            &creator,
            &[&creator],
            &[Instruction::new_with_bytes(
                TORO_PROTOCOL_PK,
                &set_proto_d,
                vec![
                    AccountMeta::new_readonly(creator.pubkey(), true),
                    AccountMeta::new(config_pda, false),
                    AccountMeta::new_readonly(event_auth, false),
                    AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
                ],
            )],
        )
        .expect("creator_set_protocol_fee 1000->1500 ok");
        assert_eq!(read_protocol_config(&svm, &config_pda).protocol_fee_bps, 1_500);

        // Advance past auction duration so `reset_auction_clock_and_price` fires on the harvest!
        svm.engine.clock.unix_timestamp += 90_000;
        svm.warp_to_slot(2_500);
        let tr_before_live = read_token_amount(&svm, &treasury);
        let esc_before_live = read_token_amount(&svm, &escrow);
        let sup_before_live = read_mint_supply(&svm, &wrapped_mint);
        // Transfer 200_000 wrapped at 225bp (or current T22 rate) -> harvest!
        send_ix(
            &mut svm,
            &bot,
            &[&bot],
            &[ix_transfer_checked(TOKEN_2022_PK, bot_w.pubkey(), wrapped_mint, alice_w.pubkey(), bot.pubkey(), 200_000, 6)],
        )
        .unwrap();
        run_harvest(&mut svm, alice_w.pubkey());
        let v_live_proto = read_wrap_vault(&svm, &vault_pda);
        assert_eq!(
            v_live_proto.protocol_fee_bps, 1_500,
            "WrapVault MUST dynamically track live ProtocolConfig.protocol_fee_bps (1_500, never frozen at 1_000)!"
        );
        // Verify treasury gained ~15% (NOT 10%!) of withheld fee unwrapped at pre-burn rate:
        // withheld on 200_000 at 300 bps (active epoch 10 T22 rate; SetTransferFee takes effect epoch+2) = 6_000.
        // 15% of 6_000 = 900 wrapped; 10% would be 600 wrapped.
        let expected_15pct_u = ((900u128 * u128::from(esc_before_live)) / u128::from(sup_before_live)) as u64;
        let actual_tr_gain = read_token_amount(&svm, &treasury) - tr_before_live;
        assert_eq!(actual_tr_gain, expected_15pct_u, "disc 13 MUST apply live 15% protocol_fee_bps!");
        assert!(
            v_live_proto.auction_start_price_torosol > 10_000_000,
            "Dutch auction start price MUST calibrate strictly above static 10_000_000 from twap_ring (got {})!",
            v_live_proto.auction_start_price_torosol
        );
    }

    // 7. Hybrid creator override (`disc 17`) syncs `wrap_fee_bps` + `unwrap_fee_lever`, and 100% final exit waives fees!
    let set_d = toro_ix::CreatorSetWrapFeeLevers {
        params: CreatorSetWrapLeversParams {
            transfer_fee_bps: u16::MAX,
            unwrap_fee_bps: 125,
            referral_fee_bps: u16::MAX,
            creator_harvest_bps: u16::MAX,
        },
    }
    .data();
    send_ix(
        &mut svm,
        &creator,
        &[&creator],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &set_d,
            vec![
                AccountMeta::new_readonly(creator.pubkey(), true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new(wrapped_mint, false),
                AccountMeta::new_readonly(TOKEN_2022_PK, false),
                AccountMeta::new_readonly(event_auth, false),
                AccountMeta::new_readonly(TORO_PROTOCOL_PK, false),
            ],
        )],
    )
    .expect("creator set unwrap/wrap fee ok");
    let v_ovr = read_wrap_vault(&svm, &vault_pda);
    assert_eq!((v_ovr.wrap_fee_bps, v_ovr.unwrap_fee_lever.current_bps), (125, 125));

    // Init Alice's ActorRefCounter and exit 100% across Alice + Bot -> final exit waives fee cleanly (0 dust)!
    let (alice_ref_pda, _) = Pubkey::find_program_address(
        &[ACTOR_REF_SEED, vault_pda.as_ref(), alice.pubkey().as_ref()],
        &TORO_PROTOCOL_PK,
    );
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[Instruction::new_with_bytes(
            TORO_PROTOCOL_PK,
            &[19u8],
            vec![
                AccountMeta::new(alice.pubkey(), true),
                AccountMeta::new_readonly(vault_pda, false),
                AccountMeta::new_readonly(alice.pubkey(), false),
                AccountMeta::new(alice_ref_pda, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_PK, false),
            ],
        )],
    )
    .unwrap();
    svm.warp_to_slot(1_600);
    let alice_bal = read_token_amount(&svm, &alice_w.pubkey());
    send_ix(
        &mut svm,
        &alice,
        &[&alice],
        &[build_unwrap(alice.pubkey(), alice_w.pubkey(), alice_u.pubkey(), alice_bal, alice_ref_pda)],
    )
    .expect("alice unwrap ok");
    let bot_rem = read_token_amount(&svm, &bot_w.pubkey());
    let esc_final = read_token_amount(&svm, &escrow);
    let bot_in_pre_final = read_token_amount(&svm, &bot_in.pubkey());
    send_ix(
        &mut svm,
        &bot,
        &[&bot],
        &[build_unwrap(bot.pubkey(), bot_w.pubkey(), bot_in.pubkey(), bot_rem, actor_ref_pda)],
    )
    .expect("100% final exit ok");
    assert_eq!(read_token_amount(&svm, &bot_in.pubkey()) - bot_in_pre_final, esc_final);
    assert_eq!(read_mint_supply(&svm, &wrapped_mint), 0);
    assert_eq!(read_token_amount(&svm, &escrow), 0);
    println!("WRAP_V22_REALTIME_FEE_AND_STACKED_PR1508_OK");
}
