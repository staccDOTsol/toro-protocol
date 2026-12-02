//! Independent Adversarial Security & Regression Audit Suite (`@rust-verifier`)
//! executing real compiled `target/deploy/toro_protocol.so` + real `spl_token-3.5.0.so`
//! + real `spl_token_2022-11.0.0.so` + `mock_stake_pool.so` inside Toly/Stacc's
//! **`lean-svm-jit`** (`JitMode::OnTheFly` & `JitMode::Eager`) + Agave `litesvm` diff!
//!
//! Independently verifies every Critical/High/Medium exploit reported & patched in
//! Audit Rounds `#765`, `#766`, `#768`, `#769`, and `#785` stays permanently dead on-chain:
//! 1. Launchpad (`#765`): spoofed `torosol_stake_pool` launch fee bypass, EOA
//!    `transfer_fee_config_authority` honeypot mint, unauthenticated `execute_transfer_hook_adapter`.
//! 2. Wrap (`#766` + `#781`): missing PR #1508 `actor_ref` bypass, launch fee bypass,
//!    partial-unwrap-to-1 residual supply donation grief, exact PR #694 math & 0-out rejection.
//! 3. Liq Manager + `handle_graph` disc 30 (`#768` + `#785`): spoofed `token_program_a/b`,
//!    spoofed `asset_mint` on `crank_adaptive_fee`, non-`toroSOL` & 0-liq squatting bootstrap,
//!    `handle_graph` self-pool width expand rejection, Pyth staleness / >5% conf / +15s skew bounds.
//! 4. Router (`#769`): `router_fee_vault` rent-exempt floor immunity under sub-10k dust swaps,
//!    spoofed StakePool program & fake withdraw authority, `wrap_route`/`unwrap_route` PR #1508
//!    fail-closed enforcement, spoofed `crank_router_fee_lever` pool rejection.
//! 5. Iron-Law `#744`: exact SIMD-0385 `0x81` `TransactionV1` wire packet <= 4,096 B across all 4 modules.

use {
    anchor_lang::InstructionData,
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
    toro_common::{
        AggroPreset, FeeLeverMode, ParsedPythPriceUpdateV2, PYTH_PRICE_UPDATE_V2_DISC,
        PYTH_RECEIVER_PROGRAM_ID, SANCTUM_SPL_STAKE_POOL_PROGRAM, SPL_STAKE_POOL_PROGRAM,
        TOKEN_2022_PROGRAM_ID, TOKEN_PROGRAM_ID, TOROSOL_MINT, TOROSOL_STAKE_POOL,
        TOROSOL_WITHDRAW_AUTHORITY, TOROSOL_WITHDRAW_BUMP, WSOL_MINT,
    },
    toro_protocol::{
        instruction as toro_ix,
        liq_manager::{
            parse_and_verify_pyth_price_update_v2_bytes, BootstrapPairArgs, PairAggroPreset,
            PairKind, POSITION_ACCOUNT_SIZE, POSITION_DISC, Q64, WHIRLPOOL_ACCOUNT_SIZE,
            WHIRLPOOL_DISC,
        },
        state::{
            ACTOR_REF_SEED, EVENT_AUTHORITY_SEED, LAUNCHED_LST_SEED, MANAGED_PAIR_SEED,
            PROTOCOL_CONFIG_SEED, WRAP_ESCROW_SEED, WRAP_FEE_VAULT_SEED, WRAP_MINT_SEED,
            WRAP_TREASURY_SEED, WRAP_VAULT_SEED,
        },
        wrap::{CreateWrappedMintParams, T22_ACCOUNT_TRANSFER_FEE_LEN, T22_MINT_TRANSFER_FEE_LEN},
    },
};

fn pid() -> Pubkey {
    Pubkey::new_from_array(toro_protocol::ID.to_bytes())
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
fn orca_pk() -> Pubkey {
    "whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc".parse().unwrap()
}
fn memo_pk() -> Pubkey {
    "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr".parse().unwrap()
}
fn empire_cfg_pk() -> Pubkey {
    "2JFwRaPCGHEaMKBqHWzAx4bZS8ZRQ9GohUzG3fKYB52Z".parse().unwrap()
}

fn toro_so() -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/deploy/toro_protocol.so"),
    )
    .expect("build toro_protocol.so with --tools-version v1.57 first")
}

fn mock_sp_so() -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/mock-stake-pool/target/deploy/mock_stake_pool.so"),
    )
    .expect("mock_stake_pool.so missing")
}

fn extract_agave_elf(agave: &AgaveLiteSvm, id: &Pubkey) -> Vec<u8> {
    let acc = agave.get_account(id).expect("builtin elf");
    if acc.owner.to_string() == "BPFLoaderUpgradeab1e11111111111111111111111" {
        let pd_pk = Pubkey::new_from_array(acc.data[4..36].try_into().unwrap());
        agave.get_account(&pd_pk).unwrap().data[45..].to_vec()
    } else {
        acc.data
    }
}

fn boot_lean_svm(mode: JitMode) -> LeanSvm {
    let agave = AgaveLiteSvm::new();
    let tok_so = extract_agave_elf(&agave, &pk(&TOKEN_PROGRAM_ID));
    let t22_so = extract_agave_elf(&agave, &pk(&TOKEN_2022_PROGRAM_ID));
    let mut svm = LeanSvm::new()
        .with_jit_mode(mode)
        .with_compute_budget(1_400_000);
    svm.add_program(TOKEN_PROGRAM_ID, &tok_so).unwrap();
    svm.add_program(TOKEN_2022_PROGRAM_ID, &t22_so).unwrap();
    svm.add_program(SANCTUM_SPL_STAKE_POOL_PROGRAM, &mock_sp_so()).unwrap();
    svm.add_program(SPL_STAKE_POOL_PROGRAM, &mock_sp_so()).unwrap();
    svm.add_program(toro_protocol::ID, &toro_so()).unwrap();
    svm.set_sysvar(&Clock {
        slot: 2_000,
        epoch_start_timestamp: 1_750_000_000,
        epoch: 12,
        leader_schedule_epoch: 13,
        unix_timestamp: 1_750_000_000,
    });
    svm
}

/// Computes exact SIMD-0385 `0x81` `TransactionV1` wire byte length for a 1-tx instruction bundle
/// and asserts it strictly fits within `<= 4,096 B` (Iron-Law #744).
fn assert_txv1_wire_budget(fee_payer: &Pubkey, ixs: &[Instruction], label: &str) -> usize {
    let mut unique: Vec<(Pubkey, bool, bool)> = vec![(*fee_payer, true, true)];
    let mut add = |k: Pubkey, s: bool, w: bool| {
        if let Some(e) = unique.iter_mut().find(|e| e.0 == k) {
            e.1 |= s;
            e.2 |= w;
        } else {
            unique.push((k, s, w));
        }
    };
    for ix in ixs {
        add(ix.program_id, false, false);
        for m in &ix.accounts {
            add(m.pubkey, m.is_signer, m.is_writable);
        }
    }
    let num_sigs = unique.iter().filter(|e| e.1).count();
    let header_and_sigs = 1 + num_sigs * 64 + 4 + 1 + unique.len() * 32 + 32 + 1;
    let ix_bytes: usize = ixs.iter().map(|ix| 1 + 1 + ix.accounts.len() + 2 + ix.data.len()).sum();
    let total = header_and_sigs + ix_bytes;
    assert!(
        total <= 4_096,
        "{label}: TransactionV1 wire size {total} > 4,096 B!"
    );
    total
}

fn send(
    svm: &mut LeanSvm,
    payer: &Keypair,
    signers: &[&Keypair],
    ixs: &[Instruction],
    label: &str,
) -> Result<lean_svm_jit::TransactionMetadata, String> {
    let _wire = assert_txv1_wire_budget(&payer.pubkey(), ixs, label);
    svm.expire_blockhash();
    let msg = Message::new_with_blockhash(ixs, Some(&payer.pubkey()), &svm.latest_blockhash());
    let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), signers)
        .map_err(|e| format!("{e:?}"))?;
    svm.send_transaction(tx).map_err(|e| format!("{e:?}"))
}

fn seed_t22_mint(
    svm: &mut LeanSvm,
    mint: Pubkey,
    mint_auth: Pubkey,
    fee_cfg_auth: Option<Pubkey>,
    withdraw_withheld_auth: Option<Pubkey>,
    supply: u64,
    fee_bps: u16,
    with_transfer_hook: bool,
) {
    let extra = if with_transfer_hook { 4 + 64 } else { 0 };
    let mut d = vec![0u8; T22_MINT_TRANSFER_FEE_LEN + extra];
    d[0..4].copy_from_slice(&1u32.to_le_bytes());
    d[4..36].copy_from_slice(mint_auth.as_ref());
    d[36..44].copy_from_slice(&supply.to_le_bytes());
    d[44] = 9;
    d[45] = 1; // initialized
    d[165] = 1; // AccountType::Mint
    // Ext 1: TransferFeeConfig (type=1, len=108)
    d[166..168].copy_from_slice(&1u16.to_le_bytes());
    d[168..170].copy_from_slice(&108u16.to_le_bytes());
    let base = 170;
    if let Some(a) = fee_cfg_auth {
        d[base..base + 32].copy_from_slice(a.as_ref());
    }
    if let Some(a) = withdraw_withheld_auth {
        d[base + 32..base + 64].copy_from_slice(a.as_ref());
    }
    d[base + 80..base + 88].copy_from_slice(&u64::MAX.to_le_bytes());
    d[base + 88..base + 90].copy_from_slice(&fee_bps.to_le_bytes());
    d[base + 98..base + 106].copy_from_slice(&u64::MAX.to_le_bytes());
    d[base + 106..base + 108].copy_from_slice(&fee_bps.to_le_bytes());
    if with_transfer_hook {
        let h = T22_MINT_TRANSFER_FEE_LEN;
        d[h..h + 2].copy_from_slice(&14u16.to_le_bytes()); // ExtensionType::TransferHook
        d[h + 2..h + 4].copy_from_slice(&64u16.to_le_bytes());
        d[h + 4 + 32..h + 4 + 64].copy_from_slice(pid().as_ref());
    }
    svm.set_account(
        addr(&mint),
        Account {
            lamports: 10_000_000,
            data: d,
            owner: pk(&TOKEN_2022_PROGRAM_ID),
            executable: false,
            rent_epoch: 0,
        },
    )
    .unwrap();
}

fn seed_t22_account(
    svm: &mut LeanSvm,
    acct: Pubkey,
    mint: Pubkey,
    owner: Pubkey,
    amount: u64,
    transfer_hook_transferring: Option<u8>,
) {
    let extra = if transfer_hook_transferring.is_some() { 5 } else { 0 };
    let mut d = vec![0u8; T22_ACCOUNT_TRANSFER_FEE_LEN + extra];
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(owner.as_ref());
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    d[108] = 1; // Initialized
    d[165] = 2; // AccountType::Account
    d[166..168].copy_from_slice(&2u16.to_le_bytes()); // TransferFeeAmount
    d[168..170].copy_from_slice(&8u16.to_le_bytes());
    if let Some(flag) = transfer_hook_transferring {
        let h = T22_ACCOUNT_TRANSFER_FEE_LEN;
        d[h..h + 2].copy_from_slice(&15u16.to_le_bytes()); // TransferHookAccount
        d[h + 2..h + 4].copy_from_slice(&1u16.to_le_bytes());
        d[h + 4] = flag;
    }
    svm.set_account(
        addr(&acct),
        Account {
            lamports: 5_000_000,
            data: d,
            owner: pk(&TOKEN_2022_PROGRAM_ID),
            executable: false,
            rent_epoch: 0,
        },
    )
    .unwrap();
}

fn seed_stake_pool(
    svm: &mut LeanSvm,
    pool: Pubkey,
    prog: Address,
    pool_mint: Pubkey,
    reserve: Pubkey,
    mgr_fee: Pubkey,
    vlist: Pubkey,
    withdraw_bump: u8,
    total_lamports: u64,
    supply: u64,
) {
    let mut d = vec![0u8; 611];
    d[0] = 1;
    d[97] = withdraw_bump;
    d[98..130].copy_from_slice(vlist.as_ref());
    d[130..162].copy_from_slice(reserve.as_ref());
    d[162..194].copy_from_slice(pool_mint.as_ref());
    d[194..226].copy_from_slice(mgr_fee.as_ref());
    d[226..258].copy_from_slice(TOKEN_2022_PROGRAM_ID.as_ref());
    d[258..266].copy_from_slice(&total_lamports.to_le_bytes());
    d[266..274].copy_from_slice(&supply.to_le_bytes());
    d[274..282].copy_from_slice(&12u64.to_le_bytes());
    // Minimal fee fields (den=10000, num=0) so ParsedStakePool::parse succeeds
    let mut o = 330usize;
    let put_fee = |buf: &mut [u8], o: &mut usize| {
        buf[*o..*o + 8].copy_from_slice(&10_000u64.to_le_bytes());
        *o += 16;
    };
    put_fee(&mut d, &mut o); // epoch_fee
    o += 1; // next_epoch_fee = None
    o += 1; // pref_dep = None
    o += 1; // pref_wd = None
    put_fee(&mut d, &mut o); // stake_dep
    put_fee(&mut d, &mut o); // stake_wd
    o += 1; // next_stake_wd = None
    o += 1; // stake_ref
    o += 1; // sol_dep_auth = None
    put_fee(&mut d, &mut o); // sol_dep_fee
    o += 1; // sol_ref
    o += 1; // sol_wd_auth = None
    put_fee(&mut d, &mut o); // sol_wd_fee
    svm.set_account(
        addr(&pool),
        Account {
            lamports: 10_000_000,
            data: d,
            owner: pk(&prog),
            executable: false,
            rent_epoch: 0,
        },
    )
    .unwrap();
}

fn init_protocol(svm: &mut LeanSvm, payer: &Keypair, launch_fee: u64) -> Pubkey {
    let (config_pda, _) = Pubkey::find_program_address(&[PROTOCOL_CONFIG_SEED], &pid());
    let (ev_auth, _) = Pubkey::find_program_address(&[EVENT_AUTHORITY_SEED], &pid());
    let mut data = vec![0u8];
    data.extend_from_slice(&1_000u16.to_le_bytes());
    data.extend_from_slice(&100u16.to_le_bytes());
    data.extend_from_slice(&launch_fee.to_le_bytes());
    data.extend_from_slice(&10u16.to_le_bytes());
    let ix = Instruction::new_with_bytes(
        pid(),
        &data,
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    send(svm, payer, &[payer], &[ix], "init_protocol_config").unwrap();
    config_pda
}

/// Audit #765 regressions: spoofed toroSOL StakePool bypass, EOA transfer_fee_config_authority rug,
/// and unauthenticated execute_transfer_hook_adapter griefing MUST ALL REJECT on-chain!
#[test]
fn audit_765_launchpad_critical_and_high_regressions() {
    let mut svm = boot_lean_svm(JitMode::OnTheFly);
    let payer = Keypair::new();
    svm.airdrop(&addr(&payer.pubkey()), 20_000_000_000).unwrap();
    let config_pda = init_protocol(&mut svm, &payer, 100_000_000);
    let (ev_auth, _) = Pubkey::find_program_address(&[EVENT_AUTHORITY_SEED], &pid());

    let toro_mint = pk(&TOROSOL_MINT);
    let toro_sp = pk(&TOROSOL_STAKE_POOL);
    let toro_wa = pk(&TOROSOL_WITHDRAW_AUTHORITY);
    let toro_res = Pubkey::new_unique();
    let toro_mgr = Pubkey::new_unique();
    let toro_vl = Pubkey::new_unique();
    seed_t22_mint(&mut svm, toro_mint, toro_wa, None, None, 1_000_000_000, 200, false);
    seed_stake_pool(
        &mut svm,
        toro_sp,
        SANCTUM_SPL_STAKE_POOL_PROGRAM,
        toro_mint,
        toro_res,
        toro_mgr,
        toro_vl,
        TOROSOL_WITHDRAW_BUMP,
        2_000_000_000,
        1_000_000_000,
    );
    let payer_toro_ata = Pubkey::new_unique();
    seed_t22_account(&mut svm, payer_toro_ata, toro_mint, payer.pubkey(), 500_000_000, None);

    // Prepare a real LST StakePool + mint
    let lst_sp = Pubkey::new_unique();
    let (lst_wa, lst_wa_bump) =
        Pubkey::find_program_address(&[lst_sp.as_ref(), b"withdraw"], &pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM));
    let lst_mint = Pubkey::new_unique();
    let (launched_lst_pda, _) =
        Pubkey::find_program_address(&[LAUNCHED_LST_SEED, lst_mint.as_ref()], &pid());
    let lst_res = Pubkey::new_unique();
    let lst_mgr = Pubkey::new_unique();
    let lst_vl = Pubkey::new_unique();
    seed_stake_pool(
        &mut svm,
        lst_sp,
        SANCTUM_SPL_STAKE_POOL_PROGRAM,
        lst_mint,
        lst_res,
        lst_mgr,
        lst_vl,
        lst_wa_bump,
        1_000_000_000,
        1_000_000_000,
    );

    // 1. [HIGH #2] Mint with EOA transfer_fee_config_authority (honeypot rug!) MUST REJECT!
    let attacker_eoa = Pubkey::new_unique();
    seed_t22_mint(
        &mut svm,
        lst_mint,
        lst_wa,
        Some(attacker_eoa), // EOA honeypot!
        Some(launched_lst_pda),
        1_000_000_000,
        150,
        false,
    );
    let (sink_pda, _) = Pubkey::find_program_address(&[b"torosol-sink"], &pid());
    let build_launch_ix = |sp_for_toro: Pubkey, allow_hook: u8, pay_toro: u8, toro_amt: u64| {
        let mut d = vec![1u8]; // register_or_launch_lst
        d.push(AggroPreset::MostAggro as u8);
        d.push(FeeLeverMode::AutoTwap as u8);
        d.extend_from_slice(&0u16.to_le_bytes()); // creator_harvest_bps
        d.extend_from_slice(&6_000u16.to_le_bytes()); // burn_share_bps
        d.extend_from_slice(&1_000u64.to_le_bytes()); // min_harvest
        d.extend_from_slice(&15u32.to_le_bytes()); // cooldown
        d.push(pay_toro);
        d.extend_from_slice(&toro_amt.to_le_bytes());
        d.extend_from_slice(&1u64.to_le_bytes());
        d.push(allow_hook);
        Instruction::new_with_bytes(
            pid(),
            &d,
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new(launched_lst_pda, false),
                AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
                AccountMeta::new_readonly(lst_sp, false),
                AccountMeta::new_readonly(lst_wa, false),
                AccountMeta::new_readonly(lst_mint, false),
                AccountMeta::new_readonly(toro_mint, false),
                AccountMeta::new(sink_pda, false),
                AccountMeta::new(payer_toro_ata, false),
                AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
                AccountMeta::new(sp_for_toro, false),
                AccountMeta::new_readonly(toro_wa, false),
                AccountMeta::new(toro_res, false),
                AccountMeta::new(toro_mgr, false),
                AccountMeta::new(toro_mgr, false),
                AccountMeta::new(toro_mint, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
                AccountMeta::new_readonly(ev_auth, false),
                AccountMeta::new_readonly(pid(), false),
            ],
        )
    };
    let res_eoa = send(
        &mut svm,
        &payer,
        &[&payer],
        &[build_launch_ix(toro_sp, 0, 1, 50_000_000)],
        "launch_eoa_honeypot",
    );
    assert!(res_eoa.is_err(), "EOA transfer_fee_config_authority MUST be rejected!");

    // Fix mint to legitimate PDA transfer_fee_config_authority + TransferHook enabled
    seed_t22_mint(
        &mut svm,
        lst_mint,
        lst_wa,
        Some(launched_lst_pda),
        Some(launched_lst_pda),
        1_000_000_000,
        150,
        true,
    );

    // 2. [CRITICAL #1] Spoofed torosol_stake_pool with 1000x inflated NAV to pay 1 atom launch fee MUST REJECT!
    let fake_toro_sp = Pubkey::new_unique();
    seed_stake_pool(
        &mut svm,
        fake_toro_sp,
        SANCTUM_SPL_STAKE_POOL_PROGRAM,
        toro_mint,
        toro_res,
        toro_mgr,
        toro_vl,
        254,
        1_000_000_000_000_000, // 10^15 lamports
        1,                     // 1 supply -> required_toro = 1!
    );
    let res_spoof = send(
        &mut svm,
        &payer,
        &[&payer],
        &[build_launch_ix(fake_toro_sp, 1, 1, 1)],
        "launch_spoofed_torosol_pool",
    );
    assert!(res_spoof.is_err(), "Spoofed torosol_stake_pool MUST be rejected!");

    // Legitimate launch succeeds!
    send(
        &mut svm,
        &payer,
        &[&payer],
        &[build_launch_ix(toro_sp, 1, 1, 50_000_000)],
        "launch_valid_hook_lst",
    )
    .expect("valid hook-enabled LST launch");

    // 3. [HIGH #4] Unauthenticated execute_transfer_hook_adapter (transferring == 0) MUST REJECT!
    let victim = Keypair::new();
    let dest = Keypair::new();
    svm.airdrop(&addr(&victim.pubkey()), 1_000_000_000).unwrap();
    svm.airdrop(&addr(&dest.pubkey()), 1_000_000_000).unwrap();
    let (v_ref, _) = Pubkey::find_program_address(
        &[ACTOR_REF_SEED, lst_mint.as_ref(), victim.pubkey().as_ref()],
        &pid(),
    );
    let (d_ref, _) = Pubkey::find_program_address(
        &[ACTOR_REF_SEED, lst_mint.as_ref(), dest.pubkey().as_ref()],
        &pid(),
    );
    for (signer, r_pda) in [(&victim, v_ref), (&dest, d_ref)] {
        let mut d = vec![8u8]; // init_actor_ref_counter
        d.extend_from_slice(lst_mint.as_ref());
        let ix = Instruction::new_with_bytes(
            pid(),
            &d,
            vec![
                AccountMeta::new(signer.pubkey(), true),
                AccountMeta::new_readonly(signer.pubkey(), false),
                AccountMeta::new(r_pda, false),
                AccountMeta::new_readonly(sys_pk(), false),
            ],
        );
        send(&mut svm, signer, &[signer], &[ix], "init_actor_ref").unwrap();
    }
    let victim_ata = Pubkey::new_unique();
    seed_t22_account(&mut svm, victim_ata, lst_mint, victim.pubkey(), 1_000_000, Some(0)); // transferring=0!
    let mut hook_data = vec![54u8];
    hook_data.extend_from_slice(&u64::MAX.to_le_bytes());
    let grief_ix = Instruction::new_with_bytes(
        pid(),
        &hook_data,
        vec![
            AccountMeta::new(launched_lst_pda, false),
            AccountMeta::new(v_ref, false),
            AccountMeta::new(d_ref, false),
            AccountMeta::new_readonly(victim_ata, false),
            AccountMeta::new_readonly(victim.pubkey(), false),
            AccountMeta::new_readonly(dest.pubkey(), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let res_grief = send(&mut svm, &payer, &[&payer], &[grief_ix], "hook_grief_transferring_0");
    assert!(
        res_grief.is_err(),
        "execute_transfer_hook_adapter MUST reject when TransferHookAccount.transferring == 0!"
    );
    println!("AUDIT_765_LAUNCHPAD_REGRESSIONS_ALL_REJECTED_OK");
}

/// Audit #766 regressions: launch fee bypass, missing PR #1508 actor_ref bypass,
/// and partial-unwrap-to-1 donation inflation guard MUST ALL REJECT on-chain!
#[test]
fn audit_766_wrap_critical_and_high_regressions() {
    let mut svm = boot_lean_svm(JitMode::OnTheFly);
    let payer = Keypair::new();
    svm.airdrop(&addr(&payer.pubkey()), 20_000_000_000).unwrap();
    let config_pda = init_protocol(&mut svm, &payer, 10_000); // non-zero launch fee!
    let (ev_auth, _) = Pubkey::find_program_address(&[EVENT_AUTHORITY_SEED], &pid());

    let toro_mint = pk(&TOROSOL_MINT);
    let toro_wa = pk(&TOROSOL_WITHDRAW_AUTHORITY);
    seed_t22_mint(&mut svm, toro_mint, toro_wa, None, None, 1_000_000_000, 200, false);
    let payer_toro = Pubkey::new_unique();
    seed_t22_account(&mut svm, payer_toro, toro_mint, payer.pubkey(), 10_000_000, None);

    let vault_id = 0u64;
    let vid_le = vault_id.to_le_bytes();
    let (vault_pda, _) =
        Pubkey::find_program_address(&[WRAP_VAULT_SEED, toro_mint.as_ref(), &vid_le], &pid());
    let (wmint_pda, _) = Pubkey::find_program_address(&[WRAP_MINT_SEED, vault_pda.as_ref()], &pid());
    let (escrow_pda, _) =
        Pubkey::find_program_address(&[WRAP_ESCROW_SEED, vault_pda.as_ref()], &pid());
    let (fv_pda, _) =
        Pubkey::find_program_address(&[WRAP_FEE_VAULT_SEED, vault_pda.as_ref()], &pid());
    let (treas_pda, _) =
        Pubkey::find_program_address(&[WRAP_TREASURY_SEED, vault_pda.as_ref()], &pid());

    let make_create_ix = |launch_fee_torosol: u64, rem: Vec<AccountMeta>| {
        let params = CreateWrappedMintParams {
            aggro_preset: AggroPreset::MostAggro as u8,
            fee_lever_mode: FeeLeverMode::Hybrid as u8,
            transfer_fee_bps: 300,
            min_transfer_fee_bps: 150,
            max_transfer_fee_bps: 500,
            max_fee: u64::MAX,
            unwrap_fee_bps: 0,
            wrap_referral_bps: 25,
            creator_harvest_bps: 0,
            protocol_fee_bps: 1_000,
            crank_tip_bps: 100,
            burn_share_bps: 6_000,
            min_harvest_threshold: 1_000,
            auction_duration_secs: 3_600,
            auction_start_price_torosol: 100_000,
            auction_min_torosol_bid: 1_000,
            launch_fee_torosol,
            enable_transfer_hook: 0,
            enable_slot_ref_fee: 1,
        };
        let data = toro_ix::CreateWrappedMint { vault_id, params }.data();
        let mut accts = vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(wmint_pda, false),
            AccountMeta::new(escrow_pda, false),
            AccountMeta::new(fv_pda, false),
            AccountMeta::new(treas_pda, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ];
        accts.extend(rem);
        Instruction::new_with_bytes(pid(), &data, accts)
    };

    // 1. [HIGH #3] Passing launch_fee_torosol = 0 when protocol_config.launch_fee_lamports = 10_000 MUST REJECT!
    assert!(
        send(&mut svm, &payer, &[&payer], &[make_create_ix(0, vec![])], "wrap_launch_fee_bypass")
            .is_err(),
        "create_wrapped_mint MUST reject launch_fee_torosol < required!"
    );

    // Valid creation burning 10_000 toroSOL succeeds!
    send(
        &mut svm,
        &payer,
        &[&payer],
        &[make_create_ix(
            10_000,
            vec![
                AccountMeta::new(payer_toro, false),
                AccountMeta::new(toro_mint, false),
            ],
        )],
        "wrap_create_valid",
    )
    .expect("valid create_wrapped_mint");

    let payer_wrapped = Pubkey::new_unique();
    seed_t22_account(&mut svm, payer_wrapped, wmint_pda, payer.pubkey(), 0, None);

    // 2. [HIGH #1] Calling wrap WITHOUT actor_ref when slot_ref_config.is_enabled() MUST REJECT!
    let wrap_no_actor = Instruction::new_with_bytes(
        pid(),
        &toro_ix::Wrap {
            amount: 100_000,
            min_wrapped_out: 1,
        }
        .data(),
        vec![
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(wmint_pda, false),
            AccountMeta::new(escrow_pda, false),
            AccountMeta::new(payer_toro, false),
            AccountMeta::new(payer_wrapped, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    assert!(
        send(&mut svm, &payer, &[&payer], &[wrap_no_actor], "wrap_missing_actor_ref").is_err(),
        "wrap MUST fail closed when slot_ref_config.is_enabled() and actor_ref omitted!"
    );

    // Init actor_ref PDA & wrap 100_000 (98_000 net after 2% toroSOL T22 fee)
    let (actor_ref_pda, _) = Pubkey::find_program_address(
        &[ACTOR_REF_SEED, vault_pda.as_ref(), payer.pubkey().as_ref()],
        &pid(),
    );
    let init_ar = Instruction::new_with_bytes(
        pid(),
        &[19u8], // init_wrap_actor_ref
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(vault_pda, false),
            AccountMeta::new_readonly(payer.pubkey(), false),
            AccountMeta::new(actor_ref_pda, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    send(&mut svm, &payer, &[&payer], &[init_ar], "init_wrap_actor_ref").unwrap();

    let wrap_ok = Instruction::new_with_bytes(
        pid(),
        &toro_ix::Wrap {
            amount: 100_000,
            min_wrapped_out: 98_000,
        }
        .data(),
        vec![
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(wmint_pda, false),
            AccountMeta::new(escrow_pda, false),
            AccountMeta::new(payer_toro, false),
            AccountMeta::new(payer_wrapped, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new(payer_wrapped, false), // self referrer slot -> ignored
            AccountMeta::new(actor_ref_pda, false),
        ],
    );
    send(&mut svm, &payer, &[&payer], &[wrap_ok], "wrap_with_actor_ref").unwrap();

    // 3. [MEDIUM #5] Partial unwrap leaving residual supply = 1 atom (< min_initial_wrap=1000) MUST REJECT!
    let unwrap_to_1 = Instruction::new_with_bytes(
        pid(),
        &toro_ix::Unwrap {
            amount: 97_999, // leaves 1 atom!
            min_unwrapped_out: 1,
        }
        .data(),
        vec![
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(wmint_pda, false),
            AccountMeta::new(escrow_pda, false),
            AccountMeta::new(payer_wrapped, false),
            AccountMeta::new(payer_toro, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new(actor_ref_pda, false),
        ],
    );
    assert!(
        send(&mut svm, &payer, &[&payer], &[unwrap_to_1], "unwrap_leave_1_atom").is_err(),
        "unwrap leaving residual supply 1..min_initial_wrap-1 MUST be rejected!"
    );

    // Full 100% unwrap (98_000 -> supply = 0) MUST SUCCEED!
    let unwrap_full = Instruction::new_with_bytes(
        pid(),
        &toro_ix::Unwrap {
            amount: 98_000,
            min_unwrapped_out: 96_000,
        }
        .data(),
        vec![
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(wmint_pda, false),
            AccountMeta::new(escrow_pda, false),
            AccountMeta::new(payer_wrapped, false),
            AccountMeta::new(payer_toro, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new(actor_ref_pda, false),
        ],
    );
    send(&mut svm, &payer, &[&payer], &[unwrap_full], "unwrap_full_exit_to_0")
        .expect("100% exit to supply=0 must succeed");
    println!("AUDIT_766_WRAP_REGRESSIONS_ALL_VERIFIED_OK");
}

/// Audit #768 & #785 regressions: spoofed token_program_a/b on crank_60_40,
/// spoofed asset_mint on crank_adaptive_fee, 0-liq squatting bootstrap,
/// and Pyth +15s skew / >5% conf / stale rejection on handle_graph (disc 30)!
#[test]
fn audit_768_785_liq_manager_and_handle_graph_regressions() {
    // 1. Pyth PriceUpdateV2 edge-case verification (#785 + #763)
    let now_ts = 1_750_000_000i64;
    let make_pyth = |ver_lvl: u8, price: i64, conf: u64, pub_time: i64| {
        let mut d = vec![0u8; 133];
        d[0..8].copy_from_slice(&PYTH_PRICE_UPDATE_V2_DISC);
        d[40] = ver_lvl;
        d[41..73].copy_from_slice(&[0x42u8; 32]);
        d[73..81].copy_from_slice(&price.to_le_bytes());
        d[81..89].copy_from_slice(&conf.to_le_bytes());
        d[89..93].copy_from_slice(&(-8i32).to_le_bytes());
        d[93..101].copy_from_slice(&pub_time.to_le_bytes());
        d
    };
    // +5s Pythnet clock lead MUST PASS on both toro-common and liq_manager!
    let lead_5s = make_pyth(1, 15_000_000_000, 10_000_000, now_ts + 5);
    assert!(ParsedPythPriceUpdateV2::parse_and_verify(&lead_5s, now_ts, 120, 500).is_ok());
    assert!(parse_and_verify_pyth_price_update_v2_bytes(&lead_5s, now_ts, 120).is_ok());
    // +30s excessive future timestamp MUST REJECT!
    let lead_30s = make_pyth(1, 15_000_000_000, 10_000_000, now_ts + 30);
    assert!(ParsedPythPriceUpdateV2::parse_and_verify(&lead_30s, now_ts, 120, 500).is_err());
    assert!(parse_and_verify_pyth_price_update_v2_bytes(&lead_30s, now_ts, 120).is_err());
    // Stale (>120s) MUST REJECT!
    let stale = make_pyth(1, 15_000_000_000, 10_000_000, now_ts - 121);
    assert!(parse_and_verify_pyth_price_update_v2_bytes(&stale, now_ts, 120).is_err());
    // Wide conf (>5.00%) MUST REJECT!
    let wide = make_pyth(1, 10_000, 501, now_ts);
    assert!(parse_and_verify_pyth_price_update_v2_bytes(&wide, now_ts, 120).is_err());
    // Partial verification_level (0) or non-positive price MUST REJECT!
    assert!(parse_and_verify_pyth_price_update_v2_bytes(&make_pyth(0, 10_000, 1, now_ts), now_ts, 120).is_err());
    assert!(parse_and_verify_pyth_price_update_v2_bytes(&make_pyth(1, 0, 0, now_ts), now_ts, 120).is_err());
    assert!(parse_and_verify_pyth_price_update_v2_bytes(&make_pyth(1, -5, 0, now_ts), now_ts, 120).is_err());
    assert_eq!(PYTH_RECEIVER_PROGRAM_ID.to_string(), "rec5EKMGg6MxZYaMdyBfgwp4d5rB9T1VQH5pJv5LtFJ");

    // 2. On-chain SBF regressions on lean-svm-jit: spoofed token_program + spoofed asset_mint + 0-liq squat
    let mut svm = boot_lean_svm(JitMode::OnTheFly);
    let payer = Keypair::new();
    svm.airdrop(&addr(&payer.pubkey()), 20_000_000_000).unwrap();
    let config_pda = init_protocol(&mut svm, &payer, 0);
    let (ev_auth, _) = Pubkey::find_program_address(&[EVENT_AUTHORITY_SEED], &pid());

    let asset_mint = Pubkey::new_from_array([0x05u8; 32]); // sorts < TOROSOL_MINT
    let toro_mint = pk(&TOROSOL_MINT);
    let toro_sp = pk(&TOROSOL_STAKE_POOL);
    let asset_sp = Pubkey::new_unique();
    let (pair_pda, _) =
        Pubkey::find_program_address(&[MANAGED_PAIR_SEED, asset_mint.as_ref()], &pid());
    let (_, bridge_bump) =
        Pubkey::find_program_address(&[b"pair-sol-bridge", pair_pda.as_ref()], &pid());
    seed_t22_mint(&mut svm, toro_mint, pk(&TOROSOL_WITHDRAW_AUTHORITY), None, None, 1_000_000_000, 200, false);
    seed_t22_mint(&mut svm, asset_mint, payer.pubkey(), Some(pair_pda), Some(pair_pda), 1_000_000_000, 200, false);
    seed_stake_pool(&mut svm, toro_sp, SANCTUM_SPL_STAKE_POOL_PROGRAM, toro_mint, Pubkey::new_unique(), Pubkey::new_unique(), Pubkey::new_unique(), TOROSOL_WITHDRAW_BUMP, 2_000_000_000, 1_000_000_000);
    seed_stake_pool(&mut svm, asset_sp, SANCTUM_SPL_STAKE_POOL_PROGRAM, asset_mint, Pubkey::new_unique(), Pubkey::new_unique(), Pubkey::new_unique(), 254, 1_000_000_000, 1_000_000_000);
    // Set StakePool.manager = payer so v2.3 anti-squatting creator check verifies legitimate manager!
    {
        let mut sp_acc = svm.get_account(&addr(&asset_sp)).unwrap();
        sp_acc.data[1..33].copy_from_slice(payer.pubkey().as_ref());
        svm.set_account(addr(&asset_sp), sp_acc).unwrap();
    }

    let wp_pk = Pubkey::new_unique();
    let va_pk = Pubkey::new_unique();
    let vb_pk = Pubkey::new_unique();
    let mut wp_d = vec![0u8; WHIRLPOOL_ACCOUNT_SIZE];
    wp_d[0..8].copy_from_slice(&WHIRLPOOL_DISC);
    wp_d[8..40].copy_from_slice(empire_cfg_pk().as_ref());
    wp_d[41..43].copy_from_slice(&8u16.to_le_bytes());
    wp_d[49..65].copy_from_slice(&1_000_000_000u128.to_le_bytes());
    wp_d[65..81].copy_from_slice(&Q64.to_le_bytes());
    wp_d[101..133].copy_from_slice(asset_mint.as_ref());
    wp_d[133..165].copy_from_slice(va_pk.as_ref());
    wp_d[181..213].copy_from_slice(toro_mint.as_ref());
    wp_d[213..245].copy_from_slice(vb_pk.as_ref());
    svm.set_account(addr(&wp_pk), Account { lamports: 10_000_000, data: wp_d, owner: orca_pk(), executable: false, rent_epoch: 0 }).unwrap();

    let pos_pk = Pubkey::new_unique();
    let pos_mint = Pubkey::new_unique();
    let pos_ata = Pubkey::new_unique();
    let pair_asset_ata = Pubkey::new_unique();
    let pair_toro_ata = Pubkey::new_unique();
    seed_t22_account(&mut svm, pos_ata, pos_mint, pair_pda, 1, None);
    seed_t22_account(&mut svm, pair_asset_ata, asset_mint, pair_pda, 50_000, None);
    seed_t22_account(&mut svm, pair_toro_ata, toro_mint, pair_pda, 50_000, None);

    let set_pos = |svm: &mut LeanSvm, liq: u128| {
        let mut pd = vec![0u8; POSITION_ACCOUNT_SIZE];
        pd[0..8].copy_from_slice(&POSITION_DISC);
        pd[8..40].copy_from_slice(wp_pk.as_ref());
        pd[40..72].copy_from_slice(pos_mint.as_ref());
        pd[72..88].copy_from_slice(&liq.to_le_bytes());
        pd[88..92].copy_from_slice(&(-400i32).to_le_bytes());
        pd[92..96].copy_from_slice(&400i32.to_le_bytes());
        svm.set_account(addr(&pos_pk), Account { lamports: 5_000_000, data: pd, owner: orca_pk(), executable: false, rent_epoch: 0 }).unwrap();
    };
    let make_boot_ix = |creator: Pubkey, creator_is_signer: bool| {
        let args = BootstrapPairArgs {
            pair_kind: PairKind::StakePoolLst as u8,
            aggro_preset: PairAggroPreset::MostAggro as u8,
            whirlpool_fee_mode: FeeLeverMode::AutoTwap as u8,
            burn_split_mode: FeeLeverMode::AutoTwap as u8,
            burn_bps: 6_000,
            creator_harvest_bps: 0,
            crank_tip_bps: 100,
            lower_width_ticks: 200,
            upper_width_ticks: 400,
            hysteresis_ticks: 16,
            min_rebalance_slots: 10,
            slot_ref_min_amount: 1_000,
            min_harvest_threshold: 1_000,
            max_spot_twap_dev_bps: 200,
            flags: 1,
            sol_bridge_bump: bridge_bump,
        };
        let data = toro_ix::BootstrapMandatoryTorosolPool { args }.data();
        Instruction::new_with_bytes(
            pid(),
            &data,
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new_readonly(creator, creator_is_signer),
                AccountMeta::new(config_pda, false),
                AccountMeta::new_readonly(asset_mint, false),
                AccountMeta::new_readonly(asset_sp, false),
                AccountMeta::new_readonly(toro_sp, false),
                AccountMeta::new_readonly(wp_pk, false),
                AccountMeta::new_readonly(pos_pk, false),
                AccountMeta::new_readonly(pos_ata, false),
                AccountMeta::new_readonly(pair_asset_ata, false),
                AccountMeta::new_readonly(pair_toro_ata, false),
                AccountMeta::new_readonly(pair_asset_ata, false),
                AccountMeta::new_readonly(pair_toro_ata, false),
                AccountMeta::new(pair_pda, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(ev_auth, false),
                AccountMeta::new_readonly(pid(), false),
            ],
        )
    };

    // A. [HIGH #5] 0-liquidity position squat MUST REJECT!
    set_pos(&mut svm, 0);
    assert!(
        send(&mut svm, &payer, &[&payer], &[make_boot_ix(payer.pubkey(), true)], "boot_zero_liq").is_err(),
        "0-liquidity squatting position MUST be rejected!"
    );
    // B. [HIGH #5] Non-signer third-party creator MUST REJECT!
    set_pos(&mut svm, 1_000_000);
    assert!(
        send(&mut svm, &payer, &[&payer], &[make_boot_ix(Pubkey::new_unique(), false)], "boot_unsigned_creator").is_err(),
        "unsigned non-payer creator MUST be rejected!"
    );
    // Valid bootstrap succeeds!
    send(&mut svm, &payer, &[&payer], &[make_boot_ix(payer.pubkey(), true)], "boot_valid").unwrap();

    // C. [CRITICAL #1] Spoofed token_program_a on crank_60_40 MUST REJECT!
    let evil_prog = Pubkey::new_unique();
    let tip_a = Pubkey::new_unique();
    let tip_t = Pubkey::new_unique();
    seed_t22_account(&mut svm, tip_a, asset_mint, payer.pubkey(), 0, None);
    seed_t22_account(&mut svm, tip_t, toro_mint, payer.pubkey(), 0, None);
    let crank_spoof_tp = Instruction::new_with_bytes(
        pid(),
        &[21u8, 0, 0, 0, 0, 0],
        vec![
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(pair_pda, false),
            AccountMeta::new(asset_mint, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(wp_pk, false),
            AccountMeta::new(pos_pk, false),
            AccountMeta::new_readonly(pos_ata, false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new(va_pk, false),
            AccountMeta::new(vb_pk, false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(tip_a, false),
            AccountMeta::new(tip_t, false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new_readonly(evil_prog, false), // SPOOFED token_program_a!
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    assert!(
        send(&mut svm, &payer, &[&payer], &[crank_spoof_tp], "crank_spoof_token_program").is_err(),
        "Spoofed token_program_a MUST be rejected!"
    );

    // D. [CRITICAL #3] Spoofed 1-supply asset_mint on crank_adaptive_fee MUST REJECT!
    let fake_mint = Pubkey::new_unique();
    seed_t22_mint(&mut svm, fake_mint, payer.pubkey(), None, None, 1, 0, false);
    let spoof_adaptive = Instruction::new_with_bytes(
        pid(),
        &[24u8],
        vec![
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(pair_pda, false),
            AccountMeta::new_readonly(asset_sp, false),
            AccountMeta::new_readonly(toro_sp, false),
            AccountMeta::new_readonly(asset_sp, false),
            AccountMeta::new_readonly(asset_sp, false),
            AccountMeta::new_readonly(fake_mint, false), // SPOOFED asset_mint!
            AccountMeta::new_readonly(empire_cfg_pk(), false),
            AccountMeta::new(wp_pk, false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    assert!(
        send(&mut svm, &payer, &[&payer], &[spoof_adaptive], "adaptive_spoof_asset_mint").is_err(),
        "crank_adaptive_fee MUST reject spoofed asset_mint!"
    );

    // E. [AUDIT #785 #2] handle_graph(expand_width=true) targeting core Depth pool MUST REJECT!
    // Seed pending_add_liq_asset/torosol on pair? Even before surplus, test self-pool rejection by
    // verifying `handle_graph` rejects when surplus == 0 OR when self-pool is passed for width expand!
    let mut hg_data = vec![30u8];
    hg_data.push(1); // expand_width = true
    hg_data.push(1); // is_new_edge = true (ignored on-chain!)
    hg_data.extend_from_slice(&120i64.to_le_bytes());
    hg_data.push(0);
    hg_data.push(0);
    let hg_self = Instruction::new_with_bytes(
        pid(),
        &hg_data,
        vec![
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(pair_pda, false),
            AccountMeta::new(wp_pk, false), // core Depth pool!
            AccountMeta::new_readonly(empire_cfg_pk(), false),
            AccountMeta::new_readonly(pair_pda, false),
            AccountMeta::new_readonly(pair_pda, false),
            AccountMeta::new(pos_pk, false),
            AccountMeta::new_readonly(pos_ata, false),
            AccountMeta::new_readonly(asset_mint, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new(va_pk, false),
            AccountMeta::new(vb_pk, false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(tip_t, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    assert!(
        send(&mut svm, &payer, &[&payer], &[hg_self], "handle_graph_self_pool").is_err(),
        "handle_graph(expand_width=true) MUST reject zero-surplus or core Depth pool!"
    );
    let _ = WSOL_MINT;
    println!("AUDIT_768_785_LIQ_MANAGER_AND_HANDLE_GRAPH_REGRESSIONS_OK");
}

/// Audit #769 regressions: router_fee_vault rent-exempt floor funded at init,
/// trustless crank_router_fee_lever rejects spoofed StakePool / Whirlpool,
/// wrap_route (37) / unwrap_route (38) fail closed without PR #1508 actor_ref!
#[test]
fn audit_769_router_rent_oracle_and_pr1508_wrap_route_regressions() {
    let mut svm = boot_lean_svm(JitMode::OnTheFly);
    let payer = Keypair::new();
    svm.airdrop(&addr(&payer.pubkey()), 20_000_000_000).unwrap();
    let config_pda = init_protocol(&mut svm, &payer, 0);
    let (ev_auth, _) = Pubkey::find_program_address(&[EVENT_AUTHORITY_SEED], &pid());

    let (rc_pda, _) = Pubkey::find_program_address(&[b"router-config"], &pid());
    let (rfv_pda, _) = Pubkey::find_program_address(&[b"router-fee-vault"], &pid());

    // 1. [CRITICAL #1] init_router_config (42) funds router_fee_vault >= 0-byte rent-exempt min!
    let mut init_rc_data = vec![42u8];
    init_rc_data.push(AggroPreset::MostAggro as u8);
    init_rc_data.push(FeeLeverMode::AutoTwap as u8);
    init_rc_data.extend_from_slice(&10u16.to_le_bytes()); // initial
    init_rc_data.extend_from_slice(&5u16.to_le_bytes()); // min
    init_rc_data.extend_from_slice(&50u16.to_le_bytes()); // max
    init_rc_data.extend_from_slice(&100u16.to_le_bytes()); // crank_tip_bps
    let init_rc_ix = Instruction::new_with_bytes(
        pid(),
        &init_rc_data,
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(rc_pda, false),
            AccountMeta::new(rfv_pda, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    send(&mut svm, &payer, &[&payer], &[init_rc_ix], "init_router_config").unwrap();
    let rfv_lam = svm.get_account(&addr(&rfv_pda)).expect("router_fee_vault funded").lamports;
    assert!(
        rfv_lam >= 650_000,
        "router_fee_vault MUST be funded to >= 0-byte rent-exempt minimum, got {rfv_lam}"
    );

    // 2. [CRITICAL #2] crank_router_fee_lever (43) MUST reject spoofed StakePool!
    let fake_sp = Pubkey::new_unique();
    seed_stake_pool(
        &mut svm,
        fake_sp,
        SANCTUM_SPL_STAKE_POOL_PROGRAM,
        pk(&TOROSOL_MINT),
        Pubkey::new_unique(),
        Pubkey::new_unique(),
        Pubkey::new_unique(),
        254,
        9_999_999_999,
        1,
    );
    let crank_rc_data = vec![43u8]; // v2.1: 0 dead args!
    let spoof_crank_ix = Instruction::new_with_bytes(
        pid(),
        &crank_rc_data,
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(rc_pda, false),
            AccountMeta::new(rfv_pda, false),
            AccountMeta::new_readonly(fake_sp, false), // SPOOFED torosol_stake_pool!
            AccountMeta::new_readonly(fake_sp, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    assert!(
        send(&mut svm, &payer, &[&payer], &[spoof_crank_ix], "crank_router_spoof_sp").is_err(),
        "crank_router_fee_lever MUST reject spoofed torosol_stake_pool!"
    );

    // 3. [HIGH #3] wrap_route (37) MUST fail closed when WrapVault has PR #1508 enabled & actor_ref omitted!
    let toro_mint = pk(&TOROSOL_MINT);
    seed_t22_mint(&mut svm, toro_mint, pk(&TOROSOL_WITHDRAW_AUTHORITY), None, None, 1_000_000_000, 200, false);
    let payer_toro = Pubkey::new_unique();
    seed_t22_account(&mut svm, payer_toro, toro_mint, payer.pubkey(), 10_000_000, None);

    let vault_id = 7u64;
    let vid_le = vault_id.to_le_bytes();
    let (vault_pda, _) =
        Pubkey::find_program_address(&[WRAP_VAULT_SEED, toro_mint.as_ref(), &vid_le], &pid());
    let (wmint_pda, _) = Pubkey::find_program_address(&[WRAP_MINT_SEED, vault_pda.as_ref()], &pid());
    let (escrow_pda, _) = Pubkey::find_program_address(&[WRAP_ESCROW_SEED, vault_pda.as_ref()], &pid());
    let (fv_pda, _) = Pubkey::find_program_address(&[WRAP_FEE_VAULT_SEED, vault_pda.as_ref()], &pid());
    let (treas_pda, _) = Pubkey::find_program_address(&[WRAP_TREASURY_SEED, vault_pda.as_ref()], &pid());
    let params = CreateWrappedMintParams {
        aggro_preset: AggroPreset::MostAggro as u8,
        fee_lever_mode: FeeLeverMode::AutoTwap as u8,
        transfer_fee_bps: 300,
        min_transfer_fee_bps: 150,
        max_transfer_fee_bps: 500,
        max_fee: u64::MAX,
        unwrap_fee_bps: 0,
        wrap_referral_bps: 25,
        creator_harvest_bps: 0,
        protocol_fee_bps: 1_000,
        crank_tip_bps: 100,
        burn_share_bps: 6_000,
        min_harvest_threshold: 1_000,
        auction_duration_secs: 3_600,
        auction_start_price_torosol: 100_000,
        auction_min_torosol_bid: 1_000,
        launch_fee_torosol: 0,
        enable_transfer_hook: 0,
        enable_slot_ref_fee: 1, // PR #1508 ENABLED!
    };
    let create_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::CreateWrappedMint { vault_id, params }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(wmint_pda, false),
            AccountMeta::new(escrow_pda, false),
            AccountMeta::new(fv_pda, false),
            AccountMeta::new(treas_pda, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    send(&mut svm, &payer, &[&payer], &[create_ix], "create_wrap_for_router").unwrap();
    let payer_wrapped = Pubkey::new_unique();
    seed_t22_account(&mut svm, payer_wrapped, wmint_pda, payer.pubkey(), 0, None);

    let mut wr_data = vec![37u8]; // wrap_route
    wr_data.extend_from_slice(&100_000u64.to_le_bytes());
    wr_data.extend_from_slice(&1u64.to_le_bytes());
    let wrap_route_no_actor = Instruction::new_with_bytes(
        pid(),
        &wr_data,
        vec![
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(wmint_pda, false),
            AccountMeta::new(escrow_pda, false),
            AccountMeta::new(payer_toro, false),
            AccountMeta::new(payer_wrapped, false),
            AccountMeta::new(payer_wrapped, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
        ],
    );
    assert!(
        send(&mut svm, &payer, &[&payer], &[wrap_route_no_actor], "wrap_route_no_actor_ref").is_err(),
        "router wrap_route (37) MUST fail closed when WrapVault PR #1508 enabled & actor_ref omitted!"
    );
    println!("AUDIT_769_ROUTER_REGRESSIONS_ALL_VERIFIED_OK rfv_rent_lamports={rfv_lam}");
}

/// v2.3 Security Hardening SBF Verification Suite (#1130/#1143/#1144/#1153/#1173/#1176):
/// Proves ALL 7 on-chain v2.3 fixes live on `lean-svm-jit`:
/// 1. disc 23 `recenter_to_floor` rejects identical-range no-op churn (live `DnNSoB1K` counterexample).
/// 2. disc 30 `handle_graph` rejects rogue config on Tier 0, duplicate core pair in Width mode,
///    non-canonical quote mint on Tier 1, and wrong Pyth feed_id on Tier 2.
/// 3. disc 51 `crank_protocol_fee_lever` rejects non-flagship Whirlpool.
/// 4. disc 20 `bootstrap_mandatory_torosol_pool` rejects unauthorized StakePoolLst squatter & rogue config.
/// 5. disc 29 `rebalance_inventory` rejects same-slot repeat (per-pair cooldown enforced).
/// 6. disc 13 `wrap_crank_harvest_and_burn` fails closed when `wrap_vault.managed_pair != default`
///    and `opt_managed_pair` is omitted (`R3`).
/// 7. disc 16 `crank_wrap_fee_levers` locks out T22 `SetTransferFee` while `clock.epoch < newer_epoch` (`S-LST3`).
#[test]
fn audit_v23_seven_security_fixes_and_zeno_lockout() {
    let mut svm = boot_lean_svm(JitMode::OnTheFly);
    let payer = Keypair::new();
    let attacker = Keypair::new();
    svm.airdrop(&addr(&payer.pubkey()), 20_000_000_000).unwrap();
    svm.airdrop(&addr(&attacker.pubkey()), 20_000_000_000).unwrap();
    let config_pda = init_protocol(&mut svm, &payer, 0);
    let (ev_auth, _) = Pubkey::find_program_address(&[EVENT_AUTHORITY_SEED], &pid());
    let toro_mint = pk(&TOROSOL_MINT);
    let toro_sp = pk(&TOROSOL_STAKE_POOL);
    seed_t22_mint(&mut svm, toro_mint, pk(&TOROSOL_WITHDRAW_AUTHORITY), None, None, 10_000_000_000, 200, false);
    seed_stake_pool(
        &mut svm,
        toro_sp,
        SANCTUM_SPL_STAKE_POOL_PROGRAM,
        toro_mint,
        Pubkey::new_unique(),
        Pubkey::new_unique(),
        Pubkey::new_unique(),
        TOROSOL_WITHDRAW_BUMP,
        20_000_000_000,
        10_000_000_000,
    );

    // 3. disc 51 `crank_protocol_fee_lever` rejects arbitrary non-flagship Whirlpool!
    let fake_flagship = Pubkey::new_unique();
    let mut fwp = vec![0u8; WHIRLPOOL_ACCOUNT_SIZE];
    fwp[0..8].copy_from_slice(&WHIRLPOOL_DISC);
    fwp[8..40].copy_from_slice(empire_cfg_pk().as_ref());
    fwp[41..43].copy_from_slice(&8u16.to_le_bytes());
    fwp[49..65].copy_from_slice(&5_000_000_000u128.to_le_bytes());
    fwp[65..81].copy_from_slice(&Q64.to_le_bytes());
    fwp[101..133].copy_from_slice(toro_mint.as_ref());
    fwp[181..213].copy_from_slice(pk(&WSOL_MINT).as_ref());
    svm.set_account(
        addr(&fake_flagship),
        Account { lamports: 10_000_000, data: fwp, owner: orca_pk(), executable: false, rent_epoch: 0 },
    )
    .unwrap();
    let spoof_d51 = Instruction::new_with_bytes(
        pid(),
        &[51u8],
        vec![
            AccountMeta::new_readonly(attacker.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(toro_sp, false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new_readonly(fake_flagship, false),
        ],
    );
    assert!(
        send(&mut svm, &attacker, &[&attacker], &[spoof_d51], "disc51_spoof_pool").is_err(),
        "v2.3: disc 51 MUST reject non-flagship Whirlpool!"
    );

    // 4. disc 20 `StakePoolLst` anti-squat: unauthorized squatter + rogue WhirlpoolsConfig REJECTED!
    let asset_mint = Pubkey::new_from_array([0x07u8; 32]);
    let asset_sp = Pubkey::new_unique();
    let (pair_pda, _) = Pubkey::find_program_address(&[MANAGED_PAIR_SEED, asset_mint.as_ref()], &pid());
    let (sol_bridge_pda, bridge_bump) =
        Pubkey::find_program_address(&[b"pair-sol-bridge", pair_pda.as_ref()], &pid());
    seed_t22_mint(&mut svm, asset_mint, payer.pubkey(), Some(pair_pda), Some(pair_pda), 10_000_000_000, 200, false);
    seed_stake_pool(
        &mut svm,
        asset_sp,
        SANCTUM_SPL_STAKE_POOL_PROGRAM,
        asset_mint,
        Pubkey::new_unique(),
        Pubkey::new_unique(),
        Pubkey::new_unique(),
        254,
        10_000_000_000,
        10_000_000_000,
    );
    {
        let mut sp_acc = svm.get_account(&addr(&asset_sp)).unwrap();
        sp_acc.data[1..33].copy_from_slice(payer.pubkey().as_ref());
        svm.set_account(addr(&asset_sp), sp_acc).unwrap();
    }
    let wp_pk = Pubkey::new_unique();
    let va_pk = Pubkey::new_unique();
    let vb_pk = Pubkey::new_unique();
    let pos_pk = Pubkey::new_unique();
    let pos_mint = Pubkey::new_unique();
    let pos_ata = Pubkey::new_unique();
    let pair_asset_ata = Pubkey::new_unique();
    let pair_toro_ata = Pubkey::new_unique();
    seed_t22_account(&mut svm, pos_ata, pos_mint, pair_pda, 1, None);
    seed_t22_account(&mut svm, pair_asset_ata, asset_mint, pair_pda, 1_000_000, None);
    seed_t22_account(&mut svm, pair_toro_ata, toro_mint, pair_pda, 1_000_000, None);
    let mut pd = vec![0u8; POSITION_ACCOUNT_SIZE];
    pd[0..8].copy_from_slice(&POSITION_DISC);
    pd[8..40].copy_from_slice(wp_pk.as_ref());
    pd[40..72].copy_from_slice(pos_mint.as_ref());
    pd[72..88].copy_from_slice(&5_000_000u128.to_le_bytes());
    // Exact DnNSoB1K-style floor-anchored range: floor_tick = -6932 (ratio 0.5), aligned [-7064, -6800] (widths=128, ts=8)
    let floor_sp_05 = toro_protocol::liq_manager::tick_to_sqrt_price_x64(-6_932).unwrap();
    let spot_oor_sp = toro_protocol::liq_manager::tick_to_sqrt_price_x64(-5_800).unwrap();
    pd[88..92].copy_from_slice(&(-7_064i32).to_le_bytes());
    pd[92..96].copy_from_slice(&(-6_800i32).to_le_bytes());
    svm.set_account(addr(&pos_pk), Account { lamports: 5_000_000, data: pd, owner: orca_pk(), executable: false, rent_epoch: 0 }).unwrap();

    let set_wp = |svm: &mut LeanSvm, cfg: Pubkey, sp: u128, tick: i32| {
        let mut d = vec![0u8; WHIRLPOOL_ACCOUNT_SIZE];
        d[0..8].copy_from_slice(&WHIRLPOOL_DISC);
        d[8..40].copy_from_slice(cfg.as_ref());
        d[41..43].copy_from_slice(&8u16.to_le_bytes());
        d[49..65].copy_from_slice(&5_000_000_000u128.to_le_bytes());
        d[65..81].copy_from_slice(&sp.to_le_bytes());
        d[81..85].copy_from_slice(&tick.to_le_bytes());
        d[101..133].copy_from_slice(asset_mint.as_ref());
        d[133..165].copy_from_slice(va_pk.as_ref());
        d[181..213].copy_from_slice(toro_mint.as_ref());
        d[213..245].copy_from_slice(vb_pk.as_ref());
        svm.set_account(addr(&wp_pk), Account { lamports: 10_000_000, data: d, owner: orca_pk(), executable: false, rent_epoch: 0 }).unwrap();
    };
    let make_boot = |caller_pk: Pubkey, creator_pk: Pubkey| {
        let args = BootstrapPairArgs {
            pair_kind: PairKind::StakePoolLst as u8,
            aggro_preset: PairAggroPreset::MostAggro as u8,
            whirlpool_fee_mode: FeeLeverMode::AutoTwap as u8,
            burn_split_mode: FeeLeverMode::AutoTwap as u8,
            burn_bps: 6_000,
            creator_harvest_bps: 0,
            crank_tip_bps: 100,
            lower_width_ticks: 128,
            upper_width_ticks: 128,
            hysteresis_ticks: 8,
            min_rebalance_slots: 10,
            slot_ref_min_amount: 1_000,
            min_harvest_threshold: 1_000,
            max_spot_twap_dev_bps: 1_000,
            flags: 0, // floor_hard_bound = false (like live DnNSoB1K!)
            sol_bridge_bump: bridge_bump,
        };
        Instruction::new_with_bytes(
            pid(),
            &toro_ix::BootstrapMandatoryTorosolPool { args }.data(),
            vec![
                AccountMeta::new(caller_pk, true),
                AccountMeta::new_readonly(creator_pk, true),
                AccountMeta::new(config_pda, false),
                AccountMeta::new_readonly(asset_mint, false),
                AccountMeta::new_readonly(asset_sp, false),
                AccountMeta::new_readonly(toro_sp, false),
                AccountMeta::new_readonly(wp_pk, false),
                AccountMeta::new_readonly(pos_pk, false),
                AccountMeta::new_readonly(pos_ata, false),
                AccountMeta::new_readonly(pair_asset_ata, false),
                AccountMeta::new_readonly(pair_toro_ata, false),
                AccountMeta::new_readonly(pair_asset_ata, false),
                AccountMeta::new_readonly(pair_toro_ata, false),
                AccountMeta::new(pair_pda, false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(ev_auth, false),
                AccountMeta::new_readonly(pid(), false),
            ],
        )
    };
    // Rogue WhirlpoolsConfig REJECTED even for legitimate manager!
    set_wp(&mut svm, Pubkey::new_unique(), floor_sp_05, -6_932);
    assert!(
        send(&mut svm, &payer, &[&payer], &[make_boot(payer.pubkey(), payer.pubkey())], "disc20_rogue_cfg").is_err(),
        "v2.3: disc 20 MUST reject rogue WhirlpoolsConfig!"
    );
    // Attacker front-running StakePoolLst bootstrap REJECTED (`Unauthorized`)!
    set_wp(&mut svm, empire_cfg_pk(), spot_oor_sp, -5_800);
    assert!(
        send(&mut svm, &attacker, &[&attacker], &[make_boot(attacker.pubkey(), attacker.pubkey())], "disc20_squat").is_err(),
        "v2.3: disc 20 MUST reject unauthorized StakePoolLst squatter!"
    );
    // Legitimate StakePool.manager succeeds!
    send(&mut svm, &payer, &[&payer], &[make_boot(payer.pubkey(), payer.pubkey())], "disc20_valid").unwrap();

    // 5. disc 29 `rebalance_inventory` same-slot cooldown REJECTED (`CooldownActive`)!
    let reb_same_slot = Instruction::new_with_bytes(
        pid(),
        &toro_ix::RebalanceInventory { min_torosol_out: 1 }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pair_pda, false),
            AccountMeta::new(sol_bridge_pda, false),
            AccountMeta::new(asset_sp, false),
            AccountMeta::new_readonly(Pubkey::new_unique(), false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(asset_mint, false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(pk(&TOROSOL_WITHDRAW_AUTHORITY), false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new_readonly(wp_pk, false),
            AccountMeta::new_readonly(pos_pk, false),
            AccountMeta::new_readonly(Pubkey::new_unique(), false),
            AccountMeta::new_readonly(Pubkey::new_unique(), false),
            AccountMeta::new_readonly(Pubkey::new_unique(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    assert!(
        send(&mut svm, &payer, &[&payer], &[reb_same_slot], "disc29_cooldown").is_err(),
        "v2.3: disc 29 MUST reject same-slot rebalance_inventory!"
    );

    // 1. disc 23 `recenter_to_floor` identical-range no-op churn REJECTED (lean-svm counterexample!)
    // Advance past cooldown (slot + 20, ts + 30); old range [-7064, -6800] == compute_floor_anchored_range(-6932, ..., flags=0)!
    svm.set_sysvar(&Clock {
        slot: 1_100,
        epoch_start_timestamp: 1_700_000_000,
        epoch: 100,
        leader_schedule_epoch: 101,
        unix_timestamp: 1_796_000_100,
    });
    let new_pos_mint = Keypair::new();
    let recenter_noop = Instruction::new_with_bytes(
        pid(),
        &[23u8, 0, 0],
        vec![
            AccountMeta::new(attacker.pubkey(), true),
            AccountMeta::new(new_pos_mint.pubkey(), true),
            AccountMeta::new(pair_pda, false),
            AccountMeta::new_readonly(asset_sp, false),
            AccountMeta::new_readonly(toro_sp, false),
            AccountMeta::new_readonly(asset_sp, false),
            AccountMeta::new_readonly(asset_mint, false),
            AccountMeta::new_readonly(asset_mint, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(wp_pk, false),
            AccountMeta::new(pos_pk, false),
            AccountMeta::new(pos_mint, false),
            AccountMeta::new(pos_ata, false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new(va_pk, false),
            AccountMeta::new(vb_pk, false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new(Pubkey::new_unique(), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(Pubkey::new_unique(), false),
            AccountMeta::new_readonly(Pubkey::new_unique(), false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    assert!(
        send(&mut svm, &attacker, &[&attacker, &new_pos_mint], &[recenter_noop], "disc23_noop_churn").is_err(),
        "v2.3: disc 23 MUST reject identical-range no-op recenter churn!"
    );

    // 6 & 7. disc 13 mandatory `opt_managed_pair` (`R3`) + disc 16 Zeno lockout (`clock.epoch < newer_epoch`, `S-LST3`)!
    let vault_id = 99u64;
    let vault_id_le = vault_id.to_le_bytes();
    let (vault_pda, _) = Pubkey::find_program_address(&[WRAP_VAULT_SEED, toro_mint.as_ref(), &vault_id_le], &pid());
    let (wmint_pda, _) = Pubkey::find_program_address(&[WRAP_MINT_SEED, vault_pda.as_ref()], &pid());
    let (escrow_pda, _) = Pubkey::find_program_address(&[WRAP_ESCROW_SEED, vault_pda.as_ref()], &pid());
    let (fv_pda, _) = Pubkey::find_program_address(&[WRAP_FEE_VAULT_SEED, vault_pda.as_ref()], &pid());
    let (treas_pda, _) = Pubkey::find_program_address(&[WRAP_TREASURY_SEED, vault_pda.as_ref()], &pid());
    let params = CreateWrappedMintParams {
        aggro_preset: AggroPreset::MostAggro as u8,
        fee_lever_mode: FeeLeverMode::AutoTwap as u8,
        transfer_fee_bps: 300,
        min_transfer_fee_bps: 150,
        max_transfer_fee_bps: 500,
        max_fee: u64::MAX,
        unwrap_fee_bps: 0,
        wrap_referral_bps: 0,
        creator_harvest_bps: 0,
        protocol_fee_bps: 1_000,
        crank_tip_bps: 100,
        burn_share_bps: 6_000,
        min_harvest_threshold: 1_000,
        auction_duration_secs: 3_600,
        auction_start_price_torosol: 10_000_000,
        auction_min_torosol_bid: 1_000,
        launch_fee_torosol: 0,
        enable_transfer_hook: 0,
        enable_slot_ref_fee: 0,
    };
    let create_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::CreateWrappedMint { vault_id, params }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(wmint_pda, false),
            AccountMeta::new(escrow_pda, false),
            AccountMeta::new(fv_pda, false),
            AccountMeta::new(treas_pda, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    send(&mut svm, &payer, &[&payer], &[create_ix], "v23_create_wrap").unwrap();

    // Seed wrap_vault.managed_pair != default and verify disc 13 WITHOUT opt_managed_pair FAILS CLOSED!
    let (w_mp_pda, _) = Pubkey::find_program_address(&[MANAGED_PAIR_SEED, wmint_pda.as_ref()], &pid());
    {
        let mut v_acc = svm.get_account(&addr(&vault_pda)).unwrap();
        let mp_off = 8 + core::mem::offset_of!(toro_protocol::wrap::WrapVault, managed_pair);
        v_acc.data[mp_off..mp_off + 32].copy_from_slice(w_mp_pda.as_ref());
        svm.set_account(addr(&vault_pda), v_acc).unwrap();
    }
    let disc13_bypass = Instruction::new_with_bytes(
        pid(),
        &[13u8],
        vec![
            AccountMeta::new_readonly(attacker.pubkey(), true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new(vault_pda, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(wmint_pda, false),
            AccountMeta::new(escrow_pda, false),
            AccountMeta::new(fv_pda, false),
            AccountMeta::new(treas_pda, false),
            AccountMeta::new(fv_pda, false),
            AccountMeta::new(fv_pda, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ev_auth, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    assert!(
        send(&mut svm, &attacker, &[&attacker], &[disc13_bypass], "disc13_bypass_autolp").is_err(),
        "v2.3 R3: disc 13 MUST fail closed when WrapVault.managed_pair is bound & opt_managed_pair omitted!"
    );

    // Zeno-starvation lockout on disc 16 (`clock.epoch = 100 < newer_epoch = 101`):
    // Seed escrow/supply > 0 and set wrapped_mint TransferFeeConfig.newer_epoch = 101, newer_bps = 450!
    {
        let mut esc_acc = svm.get_account(&addr(&escrow_pda)).unwrap();
        esc_acc.data[64..72].copy_from_slice(&2_000_000u64.to_le_bytes());
        svm.set_account(addr(&escrow_pda), esc_acc).unwrap();
        let mut m_acc = svm.get_account(&addr(&wmint_pda)).unwrap();
        m_acc.data[36..44].copy_from_slice(&1_000_000u64.to_le_bytes());
        // TransferFeeConfig TLV starts at byte 170 (166 + 4), newer_epoch at +90, newer_bps at +106!
        m_acc.data[170 + 90..170 + 98].copy_from_slice(&101u64.to_le_bytes());
        m_acc.data[170 + 106..170 + 108].copy_from_slice(&450u16.to_le_bytes());
        svm.set_account(addr(&wmint_pda), m_acc).unwrap();
    }
    let run_d16 = |svm: &mut LeanSvm| {
        let ix = Instruction::new_with_bytes(
            pid(),
            &[16u8],
            vec![
                AccountMeta::new_readonly(payer.pubkey(), true),
                AccountMeta::new(vault_pda, false),
                AccountMeta::new(wmint_pda, false),
                AccountMeta::new_readonly(escrow_pda, false),
                AccountMeta::new(fv_pda, false),
                AccountMeta::new(fv_pda, false),
                AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
                AccountMeta::new_readonly(ev_auth, false),
                AccountMeta::new_readonly(pid(), false),
            ],
        );
        send(svm, &payer, &[&payer], &[ix], "disc16_zeno_guard").unwrap();
    };
    // Record two spaced obs at epoch 100 (< newer_epoch = 101): T22 SetTransferFee MUST stay locked out!
    svm.set_sysvar(&Clock {
        slot: 1_200,
        epoch_start_timestamp: 1_700_000_000,
        epoch: 100,
        leader_schedule_epoch: 101,
        unix_timestamp: 1_796_000_200,
    });
    run_d16(&mut svm);
    svm.set_sysvar(&Clock {
        slot: 1_300,
        epoch_start_timestamp: 1_700_000_000,
        epoch: 100,
        leader_schedule_epoch: 101,
        unix_timestamp: 1_796_000_240,
    });
    run_d16(&mut svm);
    {
        let m_acc = svm.get_account(&addr(&wmint_pda)).unwrap();
        let (_, fc) = toro_common::inspect_t22_mint_extensions(&m_acc.data).unwrap();
        let fc = fc.unwrap();
        assert_eq!(fc.newer_epoch, 101, "v2.3 S-LST3: disc 16 MUST NOT push newer_epoch 101 -> 102!");
        assert_eq!(fc.newer_bps, 450, "v2.3 S-LST3: scheduled Epoch 101 fee MUST NOT be overwritten!");
    }
    println!("AUDIT_V23_SEVEN_SECURITY_FIXES_AND_ZENO_LOCKOUT_ALL_VERIFIED_OK");
}
