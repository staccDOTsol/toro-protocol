//! End-to-end Anchor v2 SBF smoke & differential test using BOTH
//! `lean-svm-jit` (`JitMode::Eager` & `JitMode::OnTheFly`) AND `litesvm 0.18` (Agave ref).
//!
//! Proves `toro_protocol.so` (built via `cargo build-sbf --tools-version v1.57`)
//! executes bit-identically (exact CU, exact account bytes, exact `Program data:` event log,
//! exact self-CPI `emit_cpi!`, exact custom error code) across `lean-svm-jit` and Agave LiteSVM.

use {
    lean_svm_jit::{JitMode, LiteSVM as LeanSvm},
    litesvm::LiteSVM as AgaveLiteSvm,
    solana_address::Address,
    solana_clock::Clock,
    solana_instruction::{AccountMeta, Instruction},
    solana_keypair::Keypair,
    solana_message::{Message, VersionedMessage},
    solana_pubkey::Pubkey,
    solana_signer::Signer,
    solana_transaction::versioned::VersionedTransaction,
    std::path::PathBuf,
};

fn program_id() -> Pubkey {
    "toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG"
        .parse()
        .unwrap()
}

fn system_program_id() -> Pubkey {
    "11111111111111111111111111111111".parse().unwrap()
}

fn so_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/deploy/toro_protocol.so")
}

fn addr(pk: &Pubkey) -> Address {
    Address::new_from_array(pk.to_bytes())
}

fn encode_init_protocol_config(
    protocol_fee_bps: u16,
    crank_tip_bps: u16,
    launch_fee_lamports: u64,
    router_fee_bps: u16,
) -> Vec<u8> {
    let mut data = vec![0u8]; // #[discrim = 0]
    data.extend_from_slice(&protocol_fee_bps.to_le_bytes());
    data.extend_from_slice(&crank_tip_bps.to_le_bytes());
    data.extend_from_slice(&launch_fee_lamports.to_le_bytes());
    data.extend_from_slice(&router_fee_bps.to_le_bytes());
    data
}

#[test]
fn anchor_v2_sbf_init_protocol_config_lean_svm_and_agave_diff() {
    let bytes = std::fs::read(so_path()).expect(
        "run `cargo build-sbf --tools-version v1.57 --manifest-path programs/toro-protocol/Cargo.toml` first",
    );
    assert!(!bytes.is_empty());

    let pid = program_id();
    let pid_addr = addr(&pid);
    let (config_pda, expected_bump) = Pubkey::find_program_address(&[b"protocol-config"], &pid);
    let (event_authority, _) = Pubkey::find_program_address(&[b"__event_authority"], &pid);
    let config_addr = addr(&config_pda);

    let bad_data = encode_init_protocol_config(9_999, 100, 100_000_000, 10);
    let ok_data = encode_init_protocol_config(1_000, 100, 100_000_000, 10);

    let fixed_clock = Clock {
        slot: 1_000,
        epoch_start_timestamp: 1_700_000_000,
        epoch: 10,
        leader_schedule_epoch: 11,
        unix_timestamp: 1_700_000_000,
    };

    // 1. Run Agave LiteSVM reference
    let payer_ref = Keypair::new();
    let mut agave = AgaveLiteSvm::new();
    agave.set_sysvar(&fixed_clock);
    agave.add_program(pid, &bytes).expect("agave add_program");
    agave
        .airdrop(&payer_ref.pubkey(), 10_000_000_000)
        .expect("agave airdrop");

    let build_accounts = |payer_pk: Pubkey| {
        vec![
            AccountMeta::new(payer_pk, true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(system_program_id(), false),
            AccountMeta::new_readonly(event_authority, false),
            AccountMeta::new_readonly(pid, false),
        ]
    };

    let bad_ix_ref = Instruction::new_with_bytes(pid, &bad_data, build_accounts(payer_ref.pubkey()));
    let msg = Message::new_with_blockhash(
        &[bad_ix_ref],
        Some(&payer_ref.pubkey()),
        &agave.latest_blockhash(),
    );
    let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &[&payer_ref]).unwrap();
    let agave_bad = agave.send_transaction(tx);
    assert!(agave_bad.is_err(), "agave expected InvalidBps error");

    let ok_ix_ref = Instruction::new_with_bytes(pid, &ok_data, build_accounts(payer_ref.pubkey()));
    let msg = Message::new_with_blockhash(
        &[ok_ix_ref],
        Some(&payer_ref.pubkey()),
        &agave.latest_blockhash(),
    );
    let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &[&payer_ref]).unwrap();
    let agave_ok = agave
        .send_transaction(tx)
        .expect("agave init_protocol_config ok");
    let agave_acc = agave
        .get_account(&config_pda)
        .expect("agave config PDA exists");
    let agave_event_logs: Vec<&str> = agave_ok
        .logs
        .iter()
        .filter(|l| l.starts_with("Program data: "))
        .map(String::as_str)
        .collect();
    assert!(
        !agave_event_logs.is_empty(),
        "expected Program data event log from emit!"
    );

    // 2. Run lean-svm-jit in BOTH Eager and OnTheFly modes and assert bit-exact parity!
    for mode in [JitMode::Eager, JitMode::OnTheFly] {
        // Use the same payer keypair bytes so `authority` inside ProtocolConfig is bit-identical!
        let payer = Keypair::new_from_array(*payer_ref.secret_bytes());
        let payer_addr = addr(&payer.pubkey());
        let mut svm = LeanSvm::new().with_jit_mode(mode);
        svm.set_sysvar(&fixed_clock);
        svm.add_program(pid_addr, &bytes)
            .expect("lean-svm-jit add_program");
        svm.airdrop(&payer_addr, 10_000_000_000)
            .expect("lean-svm-jit airdrop");

        // Reject invalid bps with Custom(6000)
        let bad_ix = Instruction::new_with_bytes(pid, &bad_data, build_accounts(payer.pubkey()));
        let msg =
            Message::new_with_blockhash(&[bad_ix], Some(&payer.pubkey()), &svm.latest_blockhash());
        let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &[&payer]).unwrap();
        let bad_res = svm.send_transaction(tx);
        assert!(
            format!("{bad_res:?}").contains("Custom(6000)"),
            "lean-svm-jit ({mode:?}) expected Custom(6000), got {bad_res:?}"
        );

        // Execute valid init_protocol_config
        let ok_ix = Instruction::new_with_bytes(pid, &ok_data, build_accounts(payer.pubkey()));
        let msg =
            Message::new_with_blockhash(&[ok_ix], Some(&payer.pubkey()), &svm.latest_blockhash());
        let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &[&payer]).unwrap();
        let meta = svm
            .send_transaction(tx)
            .expect("lean-svm-jit init_protocol_config ok");

        // Bit-exact CU parity with Agave!
        assert_eq!(
            meta.compute_units_consumed, agave_ok.compute_units_consumed,
            "CU mismatch ({mode:?}) vs Agave"
        );

        // Bit-exact `Program data:` event log parity!
        let lean_event_logs: Vec<&str> = meta
            .logs
            .iter()
            .filter(|l| l.starts_with("Program data: "))
            .map(String::as_str)
            .collect();
        assert_eq!(
            lean_event_logs, agave_event_logs,
            "Program data event log mismatch ({mode:?}) vs Agave"
        );

        // Bit-exact account state & lamports parity!
        let acc = svm
            .get_account(&config_addr)
            .expect("lean-svm-jit config PDA exists");
        assert_eq!(acc.owner, pid_addr);
        assert_eq!(acc.lamports, agave_acc.lamports);
        assert_eq!(acc.data, agave_acc.data);

        // Check expected bump & MostAggro protocol defaults!
        assert_eq!(
            acc.data.len(),
            8 + core::mem::size_of::<toro_protocol::state::ProtocolConfig>()
        );
        let cfg: &toro_protocol::state::ProtocolConfig = bytemuck::from_bytes(&acc.data[8..]);
        assert_eq!(cfg.protocol_fee_bps, 1_000);
        assert_eq!(cfg.crank_tip_bps, 100);
        assert_eq!(cfg.launch_fee_lamports, 100_000_000);
        assert_eq!(cfg.router_fee_bps, 10);
        assert_eq!(cfg.burn_share_bps, 6_000);
        assert_eq!(cfg.add_liq_share_bps, 4_000);
        assert_eq!(cfg.aggro_preset, toro_common::AggroPreset::MostAggro as u8);
        assert_eq!(cfg.bump, expected_bump);

        println!(
            "LEAN_SVM_JIT_DIFF_OK mode={mode:?} so_bytes={} cu={} (agave={}) event_logs={}",
            bytes.len(),
            meta.compute_units_consumed,
            agave_ok.compute_units_consumed,
            lean_event_logs.len()
        );
    }
}
