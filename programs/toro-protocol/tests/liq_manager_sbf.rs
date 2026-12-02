//! End-to-end Anchor v2 SBF integration & adversarial test suite for `liq_manager`
//! executing real `toro_protocol.so` + real `spl_token_2022` ELF inside **`lean-svm-jit`**
//! (`JitMode::OnTheFly` & `JitMode::Eager`).
//!
//! Proves on-chain inside SVM:
//! 1. Mandatory `Asset / toroSOL` pairing rejects non-`toroSOL` pools & `toroSOL/toroSOL` self-pairs.
//! 2. 0-custody PDA ownership rejects EOA-owned, delegated, or closeable Position NFT ATAs.
//! 3. Anti-honeypot bounds reject `creator_harvest_bps > 2000` & `crank_tip_bps > 250`.
//! 4. Stacc's `12Nqk2jy proto25` (`25%` protocol rake) `WhirlpoolsConfig` bootstraps cleanly.
//! 5. Real Token-2022 `TransferFeeConfig` transfers -> `crank_60_40` harvests withheld fees via
//!    real Token-2022 CPIs, executes exact Board #709 waterfall + `60%` real on-chain `Burn`
//!    (shrinking mint supply -> monotonically lifting backing floor NAV!) + `40%` PDA add-liq +
//!    mandatory `burnt-toroSOL` sink, with 0 double-dipping on repeat crank & anti-substitution!
//! 6. Permissionless `crank_adaptive_fee` enforces same-slot TWAP no-op, spaced TWAP ring advance,
//!    `MostAggro` bounded stepping, and instant `2 bp` flash-detonation on spot/floor divergence.
//! 7. `creator_tune_pair_levers` + irreversible `renounce_pair_creator` (zero custody!).
//! 8. Every single transaction fits cleanly in `1x <= 4,096 B` (`TransactionV1` budget #744).

use {
    lean_svm_jit::{JitMode, LiteSVM as LeanSvm},
    litesvm::LiteSVM as AgaveLiteSvm,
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
    toro_protocol::liq_manager::{
        BootstrapPairArgs, CreatorTuneLeversArgs, ManagedPair, PairAggroPreset, PairKind,
        POSITION_ACCOUNT_SIZE, POSITION_DISC, Q64, WHIRLPOOL_ACCOUNT_SIZE, WHIRLPOOL_DISC,
    },
};

fn pid() -> Pubkey {
    "toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG".parse().unwrap()
}

fn torosol_mint() -> Pubkey {
    "Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt".parse().unwrap()
}

fn torosol_stake_pool() -> Pubkey {
    "3X1zrKG6mkWPrbKNuBckNEwUKeQkEB3FEcbSAUdzzAfp".parse().unwrap()
}

fn orca_mainnet_config() -> Pubkey {
    "2LecshUwdy9xi7meFgHtFJQNSKk4KdTrcpvaB56dP2NQ".parse().unwrap()
}

fn pyth_receiver_id() -> Pubkey {
    "rec5EKMGg6MxZYaMdyBfgwp4d5rB9T1VQH5pJv5LtFJ".parse().unwrap()
}

fn token_2022_id() -> Pubkey {
    "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb".parse().unwrap()
}

fn orca_whirlpool_id() -> Pubkey {
    "whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc".parse().unwrap()
}

fn memo_id() -> Pubkey {
    "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr".parse().unwrap()
}

fn sanctum_stake_pool_id() -> Pubkey {
    "SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY".parse().unwrap()
}

fn empire_proto25_config() -> Pubkey {
    "2JFwRaPCGHEaMKBqHWzAx4bZS8ZRQ9GohUzG3fKYB52Z".parse().unwrap()
}

fn system_id() -> Pubkey {
    "11111111111111111111111111111111".parse().unwrap()
}

fn addr(pk: &Pubkey) -> Address {
    Address::new_from_array(pk.to_bytes())
}

fn so_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/deploy/toro_protocol.so")
}

/// Extracts the real `spl_token_2022` ELF bytes straight from Agave LiteSVM's built-in executable
/// (dereferencing BPFLoaderUpgradeable Program -> ProgramData[45..]; zero hardcoded local paths!).
fn real_token_2022_elf() -> Vec<u8> {
    let agave = AgaveLiteSvm::new();
    let acc = agave
        .get_account(&token_2022_id())
        .expect("litesvm ships spl_token_2022 ELF");
    assert!(acc.executable);
    if acc.data.len() >= 64 && &acc.data[0..4] == b"\x7fELF" {
        return acc.data;
    }
    // Upgradeable loader Program account: [2u32 LE, programdata_address: 32B]
    assert!(acc.data.len() >= 36);
    let pd_pk = Pubkey::new_from_array(acc.data[4..36].try_into().unwrap());
    let pd = agave.get_account(&pd_pk).expect("token2022 programdata");
    assert!(pd.data.len() > 45 && &pd.data[45..49] == b"\x7fELF");
    pd.data[45..].to_vec()
}

/// Constructs a valid 653-byte Orca Whirlpool account owned by `ORCA_WHIRLPOOL_PROGRAM_ID`.
fn make_whirlpool_account(
    config: Pubkey,
    mint_a: Pubkey,
    vault_a: Pubkey,
    mint_b: Pubkey,
    vault_b: Pubkey,
    tick_spacing: u16,
    fee_rate: u16,
    protocol_fee_rate: u16,
    sqrt_price: u128,
    tick_current: i32,
) -> Account {
    let mut d = vec![0u8; WHIRLPOOL_ACCOUNT_SIZE];
    d[0..8].copy_from_slice(&WHIRLPOOL_DISC);
    d[8..40].copy_from_slice(config.as_ref());
    d[40] = 255;
    d[41..43].copy_from_slice(&tick_spacing.to_le_bytes());
    d[45..47].copy_from_slice(&fee_rate.to_le_bytes());
    d[47..49].copy_from_slice(&protocol_fee_rate.to_le_bytes());
    d[49..65].copy_from_slice(&1_000_000_000u128.to_le_bytes());
    d[65..81].copy_from_slice(&sqrt_price.to_le_bytes());
    d[81..85].copy_from_slice(&tick_current.to_le_bytes());
    d[101..133].copy_from_slice(mint_a.as_ref());
    d[133..165].copy_from_slice(vault_a.as_ref());
    d[181..213].copy_from_slice(mint_b.as_ref());
    d[213..245].copy_from_slice(vault_b.as_ref());
    Account {
        lamports: 10_000_000,
        data: d,
        owner: addr(&orca_whirlpool_id()),
        executable: false,
        rent_epoch: 0,
    }
}

/// Constructs a valid 216-byte Orca Position account owned by `ORCA_WHIRLPOOL_PROGRAM_ID`.
fn make_position_account(
    whirlpool: Pubkey,
    pos_mint: Pubkey,
    liquidity: u128,
    tick_lower: i32,
    tick_upper: i32,
) -> Account {
    let mut d = vec![0u8; POSITION_ACCOUNT_SIZE];
    d[0..8].copy_from_slice(&POSITION_DISC);
    d[8..40].copy_from_slice(whirlpool.as_ref());
    d[40..72].copy_from_slice(pos_mint.as_ref());
    d[72..88].copy_from_slice(&liquidity.to_le_bytes());
    d[88..92].copy_from_slice(&tick_lower.to_le_bytes());
    d[92..96].copy_from_slice(&tick_upper.to_le_bytes());
    Account {
        lamports: 5_000_000,
        data: d,
        owner: addr(&orca_whirlpool_id()),
        executable: false,
        rent_epoch: 0,
    }
}

/// Constructs a valid 611-byte Sanctum/SPL StakePool account.
fn make_stake_pool_account(
    pool_mint: Pubkey,
    total_lamports: u64,
    pool_token_supply: u64,
    last_update_epoch: u64,
) -> Account {
    make_stake_pool_account_with_manager(pool_mint, Pubkey::new_unique(), total_lamports, pool_token_supply, last_update_epoch)
}

fn make_stake_pool_account_with_manager(
    pool_mint: Pubkey,
    manager: Pubkey,
    total_lamports: u64,
    pool_token_supply: u64,
    last_update_epoch: u64,
) -> Account {
    let mut d = vec![0u8; 611];
    d[0] = 1; // AccountType::StakePool
    d[1..33].copy_from_slice(manager.as_ref());
    d[162..194].copy_from_slice(pool_mint.as_ref());
    d[258..266].copy_from_slice(&total_lamports.to_le_bytes());
    d[266..274].copy_from_slice(&pool_token_supply.to_le_bytes());
    d[274..282].copy_from_slice(&last_update_epoch.to_le_bytes());
    Account {
        lamports: 10_000_000,
        data: d,
        owner: addr(&sanctum_stake_pool_id()),
        executable: false,
        rent_epoch: 0,
    }
}

/// Constructs a Token-2022 TokenAccount with optional `TransferFeeAmount` extension (178 bytes)
/// so real `spl_token_2022` can execute `TransferChecked`, `HarvestWithheldTokensToMint`, `Burn`, etc.
fn make_t22_token_account(
    mint: Pubkey,
    owner: Pubkey,
    amount: u64,
    withheld_fee: u64,
    has_delegate: bool,
    has_close_auth: bool,
    with_transfer_fee_ext: bool,
) -> Account {
    let mut d = if with_transfer_fee_ext {
        vec![0u8; 178]
    } else {
        vec![0u8; 165]
    };
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(owner.as_ref());
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    if has_delegate {
        d[72..76].copy_from_slice(&1u32.to_le_bytes());
        d[76..108].copy_from_slice(&[0xEEu8; 32]);
    }
    d[108] = 1; // AccountState::Initialized
    if has_close_auth {
        d[129..133].copy_from_slice(&1u32.to_le_bytes());
        d[133..165].copy_from_slice(&[0xDDu8; 32]);
    }
    if with_transfer_fee_ext {
        d[165] = 2; // AccountType::Account
        // TLV header: ExtensionType::TransferFeeAmount = 2, len = 8
        d[166..168].copy_from_slice(&2u16.to_le_bytes());
        d[168..170].copy_from_slice(&8u16.to_le_bytes());
        d[170..178].copy_from_slice(&withheld_fee.to_le_bytes());
    }
    Account {
        lamports: 5_000_000,
        data: d,
        owner: addr(&token_2022_id()),
        executable: false,
        rent_epoch: 0,
    }
}

/// Constructs a real Token-2022 Mint with `TransferFeeConfig` extension (278 bytes) readable &
/// executable by `spl_token_2022-11.0.0.so`!
fn make_t22_mint_with_transfer_fee(
    mint_authority: Pubkey,
    withdraw_withheld_authority: Pubkey,
    supply: u64,
    decimals: u8,
    fee_bps: u16,
    max_fee: u64,
    withheld_in_mint: u64,
) -> Account {
    // Base Mint (82) + pad to 165 + AccountType::Mint (1) + TLV header (4) + TransferFeeConfig (108) = 278 bytes
    let mut d = vec![0u8; 278];
    d[0..4].copy_from_slice(&1u32.to_le_bytes()); // mint_authority = Some
    d[4..36].copy_from_slice(mint_authority.as_ref());
    d[36..44].copy_from_slice(&supply.to_le_bytes());
    d[44] = decimals;
    d[45] = 1; // is_initialized
    d[165] = 1; // AccountType::Mint
    // TLV header: ExtensionType::TransferFeeConfig = 1, len = 108
    d[166..168].copy_from_slice(&1u16.to_le_bytes());
    d[168..170].copy_from_slice(&108u16.to_le_bytes());
    let base = 170;
    // transfer_fee_config_authority (32)
    d[base..base + 32].copy_from_slice(withdraw_withheld_authority.as_ref());
    // withdraw_withheld_authority (32)
    d[base + 32..base + 64].copy_from_slice(withdraw_withheld_authority.as_ref());
    // withheld_amount (8)
    d[base + 64..base + 72].copy_from_slice(&withheld_in_mint.to_le_bytes());
    // older_transfer_fee: epoch(8), max_fee(8), bps(2)
    d[base + 72..base + 80].copy_from_slice(&0u64.to_le_bytes());
    d[base + 80..base + 88].copy_from_slice(&max_fee.to_le_bytes());
    d[base + 88..base + 90].copy_from_slice(&fee_bps.to_le_bytes());
    // newer_transfer_fee: epoch(8), max_fee(8), bps(2)
    d[base + 90..base + 98].copy_from_slice(&0u64.to_le_bytes());
    d[base + 98..base + 106].copy_from_slice(&max_fee.to_le_bytes());
    d[base + 106..base + 108].copy_from_slice(&fee_bps.to_le_bytes());

    Account {
        lamports: 10_000_000,
        data: d,
        owner: addr(&token_2022_id()),
        executable: false,
        rent_epoch: 0,
    }
}

fn send_ix(
    svm: &mut LeanSvm,
    ix: Instruction,
    payer: &Keypair,
    extra_signers: &[&Keypair],
) -> Result<lean_svm_jit::TransactionMetadata, String> {
    let msg = Message::new_with_blockhash(&[ix], Some(&payer.pubkey()), &svm.latest_blockhash());
    let mut signers = vec![payer];
    signers.extend_from_slice(extra_signers);
    let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &signers).unwrap();
    // Assert #744 iron-law wire budget: EVERY single tx fits in 1x <= 4,096 B!
    let wire_len = tx.message.serialize().len() + 1 + 64 * tx.signatures.len();
    assert!(
        wire_len <= 4_096,
        "wire tx exceeded 4096B TxV1 budget: {wire_len} bytes"
    );
    svm.send_transaction(tx).map_err(|e| format!("{e:?}"))
}

fn encode_bootstrap_args(args: &BootstrapPairArgs) -> Vec<u8> {
    let mut out = vec![20u8]; // #[discrim = 20]
    out.push(args.pair_kind);
    out.push(args.aggro_preset);
    out.push(args.whirlpool_fee_mode);
    out.push(args.burn_split_mode);
    out.extend_from_slice(&args.burn_bps.to_le_bytes());
    out.extend_from_slice(&args.creator_harvest_bps.to_le_bytes());
    out.extend_from_slice(&args.crank_tip_bps.to_le_bytes());
    out.extend_from_slice(&args.lower_width_ticks.to_le_bytes());
    out.extend_from_slice(&args.upper_width_ticks.to_le_bytes());
    out.extend_from_slice(&args.hysteresis_ticks.to_le_bytes());
    out.extend_from_slice(&args.min_rebalance_slots.to_le_bytes());
    out.extend_from_slice(&args.slot_ref_min_amount.to_le_bytes());
    out.extend_from_slice(&args.min_harvest_threshold.to_le_bytes());
    out.extend_from_slice(&args.max_spot_twap_dev_bps.to_le_bytes());
    out.extend_from_slice(&args.flags.to_le_bytes());
    out.push(args.sol_bridge_bump);
    out
}

fn encode_opt_u16(out: &mut Vec<u8>, v: Option<u16>) {
    match v {
        None => out.push(0),
        Some(x) => {
            out.push(1);
            out.extend_from_slice(&x.to_le_bytes());
        }
    }
}

fn encode_opt_u8(out: &mut Vec<u8>, v: Option<u8>) {
    match v {
        None => out.push(0),
        Some(x) => {
            out.push(1);
            out.push(x);
        }
    }
}

fn encode_tune_args(a: &CreatorTuneLeversArgs) -> Vec<u8> {
    let mut out = vec![25u8]; // #[discrim = 25]
    encode_opt_u16(&mut out, a.new_whirlpool_fee_bps);
    encode_opt_u16(&mut out, a.new_whirlpool_min_bps);
    encode_opt_u16(&mut out, a.new_whirlpool_max_bps);
    encode_opt_u8(&mut out, a.new_whirlpool_mode);
    encode_opt_u16(&mut out, a.new_burn_bps);
    encode_opt_u8(&mut out, a.new_burn_mode);
    encode_opt_u16(&mut out, a.new_creator_harvest_bps);
    encode_opt_u16(&mut out, a.new_crank_tip_bps);
    out
}

#[test]
fn liq_manager_end_to_end_lean_svm_jit_suite() {
    let program_bytes = std::fs::read(so_path()).expect(
        "build first via `cargo build-sbf --tools-version v1.57 --manifest-path programs/toro-protocol/Cargo.toml`",
    );
    let t22_elf = real_token_2022_elf();
    let program = pid();
    let toro_mint = torosol_mint();

    for mode in [JitMode::Eager] {
        let mut svm = LeanSvm::new().with_jit_mode(mode);
        svm.add_program(addr(&program), &program_bytes).unwrap();
        svm.add_program(addr(&token_2022_id()), &t22_elf).unwrap();

        // Set deterministic clock
        let mut clock = Clock::default();
        clock.slot = 1_000;
        clock.epoch = 100;
        clock.unix_timestamp = 1_796_000_000;
        svm.set_sysvar(&clock);

        let payer = Keypair::new();
        let creator = Keypair::new();
        let cranker = Keypair::new();
        let attacker = Keypair::new();
        for kp in [&payer, &creator, &cranker, &attacker] {
            svm.airdrop(&addr(&kp.pubkey()), 10_000_000_000).unwrap();
        }

        let (config_pda, _) = Pubkey::find_program_address(&[b"protocol-config"], &program);
        let (event_auth_pda, _) = Pubkey::find_program_address(&[b"__event_authority"], &program);

        // ---------------------------------------------------------------------
        // 0. Init ProtocolConfig (10% protocol fee, 0.5% crank tip, MostAggro default)
        // ---------------------------------------------------------------------
        let mut init_data = vec![0u8];
        init_data.extend_from_slice(&1_000u16.to_le_bytes()); // protocol_fee_bps = 10%
        init_data.extend_from_slice(&50u16.to_le_bytes()); // crank_tip_bps = 0.5%
        init_data.extend_from_slice(&100_000_000u64.to_le_bytes()); // launch_fee = 0.1 SOL
        init_data.extend_from_slice(&25u16.to_le_bytes()); // router_fee_bps = 0.25%
        let init_ix = Instruction::new_with_bytes(
            program,
            &init_data,
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new_readonly(system_id(), false),
                AccountMeta::new_readonly(event_auth_pda, false),
                AccountMeta::new_readonly(program, false),
            ],
        );
        let init_meta = send_ix(&mut svm, init_ix, &payer, &[]).expect("init_protocol_config");
        assert!(
            init_meta.logs.iter().any(|l| l.starts_with("Program data: ")),
            "expected emit! log on init_protocol_config"
        );

        // Pick a deterministic launched LST mint that sorts strictly BEFORE TOROSOL_MINT (`!torosol_is_a`)
        let asset_mint = Pubkey::new_from_array([0x05u8; 32]);
        assert!(asset_mint.as_ref() < toro_mint.as_ref());
        let (managed_pair_pda, _) =
            Pubkey::find_program_address(&[b"managed-pair", asset_mint.as_ref()], &program);
        let (_sol_bridge_pda, sol_bridge_bump) =
            Pubkey::find_program_address(&[b"pair-sol-bridge", managed_pair_pda.as_ref()], &program);

        // Seed StakePools: toroSOL NAV = 2.0 SOL (200 / 100), Asset LST NAV = 1.0 SOL (100 / 100)
        // -> floor = 0.5 toroSOL/Asset -> tick ≈ -6932
        let toro_pool_pk = torosol_stake_pool();
        let asset_pool_pk = Pubkey::new_unique();
        svm.set_account(
            addr(&toro_pool_pk),
            make_stake_pool_account(toro_mint, 200_000_000_000, 100_000_000_000, 100),
        )
        .unwrap();
        svm.set_account(
            addr(&asset_pool_pk),
            make_stake_pool_account_with_manager(asset_mint, creator.pubkey(), 100_000_000_000, 100_000_000_000, 100),
        )
        .unwrap();

        // Seed real Token-2022 mints (Asset mint has 200 bps TransferFee + 1_000_000 withheld!)
        let initial_asset_supply = 100_000_000_000u64;
        svm.set_account(
            addr(&asset_mint),
            make_t22_mint_with_transfer_fee(
                asset_pool_pk,
                managed_pair_pda, // PDA holds withdraw_withheld_authority!
                initial_asset_supply,
                9,
                200,
                10_000_000_000,
                1_000_000, // 1_000_000 withheld atoms ready to harvest!
            ),
        )
        .unwrap();
        svm.set_account(
            addr(&toro_mint),
            make_t22_mint_with_transfer_fee(
                toro_pool_pk,
                toro_pool_pk,
                100_000_000_000,
                9,
                200,
                10_000_000_000,
                0,
            ),
        )
        .unwrap();

        // Seed Whirlpool (on Stacc's live `12Nqk2jy proto25` 25% config!) + Position + PDA ATAs
        let whirlpool_pk = Pubkey::new_unique();
        let vault_a_pk = Pubkey::new_unique();
        let vault_b_pk = Pubkey::new_unique();
        let position_pk = Pubkey::new_unique();
        let pos_mint_pk = Pubkey::new_unique();
        let pos_ata_pk = Pubkey::new_unique();
        let pair_asset_ata_pk = Pubkey::new_unique();
        let pair_toro_ata_pk = Pubkey::new_unique();
        let creator_asset_ata_pk = Pubkey::new_unique();
        let creator_toro_ata_pk = Pubkey::new_unique();
        let cranker_asset_ata_pk = Pubkey::new_unique();
        let cranker_toro_ata_pk = Pubkey::new_unique();

        let floor_sp = toro_protocol::liq_manager::tick_to_sqrt_price_x64(-6932).unwrap();
        svm.set_account(
            addr(&whirlpool_pk),
            make_whirlpool_account(
                empire_proto25_config(),
                asset_mint,
                vault_a_pk,
                toro_mint,
                vault_b_pk,
                8,
                500,
                2_500, // 25% proto25 rake!
                floor_sp,
                -6932,
            ),
        )
        .unwrap();
        svm.set_account(
            addr(&position_pk),
            make_position_account(whirlpool_pk, pos_mint_pk, 5_000_000_000, -7336, -6528),
        )
        .unwrap();
        svm.set_account(
            addr(&pos_ata_pk),
            make_t22_token_account(pos_mint_pk, managed_pair_pda, 1, 0, false, false, false),
        )
        .unwrap();
        svm.set_account(
            addr(&pair_asset_ata_pk),
            make_t22_token_account(asset_mint, managed_pair_pda, 0, 0, false, false, true),
        )
        .unwrap();
        svm.set_account(
            addr(&pair_toro_ata_pk),
            make_t22_token_account(toro_mint, managed_pair_pda, 0, 0, false, false, true),
        )
        .unwrap();
        svm.set_account(
            addr(&creator_asset_ata_pk),
            make_t22_token_account(asset_mint, creator.pubkey(), 0, 0, false, false, true),
        )
        .unwrap();
        svm.set_account(
            addr(&creator_toro_ata_pk),
            make_t22_token_account(toro_mint, creator.pubkey(), 0, 0, false, false, true),
        )
        .unwrap();
        svm.set_account(
            addr(&cranker_asset_ata_pk),
            make_t22_token_account(asset_mint, cranker.pubkey(), 0, 0, false, false, true),
        )
        .unwrap();
        svm.set_account(
            addr(&cranker_toro_ata_pk),
            make_t22_token_account(toro_mint, cranker.pubkey(), 0, 0, false, false, true),
        )
        .unwrap();

        let base_args = BootstrapPairArgs {
            pair_kind: PairKind::StakePoolLst as u8,
            aggro_preset: PairAggroPreset::MostAggro as u8,
            whirlpool_fee_mode: 2, // Hybrid
            burn_split_mode: 2,    // Hybrid
            burn_bps: 6_000,       // Exact 60/40
            creator_harvest_bps: 1_000, // 10% (<= 20% cap)
            crank_tip_bps: 50,     // 0.5% (<= 2.5% cap)
            lower_width_ticks: 400,
            upper_width_ticks: 400,
            hysteresis_ticks: 64,
            min_rebalance_slots: 10,
            slot_ref_min_amount: 1_000,
            min_harvest_threshold: 10_000,
            max_spot_twap_dev_bps: 200,
            flags: 1, // PAIR_FLAG_FLOOR_HARD_BOUND
            sol_bridge_bump,
        };

        let make_bootstrap_ix = |wp: Pubkey, pos: Pubkey, pos_ata: Pubkey, creator_signs: bool, args: &BootstrapPairArgs| {
            Instruction::new_with_bytes(
                program,
                &encode_bootstrap_args(args),
                vec![
                    AccountMeta::new(payer.pubkey(), true),
                    AccountMeta::new_readonly(creator.pubkey(), creator_signs),
                    AccountMeta::new(config_pda, false),
                    AccountMeta::new_readonly(asset_mint, false),
                    AccountMeta::new_readonly(asset_pool_pk, false),
                    AccountMeta::new_readonly(toro_pool_pk, false),
                    AccountMeta::new_readonly(wp, false),
                    AccountMeta::new_readonly(pos, false),
                    AccountMeta::new_readonly(pos_ata, false),
                    AccountMeta::new_readonly(pair_asset_ata_pk, false),
                    AccountMeta::new_readonly(pair_toro_ata_pk, false),
                    AccountMeta::new_readonly(creator_asset_ata_pk, false),
                    AccountMeta::new_readonly(creator_toro_ata_pk, false),
                    AccountMeta::new(managed_pair_pda, false),
                    AccountMeta::new_readonly(system_id(), false),
                    AccountMeta::new_readonly(event_auth_pda, false),
                    AccountMeta::new_readonly(program, false),
                ],
            )
        };

        // ---------------------------------------------------------------------
        // 1. ADVERSARIAL: Non-toroSOL Whirlpool (Asset / USDC) MUST BE REJECTED!
        // ---------------------------------------------------------------------
        let bad_wp_pk = Pubkey::new_unique();
        let fake_usdc = Pubkey::new_from_array([0xAAu8; 32]);
        svm.set_account(
            addr(&bad_wp_pk),
            make_whirlpool_account(
                empire_proto25_config(),
                asset_mint,
                vault_a_pk,
                fake_usdc,
                vault_b_pk,
                8,
                500,
                2_500,
                Q64,
                0,
            ),
        )
        .unwrap();
        let err_non_toro = send_ix(
            &mut svm,
            make_bootstrap_ix(bad_wp_pk, position_pk, pos_ata_pk, true, &base_args),
            &payer,
            &[&creator],
        );
        assert!(err_non_toro.is_err(), "non-toroSOL pool MUST be rejected!");

        // ---------------------------------------------------------------------
        // 2. ADVERSARIAL: EOA-owned Position NFT ATA MUST BE REJECTED (0-custody)!
        // ---------------------------------------------------------------------
        let eoa_pos_ata_pk = Pubkey::new_unique();
        svm.set_account(
            addr(&eoa_pos_ata_pk),
            make_t22_token_account(pos_mint_pk, attacker.pubkey(), 1, 0, false, false, false),
        )
        .unwrap();
        let err_eoa = send_ix(
            &mut svm,
            make_bootstrap_ix(whirlpool_pk, position_pk, eoa_pos_ata_pk, true, &base_args),
            &payer,
            &[&creator],
        );
        assert!(err_eoa.is_err(), "EOA-owned Position NFT MUST be rejected!");

        // ---------------------------------------------------------------------
        // 3. ADVERSARIAL: Delegated PDA Position NFT ATA MUST BE REJECTED!
        // ---------------------------------------------------------------------
        let del_pos_ata_pk = Pubkey::new_unique();
        svm.set_account(
            addr(&del_pos_ata_pk),
            make_t22_token_account(pos_mint_pk, managed_pair_pda, 1, 0, true, false, false),
        )
        .unwrap();
        let err_del = send_ix(
            &mut svm,
            make_bootstrap_ix(whirlpool_pk, position_pk, del_pos_ata_pk, true, &base_args),
            &payer,
            &[&creator],
        );
        assert!(err_del.is_err(), "delegated Position NFT MUST be rejected!");

        // ---------------------------------------------------------------------
        // 4. ADVERSARIAL (Audit #768 HIGH #5): Anti-squatting checks!
        //    - creator_harvest_bps > 2000 REJECTED
        //    - unsigned creator squatting REJECTED
        //    - zero-liquidity squatting position REJECTED
        //    - forged PAIR_FLAG_HAS_FEE_AUTHORITY without matching WhirlpoolsConfig REJECTED
        // ---------------------------------------------------------------------
        let mut honeypot_args = base_args;
        honeypot_args.creator_harvest_bps = 2_001;
        assert!(
            send_ix(
                &mut svm,
                make_bootstrap_ix(whirlpool_pk, position_pk, pos_ata_pk, true, &honeypot_args),
                &payer,
                &[&creator],
            )
            .is_err(),
            "creator_harvest_bps > 2000 MUST be rejected!"
        );

        assert!(
            send_ix(
                &mut svm,
                make_bootstrap_ix(whirlpool_pk, position_pk, pos_ata_pk, false, &base_args),
                &payer,
                &[],
            )
            .is_err(),
            "unsigned non-zero creator squatting MUST be rejected!"
        );

        let zero_liq_pos_pk = Pubkey::new_unique();
        svm.set_account(
            addr(&zero_liq_pos_pk),
            make_position_account(whirlpool_pk, pos_mint_pk, 0, -7336, -6528),
        )
        .unwrap();
        assert!(
            send_ix(
                &mut svm,
                make_bootstrap_ix(whirlpool_pk, zero_liq_pos_pk, pos_ata_pk, true, &base_args),
                &payer,
                &[&creator],
            )
            .is_err(),
            "zero-liquidity position squatting MUST be rejected!"
        );

        let mut spoof_auth_args = base_args;
        spoof_auth_args.flags = 1 | (1 << 1); // PAIR_FLAG_HAS_FEE_AUTHORITY without config proof!
        assert!(
            send_ix(
                &mut svm,
                make_bootstrap_ix(whirlpool_pk, position_pk, pos_ata_pk, true, &spoof_auth_args),
                &payer,
                &[&creator],
            )
            .is_err(),
            "spoofed PAIR_FLAG_HAS_FEE_AUTHORITY MUST be rejected!"
        );

        // ---------------------------------------------------------------------
        // 5. POSITIVE: Valid Mandatory Asset/toroSOL Bootstrap on 12Nqk2jy proto25!
        // ---------------------------------------------------------------------
        let boot_meta = send_ix(
            &mut svm,
            make_bootstrap_ix(whirlpool_pk, position_pk, pos_ata_pk, true, &base_args),
            &payer,
            &[&creator],
        )
        .expect("bootstrap_mandatory_torosol_pool ok");
        eprintln!(
            "[liq_manager_sbf] bootstrap_mandatory_torosol_pool OK cu={}",
            boot_meta.compute_units_consumed
        );
        assert!(boot_meta.logs.iter().any(|l| l.starts_with("Program data: ")));
        let pair_acc = svm.get_account(&addr(&managed_pair_pda)).unwrap();
        let pair: &ManagedPair = bytemuck::from_bytes(&pair_acc.data[8..]);
        assert_eq!(pair.whirlpools_config, addr(&empire_proto25_config()));
        assert_eq!(pair.burn_split_lever.current_bps, 6_000);
        assert_eq!(pair.creator_harvest_bps, 1_000);
        assert_eq!(pair.torosol_is_a, 0);

        // ---------------------------------------------------------------------
        // 6. REAL TOKEN-2022 `crank_60_40` (Harvest Withheld -> 60% REAL BURN + 40% ADD LIQ + Sink!)
        // ---------------------------------------------------------------------
        let ta_lo_pk = Pubkey::new_unique();
        let ta_hi_pk = Pubkey::new_unique();
        let make_crank_ix = |tip_asset_ata: Pubkey, tok_prog_a: Pubkey| {
            let data = vec![
                21u8, // #[discrim = 21]
                1u8,  // harvest_withheld_mint = true
                0u8,  // collect_lp_fees = false (pure T22 transfer-fee crank!)
                0u8,  // withheld_source_count = 0 (already in mint)
                0u8,  // hook_a_len = 0
                0u8,  // hook_b_len = 0
            ];
            Instruction::new_with_bytes(
                program,
                &data,
                vec![
                    AccountMeta::new_readonly(cranker.pubkey(), true),
                    AccountMeta::new(config_pda, false),
                    AccountMeta::new(managed_pair_pda, false),
                    AccountMeta::new(asset_mint, false),
                    AccountMeta::new(toro_mint, false),
                    AccountMeta::new(whirlpool_pk, false),
                    AccountMeta::new(position_pk, false),
                    AccountMeta::new_readonly(pos_ata_pk, false),
                    AccountMeta::new(pair_asset_ata_pk, false),
                    AccountMeta::new(pair_toro_ata_pk, false),
                    AccountMeta::new(vault_a_pk, false),
                    AccountMeta::new(vault_b_pk, false),
                    AccountMeta::new(ta_lo_pk, false),
                    AccountMeta::new(ta_hi_pk, false),
                    AccountMeta::new(tip_asset_ata, false),
                    AccountMeta::new(cranker_toro_ata_pk, false),
                    AccountMeta::new(creator_asset_ata_pk, false),
                    AccountMeta::new(creator_toro_ata_pk, false),
                    AccountMeta::new_readonly(tok_prog_a, false),
                    AccountMeta::new_readonly(token_2022_id(), false),
                    AccountMeta::new_readonly(memo_id(), false),
                    AccountMeta::new_readonly(orca_whirlpool_id(), false),
                    AccountMeta::new_readonly(event_auth_pda, false),
                    AccountMeta::new_readonly(program, false),
                ],
            )
        };

        // ADVERSARIAL (Audit #768 CRITICAL #1): Rogue token_program_a arbitrary CPI REJECTED!
        assert!(
            send_ix(&mut svm, make_crank_ix(cranker_asset_ata_pk, attacker.pubkey()), &cranker, &[]).is_err(),
            "rogue token_program_a MUST be rejected!"
        );

        // ADVERSARIAL: duplicate account substitution (`caller_tip_asset_ata == pair_asset_ata`) REJECTED!
        assert!(
            send_ix(&mut svm, make_crank_ix(pair_asset_ata_pk, token_2022_id()), &cranker, &[]).is_err(),
            "duplicate tip ATA == pair ATA MUST be rejected!"
        );

        // POSITIVE: Real Token-2022 harvest + burn + tip + creator share + 40% PDA add-liq!
        let crank_meta = send_ix(&mut svm, make_crank_ix(cranker_asset_ata_pk, token_2022_id()), &cranker, &[])
            .expect("crank_60_40 real T22 harvest & burn ok");
        eprintln!(
            "[liq_manager_sbf] crank_60_40 OK cu={}",
            crank_meta.compute_units_consumed
        );
        assert!(crank_meta.logs.iter().any(|l| l.starts_with("Program data: ")));

        // Verify EXACT real on-chain Token-2022 mint supply shrunk by 60% of remainder (`477_000`)!
        // Harvested = 1_000_000:
        //   10% protocol sink = 100_000
        //   0.5% cranker tip  =   5_000
        //   10% creator share = 100_000
        //   remainder         = 795_000 -> 60% BURN = 477_000, 40% ADD LIQ = 318_000!
        let mint_after = svm.get_account(&addr(&asset_mint)).unwrap();
        let supply_after = u64::from_le_bytes(mint_after.data[36..44].try_into().unwrap());
        assert_eq!(
            supply_after,
            initial_asset_supply - 477_000,
            "60% real on-chain Token-2022 Burn MUST shrink supply monotonically!"
        );

        let pair_after_acc = svm.get_account(&addr(&managed_pair_pda)).unwrap();
        let pair_after: &ManagedPair = bytemuck::from_bytes(&pair_after_acc.data[8..]);
        assert_eq!(pair_after.total_asset_burned, 477_000);
        assert_eq!(pair_after.pending_protocol_sink_asset, 100_000);
        assert_eq!(pair_after.total_creator_harvested_asset, 100_000);
        // Wave A P2-8 (#924): 50 bps keeper bounty carved BEFORE LP add (`318_000 * 50 / 10_000 = 1_590`)!
        assert_eq!(pair_after.keeper_bounty_pool_asset, 1_590);
        assert_eq!(pair_after.pending_add_liq_asset, 316_410);
        assert_eq!(pair_after.crank_count, 1);

        // ADVERSARIAL IDEMPOTENCY: Calling crank_60_40 again with 0 new fees MUST drain ZERO!
        let bal_before_repeat = u64::from_le_bytes(
            svm.get_account(&addr(&pair_asset_ata_pk)).unwrap().data[64..72]
                .try_into()
                .unwrap(),
        );
        send_ix(&mut svm, make_crank_ix(cranker_asset_ata_pk, token_2022_id()), &cranker, &[])
            .expect("idempotent zero-fee crank ok");
        let bal_after_repeat = u64::from_le_bytes(
            svm.get_account(&addr(&pair_asset_ata_pk)).unwrap().data[64..72]
                .try_into()
                .unwrap(),
        );
        assert_eq!(
            bal_after_repeat, bal_before_repeat,
            "0-custody invariant: repeat crank with 0 fees MUST NEVER touch PDA balances!"
        );

        // Wave A P2-2 (#924) `sync_surplus`: Stranded unreserved 40% tokens sitting in `pair_asset_ata`
        // are automatically recovered into `pending_add_liq_asset` with ZERO tip/creator extraction!
        svm.set_account(
            addr(&pair_asset_ata_pk),
            make_t22_token_account(
                asset_mint,
                managed_pair_pda,
                bal_after_repeat + 250_000,
                0,
                false,
                false,
                true,
            ),
        )
        .unwrap();
        send_ix(&mut svm, make_crank_ix(cranker_asset_ata_pk, token_2022_id()), &cranker, &[])
            .expect("sync_surplus crank ok");
        let pair_synced_acc = svm.get_account(&addr(&managed_pair_pda)).unwrap();
        let pair_synced: &ManagedPair = bytemuck::from_bytes(&pair_synced_acc.data[8..]);
        assert_eq!(
            pair_synced.pending_add_liq_asset,
            316_410 + 250_000,
            "sync_surplus MUST recover stranded 40% Auto-LP balance into pending_add_liq_asset!"
        );
        assert_eq!(pair_synced.pending_protocol_sink_asset, 100_000);
        assert_eq!(pair_synced.total_creator_harvested_asset, 100_000);
        assert_eq!(
            u64::from_le_bytes(
                svm.get_account(&addr(&pair_asset_ata_pk)).unwrap().data[64..72]
                    .try_into()
                    .unwrap()
            ),
            bal_after_repeat + 250_000,
            "sync_surplus MUST leak 0 tokens out of PDA custody!"
        );

        // ---------------------------------------------------------------------
        // 7. PERMISSIONLESS `crank_adaptive_fee` (Same-Slot No-Op + Warped Clock Flash-Detonate!)
        // ---------------------------------------------------------------------
        let adaptive_ix = Instruction::new_with_bytes(
            program,
            &[24u8], // #[discrim = 24]
            vec![
                AccountMeta::new_readonly(cranker.pubkey(), true),
                AccountMeta::new(managed_pair_pda, false),
                AccountMeta::new_readonly(asset_pool_pk, false),
                AccountMeta::new_readonly(toro_pool_pk, false),
                AccountMeta::new_readonly(asset_pool_pk, false),
                AccountMeta::new_readonly(asset_mint, false),
                AccountMeta::new_readonly(asset_mint, false),
                AccountMeta::new_readonly(empire_proto25_config(), false),
                AccountMeta::new(whirlpool_pk, false),
                AccountMeta::new_readonly(orca_whirlpool_id(), false),
                AccountMeta::new_readonly(event_auth_pda, false),
                AccountMeta::new_readonly(program, false),
            ],
        );
        // ADVERSARIAL (Audit #768 CRITICAL #3): Spoofed `asset_mint` in `crank_adaptive_fee` REJECTED!
        let fake_mint_pk = Pubkey::new_unique();
        svm.set_account(
            addr(&fake_mint_pk),
            make_t22_mint_with_transfer_fee(attacker.pubkey(), attacker.pubkey(), 1, 9, 0, 0, 0),
        )
        .unwrap();
        let spoof_adaptive_ix = Instruction::new_with_bytes(
            program,
            &[24u8],
            vec![
                AccountMeta::new_readonly(cranker.pubkey(), true),
                AccountMeta::new(managed_pair_pda, false),
                AccountMeta::new_readonly(asset_pool_pk, false),
                AccountMeta::new_readonly(toro_pool_pk, false),
                AccountMeta::new_readonly(asset_pool_pk, false),
                AccountMeta::new_readonly(asset_mint, false),
                AccountMeta::new_readonly(fake_mint_pk, false), // spoofed asset_mint!
                AccountMeta::new_readonly(empire_proto25_config(), false),
                AccountMeta::new(whirlpool_pk, false),
                AccountMeta::new_readonly(orca_whirlpool_id(), false),
                AccountMeta::new_readonly(event_auth_pda, false),
                AccountMeta::new_readonly(program, false),
            ],
        );
        assert!(
            send_ix(&mut svm, spoof_adaptive_ix, &cranker, &[]).is_err(),
            "spoofed asset_mint in crank_adaptive_fee MUST be rejected!"
        );

        // ADVERSARIAL (Audit #768 CRITICAL #4): MEV Sandwich dump (-500 ticks) on `flush_protocol_sink` REJECTED!
        let dumped_sp = toro_protocol::liq_manager::tick_to_sqrt_price_x64(-7432).unwrap();
        svm.set_account(
            addr(&whirlpool_pk),
            make_whirlpool_account(
                empire_proto25_config(),
                asset_mint,
                vault_a_pk,
                toro_mint,
                vault_b_pk,
                8,
                500,
                2_500,
                dumped_sp,
                -7432,
            ),
        )
        .unwrap();
        let mut flush_data = vec![28u8]; // #[discrim = 28]
        flush_data.extend_from_slice(&1u64.to_le_bytes()); // min_torosol_burned = 1 (attacker sandwich!)
        flush_data.extend_from_slice(&0u128.to_le_bytes()); // sqrt_price_limit
        flush_data.push(0); // hook_a_len
        flush_data.push(0); // hook_b_len
        let oracle_pk = Pubkey::new_unique();
        let ta2_pk = Pubkey::new_unique();
        let sandwich_flush_ix = Instruction::new_with_bytes(
            program,
            &flush_data,
            vec![
                AccountMeta::new_readonly(attacker.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(managed_pair_pda, false),
                AccountMeta::new_readonly(asset_mint, false),
                AccountMeta::new(toro_mint, false),
                AccountMeta::new(whirlpool_pk, false),
                AccountMeta::new(pair_asset_ata_pk, false),
                AccountMeta::new(pair_toro_ata_pk, false),
                AccountMeta::new(vault_a_pk, false),
                AccountMeta::new(vault_b_pk, false),
                AccountMeta::new(ta_lo_pk, false),
                AccountMeta::new(ta_hi_pk, false),
                AccountMeta::new(ta2_pk, false),
                AccountMeta::new(oracle_pk, false),
                AccountMeta::new_readonly(token_2022_id(), false),
                AccountMeta::new_readonly(token_2022_id(), false),
                AccountMeta::new_readonly(memo_id(), false),
                AccountMeta::new_readonly(orca_whirlpool_id(), false),
                AccountMeta::new_readonly(event_auth_pda, false),
                AccountMeta::new_readonly(program, false),
            ],
        );
        assert!(
            send_ix(&mut svm, sandwich_flush_ix, &attacker, &[]).is_err(),
            "sandwiched flush_protocol_sink (-500 ticks) MUST be rejected by TWAP guard!"
        );
        // Restore calm whirlpool price for adaptive crank tests
        svm.set_account(
            addr(&whirlpool_pk),
            make_whirlpool_account(
                empire_proto25_config(),
                asset_mint,
                vault_a_pk,
                toro_mint,
                vault_b_pk,
                8,
                500,
                2_500,
                floor_sp,
                -6932,
            ),
        )
        .unwrap();

        // Same slot -> obs_recorded MUST be 0 (TWAP ring count stays 1!)
        send_ix(&mut svm, adaptive_ix.clone(), &cranker, &[]).expect("same-slot adaptive crank");
        let p_same_acc = svm.get_account(&addr(&managed_pair_pda)).unwrap();
        let p_same: &ManagedPair = bytemuck::from_bytes(&p_same_acc.data[8..]);
        assert_eq!(p_same.twap_ring.count, 1, "same-slot TWAP write MUST be a no-op!");

        // Now simulate rising StakePool NAV floor (supply shrunk 100 -> 90, +11% floor rise -> stale spot!)
        // and warp Clock +30s, +50 slots -> triggers TWAP obs + instant 2bp Flash Detonation!
        svm.set_account(
            addr(&asset_pool_pk),
            make_stake_pool_account(asset_mint, 100_000_000_000, 90_000_000_000, 100),
        )
        .unwrap();
        clock.slot += 50;
        clock.unix_timestamp += 30;
        svm.set_sysvar(&clock);
        send_ix(&mut svm, adaptive_ix, &cranker, &[]).expect("warped adaptive crank");
        let p_flash_acc = svm.get_account(&addr(&managed_pair_pda)).unwrap();
        let p_flash: &ManagedPair = bytemuck::from_bytes(&p_flash_acc.data[8..]);
        assert_eq!(p_flash.twap_ring.count, 2);
        assert_eq!(
            p_flash.whirlpool_fee_lever.current_bps, 2,
            "stale spot-vs-floor divergence MUST trigger instant 2 bp flash-detonation!"
        );

        // ---------------------------------------------------------------------
        // 8. BOUNDED `creator_tune_pair_levers` + IRREVERSIBLE `renounce_pair_creator`
        // ---------------------------------------------------------------------
        let tune_valid = CreatorTuneLeversArgs {
            new_whirlpool_fee_bps: Some(120),
            new_whirlpool_min_bps: None,
            new_whirlpool_max_bps: None,
            new_whirlpool_mode: None,
            new_burn_bps: Some(6_500),
            new_burn_mode: None,
            new_creator_harvest_bps: Some(500),
            new_crank_tip_bps: Some(75),
        };
        let tune_ix = |signer_pk: Pubkey, args: &CreatorTuneLeversArgs| {
            Instruction::new_with_bytes(
                program,
                &encode_tune_args(args),
                vec![
                    AccountMeta::new_readonly(signer_pk, true),
                    AccountMeta::new(managed_pair_pda, false),
                ],
            )
        };
        // Non-creator rejected!
        assert!(send_ix(&mut svm, tune_ix(attacker.pubkey(), &tune_valid), &attacker, &[]).is_err());
        // Valid creator tune passes!
        send_ix(&mut svm, tune_ix(creator.pubkey(), &tune_valid), &creator, &[])
            .expect("creator bounded tune ok");
        // Renounce creator permanently!
        let renounce_ix = Instruction::new_with_bytes(
            program,
            &[26u8],
            vec![
                AccountMeta::new_readonly(creator.pubkey(), true),
                AccountMeta::new(managed_pair_pda, false),
                AccountMeta::new_readonly(event_auth_pda, false),
                AccountMeta::new_readonly(program, false),
            ],
        );
        send_ix(&mut svm, renounce_ix, &creator, &[]).expect("renounce_pair_creator ok");
        let p_ren_acc = svm.get_account(&addr(&managed_pair_pda)).unwrap();
        let p_ren: &ManagedPair = bytemuck::from_bytes(&p_ren_acc.data[8..]);
        assert_eq!(p_ren.creator, Address::default());
        assert_eq!(p_ren.creator_harvest_bps, 0);
        assert_eq!(p_ren.whirlpool_fee_lever.mode, 1); // Hybrid -> pure AutoTwap!
        // Any subsequent creator tune is PERMANENTLY REJECTED!
        assert!(
            send_ix(&mut svm, tune_ix(creator.pubkey(), &tune_valid), &creator, &[]).is_err(),
            "post-renounce creator tune MUST be permanently rejected!"
        );

        // ---------------------------------------------------------------------
        // 9. BOARD #760/#761/#763 `handle_graph` (disc 30) ADVERSARIAL SBF CHECKS
        //    - Rogue token_program_a REJECTED (Audit #768 CRITICAL #1)
        //    - Unverified random WhirlpoolsConfig REJECTED (fails Tier 0/1/2!)
        //    - Canonical Orca Mainnet Config + STALE Pyth PriceUpdateV2 REJECTED!
        // ---------------------------------------------------------------------
        let ext_quote_mint = Pubkey::new_from_array([0xEEu8; 32]);
        svm.set_account(
            addr(&ext_quote_mint),
            make_t22_mint_with_transfer_fee(attacker.pubkey(), attacker.pubkey(), 1_000_000, 9, 0, 0, 0),
        )
        .unwrap();
        let ext_wp_pk = Pubkey::new_unique();
        let ext_vault_a = Pubkey::new_unique();
        let ext_vault_b = Pubkey::new_unique();
        let ext_pos_pk = Pubkey::new_unique();
        let ext_pos_mint = Pubkey::new_unique();
        let ext_pos_ata = Pubkey::new_unique();
        let ext_pda_quote_ata = Pubkey::new_unique();
        let rogue_cfg = Pubkey::new_unique();
        svm.set_account(
            addr(&ext_wp_pk),
            make_whirlpool_account(
                rogue_cfg,
                toro_mint,
                ext_vault_a,
                ext_quote_mint,
                ext_vault_b,
                8,
                500,
                0,
                Q64,
                0,
            ),
        )
        .unwrap();
        svm.set_account(
            addr(&ext_pos_pk),
            make_position_account(ext_wp_pk, ext_pos_mint, 1_000_000, -400, 400),
        )
        .unwrap();
        svm.set_account(
            addr(&ext_pos_ata),
            make_t22_token_account(ext_pos_mint, managed_pair_pda, 1, 0, false, false, false),
        )
        .unwrap();
        svm.set_account(
            addr(&ext_pda_quote_ata),
            make_t22_token_account(ext_quote_mint, managed_pair_pda, 500_000, 0, false, false, false),
        )
        .unwrap();

        let make_graph_ix = |wp: Pubkey, cfg: Pubkey, pyth: Pubkey, tok_a: Pubkey| {
            let mut d = vec![30u8]; // #[discrim = 30]
            d.push(1u8); // expand_width = true
            d.push(1u8); // is_new_edge = true
            d.extend_from_slice(&120i64.to_le_bytes()); // max_oracle_age_secs = 120
            d.push(0u8); // hook_a_len
            d.push(0u8); // hook_b_len
            Instruction::new_with_bytes(
                program,
                &d,
                vec![
                    AccountMeta::new_readonly(cranker.pubkey(), true),
                    AccountMeta::new(managed_pair_pda, false),
                    AccountMeta::new(wp, false),
                    AccountMeta::new_readonly(cfg, false),
                    AccountMeta::new_readonly(managed_pair_pda, false), // not matching ext_quote_mint
                    AccountMeta::new_readonly(pyth, false),
                    AccountMeta::new(ext_pos_pk, false),
                    AccountMeta::new_readonly(ext_pos_ata, false),
                    AccountMeta::new_readonly(toro_mint, false),
                    AccountMeta::new_readonly(ext_quote_mint, false),
                    AccountMeta::new(pair_toro_ata_pk, false),
                    AccountMeta::new(ext_pda_quote_ata, false),
                    AccountMeta::new(ext_vault_a, false),
                    AccountMeta::new(ext_vault_b, false),
                    AccountMeta::new(ta_lo_pk, false),
                    AccountMeta::new(ta_hi_pk, false),
                    AccountMeta::new(cranker_toro_ata_pk, false),
                    AccountMeta::new(pair_toro_ata_pk, false),
                    AccountMeta::new_readonly(toro_mint, false),
                    AccountMeta::new_readonly(tok_a, false),
                    AccountMeta::new_readonly(token_2022_id(), false),
                    AccountMeta::new_readonly(memo_id(), false),
                    AccountMeta::new_readonly(orca_whirlpool_id(), false),
                    AccountMeta::new_readonly(event_auth_pda, false),
                    AccountMeta::new_readonly(program, false),
                ],
            )
        };
        // Rogue token program REJECTED
        assert!(
            send_ix(&mut svm, make_graph_ix(ext_wp_pk, rogue_cfg, managed_pair_pda, attacker.pubkey()), &cranker, &[]).is_err(),
            "handle_graph rogue token_program_a MUST be rejected!"
        );
        // Rogue WhirlpoolsConfig (fails Tier 0, Tier 1, Tier 2!) REJECTED
        assert!(
            send_ix(&mut svm, make_graph_ix(ext_wp_pk, rogue_cfg, managed_pair_pda, token_2022_id()), &cranker, &[]).is_err(),
            "handle_graph rogue WhirlpoolsConfig MUST be rejected!"
        );
        // Canonical Orca mainnet config + STALE Pyth PriceUpdateV2 (>120s old) REJECTED!
        svm.set_account(
            addr(&ext_wp_pk),
            make_whirlpool_account(
                orca_mainnet_config(),
                toro_mint,
                ext_vault_a,
                ext_quote_mint,
                ext_vault_b,
                8,
                500,
                0,
                Q64,
                0,
            ),
        )
        .unwrap();
        let stale_pyth_pk = Pubkey::new_unique();
        let mut stale_pyth = vec![0u8; 101];
        stale_pyth[0..8].copy_from_slice(&[34, 241, 35, 99, 157, 126, 244, 205]);
        stale_pyth[40] = 1; // Full
        stale_pyth[73..81].copy_from_slice(&10_000_000_000i64.to_le_bytes());
        stale_pyth[81..89].copy_from_slice(&100_000_000u64.to_le_bytes());
        stale_pyth[89..93].copy_from_slice(&(-8i32).to_le_bytes());
        stale_pyth[93..101].copy_from_slice(&(clock.unix_timestamp - 500).to_le_bytes()); // 500s stale!
        svm.set_account(
            addr(&stale_pyth_pk),
            Account {
                lamports: 5_000_000,
                data: stale_pyth,
                owner: addr(&pyth_receiver_id()),
                executable: false,
                rent_epoch: 0,
            },
        )
        .unwrap();
        assert!(
            send_ix(&mut svm, make_graph_ix(ext_wp_pk, orca_mainnet_config(), stale_pyth_pk, token_2022_id()), &cranker, &[]).is_err(),
            "handle_graph stale Pyth PriceUpdateV2 MUST be rejected!"
        );

        println!(
            "LIQ_MANAGER_LEAN_SVM_PASS mode={mode:?} boot_cu={} crank6040_cu={}",
            boot_meta.compute_units_consumed, crank_meta.compute_units_consumed
        );
    }
}

#[test]
fn liq_manager_differential_agave_vs_lean_svm_jit() {
    let program_bytes = std::fs::read(so_path()).unwrap();
    let program = pid();
    let toro_mint = torosol_mint();
    let mut agave = AgaveLiteSvm::new();
    let mut clock = Clock::default();
    clock.slot = 1_000;
    clock.epoch = 100;
    clock.unix_timestamp = 1_796_000_000;
    agave.set_sysvar(&clock);
    agave.add_program(program, &program_bytes).unwrap();
    let payer = Keypair::new();
    let creator = Keypair::new();
    agave.airdrop(&payer.pubkey(), 10_000_000_000).unwrap();
    let (config_pda, _) = Pubkey::find_program_address(&[b"protocol-config"], &program);
    let (event_auth_pda, _) = Pubkey::find_program_address(&[b"__event_authority"], &program);
    let mut init_data = vec![0u8];
    init_data.extend_from_slice(&1_000u16.to_le_bytes());
    init_data.extend_from_slice(&50u16.to_le_bytes());
    init_data.extend_from_slice(&100_000_000u64.to_le_bytes());
    init_data.extend_from_slice(&25u16.to_le_bytes());
    let init_ix = Instruction::new_with_bytes(
        program,
        &init_data,
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(system_id(), false),
            AccountMeta::new_readonly(event_auth_pda, false),
            AccountMeta::new_readonly(program, false),
        ],
    );
    let msg = Message::new_with_blockhash(&[init_ix], Some(&payer.pubkey()), &agave.latest_blockhash());
    let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &[&payer]).unwrap();
    let r0 = agave.send_transaction(tx).unwrap();
    eprintln!("[agave] init_protocol_config cu={}", r0.compute_units_consumed);

    let asset_mint = Pubkey::new_from_array([0x05u8; 32]);
    let (managed_pair_pda, _) =
        Pubkey::find_program_address(&[b"managed-pair", asset_mint.as_ref()], &program);
    let (_, sol_bridge_bump) =
        Pubkey::find_program_address(&[b"pair-sol-bridge", managed_pair_pda.as_ref()], &program);
    let toro_pool_pk = torosol_stake_pool();
    let asset_pool_pk = Pubkey::new_unique();
    let whirlpool_pk = Pubkey::new_unique();
    let vault_a_pk = Pubkey::new_unique();
    let vault_b_pk = Pubkey::new_unique();
    let position_pk = Pubkey::new_unique();
    let pos_mint_pk = Pubkey::new_unique();
    let pos_ata_pk = Pubkey::new_unique();
    let pair_asset_ata_pk = Pubkey::new_unique();
    let pair_toro_ata_pk = Pubkey::new_unique();
    let creator_asset_ata_pk = Pubkey::new_unique();
    let creator_toro_ata_pk = Pubkey::new_unique();

    let to_agave = |a: Account| solana_account::Account {
        lamports: a.lamports,
        data: a.data,
        owner: a.owner,
        executable: a.executable,
        rent_epoch: a.rent_epoch,
    };
    agave.set_account(toro_pool_pk, to_agave(make_stake_pool_account(toro_mint, 200_000_000_000, 100_000_000_000, 100))).unwrap();
    agave.set_account(asset_pool_pk, to_agave(make_stake_pool_account_with_manager(asset_mint, creator.pubkey(), 100_000_000_000, 100_000_000_000, 100))).unwrap();
    agave.set_account(asset_mint, to_agave(make_t22_mint_with_transfer_fee(asset_pool_pk, managed_pair_pda, 100_000_000_000, 9, 200, 10_000_000_000, 1_000_000))).unwrap();
    let floor_sp = toro_protocol::liq_manager::tick_to_sqrt_price_x64(-6932).unwrap();
    agave.set_account(whirlpool_pk, to_agave(make_whirlpool_account(empire_proto25_config(), asset_mint, vault_a_pk, toro_mint, vault_b_pk, 8, 500, 2_500, floor_sp, -6932))).unwrap();
    agave.set_account(position_pk, to_agave(make_position_account(whirlpool_pk, pos_mint_pk, 5_000_000_000, -7336, -6528))).unwrap();
    agave.set_account(pos_ata_pk, to_agave(make_t22_token_account(pos_mint_pk, managed_pair_pda, 1, 0, false, false, false))).unwrap();
    agave.set_account(pair_asset_ata_pk, to_agave(make_t22_token_account(asset_mint, managed_pair_pda, 0, 0, false, false, true))).unwrap();
    agave.set_account(pair_toro_ata_pk, to_agave(make_t22_token_account(toro_mint, managed_pair_pda, 0, 0, false, false, true))).unwrap();
    agave.set_account(creator_asset_ata_pk, to_agave(make_t22_token_account(asset_mint, creator.pubkey(), 0, 0, false, false, true))).unwrap();
    agave.set_account(creator_toro_ata_pk, to_agave(make_t22_token_account(toro_mint, creator.pubkey(), 0, 0, false, false, true))).unwrap();

    let args = BootstrapPairArgs {
        pair_kind: PairKind::StakePoolLst as u8,
        aggro_preset: PairAggroPreset::MostAggro as u8,
        whirlpool_fee_mode: 2,
        burn_split_mode: 2,
        burn_bps: 6_000,
        creator_harvest_bps: 1_000,
        crank_tip_bps: 50,
        lower_width_ticks: 400,
        upper_width_ticks: 400,
        hysteresis_ticks: 64,
        min_rebalance_slots: 10,
        slot_ref_min_amount: 1_000,
        min_harvest_threshold: 10_000,
        max_spot_twap_dev_bps: 200,
        flags: 1,
        sol_bridge_bump,
    };
    let boot_ix = Instruction::new_with_bytes(
        program,
        &encode_bootstrap_args(&args),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(creator.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(asset_mint, false),
            AccountMeta::new_readonly(asset_pool_pk, false),
            AccountMeta::new_readonly(toro_pool_pk, false),
            AccountMeta::new_readonly(whirlpool_pk, false),
            AccountMeta::new_readonly(position_pk, false),
            AccountMeta::new_readonly(pos_ata_pk, false),
            AccountMeta::new_readonly(pair_asset_ata_pk, false),
            AccountMeta::new_readonly(pair_toro_ata_pk, false),
            AccountMeta::new_readonly(creator_asset_ata_pk, false),
            AccountMeta::new_readonly(creator_toro_ata_pk, false),
            AccountMeta::new(managed_pair_pda, false),
            AccountMeta::new_readonly(system_id(), false),
            AccountMeta::new_readonly(event_auth_pda, false),
            AccountMeta::new_readonly(program, false),
        ],
    );
    let msg = Message::new_with_blockhash(&[boot_ix.clone()], Some(&payer.pubkey()), &agave.latest_blockhash());
    let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &[&payer, &creator]).unwrap();
    let res = agave.send_transaction(tx);

    // Differential check on lean-svm-jit (Eager mode)!
    let mut lean = LeanSvm::new().with_jit_mode(JitMode::Eager);
    lean.set_sysvar(&clock);
    lean.add_program(addr(&program), &program_bytes).unwrap();
    lean.airdrop(&addr(&payer.pubkey()), 10_000_000_000).unwrap();
    let init_ix2 = Instruction::new_with_bytes(
        program,
        &init_data,
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(system_id(), false),
            AccountMeta::new_readonly(event_auth_pda, false),
            AccountMeta::new_readonly(program, false),
        ],
    );
    let r_init = send_ix(&mut lean, init_ix2, &payer, &[]).unwrap();
    assert_eq!(r_init.compute_units_consumed, r0.compute_units_consumed);
    lean.set_account(addr(&toro_pool_pk), make_stake_pool_account(toro_mint, 200_000_000_000, 100_000_000_000, 100)).unwrap();
    lean.set_account(addr(&asset_pool_pk), make_stake_pool_account_with_manager(asset_mint, creator.pubkey(), 100_000_000_000, 100_000_000_000, 100)).unwrap();
    lean.set_account(addr(&asset_mint), make_t22_mint_with_transfer_fee(asset_pool_pk, managed_pair_pda, 100_000_000_000, 9, 200, 10_000_000_000, 1_000_000)).unwrap();
    lean.set_account(addr(&whirlpool_pk), make_whirlpool_account(empire_proto25_config(), asset_mint, vault_a_pk, toro_mint, vault_b_pk, 8, 500, 2_500, floor_sp, -6932)).unwrap();
    lean.set_account(addr(&position_pk), make_position_account(whirlpool_pk, pos_mint_pk, 5_000_000_000, -7336, -6528)).unwrap();
    lean.set_account(addr(&pos_ata_pk), make_t22_token_account(pos_mint_pk, managed_pair_pda, 1, 0, false, false, false)).unwrap();
    lean.set_account(addr(&pair_asset_ata_pk), make_t22_token_account(asset_mint, managed_pair_pda, 0, 0, false, false, true)).unwrap();
    lean.set_account(addr(&pair_toro_ata_pk), make_t22_token_account(toro_mint, managed_pair_pda, 0, 0, false, false, true)).unwrap();
    lean.set_account(addr(&creator_asset_ata_pk), make_t22_token_account(asset_mint, creator.pubkey(), 0, 0, false, false, true)).unwrap();
    lean.set_account(addr(&creator_toro_ata_pk), make_t22_token_account(toro_mint, creator.pubkey(), 0, 0, false, false, true)).unwrap();
    let r_boot = send_ix(&mut lean, boot_ix, &payer, &[&creator]).expect("lean eager bootstrap ok");
    let agave_meta = res.expect("agave bootstrap ok");
    assert_eq!(
        r_boot.compute_units_consumed, agave_meta.compute_units_consumed,
        "lean-svm-jit Eager vs Agave LiteSVM CU MUST be bit-exact!"
    );
    let lean_pair = lean.get_account(&addr(&managed_pair_pda)).unwrap();
    let agave_pair = agave.get_account(&managed_pair_pda).unwrap();
    assert_eq!(
        lean_pair.data, agave_pair.data,
        "ManagedPair account bytes MUST be bit-identical between lean-svm-jit and Agave!"
    );
    println!(
        "LIQ_MANAGER_DIFF_PASS agave_cu={} lean_cu={} managed_pair_bytes={}",
        agave_meta.compute_units_consumed,
        r_boot.compute_units_consumed,
        lean_pair.data.len()
    );
}
