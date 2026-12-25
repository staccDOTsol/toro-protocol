import { describe, expect, test } from 'bun:test'
import { Keypair, PublicKey } from '@solana/web3.js'
import {
  ORCA_DYNAMIC_TICK_ARRAY_DISC,
  PAIR_FLAG_FLOOR_HARD_BOUND,
  TOROSOL_MINT,
  TOROSOL_STAKE_POOL,
  TOROSOL_STAKE_POOL_PROGRAM,
  TORO_PROTOCOL_PROGRAM_ID,
} from '../src/constants.js'
import {
  DecodedManagedPair,
  DecodedOrcaPosition,
  DecodedOrcaWhirlpool,
  DecodedStakePoolState,
  DiscoveredProtocolState,
  estimateOrcaPositionFees,
  readTickFeeGrowthOutside,
} from '../src/discovery.js'
import {
  computeFloorAnchoredRangeTicks,
  planProfitableCranks,
  buildInitializeDynamicTickArrayIx,
  ratioToTick,
  resolveLiveFloorTick,
  sqrtPriceX64ToTick,
} from '../src/planner.js'

function writeU128LE(buf: Buffer, offset: number, val: bigint): void {
  buf.writeBigUInt64LE(val & ((1n << 64n) - 1n), offset)
  buf.writeBigUInt64LE((val >> 64n) & ((1n << 64n) - 1n), offset + 8)
}

/** Builds a binary-exact Orca V2 DynamicTickArray buffer (60B header + 88 tagged ticks). */
function buildDynamicTickArray(params: {
  startTickIndex: number
  tickSpacing: number
  initializedTicks: Array<{ tickIndex: number; feeGrowthOutsideA: bigint; feeGrowthOutsideB: bigint }>
}): Buffer {
  const byOffset = new Map<number, { a: bigint; b: bigint }>()
  for (const t of params.initializedTicks) {
    const off = (t.tickIndex - params.startTickIndex) / params.tickSpacing
    byOffset.set(off, { a: t.feeGrowthOutsideA, b: t.feeGrowthOutsideB })
  }
  const chunks: Buffer[] = []
  const header = Buffer.alloc(60)
  Buffer.from(ORCA_DYNAMIC_TICK_ARRAY_DISC).copy(header, 0)
  header.writeInt32LE(params.startTickIndex, 8)
  chunks.push(header)

  for (let i = 0; i < 88; i++) {
    const init = byOffset.get(i)
    if (!init) {
      chunks.push(Buffer.from([0]))
    } else {
      const rec = Buffer.alloc(113)
      rec[0] = 1
      writeU128LE(rec, 33, init.a)
      writeU128LE(rec, 49, init.b)
      chunks.push(rec)
    }
  }
  return Buffer.concat(chunks)
}

function makePairFixture(overrides: Partial<DecodedManagedPair> = {}): DecodedManagedPair {
  const assetMint = Keypair.generate().publicKey
  const backingAccount = Keypair.generate().publicKey
  const whirlpool = Keypair.generate().publicKey
  const position = Keypair.generate().publicKey
  const pairAssetAta = Keypair.generate().publicKey
  const pairTorosolAta = Keypair.generate().publicKey
  return {
    address: Keypair.generate().publicKey,
    bump: 255,
    pairKind: 0,
    torosolIsA: false,
    flags: PAIR_FLAG_FLOOR_HARD_BOUND,
    creator: Keypair.generate().publicKey,
    assetMint,
    torosolMint: TOROSOL_MINT,
    backingAccount,
    whirlpool,
    whirlpoolsConfig: Keypair.generate().publicKey,
    position,
    positionMint: Keypair.generate().publicKey,
    positionTokenAccount: Keypair.generate().publicKey,
    pairAssetAta,
    pairTorosolAta,
    creatorFeeAssetAta: PublicKey.default,
    creatorFeeTorosolAta: PublicKey.default,
    tickSpacing: 8,
    tickLower: -8112,
    tickUpper: -7848,
    lowerWidthTicks: 128,
    upperWidthTicks: 128,
    hysteresisTicks: 16,
    lastFloorTick: -8509,
    lastBackingRatioX64: 1n << 64n,
    minFeeRateBps: 5,
    maxFeeRateBps: 100,
    volSensitivityBps: 100,
    maxSpotTwapDevBps: 500,
    crankTipBps: 50,
    minHarvestThreshold: 100n,
    minRebalanceSlots: 10n,
    minCrankCooldownSecs: 60n,
    lastRebalanceSlot: 100n,
    lastRebalanceTs: 1_700_000_000n,
    lastCrankSlot: 100n,
    lastCrankTs: 1_700_000_000n,
    pendingSlotRefAsset: 0n,
    pendingSlotRefTorosol: 0n,
    pendingProtocolSinkAsset: 1_889n,
    pendingAddLiqAsset: 0n,
    pendingAddLiqTorosol: 0n,
    keeperBountyPoolAsset: 8n,
    keeperBountyPoolTorosol: 0n,
    keeperBountyBps: 50,
    graphExpandEnabled: false,
    minExpandSurplus: 10_000n,
    depthAllocatedTotal: 0n,
    widthAllocatedTotal: 0n,
    twapLastTimestamp: 1_700_000_000n,
    ...overrides,
  }
}

describe('Orca V2 DynamicTickArray parsing & single-sided recenter Custom:6003 guard', () => {
  test('readTickFeeGrowthOutside parses Orca V2 DynamicTickArray (260B/372B) and eliminates phantom OOR bridge fees', () => {
    const wpAddr = Keypair.generate().publicKey
    const posAddr = Keypair.generate().publicKey
    const fgGlobalA = 7_704_296_628_118_720n
    const fgGlobalB = 85_475_974_556_540n

    // Exact mainnet BDVSAJ / Bpp6iG2P geometry: range [16720, 17240], spacing 8, tickCurrent 17828 (OOR above)
    const taLower = buildDynamicTickArray({
      startTickIndex: 16_192,
      tickSpacing: 8,
      initializedTicks: [{ tickIndex: 16_720, feeGrowthOutsideA: 0n, feeGrowthOutsideB: 0n }],
    })
    const taUpper = buildDynamicTickArray({
      startTickIndex: 16_896,
      tickSpacing: 8,
      initializedTicks: [
        { tickIndex: 17_000, feeGrowthOutsideA: 123n, feeGrowthOutsideB: 456n },
        { tickIndex: 17_240, feeGrowthOutsideA: 0n, feeGrowthOutsideB: fgGlobalB },
      ],
    })
    expect(taLower.length).toBe(260)
    expect(taUpper.length).toBe(372)

    expect(readTickFeeGrowthOutside(taLower, 16_720, 8)).toEqual({ a: 0n, b: 0n })
    expect(readTickFeeGrowthOutside(taUpper, 17_240, 8)).toEqual({ a: 0n, b: fgGlobalB })
    expect(readTickFeeGrowthOutside(taLower, 16_728, 8)).toEqual({ a: 0n, b: 0n })

    const wp: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: Keypair.generate().publicKey,
      tickSpacing: 8,
      feeRate: 200,
      protocolFeeRate: 1300,
      liquidity: 18_369_529n,
      sqrtPrice: 45_000_000_000_000_000_000n,
      tickCurrentIndex: 17_828,
      tokenMintA: Keypair.generate().publicKey,
      tokenVaultA: Keypair.generate().publicKey,
      feeGrowthGlobalA: fgGlobalA,
      tokenMintB: TOROSOL_MINT,
      tokenVaultB: Keypair.generate().publicKey,
      feeGrowthGlobalB: fgGlobalB,
    }
    const pos: DecodedOrcaPosition = {
      address: posAddr,
      whirlpool: wpAddr,
      positionMint: Keypair.generate().publicKey,
      liquidity: 18_369_529n,
      tickLowerIndex: 16_720,
      tickUpperIndex: 17_240,
      feeGrowthCheckpointA: 0n,
      feeOwedA: 0n,
      feeGrowthCheckpointB: fgGlobalB,
      feeOwedB: 0n,
    }

    // With DynamicTickArray parsed accurately, true uncollected fees are 0n/0n (was phantom 7672n before fix)
    const zeroEst = estimateOrcaPositionFees(wp, pos, taLower, taUpper)
    expect(zeroEst.feeA).toBe(0n)
    expect(zeroEst.feeB).toBe(0n)

    // When real trading fees accrue inside [16720, 17240], DynamicTickArray parsing still captures them accurately
    // In-range: belowB = loOut.b = 0, aboveB = hiOut.b = fgGlobalB, so insideB = feeGrowthGlobalB - fgGlobalB
    const inRangeWp: DecodedOrcaWhirlpool = {
      ...wp,
      tickCurrentIndex: 17_000,
      feeGrowthGlobalA: 10n * (1n << 64n),
      feeGrowthGlobalB: 2n * fgGlobalB + 5n * (1n << 64n),
    }
    const accruedEst = estimateOrcaPositionFees(inRangeWp, pos, taLower, taUpper)
    expect(accruedEst.feeA).toBe(10n * pos.liquidity)
    expect(accruedEst.feeB).toBe(5n * pos.liquidity)
  })

  test('resolveLiveFloorTick computes live StakePool NAV ratio and prevents stale lastFloorTick drift', () => {
    const pair = makePairFixture({
      lastFloorTick: -8509,
      tickLower: -8112,
      tickUpper: -7848,
      lowerWidthTicks: 128,
      upperWidthTicks: 128,
      tickSpacing: 8,
      torosolIsA: false,
    })
    const stakePoolStates = new Map<string, DecodedStakePoolState>([
      [
        pair.backingAccount.toBase58(),
        {
          address: pair.backingAccount,
          programId: TOROSOL_STAKE_POOL_PROGRAM,
          poolMint: pair.assetMint,
          manager: Keypair.generate().publicKey,
          managerFeeAccount: Keypair.generate().publicKey,
          reserveStake: Keypair.generate().publicKey,
          totalLamports: 663_089_365n,
          poolTokenSupply: 594_950_343n,
          lastUpdateEpoch: 1103n,
        },
      ],
      [
        TOROSOL_STAKE_POOL.toBase58(),
        {
          address: TOROSOL_STAKE_POOL,
          programId: TOROSOL_STAKE_POOL_PROGRAM,
          poolMint: TOROSOL_MINT,
          manager: Keypair.generate().publicKey,
          managerFeeAccount: Keypair.generate().publicKey,
          reserveStake: Keypair.generate().publicKey,
          totalLamports: 16_895_332_469n,
          poolTokenSupply: 5_838_000_000n,
          lastUpdateEpoch: 1103n,
        },
      ],
    ])

    const liveFloor = resolveLiveFloorTick(pair, { stakePoolStates })
    // Live ratio 1.114529 / 2.894027 = 0.38511 -> tick ~ -9543 (far below stale -8509!)
    expect(liveFloor).toBeLessThan(-9500)
    expect(liveFloor).toBeGreaterThan(-9600)

    // With floorHardBound=true & torosolIsA=false, center = max(spot=-8880, liveFloor=-9543) = -8880 -> straddles spot!
    const { newTickLower, newTickUpper } = computeFloorAnchoredRangeTicks(pair, -8880, liveFloor)
    expect(newTickLower).toBe(-9008)
    expect(newTickUpper).toBe(-8752)
    expect(newTickLower < -8880 && -8880 < newTickUpper).toBe(true)
  })

  // Numbers read from pair B7srr on mainnet: with the arrays of [97848, 98112] the program accepted the
  // recentre (simulated), with those that follow from the stale lastFloorTick 17205 Orca said TickNotFound.
  test('resolveLiveFloorTick ratchets a wrapped coin by the growth of its backing, like the program', () => {
    const pair = {
      ...makePairFixture({
        lastFloorTick: 17_205,
        tickLower: 16_584,
        tickUpper: 16_848,
        lowerWidthTicks: 128,
        upperWidthTicks: 128,
        tickSpacing: 8,
        torosolIsA: false,
      }),
      pairKind: 1,
      lastBackingRatioX64: BigInt(Math.round(1.1057383337168847 * 2 ** 64)),
    }
    const escrow = Keypair.generate().publicKey
    const usdc = new PublicKey('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v')
    const stateFor = (unwrappedMint: PublicKey, amount: bigint, supply: bigint) =>
      ({
        stakePoolStates: new Map(),
        wrapVaults: [{ wrappedMint: pair.assetMint, unwrappedMint, escrow }],
        tokenBalances: new Map([[escrow.toBase58(), { amount }]]),
        withheldByMint: new Map([[pair.assetMint.toBase58(), { supply }]]),
      }) as any

    const floor = resolveLiveFloorTick(pair, stateFor(usdc, 1_057_349n, 297n))
    expect(floor).toBe(97_979)
    expect(computeFloorAnchoredRangeTicks(pair, 16_847, floor)).toEqual({ newTickLower: 97_848, newTickUpper: 98_112 })

    // Over toroSOL the backing is the price itself; without a stored ratio the program takes the price average.
    expect(resolveLiveFloorTick(pair, stateFor(TOROSOL_MINT, 2n, 1n))).toBe(ratioToTick(2)!)
    expect(resolveLiveFloorTick({ ...pair, torosolIsA: true }, stateFor(TOROSOL_MINT, 2n, 1n))).toBe(ratioToTick(0.5)!)
    expect(resolveLiveFloorTick({ ...pair, lastBackingRatioX64: 0n }, stateFor(usdc, 2n, 1n), 16_847)).toBe(16_847)
    // Accounts missing from the snapshot: keep the last floor.
    expect(resolveLiveFloorTick(pair, stateFor(usdc, 0n, 297n))).toBe(17_205)
  })

  test('price to tick', () => {
    expect(sqrtPriceX64ToTick(1n << 64n)).toBe(0)
    expect(ratioToTick(1.0001 ** 100)).toBe(100)
    expect(ratioToTick(1.0001 ** -100)).toBe(-100)
    expect(ratioToTick(0)).toBeNull()
  })

  test('initialize_dynamic_tick_array is idempotent and names the start tick', () => {
    const whirlpool = Keypair.generate().publicKey
    const ix = buildInitializeDynamicTickArrayIx({ whirlpool, funder: whirlpool, startTickIndex: -704 })
    expect(ix.data.length).toBe(13)
    expect(ix.data.readInt32LE(8)).toBe(-704)
    expect(ix.data[12]).toBe(1)
  })

  test('C3 pre-flight skips single-sided OOR -> straddling recenter when missing side nets 0 after T22 fee (0 Custom:6003)', () => {
    const keeper = Keypair.generate().publicKey
    const pair = makePairFixture({
      tickLower: -8112,
      tickUpper: -7848,
      lastFloorTick: -8509,
      lowerWidthTicks: 128,
      upperWidthTicks: 128,
      tickSpacing: 8,
      torosolIsA: false,
      pendingProtocolSinkAsset: 1_889n,
      keeperBountyPoolAsset: 8n,
      pendingSlotRefAsset: 0n,
      pendingSlotRefTorosol: 0n,
      keeperBountyPoolTorosol: 0n,
    })
    const wp: DecodedOrcaWhirlpool = {
      address: pair.whirlpool,
      whirlpoolsConfig: pair.whirlpoolsConfig,
      tickSpacing: 8,
      feeRate: 500,
      protocolFeeRate: 1300,
      liquidity: 1_814_633_754n,
      sqrtPrice: 11_833_569_376_687_495_778n,
      tickCurrentIndex: -8880,
      tokenMintA: pair.assetMint,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: TOROSOL_MINT,
      tokenVaultB: Keypair.generate().publicKey,
    }
    const stakePoolStates = new Map<string, DecodedStakePoolState>([
      [
        pair.backingAccount.toBase58(),
        {
          address: pair.backingAccount,
          programId: TOROSOL_STAKE_POOL_PROGRAM,
          poolMint: pair.assetMint,
          manager: Keypair.generate().publicKey,
          managerFeeAccount: Keypair.generate().publicKey,
          reserveStake: Keypair.generate().publicKey,
          totalLamports: 663_089_365n,
          poolTokenSupply: 594_950_343n,
          lastUpdateEpoch: 1103n,
        },
      ],
      [
        TOROSOL_STAKE_POOL.toBase58(),
        {
          address: TOROSOL_STAKE_POOL,
          programId: TOROSOL_STAKE_POOL_PROGRAM,
          poolMint: TOROSOL_MINT,
          manager: Keypair.generate().publicKey,
          managerFeeAccount: Keypair.generate().publicKey,
          reserveStake: Keypair.generate().publicKey,
          totalLamports: 16_895_332_469n,
          poolTokenSupply: 5_838_000_000n,
          lastUpdateEpoch: 1103n,
        },
      ],
    ])

    const baseState: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_812_000,
      epoch: 1103,
      unixTimestamp: 1_796_266_500n,
      protocolConfig: null,
      routerConfig: null,
      routerFeeVaultLamports: 0n,
      routerFeeVaultRentExemptLamports: 890_880n,
      launchedLsts: [],
      wrapVaults: [],
      managedPairs: [pair],
      whirlpools: new Map([[pair.whirlpool.toBase58(), wp]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map([
        [pair.pairAssetAta.toBase58(), { address: pair.pairAssetAta, mint: pair.assetMint, owner: pair.address, amount: 1_899n }],
        // Dust 2 raw toroSOL -> netDepositCapAfterT22Fee(2n, 200) === 0n -> guaranteed Custom:6003 ZeroOutput!
        [pair.pairTorosolAta.toBase58(), { address: pair.pairTorosolAta, mint: TOROSOL_MINT, owner: pair.address, amount: 2n }],
      ]),
      stakePoolOwners: new Map([[pair.backingAccount.toBase58(), TOROSOL_STAKE_POOL_PROGRAM]]),
      stakePoolStates,
    }

    const blockedActions = planProfitableCranks(baseState, {
      keeper,
      allowWlMaintenanceCranks: true,
      extraWhitelist: new Set([pair.assetMint.toBase58()]),
    })
    expect(blockedActions.some((a) => a.kind === 'recenter_to_floor' || a.kind === 'rebalance_range')).toBe(false)

    // Once PDA has real unreserved toroSOL balance (> dust), recenter_to_floor unlocks immediately!
    const fundedState: DiscoveredProtocolState = {
      ...baseState,
      tokenBalances: new Map([
        [pair.pairAssetAta.toBase58(), { address: pair.pairAssetAta, mint: pair.assetMint, owner: pair.address, amount: 1_899n }],
        [pair.pairTorosolAta.toBase58(), { address: pair.pairTorosolAta, mint: TOROSOL_MINT, owner: pair.address, amount: 50_000n }],
      ]),
    }
    const unlockedActions = planProfitableCranks(fundedState, {
      keeper,
      allowWlMaintenanceCranks: true,
      extraWhitelist: new Set([pair.assetMint.toBase58()]),
    })
    const recenter = unlockedActions.find((a) => a.kind === 'recenter_to_floor')
    expect(recenter).toBeDefined()
    expect(recenter!.description).toContain('[-9008,-8752]')
  })

  test('C5 rebalance_inventory skips Asset-only OOR pairs where compute_lst_balancing_convert_amount === 0 (8uKf8dLQ Custom:6003)', () => {
    const keeper = Keypair.generate().publicKey
    const pair = makePairFixture({
      pairKind: 1,
      torosolIsA: false,
      tickLower: 19_256,
      tickUpper: 19_520,
      lastFloorTick: 19_386,
      pendingAddLiqAsset: 1_000_000n,
      pendingAddLiqTorosol: 0n,
      inventoryImbalanceBps: 1_000,
      twapCount: 5,
    })
    const oorAssetOnlyWp: DecodedOrcaWhirlpool = {
      address: pair.whirlpool,
      whirlpoolsConfig: pair.whirlpoolsConfig,
      tickSpacing: 8,
      feeRate: 300,
      protocolFeeRate: 1300,
      liquidity: 102_515_193n,
      sqrtPrice: 44_829_470_191_433_548_900n,
      tickCurrentIndex: 17_760, // < tickLower=19256 & !torosolIsA -> pure mintA (Asset) needed, 0 toroSOL!
      tokenMintA: pair.assetMint,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: TOROSOL_MINT,
      tokenVaultB: Keypair.generate().publicKey,
    }
    const baseState: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_842_800,
      epoch: 1103,
      unixTimestamp: 1_796_272_000n,
      protocolConfig: null,
      routerConfig: null,
      routerFeeVaultLamports: 0n,
      routerFeeVaultRentExemptLamports: 890_880n,
      launchedLsts: [],
      wrapVaults: [],
      managedPairs: [pair],
      whirlpools: new Map([[pair.whirlpool.toBase58(), oorAssetOnlyWp]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
    }

    const blocked = planProfitableCranks(baseState, {
      keeper,
      allowWlMaintenanceCranks: true,
      enableV21Extensions: true,
      extraWhitelist: new Set([pair.assetMint.toBase58()]),
      lamportsPerAtomByMint: new Map([[pair.assetMint.toBase58(), 100n]]),
    })
    expect(blocked.some((a) => a.kind === 'rebalance_inventory')).toBe(false)

    // In-range (needs both Asset and toroSOL) unlocks rebalance_inventory immediately!
    const inRangeState: DiscoveredProtocolState = {
      ...baseState,
      whirlpools: new Map([
        [pair.whirlpool.toBase58(), { ...oorAssetOnlyWp, tickCurrentIndex: 19_386 }],
      ]),
    }
    const unlocked = planProfitableCranks(inRangeState, {
      keeper,
      allowWlMaintenanceCranks: true,
      enableV21Extensions: true,
      extraWhitelist: new Set([pair.assetMint.toBase58()]),
      lamportsPerAtomByMint: new Map([[pair.assetMint.toBase58(), 100n]]),
    })
    expect(unlocked.some((a) => a.kind === 'rebalance_inventory')).toBe(true)
  })
})
