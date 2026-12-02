//! Comprehensive End-to-End `lean-svm-jit` SBF Test Suite for `toro-protocol::launchpad`,
//! `burnt-toroSOL` sink, `60/40` harvest+burn crank, `FeeLever` (`Chill`/`Balanced`/`MostAggro`
//! + anti-manipulation TWAP + irreversible renounce), PR #1508 `SlotReferenceFee`,
//! native creator `sol_referral_fee`, and `1x <= 4,096 B` wire budget!
//!
//! Loads REAL mainnet `spl_token_2022-11.0.0.so` + authentic `mock_stake_pool.so` at
//! `SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY` + compiled `toro_protocol.so` inside
//! `lean-svm-jit` (`JitMode::OnTheFly`).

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
        AggroPreset, FeeLeverMode, ParsedStakePool, ParsedTokenAccount, ORCA_WHIRLPOOL_PROGRAM_ID,
        Q64, SANCTUM_SPL_STAKE_POOL_PROGRAM, STAKE_PROGRAM_ID, SYSVAR_CLOCK_ID,
        SYSVAR_STAKE_HISTORY_ID, TOKEN_2022_PROGRAM_ID, TOROSOL_MANAGER_FEE_ACCOUNT, TOROSOL_MINT,
        TOROSOL_RESERVE_STAKE, TOROSOL_STAKE_POOL, TOROSOL_VALIDATOR_LIST,
        TOROSOL_WITHDRAW_AUTHORITY, TOROSOL_WITHDRAW_BUMP, WHIRLPOOL_ACCOUNT_DISC, WHIRLPOOL_LEN,
    },
    toro_protocol::state::{
        ActorRefCounter, LaunchedLst, ProtocolConfig, ACTOR_REF_SEED, EVENT_AUTHORITY_SEED,
        LAUNCHED_LST_SEED, MANAGED_PAIR_SEED, POOL_FEE_FLAG_INITIALIZED, POOL_FEE_FLAG_PDA_MANAGER,
        PROTOCOL_CONFIG_SEED, TOROSOL_SINK_VAULT_SEED,
    },
};

fn pid() -> Pubkey {
    "toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG"
        .parse()
        .unwrap()
}

fn pk(a: &Address) -> Pubkey {
    Pubkey::new_from_array(a.to_bytes())
}

fn addr(p: &Pubkey) -> Address {
    Address::new_from_array(p.to_bytes())
}

fn sys_pk() -> Pubkey {
    "11111111111111111111111111111111".parse().unwrap()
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
    sol_deposit_fee: (u64, u64),   // (num, den)
    sol_referral_pct: u8,
    sol_withdrawal_fee: (u64, u64), // (num, den)
) -> Vec<u8> {
    let mut d = vec![0u8; 611];
    d[0] = 1; // AccountType::StakePool
    d[1..33].copy_from_slice(manager.as_ref());
    d[33..65].copy_from_slice(manager.as_ref()); // staker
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
    d[o] = 0; o += 1; // next_epoch_fee = None
    d[o] = 0; o += 1; // preferred_deposit_validator = None
    d[o] = 0; o += 1; // preferred_withdraw_validator = None
    write_fee(&mut d, &mut o, 0, 10_000); // stake_deposit_fee
    write_fee(&mut d, &mut o, 0, 10_000); // stake_withdrawal_fee
    d[o] = 0; o += 1; // next_stake_withdrawal_fee = None
    d[o] = 0; o += 1; // stake_referral_fee
    d[o] = 0; o += 1; // sol_deposit_authority = None
    write_fee(&mut d, &mut o, sol_deposit_fee.0, sol_deposit_fee.1);
    d[o] = sol_referral_pct; o += 1;
    d[o] = 0; o += 1; // sol_withdraw_authority = None
    write_fee(&mut d, &mut o, sol_withdrawal_fee.0, sol_withdrawal_fee.1);
    d[o] = 0; // next_sol_withdrawal_fee = None

    // Sanity check our own parser reads exact fields back!
    let parsed = ParsedStakePool::parse(&d).expect("valid stake pool bytes");
    assert_eq!(parsed.total_lamports, total_lamports);
    assert_eq!(parsed.pool_token_supply, pool_token_supply);
    assert_eq!(parsed.sol_referral_fee, sol_referral_pct);
    d
}

/// Builds a valid Token-2022 Mint account with `TransferFeeConfig` extension (278 bytes)!
fn build_t22_transfer_fee_mint_data(
    mint_authority: &Pubkey,
    freeze_authority: Option<&Pubkey>,
    supply: u64,
    decimals: u8,
    fee_config_authority: Option<&Pubkey>,
    withdraw_withheld_authority: Option<&Pubkey>,
    fee_bps: u16,
    max_fee: u64,
    withheld_in_mint: u64,
) -> Vec<u8> {
    // 82 base + 83 padding to 165 + 1 AccountType(1) + 4 TLV header + 108 TransferFeeConfig = 278
    let mut d = vec![0u8; 278];
    d[0..4].copy_from_slice(&1u32.to_le_bytes());
    d[4..36].copy_from_slice(mint_authority.as_ref());
    d[36..44].copy_from_slice(&supply.to_le_bytes());
    d[44] = decimals;
    d[45] = 1; // is_initialized
    if let Some(fa) = freeze_authority {
        d[46..50].copy_from_slice(&1u32.to_le_bytes());
        d[50..82].copy_from_slice(fa.as_ref());
    }
    d[165] = 1; // AccountType::Mint
    // TLV header: type=1 (TransferFeeConfig), len=108
    d[166..168].copy_from_slice(&1u16.to_le_bytes());
    d[168..170].copy_from_slice(&108u16.to_le_bytes());
    let base = 170;
    if let Some(a) = fee_config_authority {
        d[base..base + 32].copy_from_slice(a.as_ref());
    }
    if let Some(a) = withdraw_withheld_authority {
        d[base + 32..base + 64].copy_from_slice(a.as_ref());
    }
    d[base + 64..base + 72].copy_from_slice(&withheld_in_mint.to_le_bytes());
    // older TransferFee: epoch=0, max_fee, bps
    d[base + 72..base + 80].copy_from_slice(&0u64.to_le_bytes());
    d[base + 80..base + 88].copy_from_slice(&max_fee.to_le_bytes());
    d[base + 88..base + 90].copy_from_slice(&fee_bps.to_le_bytes());
    // newer TransferFee: epoch=0, max_fee, bps
    d[base + 90..base + 98].copy_from_slice(&0u64.to_le_bytes());
    d[base + 98..base + 106].copy_from_slice(&max_fee.to_le_bytes());
    d[base + 106..base + 108].copy_from_slice(&fee_bps.to_le_bytes());
    d
}

/// Builds a valid Token-2022 TokenAccount with `TransferFeeAmount` extension (178 bytes)!
fn build_t22_account_data(mint: &Pubkey, owner: &Pubkey, amount: u64, withheld: u64) -> Vec<u8> {
    // 165 base + 1 AccountType(2) + 4 TLV header + 8 TransferFeeAmount = 178
    let mut d = vec![0u8; 178];
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(owner.as_ref());
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    d[108] = 1; // AccountState::Initialized
    d[165] = 2; // AccountType::Account
    d[166..168].copy_from_slice(&2u16.to_le_bytes()); // TransferFeeAmount
    d[168..170].copy_from_slice(&8u16.to_le_bytes());
    d[170..178].copy_from_slice(&withheld.to_le_bytes());
    d
}

/// Builds a valid 653-byte Orca Whirlpool account for on-chain spot TWAP testing (#765 #3).
fn build_whirlpool_data(
    mint_a: &Pubkey,
    mint_b: &Pubkey,
    liquidity: u128,
    sqrt_price: u128,
) -> Vec<u8> {
    let mut d = vec![0u8; WHIRLPOOL_LEN];
    d[0..8].copy_from_slice(&WHIRLPOOL_ACCOUNT_DISC);
    d[41..43].copy_from_slice(&8u16.to_le_bytes()); // tick_spacing
    d[49..65].copy_from_slice(&liquidity.to_le_bytes());
    d[65..81].copy_from_slice(&sqrt_price.to_le_bytes());
    d[101..133].copy_from_slice(mint_a.as_ref());
    d[181..213].copy_from_slice(mint_b.as_ref());
    d
}

fn plant_account(svm: &mut LeanSvm, key: &Pubkey, lamports: u64, data: Vec<u8>, owner: &Pubkey) {
    svm.set_account(
        addr(key),
        Account {
            lamports,
            data,
            owner: addr(owner),
            executable: false,
            rent_epoch: 0,
        },
    )
    .expect("set_account");
}

fn send_ix(svm: &mut LeanSvm, ix: Instruction, payer: &Keypair) -> lean_svm_jit::TransactionMetadata {
    let msg = Message::new_with_blockhash(&[ix], Some(&payer.pubkey()), &svm.latest_blockhash());
    let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &[payer]).unwrap();
    // Assert 1x <= 4,096 B wire budget (#744) on every single user instruction!
    let wire_len = 1 + 64 * tx.signatures.len() + tx.message.serialize().len();
    assert!(
        wire_len <= 4_096,
        "tx exceeded 4,096 B TransactionV1 wire budget: {wire_len} bytes"
    );
    svm.send_transaction(tx).expect("tx succeeded")
}

fn send_ix_err(svm: &mut LeanSvm, ix: Instruction, payer: &Keypair) -> String {
    let msg = Message::new_with_blockhash(&[ix], Some(&payer.pubkey()), &svm.latest_blockhash());
    let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &[payer]).unwrap();
    let res = svm.send_transaction(tx);
    assert!(res.is_err(), "expected tx failure, but succeeded!");
    format!("{res:?}")
}

fn read_t22_bal(svm: &LeanSvm, acc: &Pubkey) -> u64 {
    let a = svm.get_account(&addr(acc)).expect("token account exists");
    ParsedTokenAccount::parse(&a.data).unwrap().amount
}

fn read_sp(svm: &LeanSvm, sp: &Pubkey) -> ParsedStakePool {
    let a = svm.get_account(&addr(sp)).expect("stake pool exists");
    ParsedStakePool::parse(&a.data).unwrap()
}

fn read_mint_supply(svm: &LeanSvm, mint: &Pubkey) -> u64 {
    let a = svm.get_account(&addr(mint)).expect("mint exists");
    u64::from_le_bytes(a.data[36..44].try_into().unwrap())
}

#[test]
fn launchpad_full_lifecycle_burnt_torosol_sink_60_40_fee_lever_and_pr1508() {
    let elf_dir = find_litesvm_elf_dir();
    let token22_elf = std::fs::read(elf_dir.join("spl_token_2022-11.0.0.so")).unwrap();
    let toro_elf = toro_protocol_so();
    let sp_elf = mock_stake_pool_so();

    let program = pid();
    let t22_pk = pk(&TOKEN_2022_PROGRAM_ID);
    let sp_prog_pk = pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM);
    let toro_mint_pk = pk(&TOROSOL_MINT);
    let toro_sp_pk = pk(&TOROSOL_STAKE_POOL);
    let toro_wa_pk = pk(&TOROSOL_WITHDRAW_AUTHORITY);
    let toro_res_pk = pk(&TOROSOL_RESERVE_STAKE);
    let toro_vlist_pk = pk(&TOROSOL_VALIDATOR_LIST);
    let toro_mgr_fee_pk = pk(&TOROSOL_MANAGER_FEE_ACCOUNT);

    let mut svm = LeanSvm::new().with_jit_mode(JitMode::OnTheFly);
    svm.add_program(addr(&program), &toro_elf).unwrap();
    svm.add_program(TOKEN_2022_PROGRAM_ID, &token22_elf).unwrap();
    svm.add_program(SANCTUM_SPL_STAKE_POOL_PROGRAM, &sp_elf).unwrap();

    // Set initial clock (slot 1000, epoch 10, ts 1_700_000_000)
    svm.set_sysvar(&Clock {
        slot: 1_000,
        epoch_start_timestamp: 1_700_000_000,
        epoch: 10,
        leader_schedule_epoch: 11,
        unix_timestamp: 1_700_000_000,
    });

    let payer = Keypair::new();
    let cranker = Keypair::new();
    let trader_a = Keypair::new();
    let trader_b = Keypair::new();
    for kp in [&payer, &cranker, &trader_a, &trader_b] {
        svm.airdrop(&addr(&kp.pubkey()), 100_000_000_000).unwrap();
    }

    let (config_pda, _) = Pubkey::find_program_address(&[PROTOCOL_CONFIG_SEED], &program);
    let (sink_pda, _) = Pubkey::find_program_address(&[TOROSOL_SINK_VAULT_SEED], &program);
    let (event_authority, _) = Pubkey::find_program_address(&[EVENT_AUTHORITY_SEED], &program);

    // Plant live-shaped canonical `toroSOL` StakePool (20 SOL backing / 10 toroSOL = 2.00 SOL NAV!)
    let init_toro_lamports = 20_000_000_000u64;
    let init_toro_supply = 10_000_000_000u64;
    plant_account(
        &mut svm,
        &toro_mint_pk,
        10_000_000,
        build_t22_transfer_fee_mint_data(
            &toro_wa_pk,
            None,
            init_toro_supply,
            9,
            Some(&payer.pubkey()),
            Some(&payer.pubkey()),
            200,
            u64::MAX,
            0,
        ),
        &t22_pk,
    );
    plant_account(
        &mut svm,
        &toro_sp_pk,
        10_000_000,
        build_stake_pool_data(
            &payer.pubkey(),
            TOROSOL_WITHDRAW_BUMP,
            &toro_vlist_pk,
            &toro_res_pk,
            &toro_mint_pk,
            &toro_mgr_fee_pk,
            &t22_pk,
            init_toro_lamports,
            init_toro_supply,
            10,
            (0, 10_000),  // 0% deposit fee (matches live toroSOL!)
            100,
            (50, 10_000), // 0.50% withdrawal fee
        ),
        &sp_prog_pk,
    );
    plant_account(&mut svm, &toro_res_pk, init_toro_lamports, vec![0u8; 200], &sp_prog_pk);
    plant_account(&mut svm, &toro_vlist_pk, 10_000_000, vec![0u8; 100], &sp_prog_pk);
    plant_account(
        &mut svm,
        &toro_mgr_fee_pk,
        10_000_000,
        build_t22_account_data(&toro_mint_pk, &payer.pubkey(), 0, 0),
        &t22_pk,
    );

    // Plant sink PDA's `toroSOL` ATA (0-custody PDA-owned!) & payer's `toroSOL` ATA
    let sink_toro_ata = Pubkey::new_unique();
    let payer_toro_ata = Pubkey::new_unique();
    plant_account(
        &mut svm,
        &sink_toro_ata,
        10_000_000,
        build_t22_account_data(&toro_mint_pk, &sink_pda, 0, 0),
        &t22_pk,
    );
    plant_account(
        &mut svm,
        &payer_toro_ata,
        10_000_000,
        build_t22_account_data(&toro_mint_pk, &payer.pubkey(), 5_000_000_000, 0),
        &t22_pk,
    );

    // =========================================================================
    // 1. `init_protocol_config`: protocol_fee=1000bp (10%), tip=100bp (1%), launch_fee=0.5 SOL, router=10bp
    // =========================================================================
    let launch_fee_lamports = 500_000_000u64;
    let mut init_data = vec![0u8];
    init_data.extend_from_slice(&1_000u16.to_le_bytes());
    init_data.extend_from_slice(&100u16.to_le_bytes());
    init_data.extend_from_slice(&launch_fee_lamports.to_le_bytes());
    init_data.extend_from_slice(&10u16.to_le_bytes());
    let init_meta = send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &init_data,
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );
    println!("[1] init_protocol_config CU={}", init_meta.compute_units_consumed);

    // =========================================================================
    // 2. Setup a real Token-2022 Transfer-Fee LST (`bullSOL`) on Sanctum SP12tWFx
    // =========================================================================
    let lst_mint = Pubkey::new_unique();
    let lst_sp = Pubkey::new_unique();
    let (lst_wa, lst_wa_bump) =
        Pubkey::find_program_address(&[lst_sp.as_ref(), b"withdraw"], &sp_prog_pk);
    let lst_res = Pubkey::new_unique();
    let lst_vlist = Pubkey::new_unique();
    let lst_mgr_fee = Pubkey::new_unique();
    let (launched_lst_pda, _) =
        Pubkey::find_program_address(&[LAUNCHED_LST_SEED, lst_mint.as_ref()], &program);
    let (managed_pair_pda, _) =
        Pubkey::find_program_address(&[MANAGED_PAIR_SEED, lst_mint.as_ref()], &program);

    let init_lst_lamports = 10_000_000_000u64; // 10 SOL
    let init_lst_supply = 10_000_000_000u64;   // 10 bullSOL (1.000 SOL NAV)

    plant_account(
        &mut svm,
        &lst_mint,
        10_000_000,
        build_t22_transfer_fee_mint_data(
            &lst_wa,
            None, // unfreezable!
            init_lst_supply,
            9,
            Some(&launched_lst_pda), // PDA controls FeeLever SetTransferFee!
            Some(&launched_lst_pda), // PDA controls WithdrawWithheld (zero rug!)
            200,                     // 2.00% transfer fee
            u64::MAX,
            0,
        ),
        &t22_pk,
    );
    plant_account(
        &mut svm,
        &lst_sp,
        10_000_000,
        build_stake_pool_data(
            &payer.pubkey(),
            lst_wa_bump,
            &lst_vlist,
            &lst_res,
            &lst_mint,
            &lst_mgr_fee,
            &t22_pk,
            init_lst_lamports,
            init_lst_supply,
            10,
            (50, 10_000), // 0.50% deposit fee (100% -> creator referrer!)
            100,
            (0, 10_000),  // 0% withdrawal fee
        ),
        &sp_prog_pk,
    );
    plant_account(&mut svm, &lst_res, init_lst_lamports, vec![0u8; 200], &sp_prog_pk);
    plant_account(&mut svm, &lst_vlist, 10_000_000, vec![0u8; 100], &sp_prog_pk);
    plant_account(
        &mut svm,
        &lst_mgr_fee,
        10_000_000,
        build_t22_account_data(&lst_mint, &payer.pubkey(), 0, 0),
        &t22_pk,
    );

    let build_launch_ix = |sp_prog_override: Pubkey,
                           quote_mint: Pubkey,
                           aggro: u8,
                           mode: u8,
                           creator_harvest_bps: u16,
                           burn_share_bps: u16,
                           pay_in_toro: u8,
                           toro_fee_amt: u64| {
        let mut data = vec![1u8]; // #[discrim = 1]
        data.push(aggro);
        data.push(mode);
        data.extend_from_slice(&creator_harvest_bps.to_le_bytes());
        data.extend_from_slice(&burn_share_bps.to_le_bytes());
        data.extend_from_slice(&1_000u64.to_le_bytes()); // min_harvest_threshold
        data.extend_from_slice(&15u32.to_le_bytes());    // min_crank_cooldown_secs
        data.push(pay_in_toro);
        data.extend_from_slice(&toro_fee_amt.to_le_bytes());
        data.extend_from_slice(&1u64.to_le_bytes());     // min_torosol_burned
        data.push(0u8);                                  // allow_transfer_hook = 0 (strict DEX-safe)
        Instruction::new_with_bytes(
            program,
            &data,
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(launched_lst_pda, false),
                AccountMeta::new_readonly(sp_prog_override, false),
                AccountMeta::new_readonly(lst_sp, false),
                AccountMeta::new_readonly(lst_wa, false),
                AccountMeta::new_readonly(lst_mint, false),
                AccountMeta::new_readonly(quote_mint, false),
                AccountMeta::new(sink_pda, false),
                AccountMeta::new(
                    if pay_in_toro == 0 { sink_toro_ata } else { payer_toro_ata },
                    false,
                ),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new(toro_sp_pk, false),
                AccountMeta::new_readonly(toro_wa_pk, false),
                AccountMeta::new(toro_res_pk, false),
                AccountMeta::new(toro_mgr_fee_pk, false),
                AccountMeta::new(sink_toro_ata, false),
                AccountMeta::new(toro_mint_pk, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        )
    };

    // Adversarial checks:
    // (a) Non-toroSOL quote mint -> MUST REJECT (`MustPairWithToroSol`)
    let fake_quote = Pubkey::new_unique();
    let err_quote = send_ix_err(
        &mut svm,
        build_launch_ix(sp_prog_pk, fake_quote, 2, 2, 500, 6_000, 0, 0),
        &payer,
    );
    assert!(err_quote.contains("Custom("), "expected MustPairWithToroSol, got {err_quote}");

    // (b) Spoofed StakePool program ID -> MUST REJECT (`InvalidStakePoolProgram`)
    let fake_sp_prog = Pubkey::new_unique();
    let err_sp = send_ix_err(
        &mut svm,
        build_launch_ix(fake_sp_prog, toro_mint_pk, 2, 2, 500, 6_000, 0, 0),
        &payer,
    );
    assert!(err_sp.contains("Custom("), "expected InvalidStakePoolProgram, got {err_sp}");

    // (c) creator_harvest_bps > 2000 (anti-rug cap!) -> MUST REJECT (`InvalidBps`)
    let err_creator_bps = send_ix_err(
        &mut svm,
        build_launch_ix(sp_prog_pk, toro_mint_pk, 2, 2, 2_001, 6_000, 0, 0),
        &payer,
    );
    assert!(err_creator_bps.contains("Custom(6000)"), "expected InvalidBps, got {err_creator_bps}");

    // (d) Valid launch! Pays 0.5 SOL -> DepositSol(toroSOL) -> permanently burns 0.25 toroSOL!
    let toro_sp_before = read_sp(&svm, &toro_sp_pk);
    let toro_mint_supply_before = read_mint_supply(&svm, &toro_mint_pk);
    let launch_meta = send_ix(
        &mut svm,
        build_launch_ix(
            sp_prog_pk,
            toro_mint_pk,
            AggroPreset::MostAggro as u8,
            FeeLeverMode::Hybrid as u8,
            500,   // 5% creator harvest share (capped <= 20%)
            6_000, // 60/40 burn-vs-add-liq!
            0,     // pay in SOL -> atomic burnt-toroSOL sink!
            0,
        ),
        &payer,
    );
    println!("[2] register_or_launch_lst (SOL->burnt-toroSOL) CU={}", launch_meta.compute_units_consumed);

    // Verify launch fee burned toroSOL & raised toroSOL backing floor!
    let toro_sp_after_launch = read_sp(&svm, &toro_sp_pk);
    let toro_mint_supply_after_launch = read_mint_supply(&svm, &toro_mint_pk);
    assert_eq!(
        toro_sp_after_launch.total_lamports,
        toro_sp_before.total_lamports + launch_fee_lamports
    );
    // Newly minted toroSOL (0.25 toroSOL) was immediately burned -> mint supply unchanged while SOL rose!
    assert_eq!(toro_mint_supply_after_launch, toro_mint_supply_before);
    let cfg_acc = svm.get_account(&addr(&config_pda)).unwrap();
    let cfg: &ProtocolConfig = bytemuck::from_bytes(&cfg_acc.data[8..]);
    assert_eq!(cfg.total_launches, 1);
    assert_eq!(cfg.total_torosol_burned, 250_000_000); // 0.5 SOL / 2.0 NAV = 0.25 toroSOL burned!
    assert_eq!(cfg.total_sol_burned_to_sink, launch_fee_lamports);
    assert_eq!(read_t22_bal(&svm, &sink_toro_ata), 0); // sink ATA left 0-balance!

    // =========================================================================
    // 3. Real Token-2022 Transfer (withholds 2% fee!) -> `crank_harvest_and_burn` (60/40 + burnt-toroSOL!)
    // =========================================================================
    let lst_fee_ata = Pubkey::new_unique();
    let managed_pair_lst_ata = Pubkey::new_unique();
    let cranker_lst_ata = Pubkey::new_unique();
    let creator_lst_ata = Pubkey::new_unique();
    let trader_a_ata = Pubkey::new_unique();
    let trader_b_ata = Pubkey::new_unique();

    plant_account(
        &mut svm,
        &lst_fee_ata,
        10_000_000,
        build_t22_account_data(&lst_mint, &launched_lst_pda, 0, 0),
        &t22_pk,
    );
    plant_account(
        &mut svm,
        &managed_pair_lst_ata,
        10_000_000,
        build_t22_account_data(&lst_mint, &managed_pair_pda, 0, 0),
        &t22_pk,
    );
    plant_account(
        &mut svm,
        &cranker_lst_ata,
        10_000_000,
        build_t22_account_data(&lst_mint, &cranker.pubkey(), 0, 0),
        &t22_pk,
    );
    plant_account(
        &mut svm,
        &creator_lst_ata,
        10_000_000,
        build_t22_account_data(&lst_mint, &payer.pubkey(), 0, 0),
        &t22_pk,
    );
    plant_account(
        &mut svm,
        &trader_a_ata,
        10_000_000,
        build_t22_account_data(&lst_mint, &trader_a.pubkey(), 5_000_000_000, 0),
        &t22_pk,
    );
    plant_account(
        &mut svm,
        &trader_b_ata,
        10_000_000,
        build_t22_account_data(&lst_mint, &trader_b.pubkey(), 0, 0),
        &t22_pk,
    );

    // Execute REAL Token-2022 TransferChecked of 2.0 bullSOL (200 bps = 0.04 bullSOL = 40_000_000 withheld on trader_b_ata!)
    let mut xfer_data = vec![12u8]; // TransferChecked
    xfer_data.extend_from_slice(&2_000_000_000u64.to_le_bytes());
    xfer_data.push(9u8);
    send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            t22_pk,
            &xfer_data,
            vec![
                AccountMeta::new(trader_a_ata, false),
                AccountMeta::new_readonly(lst_mint, false),
                AccountMeta::new(trader_b_ata, false),
                AccountMeta::new_readonly(trader_a.pubkey(), true),
            ],
        ),
        &trader_a,
    );
    assert_eq!(read_t22_bal(&svm, &trader_b_ata), 1_960_000_000); // 40_000_000 withheld!

    // Adversarial duplicate-account attack (`cranker_lst_ata == lst_fee_ata`) -> REJECTED!
    let mut crank_data = vec![2u8]; // #[discrim = 2]
    crank_data.extend_from_slice(&1u64.to_le_bytes()); // min_torosol_burned = 1
    let build_crank_ix = |cranker_ata_override: Pubkey| {
        Instruction::new_with_bytes(
            program,
            &crank_data,
            vec![
                AccountMeta::new_readonly(cranker.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(launched_lst_pda, false),
                AccountMeta::new(lst_mint, false),
                AccountMeta::new(lst_fee_ata, false),
                AccountMeta::new(managed_pair_lst_ata, false),
                AccountMeta::new(cranker_ata_override, false),
                AccountMeta::new(creator_lst_ata, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new(lst_sp, false),
                AccountMeta::new_readonly(lst_wa, false),
                AccountMeta::new(lst_res, false),
                AccountMeta::new(lst_vlist, false),
                AccountMeta::new(lst_mgr_fee, false),
                AccountMeta::new(sink_pda, false),
                AccountMeta::new(sink_toro_ata, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new(toro_sp_pk, false),
                AccountMeta::new_readonly(toro_wa_pk, false),
                AccountMeta::new(toro_res_pk, false),
                AccountMeta::new(toro_mgr_fee_pk, false),
                AccountMeta::new(toro_mint_pk, false),
                AccountMeta::new_readonly(pk(&SYSVAR_CLOCK_ID), false),
                AccountMeta::new_readonly(pk(&SYSVAR_STAKE_HISTORY_ID), false),
                AccountMeta::new_readonly(pk(&STAKE_PROGRAM_ID), false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
                // Remaining account: trader_b_ata carrying 40_000_000 withheld fees!
                AccountMeta::new(trader_b_ata, false),
            ],
        )
    };
    let dup_err = send_ix_err(&mut svm, build_crank_ix(lst_fee_ata), &cranker);
    assert!(dup_err.contains("Custom("), "expected DuplicateAccount, got {dup_err}");

    // Valid permissionless `crank_harvest_and_burn`!
    let lst_sp_before = read_sp(&svm, &lst_sp);
    let nav_lst_before =
        (u128::from(lst_sp_before.total_lamports) * Q64) / u128::from(lst_sp_before.pool_token_supply);
    let toro_sol_before = read_sp(&svm, &toro_sp_pk).total_lamports;

    let crank_meta = send_ix(&mut svm, build_crank_ix(cranker_lst_ata), &cranker);
    println!("[3] crank_harvest_and_burn (T22 harvest + 60/40 + WithdrawSol + DepositSol + Burn toroSOL) CU={}", crank_meta.compute_units_consumed);

    // Check exact waterfall & monotonic floor appreciation on BOTH launched LST AND toroSOL!
    let lst_sp_after = read_sp(&svm, &lst_sp);
    let nav_lst_after =
        (u128::from(lst_sp_after.total_lamports) * Q64) / u128::from(lst_sp_after.pool_token_supply);
    assert!(
        nav_lst_after > nav_lst_before,
        "launched LST NAV floor MUST strictly rise after 60% burn! before={nav_lst_before} after={nav_lst_after}"
    );
    let toro_sol_after = read_sp(&svm, &toro_sp_pk).total_lamports;
    assert!(
        toro_sol_after > toro_sol_before,
        "toroSOL StakePool SOL backing MUST strictly rise from protocol fee burn!"
    );

    // Check 0-custody PDA add-liq vault, cranker tip, creator harvest share, and cumulative counters!
    assert!(read_t22_bal(&svm, &managed_pair_lst_ata) > 0, "40% ADD LIQ routed to 0-custody ManagedPair PDA!");
    assert!(read_t22_bal(&svm, &cranker_lst_ata) > 0, "crank tip paid from fee surplus!");
    assert!(read_t22_bal(&svm, &creator_lst_ata) > 0, "capped creator harvest share paid!");
    assert_eq!(read_t22_bal(&svm, &lst_fee_ata), 0, "zero dust left stranded in lst_fee_ata!");

    let lst_acc = svm.get_account(&addr(&launched_lst_pda)).unwrap();
    let lst_state: &LaunchedLst = bytemuck::from_bytes(&lst_acc.data[8..]);
    assert_eq!(lst_state.total_harvested, 40_000_000);
    assert_eq!(lst_state.total_burned, 20_160_000);   // 60% of 33,600,000 remainder!
    assert_eq!(lst_state.total_liq_routed, 13_440_000); // 40% of 33,600,000 remainder!
    assert!(lst_state.total_torosol_burned > 250_000_000);

    // =========================================================================
    // 4. Reusable `burn_to_torosol_sink` (disc 3) & direct `burn_torosol_sink` (disc 4)
    // =========================================================================
    let mut b_sol_data = vec![3u8];
    b_sol_data.extend_from_slice(&1_000_000_000u64.to_le_bytes()); // 1 SOL -> burnt-toroSOL!
    b_sol_data.extend_from_slice(&1u64.to_le_bytes());
    let sink_meta = send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &b_sol_data,
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(sink_pda, false),
                AccountMeta::new(sink_toro_ata, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new(toro_sp_pk, false),
                AccountMeta::new_readonly(toro_wa_pk, false),
                AccountMeta::new(toro_res_pk, false),
                AccountMeta::new(toro_mgr_fee_pk, false),
                AccountMeta::new(sink_toro_ata, false),
                AccountMeta::new(toro_mint_pk, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );
    println!("[4a] burn_to_torosol_sink (1 SOL) CU={}", sink_meta.compute_units_consumed);

    let toro_supply_pre_direct = read_mint_supply(&svm, &toro_mint_pk);
    let mut b_direct_data = vec![4u8];
    b_direct_data.extend_from_slice(&100_000_000u64.to_le_bytes()); // burn 0.1 toroSOL directly!
    let direct_meta = send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &b_direct_data,
            vec![
                AccountMeta::new_readonly(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(payer_toro_ata, false),
                AccountMeta::new(toro_mint_pk, false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );
    println!("[4b] burn_torosol_sink (0.1 toroSOL direct) CU={}", direct_meta.compute_units_consumed);
    assert_eq!(
        read_mint_supply(&svm, &toro_mint_pk),
        toro_supply_pre_direct - 100_000_000
    );

    // =========================================================================
    // 5. `FeeLever`: Verified On-Chain Whirlpool TWAP + Same-Slot No-Op + Creator Set + Renounce (#765 #3)
    // =========================================================================
    let orca_pk = pk(&ORCA_WHIRLPOOL_PROGRAM_ID);
    let lst_whirlpool = Pubkey::new_unique();
    // Plant verified `lst_mint / TOROSOL_MINT` Whirlpool at 4x floor price (`sqrt_price = 2 * 2^64`)!
    plant_account(
        &mut svm,
        &lst_whirlpool,
        10_000_000,
        build_whirlpool_data(&lst_mint, &toro_mint_pk, 1_000_000_000, Q64 * 2),
        &orca_pk,
    );
    // Spoofed wrong-pair Whirlpool MUST be rejected!
    let spoof_whirlpool = Pubkey::new_unique();
    plant_account(
        &mut svm,
        &spoof_whirlpool,
        10_000_000,
        build_whirlpool_data(&Pubkey::new_unique(), &toro_mint_pk, 1_000_000_000, Q64 * 2),
        &orca_pk,
    );

    // v2.3 (#1144/#1153): Seed pinned ManagedPair PDA for `lst_mint` -> `lst_whirlpool`!
    let (lst_mp_pda, _) =
        Pubkey::find_program_address(&[b"managed-pair", lst_mint.as_ref()], &program);
    {
        let mut mp_bytes = vec![0u8; 8 + core::mem::size_of::<toro_protocol::liq_manager::ManagedPair>()];
        mp_bytes[..8].copy_from_slice(<toro_protocol::liq_manager::ManagedPair as anchor_lang::Discriminator>::DISCRIMINATOR);
        let am_off = 8 + core::mem::offset_of!(toro_protocol::liq_manager::ManagedPair, asset_mint);
        let wp_off = 8 + core::mem::offset_of!(toro_protocol::liq_manager::ManagedPair, whirlpool);
        mp_bytes[am_off..am_off + 32].copy_from_slice(lst_mint.as_ref());
        mp_bytes[wp_off..wp_off + 32].copy_from_slice(lst_whirlpool.as_ref());
        plant_account(&mut svm, &lst_mp_pda, 20_000_000, mp_bytes, &program);
    }

    let build_lever_crank_ix = |opt_pool: Option<Pubkey>, include_mp: bool| {
        let mut accs = vec![
            AccountMeta::new_readonly(cranker.pubkey(), true),
            AccountMeta::new(launched_lst_pda, false),
            AccountMeta::new(lst_mint, false),
            AccountMeta::new_readonly(lst_sp, false),
            AccountMeta::new_readonly(toro_sp_pk, false),
            AccountMeta::new_readonly(t22_pk, false),
            AccountMeta::new_readonly(event_authority, false),
            AccountMeta::new_readonly(program, false),
        ];
        if let Some(p) = opt_pool {
            accs.push(AccountMeta::new_readonly(p, false));
            if include_mp {
                accs.push(AccountMeta::new_readonly(lst_mp_pda, false));
            }
        }
        Instruction::new_with_bytes(program, &[5u8], accs)
    };

    // Unpinned Whirlpool WITHOUT ManagedPair PDA -> REJECTED (`InvalidPool`, v2.3 #1144)!
    let _ = send_ix_err(&mut svm, build_lever_crank_ix(Some(lst_whirlpool), false), &cranker);
    // Spoofed Whirlpool in remaining_accounts[0] even WITH ManagedPair -> REJECTED (`InvalidPool`)!
    let _ = send_ix_err(&mut svm, build_lever_crank_ix(Some(spoof_whirlpool), true), &cranker);

    // Same-slot attempt -> strict no-op, fee stays 200 bps!
    send_ix(&mut svm, build_lever_crank_ix(Some(lst_whirlpool), true), &cranker);
    {
        let acc = svm.get_account(&addr(&launched_lst_pda)).unwrap();
        let st: &LaunchedLst = bytemuck::from_bytes(&acc.data[8..]);
        assert_eq!(st.transfer_fee_bps, 200, "same-slot crank must NOT shift fee!");
    }

    // Advance time >= 15s against pinned Whirlpool divergence:
    // Obs 1 (epoch 10): lag-integrated prev vol = 0 -> calm target steps 200 -> 150 (schedules newer_epoch = 12).
    svm.set_sysvar(&Clock {
        slot: 1_100,
        epoch_start_timestamp: 1_700_000_000,
        epoch: 10,
        leader_schedule_epoch: 11,
        unix_timestamp: 1_700_000_030,
    });
    send_ix(&mut svm, build_lever_crank_ix(Some(lst_whirlpool), true), &cranker);
    // Obs 2 still in epoch 10 (< newer_epoch = 12): v2.3 S-LST3 Zeno lockout MUST keep fee at 150 (no overwrite)!
    svm.set_sysvar(&Clock {
        slot: 1_200,
        epoch_start_timestamp: 1_700_000_000,
        epoch: 10,
        leader_schedule_epoch: 11,
        unix_timestamp: 1_700_000_060,
    });
    send_ix(&mut svm, build_lever_crank_ix(Some(lst_whirlpool), true), &cranker);
    {
        let acc = svm.get_account(&addr(&launched_lst_pda)).unwrap();
        let st: &LaunchedLst = bytemuck::from_bytes(&acc.data[8..]);
        assert_eq!(st.transfer_fee_bps, 150, "v2.3 S-LST3: Zeno lockout must hold fee while epoch < newer_epoch!");
    }
    // Obs 3 at epoch 12 (>= newer_epoch = 12): scheduled fee activated -> AutoTwap surges cleanly up within [150..500]!
    svm.set_sysvar(&Clock {
        slot: 1_300,
        epoch_start_timestamp: 1_700_000_000,
        epoch: 12,
        leader_schedule_epoch: 13,
        unix_timestamp: 1_700_000_090,
    });
    let lever_meta = send_ix(&mut svm, build_lever_crank_ix(Some(lst_whirlpool), true), &cranker);
    println!("[5] crank_lst_fee_lever (verified Whirlpool AutoTwap + T22 SetTransferFee) CU={}", lever_meta.compute_units_consumed);
    {
        let acc = svm.get_account(&addr(&launched_lst_pda)).unwrap();
        let st: &LaunchedLst = bytemuck::from_bytes(&acc.data[8..]);
        assert!(
            st.transfer_fee_bps > 200 && st.transfer_fee_bps <= 500,
            "AutoTwap must step up cleanly within MostAggro [150..500], got {}",
            st.transfer_fee_bps
        );
    }

    // Creator sets fee within bounds (325 bps) -> OK; out of bounds (999 bps) -> REJECTED!
    let mut set_ok = vec![6u8];
    set_ok.extend_from_slice(&325u16.to_le_bytes());
    send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &set_ok,
            vec![
                AccountMeta::new_readonly(payer.pubkey(), true),
                AccountMeta::new(launched_lst_pda, false),
                AccountMeta::new(lst_mint, false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );
    let mut set_bad = vec![6u8];
    set_bad.extend_from_slice(&999u16.to_le_bytes());
    let _ = send_ix_err(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &set_bad,
            vec![
                AccountMeta::new_readonly(payer.pubkey(), true),
                AccountMeta::new(launched_lst_pda, false),
                AccountMeta::new(lst_mint, false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );

    // Irreversible renounce (`zero_creator_harvest = 1`) -> creator override PERMANENTLY locked!
    send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &[7u8, 1u8],
            vec![
                AccountMeta::new_readonly(payer.pubkey(), true),
                AccountMeta::new(launched_lst_pda, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );
    let post_renounce_err = send_ix_err(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &set_ok,
            vec![
                AccountMeta::new_readonly(payer.pubkey(), true),
                AccountMeta::new(launched_lst_pda, false),
                AccountMeta::new(lst_mint, false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );
    assert!(post_renounce_err.contains("Custom("));
    {
        let acc = svm.get_account(&addr(&launched_lst_pda)).unwrap();
        let st: &LaunchedLst = bytemuck::from_bytes(&acc.data[8..]);
        assert_eq!(st.creator, Address::default());
        assert_eq!(st.creator_harvest_bps, 0);
    }

    // =========================================================================
    // 6. `deposit_sol_with_referral` (disc 9) + PR #1508 `SlotReferenceFee` (disc 8)
    // =========================================================================
    let (actor_ref_pda, _) = Pubkey::find_program_address(
        &[ACTOR_REF_SEED, lst_mint.as_ref(), trader_a.pubkey().as_ref()],
        &program,
    );
    let mut init_ref_data = vec![8u8];
    init_ref_data.extend_from_slice(lst_mint.as_ref());
    send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &init_ref_data,
            vec![
                AccountMeta::new(trader_a.pubkey(), true),
                AccountMeta::new_readonly(trader_a.pubkey(), false),
                AccountMeta::new(actor_ref_pda, false),
                AccountMeta::new_readonly(sys_pk(), false),
            ],
        ),
        &trader_a,
    );

    let build_dep_ix = |amt: u64| {
        let mut d = vec![9u8];
        d.extend_from_slice(&amt.to_le_bytes());
        d.extend_from_slice(&1u64.to_le_bytes()); // min_lst_out
        Instruction::new_with_bytes(
            program,
            &d,
            vec![
                AccountMeta::new(trader_a.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(launched_lst_pda, false),
                AccountMeta::new(actor_ref_pda, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new(lst_sp, false),
                AccountMeta::new_readonly(lst_wa, false),
                AccountMeta::new(lst_res, false),
                AccountMeta::new(lst_mgr_fee, false),
                AccountMeta::new(creator_lst_ata, false), // creator referral ATA!
                AccountMeta::new(trader_a_ata, false),
                AccountMeta::new(lst_mint, false),
                AccountMeta::new(sink_pda, false),
                AccountMeta::new(sink_toro_ata, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new(toro_sp_pk, false),
                AccountMeta::new_readonly(toro_wa_pk, false),
                AccountMeta::new(toro_res_pk, false),
                AccountMeta::new(toro_mgr_fee_pk, false),
                AccountMeta::new(toro_mint_pk, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        )
    };

    let creator_ref_before = read_t22_bal(&svm, &creator_lst_ata);
    let toro_burned_before_spam = {
        let a = svm.get_account(&addr(&config_pda)).unwrap();
        bytemuck::from_bytes::<ProtocolConfig>(&a.data[8..]).total_torosol_burned
    };

    // 1st & 2nd deposits in same slot -> 0 bps PR #1508 fast fee (casual human pays 0!), creator gets native referral!
    send_ix(&mut svm, build_dep_ix(100_000_000), &trader_a);
    send_ix(&mut svm, build_dep_ix(100_000_000), &trader_a);
    let creator_ref_after = read_t22_bal(&svm, &creator_lst_ata);
    assert!(
        creator_ref_after > creator_ref_before,
        "native StakePool sol_referral_fee MUST credit creator referrer ATA!"
    );
    let toro_burned_after_2 = {
        let a = svm.get_account(&addr(&config_pda)).unwrap();
        bytemuck::from_bytes::<ProtocolConfig>(&a.data[8..]).total_torosol_burned
    };
    assert_eq!(
        toro_burned_after_2, toro_burned_before_spam,
        "1st & 2nd same-slot deposits MUST pay 0 PR #1508 fast fee!"
    );

    // 3rd deposit in the SAME slot -> triggers PR #1508 quadratic ratchet (`15 * 3^2 = 135 bps`) -> BURNED to burnt-toroSOL sink!!
    let dep3_meta = send_ix(&mut svm, build_dep_ix(100_000_000), &trader_a);
    println!("[6] deposit_sol_with_referral (3rd same-slot PR #1508 -> burnt-toroSOL!) CU={}", dep3_meta.compute_units_consumed);
    let toro_burned_after_3 = {
        let a = svm.get_account(&addr(&config_pda)).unwrap();
        bytemuck::from_bytes::<ProtocolConfig>(&a.data[8..]).total_torosol_burned
    };
    assert!(
        toro_burned_after_3 > toro_burned_after_2,
        "3rd same-slot action MUST trigger PR #1508 quadratic fee and burn toroSOL!"
    );
    let ref_acc = svm.get_account(&addr(&actor_ref_pda)).unwrap();
    let ref_st: &ActorRefCounter = bytemuck::from_bytes(&ref_acc.data[8..]);
    assert_eq!(ref_st.state.slot_count, 3);
    assert!(ref_st.state.withheld_amount > 0);

    println!(
        "LAUNCHPAD_SBF_FULL_PASS total_torosol_burned={} total_sol_to_sink={}",
        toro_burned_after_3,
        bytemuck::from_bytes::<ProtocolConfig>(&svm.get_account(&addr(&config_pda)).unwrap().data[8..])
            .total_sol_burned_to_sink
    );

    // =========================================================================
    // 7. Direct `toroSOL` Launch Fee Burn (`pay_in_torosol=1`), `AggroPreset::Chill`,
    //    `crank_epoch_stake_pool` (disc 50), & Protocol FeeLever + Renounce (disc 51..=53)
    // =========================================================================
    let lst2_mint = Pubkey::new_unique();
    let lst2_sp = Pubkey::new_unique();
    let (lst2_wa, lst2_wa_bump) =
        Pubkey::find_program_address(&[lst2_sp.as_ref(), b"withdraw"], &sp_prog_pk);
    let lst2_res = Pubkey::new_unique();
    let lst2_vlist = Pubkey::new_unique();
    let lst2_mgr_fee = Pubkey::new_unique();
    let (launched_lst2_pda, _) =
        Pubkey::find_program_address(&[LAUNCHED_LST_SEED, lst2_mint.as_ref()], &program);

    plant_account(
        &mut svm,
        &lst2_mint,
        10_000_000,
        build_t22_transfer_fee_mint_data(
            &lst2_wa,
            None,
            10_000_000_000,
            9,
            Some(&launched_lst2_pda),
            Some(&launched_lst2_pda),
            50, // Chill preset init=50 bp
            u64::MAX,
            0,
        ),
        &t22_pk,
    );
    plant_account(
        &mut svm,
        &lst2_sp,
        10_000_000,
        build_stake_pool_data(
            &payer.pubkey(),
            lst2_wa_bump,
            &lst2_vlist,
            &lst2_res,
            &lst2_mint,
            &lst2_mgr_fee,
            &t22_pk,
            10_000_000_000,
            10_000_000_000,
            10,
            (0, 10_000),
            100,
            (0, 10_000),
        ),
        &sp_prog_pk,
    );
    plant_account(&mut svm, &lst2_res, 10_000_000_000, vec![0u8; 200], &sp_prog_pk);
    plant_account(&mut svm, &lst2_vlist, 10_000_000, vec![0u8; 100], &sp_prog_pk);
    plant_account(
        &mut svm,
        &lst2_mgr_fee,
        10_000_000,
        build_t22_account_data(&lst2_mint, &payer.pubkey(), 0, 0),
        &t22_pk,
    );

    let toro_supply_before_lst2 = read_mint_supply(&svm, &toro_mint_pk);
    let mut launch2_data = vec![1u8];
    launch2_data.push(AggroPreset::Chill as u8);
    launch2_data.push(FeeLeverMode::AutoTwap as u8);
    launch2_data.extend_from_slice(&0u16.to_le_bytes());
    launch2_data.extend_from_slice(&6_000u16.to_le_bytes());
    launch2_data.extend_from_slice(&1_000u64.to_le_bytes());
    launch2_data.extend_from_slice(&15u32.to_le_bytes());
    launch2_data.push(1u8); // pay_in_torosol = 1 (direct toroSOL burn!)
    launch2_data.extend_from_slice(&300_000_000u64.to_le_bytes()); // >= required toroSOL for 0.5 SOL fee
    launch2_data.extend_from_slice(&300_000_000u64.to_le_bytes());
    launch2_data.push(0u8);
    send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &launch2_data,
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(launched_lst2_pda, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new_readonly(lst2_sp, false),
                AccountMeta::new_readonly(lst2_wa, false),
                AccountMeta::new_readonly(lst2_mint, false),
                AccountMeta::new_readonly(toro_mint_pk, false),
                AccountMeta::new(sink_pda, false),
                AccountMeta::new(payer_toro_ata, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new(toro_sp_pk, false),
                AccountMeta::new_readonly(toro_wa_pk, false),
                AccountMeta::new(toro_res_pk, false),
                AccountMeta::new(toro_mgr_fee_pk, false),
                AccountMeta::new(sink_toro_ata, false),
                AccountMeta::new(toro_mint_pk, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );
    assert_eq!(
        read_mint_supply(&svm, &toro_mint_pk),
        toro_supply_before_lst2 - 300_000_000,
        "direct toroSOL launch fee MUST shrink toroSOL mint supply!"
    );

    // Advance epoch 10 -> 11 and test once-per-epoch `crank_epoch_stake_pool` (disc 50)
    svm.set_sysvar(&Clock {
        slot: 2_000,
        epoch_start_timestamp: 1_700_001_000,
        epoch: 11,
        leader_schedule_epoch: 12,
        unix_timestamp: 1_700_001_000,
    });
    let epoch_ix = Instruction::new_with_bytes(
        program,
        &[50u8],
        vec![
            AccountMeta::new_readonly(cranker.pubkey(), true),
            AccountMeta::new_readonly(config_pda, false),
            AccountMeta::new(launched_lst_pda, false),
            AccountMeta::new_readonly(sp_prog_pk, false),
            AccountMeta::new(lst_sp, false),
            AccountMeta::new_readonly(lst_wa, false),
            AccountMeta::new(lst_vlist, false),
            AccountMeta::new_readonly(lst_res, false),
            AccountMeta::new(lst_mgr_fee, false),
            AccountMeta::new(lst_mint, false),
            AccountMeta::new(lst_fee_ata, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new_readonly(t22_pk, false),
        ],
    );
    let ep_meta = send_ix(&mut svm, epoch_ix.clone(), &cranker);
    println!("[7] crank_epoch_stake_pool (ep 10->11) CU={}", ep_meta.compute_units_consumed);
    // Double crank in same epoch with zero supply drift -> REJECTED (`EpochAlreadyUpdated`)!
    let _ = send_ix_err(&mut svm, epoch_ix, &cranker);

    // Protocol-level FeeLever crank (disc 51 — zero untrusted args!), bounded set (disc 52), and irreversible renounce (disc 53)
    send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &[51u8],
            vec![
                AccountMeta::new_readonly(cranker.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new_readonly(toro_sp_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &cranker,
    );

    // =========================================================================
    // 8. Adversarial Audit Regressions (#765 #1, #2, #4, #6):
    //    - #1 Spoofed `torosol_stake_pool` on `pay_in_torosol=1` launch -> REJECTED!
    //    - #2 EOA `transfer_fee_config_authority` honeypot -> REJECTED!
    //    - #6 CooldownActive on back-to-back crank_harvest_and_burn -> REJECTED!
    // =========================================================================
    let lst3_mint = Pubkey::new_unique();
    let lst3_sp = Pubkey::new_unique();
    let (lst3_wa, lst3_wa_bump) =
        Pubkey::find_program_address(&[lst3_sp.as_ref(), b"withdraw"], &sp_prog_pk);
    let lst3_res = Pubkey::new_unique();
    let lst3_vlist = Pubkey::new_unique();
    let lst3_mgr_fee = Pubkey::new_unique();
    let (launched_lst3_pda, _) =
        Pubkey::find_program_address(&[LAUNCHED_LST_SEED, lst3_mint.as_ref()], &program);

    // #2: Mint with creator EOA as `transfer_fee_config_authority` (honeypot attempt!)
    plant_account(
        &mut svm,
        &lst3_mint,
        10_000_000,
        build_t22_transfer_fee_mint_data(
            &lst3_wa,
            None,
            10_000_000_000,
            9,
            Some(&payer.pubkey()), // EOA honeypot!
            Some(&launched_lst3_pda),
            50,
            u64::MAX,
            0,
        ),
        &t22_pk,
    );
    plant_account(
        &mut svm,
        &lst3_sp,
        10_000_000,
        build_stake_pool_data(
            &payer.pubkey(),
            lst3_wa_bump,
            &lst3_vlist,
            &lst3_res,
            &lst3_mint,
            &lst3_mgr_fee,
            &t22_pk,
            10_000_000_000,
            10_000_000_000,
            11,
            (0, 10_000),
            100,
            (0, 10_000),
        ),
        &sp_prog_pk,
    );
    let _ = send_ix_err(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &launch2_data,
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(launched_lst3_pda, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new_readonly(lst3_sp, false),
                AccountMeta::new_readonly(lst3_wa, false),
                AccountMeta::new_readonly(lst3_mint, false),
                AccountMeta::new_readonly(toro_mint_pk, false),
                AccountMeta::new(sink_pda, false),
                AccountMeta::new(payer_toro_ata, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new(toro_sp_pk, false),
                AccountMeta::new_readonly(toro_wa_pk, false),
                AccountMeta::new(toro_res_pk, false),
                AccountMeta::new(toro_mgr_fee_pk, false),
                AccountMeta::new(sink_toro_ata, false),
                AccountMeta::new(toro_mint_pk, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );

    // #1: Now fix `lst3_mint` to have `None` fee config authority, and pass SPOOFED `torosol_stake_pool = lst3_sp` on `pay_in_torosol=1` -> REJECTED!
    plant_account(
        &mut svm,
        &lst3_mint,
        10_000_000,
        build_t22_transfer_fee_mint_data(
            &lst3_wa,
            None,
            10_000_000_000,
            9,
            None, // immutable!
            Some(&launched_lst3_pda),
            50,
            u64::MAX,
            0,
        ),
        &t22_pk,
    );
    let _ = send_ix_err(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &launch2_data,
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(launched_lst3_pda, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new_readonly(lst3_sp, false),
                AccountMeta::new_readonly(lst3_wa, false),
                AccountMeta::new_readonly(lst3_mint, false),
                AccountMeta::new_readonly(toro_mint_pk, false),
                AccountMeta::new(sink_pda, false),
                AccountMeta::new(payer_toro_ata, false),
                AccountMeta::new_readonly(sp_prog_pk, false),
                AccountMeta::new(lst3_sp, false), // SPOOFED torosol_stake_pool!
                AccountMeta::new_readonly(toro_wa_pk, false),
                AccountMeta::new(toro_res_pk, false),
                AccountMeta::new(toro_mgr_fee_pk, false),
                AccountMeta::new(sink_toro_ata, false),
                AccountMeta::new(toro_mint_pk, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(t22_pk, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );

    // #6: Back-to-back crank_harvest_and_burn within `min_crank_cooldown_secs` (15s) -> REJECTED (`CooldownActive`)!
    svm.set_sysvar(&Clock {
        slot: 2_001,
        epoch_start_timestamp: 1_700_000_000,
        epoch: 10,
        leader_schedule_epoch: 11,
        unix_timestamp: 1_700_000_005, // only 5s after last_harvest_ts (1_700_000_000) < 15s!
    });
    let cd_err = send_ix_err(&mut svm, build_crank_ix(cranker_lst_ata), &cranker);
    assert!(cd_err.contains("Custom("), "expected CooldownActive, got {cd_err}");

    // =========================================================================
    // 9. Wave A (`#924`) P2-2 & P2-5 Regressions:
    //    - P2-5: `register_or_launch_lst` rejects `burn_share_bps > 9_000` (cannot disable Auto-LP!)
    //    - P2-2: `crank_harvest_and_burn` with optional trailing `ManagedPair` PDA atomically
    //      credits `ManagedPair.pending_add_liq_asset` (net of T22 transfer fee!) and flips
    //      `LaunchedLst.has_managed_pair = 1` (while rejecting read-only `ManagedPair`!).
    // =========================================================================
    {
        let mut bad_burn_share = launch2_data.clone();
        bad_burn_share[5..7].copy_from_slice(&9_001u16.to_le_bytes()); // > 9_000 -> InvalidBps (6000)!
        let bs_err = send_ix_err(
            &mut svm,
            Instruction::new_with_bytes(
                program,
                &bad_burn_share,
                vec![
                    AccountMeta::new(payer.pubkey(), true),
                    AccountMeta::new(config_pda, false),
                    AccountMeta::new(launched_lst3_pda, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new_readonly(lst3_sp, false),
                    AccountMeta::new_readonly(lst3_wa, false),
                    AccountMeta::new_readonly(lst3_mint, false),
                    AccountMeta::new_readonly(toro_mint_pk, false),
                    AccountMeta::new(sink_pda, false),
                    AccountMeta::new(payer_toro_ata, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(toro_sp_pk, false),
                    AccountMeta::new_readonly(toro_wa_pk, false),
                    AccountMeta::new(toro_res_pk, false),
                    AccountMeta::new(toro_mgr_fee_pk, false),
                    AccountMeta::new(sink_toro_ata, false),
                    AccountMeta::new(toro_mint_pk, false),
                    AccountMeta::new_readonly(sys_pk(), false),
                    AccountMeta::new_readonly(t22_pk, false),
                    AccountMeta::new_readonly(event_authority, false),
                    AccountMeta::new_readonly(program, false),
                ],
            ),
            &payer,
        );
        assert!(bs_err.contains("Custom(6000)"), "expected InvalidBps (6000), got {bs_err}");
    }

    // Plant initialized ManagedPair PDA for `lst_mint` with initial `pending_add_liq_asset = 123`
    {
        use anchor_lang::Discriminator;
        use bytemuck::Zeroable;
        let mut mp = toro_protocol::liq_manager::ManagedPair::zeroed();
        mp.asset_mint = addr(&lst_mint);
        mp.torosol_mint = addr(&toro_mint_pk);
        mp.pair_asset_ata = addr(&managed_pair_lst_ata);
        mp.pending_add_liq_asset = 123;
        let mut mp_bytes = Vec::with_capacity(8 + core::mem::size_of::<toro_protocol::liq_manager::ManagedPair>());
        mp_bytes.extend_from_slice(toro_protocol::liq_manager::ManagedPair::DISCRIMINATOR);
        mp_bytes.extend_from_slice(bytemuck::bytes_of(&mp));
        plant_account(&mut svm, &managed_pair_pda, 20_000_000, mp_bytes, &program);
    }

    // Advance Clock past cooldown & accrue fresh T22 withheld fees on `trader_a_ata`
    svm.set_sysvar(&Clock {
        slot: 2_100,
        epoch_start_timestamp: 1_700_001_000,
        epoch: 11,
        leader_schedule_epoch: 12,
        unix_timestamp: 1_700_001_200,
    });
    let mut xfer2_data = vec![12u8];
    xfer2_data.extend_from_slice(&1_000_000_000u64.to_le_bytes());
    xfer2_data.push(9u8);
    send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            t22_pk,
            &xfer2_data,
            vec![
                AccountMeta::new(trader_b_ata, false),
                AccountMeta::new_readonly(lst_mint, false),
                AccountMeta::new(trader_a_ata, false),
                AccountMeta::new_readonly(trader_b.pubkey(), true),
            ],
        ),
        &trader_b,
    );

    // Read-only trailing ManagedPair -> REJECTED!
    let mut ro_crank = build_crank_ix(cranker_lst_ata);
    ro_crank.accounts.pop(); // replace trader_b_ata with trader_a_ata + read-only ManagedPair
    ro_crank.accounts.push(AccountMeta::new(trader_a_ata, false));
    ro_crank.accounts.push(AccountMeta::new_readonly(managed_pair_pda, false));
    let ro_err = send_ix_err(&mut svm, ro_crank, &cranker);
    assert!(ro_err.contains("Custom("), "expected Unauthorized on read-only ManagedPair, got {ro_err}");

    // #936 Security regression: throwaway auxiliary PDA-owned token account != `mp.pair_asset_ata` -> REJECTED!
    let aux_pair_ata = Pubkey::new_unique();
    plant_account(
        &mut svm,
        &aux_pair_ata,
        10_000_000,
        build_t22_account_data(&lst_mint, &managed_pair_pda, 0, 0),
        &t22_pk,
    );
    let mut aux_crank = build_crank_ix(cranker_lst_ata);
    aux_crank.accounts[5] = AccountMeta::new(aux_pair_ata, false);
    aux_crank.accounts.pop();
    aux_crank.accounts.push(AccountMeta::new(trader_a_ata, false));
    aux_crank.accounts.push(AccountMeta::new(managed_pair_pda, false));
    let aux_err = send_ix_err(&mut svm, aux_crank, &cranker);
    assert!(
        aux_err.contains("Custom("),
        "expected InvalidTokenAccount when managed_pair_lst_ata != mp.pair_asset_ata, got {aux_err}"
    );

    // Writable trailing ManagedPair -> atomically credits exact net-of-T22-fee delta + flips `has_managed_pair = 1`!
    let pair_ata_before_mp = read_t22_bal(&svm, &managed_pair_lst_ata);
    let mut mp_crank = build_crank_ix(cranker_lst_ata);
    mp_crank.accounts.pop();
    mp_crank.accounts.push(AccountMeta::new(trader_a_ata, false));
    mp_crank.accounts.push(AccountMeta::new(managed_pair_pda, false));
    let mp_meta = send_ix(&mut svm, mp_crank, &cranker);
    let pair_ata_after_mp = read_t22_bal(&svm, &managed_pair_lst_ata);
    let net_received = pair_ata_after_mp.checked_sub(pair_ata_before_mp).unwrap();
    assert!(net_received > 0, "expected positive net 40% Auto-LP transfer into managed_pair_lst_ata");
    let mp_acc = svm.get_account(&addr(&managed_pair_pda)).unwrap();
    let mp_after: &toro_protocol::liq_manager::ManagedPair = bytemuck::from_bytes(&mp_acc.data[8..]);
    assert_eq!(
        mp_after.pending_add_liq_asset,
        123 + net_received,
        "ManagedPair.pending_add_liq_asset MUST equal prior + exact net-of-T22-fee delta!"
    );
    let lst_after_acc = svm.get_account(&addr(&launched_lst_pda)).unwrap();
    let lst_after: &LaunchedLst = bytemuck::from_bytes(&lst_after_acc.data[8..]);
    assert_eq!(lst_after.has_managed_pair, 1, "LaunchedLst.has_managed_pair MUST flip to 1!");
    println!(
        "[9] crank_harvest_and_burn + trailing ManagedPair CU={} net_40pct_credited={} has_managed_pair={}",
        mp_meta.compute_units_consumed, net_received, lst_after.has_managed_pair
    );

    // #972 Safety Regression on fresh un-renounced Hybrid LST (`lst3`, `creator = payer`, `creator_harvest_bps = 500`):
    // - Random empty System account as `creator_lst_ata` -> REJECTED (`Unauthorized`, anti-bypass!)
    // - Closed/uninitialized canonical T22 creator ATA -> SUCCEEDS with `effective_creator_bps = 0` (never bricks burns!)
    {
        let (lst3_mp_pda, _) =
            Pubkey::find_program_address(&[MANAGED_PAIR_SEED, lst3_mint.as_ref()], &program);
        let lst3_fee_ata = Pubkey::new_unique();
        let lst3_pair_ata = Pubkey::new_unique();
        let lst3_cranker_ata = Pubkey::new_unique();
        plant_account(&mut svm, &lst3_res, 10_000_000_000, vec![0u8; 200], &sp_prog_pk);
        plant_account(&mut svm, &lst3_vlist, 10_000_000, vec![0u8; 100], &sp_prog_pk);
        plant_account(
            &mut svm,
            &lst3_mgr_fee,
            10_000_000,
            build_t22_account_data(&lst3_mint, &payer.pubkey(), 0, 0),
            &t22_pk,
        );
        plant_account(
            &mut svm,
            &lst3_fee_ata,
            10_000_000,
            build_t22_account_data(&lst3_mint, &launched_lst3_pda, 20_000_000, 0), // pre-seeded harvested fee balance!
            &t22_pk,
        );
        plant_account(
            &mut svm,
            &lst3_pair_ata,
            10_000_000,
            build_t22_account_data(&lst3_mint, &lst3_mp_pda, 0, 0),
            &t22_pk,
        );
        plant_account(
            &mut svm,
            &lst3_cranker_ata,
            10_000_000,
            build_t22_account_data(&lst3_mint, &cranker.pubkey(), 0, 0),
            &t22_pk,
        );
        // Launch `lst3` in Hybrid mode (fee_mode=2) with creator_harvest_bps=500, burn_share_bps=6000
        let mut launch3_data = launch2_data.clone();
        launch3_data[2] = FeeLeverMode::Hybrid as u8;
        launch3_data[3..5].copy_from_slice(&500u16.to_le_bytes());
        launch3_data[5..7].copy_from_slice(&6_000u16.to_le_bytes());
        send_ix(
            &mut svm,
            Instruction::new_with_bytes(
                program,
                &launch3_data,
                vec![
                    AccountMeta::new(payer.pubkey(), true),
                    AccountMeta::new(config_pda, false),
                    AccountMeta::new(launched_lst3_pda, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new_readonly(lst3_sp, false),
                    AccountMeta::new_readonly(lst3_wa, false),
                    AccountMeta::new_readonly(lst3_mint, false),
                    AccountMeta::new_readonly(toro_mint_pk, false),
                    AccountMeta::new(sink_pda, false),
                    AccountMeta::new(payer_toro_ata, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(toro_sp_pk, false),
                    AccountMeta::new_readonly(toro_wa_pk, false),
                    AccountMeta::new(toro_res_pk, false),
                    AccountMeta::new(toro_mgr_fee_pk, false),
                    AccountMeta::new(sink_toro_ata, false),
                    AccountMeta::new(toro_mint_pk, false),
                    AccountMeta::new_readonly(sys_pk(), false),
                    AccountMeta::new_readonly(t22_pk, false),
                    AccountMeta::new_readonly(event_authority, false),
                    AccountMeta::new_readonly(program, false),
                ],
            ),
            &payer,
        );

        let build_lst3_crank = |creator_ata_override: Pubkey| {
            Instruction::new_with_bytes(
                program,
                &crank_data,
                vec![
                    AccountMeta::new_readonly(cranker.pubkey(), true),
                    AccountMeta::new(config_pda, false),
                    AccountMeta::new(launched_lst3_pda, false),
                    AccountMeta::new(lst3_mint, false),
                    AccountMeta::new(lst3_fee_ata, false),
                    AccountMeta::new(lst3_pair_ata, false),
                    AccountMeta::new(lst3_cranker_ata, false),
                    AccountMeta::new(creator_ata_override, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(lst3_sp, false),
                    AccountMeta::new_readonly(lst3_wa, false),
                    AccountMeta::new(lst3_res, false),
                    AccountMeta::new(lst3_vlist, false),
                    AccountMeta::new(lst3_mgr_fee, false),
                    AccountMeta::new(sink_pda, false),
                    AccountMeta::new(sink_toro_ata, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(toro_sp_pk, false),
                    AccountMeta::new_readonly(toro_wa_pk, false),
                    AccountMeta::new(toro_res_pk, false),
                    AccountMeta::new(toro_mgr_fee_pk, false),
                    AccountMeta::new(toro_mint_pk, false),
                    AccountMeta::new_readonly(pk(&SYSVAR_CLOCK_ID), false),
                    AccountMeta::new_readonly(pk(&SYSVAR_STAKE_HISTORY_ID), false),
                    AccountMeta::new_readonly(pk(&STAKE_PROGRAM_ID), false),
                    AccountMeta::new_readonly(sys_pk(), false),
                    AccountMeta::new_readonly(t22_pk, false),
                    AccountMeta::new_readonly(event_authority, false),
                    AccountMeta::new_readonly(program, false),
                ],
            )
        };

        // (a) Random empty System account != creator's canonical ATA -> REJECTED (`Unauthorized`, Custom(6006))!
        let bogus_empty = Pubkey::new_unique();
        let bogus_err = send_ix_err(&mut svm, build_lst3_crank(bogus_empty), &cranker);
        assert!(
            bogus_err.contains("Custom(6006)"),
            "expected Unauthorized (6006) for non-canonical empty creator_lst_ata, got {bogus_err}"
        );

        // (b) Creator's canonical T22 ATA is closed/uninitialized -> SUCCEEDS with `effective_creator_bps = 0`!
        let atoken_pk = pk(&toro_common::ATA_PROGRAM_ID);
        let (canonical_creator_ata, _) = Pubkey::find_program_address(
            &[payer.pubkey().as_ref(), t22_pk.as_ref(), lst3_mint.as_ref()],
            &atoken_pk,
        );
        let closed_meta = send_ix(&mut svm, build_lst3_crank(canonical_creator_ata), &cranker);
        let lst3_acc = svm.get_account(&addr(&launched_lst3_pda)).unwrap();
        let lst3_state: &LaunchedLst = bytemuck::from_bytes(&lst3_acc.data[8..]);
        assert_eq!(lst3_state.creator_harvest_bps, 500);
        assert_eq!(
            lst3_state.total_creator_fees, 0,
            "closed canonical creator ATA MUST degrade effective_creator_bps=0!"
        );
        assert!(
            lst3_state.total_burned > 0 && lst3_state.total_liq_routed > 0,
            "burns & 40% Auto-LP MUST still execute when creator ATA is closed!"
        );
        println!(
            "[9b] closed canonical creator ATA fallback CU={} burned={} liq_routed={} creator_fees=0",
            closed_meta.compute_units_consumed, lst3_state.total_burned, lst3_state.total_liq_routed
        );
    }

    // =========================================================================
    // 10. v2.2 (`#999` / `#1010`) Realtime StakePool `SolDeposit`/`StakeDeposit`/`SolReferral`
    //     + Epoch-Bounded `<= 1.5x` `SolWithdrawal`/`StakeWithdrawal`
    //     + PDA-Owned `manager_fee_account` `SolDeposit` Mint-Fee Auto-Burn!
    // =========================================================================
    {
        let lst4_mint = Pubkey::new_unique();
        let lst4_sp = Pubkey::new_unique();
        let (lst4_wa, lst4_wa_bump) =
            Pubkey::find_program_address(&[lst4_sp.as_ref(), b"withdraw"], &sp_prog_pk);
        let lst4_res = Pubkey::new_unique();
        let lst4_vlist = Pubkey::new_unique();
        let (launched_lst4_pda, _) =
            Pubkey::find_program_address(&[LAUNCHED_LST_SEED, lst4_mint.as_ref()], &program);
        let (lst4_mp_pda, _) =
            Pubkey::find_program_address(&[MANAGED_PAIR_SEED, lst4_mint.as_ref()], &program);
        let lst4_fee_ata = Pubkey::new_unique();
        let lst4_mgr_fee_pda_ata = Pubkey::new_unique();
        let lst4_pair_ata = Pubkey::new_unique();
        let lst4_cranker_ata = Pubkey::new_unique();
        let lst4_trader_ata = Pubkey::new_unique();
        let lst4_ref_ata = Pubkey::new_unique();
        let lst4_whirlpool = Pubkey::new_unique();

        plant_account(
            &mut svm,
            &lst4_mint,
            10_000_000,
            build_t22_transfer_fee_mint_data(
                &lst4_wa,
                None,
                10_000_000_000,
                9,
                Some(&launched_lst4_pda),
                Some(&launched_lst4_pda),
                200,
                u64::MAX,
                0,
            ),
            &t22_pk,
        );
        // StakePool owned by `launched_lst4_pda` as manager with PDA-owned `lst4_mgr_fee_pda_ata`,
        // starting at 0bp deposit/withdrawal fees & 15% referral fee!
        plant_account(
            &mut svm,
            &lst4_sp,
            10_000_000,
            build_stake_pool_data(
                &launched_lst4_pda,
                lst4_wa_bump,
                &lst4_vlist,
                &lst4_res,
                &lst4_mint,
                &lst4_mgr_fee_pda_ata,
                &t22_pk,
                10_000_000_000,
                10_000_000_000,
                11,
                (0, 10_000),
                15,
                (0, 10_000),
            ),
            &sp_prog_pk,
        );
        plant_account(&mut svm, &lst4_res, 10_000_000_000, vec![0u8; 200], &sp_prog_pk);
        plant_account(&mut svm, &lst4_vlist, 10_000_000, vec![0u8; 100], &sp_prog_pk);
        plant_account(
            &mut svm,
            &lst4_fee_ata,
            10_000_000,
            build_t22_account_data(&lst4_mint, &launched_lst4_pda, 0, 0),
            &t22_pk,
        );
        plant_account(
            &mut svm,
            &lst4_mgr_fee_pda_ata,
            10_000_000,
            build_t22_account_data(&lst4_mint, &launched_lst4_pda, 0, 0),
            &t22_pk,
        );
        plant_account(
            &mut svm,
            &lst4_pair_ata,
            10_000_000,
            build_t22_account_data(&lst4_mint, &lst4_mp_pda, 0, 0),
            &t22_pk,
        );
        plant_account(
            &mut svm,
            &lst4_cranker_ata,
            10_000_000,
            build_t22_account_data(&lst4_mint, &cranker.pubkey(), 0, 0),
            &t22_pk,
        );
        plant_account(
            &mut svm,
            &lst4_trader_ata,
            10_000_000,
            build_t22_account_data(&lst4_mint, &trader_a.pubkey(), 0, 0),
            &t22_pk,
        );
        plant_account(
            &mut svm,
            &lst4_ref_ata,
            10_000_000,
            build_t22_account_data(&lst4_mint, &payer.pubkey(), 0, 0),
            &t22_pk,
        );
        // Verified `lst4_mint / TOROSOL_MINT` Whirlpool at 4x floor (`sqrt_price = 2 * Q64`)
        plant_account(
            &mut svm,
            &lst4_whirlpool,
            10_000_000,
            build_whirlpool_data(&lst4_mint, &toro_mint_pk, 1_000_000_000, Q64 * 2),
            &orca_pk,
        );
        // v2.3 (#1144/#1153): Seed pinned `ManagedPair` PDA for `lst4_mint` -> `lst4_whirlpool`.
        {
            let mut mp_bytes =
                vec![0u8; 8 + core::mem::size_of::<toro_protocol::liq_manager::ManagedPair>()];
            mp_bytes[..8].copy_from_slice(
                <toro_protocol::liq_manager::ManagedPair as anchor_lang::Discriminator>::DISCRIMINATOR,
            );
            let am_off =
                8 + core::mem::offset_of!(toro_protocol::liq_manager::ManagedPair, asset_mint);
            let wp_off =
                8 + core::mem::offset_of!(toro_protocol::liq_manager::ManagedPair, whirlpool);
            mp_bytes[am_off..am_off + 32].copy_from_slice(lst4_mint.as_ref());
            mp_bytes[wp_off..wp_off + 32].copy_from_slice(lst4_whirlpool.as_ref());
            plant_account(&mut svm, &lst4_mp_pda, 20_000_000, mp_bytes, &program);
        }

        // Launch `lst4` (`MostAggro`, `AutoTwap`, `creator_harvest_bps = 0`, `burn_share_bps = 6_000`)
        let mut launch4_data = vec![1u8];
        launch4_data.push(AggroPreset::MostAggro as u8);
        launch4_data.push(FeeLeverMode::AutoTwap as u8);
        launch4_data.extend_from_slice(&0u16.to_le_bytes()); // creator_harvest_bps
        launch4_data.extend_from_slice(&6_000u16.to_le_bytes()); // burn_share_bps
        launch4_data.extend_from_slice(&0u64.to_le_bytes()); // min_harvest_threshold
        launch4_data.extend_from_slice(&0u32.to_le_bytes()); // min_crank_cooldown_secs
        launch4_data.push(0u8); // pay_in_torosol = 0 (pay 0.5 SOL launch fee -> burnt-toroSOL sink!)
        launch4_data.extend_from_slice(&0u64.to_le_bytes());
        launch4_data.extend_from_slice(&1u64.to_le_bytes());
        launch4_data.push(0u8); // allow_transfer_hook
        send_ix(
            &mut svm,
            Instruction::new_with_bytes(
                program,
                &launch4_data,
                vec![
                    AccountMeta::new(payer.pubkey(), true),
                    AccountMeta::new(config_pda, false),
                    AccountMeta::new(launched_lst4_pda, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new_readonly(lst4_sp, false),
                    AccountMeta::new_readonly(lst4_wa, false),
                    AccountMeta::new_readonly(lst4_mint, false),
                    AccountMeta::new_readonly(toro_mint_pk, false),
                    AccountMeta::new(sink_pda, false),
                    AccountMeta::new(sink_toro_ata, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(toro_sp_pk, false),
                    AccountMeta::new_readonly(toro_wa_pk, false),
                    AccountMeta::new(toro_res_pk, false),
                    AccountMeta::new(toro_mgr_fee_pk, false),
                    AccountMeta::new(sink_toro_ata, false),
                    AccountMeta::new(toro_mint_pk, false),
                    AccountMeta::new_readonly(sys_pk(), false),
                    AccountMeta::new_readonly(t22_pk, false),
                    AccountMeta::new_readonly(event_authority, false),
                    AccountMeta::new_readonly(program, false),
                ],
            ),
            &payer,
        );
        {
            let a = svm.get_account(&addr(&launched_lst4_pda)).unwrap();
            let st: &LaunchedLst = bytemuck::from_bytes(&a.data[8..]);
            assert_eq!(
                st.pool_fee_flags,
                POOL_FEE_FLAG_INITIALIZED | POOL_FEE_FLAG_PDA_MANAGER,
                "LaunchedLst MUST detect PDA manager on launch!"
            );
            assert_eq!(st.sol_deposit_fee_bps, 0);
            assert_eq!(st.sol_withdrawal_fee_bps, 0);
        }

        let build_lst4_lever_crank = || {
            Instruction::new_with_bytes(
                program,
                &[5u8],
                vec![
                    AccountMeta::new_readonly(cranker.pubkey(), true),
                    AccountMeta::new(launched_lst4_pda, false),
                    AccountMeta::new(lst4_mint, false),
                    AccountMeta::new_readonly(lst4_sp, false),
                    AccountMeta::new_readonly(toro_sp_pk, false),
                    AccountMeta::new_readonly(t22_pk, false),
                    AccountMeta::new_readonly(event_authority, false),
                    AccountMeta::new_readonly(program, false),
                    // Optional trailing `[whirlpool, managed_pair, stake_pool_program, stake_pool(mut)]`:
                    AccountMeta::new_readonly(lst4_whirlpool, false),
                    AccountMeta::new_readonly(lst4_mp_pda, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(lst4_sp, false),
                ],
            )
        };
        // Unpinned `[whirlpool, sp_prog, sp_mut]` without `ManagedPair` MUST fail closed (`InvalidPool`).
        let unpinned_err = send_ix_err(
            &mut svm,
            Instruction::new_with_bytes(
                program,
                &[5u8],
                vec![
                    AccountMeta::new_readonly(cranker.pubkey(), true),
                    AccountMeta::new(launched_lst4_pda, false),
                    AccountMeta::new(lst4_mint, false),
                    AccountMeta::new_readonly(lst4_sp, false),
                    AccountMeta::new_readonly(toro_sp_pk, false),
                    AccountMeta::new_readonly(t22_pk, false),
                    AccountMeta::new_readonly(event_authority, false),
                    AccountMeta::new_readonly(program, false),
                    AccountMeta::new_readonly(lst4_whirlpool, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(lst4_sp, false),
                ],
            ),
            &cranker,
        );
        assert!(
            unpinned_err.contains("Custom(6014)"),
            "unpinned disc 5 Whirlpool with StakePool must fail closed (InvalidPool 6014), got {unpinned_err}"
        );

        // Crank A (+30s, lag-integrated vol=0 -> SolDeposit/StakeDeposit step 0->50bp same-slot,
        // SolReferral drops 15%->0% same-slot, SolWithdrawal/StakeWithdrawal clamped 0->15bp!)
        svm.set_sysvar(&Clock {
            slot: 2_200,
            epoch_start_timestamp: 1_700_001_000,
            epoch: 11,
            leader_schedule_epoch: 12,
            unix_timestamp: 1_700_001_230,
        });
        let c4a = send_ix(&mut svm, build_lst4_lever_crank(), &cranker);
        let sp4_a = read_sp(&svm, &lst4_sp);
        assert_eq!(sp4_a.sol_deposit_fee.approx_bps(), 50, "SolDeposit must hit MostAggro min=50bp same-slot!");
        assert_eq!(sp4_a.stake_deposit_fee.approx_bps(), 50, "StakeDeposit must track SolDeposit=50bp same-slot!");
        assert_eq!(sp4_a.sol_referral_fee, 0, "renounced AutoTwap pool MUST zero sol_referral_fee same-slot!");
        assert_eq!(sp4_a.sol_withdrawal_fee.approx_bps(), 15, "SolWithdrawal off-zero MUST clamp <= 15bp!");
        assert_eq!(sp4_a.stake_withdrawal_fee.approx_bps(), 15, "StakeWithdrawal off-zero MUST clamp <= 15bp!");

        // Crank B (+60s, lag-integrated TWAP vol >= flash_detonate_bps -> SolDeposit flashes 50->200bp,
        // SolWithdrawal clamps <= 1.5x from 15 -> 22bp!)
        svm.set_sysvar(&Clock {
            slot: 2_300,
            epoch_start_timestamp: 1_700_001_000,
            epoch: 11,
            leader_schedule_epoch: 12,
            unix_timestamp: 1_700_001_260,
        });
        let c4b = send_ix(&mut svm, build_lst4_lever_crank(), &cranker);
        let sp4_b = read_sp(&svm, &lst4_sp);
        assert_eq!(sp4_b.sol_deposit_fee.approx_bps(), 200, "SolDeposit must flash to MostAggro max=200bp same-slot!");
        assert_eq!(sp4_b.stake_deposit_fee.approx_bps(), 200);
        assert_eq!(sp4_b.sol_withdrawal_fee.approx_bps(), 22, "SolWithdrawal MUST clamp 15 * 1.5 = 22bp!");
        assert_eq!(sp4_b.stake_withdrawal_fee.approx_bps(), 22);

        // Crank C (+90s, drop spot BELOW floor at 0.25x -> deadzone-down lowers SolDeposit 200->165bp
        // while SolWithdrawal defends floor stepping 22->33bp <= 1.5x!)
        plant_account(
            &mut svm,
            &lst4_whirlpool,
            10_000_000,
            build_whirlpool_data(&lst4_mint, &toro_mint_pk, 1_000_000_000, Q64 / 2),
            &orca_pk,
        );
        svm.set_sysvar(&Clock {
            slot: 2_400,
            epoch_start_timestamp: 1_700_001_000,
            epoch: 11,
            leader_schedule_epoch: 12,
            unix_timestamp: 1_700_001_290,
        });
        let c4c = send_ix(&mut svm, build_lst4_lever_crank(), &cranker);
        let sp4_c = read_sp(&svm, &lst4_sp);
        assert_eq!(sp4_c.sol_deposit_fee.approx_bps(), 165, "under-floor spot MUST deadzone-down SolDeposit 200->165bp!");
        assert_eq!(sp4_c.stake_deposit_fee.approx_bps(), 165);
        assert_eq!(sp4_c.sol_withdrawal_fee.approx_bps(), 33, "SolWithdrawal MUST defend floor stepping 22->33bp!");
        {
            let a = svm.get_account(&addr(&launched_lst4_pda)).unwrap();
            let st: &LaunchedLst = bytemuck::from_bytes(&a.data[8..]);
            assert_eq!(st.sol_deposit_fee_bps, 165);
            assert_eq!(st.sol_withdrawal_fee_bps, 33);
        }

        // Deposit 1 SOL via `deposit_sol_with_referral` (disc 9) -> live 165bp SolDeposit fee lands in
        // PDA-owned `lst4_mgr_fee_pda_ata` (with 0 referral!) -> `crank_harvest_and_burn` (disc 2)
        // burns 100% of those SolDeposit fees even with ZERO T22 withheld fees, raising NAV floor!
        let (actor4_ref_pda, _) = Pubkey::find_program_address(
            &[ACTOR_REF_SEED, lst4_mint.as_ref(), trader_a.pubkey().as_ref()],
            &program,
        );
        let mut init4_ref = vec![8u8];
        init4_ref.extend_from_slice(lst4_mint.as_ref());
        send_ix(
            &mut svm,
            Instruction::new_with_bytes(
                program,
                &init4_ref,
                vec![
                    AccountMeta::new(trader_a.pubkey(), true),
                    AccountMeta::new_readonly(trader_a.pubkey(), false),
                    AccountMeta::new(actor4_ref_pda, false),
                    AccountMeta::new_readonly(sys_pk(), false),
                ],
            ),
            &trader_a,
        );
        let mut dep4_data = vec![9u8];
        dep4_data.extend_from_slice(&1_000_000_000u64.to_le_bytes()); // 1 SOL
        dep4_data.extend_from_slice(&1u64.to_le_bytes());
        send_ix(
            &mut svm,
            Instruction::new_with_bytes(
                program,
                &dep4_data,
                vec![
                    AccountMeta::new(trader_a.pubkey(), true),
                    AccountMeta::new(config_pda, false),
                    AccountMeta::new(launched_lst4_pda, false),
                    AccountMeta::new(actor4_ref_pda, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(lst4_sp, false),
                    AccountMeta::new_readonly(lst4_wa, false),
                    AccountMeta::new(lst4_res, false),
                    AccountMeta::new(lst4_mgr_fee_pda_ata, false),
                    AccountMeta::new(lst4_ref_ata, false),
                    AccountMeta::new(lst4_trader_ata, false),
                    AccountMeta::new(lst4_mint, false),
                    AccountMeta::new(sink_pda, false),
                    AccountMeta::new(sink_toro_ata, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(toro_sp_pk, false),
                    AccountMeta::new_readonly(toro_wa_pk, false),
                    AccountMeta::new(toro_res_pk, false),
                    AccountMeta::new(toro_mgr_fee_pk, false),
                    AccountMeta::new(toro_mint_pk, false),
                    AccountMeta::new_readonly(sys_pk(), false),
                    AccountMeta::new_readonly(t22_pk, false),
                    AccountMeta::new_readonly(event_authority, false),
                    AccountMeta::new_readonly(program, false),
                ],
            ),
            &trader_a,
        );
        let mgr_fee_accrued = read_t22_bal(&svm, &lst4_mgr_fee_pda_ata);
        assert_eq!(mgr_fee_accrued, 16_500_000, "1 SOL * 165bp = 16,500,000 SolDeposit fee atoms!");
        assert_eq!(read_t22_bal(&svm, &lst4_ref_ata), 0, "0% referral must send 0 to referrer!");
        assert_eq!(read_t22_bal(&svm, &lst4_fee_ata), 0, "zero T22 withheld fees before crank!");

        let sp4_pre_burn = read_sp(&svm, &lst4_sp);
        let nav4_before = (u128::from(sp4_pre_burn.total_lamports) << 64) / u128::from(sp4_pre_burn.pool_token_supply);

        let mut crank4_data = vec![2u8];
        crank4_data.extend_from_slice(&0u64.to_le_bytes()); // min_torosol_burned = 0 (no T22 fees, pure SolDeposit burn!)
        let burn4_meta = send_ix(
            &mut svm,
            Instruction::new_with_bytes(
                program,
                &crank4_data,
                vec![
                    AccountMeta::new_readonly(cranker.pubkey(), true),
                    AccountMeta::new(config_pda, false),
                    AccountMeta::new(launched_lst4_pda, false),
                    AccountMeta::new(lst4_mint, false),
                    AccountMeta::new(lst4_fee_ata, false),
                    AccountMeta::new(lst4_pair_ata, false),
                    AccountMeta::new(lst4_cranker_ata, false),
                    AccountMeta::new(lst4_ref_ata, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(lst4_sp, false),
                    AccountMeta::new_readonly(lst4_wa, false),
                    AccountMeta::new(lst4_res, false),
                    AccountMeta::new(lst4_vlist, false),
                    AccountMeta::new(lst4_mgr_fee_pda_ata, false),
                    AccountMeta::new(sink_pda, false),
                    AccountMeta::new(sink_toro_ata, false),
                    AccountMeta::new_readonly(sp_prog_pk, false),
                    AccountMeta::new(toro_sp_pk, false),
                    AccountMeta::new_readonly(toro_wa_pk, false),
                    AccountMeta::new(toro_res_pk, false),
                    AccountMeta::new(toro_mgr_fee_pk, false),
                    AccountMeta::new(toro_mint_pk, false),
                    AccountMeta::new_readonly(pk(&SYSVAR_CLOCK_ID), false),
                    AccountMeta::new_readonly(pk(&SYSVAR_STAKE_HISTORY_ID), false),
                    AccountMeta::new_readonly(pk(&STAKE_PROGRAM_ID), false),
                    AccountMeta::new_readonly(sys_pk(), false),
                    AccountMeta::new_readonly(t22_pk, false),
                    AccountMeta::new_readonly(event_authority, false),
                    AccountMeta::new_readonly(program, false),
                ],
            ),
            &cranker,
        );
        assert_eq!(
            read_t22_bal(&svm, &lst4_mgr_fee_pda_ata),
            0,
            "100% of PDA-owned SolDeposit fees MUST be burned!"
        );
        let sp4_post_burn = read_sp(&svm, &lst4_sp);
        let nav4_after = (u128::from(sp4_post_burn.total_lamports) << 64) / u128::from(sp4_post_burn.pool_token_supply);
        assert!(
            nav4_after > nav4_before,
            "burning SolDeposit mint fees MUST strictly raise StakePool NAV floor!"
        );
        let lst4_post_acc = svm.get_account(&addr(&launched_lst4_pda)).unwrap();
        let lst4_post: &LaunchedLst = bytemuck::from_bytes(&lst4_post_acc.data[8..]);
        assert_eq!(lst4_post.total_burned, 16_500_000);
        assert_eq!(lst4_post.total_harvested, 16_500_000);
        println!(
            "[10] v2.2 StakePool realtime SetFee CU={}/{}/{} SolDep=0->50->200->165bp SolWd=0->15->22->33bp mgr_fee_burn CU={} burned=16500000 NAV_RAISED!",
            c4a.compute_units_consumed,
            c4b.compute_units_consumed,
            c4c.compute_units_consumed,
            burn4_meta.compute_units_consumed,
        );
    }

    let mut proto_set = vec![52u8];
    proto_set.extend_from_slice(&1_200u16.to_le_bytes());
    proto_set.extend_from_slice(&20u16.to_le_bytes());
    send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &proto_set,
            vec![
                AccountMeta::new_readonly(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );
    send_ix(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &[53u8],
            vec![
                AccountMeta::new_readonly(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );
    let _ = send_ix_err(
        &mut svm,
        Instruction::new_with_bytes(
            program,
            &proto_set,
            vec![
                AccountMeta::new_readonly(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new_readonly(event_authority, false),
                AccountMeta::new_readonly(program, false),
            ],
        ),
        &payer,
    );
    println!("LAUNCHPAD_ALL_15_IXS_VERIFIED_ON_LEAN_SVM_JIT");
}
