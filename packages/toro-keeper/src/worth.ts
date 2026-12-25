import { PublicKey } from '@solana/web3.js'
import { ORCA_WHIRLPOOL_PROGRAM_ID, TOROSOL_STAKE_POOL, USDC_MINT, WSOL_MINT } from './constants.js'
import { decodeOrcaWhirlpool, type DiscoveredProtocolState } from './discovery.js'
import { checkUnderlyingSafety } from './safety.js'

// =============================================================================
// What an amount is worth in SOL, read from the chain and nowhere else
//
// A wrapped coin is worth its share of the coins in its escrow, a launched LST and toroSOL their
// share of the SOL in their stake pool. Dollars become SOL at the price of one deep pool.
// Whatever cannot be valued like this is `null`, and the keeper waits.
// =============================================================================

/** Orca's largest SOL/USDC pool: token A is wrapped SOL, token B is USDC. */
export const SOL_USDC_POOL = new PublicKey('Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE')

/** The pool's square root price as a 64.64 number, or `null` when the account is not that pool. */
export function readSolUsdcPrice(account: { owner: PublicKey; data: Buffer } | null | undefined): bigint | null {
  if (!account || !account.owner.equals(ORCA_WHIRLPOOL_PROGRAM_ID)) return null
  try {
    const pool = decodeOrcaWhirlpool(SOL_USDC_POOL, account.data)
    if (!pool.tokenMintA.equals(WSOL_MINT) || !pool.tokenMintB.equals(USDC_MINT)) return null
    return pool.sqrtPrice > 0n && pool.liquidity > 0n ? pool.sqrtPrice : null
  } catch {
    return null
  }
}

/** What `atoms` of `mint` are worth in lamports by the reserves behind them, or `null` when nobody can tell. */
export function backingLamports(
  atoms: bigint,
  mint: PublicKey,
  state: DiscoveredProtocolState,
  solUsdcSqrtPrice: bigint | null,
): bigint | null {
  if (atoms <= 0n) return 0n
  // The walk refuses coins with cycles, foreign vaults or a mint somebody can tamper with.
  const { category } = checkUnderlyingSafety(mint, state)
  let coin = mint
  let num = atoms
  let den = 1n
  for (;;) {
    const vault = state.wrapVaults.find((v) => v.wrappedMint.equals(coin))
    if (!vault) break
    const reserve = state.tokenBalances.get(vault.escrow.toBase58())?.amount ?? 0n
    const supply = state.withheldByMint?.get(coin.toBase58())?.supply ?? 0n
    if (category === 'unknown' || reserve <= 0n || supply <= 0n) return null
    num *= reserve
    den *= supply
    coin = vault.unwrappedMint
  }
  switch (category) {
    case 'sol':
    // A well known SOL LST is worth at least the SOL it began with.
    case 'sol_lst':
      return num / den
    case 'torosol':
    case 'canonical_launched_lst': {
      const pool =
        category === 'torosol' ? TOROSOL_STAKE_POOL : state.launchedLsts.find((l) => l.mint.equals(coin))?.stakePool
      const view = pool && state.stakePoolStates?.get(pool.toBase58())
      return view && view.poolTokenSupply > 0n ? (num * view.totalLamports) / (den * view.poolTokenSupply) : null
    }
    case 'usd_stable':
      // price = (sqrt / 2^64)^2 USDC atoms per lamport
      return solUsdcSqrtPrice ? (num << 128n) / (den * solUsdcSqrtPrice * solUsdcSqrtPrice) : null
    default:
      return null
  }
}

/** Offsets of the fees in basis points, and of the ring that keeps the price samples. */
const LEVER_LAYOUT: Record<string, { fees: number[]; ring: number }> = {
  // WrapVault: transfer, unwrap and referral lever, wrap fee
  crank_wrap_fee_levers: { fees: [456, 512, 568, 1738], ring: 648 },
  // LaunchedLst: transfer fee, the pool's deposit and withdrawal fee
  crank_lst_fee_lever: { fees: [412, 428, 430], ring: 544 },
}

/**
 * The largest thing a lever crank changes, in basis points: a fee, the last known price, or the price move
 * that keeps a fee up until the next sample. A crank that only writes down the same price again changes nothing.
 * `before` and `after` are the coin's record, for disc 24 the pool.
 */
export function leverShiftBps(kind: string, before: Buffer, after: Buffer): number {
  if (kind === 'crank_adaptive_fee') {
    const feeRate = (data: Buffer) => decodeOrcaWhirlpool(PublicKey.default, data).feeRate
    return Math.ceil(Math.abs(feeRate(after) - feeRate(before)) / 100)
  }
  const layout = LEVER_LAYOUT[kind]
  if (!layout || before.length !== after.length || before.length < layout.ring + 42) return 0
  const u16 = (data: Buffer, at: number) => (at + 2 <= data.length ? data.readUInt16LE(at) : 0)
  const price = (data: Buffer) => data.readBigUInt64LE(layout.ring) + (data.readBigUInt64LE(layout.ring + 8) << 64n)
  const shift = (at: number) => Math.abs(u16(after, at) - u16(before, at))
  const [old, now] = [price(before), price(after)]
  const move = old > 0n ? Number(((now > old ? now - old : old - now) * 10_000n) / old) : 0
  return Math.max(...layout.fees.map(shift), shift(layout.ring + 40), move)
}
