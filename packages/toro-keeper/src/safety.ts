import { PublicKey } from '@solana/web3.js'
import {
  MAX_WRAP_CHAIN_DEPTH,
  PYUSD_MINT,
  SANCTUM_MULTI_STAKE_POOL_PROGRAM,
  SPL_STAKE_POOL_PROGRAM,
  TOROSOL_MINT,
  TOROSOL_STAKE_POOL_PROGRAM,
  USDC_MINT,
  USDG_MINT,
  USDS_MINT,
  USDT_MINT,
  WSOL_MINT,
  deriveLaunchedLstPda,
  deriveWrapVaultPda,
} from './constants.js'
import type { DecodedLaunchedLst, DecodedWrapVault, DiscoveredProtocolState } from './discovery.js'

// =============================================================================
// Explicit Underlying Whitelist (Zero Heuristics, Verified Mainnet Mint Keys)
// =============================================================================

export type WhitelistAssetCategory =
  | 'sol'
  | 'torosol'
  | 'usd_stable'
  | 'sol_lst'
  | 'major_btc_eth'

export interface ExplicitWhitelistEntry {
  mint: string
  symbol: string
  category: WhitelistAssetCategory
  decimals: number
}

export const EXPLICIT_UNDERLYING_WHITELIST: readonly ExplicitWhitelistEntry[] = [
  // Native SOL & toroSOL
  { mint: WSOL_MINT.toBase58(), symbol: 'WSOL', category: 'sol', decimals: 9 },
  { mint: TOROSOL_MINT.toBase58(), symbol: 'toroSOL', category: 'torosol', decimals: 9 },
  // Regulated USD Stables (6 decimals)
  { mint: USDC_MINT.toBase58(), symbol: 'USDC', category: 'usd_stable', decimals: 6 },
  { mint: USDT_MINT.toBase58(), symbol: 'USDT', category: 'usd_stable', decimals: 6 },
  { mint: PYUSD_MINT.toBase58(), symbol: 'PYUSD', category: 'usd_stable', decimals: 6 },
  { mint: USDG_MINT.toBase58(), symbol: 'USDG', category: 'usd_stable', decimals: 6 },
  { mint: USDS_MINT.toBase58(), symbol: 'USDS', category: 'usd_stable', decimals: 6 },
  // Canonical Bluechip SOL LSTs (9 decimals)
  { mint: 'J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn', symbol: 'JitoSOL', category: 'sol_lst', decimals: 9 },
  { mint: 'mSoLzYCxHdYgdzU16g5QSh3i5K3z3KZK7ytfqcJm7So', symbol: 'mSOL', category: 'sol_lst', decimals: 9 },
  { mint: 'bSo13r4TkiE4KumL71LsHTPpL2euBYLFx6h9HP3piy1', symbol: 'bSOL', category: 'sol_lst', decimals: 9 },
  { mint: 'jupSoLaHXQiZZTSfEWMTRRgpnyFm8f6sZdosWBjx93v', symbol: 'jupSOL', category: 'sol_lst', decimals: 9 },
  { mint: 'Dso1bDeDjCQxTrWHqUUi63oBvV7Mdm6WaobLbQ7gnPQ', symbol: 'dSOL', category: 'sol_lst', decimals: 9 },
  { mint: '5oVNBeEEQvYi1cX3ir8Dx5n1P7pdxydbGF2X4TxVusJm', symbol: 'INF', category: 'sol_lst', decimals: 9 },
  { mint: 'he1iusmfkpAdwvxLNGV8Y1iSbj4rUy6yMhEA3fotn9A', symbol: 'hSOL', category: 'sol_lst', decimals: 9 },
  { mint: 'BonK1YhkXEGLZzwtcvRTip3gAL9nCeQD7ppZBLXhtTs', symbol: 'bonkSOL', category: 'sol_lst', decimals: 9 },
  { mint: 'vSoLxydx6akxyMD9XEcPvGYNGq6Nn66oqVb3UkGkei7', symbol: 'vSOL', category: 'sol_lst', decimals: 9 },
  { mint: 'Bybit2vBJGhPF52GBdNaQfUJ6ZpThSgHBobjWZpLPb4B', symbol: 'bbSOL', category: 'sol_lst', decimals: 9 },
  // Wrapped BTC & ETH Majors (8 decimals)
  { mint: 'cbbtcf3aa214zXHbiAZQwf4122FBYbraNdFqgw4iMij', symbol: 'cbBTC', category: 'major_btc_eth', decimals: 8 },
  { mint: '3NZ9JMVBmGAqocybic2c7LQCJScmgsAZ6vQqTDzcqmJh', symbol: 'WBTC', category: 'major_btc_eth', decimals: 8 },
  { mint: '7vfCXTUXx5WJV5JADk17DUJ4ksgau7utNKj4b963voxs', symbol: 'WETH', category: 'major_btc_eth', decimals: 8 },
] as const

const WHITELIST_MAP = new Map<string, ExplicitWhitelistEntry>(
  EXPLICIT_UNDERLYING_WHITELIST.map((entry) => [entry.mint, entry]),
)

export interface MintSafetySnapshot {
  mint: PublicKey
  mintAuthority: PublicKey | null
  freezeAuthority: PublicKey | null
  hasPermanentDelegate: boolean
  hasNonTransferable: boolean
  hasFrozenDefaultState: boolean
  hasScaledUiAmount?: boolean
  hasInterestBearing?: boolean
  hasPausable?: boolean
  activeFeeBps: number
  /** Active epoch-resolved Token-2022 TransferFeeConfig maximumFee (defaults to u64::MAX when omitted). */
  activeMaxFee?: bigint
  transferHookProgramId: PublicKey | null
}

function hasUnsupportedAmountExtension(mint: MintSafetySnapshot): boolean {
  return Boolean(mint.hasScaledUiAmount || mint.hasInterestBearing || mint.hasPausable)
}


export type UnderlyingSafetyCategory = WhitelistAssetCategory | 'canonical_launched_lst' | 'unknown'

export interface UnderlyingSafetyReport {
  mint: string
  rootUnderlying: string
  wrapDepth: number
  whitelisted: boolean
  category: UnderlyingSafetyCategory
  symbol: string | null
  /** Whether permissionless zero-capital simulation-gated cranking is permitted */
  safeForZeroCapitalCrank: boolean
  reason: string
}

export interface ProtocolSafetySummary {
  whitelistedVaults: number
  nonWhitelistedVaults: number
  whitelistedLsts: number
  nonWhitelistedLsts: number
}

export function isCanonicalStakePoolProgram(programId: PublicKey): boolean {
  return (
    programId.equals(SPL_STAKE_POOL_PROGRAM) ||
    programId.equals(TOROSOL_STAKE_POOL_PROGRAM) ||
    programId.equals(SANCTUM_MULTI_STAKE_POOL_PROGRAM)
  )
}

function checkLaunchedLstBacking(
  lst: DecodedLaunchedLst,
  state: Pick<DiscoveredProtocolState, 'programId' | 'stakePoolOwners' | 'stakePoolStates' | 'mintSafety'>,
): { ok: boolean; reason: string } {
  const [expectedPda] = deriveLaunchedLstPda(lst.mint, state.programId)
  if (!lst.address.equals(expectedPda)) {
    return { ok: false, reason: 'NON_CANONICAL_LAUNCHED_LST_PDA' }
  }
  if (!isCanonicalStakePoolProgram(lst.stakePoolProgram)) {
    return { ok: false, reason: 'NON_CANONICAL_STAKE_POOL_PROGRAM' }
  }
  if (state.stakePoolOwners !== undefined) {
    const onChainPoolOwner = state.stakePoolOwners.get(lst.stakePool.toBase58())
    if (!onChainPoolOwner) {
      return { ok: false, reason: 'STAKE_POOL_UNVERIFIED' }
    }
    if (!onChainPoolOwner.equals(lst.stakePoolProgram)) {
      return { ok: false, reason: 'STAKE_POOL_OWNER_MISMATCH' }
    }
  }
  if (state.stakePoolStates !== undefined) {
    const poolState = state.stakePoolStates.get(lst.stakePool.toBase58())
    if (!poolState) {
      return { ok: false, reason: 'STAKE_POOL_STATE_UNVERIFIED' }
    }
    if (!poolState.owner.equals(lst.stakePoolProgram)) {
      return { ok: false, reason: 'STAKE_POOL_OWNER_MISMATCH' }
    }
    if (poolState.poolTokenSupply <= 0n || poolState.totalLamports < poolState.poolTokenSupply) {
      return { ok: false, reason: 'STAKE_POOL_NAV_BELOW_PAR' }
    }
  }
  if (state.mintSafety !== undefined) {
    const snap = state.mintSafety.get(lst.mint.toBase58())
    if (!snap) {
      return { ok: false, reason: 'MINT_SAFETY_UNVERIFIED' }
    }
    if (snap.freezeAuthority !== null) {
      return { ok: false, reason: 'FREEZE_AUTHORITY_PRESENT' }
    }
    if (!snap.mintAuthority || !snap.mintAuthority.equals(lst.withdrawAuthority)) {
      return { ok: false, reason: 'MINT_AUTHORITY_NOT_STAKE_POOL' }
    }
    if (snap.hasPermanentDelegate) {
      return { ok: false, reason: 'PERMANENT_DELEGATE_PRESENT' }
    }
    if (snap.hasNonTransferable) {
      return { ok: false, reason: 'NON_TRANSFERABLE_PRESENT' }
    }
    if (hasUnsupportedAmountExtension(snap)) {
      return { ok: false, reason: 'UNSUPPORTED_AMOUNT_OR_PAUSE_EXTENSION' }
    }
    if (snap.hasFrozenDefaultState) {
      return { ok: false, reason: 'DEFAULT_ACCOUNT_FROZEN' }
    }
    if (snap.transferHookProgramId && !lst.transferHookEnabled) {
      return { ok: false, reason: 'UNEXPECTED_TRANSFER_HOOK' }
    }
  }
  return { ok: true, reason: 'CANONICAL_SOL_STAKE_POOL_LST' }
}

/**
 * Fail-closed Explicit Whitelist safety check for any mint, LaunchedLst, or recursive WrapVault.
 * Traces WrapVault chains recursively down to root_underlying (maxDepth <= 8, cycle-checked, canonical PDAs).
 */
export function checkUnderlyingSafety(
  mint: PublicKey,
  state: Pick<
    DiscoveredProtocolState,
    'programId' | 'wrapVaults' | 'launchedLsts' | 'stakePoolOwners' | 'stakePoolStates' | 'mintSafety'
  >,
  options?: { extraWhitelist?: ReadonlySet<string> },
): UnderlyingSafetyReport {
  const wrapByMint = new Map<string, DecodedWrapVault>()
  for (const v of state.wrapVaults) {
    wrapByMint.set(v.wrappedMint.toBase58(), v)
  }
  const lstByMint = new Map<string, DecodedLaunchedLst>()
  for (const l of state.launchedLsts) {
    lstByMint.set(l.mint.toBase58(), l)
  }

  let curMint = mint
  let wrapDepth = 0
  const visited = new Set<string>()

  while (wrapDepth <= MAX_WRAP_CHAIN_DEPTH) {
    const key = curMint.toBase58()
    if (visited.has(key)) {
      return {
        mint: mint.toBase58(),
        rootUnderlying: key,
        wrapDepth,
        whitelisted: false,
        category: 'unknown',
        symbol: null,
        safeForZeroCapitalCrank: false,
        reason: 'WRAP_CYCLE_DETECTED',
      }
    }
    visited.add(key)

    const vault = wrapByMint.get(key)
    if (!vault) break

    const [expectedVaultPda] = deriveWrapVaultPda(vault.unwrappedMint, vault.vaultId, state.programId)
    if (!vault.address.equals(expectedVaultPda)) {
      return {
        mint: mint.toBase58(),
        rootUnderlying: vault.unwrappedMint.toBase58(),
        wrapDepth,
        whitelisted: false,
        category: 'unknown',
        symbol: null,
        safeForZeroCapitalCrank: false,
        reason: 'NON_CANONICAL_WRAP_VAULT_PDA',
      }
    }

    const wrapSnap = state.mintSafety?.get(key)
    if (wrapSnap) {
      if (wrapSnap.freezeAuthority !== null) {
        return {
          mint: mint.toBase58(),
          rootUnderlying: vault.unwrappedMint.toBase58(),
          wrapDepth,
          whitelisted: false,
          category: 'unknown',
          symbol: null,
          safeForZeroCapitalCrank: false,
          reason: 'WRAPPED_MINT_FREEZE_AUTHORITY',
        }
      }
      if (wrapSnap.hasPermanentDelegate || wrapSnap.hasNonTransferable || wrapSnap.hasFrozenDefaultState || hasUnsupportedAmountExtension(wrapSnap)) {
        return {
          mint: mint.toBase58(),
          rootUnderlying: vault.unwrappedMint.toBase58(),
          wrapDepth,
          whitelisted: false,
          category: 'unknown',
          symbol: null,
          safeForZeroCapitalCrank: false,
          reason: 'WRAPPED_MINT_HOSTILE_EXTENSION',
        }
      }
      if (wrapSnap.transferHookProgramId !== null && !vault.enableTransferHook) {
        return {
          mint: mint.toBase58(),
          rootUnderlying: vault.unwrappedMint.toBase58(),
          wrapDepth,
          whitelisted: false,
          category: 'unknown',
          symbol: null,
          safeForZeroCapitalCrank: false,
          reason: 'WRAPPED_MINT_UNEXPECTED_TRANSFER_HOOK',
        }
      }
    }

    wrapDepth += 1
    if (wrapDepth > MAX_WRAP_CHAIN_DEPTH) {
      return {
        mint: mint.toBase58(),
        rootUnderlying: vault.unwrappedMint.toBase58(),
        wrapDepth,
        whitelisted: false,
        category: 'unknown',
        symbol: null,
        safeForZeroCapitalCrank: false,
        reason: 'MAX_WRAP_DEPTH_EXCEEDED',
      }
    }
    curMint = vault.unwrappedMint
  }

  const rootKey = curMint.toBase58()
  const wlEntry = WHITELIST_MAP.get(rootKey)
  if (wlEntry) {
    // Explicit-WL regulated issuers (e.g. Paxos PYUSD/USDG with permanentDelegate + freezeAuthority,
    // USDC/USDT/USDS/cbBTC with freezeAuthority) are explicitly permitted, while still asserting
    // activeFeeBps === 0 (for non-toroSOL base roots) and transferHookProgramId === null when inspected.
    const rootSnap = state.mintSafety?.get(rootKey)
    if (rootSnap) {
      if (rootSnap.transferHookProgramId !== null) {
        return {
          mint: mint.toBase58(),
          rootUnderlying: rootKey,
          wrapDepth,
          whitelisted: false,
          category: 'unknown',
          symbol: wlEntry.symbol,
          safeForZeroCapitalCrank: false,
          reason: 'ROOT_UNDERLYING_TRANSFER_HOOK',
        }
      }
      if (wlEntry.category !== 'torosol' && rootSnap.activeFeeBps > 0) {
        return {
          mint: mint.toBase58(),
          rootUnderlying: rootKey,
          wrapDepth,
          whitelisted: false,
          category: 'unknown',
          symbol: wlEntry.symbol,
          safeForZeroCapitalCrank: false,
          reason: 'ROOT_UNDERLYING_NONZERO_FEE',
        }
      }
      if (rootSnap.hasNonTransferable || rootSnap.hasFrozenDefaultState || hasUnsupportedAmountExtension(rootSnap)) {
        return {
          mint: mint.toBase58(),
          rootUnderlying: rootKey,
          wrapDepth,
          whitelisted: false,
          category: 'unknown',
          symbol: wlEntry.symbol,
          safeForZeroCapitalCrank: false,
          reason: hasUnsupportedAmountExtension(rootSnap) ? 'UNSUPPORTED_AMOUNT_OR_PAUSE_EXTENSION' : 'ROOT_UNDERLYING_NON_TRANSFERABLE_OR_FROZEN',
        }
      }
    }
    return {
      mint: mint.toBase58(),
      rootUnderlying: rootKey,
      wrapDepth,
      whitelisted: true,
      category: wlEntry.category,
      symbol: wlEntry.symbol,
      safeForZeroCapitalCrank: true,
      reason: 'EXPLICIT_WHITELIST',
    }
  }

  if (options?.extraWhitelist?.has(rootKey)) {
    return {
      mint: mint.toBase58(),
      rootUnderlying: rootKey,
      wrapDepth,
      whitelisted: true,
      category: 'unknown',
      symbol: null,
      safeForZeroCapitalCrank: true,
      reason: 'EXTRA_WHITELIST',
    }
  }

  const lst = lstByMint.get(rootKey)
  if (lst) {
    const check = checkLaunchedLstBacking(lst, state)
    return {
      mint: mint.toBase58(),
      rootUnderlying: rootKey,
      wrapDepth,
      whitelisted: check.ok,
      category: check.ok ? 'canonical_launched_lst' : 'unknown',
      symbol: check.ok ? 'toroLST' : null,
      safeForZeroCapitalCrank: check.ok,
      reason: check.reason,
    }
  }

  return {
    mint: mint.toBase58(),
    rootUnderlying: rootKey,
    wrapDepth,
    whitelisted: false,
    category: 'unknown',
    symbol: null,
    // Non-WL launches still allow strictly zero-capital, simulation-gated cranks (e.g. toroSOL bounty legs)
    safeForZeroCapitalCrank: true,
    reason: 'NON_WHITELISTED_UNDERLYING',
  }
}

export function summarizeProtocolSafety(
  state: Pick<
    DiscoveredProtocolState,
    'programId' | 'wrapVaults' | 'launchedLsts' | 'stakePoolOwners' | 'stakePoolStates' | 'mintSafety'
  >,
): ProtocolSafetySummary {
  let whitelistedVaults = 0
  let nonWhitelistedVaults = 0
  for (const vault of state.wrapVaults) {
    const rep = checkUnderlyingSafety(vault.wrappedMint, state)
    if (rep.whitelisted) whitelistedVaults += 1
    else nonWhitelistedVaults += 1
  }
  let whitelistedLsts = 0
  let nonWhitelistedLsts = 0
  for (const lst of state.launchedLsts) {
    const rep = checkUnderlyingSafety(lst.mint, state)
    if (rep.whitelisted) whitelistedLsts += 1
    else nonWhitelistedLsts += 1
  }
  return { whitelistedVaults, nonWhitelistedVaults, whitelistedLsts, nonWhitelistedLsts }
}
