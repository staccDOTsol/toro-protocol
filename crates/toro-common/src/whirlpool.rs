//! Zero-copy `#![no_std]` Orca Whirlpool V2 (Token-2022 compatible) discriminators,
//! account parsers, PDA seed helpers, and tick/sqrt-price utilities.

use anchor_lang::prelude::Address;
use solana_program_error::ProgramError;

pub const WHIRLPOOL_LEN: usize = 653;
pub const POSITION_LEN: usize = 216;
pub const TICK_ARRAY_SIZE: i32 = 88;
pub const MIN_TICK_INDEX: i32 = -443_636;
pub const MAX_TICK_INDEX: i32 = 443_636;

/// Verified Anchor 8-byte account discriminators for Orca Whirlpool.
pub const WHIRLPOOL_ACCOUNT_DISC: [u8; 8] = [63, 149, 209, 12, 225, 128, 99, 9];
pub const POSITION_ACCOUNT_DISC: [u8; 8] = [170, 188, 143, 228, 122, 64, 247, 208];
pub const WHIRLPOOLS_CONFIG_DISC: [u8; 8] = [157, 20, 49, 224, 217, 87, 193, 254];

/// Verified Anchor 8-byte instruction discriminators for Orca Whirlpool V2.
pub const IX_INITIALIZE_POOL_V2: [u8; 8] = [207, 45, 87, 242, 27, 63, 204, 67];
pub const IX_INITIALIZE_DYNAMIC_TICK_ARRAY: [u8; 8] = [41, 33, 165, 200, 120, 231, 142, 50];
pub const IX_OPEN_POSITION_WITH_TOKEN_EXTENSIONS: [u8; 8] = [212, 47, 95, 92, 114, 102, 131, 250];
pub const IX_CLOSE_POSITION_WITH_TOKEN_EXTENSIONS: [u8; 8] = [1, 182, 135, 59, 155, 25, 99, 223];
pub const IX_INCREASE_LIQUIDITY_V2: [u8; 8] = [133, 29, 89, 223, 69, 238, 176, 10];
pub const IX_DECREASE_LIQUIDITY_V2: [u8; 8] = [58, 127, 188, 62, 79, 82, 196, 96];
pub const IX_REPOSITION_LIQUIDITY_V2: [u8; 8] = [191, 169, 224, 11, 131, 19, 158, 253];
pub const IX_UPDATE_FEES_AND_REWARDS: [u8; 8] = [154, 230, 250, 13, 236, 209, 75, 223];
pub const IX_COLLECT_FEES_V2: [u8; 8] = [207, 117, 95, 191, 229, 180, 226, 15];
pub const IX_SET_FEE_RATE: [u8; 8] = [53, 243, 137, 65, 8, 140, 158, 6];
pub const IX_SWAP_V2: [u8; 8] = [43, 4, 237, 11, 26, 201, 30, 98];

/// Orca Whirlpool Token-2022 NFT update authority.
pub const ORCA_NFT_UPDATE_AUTH: Address =
    anchor_lang::address!("3axbTs2z5GBy6usVbNVoqEgZMng3vZvMnAoX29BFfwhr");
/// Canonical Orca mainnet WhirlpoolsConfig (`wSOL/USDC/USDT/JLP/cbBTC/...` Tier 2 majors).
pub const ORCA_MAINNET_CONFIG: Address =
    anchor_lang::address!("2LecshUwdy9xi7meFgHtFJQNSKk4KdTrcpvaB56dP2NQ");
/// Stacc's primary `12Nqk2jy` `proto25` (25% protocol rake) Orca WhirlpoolsConfig (Tier 1 empire).
pub const EMPIRE_ORCA_CONFIG: Address =
    anchor_lang::address!("2JFwRaPCGHEaMKBqHWzAx4bZS8ZRQ9GohUzG3fKYB52Z");

#[inline]
fn read_addr(d: &[u8], off: usize) -> Address {
    let mut b = [0u8; 32];
    b.copy_from_slice(&d[off..off + 32]);
    Address::new_from_array(b)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedWhirlpool {
    pub whirlpools_config: Address,
    pub tick_spacing: u16,
    pub fee_rate: u16,
    pub protocol_fee_rate: u16,
    pub liquidity: u128,
    pub sqrt_price: u128,
    pub tick_current_index: i32,
    pub token_mint_a: Address,
    pub token_vault_a: Address,
    pub token_mint_b: Address,
    pub token_vault_b: Address,
}

impl ParsedWhirlpool {
    pub fn parse(d: &[u8]) -> Result<Self, ProgramError> {
        if d.len() != WHIRLPOOL_LEN || d[0..8] != WHIRLPOOL_ACCOUNT_DISC {
            return Err(ProgramError::InvalidAccountData);
        }
        Ok(Self {
            whirlpools_config: read_addr(d, 8),
            tick_spacing: u16::from_le_bytes([d[41], d[42]]),
            fee_rate: u16::from_le_bytes([d[45], d[46]]),
            protocol_fee_rate: u16::from_le_bytes([d[47], d[48]]),
            liquidity: u128::from_le_bytes(d[49..65].try_into().unwrap()),
            sqrt_price: u128::from_le_bytes(d[65..81].try_into().unwrap()),
            tick_current_index: i32::from_le_bytes(d[81..85].try_into().unwrap()),
            token_mint_a: read_addr(d, 101),
            token_vault_a: read_addr(d, 133),
            token_mint_b: read_addr(d, 181),
            token_vault_b: read_addr(d, 213),
        })
    }

    /// Converts Whirlpool `sqrt_price` (Q64.64) into `price_b_per_a` in `Q64` fixed-point:
    /// `floor(sqrt_price^2 / 2^64)`.
    #[inline]
    pub fn spot_price_b_per_a_x64(&self) -> u128 {
        // Split sqrt_price = hi * 2^64 + lo to avoid u128 overflow:
        // (hi*2^64 + lo)^2 / 2^64 = hi^2 * 2^64 + 2*hi*lo + (lo^2 >> 64)
        let hi = self.sqrt_price >> 64;
        let lo = self.sqrt_price & u128::from(u64::MAX);
        let term_hi = hi.saturating_mul(hi).saturating_mul(1u128 << 64);
        let term_mid = hi.saturating_mul(lo).saturating_mul(2);
        let term_lo = (lo * lo) >> 64;
        term_hi.saturating_add(term_mid).saturating_add(term_lo)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedPosition {
    pub whirlpool: Address,
    pub position_mint: Address,
    pub liquidity: u128,
    pub tick_lower_index: i32,
    pub tick_upper_index: i32,
    pub fee_owed_a: u64,
    pub fee_owed_b: u64,
}

impl ParsedPosition {
    pub fn parse(d: &[u8]) -> Result<Self, ProgramError> {
        if d.len() != POSITION_LEN || d[0..8] != POSITION_ACCOUNT_DISC {
            return Err(ProgramError::InvalidAccountData);
        }
        Ok(Self {
            whirlpool: read_addr(d, 8),
            position_mint: read_addr(d, 40),
            liquidity: u128::from_le_bytes(d[72..88].try_into().unwrap()),
            tick_lower_index: i32::from_le_bytes(d[88..92].try_into().unwrap()),
            tick_upper_index: i32::from_le_bytes(d[92..96].try_into().unwrap()),
            fee_owed_a: u64::from_le_bytes(d[112..120].try_into().unwrap()),
            fee_owed_b: u64::from_le_bytes(d[136..144].try_into().unwrap()),
        })
    }
}

/// Aligns `tick` down to a multiple of `tick_spacing`.
#[inline]
pub fn align_tick_floor(tick: i32, tick_spacing: u16) -> i32 {
    let ts = i32::from(tick_spacing).max(1);
    tick.div_euclid(ts) * ts
}

/// Aligns `tick` up to a multiple of `tick_spacing`.
#[inline]
pub fn align_tick_ceil(tick: i32, tick_spacing: u16) -> i32 {
    let ts = i32::from(tick_spacing).max(1);
    let rem = tick.rem_euclid(ts);
    if rem == 0 {
        tick
    } else {
        tick + (ts - rem)
    }
}
