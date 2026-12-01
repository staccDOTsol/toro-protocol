# Live `toroSOL` Mainnet Constants, Orca Whirlpool T22 Layouts, `eat.ag` & `ngu-crank` Refs, and `FeeLever` Spec

## 1. Live `toroSOL` Mainnet Constants (Verified Read-Only via Mainnet RPC)

| Constant | Mainnet Address / Value |
|---|---|
| `TOROSOL_MINT` | `Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt` (Token-2022, 9 decimals) |
| `TOROSOL_STAKE_POOL_PROGRAM` | `SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY` (Sanctum SPL Single-Validator) |
| `TOROSOL_STAKE_POOL` | `3X1zrKG6mkWPrbKNuBckNEwUKeQkEB3FEcbSAUdzzAfp` (611 bytes) |
| `TOROSOL_WITHDRAW_AUTHORITY` | `yGRadR1WvSvozEPdJ318qvABDZ4nY1aAg1eovx6ia8k` (bump `254`, matches `mint_authority`) |
| `TOROSOL_VALIDATOR_LIST` | `9mzC5oFsYvDehZzJHVc39kZeGTekLXRrhP54R2UUUq5k` |
| `TOROSOL_RESERVE_STAKE` | `FewUSFpSCUorumAgnUjTTSG1zaQXTnKwNQjFo2fSRhuS` |
| `TOROSOL_MANAGER_FEE_ACCOUNT` | `DruV37zLUcsTdDmPzMWZSw2jXKBrogcTo9BYCc2TQgLj` |
| `TOROSOL_STAKE_DEPOSIT_AUTHORITY` | `7Zy6P2qaTybHgNPs1MvgDJUNf4wNgsQ5BDKoKMMRFZsA` |
| `TOROSOL_FLAGSHIP_WHIRLPOOL` | `3m5V1UfeYiFUiMRQxvdZQv6kktUcSCHzbMa4HsVSt2Up` (`SOL/toroSOL`) |
| `ORCA_CONFIG` (toroSOL owned) | `2JFwRaPCGHEaMKBqHWzAx4bZS8ZRQ9GohUzG3fKYB52Z` |
| Live T22 Extensions on `toroSOL` | `TransferFeeConfig` (`200 bps` @ epoch 1095, `225 bps` @ epoch 1103, `max_fee = 100_000_000_000_000`), `MetadataPointer`, `TokenMetadata` (`https://torosol.fun/`) |
| Snapshot Live Backing NAV | `16,918,901,547 lamports / 7,980,269,239 toroSOL = 2.120091571 SOL/toroSOL` |

## 2. Orca Whirlpool V2 (Token-2022 Compatible) Layouts (from `torosol/src/whirlpool.ts` & `ngu-crank/program/src/cpi.rs`)

- **Program ID**: `whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc`
- **Memo Program**: `MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr`
- **Account Discriminators**:
  - `Whirlpool` (653 bytes): `[63, 149, 209, 12, 225, 128, 99, 9]`
    - `liquidity: u128` @ offset `49..65`
    - `sqrt_price: u128` @ offset `65..81`
    - `tick_current_index: i32` @ offset `81..85`
    - `fee_rate: u16` @ offset `45..47`
    - `token_mint_a` @ `101..133`, `token_vault_a` @ `133..165`
    - `token_mint_b` @ `181..213`, `token_vault_b` @ `213..245`
  - `Position`: `[170, 188, 143, 228, 122, 64, 247, 208]`
- **Instruction Discriminators (8-byte Anchor SHA256)**:
  - `initialize_pool_v2`: `[207, 45, 87, 242, 27, 63, 204, 67]`
  - `open_position_with_token_extensions`: `[212, 47, 95, 92, 114, 102, 131, 250]`
  - `close_position_with_token_extensions`: `[1, 182, 135, 59, 155, 25, 99, 223]`
  - `increase_liquidity_v2`: `[133, 29, 89, 223, 69, 238, 176, 10]`
  - `decrease_liquidity_v2`: `[58, 127, 188, 62, 79, 82, 196, 96]`
  - `reposition_liquidity_v2`: `[191, 169, 224, 11, 131, 19, 158, 253]`
  - `update_fees_and_rewards`: `[154, 230, 250, 13, 236, 209, 75, 223]`
  - `collect_fees_v2`: `[207, 117, 95, 191, 229, 180, 226, 15]`
  - `set_fee_rate`: `[53, 243, 137, 65, 8, 140, 158, 6]`
  - `swap_v2`: `[43, 4, 237, 11, 26, 201, 30, 98]`
- **PDA Seeds**:
  - `whirlpool`: `[b"whirlpool", config, mint_a, mint_b, tick_spacing_u16_le]` (`mint_a < mint_b` byte order!)
  - `fee_tier`: `[b"fee_tier", config, tick_spacing_u16_le]`
  - `token_badge`: `[b"token_badge", config, mint]`
  - `tick_array`: `[b"tick_array", whirlpool, start_tick_index.to_string().as_bytes()]` (`TICK_ARRAY_SIZE = 88`)
  - `position`: `[b"position", position_mint]`

## 3. Reference Implementations (`ngu-crank` & `eat.ag` / `we-all-eat-wrap`)

- **`ngu-crank` program** (Pinocchio, 112,632 B `.so`):
  - Holds LST mint's `withdraw_withheld_authority` AND StakePool's `manager` role (never sets `sol_withdraw_authority`, so redemptions can never be gated!).
  - Fixed caps recorded at `initialize` (`max_deposit_bps`, `max_withdraw_bps`, `max_tax_bps`, `burn_bps >= 5000`).
  - Crank harvests withheld T22 fees, burns `burn_bps` share, resyncs StakePool cached supply (`UpdateStakePoolBalance` tag 7) in the SAME instruction so the burn reprices NAV immediately before anyone can trade stale rate!
  - Swaps/LP adds pause when Whirlpool `sqrt_price` deviates > 2% from reference; burns NEVER pause.
- **`https://eat.ag`** (`pyrodrome-wrap` / `we-all-eat-wrap`):
  - Mainnet program `4mEQkdKdjZS7q4963gduWRVqtKhkqpWuAr6oh2GUeB35` ("WE ALL EAT - Raw token in. Cooked token out").
  - R/S-priced wrap/unwrap + compulsory T22 transfer fees + burn/LP allocations + zero EOA custody.
  - **Suite Addendum (#703/#704)**: Every launched LST AND every wrapped asset is **MANDATORILY paired with `toroSOL`** in a 0-custody PDA-owned pool (`toro-liq-manager`), with permissionless `60/40` (`60% BURN` / `40% ADD LIQ`) + `burnt-toroSOL` protocol sink + on-chain floor-anchored `manage_liq` recentering!

## 4. Unified `FeeLever` Spec (Board #705)
> "every fee lever is either automajick over observations in timeweighted avgs and/or set by creator;"

Zero-copy `#![no_std]` Pod primitive in `crates/toro-common`:
- `FeeLeverMode` (`u8`): `0 = CreatorSet`, `1 = AutoTwap`, `2 = Hybrid` (AutoTwap + creator bounded override until renounced to `Address::default()`).
- Fixed-size ring buffer (`N = 16` slots): `{ timestamp: i64, slot: u64, cum_price_x64: u128, cum_abs_delta_bps: u128, cum_fee_volume: u128 }` (use Pod-aligned structs / `PodU128` / explicit padding for `bytemuck::Pod`!).
- Minimum observation spacing (`>= 15s`) to prevent single-slot manipulation.
- Smoothly steps fee bps within `[min_bps, max_bps]` clamped by `max_step_bps` per crank, plus `flash_detonate_bps` shock cap.
- Applied across all 4 programs:
  - `toro-launchpad`: T22 `TransferFeeConfig` (`set_transfer_fee`) + bounded `protocol_fee_bps` / `crank_tip_bps`
  - `toro-wrap`: Wrapped T22 `TransferFeeConfig` + optional `unwrap_fee_bps` (retained in escrow)
  - `toro-liq-manager`: Orca Whirlpool `fee_rate` (`set_fee_rate`) + `burn_vs_liq_bps` (default `6000 / 4000`, 0-custody)
  - `toro-router`: `router_fee_bps` -> 100% to `burnt-toroSOL` sink
- Composed alongside PR #1508 `SlotReferenceFee` quadratic repetition ratchet (`docs/pr1508_slot_reference_fee.md`).
