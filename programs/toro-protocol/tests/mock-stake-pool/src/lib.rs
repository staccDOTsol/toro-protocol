//! Minimal authentic SPL StakePool v2 test harness for offline `lean-svm-jit` & `litesvm`
//! SBF integration tests (deployed at `SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY`).
//!
//! Implements real wire-exact:
//! - Tag `7` (`UpdateStakePoolBalance`): syncs `pool_token_supply = mint.supply` & `last_update_epoch = clock.epoch`
//! - Tag `14` (`DepositSol`) & Tag `25` (`DepositSolWithSlippage`): transfers lamports via SystemProgram,
//!   computes `floor(lamports * supply / total_lamports)`, applies `sol_deposit_fee` + `sol_referral_fee`,
//!   mints real Token-2022/SPL tokens via CPI signed by `[stake_pool, b"withdraw"]` PDA!
//! - Tag `16` (`WithdrawSol`) & Tag `26` (`WithdrawSolWithSlippage`): burns pool tokens via Token CPI,
//!   computes `floor(burn_tokens * total_lamports / supply)`, transfers lamports from reserve_stake to recipient!

#![no_std]

use pinocchio::{
    cpi::{invoke_signed, Seed, Signer},
    error::ProgramError,
    instruction::{InstructionAccount, InstructionView},
    no_allocator, nostd_panic_handler, program_entrypoint,
    sysvars::{clock::Clock, Sysvar},
    AccountView, Address, ProgramResult,
};

program_entrypoint!(process_instruction);
no_allocator!();
nostd_panic_handler!();

const SYSTEM_PROGRAM_ID: Address = Address::new_from_array([0u8; 32]);

#[inline]
fn read_u64(d: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(d[off..off + 8].try_into().unwrap())
}

#[inline]
fn write_u64(d: &mut [u8], off: usize, v: u64) {
    d[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

struct FeeOffsets {
    epoch_off: usize,
    stake_dep_off: usize,
    stake_wd_off: usize,
    stake_ref_off: usize,
    sol_dep_off: usize,
    sol_ref_off: usize,
    sol_wd_off: usize,
}

fn find_fee_offsets(d: &[u8]) -> Result<FeeOffsets, ProgramError> {
    let mut o = 330usize;
    let skip_fee = |o: &mut usize| -> Result<usize, ProgramError> {
        if *o + 16 > d.len() {
            return Err(ProgramError::InvalidAccountData);
        }
        let start = *o;
        *o += 16;
        Ok(start)
    };
    let skip_future = |o: &mut usize| -> Result<(), ProgramError> {
        if *o >= d.len() {
            return Err(ProgramError::InvalidAccountData);
        }
        let tag = d[*o];
        *o += 1;
        if tag == 1 || tag == 2 {
            *o += 16;
        }
        Ok(())
    };
    let skip_opt = |o: &mut usize| -> Result<(), ProgramError> {
        if *o >= d.len() {
            return Err(ProgramError::InvalidAccountData);
        }
        let tag = d[*o];
        *o += 1;
        if tag == 1 {
            *o += 32;
        }
        Ok(())
    };
    let epoch_off = skip_fee(&mut o)?;
    skip_future(&mut o)?;
    skip_opt(&mut o)?;
    skip_opt(&mut o)?;
    let stake_dep_off = skip_fee(&mut o)?;
    let stake_wd_off = skip_fee(&mut o)?;
    skip_future(&mut o)?;
    let stake_ref_off = o;
    o += 1; // stake_referral_fee
    skip_opt(&mut o)?; // sol_deposit_authority
    let sol_dep_off = skip_fee(&mut o)?;
    let sol_ref_off = o;
    o += 1; // sol_referral_fee
    skip_opt(&mut o)?; // sol_withdraw_authority
    let sol_wd_off = skip_fee(&mut o)?;
    Ok(FeeOffsets {
        epoch_off,
        stake_dep_off,
        stake_wd_off,
        stake_ref_off,
        sol_dep_off,
        sol_ref_off,
        sol_wd_off,
    })
}

fn read_sol_fees(d: &[u8]) -> Result<((u64, u64), u8, (u64, u64)), ProgramError> {
    let offs = find_fee_offsets(d)?;
    let sol_dep = (read_u64(d, offs.sol_dep_off + 8), read_u64(d, offs.sol_dep_off));
    let sol_ref = d[offs.sol_ref_off];
    let sol_wd = (read_u64(d, offs.sol_wd_off + 8), read_u64(d, offs.sol_wd_off));
    Ok((sol_dep, sol_ref, sol_wd))
}

#[inline]
fn apply_fee_ceil(amount: u64, num: u64, den: u64) -> u64 {
    if den == 0 || num == 0 || amount == 0 {
        return 0;
    }
    let p = u128::from(amount) * u128::from(num);
    ((p + u128::from(den) - 1) / u128::from(den)) as u64
}

pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    instruction_data: &[u8],
) -> ProgramResult {
    if instruction_data.is_empty() {
        return Err(ProgramError::InvalidInstructionData);
    }
    match instruction_data[0] {
        // UpdateStakePoolBalance (tag 7)
        // [stake_pool(w), withdraw_auth, validator_list(w), reserve_stake, mgr_fee(w), pool_mint(w), token_prog]
        7 => {
            if accounts.len() < 7 {
                return Err(ProgramError::NotEnoughAccountKeys);
            }
            let mint_supply = {
                let md = accounts[5].try_borrow()?;
                read_u64(&md, 36)
            };
            let clock = Clock::get()?;
            let mut sp = accounts[0].try_borrow_mut()?;
            write_u64(&mut sp, 266, mint_supply);
            write_u64(&mut sp, 274, clock.epoch);
            Ok(())
        }
        // SetManager (tag 11): [stake_pool(w), current_manager(s), new_manager(s), new_manager_fee_ata]
        11 => {
            if accounts.len() < 4 {
                return Err(ProgramError::NotEnoughAccountKeys);
            }
            if !accounts[1].is_signer() || !accounts[2].is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            let cur_mgr = *accounts[1].address();
            let new_mgr = *accounts[2].address();
            let new_mgr_fee = *accounts[3].address();
            let mut sp = accounts[0].try_borrow_mut()?;
            if sp.len() < 258 || &sp[1..33] != cur_mgr.as_ref() {
                return Err(ProgramError::IllegalOwner);
            }
            sp[1..33].copy_from_slice(new_mgr.as_ref());
            sp[194..226].copy_from_slice(new_mgr_fee.as_ref());
            Ok(())
        }
        // SetFee (tag 12): [stake_pool(w), manager(s)]
        // Wire: [12, fee_type, (pct: u8) | (den: u64_le, num: u64_le)]
        12 => {
            if accounts.len() < 2 {
                return Err(ProgramError::NotEnoughAccountKeys);
            }
            if instruction_data.len() < 3 {
                return Err(ProgramError::InvalidInstructionData);
            }
            if !accounts[1].is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            let mgr_key = *accounts[1].address();
            let mut sp = accounts[0].try_borrow_mut()?;
            if sp.len() < 350 || &sp[1..33] != mgr_key.as_ref() {
                return Err(ProgramError::IllegalOwner);
            }
            let offs = find_fee_offsets(&sp)?;
            let fee_type = instruction_data[1];
            match fee_type {
                0 => {
                    let pct = instruction_data[2];
                    if pct > 100 {
                        return Err(ProgramError::Custom(33));
                    }
                    sp[offs.sol_ref_off] = pct;
                }
                1 => {
                    let pct = instruction_data[2];
                    if pct > 100 {
                        return Err(ProgramError::Custom(33));
                    }
                    sp[offs.stake_ref_off] = pct;
                }
                2 | 3 | 4 | 5 | 6 => {
                    if instruction_data.len() < 18 {
                        return Err(ProgramError::InvalidInstructionData);
                    }
                    let den = read_u64(instruction_data, 2);
                    let num = read_u64(instruction_data, 10);
                    if den == 0 || num > den {
                        return Err(ProgramError::Custom(33));
                    }
                    let target_off = match fee_type {
                        2 => offs.epoch_off,
                        3 => offs.stake_wd_off,
                        4 => offs.sol_dep_off,
                        5 => offs.stake_dep_off,
                        _ => offs.sol_wd_off,
                    };
                    // Enforce SPL StakePool withdrawal step-up cap on withdrawal fees (3 & 6):
                    // - From 0 bp: <= 15 bps (0.15%) per epoch (upstream `0x1b FeeIncreaseTooHigh`)
                    // - From >0 bp: <= 1.5x per epoch (`num/den <= 3/2 * old_num/old_den`)
                    if fee_type == 3 || fee_type == 6 {
                        let old_den = read_u64(&sp, target_off);
                        let old_num = read_u64(&sp, target_off + 8);
                        if old_den == 0 || old_num == 0 {
                            if u128::from(num) * 10_000 > u128::from(den) * 15 {
                                return Err(ProgramError::Custom(27));
                            }
                        } else {
                            let lhs = u128::from(num) * u128::from(old_den) * 2;
                            let rhs = u128::from(old_num) * u128::from(den) * 3;
                            if lhs > rhs {
                                return Err(ProgramError::Custom(27));
                            }
                        }
                    }
                    write_u64(&mut sp, target_off, den);
                    write_u64(&mut sp, target_off + 8, num);
                }
                _ => return Err(ProgramError::InvalidInstructionData),
            }
            Ok(())
        }
        // DepositSol (tag 14) & DepositSolWithSlippage (tag 25)
        // [stake_pool(w), withdraw_auth, reserve_stake(w), funder(w,s), dest_ata(w),
        //  mgr_fee_ata(w), referrer_ata(w), pool_mint(w), system_prog, token_prog]
        14 | 25 => {
            if accounts.len() < 10 {
                return Err(ProgramError::NotEnoughAccountKeys);
            }
            let lamports = read_u64(instruction_data, 1);
            let min_out = if instruction_data[0] == 25 && instruction_data.len() >= 17 {
                read_u64(instruction_data, 9)
            } else {
                0
            };
            let (total_lamports, supply, bump, dep_fee, ref_pct) = {
                let sp = accounts[0].try_borrow()?;
                let (df, rp, _) = read_sol_fees(&sp)?;
                (read_u64(&sp, 258), read_u64(&sp, 266), sp[97], df, rp)
            };

            // Transfer SOL funder -> reserve_stake via SystemProgram
            let mut sys_data = [0u8; 12];
            sys_data[0..4].copy_from_slice(&2u32.to_le_bytes());
            sys_data[4..12].copy_from_slice(&lamports.to_le_bytes());
            let sys_metas = [
                InstructionAccount::writable_signer(accounts[3].address()),
                InstructionAccount::writable(accounts[2].address()),
            ];
            invoke_signed(
                &InstructionView {
                    program_id: &SYSTEM_PROGRAM_ID,
                    accounts: &sys_metas,
                    data: &sys_data,
                },
                &[&accounts[3], &accounts[2]],
                &[],
            )?;

            let gross_tokens = if total_lamports == 0 || supply == 0 {
                lamports
            } else {
                ((u128::from(lamports) * u128::from(supply)) / u128::from(total_lamports)) as u64
            };
            let total_fee_tokens = apply_fee_ceil(gross_tokens, dep_fee.0, dep_fee.1);
            let referral_tokens = ((u128::from(total_fee_tokens) * u128::from(ref_pct)) / 100) as u64;
            let mgr_tokens = total_fee_tokens.saturating_sub(referral_tokens);
            let net_tokens = gross_tokens.saturating_sub(total_fee_tokens);
            if net_tokens < min_out || net_tokens == 0 {
                return Err(ProgramError::Custom(100));
            }

            {
                let mut sp = accounts[0].try_borrow_mut()?;
                write_u64(&mut sp, 258, total_lamports.saturating_add(lamports));
                write_u64(&mut sp, 266, supply.saturating_add(gross_tokens));
            }

            let bump_slice = [bump];
            let seeds = [
                Seed::from(accounts[0].address().as_ref()),
                Seed::from(b"withdraw".as_slice()),
                Seed::from(&bump_slice[..]),
            ];
            let signer = Signer::from(&seeds);

            let mint_to = |dst_idx: usize, amt: u64| -> ProgramResult {
                if amt == 0 {
                    return Ok(());
                }
                let mut md = [0u8; 9];
                md[0] = 7; // MintTo
                md[1..9].copy_from_slice(&amt.to_le_bytes());
                let metas = [
                    InstructionAccount::writable(accounts[7].address()),
                    InstructionAccount::writable(accounts[dst_idx].address()),
                    InstructionAccount::readonly_signer(accounts[1].address()),
                ];
                invoke_signed(
                    &InstructionView {
                        program_id: accounts[9].address(),
                        accounts: &metas,
                        data: &md,
                    },
                    &[&accounts[7], &accounts[dst_idx], &accounts[1]],
                    &[signer.clone()],
                )
            };

            mint_to(4, net_tokens)?;
            mint_to(6, referral_tokens)?;
            mint_to(5, mgr_tokens)?;
            let _ = program_id;
            Ok(())
        }
        // WithdrawSol (tag 16) & WithdrawSolWithSlippage (tag 26)
        // [stake_pool(w), withdraw_auth, burner(s), burn_from(w), reserve_stake(w),
        //  dest_sol(w), mgr_fee(w), pool_mint(w), clock, stake_hist, stake_prog, token_prog]
        16 | 26 => {
            if accounts.len() < 12 {
                return Err(ProgramError::NotEnoughAccountKeys);
            }
            let pool_tokens = read_u64(instruction_data, 1);
            let min_sol = if instruction_data[0] == 26 && instruction_data.len() >= 17 {
                read_u64(instruction_data, 9)
            } else {
                0
            };

            let (total_lamports, supply, wd_fee) = {
                let sp = accounts[0].try_borrow()?;
                let (_, _, wf) = read_sol_fees(&sp)?;
                (read_u64(&sp, 258), read_u64(&sp, 266), wf)
            };
            if supply == 0 {
                return Err(ProgramError::InsufficientFunds);
            }

            let fee_tokens = apply_fee_ceil(pool_tokens, wd_fee.0, wd_fee.1);
            let burn_tokens = pool_tokens.saturating_sub(fee_tokens);
            let lamports_out =
                ((u128::from(burn_tokens) * u128::from(total_lamports)) / u128::from(supply)) as u64;
            if lamports_out < min_sol || lamports_out == 0 {
                return Err(ProgramError::Custom(101));
            }

            // Burn pool_tokens from burn_from via Token CPI
            let mut bd = [0u8; 9];
            bd[0] = 8; // Burn
            bd[1..9].copy_from_slice(&pool_tokens.to_le_bytes());
            let b_metas = [
                InstructionAccount::writable(accounts[3].address()),
                InstructionAccount::writable(accounts[7].address()),
                InstructionAccount::readonly_signer(accounts[2].address()),
            ];
            invoke_signed(
                &InstructionView {
                    program_id: accounts[11].address(),
                    accounts: &b_metas,
                    data: &bd,
                },
                &[&accounts[3], &accounts[7], &accounts[2]],
                &[],
            )?;

            // Debit reserve_stake (owned by mock StakePool in test) -> credit dest_sol
            let res_lam = accounts[4].lamports();
            let dst_lam = accounts[5].lamports();
            if res_lam < lamports_out {
                return Err(ProgramError::InsufficientFunds);
            }
            accounts[4].set_lamports(res_lam - lamports_out);
            accounts[5].set_lamports(dst_lam + lamports_out);

            let mut sp = accounts[0].try_borrow_mut()?;
            write_u64(&mut sp, 258, total_lamports.saturating_sub(lamports_out));
            write_u64(&mut sp, 266, supply.saturating_sub(pool_tokens));
            Ok(())
        }
        _ => Err(ProgramError::InvalidInstructionData),
    }
}
