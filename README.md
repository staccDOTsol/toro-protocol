<a href="https://fullstacc.fun"><img src="https://fullstacc.fun/hero.svg" alt="FullStacc Radio — Night Shift 24/7. Listen live." width="100%"></a>

▶ **[Listen live — FullStacc Radio 24/7](https://fullstacc.fun)** · [Embed the player](https://fullstacc.fun/embed) · [Stream URL](https://fullstacc.fun/stream)

---

# toro-protocol

Single unified **Anchor v2 (`anchor-lang = "=2.0.0-rc.4"`, Pinocchio `#![no_std]`)** protocol on Solana Mainnet combining:

1. **Appreciating-Floor StakePool LST Launchpad** (`programs/toro-protocol/src/launchpad.rs`): permissionless launch of Token-2022 transfer-fee SPL/Sanctum StakePool LSTs with on-chain `FeeLever` (`AutoTwap` / `Hybrid` / `CreatorSet`) and permanent `burnt-toroSOL` sink.
2. **Recursive PR #694 Appreciating Token-Wrap** (`programs/toro-protocol/src/wrap.rs`): `escrow / wrapped_supply` monotonic floor pricing for any SPL or Token-2022 asset (including recursive multi-layer wrapping, e.g. `USDC -> toroUSDC -> toro2USDC`), creator deposit/wrap referral incentives, and permissionless harvest-and-burn cranks.
3. **PDA-Held `60/40` POL & Conditional `50/50` Graph Engine** (`programs/toro-protocol/src/liq_manager.rs`): mandatory PDA-owned `Asset / toroSOL` Orca Whirlpool pairing (`60%` permanent burn / `40%` LP depth), floor-anchored recentering, adaptive LP fee levers, and `handle_graph` (disc `30`) conditional `50/50` Width-vs-Depth expansion across Tier 0 (`PreferredMember`), Tier 1 (`12Nqk2jy` `proto25` Empire), and Tier 2 (Pyth-verified canonical Orca pools).
4. **Permissionless OKX PR #4 LST & Composed Router** (`programs/toro-protocol/src/router.rs`): zero-registry `wSOL <-> SPL/T22 LST`, atomic `LST_A <-> LST_B`, and composed `wSOL <-> toroSOL <-> wrapped/launched` swaps with post-CPI balance-delta slippage enforcement and `SlotReferenceFee` (PR #1508) quadratic bot-repetition protection.
5. **1x Atomic `<= 4,096 B` Solana `TransactionV1` (`0x81`) + Truncation-Proof `emit_cpi!`**: every user and keeper flow executes in a single atomic `TransactionV1` and emits self-CPI events indexed live at **[https://torosol.fun](https://torosol.fun)**.

## Authorities, Security & Disclosures

- **Audit Status**: **Unaudited / Live Mainnet Beta**.
- **Program Upgrade Authority**: **`331nEBz4i3XjyaUHVyHnpw9xBoW7D6P1qMPnUPd76Mth`** (active during `v2.x` launchpad rollout on `toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG` / ProgramData `4jGmdfREbvB4s4sfF8HD2JMnbbJBQ6TeE73j8YvZoYcw`; the program becomes permanently immutable only after upgrade authority is frozen/revoked).
- **Per-Mint Token & LP Authorities**:
  - **Factory launches on `toroWtvp…`**: Each launched LST or wrapped asset has its **own** on-chain program PDA (`LaunchedLst` or `WrapVault`, e.g. `toroUSDC` = `54gbPDBL…`, `toro2USDC` = `7pK3m1kM…`, `toroLST-ARpP` = `CVMAcNmY…`, `stacc` = `GKezbAup…`) holding its Token-2022 `transferFeeConfigAuthority` and `withdrawWithheldAuthority`, and per-pair `ManagedPair` PDAs holding Orca Whirlpool LP NFTs (not `331n`).
  - **Flagship `toroSOL` (`Gmd2K22W…`)**: Deployed prior to `toroWtvp…` on unmodified Sanctum `SP12tWFx` (`3X1zrKG6…`); its `freezeAuthority` is permanently revoked (`None`), `mintAuthority` is the Sanctum PDA (`yGRadR1W…`), and its StakePool `manager`/`staker` + T22 fee keys are held by operator EOA `331nEBz4…6Mth` (keeper-burned by policy).
- **Dynamic Per-Mint Token-2022 Transfer Fees**: Transfer fees on launched LSTs and wrapped assets are **dynamically updated on-chain per mint** by permissionless `crank_*_fee_lever` instructions. Do NOT rely on static fee tables; always inspect live `olderTransferFee`, `newerTransferFee`, and the current epoch directly on-chain (`spl-token display <mint> --program-2022`).
- **Declared Operator Arb-Inducer Flow**: Live DEX volume across `toroSOL` and paired protocol pools includes **declared operator keeper-induced arb flow** (`github.com/staccDOTsol/torosol`) alongside organic DEX trades. Historical floor growth is distinct from new-buyer entry floor, and on-chain redemption floor is distinct from thin-pool DEX spot prices.
- **Personal / Research Forks Note**: References to `staccDOTsol/agave` or `staccDOTsol/lean-svm-jit` are strictly **personal/research forks and local SBF test toolchains**, NOT Solana mainnet validator or consensus changes.

## Live Mainnet Deployment

| Item | Mainnet Value |
|---|---|
| Program ID | [`toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG`](https://solscan.io/account/toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG) |
| ProgramData | [`4jGmdfREbvB4s4sfF8HD2JMnbbJBQ6TeE73j8YvZoYcw`](https://solscan.io/account/4jGmdfREbvB4s4sfF8HD2JMnbbJBQ6TeE73j8YvZoYcw) (`811,784` bytes allocated) |
| Upgrade Authority | [`331nEBz4i3XjyaUHVyHnpw9xBoW7D6P1qMPnUPd76Mth`](https://solscan.io/account/331nEBz4i3XjyaUHVyHnpw9xBoW7D6P1qMPnUPd76Mth) (active during `v2.x` beta) |
| Audit Status | Unaudited / Live Mainnet Beta |
| Live `v2.2` Deploy Slot / Size | Slot `476107808` · `806,736` bytes (`54` ixs incl. `disc 31`, `disc 55`, `disc 56`) · SHA-256 `f61335638addb2311a9aebd348b8b65f80ffdd6c286012f5f8d6d017acde7f9e` |
| Live `v2.2` Upgrade / Extend TXs | [Upgrade `L75BNoq…`](https://solscan.io/tx/L75BNoqTvudhTAJEQGfJiZJ2KQDhaeznC7F9MEqBqzAe89GfpcHBfMW9y1DxLFNoNJQurHKxs1U26WmsS2ZMnS8) · [Extend `5jWc4HRS…`](https://solscan.io/tx/5jWc4HRSuW9N1uUPnhz5HGNDrZy1TfwW9i4bTYHpGvFqe26GgNQS5A3ivhj9zFSUde3hVij6jYFvY3hUtft3NKra) |
| Live `disc 56` PDA Manager TXs (`2/2`) | [`toroLST-ARpP` `4qJ39cD4…`](https://solscan.io/tx/4qJ39cD4bpNwN1zi7pAz7gs1bThi49KbTQdaHSYKRzyd9U6gYUSULiGARG47AgvQAZKTFhXXaGNi8yHrnTxfPivS) · [`stacc` `3Vfvexsi…`](https://solscan.io/tx/3VfvexsiKsErTEYwCqE6dpMtWtrvVjvSuUb37xgukDeBuhcxLSayNqGgPtX5LHKjibBVjt7N78UsCMFEEaHtk8BT) |
| Initial `v2.0` Deploy TX (Slot `476023942`) | [`3Td1CENn4c91EwQNrHBm6dEXYAQ7rpimm6ARU5K6c4ZtfieaPpTutFCDyF1cWwqyQmem5UMHsPdpJPuF7kgsiCNR`](https://solscan.io/tx/3Td1CENn4c91EwQNrHBm6dEXYAQ7rpimm6ARU5K6c4ZtfieaPpTutFCDyF1cWwqyQmem5UMHsPdpJPuF7kgsiCNR) |
| `ProtocolConfig` PDA | [`5kk4kMach5poWsQcs7pqUWgyd5ALW7xAw7sLatyxfSkf`](https://solscan.io/account/5kk4kMach5poWsQcs7pqUWgyd5ALW7xAw7sLatyxfSkf) (`MostAggro`) |
| `RouterConfig` PDA | [`3fQJyGME4AJrfTCYUh1s6zP4mNGmfio7KW5hLM61UoC6`](https://solscan.io/account/3fQJyGME4AJrfTCYUh1s6zP4mNGmfio7KW5hLM61UoC6) |
| Flagship `toroSOL` Mint | [`Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt`](https://solscan.io/account/Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt) |
| BlenderVaults Mainnet Programs | `blender_vaults` [`8gyrzcYivmXj4itFgTTbXbdnusVUQRQ6AyqhQvqo8XXQ`](https://solscan.io/account/8gyrzcYivmXj4itFgTTbXbdnusVUQRQ6AyqhQvqo8XXQ) · `blender_venue` [`9ENg28pf5XrzQb9syLZyb9VWmUT4widnNyR3aaCN43k7`](https://solscan.io/account/9ENg28pf5XrzQb9syLZyb9VWmUT4widnNyR3aaCN43k7) · `blender_binary` [`55U6wiXKCSjh8YzN1hmcaag2cEmRKW7NXGVpC15dKwen`](https://solscan.io/account/55U6wiXKCSjh8YzN1hmcaag2cEmRKW7NXGVpC15dKwen) |
| BlenderVaults `toroSOL/USDC` Mainnet Accounts | Vault [`DjZvjPiaZKgmfmgZoypAME6xJKPware2RTb1d62bxFon`](https://solscan.io/account/DjZvjPiaZKgmfmgZoypAME6xJKPware2RTb1d62bxFon) · ShortPool [`GnsbrqxuWD2bgAow7DYxJAdnbEBFANmt2jjKBK7zWDJP`](https://solscan.io/account/GnsbrqxuWD2bgAow7DYxJAdnbEBFANmt2jjKBK7zWDJP) · VenueMarket [`FwX2X3iFyk41A6PwQAYnBfMCf313j4YbptgWWUbiyERi`](https://solscan.io/account/FwX2X3iFyk41A6PwQAYnBfMCf313j4YbptgWWUbiyERi) · VenueBank [`DeNZ5P3ohEDJ4YjRKEMfTPYtDLVVF2BSyLrAYGQu3xuh`](https://solscan.io/account/DeNZ5P3ohEDJ4YjRKEMfTPYtDLVVF2BSyLrAYGQu3xuh) · BinaryMarket [`HnmDxSe9Bmn1cw6LkEhPa46w3avycMMVxjRVjLqCsdDJ`](https://solscan.io/account/HnmDxSe9Bmn1cw6LkEhPa46w3avycMMVxjRVjLqCsdDJ) |
| Live App & Explorer | [https://torosol.fun](https://torosol.fun) |

### Confirmed Mainnet Gate 3 E2E Receipts (`24 / 24` Txs)

Full catalog of every confirmed mainnet transaction, created mint, StakePool, `WrapVault`, `ManagedPair`, Orca Whirlpool, `0x81` wire size, CU count, and decoded `emit_cpi!` event:

- Markdown report: [docs/MAINNET_E2E_RECEIPTS.md](docs/MAINNET_E2E_RECEIPTS.md)
- Machine-readable JSON: [receipts/mainnet_e2e_catalog.json](receipts/mainnet_e2e_catalog.json)
- Reproducible script: [scripts/mainnet_e2e_litany.ts](scripts/mainnet_e2e_litany.ts)

Highlights proved live on mainnet (`100%` `0x81` `TransactionV1`, max `1,421 B <= 4,096 B`):
- **Recursive PR #694 Shield Stack**: `USDC` -> `toroUSDC` (`FYyD1er1MQAquZBfncbVbUcoQyrcucyMLrpMTQnUwwG4`, `1.000000 -> 1.010452 USDC`, `+1.05%`) -> `toro2USDC` (`3Sa4PBbWekqtzRZ4ks8zXAyjtgR2fANCFY8nFwWkzKde`, `1.000000 -> 1.017923 toroUSDC`, `+1.79%`) = **`1.028562x` stacked USDC floor (`+2.86%`)** at Gate 3 completion (continuing to climb via live fee burns).
- **Live T22 Transfer-Fee StakePool LST Launch**: `ARpP8tFULRYiqoMmdAi4yMycVEuqgBnMkUbj8qBmE1av` on Sanctum `SP12tWFx...` StakePool `75h5aG9VPdsVrE9jjUF79zVJJgvQMdLmyHP76RUFGyrh` (`1.000000 -> 1.015192 SOL`, `+1.52%`) + atomic OKX PR #4 `swap_lst_to_lst` into `toroSOL`.
- **PDA-Held `toroUSDC / toroSOL` POL & `handle_graph` (disc `30`)**: `ManagedPair` `DnNSoB1KQrrue2rZdjDgc8eYxBU7KnE1o4AQDZPZ3LNr`, core Whirlpool `AowCFrJnuwXFCqXrukTpnrAwUsN8TjKcLLWdDg5ENrW6`, and Tier-0 `PreferredMember` Width edge `toro2USDC / toroSOL` (`BDVSAJqju1thg2KtCn3ei3QLpjqFoyKeTTo24XzzKwh8`) expanded via [`5Zfsb9qPVK...`](https://solscan.io/tx/5Zfsb9qPVKcRpTnjLjgEjpouagQ7ewySoiGpW8PCp3inkt3YYF5eyxy3rQZs5gMBwFHY6ChaDCF82DAAoH6zNDsB).

## Repository Layout

| Path | Description |
|---|---|
| `programs/toro-protocol/` | Unified Anchor v2 (Pinocchio) on-chain program (`launchpad`, `wrap`, `liq_manager`, `router`, `fee_levers`, `slot_ref_fee`, `cpi`, `state`) + `lean-svm-jit` / `litesvm` adversarial SBF tests |
| `crates/toro-common/` | Shared `#![no_std]` math, StakePool/T22/Orca layouts, PR #694 rate math, `FeeLever` TWAP ring buffer, and PR #1508 `SlotReferenceFee` ratchet |
| `packages/toro-keeper/` | Standalone open-source permissionless keeper CLI & SDK ([`@staccdot/toro-keeper`](packages/toro-keeper/README.md)) |
| `adapters/` | Zero-registry aggregator adapters ([adapters/toro_router.rs](adapters/toro_router.rs), [adapters/toro_router.ts](adapters/toro_router.ts)) matching OKX PR #4 ergonomics |
| `scripts/` | Mainnet E2E litany & receipt cataloguer ([scripts/mainnet_e2e_litany.ts](scripts/mainnet_e2e_litany.ts)) |
| `docs/` | Mainnet receipts, Anchor v2 build guide, PR #694 / PR #1508 / PR #4 technical specs, and `lean-svm-jit` Anchor v2 patch |
| `receipts/` | Structured JSON receipt catalog (`mainnet_e2e_catalog.json`) |

## Build & Test

Tests execute against **[`staccDOTsol/lean-svm-jit`](https://github.com/staccDOTsol/lean-svm-jit)** (pinned to [`adb5947`](https://github.com/staccDOTsol/lean-svm-jit/commit/adb594757eb6d47e99a3c277b7dd648458646b91) with Anchor v2 SIMD-0321 `r2`, `sol_curve_validate_point`, `CreateAccountAllowPrefund`, and `sol_log_data` support) and cross-check differentially against Agave `litesvm`.

```bash
# Build the Anchor v2 SBF binary (requires Solana platform-tools v1.57+ for rustc 1.95 MSRV)
cargo build-sbf --tools-version v1.57 --manifest-path programs/toro-protocol/Cargo.toml

# Run all unit + lean-svm-jit / LiteSVM integration & adversarial tests
cargo test --workspace

# Build & test the permissionless keeper CLI/SDK
cd packages/toro-keeper
npm install && npm run typecheck && npm run build && npm test
```

## License

Apache-2.0 (on-chain workspace) / MIT (`packages/toro-keeper`).
