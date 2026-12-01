//! Zero-copy `#![no_std]` SPL / Sanctum StakePool account decoder, PDA
//! derivation, fee-aware quote math, and raw instruction payload builders.

use anchor_lang::prelude::Address;
use solana_program_error::ProgramError;

pub const STAKE_POOL_ACCOUNT_TYPE: u8 = 1;
pub const STAKE_POOL_MIN_LEN: usize = 331;
pub const STAKE_POOL_STANDARD_LEN: usize = 611;

/// SPL StakePool `StakePoolInstruction` tags (verified against spl-stake-pool v2).
pub const IX_UPDATE_VALIDATOR_LIST_BALANCE: u8 = 6;
pub const IX_UPDATE_STAKE_POOL_BALANCE: u8 = 7;
pub const IX_CLEANUP_REMOVED_VALIDATOR_ENTRIES: u8 = 8;
pub const IX_SET_MANAGER: u8 = 11;
pub const IX_SET_FEE: u8 = 12;
pub const IX_DEPOSIT_SOL: u8 = 14;
pub const IX_WITHDRAW_SOL: u8 = 16;
pub const IX_DEPOSIT_SOL_WITH_SLIPPAGE: u8 = 25;
pub const IX_WITHDRAW_SOL_WITH_SLIPPAGE: u8 = 26;

/// SPL StakePool `FeeType` tags for `SetFee` (tag 12).
pub const FEE_TYPE_SOL_REFERRAL: u8 = 0;
pub const FEE_TYPE_STAKE_REFERRAL: u8 = 1;
pub const FEE_TYPE_EPOCH: u8 = 2;
pub const FEE_TYPE_STAKE_WITHDRAWAL: u8 = 3;
pub const FEE_TYPE_SOL_DEPOSIT: u8 = 4;
pub const FEE_TYPE_STAKE_DEPOSIT: u8 = 5;
pub const FEE_TYPE_SOL_WITHDRAWAL: u8 = 6;
/// Upstream `spl-stake-pool` `WITHDRAWAL_BASELINE_FEE` (`1 / 1000 = 10 bps`) used when
/// stepping up a `0 bp` withdrawal fee (`max_allowed = 10 * 3 / 2 = 15 bps` per epoch).
pub const WITHDRAWAL_BASELINE_FEE_BPS: u16 = 10;

/// Clamps a target StakePool withdrawal fee (bps) against upstream `spl-stake-pool`'s
/// `MAX_WITHDRAWAL_FEE_INCREASE` (`3/2 = 1.5x`) and `WITHDRAWAL_BASELINE_FEE` (`10 bps`
/// when `current_bps == 0`, capping `0 -> <= 15 bps` in a single epoch).
/// Stepping DOWN (`target_bps <= current_bps`) is always permitted unrestricted!
#[inline]
pub const fn clamp_stake_pool_withdrawal_fee_bps(current_bps: u16, target_bps: u16) -> u16 {
    if target_bps <= current_bps {
        return target_bps;
    }
    let baseline = if current_bps == 0 {
        WITHDRAWAL_BASELINE_FEE_BPS as u32
    } else {
        current_bps as u32
    };
    let max_allowed = (baseline * 3) / 2;
    if (target_bps as u32) > max_allowed {
        max_allowed as u16
    } else {
        target_bps
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StakePoolFee {
    pub numerator: u64,
    pub denominator: u64,
}

impl StakePoolFee {
    /// Applies `ceil(amount * numerator / denominator)` matching `spl_stake_pool::state::Fee::apply`.
    #[inline]
    pub fn apply_ceil(&self, amount: u64) -> Result<u64, ProgramError> {
        if self.denominator == 0 || self.numerator == 0 || amount == 0 {
            return Ok(0);
        }
        let num = u128::from(amount)
            .checked_mul(u128::from(self.numerator))
            .ok_or(ProgramError::ArithmeticOverflow)?;
        let den = u128::from(self.denominator);
        let fee = num
            .checked_add(den - 1)
            .and_then(|v| v.checked_div(den))
            .and_then(|v| u64::try_from(v).ok())
            .ok_or(ProgramError::ArithmeticOverflow)?;
        Ok(fee)
    }

    /// Approximate basis points (`floor(numerator * 10_000 / denominator)`).
    #[inline]
    pub fn approx_bps(&self) -> u64 {
        if self.denominator == 0 {
            return 0;
        }
        ((u128::from(self.numerator) * 10_000) / u128::from(self.denominator)) as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedStakePool {
    pub manager: Address,
    pub staker: Address,
    pub stake_deposit_authority: Address,
    pub stake_withdraw_bump_seed: u8,
    pub validator_list: Address,
    pub reserve_stake: Address,
    pub pool_mint: Address,
    pub manager_fee_account: Address,
    pub token_program_id: Address,
    pub total_lamports: u64,
    pub pool_token_supply: u64,
    pub last_update_epoch: u64,
    pub epoch_fee: StakePoolFee,
    pub stake_deposit_fee: StakePoolFee,
    pub stake_withdrawal_fee: StakePoolFee,
    pub next_stake_withdrawal_fee: Option<StakePoolFee>,
    pub stake_referral_fee: u8,
    pub sol_deposit_gated: bool,
    pub sol_deposit_fee: StakePoolFee,
    pub sol_referral_fee: u8,
    pub sol_withdraw_gated: bool,
    pub sol_withdrawal_fee: StakePoolFee,
    pub next_sol_withdrawal_fee: Option<StakePoolFee>,
}

#[inline]
fn read_addr(d: &[u8], off: usize) -> Address {
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&d[off..off + 32]);
    Address::new_from_array(bytes)
}

#[inline]
fn read_u64(d: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(d[off..off + 8].try_into().unwrap())
}

impl ParsedStakePool {
    /// Parses a live SPL / Sanctum StakePool account buffer zero-copy.
    pub fn parse(d: &[u8]) -> Result<Self, ProgramError> {
        if d.len() < STAKE_POOL_MIN_LEN || d[0] != STAKE_POOL_ACCOUNT_TYPE {
            return Err(ProgramError::InvalidAccountData);
        }

        let manager = read_addr(d, 1);
        let staker = read_addr(d, 33);
        let stake_deposit_authority = read_addr(d, 65);
        let stake_withdraw_bump_seed = d[97];
        let validator_list = read_addr(d, 98);
        let reserve_stake = read_addr(d, 130);
        let pool_mint = read_addr(d, 162);
        let manager_fee_account = read_addr(d, 194);
        let token_program_id = read_addr(d, 226);
        let total_lamports = read_u64(d, 258);
        let pool_token_supply = read_u64(d, 266);
        let last_update_epoch = read_u64(d, 274);

        // Offset 282..330 is Lockup (48 bytes). Sequential fee fields begin at 330.
        let mut o = 330usize;
        let read_fee = |o: &mut usize| -> Result<StakePoolFee, ProgramError> {
            if *o + 16 > d.len() {
                return Err(ProgramError::InvalidAccountData);
            }
            let denominator = read_u64(d, *o);
            let numerator = read_u64(d, *o + 8);
            *o += 16;
            Ok(StakePoolFee {
                numerator,
                denominator,
            })
        };
        let read_future_fee = |o: &mut usize| -> Result<Option<StakePoolFee>, ProgramError> {
            if *o >= d.len() {
                return Err(ProgramError::InvalidAccountData);
            }
            let tag = d[*o];
            *o += 1;
            if tag == 1 || tag == 2 {
                if *o + 16 > d.len() {
                    return Err(ProgramError::InvalidAccountData);
                }
                let denominator = read_u64(d, *o);
                let numerator = read_u64(d, *o + 8);
                *o += 16;
                Ok(Some(StakePoolFee {
                    numerator,
                    denominator,
                }))
            } else if tag == 0 {
                Ok(None)
            } else {
                Err(ProgramError::InvalidAccountData)
            }
        };
        let skip_opt_pubkey = |o: &mut usize| -> Result<bool, ProgramError> {
            if *o >= d.len() {
                return Err(ProgramError::InvalidAccountData);
            }
            let tag = d[*o];
            *o += 1;
            match tag {
                0 => Ok(false),
                1 => {
                    if *o + 32 > d.len() {
                        return Err(ProgramError::InvalidAccountData);
                    }
                    *o += 32;
                    Ok(true)
                }
                _ => Err(ProgramError::InvalidAccountData),
            }
        };

        let epoch_fee = read_fee(&mut o)?;
        let _ = read_future_fee(&mut o)?; // next_epoch_fee
        skip_opt_pubkey(&mut o)?; // preferred_deposit_validator_vote_address
        skip_opt_pubkey(&mut o)?; // preferred_withdraw_validator_vote_address
        let stake_deposit_fee = read_fee(&mut o)?;
        let stake_withdrawal_fee = read_fee(&mut o)?;
        let next_stake_withdrawal_fee = read_future_fee(&mut o)?;
        if o >= d.len() {
            return Err(ProgramError::InvalidAccountData);
        }
        let stake_referral_fee = d[o];
        o += 1;
        let sol_deposit_gated = skip_opt_pubkey(&mut o)?;
        let sol_deposit_fee = read_fee(&mut o)?;
        if o >= d.len() {
            return Err(ProgramError::InvalidAccountData);
        }
        let sol_referral_fee = d[o];
        o += 1;
        let sol_withdraw_gated = skip_opt_pubkey(&mut o)?;
        let sol_withdrawal_fee = read_fee(&mut o)?;
        let next_sol_withdrawal_fee = if o < d.len() {
            read_future_fee(&mut o)?
        } else {
            None
        };

        Ok(Self {
            manager,
            staker,
            stake_deposit_authority,
            stake_withdraw_bump_seed,
            validator_list,
            reserve_stake,
            pool_mint,
            manager_fee_account,
            token_program_id,
            total_lamports,
            pool_token_supply,
            last_update_epoch,
            epoch_fee,
            stake_deposit_fee,
            stake_withdrawal_fee,
            next_stake_withdrawal_fee,
            stake_referral_fee,
            sol_deposit_gated,
            sol_deposit_fee,
            sol_referral_fee,
            sol_withdraw_gated,
            sol_withdrawal_fee,
            next_sol_withdrawal_fee,
        })
    }

    /// Quotes net pool tokens minted for `lamports_in` matching `spl-stake-pool::calc_pool_tokens_for_deposit`
    /// minus `sol_deposit_fee`.
    pub fn quote_deposit_sol(&self, lamports_in: u64) -> Result<u64, ProgramError> {
        if lamports_in == 0 {
            return Ok(0);
        }
        let gross_tokens = if self.total_lamports == 0 || self.pool_token_supply == 0 {
            lamports_in
        } else {
            let v = u128::from(lamports_in)
                .checked_mul(u128::from(self.pool_token_supply))
                .and_then(|p| p.checked_div(u128::from(self.total_lamports)))
                .and_then(|v| u64::try_from(v).ok())
                .ok_or(ProgramError::ArithmeticOverflow)?;
            v
        };
        let fee_tokens = self.sol_deposit_fee.apply_ceil(gross_tokens)?;
        Ok(gross_tokens.saturating_sub(fee_tokens))
    }

    /// Quotes net lamports withdrawn for `pool_tokens_in` matching `spl-stake-pool::WithdrawSol`.
    pub fn quote_withdraw_sol(&self, pool_tokens_in: u64) -> Result<u64, ProgramError> {
        if pool_tokens_in == 0 || self.pool_token_supply == 0 {
            return Ok(0);
        }
        let fee_tokens = self.sol_withdrawal_fee.apply_ceil(pool_tokens_in)?;
        let burn_tokens = pool_tokens_in.saturating_sub(fee_tokens);
        if burn_tokens == 0 {
            return Ok(0);
        }
        u128::from(burn_tokens)
            .checked_mul(u128::from(self.total_lamports))
            .and_then(|p| p.checked_div(u128::from(self.pool_token_supply)))
            .and_then(|v| u64::try_from(v).ok())
            .ok_or(ProgramError::ArithmeticOverflow)
    }
}

/// Derives the canonical StakePool withdraw-authority PDA (`[stake_pool, b"withdraw"]`).
#[inline]
pub fn derive_stake_pool_withdraw_authority(
    stake_pool: &Address,
    stake_pool_program: &Address,
) -> (Address, u8) {
    Address::find_program_address(&[stake_pool.as_ref(), b"withdraw"], stake_pool_program)
}

/// Encodes `StakePoolInstruction::DepositSol` (9 bytes).
#[inline]
pub fn encode_deposit_sol(lamports: u64) -> [u8; 9] {
    let mut data = [0u8; 9];
    data[0] = IX_DEPOSIT_SOL;
    data[1..9].copy_from_slice(&lamports.to_le_bytes());
    data
}

/// Encodes `StakePoolInstruction::DepositSolWithSlippage` (17 bytes).
#[inline]
pub fn encode_deposit_sol_with_slippage(lamports: u64, min_pool_tokens_out: u64) -> [u8; 17] {
    let mut data = [0u8; 17];
    data[0] = IX_DEPOSIT_SOL_WITH_SLIPPAGE;
    data[1..9].copy_from_slice(&lamports.to_le_bytes());
    data[9..17].copy_from_slice(&min_pool_tokens_out.to_le_bytes());
    data
}

/// Encodes `StakePoolInstruction::WithdrawSol` (9 bytes).
#[inline]
pub fn encode_withdraw_sol(pool_tokens: u64) -> [u8; 9] {
    let mut data = [0u8; 9];
    data[0] = IX_WITHDRAW_SOL;
    data[1..9].copy_from_slice(&pool_tokens.to_le_bytes());
    data
}

/// Encodes `StakePoolInstruction::WithdrawSolWithSlippage` (17 bytes).
#[inline]
pub fn encode_withdraw_sol_with_slippage(pool_tokens: u64, min_lamports_out: u64) -> [u8; 17] {
    let mut data = [0u8; 17];
    data[0] = IX_WITHDRAW_SOL_WITH_SLIPPAGE;
    data[1..9].copy_from_slice(&pool_tokens.to_le_bytes());
    data[9..17].copy_from_slice(&min_lamports_out.to_le_bytes());
    data
}

/// Encodes `StakePoolInstruction::SetFee` for a fractional `Fee` (`FeeType` 2,3,4,5,6; 18 bytes).
#[inline]
pub fn encode_set_fee_fraction(fee_type_tag: u8, numerator: u64, denominator: u64) -> [u8; 18] {
    let mut data = [0u8; 18];
    data[0] = IX_SET_FEE;
    data[1] = fee_type_tag;
    data[2..10].copy_from_slice(&denominator.to_le_bytes());
    data[10..18].copy_from_slice(&numerator.to_le_bytes());
    data
}

/// Encodes `StakePoolInstruction::SetFee` for a referral percentage (`FeeType` 0 or 1; 3 bytes).
#[inline]
pub fn encode_set_referral_fee(fee_type_tag: u8, referral_pct: u8) -> [u8; 3] {
    [IX_SET_FEE, fee_type_tag, referral_pct]
}
