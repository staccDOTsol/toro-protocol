# Anchor v2 ("anchor v2 real?") - Definitive Verdict & Developer Cheat-Sheet

## 1. Goal 1 Verdict: YES, Anchor v2 IS 100% REAL & LIVE!

| Fact | Verified Value |
|---|---|
| Canonical Repo | `https://github.com/otter-sec/anchor` (`solana-foundation/anchor` HTTP-301 redirects here) |
| Published on crates.io? | **YES!** `anchor-lang = "=2.0.0-rc.4"` & `anchor-spl = "=2.0.0-rc.4"` (published `2026-11-14`, zero yanks) |
| Branch `2.0` HEAD SHA | `2cdb58ba8fd9139942ffe235ed5c5c01072138b8` (`v2.0.0-rc.4`, 2026-11-14) |
| Branch `anchor-next` HEAD SHA | `0eb42ea7bfecd68c15d89b99bd7ec67bc210cf48` (2026-11-30; ahead of rc.4 with `#5208` drop `&AccountView`, `#5327` Pinocchio heap `Vec`, `#5369` skip Borsh write-back if unchanged) |
| Underlying Pinocchio Version | **`pinocchio 0.11.2`** (`pinocchio = "0.11"`, `pinocchio-system = "0.6.1"`, `pinocchio-token = "0.6"`, `pinocchio-token-2022 = "0.3"` in BOTH `2.0` AND `anchor-next`) |
| `pinocchio 0.12.0` & SIMD-0449 Status | `pinocchio 0.12.0` WAS published `2026-10-28` (`anza-xyz/pinocchio` PR `#421`), adding `entrypoint_with_r2` / `program_entrypoint_with_r2` for **SIMD-0321 + SIMD-0449** ("Direct Account Pointers in Program Input": constant 14 CUs for any account count) and replacing `AccountView::owner()` with `owned_by()`. **HOWEVER**: (1) `pinocchio 0.12.0` release notes explicitly warn *"SIMD-0449 is not currently active on mainnet, so these macros can only be used on testnet and devnet environments"*, and (2) Anchor v2 (`2.0.0-rc.4` and `anchor-next`) has NOT bumped from `pinocchio 0.11` yet, which keeps our SBF binaries 100% mainnet-safe today! |
| Required SBF Platform Tools | **`--tools-version v1.57`** (ships `rustc 1.95.0-sbpf-solana-v1.57`; `v1.58` is also available; default `solana-cli 3.1.10` `v1.52` ships `rustc 1.89.0-dev` which FAILS `anchor-lang 2.0.0-rc.4`'s `rust-version = "1.95.0"`!) |
| Verified Live SBF Compile | **`target/deploy/toro_protocol.so` = `15,752` bytes (15.4 KiB!)**, 0 warnings, compiled in 1.05s (`rustc 1.98.1` host, `platform-tools v1.57` SBF) |
| Verified Live LiteSVM Execution | **`litesvm 0.18.2`**: `init_protocol_config` (PDA `init` + `Rent::get` + Pod write + `emit!` + error rejection) passed in 0.03s at **`3,479` CU**! |

## 2. Exact Build & Test Commands (ALWAYS pass `--tools-version v1.57`!)

```bash
# From the repository root (toro-protocol):
# Build the single unified Anchor v2 program `.so`:
cargo build-sbf --tools-version v1.57 --manifest-path programs/toro-protocol/Cargo.toml

# Run all unit + lean-svm-jit / LiteSVM integration tests:
cargo test --workspace -- --nocapture

# Run clippy:
cargo clippy --workspace --all-targets
```

> **WARNING**: Never run bare `cargo build-sbf` without `--tools-version v1.57`! Bare `cargo build-sbf` on `solana-cli 3.1.10` reverts platform-tools to `v1.52` (`rustc 1.89.0-dev`) and uninstalls `v1.57`, causing MSRV errors.

## 3. Exact Verified Workspace `Cargo.toml` Dependency Pins

Already pinned in workspace `Cargo.toml`:
```toml
anchor-lang = { version = "=2.0.0-rc.4", default-features = false, features = ["alloc", "guardrails"] }
anchor-spl = { version = "=2.0.0-rc.4", default-features = false, features = ["guardrails"] }
pinocchio = { version = "0.11", default-features = false, features = ["copy", "account-resize"] }
pinocchio-system = "0.6.1"
pinocchio-token = "0.6"
pinocchio-token-2022 = "0.3"
bytemuck = { version = "1", features = ["derive"] }
solana-program-error = "3.0.1"
solana-address = { version = "2.7.0", features = ["bytemuck", "syscalls", "curve25519", "wincode"] }
# Host-side LiteSVM 0.18 (Agave 4.3 compatible):
litesvm = "0.18.0"
solana-fee = "~4.3.0"
```

## 4. Anchor v2 Macro & API Cheat-Sheet (Zero Guesswork!)

### Core Differences from Anchor v1
1. **`#![no_std]` native** (`extern crate alloc;` only if using `alloc::vec::Vec`).
2. **NO `<'info>` LIFETIMES ANYWHERE!**
   - `#[derive(Accounts)] pub struct MyAccounts { ... }` (no `<'info>`!)
   - `Account<T>`, `BorshAccount<T>`, `Signer`, `UncheckedAccount`, `SystemAccount`, `Program<System>`, `Interface<TokenInterface>`, `InterfaceAccount<Mint>`, `InterfaceAccount<TokenAccount>`, `Sysvar<Clock>`, `Sysvar<Rent>`.
3. **Handlers take `&mut Context<T>`**:
   ```rust
   #[program]
   pub mod toro_protocol {
       use super::*;
       #[discrim = 0] // compact 1-byte discriminator (or omit for 8-byte SHA256)
       pub fn my_ix(ctx: &mut Context<MyAccounts>, amount: u64) -> Result<()> {
           Ok(())
       }
   }
   ```
4. **`Address` instead of `Pubkey`**:
   - Compile-time literal: `anchor_lang::address!("Gmd2K22W...")`
   - Fast 4×u64 compare: `anchor_lang::address_eq(&a, &b)`
   - Get address from wrapper: `ctx.accounts.payer.address()` (on `Signer`/`UncheckedAccount`/`Interface`/etc.) or `ctx.accounts.config.account().address()` (on `Account<T>`/`InterfaceAccount<T>`).
   - Access raw Pinocchio `&AccountView`: `ctx.accounts.foo.account()`.
5. **`#[account]` is ZERO-COPY `bytemuck::Pod` by default!**
   - Struct MUST satisfy `bytemuck::Pod` (no implicit padding bytes: add explicit `pub _pad: [u8; N]` so struct size is a multiple of max field alignment, and use `PodU128` / `[u64; 2]` for 16-byte values to keep 8-byte alignment!).
   - `#[account(init, payer = payer, seeds = [...], bump)]` automatically sizes fixed `#[account]` structs (`8 + size_of::<T>()`) with no `space = ...` required!
   - For variable-length borsh/wincode structs, use `#[account(borsh)]` + `BorshAccount<T>`.
6. **CRITICAL GOTCHA: `#[event]` + `emit!`**:
   - In `anchor-lang 2.0.0-rc.4`, 1-arg `emit!(MyEvent { ... })` ONLY auto-generates stack sizing if every `Address` field uses a **qualified canonical path**:
     - `anchor_lang::prelude::Address` or `solana_address::Address` (or `[u8; 32]`), **NOT** bare `Address` and **NOT** `pinocchio::address::Address`!
   - Alternatively, pass explicit stack buffer: `emit!(MyEvent { ... }, &mut anchor_lang::FixedVec::<u8, 128>::new())`.
7. **`#[error_code]` & `require!`**:
   ```rust
   #[error_code]
   pub enum ToroError {
       #[msg("Slippage exceeded")]
       SlippageExceeded,
   }
   require!(out >= min_out, ToroError::SlippageExceeded);
   // Or in #[derive(Accounts)]: #[account(constraint = ... @ ToroError::SlippageExceeded)]
   ```
8. **`ctx.remaining_accounts()`**:
   - Returns `&[AccountView]` (in `2.0.0-rc.4`, slice/vec of `AccountView`s directly; check `remaining.len()` and index `remaining[i]`).
9. **CPI Patterns**:
   - **Typed `anchor-spl` `TokenCpiExt`** (accepts BOTH Tokenkeg and Token-2022!):
     ```rust
     use anchor_spl::token::TokenCpiExt;
     let bump = [ctx.bumps.vault];
     let seeds: &[&[u8]] = &[b"vault", mint_key.as_ref(), &bump];
     let signer_seeds: &[&[&[u8]]] = &[seeds];
     ctx.accounts.token_program.transfer_checked(
         &mut ctx.accounts.from,
         &ctx.accounts.mint,
         &mut ctx.accounts.to,
         &ctx.accounts.vault_authority,
         signer_seeds,
         amount,
         decimals,
     )?;
     ctx.accounts.token_program.burn(&mut ctx.accounts.from, &mut ctx.accounts.mint, &ctx.accounts.authority, signer_seeds, amount)?;
     ctx.accounts.token_program.mint_to(&mut ctx.accounts.mint, &mut ctx.accounts.to, &ctx.accounts.vault_authority, signer_seeds, amount)?;
     ctx.accounts.token_program.sync_native(&mut ctx.accounts.wsol_ata)?;
     ```
   - **Token-2022 Extensions (`anchor_spl::token_2022_extensions`)**:
     ```rust
     use anchor_spl::token_2022_extensions as t22;
     // transfer_fee_initialize, transfer_fee_set, transfer_checked_with_fee,
     // harvest_withheld_tokens_to_mint, withdraw_withheld_tokens_from_mint,
     // withdraw_withheld_tokens_from_accounts
     let accs = t22::WithdrawWithheldTokensFromMint {
         mint: ctx.accounts.mint.cpi_handle_mut(),
         destination: ctx.accounts.dest.cpi_handle_mut(),
         authority: ctx.accounts.authority.cpi_handle(),
     };
     t22::withdraw_withheld_tokens_from_mint(
         CpiContext::<_, 3>::new_with_signer(ctx.accounts.token_program.address(), accs, signer_seeds),
     )?;
     ```
   - **Raw Pinocchio CPI (for StakePool & Orca Whirlpool V2!)**:
     ```rust
     use pinocchio::{
         cpi::{invoke_signed_with_bounds, Seed, Signer as PSigner},
         instruction::{InstructionAccount, InstructionView},
         AccountView,
     };
     // Pass `&AccountView` via `wrapper.account()`, or use `anchor_lang::cpi::unchecked_invoke_signed_fixed`
     // when an account is currently borrowed by an Anchor `Account<T>` wrapper!
     ```
     > **BORROW TIP**: If you invoke a raw CPI touching an account loaded via `Account<T>` (which holds an Anchor borrow), use `anchor_lang::cpi::unchecked_invoke_signed_fixed` OR load raw CPI accounts as `UncheckedAccount` (or `InterfaceAccount` with `.reload()` after CPI!) to avoid `AccountBorrowFailed`.

## 5. Single-Program Module Ownership Map (Board #710)

Workspace: `toro-protocol/`
Program ID: `toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG` (`programs/toro-protocol/`)

| Owner | Files | Scope |
|---|---|---|
| `@launchpad-dev` | `crates/toro-common/src/lib.rs`, `programs/toro-protocol/src/{state.rs, fee_levers.rs, slot_ref_fee.rs, cpi.rs, launchpad.rs, lib.rs}` | Constants, Pod state/errors/events, `FeeLever` (`CreatorSet`/`AutoTwap` 16-slot ring/`Hybrid`), PR #1508 `SlotReferenceFee` ratchet, raw StakePool/T22/Orca CPIs, LST launcher + `burnt-toroSOL` sink + final `lib.rs` dispatch |
| `@wrap-dev` | `programs/toro-protocol/src/wrap.rs` | PR #694 `escrow / wrapped_supply` wrapper + `wrap_referral_bps` creator incentive + `burnt-toroSOL` sink |
| `@liq-manager-dev` | `programs/toro-protocol/src/liq_manager.rs` | Mandatory `Asset / toroSOL` Orca Whirlpool pairing, 0-custody PDA `60/40` burn-vs-add-liq crank, floor-anchored `manage_liq` recenter + adaptive fee crank |
| `@router-dev` | `programs/toro-protocol/src/router.rs`, `adapters/` | PR #4 zero-registry `wSOL <-> SPL/T22 LST`, atomic `LST_A <-> LST_B`, composed `wSOL <-> toroSOL <-> wrapped/launched` routes + OKX adapter |
| `@rust-verifier` | Independent audit + `programs/toro-protocol/tests/` | Audit `toro_protocol.so`, CU benchmarks, adversarial LiteSVM suite covering all specs (`[anchor-v2-suite-pass]`) |
