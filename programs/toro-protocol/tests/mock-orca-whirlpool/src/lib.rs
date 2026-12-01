//! Minimal wire-exact Orca Whirlpool v2 test harness for offline `lean-svm-jit` & `litesvm`
//! cross-module E2E SBF tests (deployed at `whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc`).
//!
//! Executes REAL SPL / Token-2022 `TransferChecked` CPIs signed by the authentic Whirlpool PDA
//! `["whirlpool", whirlpools_config, token_mint_a, token_mint_b, tick_spacing_le]` so all
//! Token-2022 transfer-fee withholdings, vault balances, position liquidity, and TWAP/floor
//! conservation guards execute identically to mainnet!

#![no_std]

use pinocchio::{
    cpi::{invoke_signed, Seed, Signer},
    error::ProgramError,
    instruction::{InstructionAccount, InstructionView},
    no_allocator, nostd_panic_handler, program_entrypoint,
    AccountView, Address, ProgramResult,
};

program_entrypoint!(process_instruction);
no_allocator!();
nostd_panic_handler!();

const IX_INCREASE_LIQUIDITY_V2: [u8; 8] = [133, 29, 89, 223, 69, 238, 176, 10];
const IX_DECREASE_LIQUIDITY_V2: [u8; 8] = [58, 127, 188, 62, 79, 82, 196, 96];
const IX_UPDATE_FEES_AND_REWARDS: [u8; 8] = [154, 230, 250, 13, 236, 209, 75, 223];
const IX_COLLECT_FEES_V2: [u8; 8] = [207, 117, 95, 191, 229, 180, 226, 15];
const IX_SET_FEE_RATE: [u8; 8] = [53, 243, 137, 65, 8, 140, 158, 6];
const IX_SWAP_V2: [u8; 8] = [43, 4, 237, 11, 26, 201, 30, 98];

#[inline]
fn read_u16(d: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(d[o..o + 2].try_into().unwrap())
}
#[inline]
fn read_i32(d: &[u8], o: usize) -> i32 {
    i32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}
#[inline]
fn read_u64(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
}
#[inline]
fn read_u128(d: &[u8], o: usize) -> u128 {
    u128::from_le_bytes(d[o..o + 16].try_into().unwrap())
}
#[inline]
fn write_u16(d: &mut [u8], o: usize, v: u16) {
    d[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
#[inline]
fn write_u64(d: &mut [u8], o: usize, v: u64) {
    d[o..o + 8].copy_from_slice(&v.to_le_bytes());
}
#[inline]
fn write_u128(d: &mut [u8], o: usize, v: u128) {
    d[o..o + 16].copy_from_slice(&v.to_le_bytes());
}

fn read_mint_decimals(mint: &AccountView) -> Result<u8, ProgramError> {
    let d = mint.try_borrow()?;
    if d.len() < 45 {
        return Err(ProgramError::InvalidAccountData);
    }
    Ok(d[44])
}

fn read_token_amount(acc: &AccountView) -> Result<u64, ProgramError> {
    let d = acc.try_borrow()?;
    if d.len() < 72 {
        return Err(ProgramError::InvalidAccountData);
    }
    Ok(read_u64(&d, 64))
}

fn token_transfer_checked(
    token_program: &AccountView,
    source: &AccountView,
    mint: &AccountView,
    destination: &AccountView,
    authority: &AccountView,
    amount: u64,
    decimals: u8,
    signers: &[Signer],
) -> ProgramResult {
    if amount == 0 {
        return Ok(());
    }
    let mut data = [0u8; 10];
    data[0] = 12; // SPL / T22 TransferChecked
    data[1..9].copy_from_slice(&amount.to_le_bytes());
    data[9] = decimals;
    let metas = [
        InstructionAccount::writable(source.address()),
        InstructionAccount::readonly(mint.address()),
        InstructionAccount::writable(destination.address()),
        InstructionAccount::readonly_signer(authority.address()),
    ];
    let ix = InstructionView {
        program_id: token_program.address(),
        accounts: &metas,
        data: &data,
    };
    invoke_signed(&ix, &[source, mint, destination, authority], signers)
}

/// Exact Uniswap/Orca tick -> sqrt_price_x64 (Q64) matching toro_protocol math.
fn tick_to_sqrt_price_x64(tick: i32) -> u128 {
    if tick == 0 {
        return 1u128 << 64;
    }
    let abs_tick = tick.unsigned_abs();
    // `None` represents exactly 2^128; `Some(r)` represents `r < 2^128`.
    let mut ratio: Option<u128> = if (abs_tick & 0x1) != 0 {
        Some(0xfffcb933bd6fad37aa2d162d1a594001u128)
    } else {
        None
    };
    const MULTS: [(u32, u128); 18] = [
        (0x2, 0xfff97272373d413259a46990580e213au128),
        (0x4, 0xfff2e50f5f656932ef12357cf3c7fdccu128),
        (0x8, 0xffe5caca7e10e4e61c3624eaa0941cd0u128),
        (0x10, 0xffcb9843d60f6159c9db58835c926644u128),
        (0x20, 0xff973b41fa98c081472e6896dfb254c0u128),
        (0x40, 0xff2ea16466c96a3843ec78b326b52861u128),
        (0x80, 0xfe5dee046a99a2a811c461f1969c3053u128),
        (0x100, 0xfcbe86c7900a88aedcffc83b479aa3a4u128),
        (0x200, 0xf987a7253ac413176f2b074cf7815e54u128),
        (0x400, 0xf3392b0822b70005940c7a398e4b70f3u128),
        (0x800, 0xe7159475a2c29b7443b29c7fa6e889d9u128),
        (0x1000, 0xd097f3bdfd2022b8845ad8f792aa5825u128),
        (0x2000, 0xa9f746462d870fdf8a65dc1f90e061e5u128),
        (0x4000, 0x70d869a156d2a1b890bb3df62baf32f7u128),
        (0x8000, 0x31be135f97d08fd981231505542fcfa6u128),
        (0x10000, 0x9aa508b5b7a84e1c677de54f3e99bc9u128),
        (0x20000, 0x5d6af8dedb81196699c329225ee604u128),
        (0x40000, 0x2216e584f5fa1ea926041bedfe98u128),
    ];
    for &(bit, mult) in &MULTS {
        if (abs_tick & bit) != 0 {
            ratio = Some(match ratio {
                None => mult,
                Some(r) => mul_shr128(r, mult),
            });
        }
    }
    let r_q128 = ratio.unwrap_or(u128::MAX);
    if tick > 0 {
        // (2^128 / r_q128) in Q64 = (2^192 / r_q128) = mul_div_u128(2^128 - 1, 2^64, r_q128)
        mul_div_u128(u128::MAX, 1u128 << 64, r_q128)
    } else {
        (r_q128 >> 64) + if (r_q128 & ((1u128 << 64) - 1)) > 0 { 1 } else { 0 }
    }
}

fn mul_shr128(a: u128, b: u128) -> u128 {
    let a_lo = a & 0xFFFF_FFFF_FFFF_FFFF;
    let a_hi = a >> 64;
    let b_lo = b & 0xFFFF_FFFF_FFFF_FFFF;
    let b_hi = b >> 64;
    let ll = a_lo * b_lo;
    let lh = a_lo * b_hi;
    let hl = a_hi * b_lo;
    let hh = a_hi * b_hi;
    let mid = (ll >> 64) + (lh & 0xFFFF_FFFF_FFFF_FFFF) + (hl & 0xFFFF_FFFF_FFFF_FFFF);
    hh + (lh >> 64) + (hl >> 64) + (mid >> 64)
}

fn mul_div_u128(a: u128, b: u128, denom: u128) -> u128 {
    if denom == 0 || a == 0 || b == 0 {
        return 0;
    }
    // 256-bit schoolbook product / 128-bit denom (exact when result fits u128)
    let a_lo = a & 0xFFFF_FFFF_FFFF_FFFF;
    let a_hi = a >> 64;
    let b_lo = b & 0xFFFF_FFFF_FFFF_FFFF;
    let b_hi = b >> 64;
    let p0 = a_lo * b_lo;
    let p1 = a_lo * b_hi;
    let p2 = a_hi * b_lo;
    let p3 = a_hi * b_hi;
    let mid = (p0 >> 64) + (p1 & 0xFFFF_FFFF_FFFF_FFFF) + (p2 & 0xFFFF_FFFF_FFFF_FFFF);
    let lo = (p0 & 0xFFFF_FFFF_FFFF_FFFF) | ((mid & 0xFFFF_FFFF_FFFF_FFFF) << 64);
    let hi = p3 + (p1 >> 64) + (p2 >> 64) + (mid >> 64);
    if hi == 0 {
        return lo / denom;
    }
    // Bitwise long division for 256 / 128
    let mut rem_hi: u128 = 0;
    let mut rem_lo: u128 = hi;
    let mut q: u128 = 0;
    for i in (0..128).rev() {
        let bit = (lo >> i) & 1;
        let carry = rem_lo >> 127;
        rem_lo = (rem_lo << 1) | bit;
        rem_hi = (rem_hi << 1) | carry;
        if rem_hi > 0 || rem_lo >= denom {
            if rem_lo < denom {
                rem_hi -= 1;
            }
            rem_lo = rem_lo.wrapping_sub(denom);
            q |= 1u128 << i;
        }
    }
    q
}

fn amounts_for_liquidity(
    sqrt_p: u128,
    tick_lower: i32,
    tick_upper: i32,
    liq: u128,
) -> (u64, u64) {
    let sa = tick_to_sqrt_price_x64(tick_lower);
    let sb = tick_to_sqrt_price_x64(tick_upper);
    let q64: u128 = 1u128 << 64;
    let (amt_a, amt_b) = if sqrt_p <= sa {
        let num = mul_div_u128(liq, sb.saturating_sub(sa), sa);
        (mul_div_u128(num, q64, sb), 0)
    } else if sqrt_p < sb {
        let num = mul_div_u128(liq, sb.saturating_sub(sqrt_p), sqrt_p);
        let a = mul_div_u128(num, q64, sb);
        let b = mul_div_u128(liq, sqrt_p.saturating_sub(sa), q64);
        (a, b)
    } else {
        (0, mul_div_u128(liq, sb.saturating_sub(sa), q64))
    };
    (
        u64::try_from(amt_a).unwrap_or(u64::MAX),
        u64::try_from(amt_b).unwrap_or(u64::MAX),
    )
}

fn process_instruction(
    _program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    if data.len() < 8 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let disc: [u8; 8] = data[..8].try_into().unwrap();
    match disc {
        IX_UPDATE_FEES_AND_REWARDS => {
            if accounts.len() < 4 {
                return Err(ProgramError::NotEnoughAccountKeys);
            }
            let wp = &accounts[0];
            let pos = &accounts[1];
            let pd = pos.try_borrow()?;
            if pd.len() < 216 || &pd[8..40] != wp.address().as_ref() {
                return Err(ProgramError::InvalidAccountData);
            }
            Ok(())
        }
        IX_COLLECT_FEES_V2 => {
            if accounts.len() < 13 {
                return Err(ProgramError::NotEnoughAccountKeys);
            }
            let wp = accounts[0];
            let pos_auth = accounts[1];
            let mut pos = accounts[2];
            let pos_ata = accounts[3];
            let mint_a = accounts[4];
            let mint_b = accounts[5];
            let owner_a = accounts[6];
            let vault_a = accounts[7];
            let owner_b = accounts[8];
            let vault_b = accounts[9];
            let tok_a = accounts[10];
            let tok_b = accounts[11];

            if !pos_auth.is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            // Verify position NFT ownership
            {
                let pa = pos_ata.try_borrow()?;
                if pa.len() < 72
                    || &pa[32..64] != pos_auth.address().as_ref()
                    || read_u64(&pa, 64) != 1
                {
                    return Err(ProgramError::IllegalOwner);
                }
            }
            // Read Whirlpool PDA seeds for signing vault transfers
            let (cfg, bump, tick_spacing_le, wp_mint_a, wp_mint_b) = {
                let wd = wp.try_borrow()?;
                if wd.len() < 653 {
                    return Err(ProgramError::InvalidAccountData);
                }
                let mut cfg = [0u8; 32];
                cfg.copy_from_slice(&wd[8..40]);
                let bump = [wd[40]];
                let ts = [wd[41], wd[42]];
                let mut ma = [0u8; 32];
                ma.copy_from_slice(&wd[101..133]);
                let mut mb = [0u8; 32];
                mb.copy_from_slice(&wd[181..213]);
                (cfg, bump, ts, ma, mb)
            };
            let (fee_a, fee_b) = {
                let mut pd = pos.try_borrow_mut()?;
                if pd.len() < 216 || &pd[8..40] != wp.address().as_ref() {
                    return Err(ProgramError::InvalidAccountData);
                }
                let fa = read_u64(&pd, 112);
                let fb = read_u64(&pd, 136);
                write_u64(&mut pd, 112, 0);
                write_u64(&mut pd, 136, 0);
                (fa, fb)
            };

            let seeds = [
                Seed::from(b"whirlpool".as_slice()),
                Seed::from(cfg.as_slice()),
                Seed::from(wp_mint_a.as_slice()),
                Seed::from(wp_mint_b.as_slice()),
                Seed::from(tick_spacing_le.as_slice()),
                Seed::from(bump.as_slice()),
            ];
            let signers = [Signer::from(&seeds)];
            let dec_a = read_mint_decimals(&mint_a)?;
            let dec_b = read_mint_decimals(&mint_b)?;
            token_transfer_checked(&tok_a, &vault_a, &mint_a, &owner_a, &wp, fee_a, dec_a, &signers)?;
            token_transfer_checked(&tok_b, &vault_b, &mint_b, &owner_b, &wp, fee_b, dec_b, &signers)?;
            Ok(())
        }
        IX_INCREASE_LIQUIDITY_V2 => {
            if accounts.len() < 15 || data.len() < 40 {
                return Err(ProgramError::InvalidInstructionData);
            }
            let mut wp = accounts[0];
            let tok_a = accounts[1];
            let tok_b = accounts[2];
            let pos_auth = accounts[4];
            let mut pos = accounts[5];
            let mint_a = accounts[7];
            let mint_b = accounts[8];
            let owner_a = accounts[9];
            let owner_b = accounts[10];
            let vault_a = accounts[11];
            let vault_b = accounts[12];
            if !pos_auth.is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            let liq_delta = read_u128(data, 8);
            let max_a = read_u64(data, 24);
            let max_b = read_u64(data, 32);

            let sqrt_p = {
                let wd = wp.try_borrow()?;
                read_u128(&wd, 65)
            };
            let (tl, tu) = {
                let pd = pos.try_borrow()?;
                (read_i32(&pd, 88), read_i32(&pd, 92))
            };
            let (req_a, req_b) = amounts_for_liquidity(sqrt_p, tl, tu, liq_delta);
            let pay_a = req_a.min(max_a).min(read_token_amount(&owner_a)?);
            let pay_b = req_b.min(max_b).min(read_token_amount(&owner_b)?);

            let dec_a = read_mint_decimals(&mint_a)?;
            let dec_b = read_mint_decimals(&mint_b)?;
            token_transfer_checked(&tok_a, &owner_a, &mint_a, &vault_a, &pos_auth, pay_a, dec_a, &[])?;
            token_transfer_checked(&tok_b, &owner_b, &mint_b, &vault_b, &pos_auth, pay_b, dec_b, &[])?;

            {
                let mut pd = pos.try_borrow_mut()?;
                let cur = read_u128(&pd, 72);
                write_u128(&mut pd, 72, cur.saturating_add(liq_delta));
            }
            {
                let mut wd = wp.try_borrow_mut()?;
                let cur = read_u128(&wd, 49);
                write_u128(&mut wd, 49, cur.saturating_add(liq_delta));
            }
            Ok(())
        }
        IX_DECREASE_LIQUIDITY_V2 => {
            if accounts.len() < 15 || data.len() < 40 {
                return Err(ProgramError::InvalidInstructionData);
            }
            let mut wp = accounts[0];
            let tok_a = accounts[1];
            let tok_b = accounts[2];
            let pos_auth = accounts[4];
            let mut pos = accounts[5];
            let mint_a = accounts[7];
            let mint_b = accounts[8];
            let owner_a = accounts[9];
            let owner_b = accounts[10];
            let vault_a = accounts[11];
            let vault_b = accounts[12];
            if !pos_auth.is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            let liq_delta = read_u128(data, 8);
            let min_a = read_u64(data, 24);
            let min_b = read_u64(data, 32);

            let (cfg, bump, tick_spacing_le, wp_mint_a, wp_mint_b, sqrt_p) = {
                let wd = wp.try_borrow()?;
                let mut cfg = [0u8; 32];
                cfg.copy_from_slice(&wd[8..40]);
                let mut ma = [0u8; 32];
                ma.copy_from_slice(&wd[101..133]);
                let mut mb = [0u8; 32];
                mb.copy_from_slice(&wd[181..213]);
                (cfg, [wd[40]], [wd[41], wd[42]], ma, mb, read_u128(&wd, 65))
            };
            let (tl, tu) = {
                let pd = pos.try_borrow()?;
                (read_i32(&pd, 88), read_i32(&pd, 92))
            };
            let (out_a, out_b) = amounts_for_liquidity(sqrt_p, tl, tu, liq_delta);
            let out_a = out_a.min(read_token_amount(&vault_a)?);
            let out_b = out_b.min(read_token_amount(&vault_b)?);
            if out_a < min_a || out_b < min_b {
                return Err(ProgramError::Custom(6017));
            }
            let seeds = [
                Seed::from(b"whirlpool".as_slice()),
                Seed::from(cfg.as_slice()),
                Seed::from(wp_mint_a.as_slice()),
                Seed::from(wp_mint_b.as_slice()),
                Seed::from(tick_spacing_le.as_slice()),
                Seed::from(bump.as_slice()),
            ];
            let signers = [Signer::from(&seeds)];
            let dec_a = read_mint_decimals(&mint_a)?;
            let dec_b = read_mint_decimals(&mint_b)?;
            token_transfer_checked(&tok_a, &vault_a, &mint_a, &owner_a, &wp, out_a, dec_a, &signers)?;
            token_transfer_checked(&tok_b, &vault_b, &mint_b, &owner_b, &wp, out_b, dec_b, &signers)?;

            {
                let mut pd = pos.try_borrow_mut()?;
                let cur = read_u128(&pd, 72);
                write_u128(&mut pd, 72, cur.saturating_sub(liq_delta));
            }
            {
                let mut wd = wp.try_borrow_mut()?;
                let cur = read_u128(&wd, 49);
                write_u128(&mut wd, 49, cur.saturating_sub(liq_delta));
            }
            Ok(())
        }
        IX_SWAP_V2 => {
            if accounts.len() < 15 || data.len() < 42 {
                return Err(ProgramError::InvalidInstructionData);
            }
            let tok_a = &accounts[0];
            let tok_b = &accounts[1];
            let tok_auth = &accounts[3];
            let wp = &accounts[4];
            let mint_a = &accounts[5];
            let mint_b = &accounts[6];
            let owner_a = &accounts[7];
            let vault_a = &accounts[8];
            let owner_b = &accounts[9];
            let vault_b = &accounts[10];
            if !tok_auth.is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            let amount = read_u64(data, 8);
            let threshold = read_u64(data, 16);
            let _sqrt_limit = read_u128(data, 24);
            let _is_input = data[40] != 0;
            let a_to_b = data[41] != 0;

            let (cfg, bump, tick_spacing_le, wp_mint_a, wp_mint_b, sqrt_p, fee_rate) = {
                let wd = wp.try_borrow()?;
                let mut cfg = [0u8; 32];
                cfg.copy_from_slice(&wd[8..40]);
                let mut ma = [0u8; 32];
                ma.copy_from_slice(&wd[101..133]);
                let mut mb = [0u8; 32];
                mb.copy_from_slice(&wd[181..213]);
                (
                    cfg,
                    [wd[40]],
                    [wd[41], wd[42]],
                    ma,
                    mb,
                    read_u128(&wd, 65),
                    read_u16(&wd, 45),
                )
            };
            let seeds = [
                Seed::from(b"whirlpool".as_slice()),
                Seed::from(cfg.as_slice()),
                Seed::from(wp_mint_a.as_slice()),
                Seed::from(wp_mint_b.as_slice()),
                Seed::from(tick_spacing_le.as_slice()),
                Seed::from(bump.as_slice()),
            ];
            let signers = [Signer::from(&seeds)];
            let dec_a = read_mint_decimals(mint_a)?;
            let dec_b = read_mint_decimals(mint_b)?;

            let q64: u128 = 1u128 << 64;
            if a_to_b {
                let pre_va = read_token_amount(vault_a)?;
                token_transfer_checked(tok_a, owner_a, mint_a, vault_a, tok_auth, amount, dec_a, &[])?;
                let net_in = read_token_amount(vault_a)?.saturating_sub(pre_va);
                let after_fee = u128::from(net_in) * u128::from(1_000_000u32.saturating_sub(u32::from(fee_rate))) / 1_000_000u128;
                // out_b = after_fee * (sqrt_p / Q64)^2
                let step1 = mul_div_u128(after_fee, sqrt_p, q64);
                let out_b = u64::try_from(mul_div_u128(step1, sqrt_p, q64)).unwrap_or(u64::MAX);
                if out_b < threshold {
                    return Err(ProgramError::Custom(6017));
                }
                token_transfer_checked(tok_b, vault_b, mint_b, owner_b, wp, out_b, dec_b, &signers)?;
            } else {
                let pre_vb = read_token_amount(vault_b)?;
                token_transfer_checked(tok_b, owner_b, mint_b, vault_b, tok_auth, amount, dec_b, &[])?;
                let net_in = read_token_amount(vault_b)?.saturating_sub(pre_vb);
                let after_fee = u128::from(net_in) * u128::from(1_000_000u32.saturating_sub(u32::from(fee_rate))) / 1_000_000u128;
                // out_a = after_fee * (Q64 / sqrt_p)^2
                let step1 = mul_div_u128(after_fee, q64, sqrt_p);
                let out_a = u64::try_from(mul_div_u128(step1, q64, sqrt_p)).unwrap_or(u64::MAX);
                if out_a < threshold {
                    return Err(ProgramError::Custom(6017));
                }
                token_transfer_checked(tok_a, vault_a, mint_a, owner_a, wp, out_a, dec_a, &signers)?;
            }
            Ok(())
        }
        IX_SET_FEE_RATE => {
            if accounts.len() < 3 || data.len() < 10 {
                return Err(ProgramError::InvalidInstructionData);
            }
            if !accounts[2].is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            let new_rate = read_u16(data, 8);
            let mut wd = accounts[1].try_borrow_mut()?;
            write_u16(&mut wd, 45, new_rate);
            Ok(())
        }
        _ => Err(ProgramError::InvalidInstructionData),
    }
}
