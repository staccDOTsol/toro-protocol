# PR #694 (`solana-program/token-wrap#694`) - Escrow / Wrapped-Supply Rate Economics

- **PR**: `https://github.com/solana-program/token-wrap/pull/694`
- **Branch / SHA**: `staccDOTsol:rs-economics` @ `350e8db1a9bc7df1177340f3faa23277a9497835`
- **Base**: `solana-program:main` @ `1ebf3538572cdab14324191f5f2651df8daacc4c`
- **Raw diff saved at**: `docs/raw/pr694.diff` (248 lines)

## Core Formula & Invariants

Prices `Wrap` and `Unwrap` at the **`escrow / wrapped_supply`** ratio instead of a fixed 1:1.

```rust
/// Converts `amount` at `numerator / denominator`, rounding DOWN so that
/// reserve per wrapped token (`escrow / wrapped_supply`) NEVER falls.
fn convert(amount: u64, numerator: u128, denominator: u128) -> Result<u64, ProgramError> {
    u128::from(amount)
        .checked_mul(numerator)
        .and_then(|product| product.checked_div(denominator))
        .and_then(|converted| u64::try_from(converted).ok())
        .filter(|converted| *converted != 0)
        .ok_or(ProgramError::ArithmeticOverflow)
}
```

### 1. `Wrap` (`unwrapped -> wrapped`)
1. Read `reserve` (`escrow.amount`) and `supply` (`wrapped_mint.supply`) **BEFORE** crediting the escrow (or measure `actual_in = escrow_after - escrow_before` and use `reserve_before`).
2. Account for underlying Token-2022 transfer fees! In upstream PR #694:
   - `net_amount = amount - transfer_fee` (or better in `toro-wrap`: transfer first, compute `actual_in = escrow_after - escrow_before` using `reserve_before` so ANY transfer-fee or fee-on-transfer underlying Token-2022 mint is 100% exact!).
3. Compute minted wrapped tokens:
   - If `wrapped_supply == 0`: mint `actual_in` (`1:1`).
   - Else (`wrapped_supply > 0`): `wrapped_out = floor(actual_in * wrapped_supply / reserve_before)`.
4. Reject if `wrapped_out == 0` (prevents free deposit / rounding-to-zero loss) or `wrapped_out < min_wrapped_out`.
5. Proof of monotonicity:
   - `(reserve_before + actual_in) / (supply + floor(actual_in * supply / reserve_before)) >= reserve_before / supply`.
   - Since `wrapped_out <= actual_in * supply / reserve_before`, the ratio `escrow / wrapped_supply` **NEVER decreases**!

### 2. `Unwrap` (`wrapped -> unwrapped`)
1. Read `reserve` (`escrow.amount`) and `supply` (`wrapped_mint.supply`) **BEFORE** burning wrapped tokens.
2. Compute unwrapped tokens paid out:
   - `unwrapped_out = floor(amount * reserve / supply)`.
3. Reject if `unwrapped_out == 0` or `unwrapped_out < min_unwrapped_out`.
4. Burn `amount` of wrapped tokens from user (`Token2022::Burn`) and transfer `unwrapped_out` from escrow to user (`transfer_checked`).
5. Proof of monotonicity:
   - `(reserve - floor(amount * reserve / supply)) / (supply - amount) >= reserve / supply`.
   - Rounding down leaves fractional dust in `escrow` for remaining holders, so `escrow / wrapped_supply` **NEVER decreases**!

### 3. Parity & Deflation Sources
- When `escrow == wrapped_supply` (no burns, no donations), `Wrap` and `Unwrap` are **identically 1:1**.
- Backing ratio `escrow / wrapped_supply` rises strictly whenever:
  1. Wrapped tokens are **burned** (e.g., harvested Token-2022 transfer fees burned by `crank_harvest_and_burn` / `crank_60_40`, or direct user burns).
  2. Unwrapped tokens are **donated/retained in escrow** (e.g., optional `unwrap_fee_bps` kept in escrow, or direct transfers into escrow).
  3. Rounding remainders stay in escrow.

### 4. Critical Edge Cases for `toro-wrap` & `@rust-verifier`
1. **First-depositor / inflation-donation attack when `wrapped_supply == 0` & `escrow > 0`**:
   - If an attacker donates `D` unwrapped tokens into the escrow *before* the first wrap (or after all wrapped tokens are unwrapped back to `supply == 0`), PR #694's `(_, 0) => net_amount` mints `1:1` against `actual_in`, immediately giving the first wrapper claim over `D` (or if `supply = 1` and attacker donates huge `D`, subsequent small wrappers round down to `0`!).
   - **Recommended defense in `toro-wrap`**: Require an atomic bootstrap / minimum initial wrap (`MIN_INITIAL_WRAP`, e.g. `1_000` atoms) with dead-shares (or lock `DEAD_SHARES` burned/permanently unredeemable in a vault PDA) on `create_wrapped_mint`, OR explicitly enforce `reserve_before == 0` when `supply == 0` / lock non-zero dead shares so `supply` can never return to `0` or be inflated to dust-griefing levels! Document the exact invariant in code & tests.
2. **Underlying Token-2022 Transfer-Fee Safety**:
   - Measure `escrow_after - escrow_before` on `wrap` and `recipient_after - recipient_before` vs `min_unwrapped_out` on `unwrap` so underlying T22 transfer fees never cause insolvency or silent slippage violations.
3. **Reference Test Vectors from PR #694**:
   - `Wrap`: `supply = 100_000`, `escrow = 150_001`, `amount = 750` -> `floor(750 * 100_000 / 150_001) = 499` (NOT 500!).
   - `Unwrap`: `supply = 100_000`, `escrow = 150_001`, `amount = 500` -> `floor(500 * 150_001 / 100_000) = 750`.
   - Zero-output rejection: `supply = 100_000`, `escrow = 150_001`, `wrap(1)` -> `floor(100_000 / 150_001) = 0` -> **REJECTED**!
4. **DEX Compatibility Note (Board #707)**:
   - Default wrapped Token-2022 mints MUST stay strictly within `{TransferFeeConfig, MetadataPointer, TokenMetadata}` (NO mandatory `TransferHook` extension on default mints, since Raydium CLMM/CPMM still rejects `ExtensionType::TransferHook`).

## Context from Local `eat.ag` (`we-all-eat-wrap` / `pyrodrome-wrap`)
- Deployed mainnet Pinocchio implementation (`4mEQkdKdjZS7q4963gduWRVqtKhkqpWuAr6oh2GUeB35`, https://eat.ag - "Raw token in. Cooked token out"):
  - Atomic recipe/mint/vault creation + bootstrap deposit
  - R/S-priced cook & uncook with actual net transfer accounting
  - Compulsory nonzero Token-2022 transfer fees + permissionless fee harvesting/burning + fixed PDA authorities
  - Mandatory pairing with `toroSOL` + 0-custody `60/40` (`60% BURN` / `40% ADD LIQ`) in `toro-liq-manager` completes the on-chain LP execution loop that `eat.ag` left for future work!
