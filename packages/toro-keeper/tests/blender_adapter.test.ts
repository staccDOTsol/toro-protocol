import { describe, expect, it } from 'bun:test'
import { PublicKey } from '@solana/web3.js'
import {
  BLENDER_BINARY_PROGRAM_ID,
  BLENDER_MAINNET_ACCOUNTS,
  BLENDER_VAULTS_IX_DISCRIM,
  BLENDER_VAULTS_PROGRAM_ID,
  BLENDER_VENUE_PROGRAM_ID,
  buildBlenderCrankRebalanceIx,
  buildBlenderHarvestFeesIx,
  clmmBaseWeightBps,
  computeBlenderDeltaDriftBps,
  deriveBlenderTorosolVaultPdas,
  isBlenderBinarySettleable,
  planBlenderCranks,
} from '../src/blender_adapter'
import { TOKEN_2022_PROGRAM_ID } from '../src/constants'

const TOROSOL_MINT = new PublicKey('Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt')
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

  it('derives deterministic BlenderVaults x toroSOL PDAs and builds exact 1-byte Anchor v2 crank instructions', () => {
    expect(BLENDER_VAULTS_PROGRAM_ID.toBase58()).toBe('8gyrzcYivmXj4itFgTTbXbdnusVUQRQ6AyqhQvqo8XXQ')
    expect(BLENDER_BINARY_PROGRAM_ID.toBase58()).toBe('55U6wiXKCSjh8YzN1hmcaag2cEmRKW7NXGVpC15dKwen')
    expect(BLENDER_VENUE_PROGRAM_ID.toBase58()).toBe('9ENg28pf5XrzQb9syLZyb9VWmUT4widnNyR3aaCN43k7')
    const pdasA = deriveBlenderTorosolVaultPdas({ quoteMint: USDC_MINT, baseMint: TOROSOL_MINT, vaultId: 1n, shortPoolId: 1n })
    const pdasB = deriveBlenderTorosolVaultPdas({ quoteMint: USDC_MINT, baseMint: TOROSOL_MINT, vaultId: 1n, shortPoolId: 1n })
    expect(pdasA.vault.equals(pdasB.vault)).toBe(true)
    expect(pdasA.vault.equals(BLENDER_MAINNET_ACCOUNTS.vault)).toBe(true)
    expect(pdasA.vaultShareMint.equals(BLENDER_MAINNET_ACCOUNTS.vaultShareMint)).toBe(true)
    expect(pdasA.shortPool.equals(BLENDER_MAINNET_ACCOUNTS.shortPool)).toBe(true)
    expect(pdasA.shortShareMint.equals(BLENDER_MAINNET_ACCOUNTS.shortShareMint)).toBe(true)
    expect(pdasA.venueMarket.equals(BLENDER_MAINNET_ACCOUNTS.venueMarket)).toBe(true)
    expect(pdasA.perpPosition.equals(BLENDER_MAINNET_ACCOUNTS.perpPosition)).toBe(true)
    expect(pdasA.lpPosition.equals(BLENDER_MAINNET_ACCOUNTS.lpPosition)).toBe(true)
    expect(pdasA.perpPosition.equals(pdasA.shortPerpPosition)).toBe(false)

    const keeper = PublicKey.unique()
    const keeperQuote = PublicKey.unique()
    const rebalanceIx = buildBlenderCrankRebalanceIx({
      keeper,
      keeperQuoteAccount: keeperQuote,
      quoteMint: USDC_MINT,
      baseMint: TOROSOL_MINT,
      pdas: pdasA,
    })
    expect(rebalanceIx.programId.equals(BLENDER_VAULTS_PROGRAM_ID)).toBe(true)
    expect(rebalanceIx.keys.length).toBe(22)
    expect(rebalanceIx.keys[0]!.isSigner).toBe(true)
    expect(rebalanceIx.keys[2]!.pubkey.equals(pdasA.vault)).toBe(true)
    expect(rebalanceIx.keys[21]!.pubkey.equals(TOKEN_2022_PROGRAM_ID)).toBe(true)
    expect(Array.from(rebalanceIx.data)).toEqual([BLENDER_VAULTS_IX_DISCRIM.crankRebalance])

    const harvestIx = buildBlenderHarvestFeesIx({
      caller: keeper,
      vault: pdasA.vault,
      shareMint: pdasA.vaultShareMint,
      feeRecipientShareAccount: keeperQuote,
    })
    expect(harvestIx.programId.equals(BLENDER_VAULTS_PROGRAM_ID)).toBe(true)
    expect(harvestIx.keys.length).toBe(5)
    expect(harvestIx.keys[0]!.isSigner).toBe(true)
    expect(Array.from(harvestIx.data)).toEqual([BLENDER_VAULTS_IX_DISCRIM.harvestFees])
  })
})
