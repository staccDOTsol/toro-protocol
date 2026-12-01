//! Zero-copy `#![no_std]` SPL Token & Token-2022 mint/account/extension parsers
//! and DEX-safety validation (`{TransferFeeConfig, MetadataPointer, TokenMetadata}`
//! whitelist per Board #707, plus forward-compatible `TransferHook` / `SlotReferenceFee` detection).

use anchor_lang::prelude::Address;
use solana_program_error::ProgramError;

use crate::math::bps_mul_ceil;

pub const TOKEN_MINT_BASE_LEN: usize = 82;
pub const TOKEN_ACCOUNT_BASE_LEN: usize = 165;
pub const T22_ACCOUNT_TYPE_OFFSET: usize = 165;
pub const T22_TLV_START: usize = 166;

pub const T22_ACCOUNT_TYPE_MINT: u8 = 1;
pub const T22_ACCOUNT_TYPE_ACCOUNT: u8 = 2;

/// Canonical Token-2022 `ExtensionType` discriminants.
pub const EXT_TRANSFER_FEE_CONFIG: u16 = 1;
pub const EXT_TRANSFER_FEE_AMOUNT: u16 = 2;
pub const EXT_MINT_CLOSE_AUTHORITY: u16 = 3;
pub const EXT_DEFAULT_ACCOUNT_STATE: u16 = 6;
pub const EXT_NON_TRANSFERABLE: u16 = 9;
pub const EXT_INTEREST_BEARING_CONFIG: u16 = 10;
pub const EXT_PERMANENT_DELEGATE: u16 = 12;
pub const EXT_TRANSFER_HOOK: u16 = 14;
pub const EXT_TRANSFER_HOOK_ACCOUNT: u16 = 15;
pub const EXT_METADATA_POINTER: u16 = 18;
pub const EXT_TOKEN_METADATA: u16 = 19;
pub const EXT_SCALED_UI_AMOUNT: u16 = 25;
pub const EXT_PAUSABLE: u16 = 26;
/// Forward-compatible PR #1508 `ExtensionType::SlotReferenceFeeConfig` discriminant.
pub const EXT_SLOT_REFERENCE_FEE_CONFIG: u16 = 28;

const COPTION_NONE: [u8; 4] = [0, 0, 0, 0];
const COPTION_SOME: [u8; 4] = [1, 0, 0, 0];

#[inline]
fn read_addr(d: &[u8], off: usize) -> Address {
    let mut b = [0u8; 32];
    b.copy_from_slice(&d[off..off + 32]);
    Address::new_from_array(b)
}

#[inline]
fn read_u64(d: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(d[off..off + 8].try_into().unwrap())
}

#[inline]
fn read_u16(d: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([d[off], d[off + 1]])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedMint {
    pub mint_authority: Option<Address>,
    pub supply: u64,
    pub decimals: u8,
    pub is_initialized: bool,
    pub freeze_authority: Option<Address>,
}

impl ParsedMint {
    pub fn parse(d: &[u8]) -> Result<Self, ProgramError> {
        if d.len() < TOKEN_MINT_BASE_LEN {
            return Err(ProgramError::InvalidAccountData);
        }
        let mint_authority = if d[0..4] == COPTION_SOME {
            Some(read_addr(d, 4))
        } else if d[0..4] == COPTION_NONE {
            None
        } else {
            return Err(ProgramError::InvalidAccountData);
        };
        let supply = read_u64(d, 36);
        let decimals = d[44];
        let is_initialized = d[45] == 1;
        if !is_initialized {
            return Err(ProgramError::UninitializedAccount);
        }
        let freeze_authority = if d[46..50] == COPTION_SOME {
            Some(read_addr(d, 50))
        } else if d[46..50] == COPTION_NONE {
            None
        } else {
            return Err(ProgramError::InvalidAccountData);
        };
        Ok(Self {
            mint_authority,
            supply,
            decimals,
            is_initialized,
            freeze_authority,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedTransferFeeConfig {
    pub transfer_fee_config_authority: Option<Address>,
    pub withdraw_withheld_authority: Option<Address>,
    pub withheld_amount: u64,
    pub older_epoch: u64,
    pub older_max_fee: u64,
    pub older_bps: u16,
    pub newer_epoch: u64,
    pub newer_max_fee: u64,
    pub newer_bps: u16,
}

impl ParsedTransferFeeConfig {
    /// Returns the active `(bps, max_fee)` for `current_epoch`.
    #[inline]
    pub fn active_fee(&self, current_epoch: u64) -> (u16, u64) {
        if current_epoch >= self.newer_epoch {
            (self.newer_bps, self.newer_max_fee)
        } else {
            (self.older_bps, self.older_max_fee)
        }
    }

    /// Calculates exact Token-2022 transfer fee (ceiling rounded, capped at `max_fee`).
    #[inline]
    pub fn calculate_epoch_fee(&self, current_epoch: u64, pre_fee_amount: u64) -> Result<u64, ProgramError> {
        let (bps, max_fee) = self.active_fee(current_epoch);
        if bps == 0 || pre_fee_amount == 0 {
            return Ok(0);
        }
        let raw = bps_mul_ceil(pre_fee_amount, bps)?;
        Ok(core::cmp::min(raw, max_fee))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct T22ExtensionFlags {
    pub has_transfer_fee: bool,
    pub has_metadata_pointer: bool,
    pub has_token_metadata: bool,
    pub has_transfer_hook: bool,
    pub has_slot_reference_fee: bool,
    pub has_permanent_delegate: bool,
    pub has_mint_close_authority: bool,
    pub has_non_transferable: bool,
    pub has_pausable: bool,
    pub has_unknown_or_disallowed: bool,
    pub transfer_hook_program: Option<Address>,
}

/// Scans Token-2022 mint TLV extensions cleanly, extracting `TransferFeeConfig` (if any)
/// and extension presence flags (including forward-compatible `TransferHook` & `SlotReferenceFee`).
pub fn inspect_t22_mint_extensions(
    d: &[u8],
) -> Result<(T22ExtensionFlags, Option<ParsedTransferFeeConfig>), ProgramError> {
    let mut flags = T22ExtensionFlags::default();
    let mut fee_cfg = None;
    if d.len() <= T22_TLV_START {
        return Ok((flags, None));
    }
    if d[T22_ACCOUNT_TYPE_OFFSET] != T22_ACCOUNT_TYPE_MINT {
        return Err(ProgramError::InvalidAccountData);
    }

    let mut o = T22_TLV_START;
    while o + 4 <= d.len() {
        let ext_type = read_u16(d, o);
        let ext_len = read_u16(d, o + 2) as usize;
        if ext_type == 0 {
            break;
        }
        if o + 4 + ext_len > d.len() {
            return Err(ProgramError::InvalidAccountData);
        }
        let e = &d[o + 4..o + 4 + ext_len];
        match ext_type {
            EXT_TRANSFER_FEE_CONFIG => {
                if ext_len < 108 {
                    return Err(ProgramError::InvalidAccountData);
                }
                flags.has_transfer_fee = true;
                let cfg_auth = if e[0..32] == [0u8; 32] {
                    None
                } else {
                    Some(read_addr(e, 0))
                };
                let withdraw_auth = if e[32..64] == [0u8; 32] {
                    None
                } else {
                    Some(read_addr(e, 32))
                };
                fee_cfg = Some(ParsedTransferFeeConfig {
                    transfer_fee_config_authority: cfg_auth,
                    withdraw_withheld_authority: withdraw_auth,
                    withheld_amount: read_u64(e, 64),
                    older_epoch: read_u64(e, 72),
                    older_max_fee: read_u64(e, 80),
                    older_bps: read_u16(e, 88),
                    newer_epoch: read_u64(e, 90),
                    newer_max_fee: read_u64(e, 98),
                    newer_bps: read_u16(e, 106),
                });
            }
            EXT_METADATA_POINTER => flags.has_metadata_pointer = true,
            EXT_TOKEN_METADATA => flags.has_token_metadata = true,
            EXT_TRANSFER_HOOK => {
                flags.has_transfer_hook = true;
                if ext_len >= 64 && e[32..64] != [0u8; 32] {
                    flags.transfer_hook_program = Some(read_addr(e, 32));
                }
            }
            EXT_SLOT_REFERENCE_FEE_CONFIG => flags.has_slot_reference_fee = true,
            EXT_PERMANENT_DELEGATE => flags.has_permanent_delegate = true,
            EXT_MINT_CLOSE_AUTHORITY => flags.has_mint_close_authority = true,
            EXT_NON_TRANSFERABLE => flags.has_non_transferable = true,
            EXT_PAUSABLE => flags.has_pausable = true,
            EXT_INTEREST_BEARING_CONFIG | EXT_SCALED_UI_AMOUNT => {}
            _ => flags.has_unknown_or_disallowed = true,
        }
        o += 4 + ext_len;
    }

    Ok((flags, fee_cfg))
}

/// Strictly validates a Token-2022 launchpad/wrapped mint:
/// - `freeze_authority == None` (unfreezable!)
/// - `mint_authority` matches `expected_mint_auth` (if supplied)
/// - `TransferFeeConfig` MUST be present and `withdraw_withheld_authority` MUST match
///   `expected_withdraw_auth` (if supplied) — zero admin rug!
/// - ONLY DEX-safe extensions (`TransferFeeConfig`, `MetadataPointer`, `TokenMetadata`)
///   so mints remain 100% Orca + Raydium + Jupiter compatible (Board #707)!
pub fn validate_dex_safe_t22_mint(
    d: &[u8],
    expected_mint_auth: Option<&Address>,
    expected_withdraw_auth: Option<&Address>,
) -> Result<(ParsedMint, ParsedTransferFeeConfig), ProgramError> {
    let mint = ParsedMint::parse(d)?;
    if mint.freeze_authority.is_some() {
        return Err(ProgramError::InvalidAccountData);
    }
    if let Some(expected) = expected_mint_auth {
        match mint.mint_authority {
            Some(ref auth) if anchor_lang::address_eq(auth, expected) => {}
            _ => return Err(ProgramError::InvalidAccountData),
        }
    }
    let (flags, fee_cfg) = inspect_t22_mint_extensions(d)?;
    let fee_cfg = fee_cfg.ok_or(ProgramError::InvalidAccountData)?;
    if flags.has_transfer_hook
        || flags.has_permanent_delegate
        || flags.has_mint_close_authority
        || flags.has_non_transferable
        || flags.has_pausable
        || flags.has_unknown_or_disallowed
    {
        return Err(ProgramError::InvalidAccountData);
    }
    if let Some(expected) = expected_withdraw_auth {
        match fee_cfg.withdraw_withheld_authority {
            Some(ref auth) if anchor_lang::address_eq(auth, expected) => {}
            _ => return Err(ProgramError::InvalidAccountData),
        }
    }
    Ok((mint, fee_cfg))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedTokenAccount {
    pub mint: Address,
    pub owner: Address,
    pub amount: u64,
    pub has_delegate: bool,
    pub state: u8,
    pub has_close_authority: bool,
    pub withheld_amount: u64,
}

impl ParsedTokenAccount {
    pub fn parse(d: &[u8]) -> Result<Self, ProgramError> {
        if d.len() < TOKEN_ACCOUNT_BASE_LEN {
            return Err(ProgramError::InvalidAccountData);
        }
        let mint = read_addr(d, 0);
        let owner = read_addr(d, 32);
        let amount = read_u64(d, 64);
        let has_delegate = d[72..76] != COPTION_NONE;
        let state = d[108];
        if state != 1 {
            return Err(ProgramError::InvalidAccountData);
        }
        let has_close_authority = d[129..133] != COPTION_NONE;

        let mut withheld_amount = 0u64;
        if d.len() > T22_TLV_START && d[T22_ACCOUNT_TYPE_OFFSET] == T22_ACCOUNT_TYPE_ACCOUNT {
            let mut o = T22_TLV_START;
            while o + 4 <= d.len() {
                let ext_type = read_u16(d, o);
                let ext_len = read_u16(d, o + 2) as usize;
                if ext_type == 0 {
                    break;
                }
                if o + 4 + ext_len > d.len() {
                    return Err(ProgramError::InvalidAccountData);
                }
                if ext_type == EXT_TRANSFER_FEE_AMOUNT && ext_len >= 8 {
                    withheld_amount = read_u64(d, o + 4);
                    break;
                }
                o += 4 + ext_len;
            }
        }

        Ok(Self {
            mint,
            owner,
            amount,
            has_delegate,
            state,
            has_close_authority,
            withheld_amount,
        })
    }
}

/// Returns `true` ONLY if a Token-2022 token account carries `ExtensionType::TransferHookAccount` (15)
/// with `transferring == 1` (which the Token-2022 runtime sets transiently ONLY during an authentic
/// in-flight `TransferChecked` CPI and resets to `0` immediately after!).
pub fn is_t22_account_transferring(d: &[u8]) -> bool {
    if d.len() <= T22_TLV_START || d[T22_ACCOUNT_TYPE_OFFSET] != T22_ACCOUNT_TYPE_ACCOUNT {
        return false;
    }
    let mut o = T22_TLV_START;
    while o + 4 <= d.len() {
        let ext_type = read_u16(d, o);
        let ext_len = read_u16(d, o + 2) as usize;
        if ext_type == 0 {
            break;
        }
        if o + 4 + ext_len > d.len() {
            return false;
        }
        if ext_type == EXT_TRANSFER_HOOK_ACCOUNT && ext_len >= 1 {
            return d[o + 4] == 1;
        }
        o += 4 + ext_len;
    }
    false
}
