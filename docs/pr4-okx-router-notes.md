# PR #4 (`okxlabs/Web3-DEX-Router-Solana-V1#4`) - Permissionless LST Router Adapter

- **PR**: `https://github.com/okxlabs/Web3-DEX-Router-Solana-V1/pull/4`
- **Branch / SHA**: `staccDOTsol:feat/permissionless-lst-adapter` @ `a959b205c034a4391182995f8e5924fa781efd2f`
- **Base**: `okxlabs:main` @ `677d3eced859d12629e354eb320ab301710002e5`
- **Raw diff saved at**: `docs/raw/pr4.diff` (511 lines)

## Problem Solved
Legacy Sanctum router (`stkitrT1Uoy18Dk1fTrgPw8W6MVzoCfYoAFT4MLsmhq`) requires a per-mint router fee account that cannot be created for Token-2022 LST mints (failing on mainnet with `InvalidAccountData`). The `permissionlessLST` router (`9XPcSKi9zHn2eqZGUFEDpPC5PBF1oAu3NhyzTrkoe3h3`) eliminates ALL registries, curator listings, and admin signatures, routing **any** public SPL-family StakePool LST (both legacy SPL and Token-2022 including transfer-fee mints!).

## Security Pinning (MUST match in `toro-router` & `toro-common`)

### Pinned StakePool Programs (ONLY these 3 allowed)
| Program | Address |
|---|---|
| SPL Stake Pool | `SPoo1Ku8WFXoNDMHPsrGSTSG1Y47rzgn41SLUNakuHy` |
| Sanctum SPL (Single-Validator) | `SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY` |
| Sanctum SPL Multi-Validator | `SPMBzsVUuoHA4Jm6KunbsotaahvVikZs1JyTW6iJvbn` |

### On-Chain Verification Checklist (Zero-Trust)
1. Assert `stake_pool_program` is one of the 3 pinned IDs (and executable).
2. Assert `stake_pool` is owned by `stake_pool_program`, `data.len() > 330`, `data[0] == 1` (`AccountType::StakePool`).
3. Re-derive `withdraw_authority = PDA([stake_pool, b"withdraw"], stake_pool_program)` on-chain and verify equality against the passed `withdraw_authority` account AND the LST mint's `mint_authority`.
4. Read StakePool fixed header offsets (`pool_mint` @ 162, `reserve_stake` @ 130, `manager_fee_account` @ 194, `token_program_id` @ 226) and assert exact match with passed accounts.
5. **Post-CPI Destination Balance Delta**: Snapshot `dest_before`, execute CPI, reload `dest_after`, compute `actual_out = dest_after.checked_sub(dest_before)`, assert `actual_out >= min_amount_out` (and `actual_out > 0`), making routes 100% immune to Token-2022 transfer-fee under-delivery!

## PR #4 Wire Format & Account Layouts (for OKX Adapter Parity)

### Instruction Data (17 bytes)
`[tag: u8, amount_in: u64 LE, minimum_out: u64 LE]`
- `tag = 34`: `PermissionlessLstMint` (`wSOL -> LST`)
- `tag = 35`: `PermissionlessLstRedeem` (`LST -> wSOL`)
- (`tag = 33`: permissionless creation of `referral = ["fee", lst_mint]` PDA)
- Aggregator adapter passes `minimum_out = 1` and enforces route-level `min_amount_out`.

### Mint Accounts (`MINT_ACCOUNTS_LEN = 17` in OKX adapter; 16 passed to router CPI)
0. `dex_program_id` (adapter only, router program ID)
1. `swap_authority` (signer + payer; passed twice in router CPI: payer[w,s], token_authority[s])
2. `wsol_source` [w] (mint must match `wsol_mint`, supports legacy `So111...112` or T22 native)
3. `lst_destination` [w] (mint must match `lst_mint`)
4. `wsol_mint` []
5. `lst_mint` [w] (writable because StakePool mints LST)
6. `referral_token_account` [w] (`["fee", lst_mint]` PDA or any initialized LST token account)
7. `native_token_program` []
8. `lst_token_program` [] (Tokenkeg or Token2022)
9. `system_program` []
10. `stake_pool_program` [] (must be one of the 3 pinned IDs)
11. `stake_pool` [w]
12. `withdraw_authority` [] (`[stake_pool, "withdraw"]`)
13. `reserve_stake` [w]
14. `manager_fee_account` [w]
15. `sol_bridge` [w] (`["sol", swap_authority]` system account PDA)
16. `wsol_bridge` [w] (`["wsol", swap_authority, wsol_mint]` created and closed inside every mint; rent fronted by payer and refunded in the same ix!)

### Redeem Accounts (`REDEEM_ACCOUNTS_LEN = 16` in OKX adapter; 15 passed to router CPI)
0. `dex_program_id` (adapter only)
1. `swap_authority` [s]
2. `lst_source` [w]
3. `wsol_destination` [w]
4. `wsol_mint` []
5. `lst_mint` [w] (writable because StakePool burns LST)
6. `lst_token_program` []
7. `native_token_program` []
8. `stake_pool_program` []
9. `stake_pool` [w]
10. `withdraw_authority` []
11. `reserve_stake` [w]
12. `manager_fee_account` [w]
13. `clock` [] (`SysvarC1ock11111111111111111111111111111111`)
14. `stake_history` [] (`SysvarStakeHistory1111111111111111111111111`)
15. `stake_program` [] (`Stake11111111111111111111111111111111111111`)

## Underlying SPL StakePool CPI Wire Formats (for `crates/toro-common`)

| Instruction | Tag (`u8`) | Data Layout | Accounts |
|---|---|---|---|
| `UpdateStakePoolBalance` | `7` | `[7]` (1 B) | `[stake_pool(w), withdraw_auth, validator_list(w), reserve_stake, manager_fee_account(w), pool_mint(w), token_program]` |
| `SetManager` | `11` | `[11]` (1 B) | `[stake_pool(w), manager(s), new_manager(s), new_manager_fee_account]` |
| `SetFee` | `12` | `[12, fee_type_tag, ...borsh]` | `[stake_pool(w), manager(s)]` |
| `DepositSol` | `14` | `[14, lamports: u64 LE]` (9 B) | `[stake_pool(w), withdraw_auth, reserve_stake(w), funding_account(w,s), dest_pool_ata(w), manager_fee_ata(w), referrer_ata(w), pool_mint(w), system_program, token_program, (opt: sol_deposit_auth(s))]` |
| `WithdrawSol` | `16` | `[16, pool_tokens: u64 LE]` (9 B) | `[stake_pool(w), withdraw_auth, user_transfer_auth(s), burn_from_ata(w), reserve_stake(w), dest_lamports(w), manager_fee_ata(w), pool_mint(w), clock, stake_history, stake_program, token_program, (opt: sol_withdraw_auth(s))]` |
| `DepositSolWithSlippage` | `25` | `[25, lamports: u64 LE, min_pool_tokens_out: u64 LE]` (17 B) | Same as `DepositSol` |
| `WithdrawSolWithSlippage` | `26` | `[26, pool_tokens: u64 LE, min_lamports_out: u64 LE]` (17 B) | Same as `WithdrawSol` |

### StakePool Binary Layout (Fixed Header, 611 bytes total)
| Offset | Size | Field |
|---|---|---|
| `0` | 1 | `account_type` (`1` = StakePool) |
| `1..33` | 32 | `manager` |
| `33..65` | 32 | `staker` |
| `65..97` | 32 | `stake_deposit_authority` |
| `97` | 1 | `stake_withdraw_bump_seed` |
| `98..130` | 32 | `validator_list` |
| `130..162` | 32 | `reserve_stake` |
| `162..194` | 32 | `pool_mint` |
| `194..226` | 32 | `manager_fee_account` |
| `226..258` | 32 | `token_program_id` |
| `258..266` | 8 | `total_lamports` (`u64 LE`) |
| `266..274` | 8 | `pool_token_supply` (`u64 LE`) |
| `274..282` | 8 | `last_update_epoch` (`u64 LE`) |
| `282..330` | 48 | `lockup` (`unix_timestamp: i64, epoch: u64, custodian: Pubkey`) |
| `330..` | var | Sequential fees (`epoch_fee`, `next_epoch_fee`, `preferred_*`, `stake_*`, `sol_deposit_auth`, `sol_deposit_fee`, `sol_referral_fee`, `sol_withdraw_auth`, `sol_withdrawal_fee`, `next_sol_withdrawal_fee`); see `ngu-crank/program/src/cpi.rs`. |
