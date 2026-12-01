//! Shared zero-copy raw Pinocchio CPI builders & account layout decoders for:
//! - System Program (`transfer`, `create_account`)
//! - SPL Token & Token-2022 (`transfer_checked`, `burn`, `burn_checked`, `mint_to`,
//!   `sync_native`, `initialize_account3`, `close_account`, `initialize_mint2`,
//!   `initialize_transfer_fee_config`, `set_transfer_fee`,
//!   `harvest_withheld_tokens_to_mint`, `withdraw_withheld_tokens_from_mint`,
//!   `withdraw_withheld_tokens_from_accounts`)
//! - SPL / Sanctum StakePool (`DepositSol`, `DepositSolWithSlippage`, `WithdrawSol`,
//!   `WithdrawSolWithSlippage`, `UpdateStakePoolBalance`, `SetFee`, `SetManager`)
//! - Orca Whirlpool V2 (`initialize_pool_v2`, `open_position_with_token_extensions`,
//!   `close_position_with_token_extensions`, `increase_liquidity_v2`,
//!   `decrease_liquidity_v2`, `reposition_liquidity_v2`, `update_fees_and_rewards`,
//!   `collect_fees_v2`, `set_fee_rate`, `swap_v2`)
//! - Truncation-proof self-CPI event helper (`EVENT_IX_TAG_LE`)
//!
//! Owned by `@launchpad-dev`; shared with `@wrap-dev`, `@liq-manager-dev`, `@router-dev`.

extern crate alloc;
use alloc::vec::Vec;

use anchor_lang::prelude::*;
use pinocchio::{
    cpi::{invoke_signed_with_bounds, Seed, Signer as PSigner},
    instruction::{InstructionAccount, InstructionView},
    AccountView,
};
use toro_common::{
    derive_stake_pool_withdraw_authority, encode_deposit_sol, encode_deposit_sol_with_slippage,
    encode_withdraw_sol, encode_withdraw_sol_with_slippage, is_pinned_stake_pool_program,
    is_supported_token_program, ParsedMint, ParsedPosition, ParsedStakePool, ParsedTokenAccount,
    ParsedWhirlpool, IX_CLOSE_POSITION_WITH_TOKEN_EXTENSIONS, IX_COLLECT_FEES_V2,
    IX_DECREASE_LIQUIDITY_V2, IX_INCREASE_LIQUIDITY_V2, IX_INITIALIZE_POOL_V2,
    IX_OPEN_POSITION_WITH_TOKEN_EXTENSIONS, IX_REPOSITION_LIQUIDITY_V2, IX_SET_FEE_RATE,
    IX_SET_MANAGER, IX_SWAP_V2, IX_UPDATE_FEES_AND_REWARDS, IX_UPDATE_STAKE_POOL_BALANCE,
    ORCA_WHIRLPOOL_PROGRAM_ID, SYSTEM_PROGRAM_ID, TOKEN_2022_PROGRAM_ID,
};

use crate::state::{ToroError, EVENT_AUTHORITY_SEED};

/// Helper converting `&[&[u8]]` seed slices into a Pinocchio `PSigner` (up to 4 seeds).
#[inline]
pub fn make_signer_seeds<'a>(seeds: &'a [&'a [u8]]) -> Result<[Seed<'a>; 4]> {
    if seeds.is_empty() || seeds.len() > 4 {
        return Err(ToroError::InvalidAccountOwner.into());
    }
    let mut arr = [
        Seed::from(&[][..]),
        Seed::from(&[][..]),
        Seed::from(&[][..]),
        Seed::from(&[][..]),
    ];
    for (i, s) in seeds.iter().enumerate() {
        arr[i] = Seed::from(*s);
    }
    Ok(arr)
}

/// Non-generic stack-buffered CPI dispatcher (eliminates 24x monomorphized `invoke_fixed<N>`
/// stubs in SBF `.text` while keeping zero heap allocation for up to 24 accounts!).
#[inline(never)]
fn invoke_slice(
    program_id: &Address,
    accounts: &[&AccountView],
    writable: &[bool],
    signers_mask: &[bool],
    data: &[u8],
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let n = accounts.len();
    if n > 24 || writable.len() != n || signers_mask.len() != n {
        return Err(ToroError::InvalidAccountOwner.into());
    }
    let mut metas = [const { core::mem::MaybeUninit::<InstructionAccount>::uninit() }; 24];
    let mut i = 0usize;
    while i < n {
        metas[i].write(InstructionAccount::new(
            accounts[i].address(),
            writable[i],
            signers_mask[i],
        ));
        i += 1;
    }
    // SAFETY: `metas[0..n]` were all initialized in the loop above.
    let metas_slice =
        unsafe { core::slice::from_raw_parts(metas.as_ptr() as *const InstructionAccount, n) };
    let ix = InstructionView {
        program_id,
        accounts: metas_slice,
        data,
    };
    if pda_seeds.is_empty() {
        invoke_signed_with_bounds::<24, _>(&ix, accounts, &[])?;
    } else {
        let seed_arr = make_signer_seeds(pda_seeds)?;
        let signer = PSigner::from(&seed_arr[..pda_seeds.len()]);
        invoke_signed_with_bounds::<24, _>(&ix, accounts, &[signer])?;
    }
    Ok(())
}

#[inline(always)]
fn invoke_fixed<const N: usize>(
    program_id: &Address,
    accounts: [&AccountView; N],
    writable: [bool; N],
    signers_mask: [bool; N],
    data: &[u8],
    pda_seeds: &[&[u8]],
) -> Result<()> {
    invoke_slice(program_id, &accounts, &writable, &signers_mask, data, pda_seeds)
}

#[inline(never)]
fn invoke_dynamic(
    program_id: &Address,
    accounts: &[&AccountView],
    writable: &[bool],
    signer_indices: &[usize],
    data: &[u8],
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let metas: Vec<InstructionAccount> = accounts
        .iter()
        .zip(writable.iter())
        .enumerate()
        .map(|(i, (acc, &w))| {
            InstructionAccount::new(acc.address(), w, signer_indices.contains(&i))
        })
        .collect();
    let ix = InstructionView {
        program_id,
        accounts: &metas,
        data,
    };
    if pda_seeds.is_empty() {
        invoke_signed_with_bounds::<64, _>(&ix, accounts, &[])?;
    } else {
        let seed_arr = make_signer_seeds(pda_seeds)?;
        let signer = PSigner::from(&seed_arr[..pda_seeds.len()]);
        invoke_signed_with_bounds::<64, _>(&ix, accounts, &[signer])?;
    }
    Ok(())
}

// =============================================================================
// Truncation-Proof Self-CPI Event Emitter (`EVENT_IX_TAG_LE`)
// =============================================================================

#[inline(never)]
fn emit_raw_opt_cpi(
    event_authority: Option<(&AccountView, u8)>,
    full_cpi_data: &[u8],
) -> Result<()> {
    if full_cpi_data.len() < 8 {
        return Err(ToroError::MathOverflow.into());
    }
    anchor_lang::event::sol_log_data(&[&full_cpi_data[8..]]);
    if let Some((ev_auth, ev_bump)) = event_authority {
        let bump = [ev_bump];
        let seeds: &[&[u8]] = &[EVENT_AUTHORITY_SEED, &bump];
        invoke_slice(
            &crate::ID,
            &[ev_auth],
            &[false],
            &[true],
            full_cpi_data,
            seeds,
        )?;
    }
    Ok(())
}

/// Emits any Anchor `Event` via BOTH `Program data:` (`sol_log_data`, wire-identical to `emit!`)
/// AND optional truncation-proof self-CPI (`EVENT_IX_TAG_LE`, wire-identical to `emit_cpi!`),
/// using a single shared non-generic invoke stub instead of Anchor's per-call-site
/// `__AnchorEventCpiAccounts` monomorphization (saves ~3.2 KB per call site in SBF `.text`!).
pub fn emit_log_and_opt_cpi<E: anchor_lang::Event>(
    event_authority: Option<(&AccountView, u8)>,
    event: &E,
) -> Result<()> {
    let mut buf = anchor_lang::FixedVec::<u8, 384>::new();
    buf.try_extend_from_slice(anchor_lang::event::EVENT_IX_TAG_LE)
        .map_err(|_| ToroError::MathOverflow)?;
    anchor_lang::Event::try_write_data(event, &mut buf)?;
    emit_raw_opt_cpi(event_authority, buf.as_slice())
}

/// Emits any Anchor `Event` via BOTH `Program data:` (`emit!`) AND truncation-proof self-CPI
/// (`emit_cpi!`), bit-exact with `emit!(ev); emit_cpi!(ev);` at a fraction of SBF code size & CU.
#[inline]
pub fn emit_both<E: anchor_lang::Event>(
    event_authority: &AccountView,
    event_authority_bump: u8,
    event: &E,
) -> Result<()> {
    emit_log_and_opt_cpi(Some((event_authority, event_authority_bump)), event)
}

/// Emits any Anchor `Event` via truncation-proof self-CPI (`EVENT_IX_TAG_LE`) using
/// raw `AccountView`s (usable even inside internal helpers or PR #4 fixed-account ixs
/// when `[event_authority, program]` are supplied!).
pub fn try_emit_self_cpi_event<E: anchor_lang::Event>(
    event_authority: &AccountView,
    event_authority_bump: u8,
    event: &E,
) -> Result<()> {
    let mut buf = anchor_lang::FixedVec::<u8, 384>::new();
    buf.try_extend_from_slice(anchor_lang::event::EVENT_IX_TAG_LE)
        .map_err(|_| ToroError::MathOverflow)?;
    anchor_lang::Event::try_write_data(event, &mut buf)?;
    let bump = [event_authority_bump];
    let seeds: &[&[u8]] = &[EVENT_AUTHORITY_SEED, &bump];
    invoke_slice(
        &crate::ID,
        &[event_authority],
        &[false],
        &[true],
        buf.as_slice(),
        seeds,
    )
}

// =============================================================================
// Zero-Copy Account Verification & Balance Readers
// =============================================================================

#[inline]
pub fn read_token_balance(account: &AccountView) -> Result<u64> {
    let data = account.try_borrow()?;
    if data.len() < 72 {
        return Err(ToroError::InvalidTokenAccount.into());
    }
    Ok(u64::from_le_bytes(data[64..72].try_into().unwrap()))
}

#[inline]
pub fn read_mint_supply_and_decimals(mint: &AccountView) -> Result<(u64, u8)> {
    let data = mint.try_borrow()?;
    let parsed = ParsedMint::parse(&data).map_err(|_| ToroError::InvalidMint)?;
    Ok((parsed.supply, parsed.decimals))
}

/// Verifies a PDA-owned token account strictly: correct token program, matching mint &
/// owner, initialized, NO delegate, NO close_authority (0-custody safety!).
pub fn verify_pda_token_account(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: &Address,
    expected_token_program: &Address,
) -> Result<u64> {
    require!(
        is_supported_token_program(expected_token_program)
            && account.owned_by(expected_token_program),
        ToroError::InvalidTokenProgram
    );
    let data = account.try_borrow()?;
    let parsed = ParsedTokenAccount::parse(&data).map_err(|_| ToroError::InvalidTokenAccount)?;
    require!(
        anchor_lang::address_eq(&parsed.mint, expected_mint)
            && anchor_lang::address_eq(&parsed.owner, expected_owner)
            && !parsed.has_delegate
            && !parsed.has_close_authority,
        ToroError::InvalidTokenAccount
    );
    Ok(parsed.amount)
}

/// Verifies any initialized token account belongs to `expected_mint` & `expected_token_program`.
pub fn verify_token_account_of(
    account: &AccountView,
    expected_mint: &Address,
    expected_token_program: &Address,
) -> Result<ParsedTokenAccount> {
    require!(
        is_supported_token_program(expected_token_program)
            && account.owned_by(expected_token_program),
        ToroError::InvalidTokenProgram
    );
    let data = account.try_borrow()?;
    let parsed = ParsedTokenAccount::parse(&data).map_err(|_| ToroError::InvalidTokenAccount)?;
    require!(
        anchor_lang::address_eq(&parsed.mint, expected_mint),
        ToroError::InvalidTokenAccount
    );
    Ok(parsed)
}

/// Parses and validates an SPL-family StakePool account (owned by one of the 3 pinned
/// programs!) and returns `(ParsedStakePool, stake_pool_program, withdraw_authority_pda)`.
pub fn parse_stake_pool(
    stake_pool: &AccountView,
    expected_program: Option<&Address>,
) -> Result<(ParsedStakePool, Address, Address)> {
    let owner = *stake_pool.owner();
    require!(
        is_pinned_stake_pool_program(&owner),
        ToroError::InvalidStakePoolProgram
    );
    if let Some(exp) = expected_program {
        require!(
            anchor_lang::address_eq(&owner, exp),
            ToroError::InvalidStakePoolProgram
        );
    }
    let data = stake_pool.try_borrow()?;
    let parsed = ParsedStakePool::parse(&data).map_err(|_| ToroError::InvalidStakePool)?;
    drop(data);
    let (withdraw_auth, _) = derive_stake_pool_withdraw_authority(stake_pool.address(), &owner);
    Ok((parsed, owner, withdraw_auth))
}

// =============================================================================
// System Program Raw CPIs
// =============================================================================

pub fn system_transfer(
    from: &AccountView,
    to: &AccountView,
    lamports: u64,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let mut data = [0u8; 12];
    data[0..4].copy_from_slice(&2u32.to_le_bytes()); // SystemInstruction::Transfer
    data[4..12].copy_from_slice(&lamports.to_le_bytes());
    invoke_fixed(
        &SYSTEM_PROGRAM_ID,
        [from, to],
        [true, true],
        [true, false],
        &data,
        pda_seeds,
    )
}

pub fn system_create_account(
    payer: &AccountView,
    new_account: &AccountView,
    lamports: u64,
    space: u64,
    owner: &Address,
    new_account_seeds: &[&[u8]],
) -> Result<()> {
    let mut data = [0u8; 52];
    data[0..4].copy_from_slice(&0u32.to_le_bytes()); // SystemInstruction::CreateAccount
    data[4..12].copy_from_slice(&lamports.to_le_bytes());
    data[12..20].copy_from_slice(&space.to_le_bytes());
    data[20..52].copy_from_slice(owner.as_ref());
    invoke_fixed(
        &SYSTEM_PROGRAM_ID,
        [payer, new_account],
        [true, true],
        [true, true],
        &data,
        new_account_seeds,
    )
}

// =============================================================================
// SPL Token & Token-2022 Raw CPIs
// =============================================================================

#[allow(clippy::too_many_arguments)]
pub fn token_transfer_checked(
    token_program: &Address,
    source: &AccountView,
    mint: &AccountView,
    destination: &AccountView,
    authority: &AccountView,
    amount: u64,
    decimals: u8,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_supported_token_program(token_program),
        ToroError::InvalidTokenProgram
    );
    let mut data = [0u8; 10];
    data[0] = 12; // TransferChecked
    data[1..9].copy_from_slice(&amount.to_le_bytes());
    data[9] = decimals;
    invoke_fixed(
        token_program,
        [source, mint, destination, authority],
        [true, false, true, false],
        [false, false, false, true],
        &data,
        pda_seeds,
    )
}

pub fn token_burn(
    token_program: &Address,
    account: &AccountView,
    mint: &AccountView,
    authority: &AccountView,
    amount: u64,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_supported_token_program(token_program),
        ToroError::InvalidTokenProgram
    );
    let mut data = [0u8; 9];
    data[0] = 8; // Burn
    data[1..9].copy_from_slice(&amount.to_le_bytes());
    invoke_fixed(
        token_program,
        [account, mint, authority],
        [true, true, false],
        [false, false, true],
        &data,
        pda_seeds,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn token_burn_checked(
    token_program: &Address,
    account: &AccountView,
    mint: &AccountView,
    authority: &AccountView,
    amount: u64,
    decimals: u8,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_supported_token_program(token_program),
        ToroError::InvalidTokenProgram
    );
    let mut data = [0u8; 10];
    data[0] = 15; // BurnChecked
    data[1..9].copy_from_slice(&amount.to_le_bytes());
    data[9] = decimals;
    invoke_fixed(
        token_program,
        [account, mint, authority],
        [true, true, false],
        [false, false, true],
        &data,
        pda_seeds,
    )
}

pub fn token_mint_to(
    token_program: &Address,
    mint: &AccountView,
    destination: &AccountView,
    authority: &AccountView,
    amount: u64,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_supported_token_program(token_program),
        ToroError::InvalidTokenProgram
    );
    let mut data = [0u8; 9];
    data[0] = 7; // MintTo
    data[1..9].copy_from_slice(&amount.to_le_bytes());
    invoke_fixed(
        token_program,
        [mint, destination, authority],
        [true, true, false],
        [false, false, true],
        &data,
        pda_seeds,
    )
}

pub fn token_sync_native(token_program: &Address, account: &AccountView) -> Result<()> {
    require!(
        is_supported_token_program(token_program),
        ToroError::InvalidTokenProgram
    );
    invoke_fixed(token_program, [account], [true], [false], &[17], &[])
}

pub fn token_initialize_account3(
    token_program: &Address,
    account: &AccountView,
    mint: &AccountView,
    owner: &Address,
) -> Result<()> {
    require!(
        is_supported_token_program(token_program),
        ToroError::InvalidTokenProgram
    );
    let mut data = [0u8; 33];
    data[0] = 18; // InitializeAccount3
    data[1..33].copy_from_slice(owner.as_ref());
    invoke_fixed(
        token_program,
        [account, mint],
        [true, false],
        [false, false],
        &data,
        &[],
    )
}

pub fn token_close_account(
    token_program: &Address,
    account: &AccountView,
    destination: &AccountView,
    authority: &AccountView,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_supported_token_program(token_program),
        ToroError::InvalidTokenProgram
    );
    invoke_fixed(
        token_program,
        [account, destination, authority],
        [true, true, false],
        [false, false, true],
        &[9], // CloseAccount
        pda_seeds,
    )
}

pub fn token_initialize_mint2(
    token_program: &Address,
    mint: &AccountView,
    decimals: u8,
    mint_authority: &Address,
    freeze_authority: Option<&Address>,
) -> Result<()> {
    require!(
        is_supported_token_program(token_program),
        ToroError::InvalidTokenProgram
    );
    let mut data = [0u8; 67];
    data[0] = 20; // InitializeMint2
    data[1] = decimals;
    data[2..34].copy_from_slice(mint_authority.as_ref());
    let len = if let Some(freeze) = freeze_authority {
        data[34] = 1;
        data[35..67].copy_from_slice(freeze.as_ref());
        67
    } else {
        data[34] = 0;
        35
    };
    invoke_fixed(token_program, [mint], [true], [false], &data[..len], &[])
}

/// Token-2022 TransferFeeExtension (26) sub-ix 0 = `InitializeTransferFeeConfig`.
pub fn initialize_transfer_fee_config(
    mint: &AccountView,
    config_authority: Option<&Address>,
    withdraw_withheld_authority: Option<&Address>,
    transfer_fee_basis_points: u16,
    maximum_fee: u64,
) -> Result<()> {
    let mut data = [0u8; 2 + 33 + 33 + 2 + 8];
    let mut off = 0usize;
    data[off] = 26;
    off += 1;
    data[off] = 0;
    off += 1;
    match config_authority {
        Some(k) => {
            data[off] = 1;
            off += 1;
            data[off..off + 32].copy_from_slice(k.as_ref());
            off += 32;
        }
        None => {
            data[off] = 0;
            off += 1;
        }
    }
    match withdraw_withheld_authority {
        Some(k) => {
            data[off] = 1;
            off += 1;
            data[off..off + 32].copy_from_slice(k.as_ref());
            off += 32;
        }
        None => {
            data[off] = 0;
            off += 1;
        }
    }
    data[off..off + 2].copy_from_slice(&transfer_fee_basis_points.to_le_bytes());
    off += 2;
    data[off..off + 8].copy_from_slice(&maximum_fee.to_le_bytes());
    off += 8;

    invoke_fixed(
        &TOKEN_2022_PROGRAM_ID,
        [mint],
        [true],
        [false],
        &data[..off],
        &[],
    )
}

/// Token-2022 TransferFeeExtension (26) sub-ix 4 = `HarvestWithheldTokensToMint` (permissionless!).
pub fn harvest_withheld_tokens_to_mint(
    mint: &AccountView,
    sources: &[AccountView],
) -> Result<()> {
    if sources.is_empty() {
        return Ok(());
    }
    let mut accounts: Vec<&AccountView> = Vec::with_capacity(1 + sources.len());
    let mut writable: Vec<bool> = Vec::with_capacity(1 + sources.len());
    accounts.push(mint);
    writable.push(true);
    for src in sources {
        accounts.push(src);
        writable.push(true);
    }
    invoke_dynamic(
        &TOKEN_2022_PROGRAM_ID,
        &accounts,
        &writable,
        &[],
        &[26, 4],
        &[],
    )
}

/// Token-2022 TransferFeeExtension (26) sub-ix 2 = `WithdrawWithheldTokensFromMint`.
pub fn withdraw_withheld_tokens_from_mint(
    mint: &AccountView,
    destination: &AccountView,
    authority: &AccountView,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    invoke_fixed(
        &TOKEN_2022_PROGRAM_ID,
        [mint, destination, authority],
        [true, true, false],
        [false, false, true],
        &[26, 2],
        pda_seeds,
    )
}

/// Token-2022 TransferFeeExtension (26) sub-ix 3 = `WithdrawWithheldTokensFromAccounts`.
pub fn withdraw_withheld_tokens_from_accounts(
    mint: &AccountView,
    destination: &AccountView,
    authority: &AccountView,
    sources: &[AccountView],
    pda_seeds: &[&[u8]],
) -> Result<()> {
    if sources.is_empty() || sources.len() > 255 {
        return Ok(());
    }
    let mut accounts: Vec<&AccountView> = Vec::with_capacity(3 + sources.len());
    let mut writable: Vec<bool> = Vec::with_capacity(3 + sources.len());
    accounts.push(mint);
    writable.push(false);
    accounts.push(destination);
    writable.push(true);
    accounts.push(authority);
    writable.push(false);
    for src in sources {
        accounts.push(src);
        writable.push(true);
    }
    let data = [26u8, 3, sources.len() as u8];
    invoke_dynamic(
        &TOKEN_2022_PROGRAM_ID,
        &accounts,
        &writable,
        &[2],
        &data,
        pda_seeds,
    )
}

/// Token-2022 TransferFeeExtension (26) sub-ix 5 = `SetTransferFee`.
pub fn set_transfer_fee(
    mint: &AccountView,
    authority: &AccountView,
    fee_bps: u16,
    max_fee: u64,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let mut data = [0u8; 12];
    data[0] = 26;
    data[1] = 5;
    data[2..4].copy_from_slice(&fee_bps.to_le_bytes());
    data[4..12].copy_from_slice(&max_fee.to_le_bytes());
    invoke_fixed(
        &TOKEN_2022_PROGRAM_ID,
        [mint, authority],
        [true, false],
        [false, true],
        &data,
        pda_seeds,
    )
}

// =============================================================================
// SPL / Sanctum StakePool Raw CPIs (Strict Pinned Program Enforcement!)
// =============================================================================

/// `StakePoolInstruction::DepositSol` (tag 14).
#[allow(clippy::too_many_arguments)]
pub fn deposit_sol(
    stake_pool_program: &Address,
    stake_pool: &AccountView,
    withdraw_authority: &AccountView,
    reserve_stake: &AccountView,
    funding_account: &AccountView,
    dest_pool_ata: &AccountView,
    manager_fee_ata: &AccountView,
    referrer_ata: &AccountView,
    pool_mint: &AccountView,
    system_program: &AccountView,
    token_program: &AccountView,
    lamports: u64,
    funder_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_pinned_stake_pool_program(stake_pool_program),
        ToroError::InvalidStakePoolProgram
    );
    let data = encode_deposit_sol(lamports);
    invoke_fixed(
        stake_pool_program,
        [
            stake_pool,
            withdraw_authority,
            reserve_stake,
            funding_account,
            dest_pool_ata,
            manager_fee_ata,
            referrer_ata,
            pool_mint,
            system_program,
            token_program,
        ],
        [true, false, true, true, true, true, true, true, false, false],
        [
            false, false, false, true, false, false, false, false, false, false,
        ],
        &data,
        funder_seeds,
    )
}

/// `StakePoolInstruction::DepositSolWithSlippage` (tag 25).
#[allow(clippy::too_many_arguments)]
pub fn deposit_sol_with_slippage(
    stake_pool_program: &Address,
    stake_pool: &AccountView,
    withdraw_authority: &AccountView,
    reserve_stake: &AccountView,
    funding_account: &AccountView,
    dest_pool_ata: &AccountView,
    manager_fee_ata: &AccountView,
    referrer_ata: &AccountView,
    pool_mint: &AccountView,
    system_program: &AccountView,
    token_program: &AccountView,
    lamports: u64,
    min_pool_tokens_out: u64,
    funder_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_pinned_stake_pool_program(stake_pool_program),
        ToroError::InvalidStakePoolProgram
    );
    let data = encode_deposit_sol_with_slippage(lamports, min_pool_tokens_out);
    invoke_fixed(
        stake_pool_program,
        [
            stake_pool,
            withdraw_authority,
            reserve_stake,
            funding_account,
            dest_pool_ata,
            manager_fee_ata,
            referrer_ata,
            pool_mint,
            system_program,
            token_program,
        ],
        [true, false, true, true, true, true, true, true, false, false],
        [
            false, false, false, true, false, false, false, false, false, false,
        ],
        &data,
        funder_seeds,
    )
}

/// `StakePoolInstruction::WithdrawSol` (tag 16).
#[allow(clippy::too_many_arguments)]
pub fn withdraw_sol(
    stake_pool_program: &Address,
    stake_pool: &AccountView,
    withdraw_authority: &AccountView,
    user_transfer_authority: &AccountView,
    burn_from_ata: &AccountView,
    reserve_stake: &AccountView,
    dest_lamports: &AccountView,
    manager_fee_ata: &AccountView,
    pool_mint: &AccountView,
    clock: &AccountView,
    stake_history: &AccountView,
    stake_program: &AccountView,
    token_program: &AccountView,
    pool_tokens: u64,
    burner_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_pinned_stake_pool_program(stake_pool_program),
        ToroError::InvalidStakePoolProgram
    );
    let data = encode_withdraw_sol(pool_tokens);
    invoke_fixed(
        stake_pool_program,
        [
            stake_pool,
            withdraw_authority,
            user_transfer_authority,
            burn_from_ata,
            reserve_stake,
            dest_lamports,
            manager_fee_ata,
            pool_mint,
            clock,
            stake_history,
            stake_program,
            token_program,
        ],
        [
            true, false, false, true, true, true, true, true, false, false, false, false,
        ],
        [
            false, false, true, false, false, false, false, false, false, false, false, false,
        ],
        &data,
        burner_seeds,
    )
}

/// `StakePoolInstruction::WithdrawSolWithSlippage` (tag 26).
#[allow(clippy::too_many_arguments)]
pub fn withdraw_sol_with_slippage(
    stake_pool_program: &Address,
    stake_pool: &AccountView,
    withdraw_authority: &AccountView,
    user_transfer_authority: &AccountView,
    burn_from_ata: &AccountView,
    reserve_stake: &AccountView,
    dest_lamports: &AccountView,
    manager_fee_ata: &AccountView,
    pool_mint: &AccountView,
    clock: &AccountView,
    stake_history: &AccountView,
    stake_program: &AccountView,
    token_program: &AccountView,
    pool_tokens: u64,
    min_lamports_out: u64,
    burner_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_pinned_stake_pool_program(stake_pool_program),
        ToroError::InvalidStakePoolProgram
    );
    let data = encode_withdraw_sol_with_slippage(pool_tokens, min_lamports_out);
    invoke_fixed(
        stake_pool_program,
        [
            stake_pool,
            withdraw_authority,
            user_transfer_authority,
            burn_from_ata,
            reserve_stake,
            dest_lamports,
            manager_fee_ata,
            pool_mint,
            clock,
            stake_history,
            stake_program,
            token_program,
        ],
        [
            true, false, false, true, true, true, true, true, false, false, false, false,
        ],
        [
            false, false, true, false, false, false, false, false, false, false, false, false,
        ],
        &data,
        burner_seeds,
    )
}

/// `StakePoolInstruction::UpdateStakePoolBalance` (tag 7 — permissionless!).
#[allow(clippy::too_many_arguments)]
pub fn update_stake_pool_balance(
    stake_pool_program: &Address,
    stake_pool: &AccountView,
    withdraw_authority: &AccountView,
    validator_list: &AccountView,
    reserve_stake: &AccountView,
    manager_fee_ata: &AccountView,
    pool_mint: &AccountView,
    token_program: &AccountView,
) -> Result<()> {
    require!(
        is_pinned_stake_pool_program(stake_pool_program),
        ToroError::InvalidStakePoolProgram
    );
    invoke_fixed(
        stake_pool_program,
        [
            stake_pool,
            withdraw_authority,
            validator_list,
            reserve_stake,
            manager_fee_ata,
            pool_mint,
            token_program,
        ],
        [true, false, true, false, true, true, false],
        [false, false, false, false, false, false, false],
        &[IX_UPDATE_STAKE_POOL_BALANCE],
        &[],
    )
}

/// `StakePoolInstruction::SetFee` (tag 12).
pub fn set_stake_pool_fee(
    stake_pool_program: &Address,
    stake_pool: &AccountView,
    manager: &AccountView,
    encoded_data: &[u8],
    manager_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_pinned_stake_pool_program(stake_pool_program),
        ToroError::InvalidStakePoolProgram
    );
    invoke_fixed(
        stake_pool_program,
        [stake_pool, manager],
        [true, false],
        [false, true],
        encoded_data,
        manager_seeds,
    )
}

/// `StakePoolInstruction::SetManager` (tag 11).
pub fn set_stake_pool_manager(
    stake_pool_program: &Address,
    stake_pool: &AccountView,
    manager: &AccountView,
    new_manager: &AccountView,
    new_manager_fee_ata: &AccountView,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    require!(
        is_pinned_stake_pool_program(stake_pool_program),
        ToroError::InvalidStakePoolProgram
    );
    invoke_fixed(
        stake_pool_program,
        [stake_pool, manager, new_manager, new_manager_fee_ata],
        [true, false, false, false],
        [false, true, true, false],
        &[IX_SET_MANAGER],
        pda_seeds,
    )
}

// =============================================================================
// Orca Whirlpool V2 (Token-2022 Compatible) Decoders & Raw CPIs
// =============================================================================

pub fn orca_parse_whirlpool(account: &AccountView) -> Result<ParsedWhirlpool> {
    require!(
        account.owned_by(&ORCA_WHIRLPOOL_PROGRAM_ID),
        ToroError::InvalidPool
    );
    let data = account.try_borrow()?;
    ParsedWhirlpool::parse(&data).map_err(|_| ToroError::InvalidPool.into())
}

pub fn orca_parse_position(account: &AccountView) -> Result<ParsedPosition> {
    require!(
        account.owned_by(&ORCA_WHIRLPOOL_PROGRAM_ID),
        ToroError::InvalidPosition
    );
    let data = account.try_borrow()?;
    ParsedPosition::parse(&data).map_err(|_| ToroError::InvalidPosition.into())
}

/// `[config, mint_a, mint_b, badge_a, badge_b, funder(s,w), whirlpool(w),
///   vault_a(s,w), vault_b(s,w), fee_tier, tp_a, tp_b, system, rent]`
pub fn orca_initialize_pool_v2(
    accounts: [&AccountView; 14],
    tick_spacing: u16,
    initial_sqrt_price: u128,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let mut data = [0u8; 8 + 2 + 16];
    data[0..8].copy_from_slice(&IX_INITIALIZE_POOL_V2);
    data[8..10].copy_from_slice(&tick_spacing.to_le_bytes());
    data[10..26].copy_from_slice(&initial_sqrt_price.to_le_bytes());
    invoke_fixed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        accounts,
        [
            false, false, false, false, false, true, true, true, true, false, false, false, false,
            false,
        ],
        [
            false, false, false, false, false, true, false, true, true, false, false, false, false,
            false,
        ],
        &data,
        pda_seeds,
    )
}

/// `[funder(s,w), owner, position(w), pos_mint(s,w), pos_ata(w), whirlpool, tp_22, system, ata_prog, meta_update_auth]`
pub fn orca_open_position_with_token_extensions(
    accounts: [&AccountView; 10],
    tick_lower_index: i32,
    tick_upper_index: i32,
    with_token_metadata: bool,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let mut data = [0u8; 8 + 4 + 4 + 1];
    data[0..8].copy_from_slice(&IX_OPEN_POSITION_WITH_TOKEN_EXTENSIONS);
    data[8..12].copy_from_slice(&tick_lower_index.to_le_bytes());
    data[12..16].copy_from_slice(&tick_upper_index.to_le_bytes());
    data[16] = with_token_metadata as u8;
    invoke_fixed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        accounts,
        [
            true, false, true, true, true, false, false, false, false, false,
        ],
        [
            true, false, false, true, false, false, false, false, false, false,
        ],
        &data,
        pda_seeds,
    )
}

/// `[position_authority(s), receiver(w), position(w), pos_mint(w), pos_ata(w), tp_22]`
pub fn orca_close_position_with_token_extensions(
    accounts: [&AccountView; 6],
    pda_seeds: &[&[u8]],
) -> Result<()> {
    invoke_fixed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        accounts,
        [false, true, true, true, true, false],
        [true, false, false, false, false, false],
        &IX_CLOSE_POSITION_WITH_TOKEN_EXTENSIONS,
        pda_seeds,
    )
}

/// `[whirlpool(w), tp_a, tp_b, memo, authority(s), position(w), pos_ata, mint_a, mint_b,
///   owner_a(w), owner_b(w), vault_a(w), vault_b(w), tick_arr_lower(w), tick_arr_upper(w)]`
pub fn orca_increase_liquidity_v2(
    accounts: [&AccountView; 15],
    liquidity_amount: u128,
    token_max_a: u64,
    token_max_b: u64,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let mut data = [0u8; 8 + 16 + 8 + 8 + 1];
    data[0..8].copy_from_slice(&IX_INCREASE_LIQUIDITY_V2);
    data[8..24].copy_from_slice(&liquidity_amount.to_le_bytes());
    data[24..32].copy_from_slice(&token_max_a.to_le_bytes());
    data[32..40].copy_from_slice(&token_max_b.to_le_bytes());
    data[40] = 0; // remaining_accounts_info = None
    invoke_fixed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        accounts,
        [
            true, false, false, false, false, true, false, false, false, true, true, true, true,
            true, true,
        ],
        [
            false, false, false, false, true, false, false, false, false, false, false, false,
            false, false, false,
        ],
        &data,
        pda_seeds,
    )
}

/// `[whirlpool(w), tp_a, tp_b, memo, authority(s), position(w), pos_ata, mint_a, mint_b,
///   owner_a(w), owner_b(w), vault_a(w), vault_b(w), tick_arr_lower(w), tick_arr_upper(w)]`
pub fn orca_decrease_liquidity_v2(
    accounts: [&AccountView; 15],
    liquidity_amount: u128,
    token_min_a: u64,
    token_min_b: u64,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let mut data = [0u8; 8 + 16 + 8 + 8 + 1];
    data[0..8].copy_from_slice(&IX_DECREASE_LIQUIDITY_V2);
    data[8..24].copy_from_slice(&liquidity_amount.to_le_bytes());
    data[24..32].copy_from_slice(&token_min_a.to_le_bytes());
    data[32..40].copy_from_slice(&token_min_b.to_le_bytes());
    data[40] = 0;
    invoke_fixed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        accounts,
        [
            true, false, false, false, false, true, false, false, false, true, true, true, true,
            true, true,
        ],
        [
            false, false, false, false, true, false, false, false, false, false, false, false,
            false, false, false,
        ],
        &data,
        pda_seeds,
    )
}

/// `[whirlpool(w), tp_a, tp_b, memo, authority(s), funder(s,w), position(w), pos_ata, mint_a, mint_b,
///   owner_a(w), owner_b(w), vault_a(w), vault_b(w), old_lo(w), old_hi(w), new_lo(w), new_hi(w), system]`
#[allow(clippy::too_many_arguments)]
pub fn orca_reposition_liquidity_v2(
    accounts: [&AccountView; 19],
    new_tick_lower_index: i32,
    new_tick_upper_index: i32,
    new_liquidity_amount: u128,
    existing_min_a: u64,
    existing_min_b: u64,
    new_max_a: u64,
    new_max_b: u64,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let mut data = [0u8; 8 + 4 + 4 + 1 + 16 + 8 + 8 + 8 + 8 + 1];
    data[0..8].copy_from_slice(&IX_REPOSITION_LIQUIDITY_V2);
    data[8..12].copy_from_slice(&new_tick_lower_index.to_le_bytes());
    data[12..16].copy_from_slice(&new_tick_upper_index.to_le_bytes());
    data[16] = 0; // RepositionLiquidityMethod::ByLiquidity
    data[17..33].copy_from_slice(&new_liquidity_amount.to_le_bytes());
    data[33..41].copy_from_slice(&existing_min_a.to_le_bytes());
    data[41..49].copy_from_slice(&existing_min_b.to_le_bytes());
    data[49..57].copy_from_slice(&new_max_a.to_le_bytes());
    data[57..65].copy_from_slice(&new_max_b.to_le_bytes());
    data[65] = 0;
    invoke_fixed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        accounts,
        [
            true, false, false, false, false, true, true, false, false, false, true, true, true,
            true, true, true, true, true, false,
        ],
        [
            false, false, false, false, true, true, false, false, false, false, false, false,
            false, false, false, false, false, false, false,
        ],
        &data,
        pda_seeds,
    )
}

/// `[whirlpool(w), position(w), tick_arr_lower, tick_arr_upper]`
pub fn orca_update_fees_and_rewards(accounts: [&AccountView; 4]) -> Result<()> {
    invoke_fixed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        accounts,
        [true, true, false, false],
        [false, false, false, false],
        &IX_UPDATE_FEES_AND_REWARDS,
        &[],
    )
}

/// `[whirlpool, authority(s), position(w), pos_ata, mint_a, mint_b, owner_a(w), vault_a(w),
///   owner_b(w), vault_b(w), tp_a, tp_b, memo]`
pub fn orca_collect_fees_v2(accounts: [&AccountView; 13], pda_seeds: &[&[u8]]) -> Result<()> {
    let mut data = [0u8; 9];
    data[0..8].copy_from_slice(&IX_COLLECT_FEES_V2);
    data[8] = 0;
    invoke_fixed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        accounts,
        [
            false, false, true, false, false, false, true, true, true, true, false, false, false,
        ],
        [
            false, true, false, false, false, false, false, false, false, false, false, false,
            false,
        ],
        &data,
        pda_seeds,
    )
}

/// `[config, whirlpool(w), fee_authority(s)]`
pub fn orca_set_fee_rate(
    accounts: [&AccountView; 3],
    fee_rate: u16,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let mut data = [0u8; 10];
    data[0..8].copy_from_slice(&IX_SET_FEE_RATE);
    data[8..10].copy_from_slice(&fee_rate.to_le_bytes());
    invoke_fixed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        accounts,
        [false, true, false],
        [false, false, true],
        &data,
        pda_seeds,
    )
}

/// `[tp_a, tp_b, memo, token_authority(s), whirlpool(w), mint_a, mint_b,
///   owner_a(w), vault_a(w), owner_b(w), vault_b(w), tick0(w), tick1(w), tick2(w), oracle(w)]`
#[allow(clippy::too_many_arguments)]
pub fn orca_swap_v2(
    accounts: [&AccountView; 15],
    amount: u64,
    other_amount_threshold: u64,
    sqrt_price_limit: u128,
    amount_specified_is_input: bool,
    a_to_b: bool,
    pda_seeds: &[&[u8]],
) -> Result<()> {
    let mut data = [0u8; 8 + 8 + 8 + 16 + 1 + 1 + 1];
    data[0..8].copy_from_slice(&IX_SWAP_V2);
    data[8..16].copy_from_slice(&amount.to_le_bytes());
    data[16..24].copy_from_slice(&other_amount_threshold.to_le_bytes());
    data[24..40].copy_from_slice(&sqrt_price_limit.to_le_bytes());
    data[40] = amount_specified_is_input as u8;
    data[41] = a_to_b as u8;
    data[42] = 0; // remaining_accounts_info = None
    invoke_fixed(
        &ORCA_WHIRLPOOL_PROGRAM_ID,
        accounts,
        [
            false, false, false, false, true, false, false, true, true, true, true, true, true,
            true, true,
        ],
        [
            false, false, false, true, false, false, false, false, false, false, false, false,
            false, false, false,
        ],
        &data,
        pda_seeds,
    )
}
