//! Checked `u128` floor-safe math, PR #694 rate conversions, NAV fixed-point
//! helpers, and the #709 fee waterfall splitter (`burnt-toroSOL` sink ->
//! crank tip + capped creator harvest -> `60/40` burn vs add-liq).

use solana_program_error::ProgramError;

pub const BPS_DENOM: u128 = 10_000;
pub const BPS_DENOM_U16: u16 = 10_000;

/// Fixed-point 64.64 scale (`2^64`).
pub const Q64: u128 = 1u128 << 64;

/// Default 60/40 split (`60%` BURN, `40%` ADD LIQ).
pub const DEFAULT_BURN_SHARE_BPS: u16 = 6_000;
pub const DEFAULT_ADD_LIQ_SHARE_BPS: u16 = 4_000;

/// Hard anti-honeypot protocol caps (Board #709 & #730).
pub const MAX_PROTOCOL_FEE_BPS: u16 = 5_000;
pub const MAX_CRANK_TIP_BPS: u16 = 250;
pub const DEFAULT_MAX_SPOT_TWAP_DEV_BPS: u16 = 200;
pub const MAX_CREATOR_HARVEST_BPS: u16 = 2_000;
pub const MAX_WRAP_REFERRAL_BPS: u16 = 100;
pub const MAX_T22_TRANSFER_FEE_BPS: u16 = 1_000;
pub const MAX_WHIRLPOOL_FEE_RATE: u16 = 60_000;
pub const MAX_ROUTER_FEE_BPS: u16 = 500;
pub const MIN_BURN_SHARE_BPS: u16 = 5_000;

/// Exact PR #694 floor-rounded conversion: `floor(amount * numerator / denominator)`.
/// Rejects zero output and overflow so backing per token (`escrow / supply`) NEVER falls.
#[inline]
pub fn convert_floor_nonzero(
    amount: u64,
    numerator: u128,
    denominator: u128,
) -> Result<u64, ProgramError> {
    if amount == 0 || denominator == 0 {
        return Err(ProgramError::ArithmeticOverflow);
    }
    let out = u128::from(amount)
        .checked_mul(numerator)
        .and_then(|p| p.checked_div(denominator))
        .and_then(|v| u64::try_from(v).ok())
        .filter(|&v| v != 0)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    Ok(out)
}

/// Checked floor-rounded conversion allowing zero output (`floor(amount * num / den)`).
#[inline]
pub fn mul_div_floor(amount: u64, numerator: u128, denominator: u128) -> Result<u64, ProgramError> {
    if denominator == 0 {
        return Err(ProgramError::ArithmeticOverflow);
    }
    if amount == 0 || numerator == 0 {
        return Ok(0);
    }
    let out = u128::from(amount)
        .checked_mul(numerator)
        .and_then(|p| p.checked_div(denominator))
        .and_then(|v| u64::try_from(v).ok())
        .ok_or(ProgramError::ArithmeticOverflow)?;
    Ok(out)
}

/// Checked ceiling-rounded conversion (`ceil(amount * num / den)`).
#[inline]
pub fn mul_div_ceil(amount: u64, numerator: u128, denominator: u128) -> Result<u64, ProgramError> {
    if denominator == 0 {
        return Err(ProgramError::ArithmeticOverflow);
    }
    if amount == 0 || numerator == 0 {
        return Ok(0);
    }
    let prod = u128::from(amount)
        .checked_mul(numerator)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let out = prod
        .checked_add(denominator - 1)
        .and_then(|p| p.checked_div(denominator))
        .and_then(|v| u64::try_from(v).ok())
        .ok_or(ProgramError::ArithmeticOverflow)?;
    Ok(out)
}

/// Checked BPS share rounded down: `floor(amount * bps / 10_000)`.
#[inline]
pub fn bps_mul_floor(amount: u64, bps: u16) -> Result<u64, ProgramError> {
    if bps > BPS_DENOM_U16 {
        return Err(ProgramError::InvalidArgument);
    }
    mul_div_floor(amount, u128::from(bps), BPS_DENOM)
}

/// Checked BPS fee rounded UP: `ceil(amount * bps / 10_000)` (matches Token-2022 & PR #1508).
#[inline]
pub fn bps_mul_ceil(amount: u64, bps: u16) -> Result<u64, ProgramError> {
    if bps > BPS_DENOM_U16 {
        return Err(ProgramError::InvalidArgument);
    }
    mul_div_ceil(amount, u128::from(bps), BPS_DENOM)
}

/// Computes `Q64` fixed-point backing floor: `floor(backing * 2^64 / supply)`.
/// When `supply == 0`, returns `Q64` (`1.0`).
#[inline]
pub fn calc_nav_x64(backing: u64, supply: u64) -> Result<u128, ProgramError> {
    if supply == 0 {
        return Ok(Q64);
    }
    u128::from(backing)
        .checked_mul(Q64)
        .and_then(|p| p.checked_div(u128::from(supply)))
        .ok_or(ProgramError::ArithmeticOverflow)
}

/// Computes relative `Q64` floor price of `asset` denominated in `quote` (e.g. `toroSOL`):
/// `price_x64 = floor((asset_backing / asset_supply) / (quote_backing / quote_supply) * 2^64)`.
/// Uses shift-normalized `2^32` long-division steps so extreme ratios NEVER saturate or overflow.
#[inline]
pub fn calc_relative_price_x64(
    asset_backing: u64,
    asset_supply: u64,
    quote_backing: u64,
    quote_supply: u64,
) -> Result<u128, ProgramError> {
    let asset_nav_x64 = calc_nav_x64(asset_backing, asset_supply)?;
    let quote_nav_x64 = calc_nav_x64(quote_backing, quote_supply)?;
    if quote_nav_x64 == 0 {
        return Err(ProgramError::ArithmeticOverflow);
    }
    let q32 = 1u128 << 32;
    let hi = asset_nav_x64 / quote_nav_x64;
    let mut rem = asset_nav_x64 % quote_nav_x64;
    let mut den = quote_nav_x64;

    // Normalize (rem, den) by right-shifting both equally whenever `rem * 2^32` would overflow u128.
    let step_div = |r: &mut u128, d: &mut u128| -> u128 {
        if *r == 0 || *d == 0 {
            return 0;
        }
        if r.leading_zeros() < 32 {
            let shift = 32 - r.leading_zeros();
            *r >>= shift;
            *d = (*d >> shift).max(1);
        }
        let num = *r << 32;
        let q = num / *d;
        *r = num % *d;
        q
    };

    let mid_q = step_div(&mut rem, &mut den);
    let lo_q = step_div(&mut rem, &mut den);
    let frac = mid_q
        .checked_mul(q32)
        .and_then(|v| v.checked_add(lo_q))
        .ok_or(ProgramError::ArithmeticOverflow)?;
    hi.checked_mul(Q64)
        .and_then(|v| v.checked_add(frac))
        .ok_or(ProgramError::ArithmeticOverflow)
}

/// Computes `|a - b| * 10_000 / reference` in basis points, capped at `10_000`.
#[inline]
pub fn abs_delta_bps_u128(a: u128, b: u128, reference: u128) -> u16 {
    if reference == 0 {
        return 0;
    }
    let diff = a.abs_diff(b);
    if diff == 0 {
        return 0;
    }
    // Avoid overflow on huge Q64 prices by dividing first if needed.
    let bps = match diff.checked_mul(BPS_DENOM) {
        Some(num) => num / reference,
        None => {
            let scaled_ref = (reference / BPS_DENOM).max(1);
            diff / scaled_ref
        }
    };
    core::cmp::min(bps, BPS_DENOM) as u16
}

/// Exact #709 fee waterfall output with zero dust leak:
/// `protocol_fee + crank_tip + creator_share + burn_amount + add_liq_amount == total`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FeeWaterfall {
    /// Mandatory protocol cut -> 100% routed to `burnt-toroSOL` sink.
    pub protocol_fee: u64,
    /// Optional permissionless cranker tip.
    pub crank_tip: u64,
    /// Optional capped creator harvest share (`<= 2000 bps`).
    pub creator_share: u64,
    /// `60%` (default) BURN share of remainder (+ any rounding dust!).
    pub burn_amount: u64,
    /// `40%` (default) ADD LIQ share of remainder (strictly 0-custody PDA!).
    pub add_liq_amount: u64,
}

/// Computes the exact #709 fee waterfall:
/// 1. Mandatory `burnt-toroSOL` protocol sink (`protocol_fee_bps`)
/// 2. Optional `crank_tip_bps` + capped `creator_harvest_bps` (`<= MAX_CREATOR_HARVEST_BPS`)
/// 3. Remainder split strictly `burn_share_bps / add_liq_share_bps` (`60/40` default),
///    with rounding dust ALWAYS favoring `burn_amount` so zero atoms leak and NAV strictly rises!
#[inline]
pub fn compute_fee_waterfall(
    total: u64,
    protocol_fee_bps: u16,
    crank_tip_bps: u16,
    creator_harvest_bps: u16,
    burn_share_bps: u16,
    add_liq_share_bps: u16,
) -> Result<FeeWaterfall, ProgramError> {
    if protocol_fee_bps > MAX_PROTOCOL_FEE_BPS
        || crank_tip_bps > MAX_CRANK_TIP_BPS
        || creator_harvest_bps > MAX_CREATOR_HARVEST_BPS
    {
        return Err(ProgramError::InvalidArgument);
    }
    let top_bps = u32::from(protocol_fee_bps) + u32::from(crank_tip_bps) + u32::from(creator_harvest_bps);
    if top_bps > u32::from(BPS_DENOM_U16) {
        return Err(ProgramError::InvalidArgument);
    }
    if u32::from(burn_share_bps) + u32::from(add_liq_share_bps) != u32::from(BPS_DENOM_U16) {
        return Err(ProgramError::InvalidArgument);
    }
    if total == 0 {
        return Ok(FeeWaterfall::default());
    }

    let protocol_fee = bps_mul_floor(total, protocol_fee_bps)?;
    let crank_tip = bps_mul_floor(total, crank_tip_bps)?;
    let creator_share = bps_mul_floor(total, creator_harvest_bps)?;

    let deducted = protocol_fee
        .checked_add(crank_tip)
        .and_then(|v| v.checked_add(creator_share))
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let remainder = total
        .checked_sub(deducted)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    let add_liq_amount = bps_mul_floor(remainder, add_liq_share_bps)?;
    let burn_amount = remainder
        .checked_sub(add_liq_amount)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    Ok(FeeWaterfall {
        protocol_fee,
        crank_tip,
        creator_share,
        burn_amount,
        add_liq_amount,
    })
}
