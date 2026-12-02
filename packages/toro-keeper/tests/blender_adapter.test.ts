import { describe, expect, it } from 'bun:test'
import { PublicKey } from '@solana/web3.js'
import {
  BLENDER_BINARY_PROGRAM_ID,
  BLENDER_VAULTS_PROGRAM_ID,
  clmmBaseWeightBps,
  computeBlenderDeltaDriftBps,
  isBlenderBinarySettleable,
  planBlenderCranks,
} from '../src/blender_adapter'

const TOROSOL_MINT = new PublicKey('toro8r5b8288a7a7c66c8e8c8e8c8e8c8e8c8e8c8e8')
const USDC_MINT = new PublicKey('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v')

describe('toro-keeper BlenderVaults & BlenderBinary permissionless crank adapter', () => {
  it('computes exact Q64.64 CLMM base weight and schedules +EV crank_rebalance when drift exceeds threshold', () => {
    const sa = 1844674407370955161600n
    const sb = 2656331146614175432704n
    const sMid = 2213609288845146193920n
    expect(clmmBaseWeightBps(sMid, sa, sb)).toBe(5000n)

    const vault = {
      address: PublicKey.unique(),
      baseMint: TOROSOL_MINT,
      quoteMint: USDC_MINT,
      leverageBps: 30_000n,
      sqrtPriceX64: sMid,
      sqrtLowerX64: sa,
      sqrtUpperX64: sb,
      lpEquityQuote: 1_000_000_000n,
      perpShortNotionalQuote: 400_000_000n, // target is 500_000_000 -> 1000bp drift
      totalEquityQuote: 1_000_000_000n,
      minRebalanceDriftBps: 250n,
      lastRebalanceTs: 1_000n,
      cooldownSecs: 60n,
      crankBountyLamports: 25_000n,
    }
    const { deltaDriftBps } = computeBlenderDeltaDriftBps(vault)
    expect(deltaDriftBps).toBe(1000n)

    const planned = planBlenderCranks({
      vaults: [vault],
      binaries: [],
      nowTs: 1_100n,
      currentSlot: 100n,
    })
    expect(planned.length).toBe(1)
    expect(planned[0]!.kind).toBe('blender_crank_rebalance')
    expect(planned[0]!.programId.equals(BLENDER_VAULTS_PROGRAM_ID)).toBe(true)
    expect(planned[0]!.netProfitLamports).toBe(20_000n)

    // Respects cooldown
    expect(planBlenderCranks({ vaults: [vault], binaries: [], nowTs: 1_030n, currentSlot: 100n }).length).toBe(0)
  })

  it('enforces Lean T21 strict slot disjointness for blender_binary settle_oracle', () => {
    const market = {
      address: PublicKey.unique(),
      marketKind: 'OUT_OF_RANGE' as const,
      settled: false,
      mintEndSlot: 500n,
      decideEndSlot: 600n,
      settleBountyLamports: 40_000n,
    }
    expect(isBlenderBinarySettleable(market, 500n)).toBe(false) // slot == mintEndSlot blocked (frontrun guard!)
    expect(isBlenderBinarySettleable(market, 501n)).toBe(true)
    expect(isBlenderBinarySettleable(market, 600n)).toBe(true)
    expect(isBlenderBinarySettleable(market, 601n)).toBe(false)

    const planned = planBlenderCranks({
      vaults: [],
      binaries: [market],
      nowTs: 2_000n,
      currentSlot: 550n,
    })
    expect(planned.length).toBe(1)
    expect(planned[0]!.kind).toBe('blender_settle_oracle')
    expect(planned[0]!.programId.equals(BLENDER_BINARY_PROGRAM_ID)).toBe(true)
    expect(planned[0]!.netProfitLamports).toBe(35_000n)
  })
})
