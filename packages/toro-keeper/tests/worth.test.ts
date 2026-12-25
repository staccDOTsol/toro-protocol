import { describe, expect, test } from 'bun:test'
import { Keypair, PublicKey } from '@solana/web3.js'
import {
  ORCA_WHIRLPOOL_PROGRAM_ID,
  TOKEN_2022_PROGRAM_ID,
  TOROSOL_MINT,
  TOROSOL_STAKE_POOL,
  TOROSOL_STAKE_POOL_PROGRAM,
  TORO_PROTOCOL_PROGRAM_ID,
  USDC_MINT,
  WSOL_MINT,
  deriveLaunchedLstPda,
  deriveWrapVaultPda,
} from '../src/constants.js'
import { planProfitableCranks, swapObstacle, type PlannerOptions } from '../src/planner.js'
import { backingLamports, leverShiftBps, readSolUsdcPrice } from '../src/worth.js'

const key = () => Keypair.generate().publicKey
/** 60.83 USDC per SOL, as the pool stood on 2026-12-25. */
const PRICE = BigInt(Math.round(Math.sqrt(0.06083) * 2 ** 64))

/** A coin of the wrap program with the reserve and supply given. */
function wrap(unit: PublicKey, reserve: bigint, supply: bigint) {
  const [address] = deriveWrapVaultPda(unit, 1n, TORO_PROTOCOL_PROGRAM_ID)
  const vault = { address, vaultId: 1n, unwrappedMint: unit, wrappedMint: key(), escrow: key() }
  return { mint: vault.wrappedMint, vault, reserve, supply }
}
function world(coins: Array<ReturnType<typeof wrap>>, more: Record<string, unknown> = {}) {
  return {
    programId: TORO_PROTOCOL_PROGRAM_ID,
    launchedLsts: [],
    wrapVaults: coins.map((c) => c.vault),
    tokenBalances: new Map(coins.map((c) => [c.vault.escrow.toBase58(), { amount: c.reserve }])),
    withheldByMint: new Map(coins.map((c) => [c.mint.toBase58(), { supply: c.supply }])),
    stakePoolStates: new Map([[TOROSOL_STAKE_POOL.toBase58(), { owner: TOROSOL_STAKE_POOL_PROGRAM, totalLamports: 20_234_019_678n, poolTokenSupply: 6_086_818_400n }]]),
    ...more,
  } as any
}

describe('what an amount is worth', () => {
  test('coins on SOL and toroSOL: reserves over supply, then the pool (numbers from mainnet)', () => {
    const sol = wrap(WSOL_MINT, 1_572_802n, 1_508_611n)
    const toro = wrap(TOROSOL_MINT, 4_831_952n, 4_600_468n)
    const state = world([sol, toro])
    expect(backingLamports(1_000_000n, TOROSOL_MINT, state, null)).toBe(3_324_235n)
    expect(backingLamports(1_508_611n, sol.mint, state, null)).toBe(1_572_802n)
    expect(backingLamports(9_349n, toro.mint, state, null)).toBe(32_642n)
    expect(backingLamports(0n, toro.mint, state, null)).toBe(0n)
  })

  test('coins on USDC need the price of the SOL pool, and wait without it', () => {
    const coin = wrap(USDC_MINT, 1_200_000n, 1_000_000n)
    const worth = backingLamports(500_000n, coin.mint, world([coin]), PRICE)!
    // Half of the coins are 0.60 USD.
    expect(Number(worth)).toBeCloseTo(600_000 / 0.06083, -3)
    expect(backingLamports(500_000n, coin.mint, world([coin]), null)).toBeNull()
  })

  test('a coin wrapped twice is followed all the way down', () => {
    const inner = wrap(TOROSOL_MINT, 2_000n, 1_000n)
    const outer = wrap(inner.mint, 3_000n, 1_000n)
    const state = world([inner, outer])
    expect(backingLamports(1_000_000n, outer.mint, state, null)).toBe(backingLamports(6_000_000n, TOROSOL_MINT, state, null))
  })

  test('a launched LST is worth its share of its own stake pool', () => {
    const [mint, stakePool] = [key(), key()]
    const [address] = deriveLaunchedLstPda(mint, TORO_PROTOCOL_PROGRAM_ID)
    const lst = { address, mint, stakePool, stakePoolProgram: TOROSOL_STAKE_POOL_PROGRAM }
    const pools = new Map([[stakePool.toBase58(), { owner: TOROSOL_STAKE_POOL_PROGRAM, totalLamports: 52_818_303n, poolTokenSupply: 22_501_870n }]])
    const state = world([], { launchedLsts: [lst], stakePoolStates: pools })
    expect(backingLamports(75_635n, mint, state, null)).toBe(177_536n)
  })

  test('nobody can tell: unknown coins, empty reserves, a pool that was not read', () => {
    const unknown = wrap(key(), 1_000n, 1_000n)
    const empty = wrap(WSOL_MINT, 45_451n, 0n)
    const state = world([unknown, empty])
    expect(backingLamports(1_000n, unknown.mint, state, PRICE)).toBeNull()
    expect(backingLamports(1_000n, key(), state, PRICE)).toBeNull()
    expect(backingLamports(1_000n, empty.mint, state, PRICE)).toBeNull()
    expect(backingLamports(1_000n, TOROSOL_MINT, world([], { stakePoolStates: new Map() }), PRICE)).toBeNull()
  })

  test('the price is only taken from the pool it belongs to', () => {
    const data = Buffer.alloc(653)
    WSOL_MINT.toBuffer().copy(data, 101)
    USDC_MINT.toBuffer().copy(data, 181)
    data.writeBigUInt64LE(1n, 49)
    data.writeBigUInt64LE(PRICE, 65)
    expect(readSolUsdcPrice({ owner: ORCA_WHIRLPOOL_PROGRAM_ID, data })).toBe(PRICE)
    expect(readSolUsdcPrice({ owner: TOKEN_2022_PROGRAM_ID, data })).toBeNull()
    expect(readSolUsdcPrice({ owner: ORCA_WHIRLPOOL_PROGRAM_ID, data: data.subarray(0, 100) })).toBeNull()
    expect(readSolUsdcPrice(null)).toBeNull()
    const other = Buffer.from(data)
    TOROSOL_MINT.toBuffer().copy(other, 181)
    expect(readSolUsdcPrice({ owner: ORCA_WHIRLPOOL_PROGRAM_ID, data: other })).toBeNull()
    const dry = Buffer.from(data)
    dry.writeBigUInt64LE(0n, 49)
    expect(readSolUsdcPrice({ owner: ORCA_WHIRLPOOL_PROGRAM_ID, data: dry })).toBeNull()
  })
})

describe('what a lever crank changes', () => {
  const changed = (size: number, write: (data: Buffer) => void) => {
    const before = Buffer.alloc(size)
    for (const ring of [544, 648]) if (ring + 16 <= size) before.writeBigUInt64LE(1n << 62n, ring)
    const after = Buffer.from(before)
    write(after)
    return [before, after] as const
  }

  test('writing down the same price again is nothing, a fee step or a price move is', () => {
    const wrapped = (write: (data: Buffer) => void) => leverShiftBps('crank_wrap_fee_levers', ...changed(1744, write))
    expect(wrapped((d) => d.writeBigInt64LE(1_798_232_554n, 664))).toBe(0)
    expect(wrapped((d) => d.writeUInt16LE(20, 1738))).toBe(20)
    expect(wrapped((d) => d.writeUInt16LE(50, 456))).toBe(50)
    expect(wrapped((d) => d.writeUInt16LE(480, 688))).toBe(480)
    expect(wrapped((d) => d.writeBigUInt64LE((1n << 62n) + (1n << 62n) / 100n, 648))).toBe(99)
    expect(leverShiftBps('crank_lst_fee_lever', ...changed(1024, (d) => d.writeUInt16LE(15, 430)))).toBe(15)
    expect(leverShiftBps('crank_router_fee_lever', ...changed(1024, (d) => d.fill(9)))).toBe(0)
    expect(leverShiftBps('crank_wrap_fee_levers', Buffer.alloc(1744), Buffer.alloc(900))).toBe(0)
  })

  test("a pair's lever shows in the fee of its pool", () => {
    const [before, after] = changed(653, (d) => d.writeUInt16LE(3_000, 45))
    expect(leverShiftBps('crank_adaptive_fee', before, after)).toBe(30)
    expect(leverShiftBps('crank_adaptive_fee', before, before)).toBe(0)
  })
})

describe('swaps the program or the pool would spoil', () => {
  /** The pair on toroSOL on 2026-12-25: 9,209 atoms went in, 8,078 arrived, the program asked for 8,288. */
  const swap = {
    assetFeeBps: 950,
    torosolFeeBps: 300,
    poolFeeRate: 500,
    liveSqrtPriceX64: 1n << 64n,
    averageSqrtPriceX64: 1n << 64n,
    torosolIsA: false,
    allowanceBps: 1_000,
    lamportsGiven: 32_153n,
    lamportsFromPool: 30_612n,
  }

  test('the tolls alone take more than the program allows', () => {
    expect(swapObstacle(swap)).toBe('tolls and fees leave 87.7% of a swap, the program asks for 90.0%')
    expect(8_078 / 9_209).toBeCloseTo(0.877, 3)
    expect(swapObstacle({ ...swap, assetFeeBps: 750 })).toContain('89.7%')
    expect(swapObstacle({ ...swap, assetFeeBps: 700 })).toBeNull()
    // Disc 28 allows 15%.
    expect(swapObstacle({ ...swap, allowanceBps: 1_500 })).toBeNull()
  })

  test('a price that moved away from the average counts too, in the direction of the swap', () => {
    const higher = BigInt(Math.round(2 ** 64 * Math.sqrt(1.03)))
    expect(swapObstacle({ ...swap, liveSqrtPriceX64: higher })).toBeNull()
    expect(swapObstacle({ ...swap, liveSqrtPriceX64: higher, torosolIsA: true })).toContain('85.2%')
  })

  test('the pool has to pay what the coins are worth', () => {
    const cheap = { ...swap, assetFeeBps: 500, lamportsGiven: 100_000n, lamportsFromPool: 89_999n }
    expect(swapObstacle(cheap)).toBe('the pool pays 89999 lamports for coins worth 100000')
    expect(swapObstacle({ ...cheap, lamportsFromPool: 90_000n })).toBeNull()
  })
})

describe('the plan', () => {
  const wrapped = wrap(TOROSOL_MINT, 4_831_952n, 4_600_468n)
  const pairAddress = key()
  const whirlpool = key()
  const vaultOf = (coin: ReturnType<typeof wrap>) =>
    ({
      ...coin.vault, wrapDepth: 1, crankTipBps: 150, minHarvestThreshold: 100n, managedPairPda: pairAddress,
      feeVault: key(), protocolFeeTreasury: key(), unwrappedTokenProgram: TOKEN_2022_PROGRAM_ID, creatorFeeAccount: PublicKey.default,
      twapLastCrankTs: 0n, twapMinObsSpacingSecs: 60,
    }) as any
  /** The pair on toroSOL with converted coins that wait for the pool. */
  const state = (assetFeeBps: number, pending: bigint) => {
    const vault = vaultOf(wrapped)
    const pair = {
      address: pairAddress, pairKind: 1, torosolIsA: false, flags: 1, assetMint: wrapped.mint, torosolMint: TOROSOL_MINT, backingAccount: vault.address,
      whirlpool, whirlpoolsConfig: key(), position: key(), positionMint: key(), positionTokenAccount: key(), pairAssetAta: key(), pairTorosolAta: key(),
      tokenVaultA: key(), tokenVaultB: key(), tickSpacing: 8, tickLower: -128, tickUpper: 128, lowerWidthTicks: 128, upperWidthTicks: 128, hysteresisTicks: 16,
      lastFloorTick: 100, maxSpotTwapDevBps: 200, crankTipBps: 50, minHarvestThreshold: 100n, minRebalanceSlots: 10n, minCrankCooldownSecs: 60n,
      lastRebalanceSlot: 0n, lastRebalanceTs: 0n, lastCrankSlot: 0n, lastCrankTs: 0n, inventoryImbalanceBps: 1_000,
      pendingSlotRefAsset: 0n, pendingSlotRefTorosol: 0n, pendingProtocolSinkAsset: 0n, pendingAddLiqAsset: pending, pendingAddLiqTorosol: 0n,
      keeperBountyPoolAsset: 0n, keeperBountyPoolTorosol: 0n, keeperBountyBps: 50, graphExpandEnabled: false, minExpandSurplus: 10_000n,
      depthAllocatedTotal: 0n, widthAllocatedTotal: 0n, twapLastTimestamp: 1_798_232_000n, twapLastSlot: 1n, twapCount: 5,
    }
    const pool = {
      address: whirlpool, whirlpoolsConfig: pair.whirlpoolsConfig, tickSpacing: 8, feeRate: 500, protocolFeeRate: 1_300, liquidity: 100_000_000n, sqrtPrice: 1n << 64n,
      tickCurrentIndex: 0, tokenMintA: wrapped.mint, tokenVaultA: pair.tokenVaultA, tokenMintB: TOROSOL_MINT, tokenVaultB: pair.tokenVaultB,
    }
    return world([{ ...wrapped, vault }], {
      slot: 485_941_779, epoch: 1124, unixTimestamp: 1_798_232_600n, protocolConfig: null, managedPairs: [pair], whirlpools: new Map([[whirlpool.toBase58(), pool]]), whirlpoolsConfigs: new Map(),
      withheldByMint: new Map([
        [wrapped.mint.toBase58(), { supply: wrapped.supply, activeFeeBps: assetFeeBps, mintWithheld: 0n, sourceAccounts: [], totalWithheld: 0n }],
        [TOROSOL_MINT.toBase58(), { supply: 6_086_818_400n, activeFeeBps: 300, mintWithheld: 0n, sourceAccounts: [], totalWithheld: 0n }],
      ]),
    })
  }
  const plan = (s: any, solUsdc: bigint | null = null) => {
    const waits: string[] = []
    const options: PlannerOptions = {
      keeper: key(), allowWlMaintenanceCranks: true, enableV21Extensions: true,
      valueLamports: (atoms, mint) => backingLamports(atoms, mint, s, solUsdc),
      onWait: (w) => waits.push(`${w.kind}: ${w.reason}`),
    }
    return { actions: planProfitableCranks(s, options), waits }
  }

  test("a harvest is due by its value, not by the coin's own minimum in atoms, and waits without a price", () => {
    const withheld = (coin: ReturnType<typeof wrap>, atoms: bigint) => {
      const source = { address: key(), withheldAmount: atoms }
      return world([{ ...coin, vault: vaultOf(coin) }], {
        slot: 485_941_779, epoch: 1124, unixTimestamp: 1_798_232_600n, protocolConfig: null, managedPairs: [], whirlpools: new Map(), whirlpoolsConfigs: new Map(),
        withheldByMint: new Map([[coin.mint.toBase58(), { supply: coin.supply, activeFeeBps: 1_000, mintWithheld: 0n, sourceAccounts: [source], totalWithheld: atoms }]]),
      })
    }
    // 48 atoms are 0.05 USD here, 1,000 atoms of the other coin are 3,491 lamports.
    const few = withheld(wrap(USDC_MINT, 1_000_000n, 1_000n), 48n)
    const harvest = plan(few, PRICE).actions.find((a) => a.kind === 'wrap_crank_harvest_and_burn')!
    expect(harvest.collects!.withheldIn).toEqual([few.withheldByMint.values().next().value.sourceAccounts[0].address])
    expect(plan(few, null)).toMatchObject({ actions: [], waits: ['wrap_crank_harvest_and_burn: nobody can tell what it is worth'] })
    expect(plan(withheld(wrapped, 1_000n))).toMatchObject({ actions: [], waits: ['wrap_crank_harvest_and_burn: 3491 lamports so far'] })
  })

  test('no inventory crank while the tolls make it fail, and it says so', () => {
    const { actions, waits } = plan(state(950, 18_418n))
    expect(actions.some((a) => a.kind === 'rebalance_inventory')).toBe(false)
    expect(waits).toContain('rebalance_inventory: tolls and fees leave 87.7% of a swap, the program asks for 90.0%')
  })

  test('it comes back by itself once the toll is low enough, valued at the half that is converted', () => {
    const { actions, waits } = plan(state(650, 60_000n))
    const crank = actions.find((a) => a.kind === 'rebalance_inventory')!
    expect(crank.harvestableValueLamports).toBe(backingLamports(60_000n, wrapped.mint, state(650, 0n), null)! / 2n)
    expect(waits).toEqual([])
  })
})
