# PR #1508 (`solana-program/token-2022#1508`) - `SlotReferenceFee` Quadratic Repetition Ratchet

- **PR**: `https://github.com/solana-program/token-2022/pull/1508`
- **Branch / SHA**: `staccDOTsol:slot-reference-fee` @ `3ef56faf3eb588909f6d3ffdf791cbf4bfebcde0`
- **Base**: `solana-program:main` @ `5c78c475d4fcbbb6061f9ca4a4a039f6153eba41`
- **Raw diff saved at**: `docs/raw/pr1508.diff` (2,285 lines)

## Overview
A dual-ratchet repetition fee (Solana twin of Ethereum EIP-8429 / EIP-12384) that taxes high-frequency automated extraction (pool spam, same-slot sandwiches, serial bot ladders, split-wallet bundles) quadratically while leaving casual human single-swap traders at **0 bps**!

> **DEX Compatibility Note (Board #707)**: Live `raydium-clmm` (`6d7a0f8`) and `raydium-cp-swap` (`3d69122`) still reject `ExtensionType::TransferHook`. Therefore default launched/wrapped mints keep extensions within `{TransferFeeConfig, MetadataPointer, TokenMetadata}` and implement `SlotReferenceFee` **natively inside our Anchor v2 protocol entrypoints** (`crates/toro-common::slot_reference_fee`) TODAY, with exact PR #1508 math & Pod layouts, plus forward-compatible Token-2022 extension awareness!

## Exact Constants & Formulas (Verbatim from PR #1508)

- `MAX_FEE_BASIS_POINTS: u16 = 10_000`
- `FAST_OWN_MIN: u64 = 3` (the fast ratchet ONLY bites an actor already on its **3rd own reference in the same slot**, i.e. its 2nd swap since a swap is 2 transfers; a human doing 1 swap in a busy slot pays **0** fast fee!)

### 1. Quadratic Schedule Function
```rust
fn schedule(floor: u16, cap: u16, free: u16, n: u64) -> u16 {
    if n <= u64::from(free) {
        return 0;
    }
    let raw = (floor as u128)
        .saturating_mul(n as u128)
        .saturating_mul(n as u128);
    core::cmp::min(raw, core::cmp::min(cap as u128, 10_000)) as u16
}
```
- **Validation on init**: `cap <= 10_000 && floor <= cap` (for both fast & slow schedules).
- **Fast ratchet**: `fee_basis_points(n) = schedule(floor_bps, cap_bps, free_references, n)` where `n` is the global reference ordinal in the current slot (resets to `1` when `current_slot != state.slot`).
- **Slow ratchet**: `slow_fee_basis_points(m) = schedule(slow_floor_bps, slow_cap_bps, slow_free_references, m)` where `m` is the actor's ordinal inside `window = current_slot / max(slow_window_slots, 1)` (default window = ~1 week, default `slow_free_references = 16`).

### 2. Quieter-Side Actor Rule & Anti-Dust Griefing
```rust
// Dust (< min_reference_amount) NEVER moves the global mint counter
// and NEVER increments destination's counters (prevents dust-griefing a victim's ordinal!).
// It still counts on sender's slow ratchet.
let (n, own, m) = if pre_fee_amount >= config.min_reference_amount {
    (
        config.reference(slot), // global slot counter
        min(source.reference_in_slot(slot), dest.reference_in_slot(slot)),
        min(source.reference_in_window(slot, window), dest.reference_in_window(slot, window)),
    )
} else {
    (
        0,
        0,
        min(source.reference_in_window(slot, window), dest.next_in_window(slot, window)), // dest NOT mutated!
    )
};

// Fast ratchet gated by `own >= FAST_OWN_MIN (3)`
let fast_bps = if own >= 3 { config.fee_basis_points(n) } else { 0 };
let slow_bps = config.slow_fee_basis_points(m);
let effective_bps = max(fast_bps, slow_bps);
```
- **Why `min(src, dst)` matters**: A hot pool vault has thousands of references in a slot/window. Taking `min(source_ordinal, dest_ordinal)` ensures a human trading against a busy pool vault is priced on **their own** low ordinal, NOT the vault's!

### 3. Fee Rounding (Ceiling Division, matching Token-2022 `TransferFee`)
```rust
pub fn calculate_fee_at(pre_fee_amount: u64, basis_points: u16) -> Option<u64> {
    if basis_points == 0 || pre_fee_amount == 0 {
        return Some(0);
    }
    let numerator = (pre_fee_amount as u128).checked_mul(basis_points as u128)?;
    let fee = numerator.checked_add(9_999)?.checked_div(10_000)?;
    u64::try_from(fee).ok()
}
```

### 4. Exact Pod State Layouts (for `crates/toro-common::slot_reference_fee`)
- **Mint / Global Ratchet Config (`SlotReferenceFeeConfig`)**:
  - `floor_basis_points: u16`, `cap_basis_points: u16`, `free_references: u16`
  - `slow_floor_basis_points: u16`, `slow_cap_basis_points: u16`, `slow_free_references: u16`
  - `slow_window_slots: u64`, `min_reference_amount: u64`
  - `slot: u64`, `count: u64`, `withheld_amount: u64`
  - Upstream T22 extension also pins `settler: Address`, `fee_destination: Address` (must be a `StakeProgram` account verified via `StakeMeta::parse`: tag `1|2`, `withdrawer` @ 44..76, `lockup_epoch` @ 84..92, `custodian` @ 92..124 == default if `min_lockup_epoch > 0`), `stake_withdrawer`, `stake_lockup_epoch`.
- **Per-Actor Counter (`SlotReferenceFeeAmount` / `ActorRefCounter` PDA)**:
  - `withheld_amount: u64`
  - `window: u64`, `count: u64` (slow ratchet)
  - `slot: u64`, `slot_count: u64` (fast gate)

### 5. Settlement in `toro-launchpad-v2` Suite
- In upstream PR #1508, withheld fees settle into native stake (never to an EOA).
- In `toro-launchpad-v2`, collected repetition fees settle straight into **`60/40` (`60% BURN` / `40% ADD LIQ`) + permanent `burnt-toroSOL` sink** (which is backed by live staked SOL inside `toroSOL`'s Sanctum StakePool `3X1zrKG6...`!).

### 6. Exact Reference Test Vectors from PR #1508
- `config(floor=10, cap=10_000, free=1)`:
  - `n=1 -> 0 bp`, `n=2 -> 40 bp`, `n=3 -> 90 bp`, `n=5 -> 250 bp`, `n=10 -> 1_000 bp`, `n=31 -> 9_610 bp`, `n=32 -> 10_000 bp`, `n=1_000_000 -> 10_000 bp`.
- `config(floor=10, cap=500, free=0)`: `n=1 -> 10`, `n=7 -> 490`, `n=8 -> 500`.
- Rounding up: `amount=1, bps=40 -> fee=1`; `amount=1_000_000, bps=40 -> fee=4_000`; `amount=u64::MAX, bps=10_000 -> u64::MAX`.
- Window reset: `window_slots=1_280`: `slot=100 -> window 0, m=1`; `slot=1_000 -> window 0, m=2`; `slot=1_280 -> window 1, m=1`.
- Fast gate: human swap against hot vault (`vault.slot_count = 50`, `human.slot_count = 1`) -> `own = min(50, 1) = 1 < 3` -> **fast fee = 0**!
- Dust: `amount = 999 < min_reference_amount (1_000)` -> `counts_globally == false`, destination's `slot_count` & `window count` are NOT mutated!
