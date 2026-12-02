import { PublicKey } from '@solana/web3.js'

/**
 * Permissionless BlenderVaults & BlenderBinary crank adapter for toro-keeper.
 *
 * Mirrors staccDOTsol/blender-vaults Lean 4.36 invariants:
 * - Factored unsigned Q64.64 CLMM base weight w_b(s) (Lean T6-T7)
 * - Master Delta-Neutral split f_LP = L/(L+w_b), f_perp = w_b/(L+w_b) (Lean T1-T5)
 * - Strict slot window for blender_binary oracle settlement: mintEndSlot < slot <= decideEndSlot (Lean T21)
 */

export const BLENDER_VAULTS_PROGRAM_ID = new PublicKey('AQeDeGx8Q6q8UBNXT5KjN88DTxHUb3Ema7UxMD4KDw86')
export const BLENDER_BINARY_PROGRAM_ID = new PublicKey('B4st1ZkyyT3M8Zzrk3txBuVUgbxR8qn7Gx6oQgFHDMWK')
export const PREDICT_PM_AMM_PROGRAM_ID = new PublicKey('EvWE8LGzzyZRDASKLnLBy9qZRuL8iaJYiPf2mRZh75yV')

const BPS = 10_000n

export interface BlenderVaultSnapshot {
  address: PublicKey
  baseMint: PublicKey
  quoteMint: PublicKey
  leverageBps: bigint
  sqrtPriceX64: bigint
  sqrtLowerX64: bigint
  sqrtUpperX64: bigint
  lpEquityQuote: bigint
  perpShortNotionalQuote: bigint
  totalEquityQuote: bigint
  minRebalanceDriftBps: bigint
  lastRebalanceTs: bigint
  cooldownSecs: bigint
  crankBountyLamports: bigint
}

export interface BlenderBinarySnapshot {
  address: PublicKey
  marketKind: 'OUT_OF_RANGE' | 'FUNDING_NEG' | 'PRICE_ABOVE'
  settled: boolean
  mintEndSlot: bigint
  decideEndSlot: bigint
  settleBountyLamports: bigint
}

export interface PlannedBlenderCrank {
  kind: 'blender_crank_rebalance' | 'blender_settle_oracle'
  programId: PublicKey
  targetAccount: PublicKey
  reason: string
  expectedBountyLamports: bigint
  netProfitLamports: bigint
  deltaDriftBps?: bigint
  wbBps?: bigint
}

export function clmmBaseWeightBps(s: bigint, sa: bigint, sb: bigint): bigint {
  if (sa <= 0n || sb <= sa) throw new RangeError('Invalid CLMM bounds')
  if (s <= sa) return BPS
  if (s >= sb) return 0n
  const A = s * (sb - s)
  const B = sb * (s - sa)
  return (A * BPS) / (A + B)
}

export function computeBlenderDeltaDriftBps(vault: BlenderVaultSnapshot): {
  wbBps: bigint
  targetShortNotionalQuote: bigint
  deltaDriftBps: bigint
} {
  const wbBps = clmmBaseWeightBps(vault.sqrtPriceX64, vault.sqrtLowerX64, vault.sqrtUpperX64)
  const targetShortNotionalQuote = (vault.lpEquityQuote * wbBps) / BPS
  if (vault.totalEquityQuote <= 0n) {
    return { wbBps, targetShortNotionalQuote, deltaDriftBps: 0n }
  }
  const diff =
    targetShortNotionalQuote >= vault.perpShortNotionalQuote
      ? targetShortNotionalQuote - vault.perpShortNotionalQuote
      : vault.perpShortNotionalQuote - targetShortNotionalQuote
  const deltaDriftBps = (diff * BPS) / vault.totalEquityQuote
  return { wbBps, targetShortNotionalQuote, deltaDriftBps }
}

export function isBlenderBinarySettleable(market: BlenderBinarySnapshot, currentSlot: bigint): boolean {
  if (market.settled) return false
  // Lean T21 strict slot disjointness: mintEndSlot < slot <= decideEndSlot
  return currentSlot > market.mintEndSlot && currentSlot <= market.decideEndSlot
}

export function planBlenderCranks(params: {
  vaults: BlenderVaultSnapshot[]
  binaries: BlenderBinarySnapshot[]
  nowTs: bigint
  currentSlot: bigint
  txFeeLamports?: bigint
  minProfitLamports?: bigint
}): PlannedBlenderCrank[] {
  const txFee = params.txFeeLamports ?? 5_000n
  const minProfit = params.minProfitLamports ?? 3_000n
  const out: PlannedBlenderCrank[] = []

  for (const v of params.vaults) {
    if (params.nowTs < v.lastRebalanceTs + v.cooldownSecs) continue
    const { wbBps, deltaDriftBps } = computeBlenderDeltaDriftBps(v)
    if (deltaDriftBps < v.minRebalanceDriftBps) continue
    const netProfit = v.crankBountyLamports - txFee
    if (netProfit < minProfit) continue
    out.push({
      kind: 'blender_crank_rebalance',
      programId: BLENDER_VAULTS_PROGRAM_ID,
      targetAccount: v.address,
      reason: `crank_rebalance (wb=${wbBps}bp, drift=${deltaDriftBps}bp >= ${v.minRebalanceDriftBps}bp)`,
      expectedBountyLamports: v.crankBountyLamports,
      netProfitLamports: netProfit,
      deltaDriftBps,
      wbBps,
    })
  }

  for (const m of params.binaries) {
    if (!isBlenderBinarySettleable(m, params.currentSlot)) continue
    const netProfit = m.settleBountyLamports - txFee
    if (netProfit < minProfit) continue
    out.push({
      kind: 'blender_settle_oracle',
      programId: BLENDER_BINARY_PROGRAM_ID,
      targetAccount: m.address,
      reason: `settle_oracle (${m.marketKind}, slot=${params.currentSlot} in (${m.mintEndSlot}, ${m.decideEndSlot}])`,
      expectedBountyLamports: m.settleBountyLamports,
      netProfitLamports: netProfit,
    })
  }

  out.sort((a, b) => (b.netProfitLamports > a.netProfitLamports ? 1 : b.netProfitLamports < a.netProfitLamports ? -1 : 0))
  return out
}
