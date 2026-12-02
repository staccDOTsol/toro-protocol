//! Mandatory `v2.1` Cross-Module End-to-End SBF Integration & Differential Verification Suite
//! (`@rust-verifier` — Wave A `#924` / `#930` / `#932` / `#955`).
//!
//! Executes ALL FOUR real compiled SBF binaries side-by-side inside BOTH:
//! - Toly/Stacc's **`lean-svm-jit`** (`JitMode::OnTheFly` & `JitMode::Eager`)
//! - Official **Agave `litesvm`** (bit-exact CU & post-state differential check!)
//!
//! Binaries loaded:
//! 1. `target/deploy/toro_protocol.so` (v2.1 — all 52 instructions incl. new `disc 31`)
//! 2. Real `spl_token` & `spl_token_2022` ELFs extracted directly from Agave LiteSVM
//! 3. `tests/mock-stake-pool/target/deploy/mock_stake_pool.so` (wire-exact StakePool v2)
//! 4. `tests/mock-orca-whirlpool/target/deploy/mock_orca_whirlpool.so` (wire-exact Whirlpool v2)
//!
//! Proves EVERY Wave A `P2` fix end-to-end across modules:
//! - Frozen 7-struct mainnet account layouts (`ProtocolConfig=1440`, `RouterConfig=1336`,
//!   `LaunchedLst=1616`, `WrapVault=1744`, `ManagedPair=1984`, `ActorRefCounter=120`,
//!   `PairActorRef=128`) + exact 8-byte Anchor discriminators.
//! - `LaunchedLst` full loop: Launch (`disc 1`, `<= 9000` cap) -> Bootstrap (`disc 20`) ->
//!   T22 Trade -> `crank_harvest_and_burn` (`disc 2` + trailing `ManagedPair` atomic 40% credit +
//!   `#936` aux-ATA rejection) -> `crank_60_40(harvest_withheld_mint=true, collect_lp_fees=true)`
//!   (`disc 21` + trailing `LaunchedLst` PDA, `sync_surplus`, pre-LP `keeper_bounty_pool_torosol`,
//!   real LP compounding) -> `rebalance_inventory` (`disc 29`) -> `handle_graph` (`disc 30`,
//!   Depth + Width) -> `collect_graph_edge_fees` (`disc 31` + `#955` fake-pool bounty-drain block)
//!   -> follow-up `crank_60_40`!
//! - `WrapVault` (`x1` 6-dec `toroUSDC` + `x2` recursive `toro2USDC`) full loop: Create (`disc 10`,
//!   `<= 9000` cap, `wrap_depth=1 & 2`) -> Wrap (`disc 11`) -> Pre-bootstrap floor lift ->
//!   Bootstrap (`disc 20`, live `escrow/supply` Q64 > 1.0) -> `wrap_crank_harvest_and_burn`
//!   (`disc 13` + `[ManagedPair, pair_asset_ata]`, real 60/40 Auto-LP credit!) ->
//!   `crank_60_40(harvest_withheld_mint=true, collect_lp_fees=true)` (`disc 21` + `WrapVault` PDA) ->
//!   `rebalance_inventory` (`disc 29`, `PairKind::WrappedAsset` core Whirlpool swap!) ->
//!   `handle_graph` (`disc 30`, 6-dec vs 9-dec `toroSOL`-normalized accounting!) ->
//!   `collect_graph_edge_fees` (`disc 31`)!
//! - `Router` P2-9 anti-bypass & `ManagedPair` PR #1508 SlotRef: mandatory `RouterSinkTail(14)` on
//!   `discs 34, 35, 41`, `disc 41` `ManagedPair` `PairActorRef` auto-init + `pending_slot_ref_*`
//!   accrual, and 1-byte `disc 43` `crank_router_fee_lever`!

use {
    anchor_lang::{Discriminator, InstructionData},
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
        AggroPreset, FeeLeverMode, SANCTUM_SPL_STAKE_POOL_PROGRAM, TOKEN_2022_PROGRAM_ID,
        TOKEN_PROGRAM_ID, TOROSOL_MINT, TOROSOL_STAKE_POOL, TOROSOL_WITHDRAW_AUTHORITY,
        TOROSOL_WITHDRAW_BUMP, WSOL_MINT,
    },
    toro_protocol::{
        instruction as toro_ix,
        liq_manager::{
            tick_to_sqrt_price_x64, BootstrapPairArgs, ManagedPair, PairActorRef, PairAggroPreset,
            PairKind, POSITION_ACCOUNT_SIZE, POSITION_DISC, Q64, SOL_BRIDGE_SEED,
            WHIRLPOOL_ACCOUNT_SIZE, WHIRLPOOL_DISC, WHIRLPOOLS_CONFIG_DISC,
        },
        router::{RouterConfig, ROUTER_FEE_VAULT_SEED, ROUTER_LST_BRIDGE_SEED},
        state::{
            ActorRefCounter, LaunchedLst, ProtocolConfig, ACTOR_REF_SEED, EVENT_AUTHORITY_SEED,
            LAUNCHED_LST_SEED, MANAGED_PAIR_SEED, PROTOCOL_CONFIG_SEED, ROUTER_CONFIG_SEED,
            ROUTER_SOL_BRIDGE_SEED, ROUTER_WSOL_BRIDGE_SEED, TOROSOL_SINK_VAULT_SEED,
            WRAP_ESCROW_SEED, WRAP_FEE_VAULT_SEED, WRAP_MINT_SEED, WRAP_TREASURY_SEED,
            WRAP_VAULT_SEED,
        },
        wrap::{CreateWrappedMintParams, WrapVault, T22_ACCOUNT_TRANSFER_FEE_LEN, T22_MINT_TRANSFER_FEE_LEN},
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
fn stake_prog_pk() -> Pubkey {
    "Stake11111111111111111111111111111111111111".parse().unwrap()
}
fn clock_pk() -> Pubkey {
    "SysvarC1ock11111111111111111111111111111111".parse().unwrap()
}
fn stake_history_pk() -> Pubkey {
    "SysvarStakeHistory1111111111111111111111111".parse().unwrap()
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
fn empire_auth_pk() -> Pubkey {
    "12Nqk2jyhY6F3w8u7i7J6Q5s4y3Z2x1v9b8n7m6k5j4".parse().unwrap()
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
fn mock_orca_so() -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/mock-orca-whirlpool/target/deploy/mock_orca_whirlpool.so"),
    )
    .expect("mock_orca_whirlpool.so missing")
}

fn extract_builtin_elf(agave: &AgaveLiteSvm, prog: &Pubkey) -> Vec<u8> {
    let acc = agave.get_account(prog).expect("builtin elf present");
    if acc.data.len() >= 64 && &acc.data[..4] == b"\x7fELF" {
        return acc.data;
    }
    assert!(acc.data.len() >= 36 && u32::from_le_bytes(acc.data[..4].try_into().unwrap()) == 2);
    let pd = Pubkey::new_from_array(acc.data[4..36].try_into().unwrap());
    let pd_acc = agave.get_account(&pd).expect("programdata present");
    pd_acc.data[45..].to_vec()
}

/// Dual-SVM harness that can run either `lean-svm-jit` (OnTheFly / Eager) or Agave `litesvm`.
enum Harness {
    Lean(LeanSvm),
    Agave(AgaveLiteSvm),
}

impl Harness {
    fn new_lean(mode: JitMode) -> Self {
        let agave = AgaveLiteSvm::new();
        let spl_elf = extract_builtin_elf(&agave, &pk(&TOKEN_PROGRAM_ID));
        let t22_elf = extract_builtin_elf(&agave, &pk(&TOKEN_2022_PROGRAM_ID));
        let memo_elf = extract_builtin_elf(&agave, &memo_pk());
        let mut svm = LeanSvm::new().with_jit_mode(mode);
        svm.add_program(addr(&pid()), &toro_so()).unwrap();
        svm.add_program(TOKEN_PROGRAM_ID, &spl_elf).unwrap();
        svm.add_program(TOKEN_2022_PROGRAM_ID, &t22_elf).unwrap();
        svm.add_program(addr(&memo_pk()), &memo_elf).unwrap();
        svm.add_program(SANCTUM_SPL_STAKE_POOL_PROGRAM, &mock_sp_so())
            .unwrap();
        svm.add_program(addr(&orca_pk()), &mock_orca_so()).unwrap();
        svm.set_sysvar(&Clock {
            slot: 100,
            epoch_start_timestamp: 1_700_000_000,
            epoch: 1102,
            leader_schedule_epoch: 1102,
            unix_timestamp: 1_700_000_500,
        });
        Self::Lean(svm)
    }

    fn new_agave() -> Self {
        let mut svm = AgaveLiteSvm::new();
        svm.add_program(pid(), &toro_so()).unwrap();
        svm.add_program(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), &mock_sp_so())
            .unwrap();
        svm.add_program(orca_pk(), &mock_orca_so()).unwrap();
        svm.set_sysvar(&Clock {
            slot: 100,
            epoch_start_timestamp: 1_700_000_000,
            epoch: 1102,
            leader_schedule_epoch: 1102,
            unix_timestamp: 1_700_000_500,
        });
        Self::Agave(svm)
    }

    fn set_clock(&mut self, slot: u64, ts: i64) {
        let clk = Clock {
            slot,
            epoch_start_timestamp: 1_700_000_000,
            epoch: 1102,
            leader_schedule_epoch: 1102,
            unix_timestamp: ts,
        };
        match self {
            Self::Lean(s) => s.set_sysvar(&clk),
            Self::Agave(s) => s.set_sysvar(&clk),
        }
    }

    fn set_account(&mut self, key: Pubkey, lamports: u64, data: Vec<u8>, owner: Pubkey) {
        match self {
            Self::Lean(s) => {
                s.set_account(
                    addr(&key),
                    Account {
                        lamports,
                        data,
                        owner: addr(&owner),
                        executable: false,
                        rent_epoch: 0,
                    },
                )
                .unwrap();
            }
            Self::Agave(s) => {
                s.set_account(
                    key,
                    Account {
                        lamports,
                        data,
                        owner,
                        executable: false,
                        rent_epoch: 0,
                    },
                )
                .unwrap();
            }
        }
    }

    fn get_account_data(&self, key: Pubkey) -> Vec<u8> {
        match self {
            Self::Lean(s) => s.get_account(&addr(&key)).expect("acc exists").data,
            Self::Agave(s) => s.get_account(&key).expect("acc exists").data,
        }
    }

    fn airdrop(&mut self, key: Pubkey, lamports: u64) {
        self.set_account(key, lamports, vec![], sys_pk());
    }

    fn send(&mut self, payer: &Keypair, signers: &[&Keypair], ixs: &[Instruction]) -> Result<u64, String> {
        let cb_pk: Pubkey = "ComputeBudget111111111111111111111111111111".parse().unwrap();
        let mut cb_data = [0u8; 5];
        cb_data[0] = 2; // SetComputeUnitLimit
        cb_data[1..5].copy_from_slice(&600_000u32.to_le_bytes());
        let mut all_ixs = Vec::with_capacity(ixs.len() + 1);
        all_ixs.push(Instruction::new_with_bytes(cb_pk, &cb_data, vec![]));
        all_ixs.extend_from_slice(ixs);
        match self {
            Self::Lean(s) => {
                let bh = s.latest_blockhash();
                let mut msg = Message::new(&all_ixs, Some(&payer.pubkey()));
                msg.recent_blockhash = bh;
                let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), signers)
                    .map_err(|e| format!("{e:?}"))?;
                s.send_transaction(tx)
                    .map(|m| m.compute_units_consumed)
                    .map_err(|e| format!("{e:?}"))
            }
            Self::Agave(s) => {
                let bh = s.latest_blockhash();
                let mut msg = Message::new(&all_ixs, Some(&payer.pubkey()));
                msg.recent_blockhash = bh;
                let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), signers)
                    .map_err(|e| format!("{e:?}"))?;
                s.send_transaction(tx)
                    .map(|m| m.compute_units_consumed)
                    .map_err(|e| format!("{e:?}"))
            }
        }
    }
}

fn read_u64_at(d: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(d[off..off + 8].try_into().unwrap())
}
fn read_u128_at(d: &[u8], off: usize) -> u128 {
    u128::from_le_bytes(d[off..off + 16].try_into().unwrap())
}
fn read_tok_bal(h: &Harness, key: Pubkey) -> u64 {
    read_u64_at(&h.get_account_data(key), 64)
}
fn read_mint_supply(h: &Harness, key: Pubkey) -> u64 {
    read_u64_at(&h.get_account_data(key), 36)
}
fn read_managed_pair(h: &Harness, key: Pubkey) -> ManagedPair {
    let d = h.get_account_data(key);
    assert_eq!(d.len(), 8 + core::mem::size_of::<ManagedPair>());
    assert_eq!(&d[..8], ManagedPair::DISCRIMINATOR);
    *bytemuck::from_bytes::<ManagedPair>(&d[8..])
}
fn read_launched_lst(h: &Harness, key: Pubkey) -> LaunchedLst {
    let d = h.get_account_data(key);
    assert_eq!(d.len(), 8 + core::mem::size_of::<LaunchedLst>());
    assert_eq!(&d[..8], LaunchedLst::DISCRIMINATOR);
    *bytemuck::from_bytes::<LaunchedLst>(&d[8..])
}
fn read_wrap_vault(h: &Harness, key: Pubkey) -> WrapVault {
    let d = h.get_account_data(key);
    assert_eq!(d.len(), 8 + core::mem::size_of::<WrapVault>());
    assert_eq!(&d[..8], WrapVault::DISCRIMINATOR);
    *bytemuck::from_bytes::<WrapVault>(&d[8..])
}
fn read_protocol_config(h: &Harness, key: Pubkey) -> ProtocolConfig {
    let d = h.get_account_data(key);
    assert_eq!(d.len(), 8 + core::mem::size_of::<ProtocolConfig>());
    assert_eq!(&d[..8], ProtocolConfig::DISCRIMINATOR);
    *bytemuck::from_bytes::<ProtocolConfig>(&d[8..])
}

fn seed_spl_mint(h: &mut Harness, mint: Pubkey, authority: Option<Pubkey>, supply: u64, decimals: u8) {
    let mut d = vec![0u8; 82];
    if let Some(a) = authority {
        d[0..4].copy_from_slice(&1u32.to_le_bytes());
        d[4..36].copy_from_slice(a.as_ref());
    }
    d[36..44].copy_from_slice(&supply.to_le_bytes());
    d[44] = decimals;
    d[45] = 1;
    h.set_account(mint, 10_000_000, d, pk(&TOKEN_PROGRAM_ID));
}

fn seed_spl_account(h: &mut Harness, key: Pubkey, mint: Pubkey, owner: Pubkey, amount: u64, is_native: bool) {
    let mut d = vec![0u8; 165];
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(owner.as_ref());
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    d[108] = 1;
    let rent = 2_039_280u64;
    if is_native {
        d[109..113].copy_from_slice(&1u32.to_le_bytes());
        d[113..121].copy_from_slice(&rent.to_le_bytes());
    }
    h.set_account(key, if is_native { rent + amount } else { rent }, d, pk(&TOKEN_PROGRAM_ID));
}

fn seed_t22_mint(
    h: &mut Harness,
    mint: Pubkey,
    mint_auth: Pubkey,
    fee_cfg_auth: Option<Pubkey>,
    withdraw_auth: Option<Pubkey>,
    supply: u64,
    decimals: u8,
    fee_bps: u16,
) {
    let mut d = vec![0u8; T22_MINT_TRANSFER_FEE_LEN];
    d[0..4].copy_from_slice(&1u32.to_le_bytes());
    d[4..36].copy_from_slice(mint_auth.as_ref());
    d[36..44].copy_from_slice(&supply.to_le_bytes());
    d[44] = decimals;
    d[45] = 1;
    d[165] = 1; // AccountType::Mint
    d[166..168].copy_from_slice(&1u16.to_le_bytes()); // ExtensionType::TransferFeeConfig
    d[168..170].copy_from_slice(&108u16.to_le_bytes());
    if let Some(a) = fee_cfg_auth {
        d[170..202].copy_from_slice(a.as_ref());
    }
    if let Some(w) = withdraw_auth {
        d[202..234].copy_from_slice(w.as_ref());
    }
    d[242..250].copy_from_slice(&0u64.to_le_bytes());
    d[250..258].copy_from_slice(&u64::MAX.to_le_bytes());
    d[258..260].copy_from_slice(&fee_bps.to_le_bytes());
    d[260..268].copy_from_slice(&0u64.to_le_bytes());
    d[268..276].copy_from_slice(&u64::MAX.to_le_bytes());
    d[276..278].copy_from_slice(&fee_bps.to_le_bytes());
    h.set_account(mint, 10_000_000, d, pk(&TOKEN_2022_PROGRAM_ID));
}

fn seed_t22_account(h: &mut Harness, key: Pubkey, mint: Pubkey, owner: Pubkey, amount: u64, withheld: u64) {
    let mut d = vec![0u8; T22_ACCOUNT_TRANSFER_FEE_LEN];
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(owner.as_ref());
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    d[108] = 1;
    d[165] = 2; // AccountType::Account
    d[166..168].copy_from_slice(&2u16.to_le_bytes()); // TransferFeeAmount
    d[168..170].copy_from_slice(&8u16.to_le_bytes());
    d[170..178].copy_from_slice(&withheld.to_le_bytes());
    h.set_account(key, 10_000_000, d, pk(&TOKEN_2022_PROGRAM_ID));
}

fn seed_plain_t22_nft(h: &mut Harness, key: Pubkey, mint: Pubkey, owner: Pubkey, amount: u64) {
    let mut d = vec![0u8; 166];
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(owner.as_ref());
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    d[108] = 1;
    d[165] = 2;
    h.set_account(key, 10_000_000, d, pk(&TOKEN_2022_PROGRAM_ID));
}

fn seed_stake_pool(
    h: &mut Harness,
    pool_pk: Pubkey,
    pool_mint: Pubkey,
    reserve: Pubkey,
    validator_list: Pubkey,
    mgr_fee: Pubkey,
    withdraw_bump: u8,
    total_lamports: u64,
    pool_supply: u64,
) {
    let mut d = vec![0u8; 611];
    d[0] = 1;
    d[97] = withdraw_bump;
    d[98..130].copy_from_slice(validator_list.as_ref());
    d[130..162].copy_from_slice(reserve.as_ref());
    d[162..194].copy_from_slice(pool_mint.as_ref());
    d[194..226].copy_from_slice(mgr_fee.as_ref());
    d[226..258].copy_from_slice(TOKEN_2022_PROGRAM_ID.as_ref());
    d[258..266].copy_from_slice(&total_lamports.to_le_bytes());
    d[266..274].copy_from_slice(&pool_supply.to_le_bytes());
    d[274..282].copy_from_slice(&1102u64.to_le_bytes());
    // Fees at offset 330: epoch_fee (den=1000,num=0), next_epoch=0, pref_dep=0, pref_wd=0,
    // stake_dep (1000,0), stake_wd (1000,0), next_stake_wd=0, stake_ref=0, sol_dep_auth=0,
    // sol_dep_fee (1000,0), sol_ref=0, sol_wd_auth=0, sol_wd_fee (1000,0)
    let mut o = 330usize;
    let w_fee = |buf: &mut [u8], o: &mut usize, den: u64, num: u64| {
        buf[*o..*o + 8].copy_from_slice(&den.to_le_bytes());
        buf[*o + 8..*o + 16].copy_from_slice(&num.to_le_bytes());
        *o += 16;
    };
    w_fee(&mut d, &mut o, 1000, 0);
    o += 1 + 1 + 1;
    w_fee(&mut d, &mut o, 1000, 0);
    w_fee(&mut d, &mut o, 1000, 0);
    o += 1 + 1 + 1;
    w_fee(&mut d, &mut o, 1000, 0);
    o += 1 + 1;
    w_fee(&mut d, &mut o, 1000, 0);
    h.set_account(pool_pk, 10_000_000, d, pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM));
    h.set_account(reserve, total_lamports + 5_000_000, vec![0u8; 200], pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM));
    h.set_account(validator_list, 10_000_000, vec![0u8; 64], pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM));
}

fn seed_empire_config(h: &mut Harness, cfg_pk: Pubkey, fee_auth: Pubkey) {
    let mut d = vec![0u8; 108];
    d[..8].copy_from_slice(&WHIRLPOOLS_CONFIG_DISC);
    d[8..40].copy_from_slice(fee_auth.as_ref());
    d[40..72].copy_from_slice(fee_auth.as_ref());
    d[72..104].copy_from_slice(fee_auth.as_ref());
    d[104..106].copy_from_slice(&2_500u16.to_le_bytes());
    h.set_account(cfg_pk, 10_000_000, d, orca_pk());
}

/// Seeds an authentic Orca PDA Whirlpool `["whirlpool", cfg, mint_a, mint_b, ts_le]` so
/// `mock_orca_whirlpool` can sign real vault transfers!
fn seed_whirlpool_pda(
    h: &mut Harness,
    cfg: Pubkey,
    mint_a: Pubkey,
    mint_b: Pubkey,
    tick_spacing: u16,
    tick_current: i32,
    fee_rate: u16,
    liquidity: u128,
    vault_a: Pubkey,
    vault_b: Pubkey,
) -> (Pubkey, u128) {
    let ts_le = tick_spacing.to_le_bytes();
    let (wp_pk, wp_bump) = Pubkey::find_program_address(
        &[b"whirlpool", cfg.as_ref(), mint_a.as_ref(), mint_b.as_ref(), &ts_le],
        &orca_pk(),
    );
    let sp = tick_to_sqrt_price_x64(tick_current).unwrap();
    let mut d = vec![0u8; WHIRLPOOL_ACCOUNT_SIZE];
    d[..8].copy_from_slice(&WHIRLPOOL_DISC);
    d[8..40].copy_from_slice(cfg.as_ref());
    d[40] = wp_bump;
    d[41..43].copy_from_slice(&ts_le);
    d[45..47].copy_from_slice(&fee_rate.to_le_bytes());
    d[47..49].copy_from_slice(&2_500u16.to_le_bytes());
    d[49..65].copy_from_slice(&liquidity.to_le_bytes());
    d[65..81].copy_from_slice(&sp.to_le_bytes());
    d[81..85].copy_from_slice(&tick_current.to_le_bytes());
    d[101..133].copy_from_slice(mint_a.as_ref());
    d[133..165].copy_from_slice(vault_a.as_ref());
    d[181..213].copy_from_slice(mint_b.as_ref());
    d[213..245].copy_from_slice(vault_b.as_ref());
    h.set_account(wp_pk, 10_000_000, d, orca_pk());
    (wp_pk, sp)
}

fn seed_position(
    h: &mut Harness,
    pos_pk: Pubkey,
    wp_pk: Pubkey,
    pos_mint: Pubkey,
    pos_ata: Pubkey,
    owner_pda: Pubkey,
    tl: i32,
    tu: i32,
    liquidity: u128,
    fee_a: u64,
    fee_b: u64,
) {
    let mut d = vec![0u8; POSITION_ACCOUNT_SIZE];
    d[..8].copy_from_slice(&POSITION_DISC);
    d[8..40].copy_from_slice(wp_pk.as_ref());
    d[40..72].copy_from_slice(pos_mint.as_ref());
    d[72..88].copy_from_slice(&liquidity.to_le_bytes());
    d[88..92].copy_from_slice(&tl.to_le_bytes());
    d[92..96].copy_from_slice(&tu.to_le_bytes());
    d[112..120].copy_from_slice(&fee_a.to_le_bytes());
    d[136..144].copy_from_slice(&fee_b.to_le_bytes());
    h.set_account(pos_pk, 10_000_000, d, orca_pk());
    seed_plain_t22_nft(h, pos_ata, pos_mint, owner_pda, 1);
}

fn ix_t22_transfer_checked(
    src: Pubkey,
    mint: Pubkey,
    dst: Pubkey,
    auth: Pubkey,
    amount: u64,
    decimals: u8,
) -> Instruction {
    let mut data = vec![12u8];
    data.extend_from_slice(&amount.to_le_bytes());
    data.push(decimals);
    Instruction::new_with_bytes(
        pk(&TOKEN_2022_PROGRAM_ID),
        &data,
        vec![
            AccountMeta::new(src, false),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new(dst, false),
            AccountMeta::new_readonly(auth, true),
        ],
    )
}

fn event_auth_pda() -> Pubkey {
    Pubkey::find_program_address(&[EVENT_AUTHORITY_SEED], &pid()).0
}

fn init_base_protocol(h: &mut Harness, payer: &Keypair) -> (Pubkey, Pubkey, Pubkey, Pubkey, Pubkey) {
    let toro_mint = pk(&TOROSOL_MINT);
    let toro_sp = pk(&TOROSOL_STAKE_POOL);
    let toro_wa = pk(&TOROSOL_WITHDRAW_AUTHORITY);
    let toro_res = Pubkey::new_unique();
    let toro_vlist = Pubkey::new_unique();
    let toro_mgr = Pubkey::new_unique();
    let (pc_pda, _) = Pubkey::find_program_address(&[PROTOCOL_CONFIG_SEED], &pid());
    let (sink_pda, _) = Pubkey::find_program_address(&[TOROSOL_SINK_VAULT_SEED], &pid());
    let sink_toro_ata = Pubkey::new_unique();

    // Canonical toroSOL StakePool @ 2.0 SOL/toroSOL NAV (200 SOL / 100 toroSOL)
    seed_t22_mint(h, toro_mint, toro_wa, None, None, 100_000_000_000, 9, 200);
    seed_t22_account(h, toro_mgr, toro_mint, Pubkey::new_unique(), 0, 0);
    seed_t22_account(h, sink_toro_ata, toro_mint, sink_pda, 0, 0);
    seed_stake_pool(
        h,
        toro_sp,
        toro_mint,
        toro_res,
        toro_vlist,
        toro_mgr,
        TOROSOL_WITHDRAW_BUMP,
        200_000_000_000,
        100_000_000_000,
    );
    seed_spl_mint(h, pk(&WSOL_MINT), None, 0, 9);
    seed_empire_config(h, empire_cfg_pk(), empire_auth_pk());

    let ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::InitProtocolConfig {
            protocol_fee_bps: 1_000,
            crank_tip_bps: 100,
            launch_fee_lamports: 10_000_000,
            router_fee_bps: 25,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(event_auth_pda(), false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    h.send(payer, &[payer], &[ix]).expect("init_protocol_config");
    (pc_pda, sink_pda, sink_toro_ata, toro_res, toro_mgr)
}

// =============================================================================
// TEST 1: Frozen Live Mainnet Account Layouts (ALL 7 Live Structs — 0 B Drift!)
// =============================================================================

#[test]
fn test_v21_frozen_account_layouts_match_mainnet() {
    assert_eq!(8 + core::mem::size_of::<ProtocolConfig>(), 1_440);
    assert_eq!(8 + core::mem::size_of::<RouterConfig>(), 1_336);
    assert_eq!(8 + core::mem::size_of::<LaunchedLst>(), 1_616);
    assert_eq!(8 + core::mem::size_of::<WrapVault>(), 1_744);
    assert_eq!(8 + core::mem::size_of::<ManagedPair>(), 1_984);
    assert_eq!(8 + core::mem::size_of::<ActorRefCounter>(), 120);
    assert_eq!(8 + core::mem::size_of::<PairActorRef>(), 128);

    // Exact 8-byte discriminators verified against live mainnet `getProgramAccounts`:
    assert_eq!(ProtocolConfig::DISCRIMINATOR, &[0xcf, 0x5b, 0xfa, 0x1c, 0x98, 0xb3, 0xd7, 0xd1]);
    assert_eq!(RouterConfig::DISCRIMINATOR, &[0x93, 0x14, 0x51, 0x87, 0x2e, 0xfb, 0x2e, 0x8b]);
    assert_eq!(LaunchedLst::DISCRIMINATOR, &[0x15, 0x85, 0xde, 0x41, 0xd2, 0x71, 0x7f, 0x04]);
    assert_eq!(WrapVault::DISCRIMINATOR, &[0x99, 0x19, 0x94, 0x40, 0x58, 0x01, 0x2b, 0x66]);
    assert_eq!(ManagedPair::DISCRIMINATOR, &[0xbd, 0xcc, 0xe7, 0xf4, 0x99, 0xe2, 0x8e, 0x4a]);
    assert_eq!(ActorRefCounter::DISCRIMINATOR, &[0x14, 0x5a, 0x60, 0xef, 0xba, 0x2c, 0x48, 0x12]);
    assert_eq!(PairActorRef::DISCRIMINATOR, &[0x8d, 0xb7, 0x00, 0x23, 0x8c, 0x04, 0x51, 0x60]);

    // Exact v2.2 packed tail offsets (#999/#1002 — ZERO hidden padding, ZERO live account drift!):
    assert_eq!(core::mem::offset_of!(LaunchedLst, pool_fee_flags), 419);
    assert_eq!(core::mem::offset_of!(LaunchedLst, sol_deposit_fee_bps), 420);
    assert_eq!(core::mem::offset_of!(LaunchedLst, sol_withdrawal_fee_bps), 422);
    assert_eq!(core::mem::offset_of!(LaunchedLst, transfer_fee_lever), 424);
    assert_eq!(core::mem::offset_of!(WrapVault, wrap_depth), 1_728);
    assert_eq!(core::mem::offset_of!(WrapVault, wrap_fee_flags), 1_729);
    assert_eq!(core::mem::offset_of!(WrapVault, wrap_fee_bps), 1_730);
    assert_eq!(core::mem::offset_of!(WrapVault, wrap_fee_min_bps), 1_732);
    assert_eq!(core::mem::offset_of!(WrapVault, wrap_fee_max_bps), 1_734);
    println!("V22_LAYOUT_FREEZE_PASS all_7_structs_and_packed_tail_offsets_exact");
}

// =============================================================================
// TEST 2: Full LaunchedLst Cross-Module E2E Loop + Agave vs lean-svm-jit Diff
//         (Launch -> Bootstrap -> Trade -> disc 2 60/40 -> disc 21 cross-module
//          harvest + sync_surplus + pre-LP bounty -> disc 29 -> disc 30 Depth+Width
//          -> disc 31 Width fee collection + #955 fake-pool bounty drain block!)
// =============================================================================

#[derive(Debug, PartialEq, Eq)]
struct LstE2eSummary {
    cus: Vec<(&'static str, u64)>,
    total_torosol_burned_global: u64,
    mp_total_asset_burned: u64,
    mp_total_torosol_burned: u64,
    mp_total_liq_added_asset: u64,
    mp_total_liq_added_torosol: u64,
    mp_pending_add_liq_asset: u64,
    mp_pending_add_liq_torosol: u64,
    mp_keeper_bounty_pool_torosol: u64,
    mp_depth_allocated_total: u64,
    mp_width_allocated_total: u64,
    mp_bridge_edges_count: u16,
    core_pos_liquidity: u128,
    bridge_pos_liquidity: u128,
    lst_supply: u64,
    toro_supply: u64,
    lst_has_managed_pair: u8,
}

fn det_pk(tag: u8) -> Pubkey {
    let mut b = [0u8; 32];
    b[0] = 0x55; // deterministically < TOROSOL_MINT (`Gmd2K...` = 0xea...) or > depending on byte 0
    b[1] = tag;
    b[31] = tag.wrapping_mul(37).wrapping_add(13);
    Pubkey::new_from_array(b)
}

fn run_launched_lst_e2e(mut h: Harness) -> LstE2eSummary {
    let mut cus = Vec::new();
    let payer = Keypair::new_from_array([11u8; 32]);
    let trader_a = Keypair::new_from_array([22u8; 32]);
    h.airdrop(payer.pubkey(), 20_000_000_000);
    h.airdrop(trader_a.pubkey(), 2_000_000_000);

    let (pc_pda, sink_pda, sink_toro_ata, toro_res, toro_mgr) = init_base_protocol(&mut h, &payer);
    let toro_mint = pk(&TOROSOL_MINT);
    let toro_sp = pk(&TOROSOL_STAKE_POOL);
    let toro_wa = pk(&TOROSOL_WITHDRAW_AUTHORITY);
    let ea = event_auth_pda();

    // 1. Seed a new Token-2022 StakePool LST (`burn_share_bps = 6000` -> 60% Burn / 40% Auto-LP)
    let lst_sp = det_pk(1);
    let (lst_wa, lst_wa_bump) = Pubkey::find_program_address(
        &[lst_sp.as_ref(), b"withdraw"],
        &pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM),
    );
    let lst_mint = det_pk(2);
    let lst_res = det_pk(3);
    let lst_vlist = det_pk(4);
    let lst_mgr = det_pk(5);
    let (lst_pda, _) = Pubkey::find_program_address(&[LAUNCHED_LST_SEED, lst_mint.as_ref()], &pid());
    let (mp_pda, _) = Pubkey::find_program_address(&[MANAGED_PAIR_SEED, lst_mint.as_ref()], &pid());
    let (sol_bridge_pda, sol_bridge_bump) = Pubkey::find_program_address(&[SOL_BRIDGE_SEED, mp_pda.as_ref()], &pid());

    // Mint authorities pinned to StakePool withdraw PDA + LaunchedLst PDA for T22 fees!
    seed_t22_mint(&mut h, lst_mint, lst_wa, Some(lst_pda), Some(lst_pda), 50_000_000_000, 9, 200);
    seed_t22_account(&mut h, lst_mgr, lst_mint, Pubkey::new_unique(), 0, 0);
    seed_stake_pool(
        &mut h,
        lst_sp,
        lst_mint,
        lst_res,
        lst_vlist,
        lst_mgr,
        lst_wa_bump,
        50_000_000_000,
        50_000_000_000,
    );
    // Set StakePool.manager = payer so v2.3 disc 20 anti-squat check verifies legitimate manager!
    {
        let mut d = h.get_account_data(lst_sp);
        d[1..33].copy_from_slice(payer.pubkey().as_ref());
        h.set_account(lst_sp, 10_000_000, d, pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM));
    }

    // P2-5 adversarial: `burn_share_bps = 9_001` MUST fail closed (cannot disable Auto-LP)!
    let bad_reg_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::RegisterOrLaunchLst {
            aggro_preset: AggroPreset::MostAggro as u8,
            fee_mode: FeeLeverMode::AutoTwap as u8,
            creator_harvest_bps: 0,
            burn_share_bps: 9_001,
            min_harvest_threshold: 1_000,
            min_crank_cooldown_secs: 0,
            pay_in_torosol: 0,
            torosol_launch_fee_amount: 0,
            min_torosol_burned: 1,
            allow_transfer_hook: 0,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(lst_pda, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new_readonly(lst_sp, false),
            AccountMeta::new_readonly(lst_wa, false),
            AccountMeta::new_readonly(lst_mint, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(sink_pda, false),
            AccountMeta::new(sink_toro_ata, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(toro_wa, false),
            AccountMeta::new(toro_res, false),
            AccountMeta::new(toro_mgr, false),
            AccountMeta::new(sink_toro_ata, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    assert!(
        h.send(&payer, &[&payer], &[bad_reg_ix]).is_err(),
        "P2-5: register_or_launch_lst MUST reject burn_share_bps=9001"
    );

    // Valid disc 1 launch (`6000` burn / `4000` Auto-LP)!
    let reg_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::RegisterOrLaunchLst {
            aggro_preset: AggroPreset::MostAggro as u8,
            fee_mode: FeeLeverMode::AutoTwap as u8,
            creator_harvest_bps: 0,
            burn_share_bps: 6_000,
            min_harvest_threshold: 1_000,
            min_crank_cooldown_secs: 0,
            pay_in_torosol: 0,
            torosol_launch_fee_amount: 0,
            min_torosol_burned: 1,
            allow_transfer_hook: 0,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(lst_pda, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new_readonly(lst_sp, false),
            AccountMeta::new_readonly(lst_wa, false),
            AccountMeta::new_readonly(lst_mint, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(sink_pda, false),
            AccountMeta::new(sink_toro_ata, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(toro_wa, false),
            AccountMeta::new(toro_res, false),
            AccountMeta::new(toro_mgr, false),
            AccountMeta::new(sink_toro_ata, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let cu = h.send(&payer, &[&payer], &[reg_ix]).expect("disc 1 register_or_launch_lst");
    cus.push(("lst_disc1_register", cu));

    // 2. Seed authentic core Orca Whirlpool (`mint_a < mint_b`) + PDA-owned Position NFT + bootstrap (`disc 20`)
    let toro_is_a = toro_mint.to_bytes() < lst_mint.to_bytes();
    let (mint_a, mint_b) = if toro_is_a { (toro_mint, lst_mint) } else { (lst_mint, toro_mint) };
    let core_vault_a = Pubkey::new_unique();
    let core_vault_b = Pubkey::new_unique();
    let tick_cur = if toro_is_a { 6_928 } else { -6_928 }; // ~2.0 toroSOL/LST floor ratio
    let (core_wp, _) = seed_whirlpool_pda(
        &mut h,
        empire_cfg_pk(),
        mint_a,
        mint_b,
        8,
        tick_cur,
        3_000,
        5_000_000_000,
        core_vault_a,
        core_vault_b,
    );
    seed_t22_account(&mut h, core_vault_a, mint_a, core_wp, 20_000_000_000, 0);
    seed_t22_account(&mut h, core_vault_b, mint_b, core_wp, 20_000_000_000, 0);

    let core_pos = Pubkey::new_unique();
    let core_pos_mint = Pubkey::new_unique();
    let core_pos_ata = Pubkey::new_unique();
    let pair_asset_ata = Pubkey::new_unique();
    let pair_toro_ata = Pubkey::new_unique();
    seed_position(&mut h, core_pos, core_wp, core_pos_mint, core_pos_ata, mp_pda, tick_cur - 4_000, tick_cur + 4_000, 2_000_000_000, 0, 0);
    seed_t22_account(&mut h, pair_asset_ata, lst_mint, mp_pda, 0, 0);
    seed_t22_account(&mut h, pair_toro_ata, toro_mint, mp_pda, 0, 0);

    let boot_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::BootstrapMandatoryTorosolPool {
            args: BootstrapPairArgs {
                pair_kind: PairKind::StakePoolLst as u8,
                aggro_preset: PairAggroPreset::MostAggro as u8,
                whirlpool_fee_mode: FeeLeverMode::AutoTwap as u8,
                burn_split_mode: FeeLeverMode::AutoTwap as u8,
                burn_bps: 6_000,
                creator_harvest_bps: 0,
                crank_tip_bps: 100,
                lower_width_ticks: 4_000,
                upper_width_ticks: 4_000,
                hysteresis_ticks: 400,
                min_rebalance_slots: 1,
                slot_ref_min_amount: 1_000,
                min_harvest_threshold: 1_000,
                max_spot_twap_dev_bps: 500,
                flags: 9, // FLOOR_HARD_BOUND | GRAPH_EXPAND_ENABLED
                sol_bridge_bump,
            },
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new_readonly(lst_mint, false),
            AccountMeta::new_readonly(lst_sp, false),
            AccountMeta::new_readonly(toro_sp, false),
            AccountMeta::new_readonly(core_wp, false),
            AccountMeta::new_readonly(core_pos, false),
            AccountMeta::new_readonly(core_pos_ata, false),
            AccountMeta::new_readonly(pair_asset_ata, false),
            AccountMeta::new_readonly(pair_toro_ata, false),
            AccountMeta::new_readonly(pair_asset_ata, false),
            AccountMeta::new_readonly(pair_toro_ata, false),
            AccountMeta::new(mp_pda, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let cu = h.send(&payer, &[&payer], &[boot_ix]).expect("disc 20 bootstrap");
    cus.push(("lst_disc20_bootstrap", cu));

    // 3. Real Token-2022 transfer -> accrues real withheld fees -> `disc 2` crank_harvest_and_burn!
    let trader_lst_a = Pubkey::new_unique();
    let trader_lst_b = Pubkey::new_unique();
    let lst_fee_ata = Pubkey::new_unique();
    let cranker_lst_ata = Pubkey::new_unique();
    let aux_evil_pair_ata = Pubkey::new_unique();
    seed_t22_account(&mut h, trader_lst_a, lst_mint, trader_a.pubkey(), 10_000_000_000, 0);
    seed_t22_account(&mut h, trader_lst_b, lst_mint, payer.pubkey(), 0, 0);
    seed_t22_account(&mut h, lst_fee_ata, lst_mint, lst_pda, 0, 0);
    seed_t22_account(&mut h, cranker_lst_ata, lst_mint, payer.pubkey(), 0, 0);
    // Throwaway PDA-owned token account (NOT `mp.pair_asset_ata`) for #936 regression!
    seed_t22_account(&mut h, aux_evil_pair_ata, lst_mint, mp_pda, 0, 0);

    // Transfer 5_000_000_000 LST @ 200bp -> 100_000_000 withheld on trader_lst_b!
    h.send(
        &payer,
        &[&payer, &trader_a],
        &[ix_t22_transfer_checked(trader_lst_a, lst_mint, trader_lst_b, trader_a.pubkey(), 5_000_000_000, 9)],
    )
    .expect("t22 transfer 1");

    let build_disc2 = |target_pair_ata: Pubkey, append_mp: bool| {
        let mut metas = vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(lst_pda, false),
            AccountMeta::new(lst_mint, false),
            AccountMeta::new(lst_fee_ata, false),
            AccountMeta::new(target_pair_ata, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(lst_sp, false),
            AccountMeta::new_readonly(lst_wa, false),
            AccountMeta::new(lst_res, false),
            AccountMeta::new(lst_vlist, false),
            AccountMeta::new(lst_mgr, false),
            AccountMeta::new(sink_pda, false),
            AccountMeta::new(sink_toro_ata, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(toro_wa, false),
            AccountMeta::new(toro_res, false),
            AccountMeta::new(toro_mgr, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new_readonly(clock_pk(), false),
            AccountMeta::new_readonly(stake_history_pk(), false),
            AccountMeta::new_readonly(stake_prog_pk(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new(trader_lst_b, false),
        ];
        if append_mp {
            metas.push(AccountMeta::new(mp_pda, false));
        }
        Instruction::new_with_bytes(
            pid(),
            &toro_ix::CrankHarvestAndBurn { min_torosol_burned: 1 }.data(),
            metas,
        )
    };

    // #936 adversarial: throwaway aux PDA-owned ATA with trailing ManagedPair MUST fail!
    assert!(
        h.send(&payer, &[&payer], &[build_disc2(aux_evil_pair_ata, true)]).is_err(),
        "#936: disc 2 MUST reject throwaway PDA-owned ATA != mp.pair_asset_ata"
    );

    let pre_lst_supply = read_mint_supply(&h, lst_mint);
    let pre_sink_burned = read_protocol_config(&h, pc_pda).total_torosol_burned;
    let cu = h.send(&payer, &[&payer], &[build_disc2(pair_asset_ata, true)]).expect("disc 2 with ManagedPair");
    cus.push(("lst_disc2_crank_with_mp", cu));

    let post_lst_supply = read_mint_supply(&h, lst_mint);
    let post_sink_burned = read_protocol_config(&h, pc_pda).total_torosol_burned;
    let mp_after_d2 = read_managed_pair(&h, mp_pda);
    let lst_after_d2 = read_launched_lst(&h, lst_pda);
    assert!(post_lst_supply < pre_lst_supply, "disc 2 MUST burn 60% LST raising floor");
    assert!(post_sink_burned > pre_sink_burned, "disc 2 MUST burn 10% protocol sink toroSOL");
    assert!(mp_after_d2.pending_add_liq_asset > 0, "P2-2: disc 2 MUST atomically credit ManagedPair.pending_add_liq_asset");
    assert_eq!(mp_after_d2.pending_add_liq_asset, read_tok_bal(&h, pair_asset_ata));
    assert_eq!(lst_after_d2.has_managed_pair, 1, "P2-2: disc 2 MUST set has_managed_pair = 1");

    // 4. Accrue second T22 transfer withheld fees + stranded unreserved balance + real Orca LP fees ->
    //    `disc 21` `crank_60_40(harvest_withheld_mint=true, collect_lp_fees=true)` WITH trailing writable LaunchedLst!
    h.send(
        &payer,
        &[&payer, &trader_a],
        &[ix_t22_transfer_checked(trader_lst_a, lst_mint, trader_lst_b, trader_a.pubkey(), 2_000_000_000, 9)],
    )
    .expect("t22 transfer 2");
    // Donate 20_000_000 stranded LST directly into pair_asset_ata (simulating pre-v2.1 stranded 40% tokens!)
    let mut pa_data = h.get_account_data(pair_asset_ata);
    let cur_pa = read_u64_at(&pa_data, 64);
    pa_data[64..72].copy_from_slice(&(cur_pa + 20_000_000).to_le_bytes());
    h.set_account(pair_asset_ata, 10_000_000, pa_data, pk(&TOKEN_2022_PROGRAM_ID));
    // Accrue real Orca LP fees on core position (fee_a, fee_b)
    let mut pos_data = h.get_account_data(core_pos);
    let (fee_a_core, fee_b_core) = if toro_is_a { (40_000_000u64, 80_000_000u64) } else { (80_000_000u64, 40_000_000u64) };
    pos_data[112..120].copy_from_slice(&fee_a_core.to_le_bytes());
    pos_data[136..144].copy_from_slice(&fee_b_core.to_le_bytes());
    h.set_account(core_pos, 10_000_000, pos_data, orca_pk());

    let ta_lo = Pubkey::new_unique();
    let ta_hi = Pubkey::new_unique();
    h.set_account(ta_lo, 10_000_000, vec![0u8; 64], orca_pk());
    h.set_account(ta_hi, 10_000_000, vec![0u8; 64], orca_pk());
    let caller_tip_toro = Pubkey::new_unique();
    seed_t22_account(&mut h, caller_tip_toro, toro_mint, payer.pubkey(), 0, 0);

    let pre_core_liq = read_u128_at(&h.get_account_data(core_pos), 72);
    let crank6040_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::Crank6040 {
            harvest_withheld_mint: true,
            collect_lp_fees: true,
            withheld_source_count: 1,
            hook_a_len: 0,
            hook_b_len: 0,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(mp_pda, false),
            AccountMeta::new(lst_mint, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(core_wp, false),
            AccountMeta::new(core_pos, false),
            AccountMeta::new_readonly(core_pos_ata, false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new(core_vault_a, false),
            AccountMeta::new(core_vault_b, false),
            AccountMeta::new(ta_lo, false),
            AccountMeta::new(ta_hi, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
            // remaining[0] = withheld source, remaining[1] = writable LaunchedLst backing authority!
            AccountMeta::new(trader_lst_b, false),
            AccountMeta::new(lst_pda, false),
        ],
    );
    let cu = h.send(&payer, &[&payer], &[crank6040_ix]).expect("disc 21 crank_60_40 cross-module harvest");
    cus.push(("lst_disc21_crank6040_cross", cu));

    let post_core_liq = read_u128_at(&h.get_account_data(core_pos), 72);
    let mp_after_6040 = read_managed_pair(&h, mp_pda);
    assert!(post_core_liq > pre_core_liq, "disc 21 MUST compound real LP into core Whirlpool position!");
    assert!(mp_after_6040.keeper_bounty_pool_torosol > 0, "P2-8: pre-LP bounty MUST NOT starve to 0!");
    assert!(mp_after_6040.total_asset_burned > 0 && mp_after_6040.total_torosol_burned > 0);
    assert!(mp_after_6040.pending_add_liq_asset > 0, "excess LST surplus ready for rebalance_inventory");

    // 5. `disc 29` `rebalance_inventory` (`StakePoolLst`): convert excess LST surplus -> SOL -> toroSOL!
    // Advance past 15s cooldown (v2.3 #1144/#1153 enforces per-pair slot + ts cooldown on disc 29!)
    h.set_clock(105, 1_700_000_520);
    let reb_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::RebalanceInventory { min_torosol_out: 1 }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(mp_pda, false),
            AccountMeta::new(sol_bridge_pda, false),
            AccountMeta::new(lst_sp, false),
            AccountMeta::new_readonly(lst_wa, false),
            AccountMeta::new(lst_res, false),
            AccountMeta::new(lst_mgr, false),
            AccountMeta::new(lst_mint, false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(toro_wa, false),
            AccountMeta::new(toro_res, false),
            AccountMeta::new(toro_mgr, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new_readonly(core_wp, false),
            AccountMeta::new_readonly(core_pos, false),
            AccountMeta::new_readonly(clock_pk(), false),
            AccountMeta::new_readonly(stake_history_pk(), false),
            AccountMeta::new_readonly(stake_prog_pk(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let cu = h.send(&payer, &[&payer], &[reb_ix]).expect("disc 29 rebalance_inventory StakePoolLst");
    cus.push(("lst_disc29_rebalance", cu));
    let mp_after_reb = read_managed_pair(&h, mp_pda);
    assert!(mp_after_reb.pending_add_liq_torosol > mp_after_6040.pending_add_liq_torosol);

    // 6. `disc 30` `handle_graph` — Depth first, then Width on Tier-1 Empire `LST / WSOL` bridge pool!
    let depth_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::HandleGraph {
            expand_width: false,
            is_new_edge: false,
            max_oracle_age_secs: 60,
            hook_a_len: 0,
            hook_b_len: 0,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(mp_pda, false),
            AccountMeta::new(core_wp, false),
            AccountMeta::new_readonly(empire_cfg_pk(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new(core_pos, false),
            AccountMeta::new_readonly(core_pos_ata, false),
            AccountMeta::new_readonly(mint_a, false),
            AccountMeta::new_readonly(mint_b, false),
            AccountMeta::new(if toro_is_a { pair_toro_ata } else { pair_asset_ata }, false),
            AccountMeta::new(if toro_is_a { pair_asset_ata } else { pair_toro_ata }, false),
            AccountMeta::new(core_vault_a, false),
            AccountMeta::new(core_vault_b, false),
            AccountMeta::new(ta_lo, false),
            AccountMeta::new(ta_hi, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let cu = h.send(&payer, &[&payer], &[depth_ix]).expect("disc 30 handle_graph depth");
    cus.push(("lst_disc30_depth", cu));

    // Seed secondary Tier-1 Empire bridge Whirlpool `LST / WSOL` (single-sided LST tick range for pure 40% Width expand!)
    let wsol = pk(&WSOL_MINT);
    let lst_is_ba = lst_mint.to_bytes() < wsol.to_bytes();
    let (bm_a, bm_b) = if lst_is_ba { (lst_mint, wsol) } else { (wsol, lst_mint) };
    let (btp_a, btp_b) = if lst_is_ba {
        (pk(&TOKEN_2022_PROGRAM_ID), pk(&TOKEN_PROGRAM_ID))
    } else {
        (pk(&TOKEN_PROGRAM_ID), pk(&TOKEN_2022_PROGRAM_ID))
    };
    let bv_a = Pubkey::new_unique();
    let bv_b = Pubkey::new_unique();
    let (bridge_wp, _) = seed_whirlpool_pda(&mut h, empire_cfg_pk(), bm_a, bm_b, 8, 0, 3_000, 1_000_000_000, bv_a, bv_b);
    if lst_is_ba {
        seed_t22_account(&mut h, bv_a, lst_mint, bridge_wp, 5_000_000_000, 0);
        seed_spl_account(&mut h, bv_b, wsol, bridge_wp, 5_000_000_000, true);
    } else {
        seed_spl_account(&mut h, bv_a, wsol, bridge_wp, 5_000_000_000, true);
        seed_t22_account(&mut h, bv_b, lst_mint, bridge_wp, 5_000_000_000, 0);
    }
    let pda_wsol_ata = Pubkey::new_unique();
    seed_spl_account(&mut h, pda_wsol_ata, wsol, mp_pda, 50_000_000, true);
    let bridge_pos = Pubkey::new_unique();
    let bridge_pos_mint = Pubkey::new_unique();
    let bridge_pos_ata = Pubkey::new_unique();
    seed_position(&mut h, bridge_pos, bridge_wp, bridge_pos_mint, bridge_pos_ata, mp_pda, -4_000, 4_000, 0, 0, 0);

    // Top up surplus so Width expansion deploys cleanly
    let mp_pre_w = read_managed_pair(&h, mp_pda);
    assert!(mp_pre_w.depth_allocated_total > 0);
    let width_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::HandleGraph {
            expand_width: true,
            is_new_edge: true,
            max_oracle_age_secs: 60,
            hook_a_len: 0,
            hook_b_len: 0,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(mp_pda, false),
            AccountMeta::new(bridge_wp, false),
            AccountMeta::new_readonly(empire_cfg_pk(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new(bridge_pos, false),
            AccountMeta::new_readonly(bridge_pos_ata, false),
            AccountMeta::new_readonly(bm_a, false),
            AccountMeta::new_readonly(bm_b, false),
            AccountMeta::new(if lst_is_ba { pair_asset_ata } else { pda_wsol_ata }, false),
            AccountMeta::new(if lst_is_ba { pda_wsol_ata } else { pair_asset_ata }, false),
            AccountMeta::new(bv_a, false),
            AccountMeta::new(bv_b, false),
            AccountMeta::new(ta_lo, false),
            AccountMeta::new(ta_hi, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new_readonly(btp_a, false),
            AccountMeta::new_readonly(btp_b, false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let cu = h.send(&payer, &[&payer], &[width_ix]).expect("disc 30 handle_graph width");
    cus.push(("lst_disc30_width", cu));
    let mp_after_w = read_managed_pair(&h, mp_pda);
    assert!(mp_after_w.width_allocated_total > 0 && mp_after_w.bridge_edges_count == 1);
    assert!(read_u128_at(&h.get_account_data(bridge_pos), 72) > 0, "Width position MUST hold real LP");

    // Refill `keeper_bounty_pool_torosol` via real core Orca LP fee harvest (`disc 21`) after
    // `29` + `30 Depth` + `30 Width` paid out earlier bounties, so `disc 31` + `#955` test live bounty!
    let mut pos_refill = h.get_account_data(core_pos);
    let (rf_a, rf_b) = if toro_is_a { (500_000_000u64, 0u64) } else { (0u64, 500_000_000u64) };
    pos_refill[112..120].copy_from_slice(&rf_a.to_le_bytes());
    pos_refill[136..144].copy_from_slice(&rf_b.to_le_bytes());
    h.set_account(core_pos, 10_000_000, pos_refill, orca_pk());
    let refill_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::Crank6040 {
            harvest_withheld_mint: false,
            collect_lp_fees: true,
            withheld_source_count: 0,
            hook_a_len: 0,
            hook_b_len: 0,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(mp_pda, false),
            AccountMeta::new(lst_mint, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(core_wp, false),
            AccountMeta::new(core_pos, false),
            AccountMeta::new_readonly(core_pos_ata, false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new(core_vault_a, false),
            AccountMeta::new(core_vault_b, false),
            AccountMeta::new(ta_lo, false),
            AccountMeta::new(ta_hi, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    h.send(&payer, &[&payer], &[refill_ix]).expect("refill bounty pool via disc 21");

    // 7. NEW `disc 31` `collect_graph_edge_fees` on the Width bridge Position NFT!
    let mut bp_data = h.get_account_data(bridge_pos);
    let (bf_a, bf_b) = if lst_is_ba { (12_000_000u64, 5_000_000u64) } else { (5_000_000u64, 12_000_000u64) };
    bp_data[112..120].copy_from_slice(&bf_a.to_le_bytes());
    bp_data[136..144].copy_from_slice(&bf_b.to_le_bytes());
    h.set_account(bridge_pos, 10_000_000, bp_data, orca_pk());

    let pre_bounty_bal = read_tok_bal(&h, caller_tip_toro);
    let collect_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::CollectGraphEdgeFees { hook_a_len: 0, hook_b_len: 0 }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(mp_pda, false),
            AccountMeta::new(bridge_wp, false),
            AccountMeta::new(bridge_pos, false),
            AccountMeta::new_readonly(bridge_pos_ata, false),
            AccountMeta::new_readonly(bm_a, false),
            AccountMeta::new_readonly(bm_b, false),
            AccountMeta::new(if lst_is_ba { pair_asset_ata } else { pda_wsol_ata }, false),
            AccountMeta::new(if lst_is_ba { pda_wsol_ata } else { pair_asset_ata }, false),
            AccountMeta::new(bv_a, false),
            AccountMeta::new(bv_b, false),
            AccountMeta::new(ta_lo, false),
            AccountMeta::new(ta_hi, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new_readonly(btp_a, false),
            AccountMeta::new_readonly(btp_b, false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let cu = h.send(&payer, &[&payer], &[collect_ix]).expect("disc 31 collect_graph_edge_fees");
    cus.push(("lst_disc31_collect_edge_fees", cu));

    let mp_after_31 = read_managed_pair(&h, mp_pda);
    assert!(mp_after_31.pending_slot_ref_asset > 0, "disc 31 MUST queue collected Width LST fees for 60/40!");
    assert!(read_tok_bal(&h, caller_tip_toro) > pre_bounty_bal, "disc 31 MUST pay bounded keeper bounty!");

    // #955 ADVERSARIAL REGRESSION: Fake `toroSOL / FAKE_MINT` Whirlpool at extreme `sqrt_price`
    // accruing ONLY `1` atom of `FAKE_MINT` fee (`queued_asset == 0 && queued_toro == 0`) MUST pay `0` bounty!
    let fake_mint = Pubkey::new_unique();
    seed_spl_mint(&mut h, fake_mint, Some(payer.pubkey()), 1_000_000_000, 6);
    let f_toro_is_a = toro_mint.to_bytes() < fake_mint.to_bytes();
    let (fm_a, fm_b) = if f_toro_is_a { (toro_mint, fake_mint) } else { (fake_mint, toro_mint) };
    let (ftp_a, ftp_b) = if f_toro_is_a {
        (pk(&TOKEN_2022_PROGRAM_ID), pk(&TOKEN_PROGRAM_ID))
    } else {
        (pk(&TOKEN_PROGRAM_ID), pk(&TOKEN_2022_PROGRAM_ID))
    };
    let fv_a = Pubkey::new_unique();
    let fv_b = Pubkey::new_unique();
    // Extreme tick where 1 atom of fake_mint pretends to be worth millions of toroSOL!
    let evil_tick = if f_toro_is_a { -200_000 } else { 200_000 };
    let (evil_wp, _) = seed_whirlpool_pda(&mut h, empire_cfg_pk(), fm_a, fm_b, 8, evil_tick, 3_000, 100, fv_a, fv_b);
    let pda_fake_ata = Pubkey::new_unique();
    seed_spl_account(&mut h, pda_fake_ata, fake_mint, mp_pda, 0, false);
    if f_toro_is_a {
        seed_t22_account(&mut h, fv_a, toro_mint, evil_wp, 0, 0);
        seed_spl_account(&mut h, fv_b, fake_mint, evil_wp, 100, false);
    } else {
        seed_spl_account(&mut h, fv_a, fake_mint, evil_wp, 100, false);
        seed_t22_account(&mut h, fv_b, toro_mint, evil_wp, 0, 0);
    }
    let evil_pos = Pubkey::new_unique();
    let evil_pos_mint = Pubkey::new_unique();
    let evil_pos_ata = Pubkey::new_unique();
    let (ef_a, ef_b) = if f_toro_is_a { (0u64, 1u64) } else { (1u64, 0u64) };
    seed_position(&mut h, evil_pos, evil_wp, evil_pos_mint, evil_pos_ata, mp_pda, -4_000, 4_000, 100, ef_a, ef_b);

    let pre_evil_bounty_pool = read_managed_pair(&h, mp_pda).keeper_bounty_pool_torosol;
    assert!(pre_evil_bounty_pool > 0, "bounty pool non-empty before #955 attack");
    let evil_collect_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::CollectGraphEdgeFees { hook_a_len: 0, hook_b_len: 0 }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(mp_pda, false),
            AccountMeta::new(evil_wp, false),
            AccountMeta::new(evil_pos, false),
            AccountMeta::new_readonly(evil_pos_ata, false),
            AccountMeta::new_readonly(fm_a, false),
            AccountMeta::new_readonly(fm_b, false),
            AccountMeta::new(if f_toro_is_a { pair_toro_ata } else { pda_fake_ata }, false),
            AccountMeta::new(if f_toro_is_a { pda_fake_ata } else { pair_toro_ata }, false),
            AccountMeta::new(fv_a, false),
            AccountMeta::new(fv_b, false),
            AccountMeta::new(ta_lo, false),
            AccountMeta::new(ta_hi, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new_readonly(ftp_a, false),
            AccountMeta::new_readonly(ftp_b, false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let _ = h.send(&payer, &[&payer], &[evil_collect_ix]);
    let post_evil_bounty_pool = read_managed_pair(&h, mp_pda).keeper_bounty_pool_torosol;
    assert_eq!(
        post_evil_bounty_pool, pre_evil_bounty_pool,
        "#955 CRITICAL: fake-pool 1-atom FAKE_MINT fee MUST NEVER drain keeper_bounty_pool_torosol!"
    );

    // 8. Follow-up `crank_60_40` burns 60% & compounds 40% of the Width fees collected by `disc 31`!
    let pre_burn_total = read_managed_pair(&h, mp_pda).total_asset_burned;
    let followup_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::Crank6040 {
            harvest_withheld_mint: false,
            collect_lp_fees: false,
            withheld_source_count: 0,
            hook_a_len: 0,
            hook_b_len: 0,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(mp_pda, false),
            AccountMeta::new(lst_mint, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(core_wp, false),
            AccountMeta::new(core_pos, false),
            AccountMeta::new_readonly(core_pos_ata, false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new(core_vault_a, false),
            AccountMeta::new(core_vault_b, false),
            AccountMeta::new(ta_lo, false),
            AccountMeta::new(ta_hi, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let cu = h.send(&payer, &[&payer], &[followup_ix]).expect("followup disc 21 burns Width edge fees");
    cus.push(("lst_disc21_followup_width_burn", cu));
    let mp_final = read_managed_pair(&h, mp_pda);
    assert!(mp_final.total_asset_burned > pre_burn_total && mp_final.pending_slot_ref_asset == 0);
    let pc_final = read_protocol_config(&h, pc_pda);
    let lst_final = read_launched_lst(&h, lst_pda);

    LstE2eSummary {
        cus,
        total_torosol_burned_global: pc_final.total_torosol_burned,
        mp_total_asset_burned: mp_final.total_asset_burned,
        mp_total_torosol_burned: mp_final.total_torosol_burned,
        mp_total_liq_added_asset: mp_final.total_liq_added_asset,
        mp_total_liq_added_torosol: mp_final.total_liq_added_torosol,
        mp_pending_add_liq_asset: mp_final.pending_add_liq_asset,
        mp_pending_add_liq_torosol: mp_final.pending_add_liq_torosol,
        mp_keeper_bounty_pool_torosol: mp_final.keeper_bounty_pool_torosol,
        mp_depth_allocated_total: mp_final.depth_allocated_total,
        mp_width_allocated_total: mp_final.width_allocated_total,
        mp_bridge_edges_count: mp_final.bridge_edges_count,
        core_pos_liquidity: read_u128_at(&h.get_account_data(core_pos), 72),
        bridge_pos_liquidity: read_u128_at(&h.get_account_data(bridge_pos), 72),
        lst_supply: read_mint_supply(&h, lst_mint),
        toro_supply: read_mint_supply(&h, toro_mint),
        lst_has_managed_pair: lst_final.has_managed_pair,
    }
}

#[test]
fn test_v21_launched_lst_full_e2e_diff_lean_vs_agave() {
    let otf = run_launched_lst_e2e(Harness::new_lean(JitMode::OnTheFly));
    let eager = run_launched_lst_e2e(Harness::new_lean(JitMode::Eager));
    let agave = run_launched_lst_e2e(Harness::new_agave());

    // 1. lean-svm-jit OnTheFly vs Eager: 100% BIT-EXACT CU + BIT-EXACT STATE!
    assert_eq!(otf, eager, "lean OnTheFly vs Eager mismatch!");

    // 2. lean-svm-jit vs Agave LiteSVM: 100% BIT-EXACT POST-STATE across all 15 accounting invariants
    //    (CU differs only by Agave's built-in ComputeBudget/sol_log constant <= 4,000 CU)!
    assert_eq!(otf.total_torosol_burned_global, agave.total_torosol_burned_global);
    assert_eq!(otf.mp_total_asset_burned, agave.mp_total_asset_burned);
    assert_eq!(otf.mp_total_torosol_burned, agave.mp_total_torosol_burned);
    assert_eq!(otf.mp_total_liq_added_asset, agave.mp_total_liq_added_asset);
    assert_eq!(otf.mp_total_liq_added_torosol, agave.mp_total_liq_added_torosol);
    assert_eq!(otf.mp_pending_add_liq_asset, agave.mp_pending_add_liq_asset);
    assert_eq!(otf.mp_pending_add_liq_torosol, agave.mp_pending_add_liq_torosol);
    assert_eq!(otf.mp_keeper_bounty_pool_torosol, agave.mp_keeper_bounty_pool_torosol);
    assert_eq!(otf.mp_depth_allocated_total, agave.mp_depth_allocated_total);
    assert_eq!(otf.mp_width_allocated_total, agave.mp_width_allocated_total);
    assert_eq!(otf.mp_bridge_edges_count, agave.mp_bridge_edges_count);
    assert_eq!(otf.core_pos_liquidity, agave.core_pos_liquidity);
    assert_eq!(otf.bridge_pos_liquidity, agave.bridge_pos_liquidity);
    assert_eq!(otf.lst_supply, agave.lst_supply);
    assert_eq!(otf.toro_supply, agave.toro_supply);
    assert_eq!(otf.lst_has_managed_pair, agave.lst_has_managed_pair);
    for ((name_l, cu_l), (name_a, cu_a)) in otf.cus.iter().zip(agave.cus.iter()) {
        assert_eq!(name_l, name_a);
        assert!(
            cu_l.abs_diff(*cu_a) <= 4_000,
            "CU divergence on {name_l}: lean={cu_l} vs agave={cu_a}"
        );
    }
    println!(
        "V21_LST_CROSS_MODULE_DIFF_PASS (OnTheFly===Eager===Agave state bit-exact!) lean_cus={:?} agave_cus={:?}",
        otf.cus, agave.cus
    );
}

// =============================================================================
// TEST 3: Full WrapVault (`x1` 6-dec toroUSDC + `x2` recursive toro2USDC)
//         Cross-Module 60/40 + Live Escrow/Supply Bootstrap + Wrapped
//         rebalance_inventory + 6-dec/9-dec Normalized handle_graph + disc 31
// =============================================================================

#[test]
fn test_v21_wrap_vault_x1_and_x2_full_cross_module_e2e() {
    let mut h = Harness::new_lean(JitMode::OnTheFly);
    let payer = Keypair::new();
    let user = Keypair::new();
    h.airdrop(payer.pubkey(), 20_000_000_000);
    h.airdrop(user.pubkey(), 2_000_000_000);

    let (pc_pda, _sink_pda, _sink_toro_ata, toro_res, toro_mgr) = init_base_protocol(&mut h, &payer);
    let toro_mint = pk(&TOROSOL_MINT);
    let toro_sp = pk(&TOROSOL_STAKE_POOL);
    let toro_wa = pk(&TOROSOL_WITHDRAW_AUTHORITY);
    let ea = event_auth_pda();

    // Seed 6-decimal USDC underlying mint
    let usdc_mint = Pubkey::new_unique();
    seed_spl_mint(&mut h, usdc_mint, Some(payer.pubkey()), 1_000_000_000_000, 6);
    let user_usdc = Pubkey::new_unique();
    seed_spl_account(&mut h, user_usdc, usdc_mint, user.pubkey(), 50_000_000_000, false);

    // Derive x1 `toroUSDC` WrapVault PDAs
    let vid1 = 1u64.to_le_bytes();
    let (v1_pda, _) = Pubkey::find_program_address(&[WRAP_VAULT_SEED, usdc_mint.as_ref(), &vid1], &pid());
    let (w1_mint, _) = Pubkey::find_program_address(&[WRAP_MINT_SEED, v1_pda.as_ref()], &pid());
    let (w1_escrow, _) = Pubkey::find_program_address(&[WRAP_ESCROW_SEED, v1_pda.as_ref()], &pid());
    let (w1_fee_vault, _) = Pubkey::find_program_address(&[WRAP_FEE_VAULT_SEED, v1_pda.as_ref()], &pid());
    let (w1_treasury, _) = Pubkey::find_program_address(&[WRAP_TREASURY_SEED, v1_pda.as_ref()], &pid());
    let (mp1_pda, _) = Pubkey::find_program_address(&[MANAGED_PAIR_SEED, w1_mint.as_ref()], &pid());

    let payer_toro_ata = Pubkey::new_unique();
    seed_t22_account(&mut h, payer_toro_ata, toro_mint, payer.pubkey(), 1_000_000_000, 0);

    let make_create_wrap = |unwrapped: Pubkey, unwrap_tp: Pubkey, vp: Pubkey, wm: Pubkey, esc: Pubkey, fv: Pubkey, tr: Pubkey, burn_bps: u16, parent_vault: Option<Pubkey>| {
        let mut metas = vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(vp, false),
            AccountMeta::new_readonly(unwrapped, false),
            AccountMeta::new(wm, false),
            AccountMeta::new(esc, false),
            AccountMeta::new(fv, false),
            AccountMeta::new(tr, false),
            AccountMeta::new_readonly(unwrap_tp, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new(payer_toro_ata, false),
            AccountMeta::new(toro_mint, false),
        ];
        if let Some(pv) = parent_vault {
            metas.push(AccountMeta::new_readonly(pv, false));
        }
        Instruction::new_with_bytes(
            pid(),
            &toro_ix::CreateWrappedMint {
                vault_id: 1,
                params: CreateWrappedMintParams {
                    aggro_preset: AggroPreset::MostAggro as u8,
                    fee_lever_mode: FeeLeverMode::AutoTwap as u8,
                    transfer_fee_bps: 200,
                    min_transfer_fee_bps: 50,
                    max_transfer_fee_bps: 500,
                    max_fee: 0,
                    unwrap_fee_bps: 0,
                    wrap_referral_bps: 0,
                    creator_harvest_bps: 0,
                    protocol_fee_bps: 1_000,
                    crank_tip_bps: 100,
                    burn_share_bps: burn_bps,
                    min_harvest_threshold: 1_000,
                    auction_duration_secs: 3_600,
                    auction_start_price_torosol: 10_000_000,
                    auction_min_torosol_bid: 1_000,
                    launch_fee_torosol: 10_000_000,
                    enable_transfer_hook: 0,
                    enable_slot_ref_fee: 0,
                },
            }
            .data(),
            metas,
        )
    };

    // P2-5 adversarial: `burn_share_bps = 9_001` MUST fail closed!
    assert!(
        h.send(
            &payer,
            &[&payer],
            &[make_create_wrap(usdc_mint, pk(&TOKEN_PROGRAM_ID), v1_pda, w1_mint, w1_escrow, w1_fee_vault, w1_treasury, 9_001, None)]
        )
        .is_err(),
        "P2-5: create_wrapped_mint MUST reject burn_share_bps=9001"
    );

    // 1. Create x1 `toroUSDC` (`burn_share_bps = 6000`) + recursive x2 `toro2USDC` (`wrap_depth == 2`)!
    h.send(
        &payer,
        &[&payer],
        &[make_create_wrap(usdc_mint, pk(&TOKEN_PROGRAM_ID), v1_pda, w1_mint, w1_escrow, w1_fee_vault, w1_treasury, 6_000, None)],
    )
    .expect("create x1 toroUSDC");
    assert_eq!(read_wrap_vault(&h, v1_pda).wrap_depth, 1);

    let (v2_pda, _) = Pubkey::find_program_address(&[WRAP_VAULT_SEED, w1_mint.as_ref(), &vid1], &pid());
    let (w2_mint, _) = Pubkey::find_program_address(&[WRAP_MINT_SEED, v2_pda.as_ref()], &pid());
    let (w2_escrow, _) = Pubkey::find_program_address(&[WRAP_ESCROW_SEED, v2_pda.as_ref()], &pid());
    let (w2_fee_vault, _) = Pubkey::find_program_address(&[WRAP_FEE_VAULT_SEED, v2_pda.as_ref()], &pid());
    let (w2_treasury, _) = Pubkey::find_program_address(&[WRAP_TREASURY_SEED, v2_pda.as_ref()], &pid());
    h.send(
        &payer,
        &[&payer],
        &[make_create_wrap(w1_mint, pk(&TOKEN_2022_PROGRAM_ID), v2_pda, w2_mint, w2_escrow, w2_fee_vault, w2_treasury, 6_000, Some(v1_pda))],
    )
    .expect("create x2 toro2USDC");
    assert_eq!(read_wrap_vault(&h, v2_pda).wrap_depth, 2, "recursive x2 shield stacking depth == 2");

    // 2. Wrap 10,000 USDC into x1 `toroUSDC`, transfer to accrue withheld fees, and run pre-bootstrap
    //    crank so live `escrow / supply > 1.0` BEFORE `disc 20` bootstrap!
    let user_w1 = Pubkey::new_unique();
    let user_w1_b = Pubkey::new_unique();
    let cranker_w1 = Pubkey::new_unique();
    seed_t22_account(&mut h, user_w1, w1_mint, user.pubkey(), 0, 0);
    seed_t22_account(&mut h, user_w1_b, w1_mint, payer.pubkey(), 0, 0);
    seed_t22_account(&mut h, cranker_w1, w1_mint, payer.pubkey(), 0, 0);

    let wrap_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::Wrap { amount: 10_000_000_000, min_wrapped_out: 1 }.data(),
        vec![
            AccountMeta::new(user.pubkey(), true),
            AccountMeta::new(v1_pda, false),
            AccountMeta::new(usdc_mint, false),
            AccountMeta::new(w1_mint, false),
            AccountMeta::new(w1_escrow, false),
            AccountMeta::new(user_usdc, false),
            AccountMeta::new(user_w1, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    h.send(&payer, &[&payer, &user], &[wrap_ix]).expect("disc 11 wrap x1");
    h.send(
        &payer,
        &[&payer, &user],
        &[ix_t22_transfer_checked(user_w1, w1_mint, user_w1_b, user.pubkey(), 5_000_000_000, 6)],
    )
    .expect("x1 transfer 1");

    // Pre-bootstrap standalone burn (no ManagedPair passed -> 100% burn) lifts escrow/supply > 1.0!
    let pre_boot_crank = Instruction::new_with_bytes(
        pid(),
        &toro_ix::WrapCrankHarvestAndBurn {}.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(v1_pda, false),
            AccountMeta::new(usdc_mint, false),
            AccountMeta::new(w1_mint, false),
            AccountMeta::new(w1_escrow, false),
            AccountMeta::new(w1_fee_vault, false),
            AccountMeta::new(w1_treasury, false),
            AccountMeta::new(cranker_w1, false),
            AccountMeta::new(cranker_w1, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new(user_w1_b, false),
        ],
    );
    h.send(&payer, &[&payer], &[pre_boot_crank]).expect("pre-bootstrap disc 13");
    assert!(read_tok_bal(&h, w1_escrow) > read_mint_supply(&h, w1_mint), "floor > 1.0 before bootstrap");

    // 3. `disc 20` Bootstrap `PairKind::WrappedAsset` WITH `w1_escrow` in `remaining_accounts` ->
    //    P2-7: `last_backing_ratio_x64` MUST reflect live `escrow / supply > Q64`!
    //    Use realistic 6-dec toroUSDC vs 9-dec toroSOL price: 1 toroSOL (10^9) = 150 toroUSDC (150 * 10^6)
    //    -> raw ratio (toroUSDC / toroSOL) = 0.15 -> tick ≈ -18_976 (if toroSOL is A) or +18_976 (if toroSOL is B)!
    let toro_is_a = toro_mint.to_bytes() < w1_mint.to_bytes();
    let (mint_a, mint_b) = if toro_is_a { (toro_mint, w1_mint) } else { (w1_mint, toro_mint) };
    let tick_cur = if toro_is_a { -18_976 } else { 18_976 };
    let core_vault_a = Pubkey::new_unique();
    let core_vault_b = Pubkey::new_unique();
    let (core_wp, _) = seed_whirlpool_pda(&mut h, empire_cfg_pk(), mint_a, mint_b, 8, tick_cur, 3_000, 10_000_000_000, core_vault_a, core_vault_b);
    seed_t22_account(&mut h, core_vault_a, mint_a, core_wp, 50_000_000_000, 0);
    seed_t22_account(&mut h, core_vault_b, mint_b, core_wp, 50_000_000_000, 0);

    let core_pos = Pubkey::new_unique();
    let core_pos_mint = Pubkey::new_unique();
    let core_pos_ata = Pubkey::new_unique();
    let pair_asset_ata = Pubkey::new_unique();
    let pair_toro_ata = Pubkey::new_unique();
    seed_position(&mut h, core_pos, core_wp, core_pos_mint, core_pos_ata, mp1_pda, tick_cur - 4_000, tick_cur + 4_000, 5_000_000_000, 0, 0);
    seed_t22_account(&mut h, pair_asset_ata, w1_mint, mp1_pda, 0, 0);
    seed_t22_account(&mut h, pair_toro_ata, toro_mint, mp1_pda, 0, 0);

    let (sol_bridge1, sol_bridge1_bump) = Pubkey::find_program_address(&[SOL_BRIDGE_SEED, mp1_pda.as_ref()], &pid());
    let boot_w_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::BootstrapMandatoryTorosolPool {
            args: BootstrapPairArgs {
                pair_kind: PairKind::WrappedAsset as u8,
                aggro_preset: PairAggroPreset::MostAggro as u8,
                whirlpool_fee_mode: FeeLeverMode::AutoTwap as u8,
                burn_split_mode: FeeLeverMode::AutoTwap as u8,
                burn_bps: 6_000,
                creator_harvest_bps: 0,
                crank_tip_bps: 100,
                lower_width_ticks: 4_000,
                upper_width_ticks: 4_000,
                hysteresis_ticks: 400,
                min_rebalance_slots: 1,
                slot_ref_min_amount: 1_000,
                min_harvest_threshold: 1_000,
                max_spot_twap_dev_bps: 500,
                flags: 9,
                sol_bridge_bump: sol_bridge1_bump,
            },
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new_readonly(w1_mint, false),
            AccountMeta::new_readonly(v1_pda, false),
            AccountMeta::new_readonly(toro_sp, false),
            AccountMeta::new_readonly(core_wp, false),
            AccountMeta::new_readonly(core_pos, false),
            AccountMeta::new_readonly(core_pos_ata, false),
            AccountMeta::new_readonly(pair_asset_ata, false),
            AccountMeta::new_readonly(pair_toro_ata, false),
            AccountMeta::new_readonly(pair_asset_ata, false),
            AccountMeta::new_readonly(pair_toro_ata, false),
            AccountMeta::new(mp1_pda, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new_readonly(w1_escrow, false), // P2-7 live escrow/supply!
        ],
    );
    h.send(&payer, &[&payer], &[boot_w_ix]).expect("disc 20 WrappedAsset bootstrap");
    let mp1_boot = read_managed_pair(&h, mp1_pda);
    let init_ratio = u128::from(mp1_boot.last_backing_ratio_x64[0])
        | (u128::from(mp1_boot.last_backing_ratio_x64[1]) << 64);
    assert!(init_ratio > Q64, "P2-7: WrappedAsset bootstrap MUST record live escrow/supply > Q64, got {init_ratio}");

    // 4. Transfer x1 `toroUSDC` -> `disc 13` WITH trailing `[mp1_pda(w), pair_asset_ata(w)]` ->
    //    P2-1: REAL 60% BURN / 40% AUTO-LP (NOT 100/0!) + `v1.managed_pair` bound!
    h.send(
        &payer,
        &[&payer, &user],
        &[ix_t22_transfer_checked(user_w1, w1_mint, user_w1_b, user.pubkey(), 3_000_000_000, 6)],
    )
    .expect("x1 transfer 2");
    let wrap_crank_6040 = Instruction::new_with_bytes(
        pid(),
        &toro_ix::WrapCrankHarvestAndBurn {}.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(v1_pda, false),
            AccountMeta::new(usdc_mint, false),
            AccountMeta::new(w1_mint, false),
            AccountMeta::new(w1_escrow, false),
            AccountMeta::new(w1_fee_vault, false),
            AccountMeta::new(w1_treasury, false),
            AccountMeta::new(cranker_w1, false),
            AccountMeta::new(cranker_w1, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new(user_w1_b, false),
            AccountMeta::new(mp1_pda, false),
            AccountMeta::new(pair_asset_ata, false),
        ],
    );
    h.send(&payer, &[&payer], &[wrap_crank_6040]).expect("disc 13 with ManagedPair 60/40");
    let mp1_after_d13 = read_managed_pair(&h, mp1_pda);
    assert!(mp1_after_d13.pending_add_liq_asset > 0, "P2-1: disc 13 MUST credit 40% Auto-LP to ManagedPair!");
    assert_eq!(read_wrap_vault(&h, v1_pda).managed_pair, addr(&mp1_pda), "P2-1: v.managed_pair bound");

    // 5. Transfer x1 `toroUSDC` + accrue core LP fees -> `disc 21` `crank_60_40(harvest_withheld_mint=true, collect_lp_fees=true)`
    //    WITH trailing writable `WrapVault` PDA (P2-3: ZERO `OwnerMismatch`!)
    h.send(
        &payer,
        &[&payer, &user],
        &[ix_t22_transfer_checked(user_w1, w1_mint, user_w1_b, user.pubkey(), 1_500_000_000, 6)],
    )
    .expect("x1 transfer 3");
    let mut pos_data = h.get_account_data(core_pos);
    let (fa, fb) = if toro_is_a { (30_000_000u64, 10_000_000u64) } else { (10_000_000u64, 30_000_000u64) };
    pos_data[112..120].copy_from_slice(&fa.to_le_bytes());
    pos_data[136..144].copy_from_slice(&fb.to_le_bytes());
    h.set_account(core_pos, 10_000_000, pos_data, orca_pk());

    let ta0 = Pubkey::new_unique();
    let ta1 = Pubkey::new_unique();
    let ta2 = Pubkey::new_unique();
    let oracle = Pubkey::new_unique();
    for k in [ta0, ta1, ta2, oracle] {
        h.set_account(k, 10_000_000, vec![0u8; 64], orca_pk());
    }
    let caller_tip_toro = Pubkey::new_unique();
    seed_t22_account(&mut h, caller_tip_toro, toro_mint, payer.pubkey(), 0, 0);

    let pre_liq = read_u128_at(&h.get_account_data(core_pos), 72);
    let crank6040_w = Instruction::new_with_bytes(
        pid(),
        &toro_ix::Crank6040 {
            harvest_withheld_mint: true,
            collect_lp_fees: true,
            withheld_source_count: 1,
            hook_a_len: 0,
            hook_b_len: 0,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(mp1_pda, false),
            AccountMeta::new(w1_mint, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(core_wp, false),
            AccountMeta::new(core_pos, false),
            AccountMeta::new_readonly(core_pos_ata, false),
            AccountMeta::new(pair_asset_ata, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new(core_vault_a, false),
            AccountMeta::new(core_vault_b, false),
            AccountMeta::new(ta0, false),
            AccountMeta::new(ta1, false),
            AccountMeta::new(cranker_w1, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new(cranker_w1, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new(user_w1_b, false),
            AccountMeta::new(v1_pda, false), // P2-3 writable WrapVault authority!
        ],
    );
    let cu_6040 = h.send(&payer, &[&payer], &[crank6040_w]).expect("disc 21 WrapVault cross-module harvest");
    assert!(read_u128_at(&h.get_account_data(core_pos), 72) > pre_liq, "WrapVault LP compounded");
    let mp1_post_6040 = read_managed_pair(&h, mp1_pda);
    assert!(mp1_post_6040.keeper_bounty_pool_torosol > 0, "P2-8: WrapVault pre-LP bounty > 0");

    // 6. P2-6 + #972 #3: `disc 29` `rebalance_inventory` for `PairKind::WrappedAsset`:
    //    First assert cold-TWAP (< 3 distinct-slot obs) FAILS CLOSED (`SpotTwapDeviationExceeded`)!
    let make_reb_w_ix = || {
        Instruction::new_with_bytes(
            pid(),
            &toro_ix::RebalanceInventory { min_torosol_out: 1 }.data(),
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(mp1_pda, false),
                AccountMeta::new(sol_bridge1, false),
                AccountMeta::new(v1_pda, false), // backing_account = WrapVault (#[account(mut)] in Anchor)
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new(Pubkey::new_unique(), false), // unused mut slot for WrappedAsset
                AccountMeta::new(Pubkey::new_unique(), false), // unused mut slot for WrappedAsset
                AccountMeta::new(w1_mint, false),
                AccountMeta::new(toro_sp, false),
                AccountMeta::new_readonly(toro_wa, false),
                AccountMeta::new(toro_res, false),
                AccountMeta::new(toro_mgr, false),
                AccountMeta::new(toro_mint, false),
                AccountMeta::new(pair_asset_ata, false),
                AccountMeta::new(pair_toro_ata, false),
                AccountMeta::new(caller_tip_toro, false),
                AccountMeta::new(core_wp, false), // writable Whirlpool!
                AccountMeta::new_readonly(core_pos, false),
                AccountMeta::new_readonly(clock_pk(), false),
                AccountMeta::new_readonly(stake_history_pk(), false),
                AccountMeta::new_readonly(stake_prog_pk(), false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
                AccountMeta::new_readonly(pid(), false),
                AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
                AccountMeta::new_readonly(ea, false),
                AccountMeta::new_readonly(pid(), false),
                // 10-acct Whirlpool swap tail: [vault_a, vault_b, ta0, ta1, ta2, oracle, tok_a, tok_b, memo, orca]
                AccountMeta::new(core_vault_a, false),
                AccountMeta::new(core_vault_b, false),
                AccountMeta::new(ta0, false),
                AccountMeta::new(ta1, false),
                AccountMeta::new(ta2, false),
                AccountMeta::new(oracle, false),
                AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
                AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
                AccountMeta::new_readonly(memo_pk(), false),
                AccountMeta::new_readonly(orca_pk(), false),
            ],
        )
    };
    assert!(
        h.send(&payer, &[&payer], &[make_reb_w_ix()]).is_err(),
        "#972 #3: WrappedAsset rebalance_inventory MUST reject cold TWAP (< 3 obs)!"
    );

    // Warm TWAP ring with 3 distinct-slot (>= 15s spaced) `disc 24` `crank_adaptive_fee` obs!
    for step in 1..=3u64 {
        h.set_clock(100 + step * 50, 1_700_000_500 + (step as i64) * 20);
        let warm_ix = Instruction::new_with_bytes(
            pid(),
            &toro_ix::CrankAdaptiveFee {}.data(),
            vec![
                AccountMeta::new(payer.pubkey(), true),
                AccountMeta::new(mp1_pda, false),
                AccountMeta::new_readonly(v1_pda, false),
                AccountMeta::new_readonly(toro_sp, false),
                AccountMeta::new_readonly(w1_escrow, false),
                AccountMeta::new_readonly(usdc_mint, false),
                AccountMeta::new_readonly(w1_mint, false),
                AccountMeta::new_readonly(empire_cfg_pk(), false),
                AccountMeta::new(core_wp, false),
                AccountMeta::new_readonly(orca_pk(), false),
                AccountMeta::new_readonly(ea, false),
                AccountMeta::new_readonly(pid(), false),
            ],
        );
        h.send(&payer, &[&payer], &[warm_ix]).expect("warm TWAP obs via disc 24");
    }
    let cu_reb = h.send(&payer, &[&payer], &[make_reb_w_ix()]).expect("disc 29 WrappedAsset rebalance_inventory after warm TWAP");
    let mp1_post_reb = read_managed_pair(&h, mp1_pda);
    assert!(
        mp1_post_reb.pending_add_liq_torosol > mp1_post_6040.pending_add_liq_torosol,
        "P2-6: WrappedAsset rebalance_inventory MUST convert excess toroUSDC -> toroSOL!"
    );

    // 7. P2-4: `disc 30` `handle_graph` on 6-dec `toroUSDC` / 9-dec `toroSOL` proves normalized
    //    `depth_allocated_total` in canonical 9-dec `toroSOL` atoms (NO 1000x decimal skew!)
    let pre_a_surp = mp1_post_reb.pending_add_liq_asset;
    let pre_t_surp = mp1_post_reb.pending_add_liq_torosol;
    let hg_depth = Instruction::new_with_bytes(
        pid(),
        &toro_ix::HandleGraph {
            expand_width: false,
            is_new_edge: false,
            max_oracle_age_secs: 60,
            hook_a_len: 0,
            hook_b_len: 0,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(mp1_pda, false),
            AccountMeta::new(core_wp, false),
            AccountMeta::new_readonly(empire_cfg_pk(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new(core_pos, false),
            AccountMeta::new_readonly(core_pos_ata, false),
            AccountMeta::new_readonly(mint_a, false),
            AccountMeta::new_readonly(mint_b, false),
            AccountMeta::new(if toro_is_a { pair_toro_ata } else { pair_asset_ata }, false),
            AccountMeta::new(if toro_is_a { pair_asset_ata } else { pair_toro_ata }, false),
            AccountMeta::new(core_vault_a, false),
            AccountMeta::new(core_vault_b, false),
            AccountMeta::new(ta0, false),
            AccountMeta::new(ta1, false),
            AccountMeta::new(caller_tip_toro, false),
            AccountMeta::new(pair_toro_ata, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let cu_hg = h.send(&payer, &[&payer], &[hg_depth]).expect("disc 30 6-dec/9-dec normalized depth");
    let mp1_post_hg = read_managed_pair(&h, mp1_pda);
    let spent_usdc_6 = pre_a_surp.saturating_sub(mp1_post_hg.pending_add_liq_asset);
    let spent_toro_9 = pre_t_surp.saturating_sub(mp1_post_hg.pending_add_liq_torosol);
    // Since 1 toroSOL (10^9) = 150 toroUSDC (1.5*10^8), `spent_usdc_6` valued in 9-dec toroSOL is ~6.67x `spent_usdc_6`!
    // Therefore normalized `depth_allocated_total` MUST be strictly > `spent_usdc_6 + spent_toro_9`!
    assert!(
        mp1_post_hg.depth_allocated_total > spent_usdc_6 + spent_toro_9,
        "P2-4: 6-dec toroUSDC MUST be valued in 9-dec toroSOL (got depth={}, raw_sum={})",
        mp1_post_hg.depth_allocated_total,
        spent_usdc_6 + spent_toro_9
    );
    println!(
        "V21_WRAP_X1_X2_CROSS_MODULE_PASS init_ratio_q64={} cu_6040={} cu_reb={} cu_hg={} depth_toro={} raw_sum={}",
        init_ratio,
        cu_6040,
        cu_reb,
        cu_hg,
        mp1_post_hg.depth_allocated_total,
        spent_usdc_6 + spent_toro_9
    );
}

// =============================================================================
// TEST 4: Router P2-9 Mandatory Sink Enforcement, disc 41 ManagedPair SlotRef,
//         and 1-byte disc 43 crank_router_fee_lever
// =============================================================================

#[test]
fn test_v21_router_p2_9_mandatory_sink_and_managed_pair_slot_ref() {
    let mut h = Harness::new_lean(JitMode::OnTheFly);
    let payer = Keypair::new();
    h.airdrop(payer.pubkey(), 20_000_000_000);

    let (pc_pda, sink_pda, sink_toro_ata, toro_res, toro_mgr) = init_base_protocol(&mut h, &payer);
    let toro_mint = pk(&TOROSOL_MINT);
    let toro_sp = pk(&TOROSOL_STAKE_POOL);
    let toro_wa = pk(&TOROSOL_WITHDRAW_AUTHORITY);
    let wsol = pk(&WSOL_MINT);
    let ea = event_auth_pda();

    // 1. Initialize RouterConfig with non-zero fee (`25 bps`) -> sink tail MUST now be mandatory!
    let (rc_pda, _) = Pubkey::find_program_address(&[ROUTER_CONFIG_SEED], &pid());
    let (rfv_pda, _) = Pubkey::find_program_address(&[ROUTER_FEE_VAULT_SEED], &pid());
    let init_rc_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::InitRouterConfig {
            aggro_preset: AggroPreset::MostAggro as u8,
            mode: FeeLeverMode::AutoTwap as u8,
            initial_fee_bps: 25,
            min_fee_bps: 10,
            max_fee_bps: 100,
            crank_tip_bps: 50,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(rc_pda, false),
            AccountMeta::new(rfv_pda, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    h.send(&payer, &[&payer], &[init_rc_ix]).expect("disc 42 init_router_config");

    // Pre-init router ActorRefCounter (`disc 8`) for payer
    let (router_aref_pda, _) =
        Pubkey::find_program_address(&[ACTOR_REF_SEED, rc_pda.as_ref(), payer.pubkey().as_ref()], &pid());
    let init_aref_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::InitActorRefCounter { scope: addr(&rc_pda) }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(payer.pubkey(), false),
            AccountMeta::new(router_aref_pda, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    h.send(&payer, &[&payer], &[init_aref_ix]).expect("disc 8 init router actor_ref");

    // 2. Test `disc 34` (`lst_mint_from_wsol`) WITHOUT 14-acct sink tail -> MUST FAIL CLOSED!
    let user_wsol = Pubkey::new_unique();
    let user_toro = Pubkey::new_unique();
    seed_spl_account(&mut h, user_wsol, wsol, payer.pubkey(), 5_000_000_000, true);
    seed_t22_account(&mut h, user_toro, toro_mint, payer.pubkey(), 0, 0);
    let (r_sol_bridge, _) =
        Pubkey::find_program_address(&[ROUTER_SOL_BRIDGE_SEED, payer.pubkey().as_ref()], &pid());
    let (r_wsol_bridge, _) = Pubkey::find_program_address(
        &[ROUTER_WSOL_BRIDGE_SEED, payer.pubkey().as_ref(), wsol.as_ref()],
        &pid(),
    );
    let (r_toro_bridge, _) = Pubkey::find_program_address(
        &[ROUTER_LST_BRIDGE_SEED, payer.pubkey().as_ref(), toro_mint.as_ref()],
        &pid(),
    );

    let d34_no_sink = Instruction::new_with_bytes(
        pid(),
        &toro_ix::LstMintFromWsol { amount_in: 100_000_000, min_out: 1 }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(user_wsol, false),
            AccountMeta::new(user_toro, false),
            AccountMeta::new_readonly(wsol, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(user_toro, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(toro_wa, false),
            AccountMeta::new(toro_res, false),
            AccountMeta::new(toro_mgr, false),
            AccountMeta::new(r_sol_bridge, false),
            AccountMeta::new(r_wsol_bridge, false),
            // Deliberately passing only rc_pda (omitting 14-acct sink tail) -> MUST FAIL CLOSED!
            AccountMeta::new_readonly(rc_pda, false),
        ],
    );
    assert!(
        h.send(&payer, &[&payer], &[d34_no_sink]).is_err(),
        "P2-9: disc 34 MUST fail closed when RouterConfig.fee_bps > 0 and sink tail omitted!"
    );

    // 3. Test `disc 41` (`route_via_torosol_pool`) through a live `ManagedPair` Whirlpool:
    //    Seed an asset + ManagedPair, prove omitting ManagedPair fails closed AND passing
    //    `RouterSinkTail(14) + [mp, pair_actor_ref, pair_torosol_ata]` accrues SlotRef + burns toroSOL!
    let asset_mint = Pubkey::new_unique();
    let (mp_pda, _) = Pubkey::find_program_address(&[MANAGED_PAIR_SEED, asset_mint.as_ref()], &pid());
    let (par_pda, _) = Pubkey::find_program_address(
        &[ACTOR_REF_SEED, mp_pda.as_ref(), payer.pubkey().as_ref()],
        &pid(),
    );
    let asset_sp = Pubkey::new_unique();
    let (asset_wa, asset_wa_bump) = Pubkey::find_program_address(
        &[asset_sp.as_ref(), b"withdraw"],
        &pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM),
    );
    let asset_res = Pubkey::new_unique();
    let asset_vlist = Pubkey::new_unique();
    let asset_mgr = Pubkey::new_unique();
    seed_t22_mint(&mut h, asset_mint, asset_wa, None, None, 50_000_000_000, 9, 200);
    seed_t22_account(&mut h, asset_mgr, asset_mint, Pubkey::new_unique(), 0, 0);
    seed_stake_pool(&mut h, asset_sp, asset_mint, asset_res, asset_vlist, asset_mgr, asset_wa_bump, 50_000_000_000, 50_000_000_000);
    {
        let mut d = h.get_account_data(asset_sp);
        d[1..33].copy_from_slice(payer.pubkey().as_ref());
        h.set_account(asset_sp, 10_000_000, d, pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM));
    }

    let toro_is_a = toro_mint.to_bytes() < asset_mint.to_bytes();
    let (ma, mb) = if toro_is_a { (toro_mint, asset_mint) } else { (asset_mint, toro_mint) };
    let va = Pubkey::new_unique();
    let vb = Pubkey::new_unique();
    let (wp_pk, _) = seed_whirlpool_pda(&mut h, empire_cfg_pk(), ma, mb, 8, 0, 3_000, 10_000_000_000, va, vb);
    seed_t22_account(&mut h, va, ma, wp_pk, 50_000_000_000, 0);
    seed_t22_account(&mut h, vb, mb, wp_pk, 50_000_000_000, 0);
    let pos_pk = Pubkey::new_unique();
    let pos_mint = Pubkey::new_unique();
    let pos_ata = Pubkey::new_unique();
    let pair_asset_ata = Pubkey::new_unique();
    let pair_toro_ata = Pubkey::new_unique();
    seed_position(&mut h, pos_pk, wp_pk, pos_mint, pos_ata, mp_pda, -4_000, 4_000, 5_000_000_000, 0, 0);
    seed_t22_account(&mut h, pair_asset_ata, asset_mint, mp_pda, 0, 0);
    seed_t22_account(&mut h, pair_toro_ata, toro_mint, mp_pda, 0, 0);

    let (_sb41, sb41_bump) = Pubkey::find_program_address(&[SOL_BRIDGE_SEED, mp_pda.as_ref()], &pid());
    let boot_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::BootstrapMandatoryTorosolPool {
            args: BootstrapPairArgs {
                pair_kind: PairKind::StakePoolLst as u8,
                aggro_preset: PairAggroPreset::MostAggro as u8,
                whirlpool_fee_mode: FeeLeverMode::AutoTwap as u8,
                burn_split_mode: FeeLeverMode::AutoTwap as u8,
                burn_bps: 6_000,
                creator_harvest_bps: 0,
                crank_tip_bps: 100,
                lower_width_ticks: 4_000,
                upper_width_ticks: 4_000,
                hysteresis_ticks: 400,
                min_rebalance_slots: 1,
                slot_ref_min_amount: 1_000,
                min_harvest_threshold: 1_000,
                max_spot_twap_dev_bps: 500,
                flags: 9,
                sol_bridge_bump: sb41_bump,
            },
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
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
            AccountMeta::new(mp_pda, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    h.send(&payer, &[&payer], &[boot_ix]).expect("bootstrap ManagedPair for disc 41");

    let user_asset = Pubkey::new_unique();
    seed_t22_account(&mut h, user_asset, asset_mint, payer.pubkey(), 0, 0);
    let ta0 = Pubkey::new_unique();
    let ta1 = Pubkey::new_unique();
    let ta2 = Pubkey::new_unique();
    let oracle = Pubkey::new_unique();
    for k in [ta0, ta1, ta2, oracle] {
        h.set_account(k, 10_000_000, vec![0u8; 64], orca_pk());
    }

    let router_sink_14 = vec![
        AccountMeta::new(rc_pda, false),
        AccountMeta::new(rfv_pda, false),
        AccountMeta::new(pc_pda, false),
        AccountMeta::new(router_aref_pda, false),
        AccountMeta::new(sink_pda, false),
        AccountMeta::new(sink_toro_ata, false),
        AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
        AccountMeta::new(toro_sp, false),
        AccountMeta::new_readonly(toro_wa, false),
        AccountMeta::new(toro_res, false),
        AccountMeta::new(toro_mgr, false),
        AccountMeta::new(toro_mint, false),
        AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
        AccountMeta::new_readonly(clock_pk(), false),
    ];

    let base_d41_metas = || {
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(user_wsol, false),
            AccountMeta::new(user_asset, false),
            AccountMeta::new_readonly(wsol, false),
            AccountMeta::new_readonly(asset_mint, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(toro_wa, false),
            AccountMeta::new(toro_res, false),
            AccountMeta::new(toro_mgr, false),
            AccountMeta::new(sink_toro_ata, false),
            AccountMeta::new_readonly(clock_pk(), false),
            AccountMeta::new_readonly(stake_history_pk(), false),
            AccountMeta::new_readonly(stake_prog_pk(), false),
            AccountMeta::new(r_sol_bridge, false),
            AccountMeta::new(r_wsol_bridge, false),
            AccountMeta::new(r_toro_bridge, false),
            AccountMeta::new_readonly(orca_pk(), false),
            AccountMeta::new_readonly(memo_pk(), false),
            AccountMeta::new(wp_pk, false),
            AccountMeta::new(va, false),
            AccountMeta::new(vb, false),
            AccountMeta::new(ta0, false),
            AccountMeta::new(ta1, false),
            AccountMeta::new(ta2, false),
            AccountMeta::new(oracle, false),
        ]
    };

    // Omitting ManagedPair PDA on disc 41 MUST FAIL CLOSED!
    let mut d41_no_mp = base_d41_metas();
    d41_no_mp.extend(router_sink_14.clone());
    let d41_data = toro_ix::RouteViaTorosolPool {
        amount_in: 500_000_000,
        min_out: 1,
        direction: 0,
        sqrt_price_limit: if toro_is_a { 4_295_048_016 } else { 79_226_673_515_401_279_992_447_579_061 },
    }
    .data();
    assert!(
        h.send(&payer, &[&payer], &[Instruction::new_with_bytes(pid(), &d41_data, d41_no_mp)]).is_err(),
        "P2-9: disc 41 MUST fail closed when ManagedPair PDA omitted!"
    );

    // Passing RouterSinkTail(14) + [mp_pda(w), par_pda(w), pair_toro_ata(w)] succeeds,
    // auto-initializes PairActorRef (128 B), accrues ManagedPair SlotRef, AND burns toroSOL!
    let pre_burned = read_protocol_config(&h, pc_pda).total_torosol_burned;
    let mut d41_full = base_d41_metas();
    d41_full.extend(router_sink_14.clone());
    d41_full.push(AccountMeta::new(mp_pda, false));
    d41_full.push(AccountMeta::new(par_pda, false));
    d41_full.push(AccountMeta::new(pair_toro_ata, false));
    let cu_d41 = h
        .send(&payer, &[&payer], &[Instruction::new_with_bytes(pid(), &d41_data, d41_full)])
        .expect("disc 41 with sink + ManagedPair SlotRef");
    // Second & third distinct same-slot hits trigger quadratic PR #1508 ManagedPair SlotRef!
    for bump_amt in [1u64, 2u64] {
        let d41_data_n = toro_ix::RouteViaTorosolPool {
            amount_in: 500_000_000 + bump_amt,
            min_out: 1,
            direction: 0,
            sqrt_price_limit: if toro_is_a { 4_295_048_016 } else { 79_226_673_515_401_279_992_447_579_061 },
        }
        .data();
        let mut d41_n = base_d41_metas();
        d41_n.extend(router_sink_14.clone());
        d41_n.push(AccountMeta::new(mp_pda, false));
        d41_n.push(AccountMeta::new(par_pda, false));
        d41_n.push(AccountMeta::new(pair_toro_ata, false));
        let _ = h
            .send(&payer, &[&payer], &[Instruction::new_with_bytes(pid(), &d41_data_n, d41_n)])
            .expect("disc 41 repeat same-slot hit");
    }

    let mp_post = read_managed_pair(&h, mp_pda);
    assert_eq!(h.get_account_data(par_pda).len(), 128, "disc 41 MUST auto-init 128 B PairActorRef");
    assert!(mp_post.pending_slot_ref_torosol > 0, "P2-9: disc 41 MUST accrue ManagedPair.pending_slot_ref_torosol!");
    assert!(read_protocol_config(&h, pc_pda).total_torosol_burned > pre_burned, "P2-9: disc 41 MUST burn toroSOL sink!");

    // 4. `disc 43` `crank_router_fee_lever` works with 1-byte `[43]` payload (0 dead args!)
    h.set_clock(110, 1_700_000_520);
    let d43_ix = Instruction::new_with_bytes(
        pid(),
        &[43u8],
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(rc_pda, false),
            AccountMeta::new(rfv_pda, false),
            AccountMeta::new_readonly(toro_sp, false),
            AccountMeta::new_readonly(toro_sp, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    let cu_d43 = h.send(&payer, &[&payer], &[d43_ix]).expect("disc 43 1-byte payload");
    println!(
        "V21_ROUTER_P2_9_PASS cu_d41={} cu_d43={} pending_slot_ref_toro={} par_bytes=128",
        cu_d41, cu_d43, mp_post.pending_slot_ref_torosol
    );
}

// =============================================================================
// TEST 5: `v2.2` (#999 / #1003 / #1010) Realtime StakePool SolDeposit/StakeDeposit
//         + Epoch-Bounded SolWithdrawal SetFee + accept_stake_pool_manager (disc 56)
//         + PDA manager_fee_account Burn + withdraw_sol_with_ratchet (disc 55)!
// =============================================================================

#[test]
fn test_v22_realtime_stakepool_fees_accept_manager_and_withdraw_ratchet() {
    let mut h = Harness::new_lean(JitMode::OnTheFly);
    let payer = Keypair::new_from_array([33u8; 32]);
    let trader = Keypair::new_from_array([44u8; 32]);
    h.airdrop(payer.pubkey(), 20_000_000_000);
    h.airdrop(trader.pubkey(), 10_000_000_000);

    let (pc_pda, sink_pda, sink_toro_ata, toro_res, toro_mgr) = init_base_protocol(&mut h, &payer);
    let toro_mint = pk(&TOROSOL_MINT);
    let toro_sp = pk(&TOROSOL_STAKE_POOL);
    let toro_wa = pk(&TOROSOL_WITHDRAW_AUTHORITY);
    let ea = event_auth_pda();

    // 1. Seed a StakePool initially managed by `payer` (exact live `stacc` / `toroLST-ARpP` state!)
    let lst_sp = det_pk(51);
    let (lst_wa, lst_wa_bump) = Pubkey::find_program_address(
        &[lst_sp.as_ref(), b"withdraw"],
        &pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM),
    );
    let lst_mint = det_pk(52);
    let lst_res = det_pk(53);
    let lst_vlist = det_pk(54);
    let old_mgr_fee = det_pk(55);
    let (lst_pda, _) = Pubkey::find_program_address(&[LAUNCHED_LST_SEED, lst_mint.as_ref()], &pid());
    let (mp_pda, _) = Pubkey::find_program_address(&[MANAGED_PAIR_SEED, lst_mint.as_ref()], &pid());
    let pda_fee_ata = det_pk(56);
    let pda_mgr_fee_ata = det_pk(57);
    let mp_lst_ata = det_pk(58);
    let cranker_lst_ata = det_pk(59);

    seed_t22_mint(&mut h, lst_mint, lst_wa, Some(lst_pda), Some(lst_pda), 50_000_000_000, 9, 200);
    seed_t22_account(&mut h, old_mgr_fee, lst_mint, payer.pubkey(), 0, 0);
    seed_t22_account(&mut h, pda_fee_ata, lst_mint, lst_pda, 0, 0);
    seed_t22_account(&mut h, pda_mgr_fee_ata, lst_mint, lst_pda, 0, 0);
    seed_t22_account(&mut h, mp_lst_ata, lst_mint, mp_pda, 0, 0);
    seed_t22_account(&mut h, cranker_lst_ata, lst_mint, payer.pubkey(), 0, 0);
    seed_stake_pool(
        &mut h,
        lst_sp,
        lst_mint,
        lst_res,
        lst_vlist,
        old_mgr_fee,
        lst_wa_bump,
        50_000_000_000,
        50_000_000_000,
    );
    // Set initial manager = payer (like live stacc & toroLST-ARpP before handoff!)
    let mut sp_bytes = h.get_account_data(lst_sp);
    sp_bytes[1..33].copy_from_slice(payer.pubkey().as_ref());
    h.set_account(lst_sp, 10_000_000, sp_bytes, pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM));

    // Register LST (`disc 1`, MostAggro AutoTwap, 60/40)
    let reg_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::RegisterOrLaunchLst {
            aggro_preset: AggroPreset::MostAggro as u8,
            fee_mode: FeeLeverMode::AutoTwap as u8,
            creator_harvest_bps: 0,
            burn_share_bps: 6_000,
            min_harvest_threshold: 1_000,
            min_crank_cooldown_secs: 0,
            pay_in_torosol: 0,
            torosol_launch_fee_amount: 0,
            min_torosol_burned: 1,
            allow_transfer_hook: 0,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(lst_pda, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new_readonly(lst_sp, false),
            AccountMeta::new_readonly(lst_wa, false),
            AccountMeta::new_readonly(lst_mint, false),
            AccountMeta::new_readonly(toro_mint, false),
            AccountMeta::new(sink_pda, false),
            AccountMeta::new(sink_toro_ata, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(toro_wa, false),
            AccountMeta::new(toro_res, false),
            AccountMeta::new(toro_mgr, false),
            AccountMeta::new(sink_toro_ata, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    h.send(&payer, &[&payer], &[reg_ix]).expect("disc 1 register");

    // 2. NEW `disc 56` `accept_stake_pool_manager`: co-signs SPL StakePool `SetManager` (tag 11)
    //    transferring manager + manager_fee_account into 0-custody `LaunchedLst` PDA!
    let accept_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::AcceptStakePoolManager {}.data(),
        vec![
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(lst_pda, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(lst_sp, false),
            AccountMeta::new_readonly(pda_mgr_fee_ata, false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let cu_accept = h.send(&payer, &[&payer], &[accept_ix]).expect("disc 56 accept_stake_pool_manager");
    let lst_after_acc = read_launched_lst(&h, lst_pda);
    assert_eq!(lst_after_acc.manager_fee_account, addr(&pda_mgr_fee_ata));
    assert_eq!(lst_after_acc.pool_fee_flags & 0x03, 0x03, "POOL_FEE_FLAG_INITIALIZED | PDA_MANAGER");
    let sp_after_acc = h.get_account_data(lst_sp);
    assert_eq!(&sp_after_acc[1..33], lst_pda.as_ref(), "StakePool.manager MUST be LaunchedLst PDA!");
    assert_eq!(&sp_after_acc[194..226], pda_mgr_fee_ata.as_ref(), "StakePool.manager_fee_account updated!");

    // 3. `disc 5` `crank_lst_fee_lever` with trailing `[sp_prog, lst_sp(mut)]` pushes:
    //    - SAME-SLOT REALTIME `SolDeposit` (tag 4: 0 -> 50 bp!) & `StakeDeposit` (tag 5)
    //    - Epoch-bounded `SolWithdrawal` (tag 6: 0 -> <= 15 bp!) & `StakeWithdrawal` (tag 3)
    h.set_clock(160, 1_700_000_530);
    let crank_lever_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::CrankLstFeeLever {}.data(),
        vec![
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(lst_pda, false),
            AccountMeta::new(lst_mint, false),
            AccountMeta::new_readonly(lst_sp, false),
            AccountMeta::new_readonly(toro_sp, false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
            // Trailing `[sp_prog, sp_mut]` enables realtime SetFee CPIs!
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(lst_sp, false),
        ],
    );
    let cu_lever = h.send(&payer, &[&payer], &[crank_lever_ix]).expect("disc 5 realtime SetFee CPIs");
    let lst_after_lever = read_launched_lst(&h, lst_pda);
    assert_eq!(lst_after_lever.sol_deposit_fee_bps, 50, "MostAggro realtime SolDeposit stepped 0 -> 50 bp");
    assert!(
        lst_after_lever.sol_withdrawal_fee_bps > 0 && lst_after_lever.sol_withdrawal_fee_bps <= 15,
        "Epoch-bounded SolWithdrawal MUST obey <= 15 bp off-zero cap, got {}",
        lst_after_lever.sol_withdrawal_fee_bps
    );

    // 4. Deposit SOL via `disc 9` (`deposit_sol_with_referral`) -> `SolDeposit = 50 bp` mints fee
    //    straight into PDA's `pda_mgr_fee_ata`, then `disc 2` burns 100% of `pda_mgr_fee_ata` (even with 0 T22 fees!)
    let (trader_aref, _) =
        Pubkey::find_program_address(&[ACTOR_REF_SEED, lst_mint.as_ref(), trader.pubkey().as_ref()], &pid());
    let init_ar = Instruction::new_with_bytes(
        pid(),
        &toro_ix::InitActorRefCounter { scope: addr(&lst_mint) }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(trader.pubkey(), false),
            AccountMeta::new(trader_aref, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    h.send(&payer, &[&payer], &[init_ar]).expect("init actor_ref for trader");

    let trader_lst_ata = det_pk(60);
    seed_t22_account(&mut h, trader_lst_ata, lst_mint, trader.pubkey(), 0, 0);
    let dep_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::DepositSolWithReferral {
            lamports: 2_000_000_000,
            min_lst_out: 1,
        }
        .data(),
        vec![
            AccountMeta::new(trader.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(lst_pda, false),
            AccountMeta::new(trader_aref, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(lst_sp, false),
            AccountMeta::new_readonly(lst_wa, false),
            AccountMeta::new(lst_res, false),
            AccountMeta::new(pda_mgr_fee_ata, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new(trader_lst_ata, false),
            AccountMeta::new(lst_mint, false),
            AccountMeta::new(sink_pda, false),
            AccountMeta::new(sink_toro_ata, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(toro_wa, false),
            AccountMeta::new(toro_res, false),
            AccountMeta::new(toro_mgr, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    h.send(&payer, &[&payer, &trader], &[dep_ix]).expect("disc 9 deposit with live 50bp SolDeposit fee");
    let mgr_fee_captured = read_tok_bal(&h, pda_mgr_fee_ata);
    assert_eq!(mgr_fee_captured, 10_000_000, "50 bp of 2 SOL deposit captured in PDA manager_fee_account!");

    // Burn captured `SolDeposit` fee via `disc 2` (with ZERO T22 withheld fees!) -> supply shrinks!
    let pre_sup = read_mint_supply(&h, lst_mint);
    let burn_mgr_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::CrankHarvestAndBurn { min_torosol_burned: 0 }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(lst_pda, false),
            AccountMeta::new(lst_mint, false),
            AccountMeta::new(pda_fee_ata, false),
            AccountMeta::new(mp_lst_ata, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new(cranker_lst_ata, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(lst_sp, false),
            AccountMeta::new_readonly(lst_wa, false),
            AccountMeta::new(lst_res, false),
            AccountMeta::new(lst_vlist, false),
            AccountMeta::new(pda_mgr_fee_ata, false),
            AccountMeta::new(sink_pda, false),
            AccountMeta::new(sink_toro_ata, false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(toro_wa, false),
            AccountMeta::new(toro_res, false),
            AccountMeta::new(toro_mgr, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new_readonly(clock_pk(), false),
            AccountMeta::new_readonly(stake_history_pk(), false),
            AccountMeta::new_readonly(stake_prog_pk(), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
        ],
    );
    let cu_burn_mgr = h.send(&payer, &[&payer], &[burn_mgr_ix]).expect("disc 2 sweeps & burns PDA manager_fee_account");
    assert_eq!(read_tok_bal(&h, pda_mgr_fee_ata), 0, "100% of SolDeposit fee burned!");
    assert_eq!(read_mint_supply(&h, lst_mint), pre_sup - mgr_fee_captured, "mint supply shrunk -> NAV floor raised!");

    // 5. NEW `disc 55` `withdraw_sol_with_ratchet`:
    //    Advance slot so hit 1 is human (0 ratchet), then 2 same-slot bot hits trigger PR #1508 -> burnt-toroSOL!
    h.set_clock(200, 1_700_000_550);
    let make_wd_ix = |amt: u64| {
        Instruction::new_with_bytes(
            pid(),
            &toro_ix::WithdrawSolWithRatchet {
                lst_amount: amt,
                min_sol_out: 1,
            }
            .data(),
            vec![
                AccountMeta::new(trader.pubkey(), true),
                AccountMeta::new(pc_pda, false),
                AccountMeta::new(lst_pda, false),
                AccountMeta::new(trader_aref, false),
                AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
                AccountMeta::new(lst_sp, false),
                AccountMeta::new_readonly(lst_wa, false),
                AccountMeta::new(lst_res, false),
                AccountMeta::new(pda_mgr_fee_ata, false),
                AccountMeta::new(trader_lst_ata, false),
                AccountMeta::new(lst_mint, false),
                AccountMeta::new(sink_pda, false),
                AccountMeta::new(sink_toro_ata, false),
                AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
                AccountMeta::new(toro_sp, false),
                AccountMeta::new_readonly(toro_wa, false),
                AccountMeta::new(toro_res, false),
                AccountMeta::new(toro_mgr, false),
                AccountMeta::new(toro_mint, false),
                AccountMeta::new_readonly(clock_pk(), false),
                AccountMeta::new_readonly(stake_history_pk(), false),
                AccountMeta::new_readonly(stake_prog_pk(), false),
                AccountMeta::new_readonly(sys_pk(), false),
                AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
                AccountMeta::new_readonly(ea, false),
                AccountMeta::new_readonly(pid(), false),
            ],
        )
    };
    let burned_before_wd = read_protocol_config(&h, pc_pda).total_torosol_burned;
    let cu_wd_human = h.send(&payer, &[&payer, &trader], &[make_wd_ix(200_000_000)]).expect("disc 55 human hit 1");
    assert_eq!(
        read_protocol_config(&h, pc_pda).total_torosol_burned,
        burned_before_wd,
        "Human hit 1 MUST pay 0 PR #1508 ratchet!"
    );
    let _ = h.send(&payer, &[&payer, &trader], &[make_wd_ix(200_000_001)]).expect("disc 55 hit 2");
    let cu_wd_bot = h.send(&payer, &[&payer, &trader], &[make_wd_ix(200_000_002)]).expect("disc 55 bot hit 3");
    let burned_after_wd = read_protocol_config(&h, pc_pda).total_torosol_burned;
    assert!(
        burned_after_wd > burned_before_wd,
        "disc 55 repeat same-slot bot MUST burn PR #1508 ratchet directly to burnt-toroSOL sink!"
    );
    println!(
        "V22_LAUNCHPAD_REALTIME_FEES_PASS cu_accept={} cu_lever={} cu_burn_mgr={} cu_wd_human={} cu_wd_bot={} sol_dep={}bp sol_wd={}bp ratchet_toro_burned={}",
        cu_accept,
        cu_lever,
        cu_burn_mgr,
        cu_wd_human,
        cu_wd_bot,
        lst_after_lever.sol_deposit_fee_bps,
        lst_after_lever.sol_withdrawal_fee_bps,
        burned_after_wd - burned_before_wd
    );
}

// =============================================================================
// TEST 6: `v2.2` (#999 / #1010) WrapVault Realtime `wrap_fee_bps` + Additive
//         PR #1508 Stacking + Universal Additive Router Ratchet (`disc 34` & `35`)
// =============================================================================

#[test]
fn test_v22_wrap_realtime_mint_fee_and_universal_router_ratchet() {
    let mut h = Harness::new_lean(JitMode::OnTheFly);
    let payer = Keypair::new_from_array([66u8; 32]);
    let user = Keypair::new_from_array([77u8; 32]);
    h.airdrop(payer.pubkey(), 20_000_000_000);
    h.airdrop(user.pubkey(), 5_000_000_000);

    let (pc_pda, sink_pda, sink_toro_ata, toro_res, toro_mgr) = init_base_protocol(&mut h, &payer);
    let toro_mint = pk(&TOROSOL_MINT);
    let toro_sp = pk(&TOROSOL_STAKE_POOL);
    let toro_wa = pk(&TOROSOL_WITHDRAW_AUTHORITY);
    let wsol = pk(&WSOL_MINT);
    let ea = event_auth_pda();

    // Part A: WrapVault realtime `wrap_fee_bps` + additive PR #1508 ratchet on `wrap` (`11`) & `unwrap` (`12`)!
    let usdc_mint = det_pk(71);
    seed_spl_mint(&mut h, usdc_mint, Some(payer.pubkey()), 1_000_000_000_000, 6);
    let user_usdc = det_pk(72);
    seed_spl_account(&mut h, user_usdc, usdc_mint, user.pubkey(), 50_000_000_000, false);
    let payer_toro = det_pk(73);
    seed_t22_account(&mut h, payer_toro, toro_mint, payer.pubkey(), 1_000_000_000, 0);

    let vid = 1u64.to_le_bytes();
    let (v_pda, _) = Pubkey::find_program_address(&[WRAP_VAULT_SEED, usdc_mint.as_ref(), &vid], &pid());
    let (w_mint, _) = Pubkey::find_program_address(&[WRAP_MINT_SEED, v_pda.as_ref()], &pid());
    let (w_escrow, _) = Pubkey::find_program_address(&[WRAP_ESCROW_SEED, v_pda.as_ref()], &pid());
    let (w_fv, _) = Pubkey::find_program_address(&[WRAP_FEE_VAULT_SEED, v_pda.as_ref()], &pid());
    let (w_tr, _) = Pubkey::find_program_address(&[WRAP_TREASURY_SEED, v_pda.as_ref()], &pid());
    let (w_aref, _) =
        Pubkey::find_program_address(&[ACTOR_REF_SEED, v_pda.as_ref(), user.pubkey().as_ref()], &pid());

    let create_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::CreateWrappedMint {
            vault_id: 1,
            params: CreateWrappedMintParams {
                aggro_preset: AggroPreset::MostAggro as u8,
                fee_lever_mode: FeeLeverMode::AutoTwap as u8,
                transfer_fee_bps: 200,
                min_transfer_fee_bps: 50,
                max_transfer_fee_bps: 500,
                max_fee: 0,
                unwrap_fee_bps: 50, // enables realtime wrap_fee_bps (`50..200`, init `75`!)
                wrap_referral_bps: 0,
                creator_harvest_bps: 0,
                protocol_fee_bps: 1_000,
                crank_tip_bps: 100,
                burn_share_bps: 6_000,
                min_harvest_threshold: 1_000,
                auction_duration_secs: 3_600,
                auction_start_price_torosol: 10_000_000,
                auction_min_torosol_bid: 1_000,
                launch_fee_torosol: 10_000_000,
                enable_transfer_hook: 0,
                enable_slot_ref_fee: 1,
            },
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(pc_pda, false),
            AccountMeta::new(v_pda, false),
            AccountMeta::new_readonly(usdc_mint, false),
            AccountMeta::new(w_mint, false),
            AccountMeta::new(w_escrow, false),
            AccountMeta::new(w_fv, false),
            AccountMeta::new(w_tr, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new(payer_toro, false),
            AccountMeta::new(toro_mint, false),
        ],
    );
    h.send(&payer, &[&payer], &[create_ix]).expect("disc 10 create with realtime wrap_fee_bps");
    let v_init = read_wrap_vault(&h, v_pda);
    assert_eq!(v_init.wrap_fee_flags, 0x03, "WRAP_FEE_FLAG_ENABLED | AUTO_STEP");
    assert_eq!(v_init.wrap_fee_bps, 50);
    assert_eq!(v_init.wrap_fee_min_bps, 50);
    assert_eq!(v_init.wrap_fee_max_bps, 200);

    let init_war = Instruction::new_with_bytes(
        pid(),
        &toro_ix::InitWrapActorRef {}.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(v_pda, false),
            AccountMeta::new_readonly(user.pubkey(), false),
            AccountMeta::new(w_aref, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    h.send(&payer, &[&payer], &[init_war]).expect("disc 19 init wrap actor_ref");

    let user_w = det_pk(74);
    seed_t22_account(&mut h, user_w, w_mint, user.pubkey(), 0, 0);

    let make_wrap = |amt: u64| {
        Instruction::new_with_bytes(
            pid(),
            &toro_ix::Wrap { amount: amt, min_wrapped_out: 1 }.data(),
            vec![
                AccountMeta::new(user.pubkey(), true),
                AccountMeta::new(v_pda, false),
                AccountMeta::new(usdc_mint, false),
                AccountMeta::new(w_mint, false),
                AccountMeta::new(w_escrow, false),
                AccountMeta::new(user_usdc, false),
                AccountMeta::new(user_w, false),
                AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
                AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
                AccountMeta::new_readonly(ea, false),
                AccountMeta::new_readonly(pid(), false),
                AccountMeta::new_readonly(user_w, false), // rem[0] = no referrer sentinel
                AccountMeta::new(w_aref, false),          // rem[1] = actor_ref
                AccountMeta::new(w_tr, false),            // rem[2] = protocol_fee_treasury
                AccountMeta::new_readonly(pc_pda, false), // rem[3] = live ProtocolConfig sync
            ],
        )
    };
    // Wrap 1 (human): base realtime `wrap_fee_bps = 50 bp` stays in escrow -> instant floor > 1.0!
    let cu_wrap_1 = h.send(&payer, &[&payer, &user], &[make_wrap(10_000_000_000)]).expect("wrap 1");
    let esc_1 = read_tok_bal(&h, w_escrow);
    let sup_1 = read_mint_supply(&h, w_mint);
    assert!(esc_1 > sup_1, "Realtime wrap_fee_bps MUST lift escrow/supply floor immediately on mint!");
    // Same-slot wrap 2 & 3 (bot): additive `base_realtime + slot_ref` accrues `total_slot_ref_fees > 0`!
    h.send(&payer, &[&payer, &user], &[make_wrap(1_000_000_001)]).expect("wrap 2");
    let cu_wrap_bot = h.send(&payer, &[&payer, &user], &[make_wrap(1_000_000_002)]).expect("wrap 3 (bot ratchet)");
    let v_after_wraps = read_wrap_vault(&h, v_pda);
    assert!(
        v_after_wraps.total_slot_ref_fees > 0,
        "v2.2 Wrap MUST stack additive PR #1508 ratchet on top of realtime wrap_fee_bps!"
    );
    // Same-slot unwrap (bot hit 4 on same actor_ref): additive `unwrap_fee_lever + slot_ref` retained in escrow!
    let srf_pre_unwrap = v_after_wraps.total_slot_ref_fees;
    let unwrap_ix = Instruction::new_with_bytes(
        pid(),
        &toro_ix::Unwrap { amount: 1_000_000_000, min_unwrapped_out: 1 }.data(),
        vec![
            AccountMeta::new(user.pubkey(), true),
            AccountMeta::new(v_pda, false),
            AccountMeta::new(usdc_mint, false),
            AccountMeta::new(w_mint, false),
            AccountMeta::new(w_escrow, false),
            AccountMeta::new(user_w, false),
            AccountMeta::new(user_usdc, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(ea, false),
            AccountMeta::new_readonly(pid(), false),
            AccountMeta::new(w_aref, false),
        ],
    );
    let cu_unwrap_bot = h.send(&payer, &[&payer, &user], &[unwrap_ix]).expect("unwrap 4 (bot additive ratchet)");
    let v_after_unwrap = read_wrap_vault(&h, v_pda);
    assert!(
        v_after_unwrap.total_slot_ref_fees > srf_pre_unwrap,
        "v2.2 Unwrap MUST stack additive PR #1508 ratchet on top of unwrap_fee_lever!"
    );
    assert!(v_after_unwrap.total_unwrap_fees_retained > 0);

    // Part B: Universal additive PR #1508 Router Ratchet on `disc 34` (`lst_mint_from_wsol`) & `disc 35`!
    let (rc_pda, _) = Pubkey::find_program_address(&[ROUTER_CONFIG_SEED], &pid());
    let (rfv_pda, _) = Pubkey::find_program_address(&[ROUTER_FEE_VAULT_SEED], &pid());
    let init_rc = Instruction::new_with_bytes(
        pid(),
        &toro_ix::InitRouterConfig {
            aggro_preset: AggroPreset::Balanced as u8,
            mode: FeeLeverMode::AutoTwap as u8,
            initial_fee_bps: 50,
            min_fee_bps: 10,
            max_fee_bps: 200,
            crank_tip_bps: 50,
        }
        .data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(rc_pda, false),
            AccountMeta::new(rfv_pda, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    h.send(&payer, &[&payer], &[init_rc]).expect("init router config Balanced 50bp");
    let (r_aref, _) =
        Pubkey::find_program_address(&[ACTOR_REF_SEED, rc_pda.as_ref(), payer.pubkey().as_ref()], &pid());
    let init_rar = Instruction::new_with_bytes(
        pid(),
        &toro_ix::InitActorRefCounter { scope: addr(&rc_pda) }.data(),
        vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(payer.pubkey(), false),
            AccountMeta::new(r_aref, false),
            AccountMeta::new_readonly(sys_pk(), false),
        ],
    );
    h.send(&payer, &[&payer], &[init_rar]).expect("init router actor_ref");

    let user_wsol = det_pk(75);
    let user_toro = det_pk(76);
    seed_spl_account(&mut h, user_wsol, wsol, payer.pubkey(), 10_000_000_000, true);
    seed_t22_account(&mut h, user_toro, toro_mint, payer.pubkey(), 0, 0);
    let (r_sol_bridge, _) =
        Pubkey::find_program_address(&[ROUTER_SOL_BRIDGE_SEED, payer.pubkey().as_ref()], &pid());
    let (r_wsol_bridge, _) = Pubkey::find_program_address(
        &[ROUTER_WSOL_BRIDGE_SEED, payer.pubkey().as_ref(), wsol.as_ref()],
        &pid(),
    );
    let sink_14 = vec![
        AccountMeta::new(rc_pda, false),
        AccountMeta::new(rfv_pda, false),
        AccountMeta::new(pc_pda, false),
        AccountMeta::new(r_aref, false),
        AccountMeta::new(sink_pda, false),
        AccountMeta::new(sink_toro_ata, false),
        AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
        AccountMeta::new(toro_sp, false),
        AccountMeta::new_readonly(toro_wa, false),
        AccountMeta::new(toro_res, false),
        AccountMeta::new(toro_mgr, false),
        AccountMeta::new(toro_mint, false),
        AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
        AccountMeta::new_readonly(clock_pk(), false),
    ];

    // 3 same-slot `disc 34` calls of 1 SOL each:
    // Hit 1 & 2 (human): 50 bp = 5_000_000 lamports each;
    // Hit 3 (bot): ADDITIVE 50 + 45 = 95 bp = 9_500_000 lamports (NOT swallowed by max(50,45)=50!)!
    let mut toro_deltas = Vec::new();
    for delta in [0u64, 1u64, 2u64] {
        let pre_b = read_protocol_config(&h, pc_pda).total_torosol_burned;
        let mut metas = vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(payer.pubkey(), true),
            AccountMeta::new(user_wsol, false),
            AccountMeta::new(user_toro, false),
            AccountMeta::new_readonly(wsol, false),
            AccountMeta::new(toro_mint, false),
            AccountMeta::new(user_toro, false),
            AccountMeta::new_readonly(pk(&TOKEN_PROGRAM_ID), false),
            AccountMeta::new_readonly(pk(&TOKEN_2022_PROGRAM_ID), false),
            AccountMeta::new_readonly(sys_pk(), false),
            AccountMeta::new_readonly(pk(&SANCTUM_SPL_STAKE_POOL_PROGRAM), false),
            AccountMeta::new(toro_sp, false),
            AccountMeta::new_readonly(toro_wa, false),
            AccountMeta::new(toro_res, false),
            AccountMeta::new(toro_mgr, false),
            AccountMeta::new(r_sol_bridge, false),
            AccountMeta::new(r_wsol_bridge, false),
        ];
        metas.extend(sink_14.clone());
        let ix = Instruction::new_with_bytes(
            pid(),
            &toro_ix::LstMintFromWsol {
                amount_in: 1_000_000_000 + delta,
                min_out: 1,
            }
            .data(),
            metas,
        );
        h.send(&payer, &[&payer], &[ix]).expect("disc 34 additive ratchet hit");
        toro_deltas.push(read_protocol_config(&h, pc_pda).total_torosol_burned - pre_b);
    }
    assert!(
        toro_deltas[2] > toro_deltas[0] + (toro_deltas[0] / 2),
        "v2.2 Router MUST be strictly additive (50+45=95bp > 1.5x of 50bp!), got deltas={:?}",
        toro_deltas
    );
    println!(
        "V22_WRAP_AND_ROUTER_ADDITIVE_RATCHET_PASS cu_wrap1={} cu_wrap_bot={} cu_unwrap_bot={} wrap_floor={}/{} wrap_srf={} unwrap_ret={} router_d34_burns={:?}",
        cu_wrap_1, cu_wrap_bot, cu_unwrap_bot, esc_1, sup_1, v_after_unwrap.total_slot_ref_fees, v_after_unwrap.total_unwrap_fees_retained, toro_deltas
    );
}
