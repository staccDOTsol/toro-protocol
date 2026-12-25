import fs from 'fs'
import os from 'os'
import path from 'path'
import { describe, expect, test } from 'bun:test'
import { Connection, Keypair, PublicKey, VersionedTransaction } from '@solana/web3.js'
import { getAssociatedTokenAddressSync } from '@solana/spl-token'
import {
  ACCOUNT_DISCRIM,
  EMPIRE_DEFAULT_ORCA_CONFIG,
  IX_DISCRIM,
  POOL_FEE_FLAG_INITIALIZED,
  POOL_FEE_FLAG_PDA_MANAGER,
  TOKEN_2022_PROGRAM_ID,
  TOROSOL_MINT,
  TOROSOL_STAKE_POOL_PROGRAM,
  TORO_PROTOCOL_PROGRAM_ID,
  USDC_MINT,
  WSOL_MINT,
  deriveLaunchedLstPda,
  deriveManagedPairPda,
  deriveWrapVaultPda,
} from '../src/constants.js'
import {
  LAUNCHED_LST_SIZE,
  MANAGED_PAIR_SIZE,
  WRAP_VAULT_SIZE,
  createDiscoveryCache,
  decodeLaunchedLst,
  decodeManagedPair,
  decodeStakePoolState,
  decodeWrapVault,
  discoverProtocolAccounts,
  type DecodedOrcaWhirlpool,
  type DiscoveredProtocolState,
} from '../src/discovery.js'
import {
  MIN_GRAPH_WIDTH_LIQUIDITY,
  MIN_ORACLE_WHIRLPOOL_LIQUIDITY,
  U64_MAX,
  actionPhasePriority,
  computeAuctionMinTokensOut,
  computePdaFloorValueInTorosol,
  computeQuotedMinTorosolOut,
  isOrcaRangeDepositFeasible,
  isT22ActivationPending,
  netDepositCapAfterT22Fee,
  planProfitableCranks,
  rankGraphExpansionCandidates,
  type GraphEdgeCandidate,
} from '../src/planner.js'
import { ProceedsSplitTracker } from '../src/proceeds_split.js'
import {
  ToroKeeperRunner,
  applyHeliusRebateAddress,
  computeTightCuLimit,
  sendTransactionV1,
} from '../src/runner.js'
import { parseCliArgs } from '../src/cli.js'

function writeU128LE(buf: Buffer, val: bigint, offset: number): void {
  const mask64 = (1n << 64n) - 1n
  buf.writeBigUInt64LE(val & mask64, offset)
  buf.writeBigUInt64LE((val >> 64n) & mask64, offset + 8)
}

function makeLaunchedLstV22Buffer(params: {
  mint: PublicKey
  stakePool: PublicKey
  managerFeeAccount: PublicKey
  poolFeeFlags?: number
  solDepositFeeBps?: number
  solWithdrawalFeeBps?: number
  leverMode?: number
  twapLastCrankTs?: bigint
}): Buffer {
  const buf = Buffer.alloc(LAUNCHED_LST_SIZE)
  const [pairPda] = deriveManagedPairPda(params.mint)
  Buffer.from(ACCOUNT_DISCRIM.LaunchedLst).copy(buf, 0)
  params.mint.toBuffer().copy(buf, 8)
  params.stakePool.toBuffer().copy(buf, 40)
  TOROSOL_STAKE_POOL_PROGRAM.toBuffer().copy(buf, 72)
  Keypair.generate().publicKey.toBuffer().copy(buf, 104)
  Keypair.generate().publicKey.toBuffer().copy(buf, 136)
  Keypair.generate().publicKey.toBuffer().copy(buf, 168)
  params.managerFeeAccount.toBuffer().copy(buf, 200)
  TOROSOL_MINT.toBuffer().copy(buf, 232)
  pairPda.toBuffer().copy(buf, 264)
  PublicKey.default.toBuffer().copy(buf, 296) // renounced creator
  buf.writeBigUInt64LE(100_000n, 384) // min_harvest_threshold
  buf.writeBigInt64LE(0n, 392) // last_harvest_ts
  buf.writeBigUInt64LE(1102n, 400) // last_epoch_cranked
  buf.writeUInt32LE(15, 408) // min_crank_cooldown_secs
  buf.writeUInt16LE(200, 412)
  buf.writeUInt16LE(0, 414)
  buf.writeUInt16LE(6000, 416)
  buf.writeUInt16LE(4000, 418)
  buf.writeUInt16LE(300, 420)
  buf.writeUInt8(2, 422) // MostAggro
  buf.writeUInt8(9, 423)
  buf.writeUInt8(252, 424)
  buf.writeUInt8(1, 425) // has_managed_pair
  buf.writeUInt8(0, 426) // transfer_hook_enabled
  buf.writeUInt8(params.poolFeeFlags ?? 0, 427)
  buf.writeUInt16LE(params.solDepositFeeBps ?? 0, 428)
  buf.writeUInt16LE(params.solWithdrawalFeeBps ?? 0, 430)
  buf.writeUInt8(params.leverMode ?? 1, 478) // AutoTwap
  buf.writeBigInt64LE(params.twapLastCrankTs ?? 1_796_090_000n, 560)
  buf.writeUInt32LE(60, 576)
  return buf
}

function makeStakePoolBuffer(params: {
  manager: PublicKey
  totalLamports: bigint
  poolTokenSupply: bigint
  lastUpdateEpoch: bigint
}): Buffer {
  const buf = Buffer.alloc(611)
  buf[0] = 1
  params.manager.toBuffer().copy(buf, 1)
  buf.writeBigUInt64LE(params.totalLamports, 258)
  buf.writeBigUInt64LE(params.poolTokenSupply, 266)
  buf.writeBigUInt64LE(params.lastUpdateEpoch, 274)
  return buf
}

function makeManagedPairForLst(params: {
  assetMint: PublicKey
  backingAccount: PublicKey
  whirlpool: PublicKey
  pairKind?: number
  torosolIsA?: boolean
  tickLower: number
  tickUpper: number
  pendingAddLiqAsset: bigint
  pendingAddLiqTorosol: bigint
  keeperBountyPoolTorosol?: bigint
  twapCount?: number
  twapWindowSecs?: bigint
  twapLastPriceX64?: bigint
  twapLastTimestamp?: bigint
  twapLastSlot?: bigint
  twapObs?: Array<{ timestamp: bigint; slot: bigint; cumPriceX64: bigint }>
  twapHead?: number
}): Buffer {
  const buf = Buffer.alloc(MANAGED_PAIR_SIZE)
  Buffer.from(ACCOUNT_DISCRIM.ManagedPair).copy(buf, 0)

  const obs = params.twapObs ?? []
  for (let i = 0; i < Math.min(16, obs.length); i += 1) {
    const o = obs[i]!
    const off = 8 + i * 64
    buf.writeBigInt64LE(o.timestamp, off)
    buf.writeBigUInt64LE(o.slot, off + 8)
    writeU128LE(buf, o.cumPriceX64, off + 16)
  }
  const sp = params.twapLastPriceX64 ?? (1n << 64n)
  writeU128LE(buf, sp, 1032)
  buf.writeBigInt64LE(params.twapLastTimestamp ?? 1_796_100_000n, 1048)
  buf.writeBigUInt64LE(params.twapLastSlot ?? 476_350_000n, 1056)
  buf.writeUInt8(params.twapHead ?? Math.max(0, obs.length - 1), 1064)
  buf.writeUInt8(params.twapCount ?? obs.length, 1065)

  buf.writeBigInt64LE(params.twapWindowSecs ?? 120n, 1072)
  buf.writeUInt16LE(50, 1080)
  buf.writeUInt8(2, 1094)
  buf.writeUInt16LE(6000, 1104)

  buf.writeBigUInt64LE(params.pendingAddLiqAsset, 1264)
  buf.writeBigUInt64LE(params.pendingAddLiqTorosol, 1272)
  buf.writeBigUInt64LE(1_000n, 1352)
  buf.writeBigInt64LE(30n, 1360)
  buf.writeBigUInt64LE(params.keeperBountyPoolTorosol ?? 0n, 1384)
  buf.writeBigUInt64LE(10_000_000n, 1408)

  buf.writeInt32LE(params.tickLower, 1416)
  buf.writeInt32LE(params.tickUpper, 1420)
  buf.writeInt32LE(256, 1424)
  buf.writeInt32LE(256, 1428)
  buf.writeInt32LE(16, 1432)
  buf.writeInt32LE(0, 1436)
  buf.writeInt32LE(8, 1440)
  buf.writeUInt32LE(0, 1444)

  buf.writeUInt16LE(8, 1448)
  buf.writeUInt16LE(0, 1450)
  buf.writeUInt16LE(50, 1452)
  buf.writeUInt16LE(1000, 1454)
  buf.writeUInt16LE(500, 1456) // maxSpotTwapDevBps
  buf.writeUInt16LE(500, 1458) // inventoryImbalanceBps
  buf.writeUInt16LE(50, 1460) // keeperBountyBps

  params.assetMint.toBuffer().copy(buf, 1464)
  TOROSOL_MINT.toBuffer().copy(buf, 1496)
  params.backingAccount.toBuffer().copy(buf, 1528)
  TOROSOL_STAKE_POOL_PROGRAM.toBuffer().copy(buf, 1560)
  params.whirlpool.toBuffer().copy(buf, 1592)
  EMPIRE_DEFAULT_ORCA_CONFIG.toBuffer().copy(buf, 1624)
  Keypair.generate().publicKey.toBuffer().copy(buf, 1656)
  Keypair.generate().publicKey.toBuffer().copy(buf, 1688)
  Keypair.generate().publicKey.toBuffer().copy(buf, 1720)
  Keypair.generate().publicKey.toBuffer().copy(buf, 1752)
  Keypair.generate().publicKey.toBuffer().copy(buf, 1784)
  Keypair.generate().publicKey.toBuffer().copy(buf, 1816) // pairAssetAta
  Keypair.generate().publicKey.toBuffer().copy(buf, 1848) // pairTorosolAta
  PublicKey.default.toBuffer().copy(buf, 1880)
  PublicKey.default.toBuffer().copy(buf, 1912)
  PublicKey.default.toBuffer().copy(buf, 1944)

  buf.writeUInt8(params.pairKind ?? 0, 1976)
  buf.writeUInt8(params.torosolIsA === false ? 0 : 1, 1977)
  buf.writeUInt8(9, 1978)
  buf.writeUInt8(254, 1979)
  buf.writeUInt8(253, 1980)
  buf.writeUInt8(0, 1981)
  return buf
}

describe('toro-keeper v2.2 ordering, Custom:6020 elimination, Epoch 1104 & CU tightening (#1096)', () => {
  test('Hwcgxbm2 regression: single-sided in-range skips doomed handle_graph (0 Custom:6020), imbalanced two-sided orders rebalance_inventory strictly BEFORE handle_graph', () => {
    const keeper = Keypair.generate().publicKey
    const staccMint = Keypair.generate().publicKey
    const spAddr = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(staccMint)
    const [pairPda] = deriveManagedPairPda(staccMint)
    const mgrFeeAta = Keypair.generate().publicKey
    const wpAddr = Keypair.generate().publicKey

    const lst = decodeLaunchedLst(
      lstPda,
      makeLaunchedLstV22Buffer({
        mint: staccMint,
        stakePool: spAddr,
        managerFeeAccount: mgrFeeAta,
        poolFeeFlags: POOL_FEE_FLAG_INITIALIZED | POOL_FEE_FLAG_PDA_MANAGER,
        solDepositFeeBps: 50,
        solWithdrawalFeeBps: 15,
      }),
    )

    const wpInRange: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 500,
      protocolFeeRate: 2500,
      liquidity: 10_000_000_000n,
      sqrtPrice: 1n << 64n,
      tickCurrentIndex: 0, // strictly inside [-256, +256]
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: TOROSOL_MINT,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: staccMint,
      tokenVaultB: Keypair.generate().publicKey,
    }

    // Exact Hwcgxbm2 scenario: pendingAddLiqAsset = 500k, pendingAddLiqTorosol = 0 (imbalance = 9999bp), in-range
    const singleSidedPair = decodeManagedPair(
      pairPda,
      makeManagedPairForLst({
        assetMint: staccMint,
        backingAccount: spAddr,
        whirlpool: wpAddr,
        tickLower: -256,
        tickUpper: 256,
        pendingAddLiqAsset: 500_000n,
        pendingAddLiqTorosol: 0n,
        twapCount: 3,
      }),
    )
    const stateSingle: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_360_000,
      epoch: 1102,
      unixTimestamp: 1_796_100_200n,
      protocolConfig: null,
      launchedLsts: [lst],
      wrapVaults: [],
      managedPairs: [singleSidedPair],
      whirlpools: new Map([[wpAddr.toBase58(), wpInRange]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map([
        [singleSidedPair.pairAssetAta.toBase58(), { address: singleSidedPair.pairAssetAta, mint: staccMint, owner: pairPda, amount: 500_000n }],
        [singleSidedPair.pairTorosolAta.toBase58(), { address: singleSidedPair.pairTorosolAta, mint: TOROSOL_MINT, owner: pairPda, amount: 0n }],
      ]),
    }

    const singleActions = planProfitableCranks(stateSingle, {
      keeper,
      allowWlMaintenanceCranks: true,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 10_000n,
    })
    expect(singleActions.some((a) => a.kind === 'rebalance_inventory')).toBe(true)
    expect(singleActions.some((a) => a.kind === 'handle_graph')).toBe(false)

    // Two-sided imbalanced in-range (asset=5_000_000, toro=100_000): BOTH fire, rebalance_inventory STRICTLY FIRST!
    for (const bountyPool of [0n, 2_000_000n]) {
      const twoSidedPair = decodeManagedPair(
        pairPda,
        makeManagedPairForLst({
          assetMint: staccMint,
          backingAccount: spAddr,
          whirlpool: wpAddr,
          tickLower: -256,
          tickUpper: 256,
          pendingAddLiqAsset: 5_000_000n,
          pendingAddLiqTorosol: 100_000n,
          keeperBountyPoolTorosol: bountyPool,
          twapCount: 3,
        }),
      )
      const stateBoth: DiscoveredProtocolState = {
        ...stateSingle,
        managedPairs: [twoSidedPair],
        tokenBalances: new Map([
          [twoSidedPair.pairAssetAta.toBase58(), { address: twoSidedPair.pairAssetAta, mint: staccMint, owner: pairPda, amount: 5_000_000n }],
          [twoSidedPair.pairTorosolAta.toBase58(), { address: twoSidedPair.pairTorosolAta, mint: TOROSOL_MINT, owner: pairPda, amount: 100_000n + bountyPool }],
        ]),
      }
      const actionsBoth = planProfitableCranks(stateBoth, {
        keeper,
        allowWlMaintenanceCranks: true,
        estimatedTxFeeLamports: 5_000n,
        minProfitLamports: 10_000n,
      })
      const idxRebal = actionsBoth.findIndex((a) => a.kind === 'rebalance_inventory')
      const idxGraph = actionsBoth.findIndex((a) => a.kind === 'handle_graph')
      expect(idxRebal).toBeGreaterThanOrEqual(0)
      expect(idxGraph).toBeGreaterThanOrEqual(0)
      expect(idxRebal).toBeLessThan(idxGraph)
    }

    // Out-of-range single-sided feasibility check:
    // Above range (tick >= tickUpper) requires token B (stacc) only -> single-sided stacc IS feasible!
    expect(isOrcaRangeDepositFeasible(300, -256, 256, 0n, 500_000n)).toBe(true)
    expect(isOrcaRangeDepositFeasible(300, -256, 256, 500_000n, 0n)).toBe(false)
    // Below range (tick < tickLower) requires token A (toroSOL) only -> single-sided toroSOL IS feasible!
    expect(isOrcaRangeDepositFeasible(-300, -256, 256, 500_000n, 0n)).toBe(true)
    expect(isOrcaRangeDepositFeasible(-300, -256, 256, 0n, 500_000n)).toBe(false)
    // In-range requires BOTH sides!
    expect(isOrcaRangeDepositFeasible(0, -256, 256, 500_000n, 0n)).toBe(false)
    expect(isOrcaRangeDepositFeasible(0, -256, 256, 0n, 500_000n)).toBe(false)
    expect(isOrcaRangeDepositFeasible(0, -256, 256, 1n, 1n)).toBe(true)
    // Strict phase ordering hierarchy
    expect(actionPhasePriority('crank_adaptive_fee')).toBeLessThan(actionPhasePriority('crank_harvest_and_burn'))
    expect(actionPhasePriority('crank_harvest_and_burn')).toBeLessThan(actionPhasePriority('recenter_to_floor'))
    expect(actionPhasePriority('recenter_to_floor')).toBeLessThan(actionPhasePriority('rebalance_inventory'))
    expect(actionPhasePriority('rebalance_inventory')).toBeLessThan(actionPhasePriority('handle_graph'))
    expect(actionPhasePriority('handle_graph')).toBeLessThan(actionPhasePriority('crank_lst_fee_lever'))
  })

  test('Cold WrappedAsset skips rebalance_inventory (0 Custom:6032) and 2-step TWAP warmup avoids mid-window spam', () => {
    const keeper = Keypair.generate().publicKey
    const toroUsdcMint = Keypair.generate().publicKey
    const [wrapPda] = deriveWrapVaultPda(USDC_MINT, 9n)
    const [pairPda] = deriveManagedPairPda(toroUsdcMint)
    const wpAddr = Keypair.generate().publicKey

    const wrapBuf = Buffer.alloc(WRAP_VAULT_SIZE)
    Buffer.from(ACCOUNT_DISCRIM.WrapVault).copy(wrapBuf, 0)
    USDC_MINT.toBuffer().copy(wrapBuf, 8)
    new PublicKey('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA').toBuffer().copy(wrapBuf, 40)
    toroUsdcMint.toBuffer().copy(wrapBuf, 72)
    Keypair.generate().publicKey.toBuffer().copy(wrapBuf, 104)
    Keypair.generate().publicKey.toBuffer().copy(wrapBuf, 136)
    Keypair.generate().publicKey.toBuffer().copy(wrapBuf, 168)
    pairPda.toBuffer().copy(wrapBuf, 264)
    wrapBuf.writeBigUInt64LE(9n, 296)
    wrapBuf.writeUInt8(6, 1730)
    wrapBuf.writeUInt8(1, 1736)
    const vault = decodeWrapVault(wrapPda, wrapBuf)

    const sp1 = 43_000_000_000_000_000_000n
    const sp2 = 47_000_000_000_000_000_000n
    const wp: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 3000,
      protocolFeeRate: 2500,
      liquidity: 1_000_000_000n,
      sqrtPrice: sp2,
      tickCurrentIndex: 0,
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: TOROSOL_MINT,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: toroUsdcMint,
      tokenVaultB: Keypair.generate().publicKey,
    }

    // 1. Cold WrappedAsset (twapCount = 2 < 3) with pendingAddLiqAsset -> MUST skip rebalance_inventory and warm TWAP!
    const coldPair = decodeManagedPair(
      pairPda,
      makeManagedPairForLst({
        assetMint: toroUsdcMint,
        backingAccount: wrapPda,
        whirlpool: wpAddr,
        pairKind: 1,
        tickLower: -256,
        tickUpper: 256,
        pendingAddLiqAsset: 5_000_000n,
        pendingAddLiqTorosol: 0n,
        twapCount: 2,
        twapWindowSecs: 300n,
        twapLastPriceX64: sp2,
        twapLastTimestamp: 1_796_100_000n,
        twapLastSlot: 476_350_000n,
        twapObs: [
          { timestamp: 1_796_099_900n, slot: 476_349_700n, cumPriceX64: 0n },
          { timestamp: 1_796_100_000n, slot: 476_350_000n, cumPriceX64: sp2 * 100n },
        ],
      }),
    )
    const coldActions = planProfitableCranks(
      {
        programId: TORO_PROTOCOL_PROGRAM_ID,
        slot: 476_350_100,
        epoch: 1102,
        unixTimestamp: 1_796_100_030n,
        protocolConfig: null,
        launchedLsts: [],
        wrapVaults: [vault],
        managedPairs: [coldPair],
        whirlpools: new Map([[wpAddr.toBase58(), wp]]),
        whirlpoolsConfigs: new Map(),
        tokenBalances: new Map(),
      },
      { keeper, allowWlMaintenanceCranks: true },
    )
    expect(coldActions.some((a) => a.kind === 'rebalance_inventory')).toBe(false)
    expect(coldActions.some((a) => a.kind === 'crank_adaptive_fee')).toBe(true)

    // 2. Step 2 TWAP warmup anti-spam: count=3, lastPrice already stamped to sp2, cum still stale at sp1, window=300s
    const midWindowPair = decodeManagedPair(
      pairPda,
      makeManagedPairForLst({
        assetMint: toroUsdcMint,
        backingAccount: wrapPda,
        whirlpool: wpAddr,
        pairKind: 1,
        tickLower: -256,
        tickUpper: 256,
        pendingAddLiqAsset: 0n,
        pendingAddLiqTorosol: 0n,
        twapCount: 3,
        twapWindowSecs: 300n,
        twapLastPriceX64: sp2,
        twapLastTimestamp: 1_796_100_000n,
        twapLastSlot: 476_350_000n,
        twapObs: [
          { timestamp: 1_796_099_000n, slot: 476_347_500n, cumPriceX64: 0n },
          { timestamp: 1_796_099_500n, slot: 476_348_750n, cumPriceX64: sp1 * 500n },
          { timestamp: 1_796_100_000n, slot: 476_350_000n, cumPriceX64: sp1 * 1000n },
        ],
      }),
    )
    const baseState: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_350_100,
      epoch: 1102,
      unixTimestamp: 1_796_100_060n, // only +60s < 300s window!
      protocolConfig: null,
      launchedLsts: [],
      wrapVaults: [vault],
      managedPairs: [midWindowPair],
      whirlpools: new Map([[wpAddr.toBase58(), wp]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
    }
    const midActions = planProfitableCranks(baseState, { keeper, allowWlMaintenanceCranks: true })
    expect(midActions.some((a) => a.kind === 'crank_adaptive_fee')).toBe(false)

    // Once full 300s window has elapsed, Step 2 fires cleanly!
    const readyActions = planProfitableCranks(
      { ...baseState, slot: 476_350_800, unixTimestamp: 1_796_100_305n },
      { keeper, allowWlMaintenanceCranks: true },
    )
    expect(readyActions.some((a) => a.kind === 'crank_adaptive_fee')).toBe(true)
  })

  test('v2.2 LaunchedLst decoding, PDA managerFeeAccount SolDeposit auto-burn (disc 2), SetFee tail (disc 5), and supply-drift resync (disc 50)', () => {
    const keeper = Keypair.generate().publicKey
    const lstMint = Keypair.generate().publicKey
    const spAddr = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const lstFeeAta = getAssociatedTokenAddressSync(lstMint, lstPda, true, TOKEN_2022_PROGRAM_ID)
    const pdaMgrFeeAta = Keypair.generate().publicKey // distinct PDA-owned manager_fee_account

    const lst = decodeLaunchedLst(
      lstPda,
      makeLaunchedLstV22Buffer({
        mint: lstMint,
        stakePool: spAddr,
        managerFeeAccount: pdaMgrFeeAta,
        poolFeeFlags: POOL_FEE_FLAG_INITIALIZED | POOL_FEE_FLAG_PDA_MANAGER,
        solDepositFeeBps: 50,
        solWithdrawalFeeBps: 15,
        leverMode: 1,
        twapLastCrankTs: 1_796_090_000n,
      }),
    )
    expect(lst.poolFeeFlags).toBe(POOL_FEE_FLAG_INITIALIZED | POOL_FEE_FLAG_PDA_MANAGER)
    expect(lst.solDepositFeeBps).toBe(50)
    expect(lst.solWithdrawalFeeBps).toBe(15)

    const spState = decodeStakePoolState(
      spAddr,
      TOROSOL_STAKE_POOL_PROGRAM,
      makeStakePoolBuffer({
        manager: lstPda,
        totalLamports: 1_050_000_000n,
        poolTokenSupply: 1_000_500_000n, // +500k supply drift above mintSupply 1_000_000_000n
        lastUpdateEpoch: 1102n,
      }),
    )
    expect(spState.manager?.equals(lstPda)).toBe(true)

    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_360_000,
      epoch: 1102,
      unixTimestamp: 1_796_100_000n,
      protocolConfig: null,
      launchedLsts: [lst],
      wrapVaults: [],
      managedPairs: [],
      whirlpools: new Map(),
      whirlpoolsConfigs: new Map(),
      stakePoolStates: new Map([[spAddr.toBase58(), spState]]),
      tokenBalances: new Map([
        [lstFeeAta.toBase58(), { address: lstFeeAta, mint: lstMint, owner: lstPda, amount: 0n }],
        // Pure SolDeposit mint fees sitting in PDA-owned manager_fee_account (0 T22 withheld!)
        [pdaMgrFeeAta.toBase58(), { address: pdaMgrFeeAta, mint: lstMint, owner: lstPda, amount: 423_821n }],
      ]),
      withheldByMint: new Map([
        [
          lstMint.toBase58(),
          {
            mint: lstMint,
            decimals: 9,
            supply: 1_000_000_000n,
            transferFeeBps: 200,
            activeFeeBps: 200,
            scheduledFeeBps: 200,
            newerEpoch: 1102n,
            mintWithheld: 0n,
            sourceAccounts: [],
            totalHarvestable: 0n,
          },
        ],
      ]),
    }

    const actions = planProfitableCranks(state, {
      keeper,
      allowWlMaintenanceCranks: true,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 10_000n,
    })

    // 1. disc 2 fires on PDA-owned managerFeeAccount SolDeposit fees even when T22 withheld === 0!
    const harvest = actions.find((a) => a.kind === 'crank_harvest_and_burn')
    expect(harvest).toBeDefined()
    expect(harvest!.harvestableValueLamports).toBe(423_821n)
    expect(harvest!.description).toContain('SolDeposit mgrFee')

    // 2. disc 5 appends v2.2 [stakePoolProgram, stakePool(mut)] + carries pre-v2.2 fallback!
    const lever = actions.find((a) => a.kind === 'crank_lst_fee_lever')
    expect(lever).toBeDefined()
    const leverKeys = lever!.instructions[0]!.keys
    expect(leverKeys[leverKeys.length - 2]!.pubkey.equals(TOROSOL_STAKE_POOL_PROGRAM)).toBe(true)
    expect(leverKeys[leverKeys.length - 1]!.pubkey.equals(spAddr)).toBe(true)
    expect(leverKeys[leverKeys.length - 1]!.isWritable).toBe(true)
    expect(lever!.v20FallbackInstructions?.length).toBe(1)
    expect(lever!.v20FallbackInstructions![0]!.keys.length).toBe(leverKeys.length - 2)

    // 3. disc 50 fires to resync post-burn StakePool supply drift even in same epoch 1102!
    const epochSync = actions.find((a) => a.kind === 'crank_epoch_stake_pool')
    expect(epochSync).toBeDefined()
    expect(epochSync!.description).toContain('supply drift')
  })

  test('Epoch 1104 computeAuctionMinTokensOut never exceeds exact net-of-T22-ceiling-fee across 0..1000bp & computeTightCuLimit preserves headroom', () => {
    for (const feeBps of [0, 150, 200, 300, 375, 386, 500, 750, 1000]) {
      for (const bal of [1n, 2n, 10n, 50n, 101n, 201n, 10_000n, 10_000_000n]) {
        const minOut = computeAuctionMinTokensOut(bal, feeBps)
        const exactCeilFee = (bal * BigInt(feeBps) + 9_999n) / 10_000n
        const exactNet = bal > exactCeilFee ? bal - exactCeilFee : 0n
        expect(minOut).toBeGreaterThanOrEqual(1n)
        if (exactNet >= 1n) {
          expect(minOut).toBeLessThanOrEqual(exactNet)
        }
      }
    }

    // Tight CU calculation: 1.25x + 10k clamped to [25k, maxCu]
    expect(computeTightCuLimit(110_000, 400_000)).toBe(147_500)
    expect(computeTightCuLimit(22_000, 600_000)).toBe(37_500)
    expect(computeTightCuLimit(5_000, 400_000)).toBe(25_000)
    expect(computeTightCuLimit(390_000, 400_000)).toBe(400_000)
    expect(computeTightCuLimit(0, 400_000)).toBe(400_000)
  })

  test('ProceedsSplitTracker recovers cleanly on confirmTransaction timeout when getSignatureStatuses confirms landed tx (zero double-send)', async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'toro-keeper-confirm-recover-'))
    try {
      const statePath = path.join(tmpDir, 'program_keeper_split.json')
      const signer = Keypair.generate()
      const recipient = Keypair.generate().publicKey
      const tracker = new ProceedsSplitTracker({ recipient, bps: 100, minUsd: 1.1, statePath })
      tracker.accrueCrankSplit({
        signature: 'sig-accrue-timeout-1',
        kind: 'crank_harvest_and_burn',
        targetAccount: Keypair.generate().publicKey.toBase58(),
        grossLamports: 2_000_000_000n, // 0.02 SOL split pending (>= $1.10 @ $80)
      })
      expect(tracker.getPendingLamports()).toBe(20_000_000n)

      let getBalCalls = 0
      const mockConn = {
        async getBalance() {
          getBalCalls += 1
          return getBalCalls % 2 === 1 ? 400_000_000 : 1_000_000
        },
        async getLatestBlockhash() {
          return { blockhash: Keypair.generate().publicKey.toBase58(), lastValidBlockHeight: 500_000_000 }
        },
        async simulateTransaction(vtx: VersionedTransaction) {
          const ixs = vtx.message.compiledInstructions
          const transferLam = Buffer.from(ixs[ixs.length - 1]!.data).readBigUInt64LE(4)
          return {
            value: {
              err: null,
              unitsConsumed: 3_450,
              accounts: [
                { lamports: Number(400_000_000n - transferLam - 5_060n), data: ['', 'base64'] },
                { lamports: Number(1_000_000n + transferLam), data: ['', 'base64'] },
              ],
            },
          }
        },
        async sendRawTransaction() {
          return '5TimeoutButLandedSig1111111111111111111111111111111111111'
        },
        async confirmTransaction() {
          throw new Error('TransactionExpiredTimeoutError: confirm timed out')
        },
        async getSignatureStatuses() {
          return { value: [{ err: null, confirmationStatus: 'confirmed' }] }
        },
      } as unknown as Connection

      const res = await tracker.maybeFlush({
        connection: mockConn,
        signer,
        floorSol: 0.25,
        solUsd: 80,
        execute: true,
      })
      expect(res.action).toBe('flushed_live')
      expect(res.broadcast).toBe(true)
      expect(res.signature).toBe('5TimeoutButLandedSig1111111111111111111111111111111111111')
      expect(res.pendingAfterLamports).toBe(0n)
      expect(tracker.getPendingLamports()).toBe(0n)
      expect(tracker.getState().totalSentLamports).toBe('20000000')
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true })
    }
  })

  test('#1130 P0: Epoch 1104 T22 activation-epoch starvation guard skips disc 5 & disc 16 while epoch < newerEpoch and unlocks at epoch >= newerEpoch', () => {
    const keeper = Keypair.generate().publicKey
    const lstMint = Keypair.generate().publicKey
    const wrapMint = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const spAddr = Keypair.generate().publicKey
    const mgrFeeAta = Keypair.generate().publicKey
    const lst = decodeLaunchedLst(
      lstPda,
      makeLaunchedLstV22Buffer({
        mint: lstMint,
        stakePool: spAddr,
        managerFeeAccount: mgrFeeAta,
        poolFeeFlags: POOL_FEE_FLAG_PDA_MANAGER | POOL_FEE_FLAG_INITIALIZED,
        leverMode: 1,
        twapLastCrankTs: 1_796_000_000n,
      }),
    )

    const [wrapPda] = deriveWrapVaultPda(USDC_MINT, 1n)
    const wrapBuf = Buffer.alloc(WRAP_VAULT_SIZE)
    Buffer.from(ACCOUNT_DISCRIM.WrapVault).copy(wrapBuf, 0)
    USDC_MINT.toBuffer().copy(wrapBuf, 8)
    TOKEN_2022_PROGRAM_ID.toBuffer().copy(wrapBuf, 40)
    wrapMint.toBuffer().copy(wrapBuf, 72)
    Keypair.generate().publicKey.toBuffer().copy(wrapBuf, 104)
    Keypair.generate().publicKey.toBuffer().copy(wrapBuf, 136)
    Keypair.generate().publicKey.toBuffer().copy(wrapBuf, 168)
    wrapBuf.writeBigUInt64LE(1n, 296) // vaultId = 1
    wrapBuf.writeUInt8(6, 1730)
    wrapBuf.writeUInt8(1, 1736)
    wrapBuf.writeUInt8(1, 569) // transfer_fee_lever.mode = AutoTwap (offset 528 + 41 = 569)
    const vault = decodeWrapVault(wrapPda, wrapBuf)
    vault.transferFeeLeverMode = 1
    vault.twapLastCrankTs = 1_796_000_000n
    vault.twapMinObsSpacingSecs = 60

    expect(isT22ActivationPending(1104n, 1102)).toBe(true)
    expect(isT22ActivationPending(1104n, 1103)).toBe(true)
    expect(isT22ActivationPending(1104n, 1104)).toBe(false)
    expect(isT22ActivationPending(undefined, 1103)).toBe(false)

    const mkState = (epoch: number): DiscoveredProtocolState => ({
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_390_000,
      epoch,
      unixTimestamp: 1_796_010_000n,
      protocolConfig: null,
      launchedLsts: [lst],
      wrapVaults: [vault],
      managedPairs: [],
      whirlpools: new Map(),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
      stakePoolOwners: new Map([[spAddr.toBase58(), TOROSOL_STAKE_POOL_PROGRAM]]),
      withheldByMint: new Map([
        [
          lstMint.toBase58(),
          {
            mint: lstMint,
            decimals: 9,
            supply: 1_000_000_000n,
            transferFeeBps: 200,
            activeFeeBps: epoch >= 1104 ? 386 : 200,
            activeMaxFee: U64_MAX,
            scheduledFeeBps: 386,
            newerEpoch: 1104n,
            mintWithheld: 0n,
            sourceAccounts: [],
            totalHarvestable: 0n,
          },
        ],
        [
          wrapMint.toBase58(),
          {
            mint: wrapMint,
            decimals: 6,
            supply: 1_000_000n,
            transferFeeBps: 300,
            activeFeeBps: epoch >= 1104 ? 150 : 300,
            activeMaxFee: U64_MAX,
            scheduledFeeBps: 150,
            newerEpoch: 1104n,
            mintWithheld: 0n,
            sourceAccounts: [],
            totalHarvestable: 0n,
          },
        ],
      ]),
    })

    // Epoch 1103 (< 1104): MUST skip BOTH disc 5 & disc 16 so SetTransferFee cannot push newer_epoch 1104 -> 1105!
    const ep1103Actions = planProfitableCranks(mkState(1103), {
      keeper,
      allowWlMaintenanceCranks: true,
    })
    expect(ep1103Actions.some((a) => a.kind === 'crank_lst_fee_lever')).toBe(false)
    expect(ep1103Actions.some((a) => a.kind === 'crank_wrap_fee_levers')).toBe(false)

    // Epoch 1104 (>= 1104): scheduled fees activated; BOTH disc 5 & disc 16 unlock cleanly!
    const ep1104Actions = planProfitableCranks(mkState(1104), {
      keeper,
      allowWlMaintenanceCranks: true,
    })
    expect(ep1104Actions.some((a) => a.kind === 'crank_lst_fee_lever')).toBe(true)
    expect(ep1104Actions.some((a) => a.kind === 'crank_wrap_fee_levers')).toBe(true)
  })

  test('#1130 P1: netDepositCapAfterT22Fee blocks live mainnet dust (pendingToro=2,3), normalizes 6-dec surplus, and defaults OOR pairs to disc 23 recenter_to_floor', () => {
    // Exact dust boundary: for ANY gross in {1, 2, 3} with feeBps >= 1 & maxFee >= 1 -> net === 0n!
    for (const bps of [1, 150, 200, 386, 450, 500, 5000]) {
      expect(netDepositCapAfterT22Fee(0n, bps, U64_MAX)).toBe(0n)
      expect(netDepositCapAfterT22Fee(1n, bps, U64_MAX)).toBe(0n)
      expect(netDepositCapAfterT22Fee(2n, bps, U64_MAX)).toBe(0n)
      expect(netDepositCapAfterT22Fee(3n, bps, U64_MAX)).toBe(0n)
      expect(netDepositCapAfterT22Fee(4n, bps, U64_MAX)).toBe(bps <= 2500 ? 1n : 0n)
    }
    // 0bp fee passes gross through intact
    expect(netDepositCapAfterT22Fee(3n, 0, U64_MAX)).toBe(3n)

    // 6-dec toroUSDC normalization matching liq_manager.rs:2352:
    // Suppose 1 toroSOL (1e9) = 180 USDC (180e6) -> price B/A = 0.18 -> sqrtPrice = sqrt(0.18) * 2^64
    const sp180UsdcPerToro = BigInt(Math.floor(Math.sqrt(0.18) * 2 ** 32)) << 32n
    // 180_000_000 (180 toroUSDC, 6-dec) converts to ~1_000_000_000 (1.0 toroSOL, 9-dec), NOT raw 180_000_000!
    const normToro = computePdaFloorValueInTorosol(180_000_000n, 0n, sp180UsdcPerToro, true)
    expect(normToro).toBeGreaterThan(999_000_000n)
    expect(normToro).toBeLessThan(1_001_000_000n)

    const keeper = Keypair.generate().publicKey
    const staccMint = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(staccMint)
    const spAddr = Keypair.generate().publicKey
    const lst = decodeLaunchedLst(
      lstPda,
      makeLaunchedLstV22Buffer({ mint: staccMint, stakePool: spAddr, managerFeeAccount: Keypair.generate().publicKey }),
    )
    const [pairPda] = deriveManagedPairPda(staccMint)
    const wpAddr = Keypair.generate().publicKey
    const wp: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 200,
      protocolFeeRate: 2500,
      liquidity: 50_000_000n,
      sqrtPrice: 1n << 64n,
      tickCurrentIndex: 0,
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: TOROSOL_MINT,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: staccMint,
      tokenVaultB: Keypair.generate().publicKey,
    }

    // Live mainnet stacc/ARpP8t dust: pendingAddLiqAsset = 500_000, pendingAddLiqTorosol = 3 (netToro = 0n!)
    const dustPair = decodeManagedPair(
      pairPda,
      makeManagedPairForLst({
        assetMint: staccMint,
        whirlpool: wpAddr,
        pairKind: 0,
        backingAccount: spAddr,
        tickLower: -1024,
        tickUpper: 1024,
        pendingAddLiqAsset: 500_000n,
        pendingAddLiqTorosol: 3n,
      }),
    )
    const dustActions = planProfitableCranks(
      {
        programId: TORO_PROTOCOL_PROGRAM_ID,
        slot: 476_390_000,
        epoch: 1102,
        unixTimestamp: 1_796_010_000n,
        protocolConfig: null,
        launchedLsts: [lst],
        wrapVaults: [],
        managedPairs: [dustPair],
        whirlpools: new Map([[wpAddr.toBase58(), wp]]),
        whirlpoolsConfigs: new Map(),
        tokenBalances: new Map([
          [dustPair.pairAssetAta.toBase58(), { address: dustPair.pairAssetAta, mint: staccMint, owner: pairPda, amount: 500_000n }],
          [dustPair.pairTorosolAta.toBase58(), { address: dustPair.pairTorosolAta, mint: TOROSOL_MINT, owner: pairPda, amount: 3n }],
        ]),
        stakePoolOwners: new Map([[spAddr.toBase58(), TOROSOL_STAKE_POOL_PROGRAM]]),
      },
      { keeper, allowWlMaintenanceCranks: true },
    )
    expect(dustActions.some((a) => a.kind === 'handle_graph')).toBe(false)
    expect(dustActions.some((a) => a.kind === 'rebalance_inventory')).toBe(true)

    // Mild OOR drift (not deep drift) MUST default to safe disc 23 recenter_to_floor, NEVER disc 22 rebalance_range!
    const mildOorWp: DecodedOrcaWhirlpool = { ...wp, tickCurrentIndex: -1_040 } // just 16 ticks outside [-1024, 1024]
    const mildOorPair = decodeManagedPair(
      pairPda,
      makeManagedPairForLst({
        assetMint: staccMint,
        whirlpool: wpAddr,
        pairKind: 0,
        backingAccount: spAddr,
        tickLower: -1024,
        tickUpper: 1024,
        pendingAddLiqAsset: 0n,
        pendingAddLiqTorosol: 0n,
      }),
    )
    mildOorPair.flags = 9 // PAIR_FLAG_FLOOR_HARD_BOUND
    mildOorPair.lastFloorTick = -1_040
    const oorActions = planProfitableCranks(
      {
        programId: TORO_PROTOCOL_PROGRAM_ID,
        slot: 476_390_000,
        epoch: 1102,
        unixTimestamp: 1_796_010_000n,
        protocolConfig: null,
        launchedLsts: [lst],
        wrapVaults: [],
        managedPairs: [mildOorPair],
        whirlpools: new Map([[wpAddr.toBase58(), mildOorWp]]),
        whirlpoolsConfigs: new Map(),
        tokenBalances: new Map(),
        stakePoolOwners: new Map([[spAddr.toBase58(), TOROSOL_STAKE_POOL_PROGRAM]]),
      },
      { keeper, allowWlMaintenanceCranks: true },
    )
    expect(oorActions.some((a) => a.kind === 'recenter_to_floor')).toBe(true)
    expect(oorActions.some((a) => a.kind === 'rebalance_range')).toBe(false)
  })

  test('#1132 W3 + #1144 #4: discs 14, 22, 23, 24 report 0 bounty (never fire in +EV mode) and discs 28 & 29 pass quoted minTorosolOut > 1n', () => {
    const keeper = Keypair.generate().publicKey
    const lstMint = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const spAddr = Keypair.generate().publicKey
    const lst = decodeLaunchedLst(
      lstPda,
      makeLaunchedLstV22Buffer({ mint: lstMint, stakePool: spAddr, managerFeeAccount: Keypair.generate().publicKey }),
    )
    const [pairPda] = deriveManagedPairPda(lstMint)
    const wpAddr = Keypair.generate().publicKey
    const wp: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 200,
      protocolFeeRate: 2500,
      liquidity: 50_000_000n,
      sqrtPrice: 1n << 64n,
      tickCurrentIndex: -1_200,
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: TOROSOL_MINT,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: lstMint,
      tokenVaultB: Keypair.generate().publicKey,
    }
    const pair = decodeManagedPair(
      pairPda,
      makeManagedPairForLst({
        assetMint: lstMint,
        whirlpool: wpAddr,
        pairKind: 0,
        backingAccount: spAddr,
        tickLower: -1024,
        tickUpper: 1024,
        pendingAddLiqAsset: 10_000_000n,
        pendingAddLiqTorosol: 0n,
        keeperBountyPoolTorosol: 50_000_000n, // huge bounty pool MUST NOT trick discs 22/23/24 into +EV!
        twapCount: 2, // cold TWAP triggers disc 24 in operator mode
      }),
    )
    pair.flags = 9
    pair.lastFloorTick = -1_200
    pair.pendingProtocolSinkAsset = 5_000_000n

    // wSOL WrapVault with large treasury (disc 14 pays 0 caller bounty on-chain!)
    const wsolWrapMint = Keypair.generate().publicKey
    const [wsolWrapPda] = deriveWrapVaultPda(WSOL_MINT, 1n)
    const wsolBuf = Buffer.alloc(WRAP_VAULT_SIZE)
    Buffer.from(ACCOUNT_DISCRIM.WrapVault).copy(wsolBuf, 0)
    WSOL_MINT.toBuffer().copy(wsolBuf, 8)
    TOKEN_2022_PROGRAM_ID.toBuffer().copy(wsolBuf, 40)
    wsolWrapMint.toBuffer().copy(wsolBuf, 72)
    Keypair.generate().publicKey.toBuffer().copy(wsolBuf, 104)
    Keypair.generate().publicKey.toBuffer().copy(wsolBuf, 136)
    const wsolTreasury = Keypair.generate().publicKey
    wsolTreasury.toBuffer().copy(wsolBuf, 168)
    wsolBuf.writeBigUInt64LE(1n, 296) // vaultId = 1
    wsolBuf.writeUInt8(9, 1730)
    wsolBuf.writeUInt8(1, 1736)
    wsolBuf.writeUInt16LE(150, 1722) // crankTipBps
    const wsolVault = decodeWrapVault(wsolWrapPda, wsolBuf)

    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_390_000,
      epoch: 1102,
      unixTimestamp: 1_796_101_000n,
      protocolConfig: null,
      launchedLsts: [lst],
      wrapVaults: [wsolVault],
      managedPairs: [pair],
      whirlpools: new Map([[wpAddr.toBase58(), wp]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map([
        [wsolTreasury.toBase58(), { address: wsolTreasury, mint: WSOL_MINT, owner: wsolWrapPda, amount: 500_000_000n }],
      ]),
      stakePoolOwners: new Map([[spAddr.toBase58(), TOROSOL_STAKE_POOL_PROGRAM]]),
    }

    // Strict external +EV mode (allowWlMaintenanceCranks: false): discs 14, 22, 23, 24 MUST NOT fire!
    const evOnly = planProfitableCranks(state, { keeper, allowWlMaintenanceCranks: false })
    for (const phantomKind of [
      'flush_wsol_protocol_fees',
      'rebalance_range',
      'recenter_to_floor',
      'crank_adaptive_fee',
    ] as const) {
      expect(evOnly.some((a) => a.kind === phantomKind)).toBe(false)
    }

    // Operator maintenance mode: all 0-bounty maintenance actions report expectedBountyLamports === 0n & isMaintenance === true
    const opActions = planProfitableCranks(state, { keeper, allowWlMaintenanceCranks: true })
    for (const k of ['flush_wsol_protocol_fees', 'recenter_to_floor', 'crank_adaptive_fee'] as const) {
      const act = opActions.find((a) => a.kind === k)
      expect(act).toBeDefined()
      expect(act!.profitability.expectedBountyLamports).toBe(0n)
      expect(act!.isMaintenance).toBe(true)
    }

    // Quoted minTorosolOut > 1n on disc 28 flush_protocol_sink & disc 29 StakePoolLst rebalance_inventory
    const sinkAct = opActions.find((a) => a.kind === 'flush_protocol_sink')!
    expect(sinkAct).toBeDefined()
    const sinkMinOut = sinkAct.instructions[0]!.data.readBigUInt64LE(1)
    expect(sinkMinOut).toBeGreaterThan(4_000_000n)
    expect(sinkMinOut).toBeLessThan(5_000_000n)

    const rebalAct = opActions.find((a) => a.kind === 'rebalance_inventory')!
    expect(rebalAct).toBeDefined()
    const rebalMinOut = rebalAct.instructions[0]!.data.readBigUInt64LE(1)
    expect(rebalMinOut).toBeGreaterThan(4_000_000n)
    expect(rebalMinOut).toBeLessThan(5_000_000n)
    expect(computeQuotedMinTorosolOut(1_000_000n, 1n << 64n, true, 1_000)).toBe(900_000n)
  })

  test('#1133 Section 1.1: DiscoveryCache cuts warm-cycle RPCs -90% (0 GPAs, 0 getEpochInfo, 0 getBlockTime, 0 getTokenAccountsByOwner, 0 getBalance) & runner pre-filters quarantined actions before blockhash', async () => {
    const keeperKp = Keypair.generate()
    const lstMint = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const spAddr = Keypair.generate().publicKey
    const lstBuf = makeLaunchedLstV22Buffer({
      mint: lstMint,
      stakePool: spAddr,
      managerFeeAccount: Keypair.generate().publicKey,
    })
    const [pairPda] = deriveManagedPairPda(lstMint)
    const wpAddr = Keypair.generate().publicKey
    const pairBuf = makeManagedPairForLst({
      assetMint: lstMint,
      whirlpool: wpAddr,
      pairKind: 0,
      backingAccount: spAddr,
      tickLower: -1024,
      tickUpper: 1024,
      pendingAddLiqAsset: 0n,
      pendingAddLiqTorosol: 0n,
    })

    const rpcCounts = {
      programGpa: 0,
      t22Gpa: 0,
      getEpochInfo: 0,
      getBlockTime: 0,
      getMinRent: 0,
      getMulti: 0,
      getTokenAccsByOwner: 0,
      getAccountInfo: 0,
      getBalance: 0,
      getLatestBlockhash: 0,
    }
    let currentSlot = 476_400_000

    const mockConn = {
      async getProgramAccounts(prog: PublicKey) {
        if (prog.equals(TORO_PROTOCOL_PROGRAM_ID)) {
          rpcCounts.programGpa += 1
          return [
            { pubkey: lstPda, account: { data: lstBuf, owner: TORO_PROTOCOL_PROGRAM_ID, lamports: 1_000_000 } },
            { pubkey: pairPda, account: { data: pairBuf, owner: TORO_PROTOCOL_PROGRAM_ID, lamports: 1_000_000 } },
          ]
        }
        rpcCounts.t22Gpa += 1
        return []
      },
      async getEpochInfo() {
        rpcCounts.getEpochInfo += 1
        return { epoch: 1102, absoluteSlot: currentSlot }
      },
      async getBlockTime() {
        rpcCounts.getBlockTime += 1
        return 1_796_020_000
      },
      async getMinimumBalanceForRentExemption() {
        rpcCounts.getMinRent += 1
        return 890_880
      },
      async getMultipleAccountsInfoAndContext(keys: PublicKey[]) {
        rpcCounts.getMulti += 1
        return {
          context: { slot: currentSlot },
          value: keys.map((k) => {
            if (k.equals(lstPda)) return { owner: TORO_PROTOCOL_PROGRAM_ID, data: lstBuf, lamports: 1_000_000 }
            if (k.equals(pairPda)) return { owner: TORO_PROTOCOL_PROGRAM_ID, data: pairBuf, lamports: 1_000_000 }
            if (k.equals(keeperKp.publicKey)) return { owner: PublicKey.default, data: Buffer.alloc(0), lamports: 500_000_000 }
            return null
          }),
        }
      },
      async getMultipleAccountsInfo(keys: PublicKey[]) {
        rpcCounts.getMulti += 1
        return keys.map(() => null)
      },
      async getTokenAccountsByOwner() {
        rpcCounts.getTokenAccsByOwner += 1
        return { value: [] }
      },
      async getAccountInfo() {
        rpcCounts.getAccountInfo += 1
        return null
      },
      async getBalance() {
        rpcCounts.getBalance += 1
        return 500_000_000
      },
      async getLatestBlockhash() {
        rpcCounts.getLatestBlockhash += 1
        return { blockhash: Keypair.generate().publicKey.toBase58(), lastValidBlockHeight: 500_000_000 }
      },
    } as unknown as Connection

    const cache = createDiscoveryCache()
    const t0 = 1_796_020_000_000

    // Cold cycle: ONLY 1 merged toroWtvp GPA (down from 4!), 0 getAccountInfo(mint), 0 getBlockTime
    const s1 = await discoverProtocolAccounts(mockConn, TORO_PROTOCOL_PROGRAM_ID, {
      keeper: keeperKp.publicKey,
      cache,
      nowMs: t0,
    })
    expect(s1.launchedLsts.length).toBe(1)
    expect(s1.managedPairs.length).toBe(1)
    expect(s1.keeperBalanceLamports).toBe(500_000_000n)
    expect(rpcCounts.programGpa).toBe(1)
    expect(rpcCounts.t22Gpa).toBe(1)
    expect(rpcCounts.getEpochInfo).toBe(1)
    expect(rpcCounts.getMinRent).toBe(1)
    expect(rpcCounts.getBlockTime).toBe(0)
    expect(rpcCounts.getAccountInfo).toBe(0)
    expect(rpcCounts.getTokenAccsByOwner).toBe(2)

    // Warm cycle (+8s): 0 GPAs, 0 T22 GPAs, 0 getEpochInfo, 0 getMinRent, 0 getTokenAccsByOwner, 0 getBalance, LIVE context.slot!
    currentSlot = 476_400_020
    const s2 = await discoverProtocolAccounts(mockConn, TORO_PROTOCOL_PROGRAM_ID, {
      keeper: keeperKp.publicKey,
      cache,
      nowMs: t0 + 8_000,
    })
    expect(s2.slot).toBe(476_400_020)
    expect(s2.keeperBalanceLamports).toBe(500_000_000n)
    expect(rpcCounts.programGpa).toBe(1)
    expect(rpcCounts.t22Gpa).toBe(1)
    expect(rpcCounts.getEpochInfo).toBe(1)
    expect(rpcCounts.getMinRent).toBe(1)
    expect(rpcCounts.getTokenAccsByOwner).toBe(2)
    expect(rpcCounts.getBalance).toBe(0)

    // Invalidating withheld mint forces next cycle to refresh ONLY T22 withheld GPA (program GPA & edges stay cached!)
    cache.invalidateWithheldMint(lstMint.toBase58())
    await discoverProtocolAccounts(mockConn, TORO_PROTOCOL_PROGRAM_ID, {
      keeper: keeperKp.publicKey,
      cache,
      nowMs: t0 + 16_000,
    })
    expect(rpcCounts.t22Gpa).toBe(2)
    expect(rpcCounts.programGpa).toBe(1)
    expect(rpcCounts.getTokenAccsByOwner).toBe(2)

    // Runner pre-filters quarantined actions BEFORE ATA lookup & getLatestBlockhash (0 wasted RPCs!)
    const runner = new ToroKeeperRunner({
      rpcUrl: 'http://127.0.0.1:1',
      keypair: keeperKp,
      execute: false,
      allowWlMaintenanceCranks: true,
      logger: () => {},
    })
    ;(runner as unknown as { connection: Connection }).connection = mockConn
    // No price request: this test needs no network.
    ;(runner as unknown as { lastPriceFetchMs: number }).lastPriceFetchMs = Date.now()
    const qMap = (runner as unknown as { simQuarantineUntilMs: Map<string, number> }).simQuarantineUntilMs
    const wpObj: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 200,
      protocolFeeRate: 2500,
      liquidity: 50_000_000n,
      sqrtPrice: 1n << 64n,
      tickCurrentIndex: 0,
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: TOROSOL_MINT,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: lstMint,
      tokenVaultB: Keypair.generate().publicKey,
    }
    const qPair = decodeManagedPair(
      pairPda,
      makeManagedPairForLst({
        assetMint: lstMint,
        whirlpool: wpAddr,
        pairKind: 0,
        backingAccount: spAddr,
        tickLower: -1024,
        tickUpper: 1024,
        pendingAddLiqAsset: 500_000n,
        pendingAddLiqTorosol: 0n,
      }),
    )
    qMap.set(`rebalance_inventory:${pairPda.toBase58()}`, Date.now() + 60_000)
    const multiBefore = rpcCounts.getMulti
    const res = await runner.runOnce({
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_400_020,
      epoch: 1102,
      unixTimestamp: 1_796_020_020n,
      protocolConfig: null,
      launchedLsts: [decodeLaunchedLst(lstPda, lstBuf)],
      wrapVaults: [],
      managedPairs: [qPair],
      whirlpools: new Map([[wpAddr.toBase58(), wpObj]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
      stakePoolOwners: new Map([[spAddr.toBase58(), TOROSOL_STAKE_POOL_PROGRAM]]),
      keeperBalanceLamports: 500_000_000n,
    })
    expect(res.plannedCount).toBe(1)
    expect(res.reports.length).toBe(0)
    expect(rpcCounts.getLatestBlockhash).toBe(0)
    expect(rpcCounts.getMulti).toBe(multiBefore)
    expect(rpcCounts.getBalance).toBe(0)
  })

  test('#1144 #7: ProceedsSplitTracker persists pendingFlushTx across restarts, blocks double-send while in-flight, and respects lockfile', async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'toro-keeper-split-inflight-'))
    try {
      const statePath = path.join(tmpDir, 'program_keeper_split.json')
      const signer = Keypair.generate()
      const recipient = Keypair.generate().publicKey
      const tracker1 = new ProceedsSplitTracker({ recipient, bps: 100, minUsd: 1.1, statePath })
      tracker1.accrueCrankSplit({
        signature: 'sig-accrue-inflight-1',
        kind: 'crank_harvest_and_burn',
        targetAccount: Keypair.generate().publicKey.toBase58(),
        grossLamports: 2_000_000_000n,
      })

      let sendCount = 0
      let sigStatus: { err: null; confirmationStatus: 'confirmed' } | null = null
      let blockHeight = 499_999_900
      let getBalCalls = 0
      const mockConn = {
        async getBalance() {
          getBalCalls += 1
          return getBalCalls % 2 === 1 ? 400_000_000 : 1_000_000
        },
        async getLatestBlockhash() {
          return { blockhash: Keypair.generate().publicKey.toBase58(), lastValidBlockHeight: 500_000_000 }
        },
        async getBlockHeight() {
          return blockHeight
        },
        async simulateTransaction(vtx: VersionedTransaction) {
          const ixs = vtx.message.compiledInstructions
          const transferLam = Buffer.from(ixs[ixs.length - 1]!.data).readBigUInt64LE(4)
          return {
            value: {
              err: null,
              unitsConsumed: 3_450,
              accounts: [
                { lamports: Number(400_000_000n - transferLam - 5_060n), data: ['', 'base64'] },
                { lamports: Number(1_000_000n + transferLam), data: ['', 'base64'] },
              ],
            },
          }
        },
        async sendRawTransaction() {
          sendCount += 1
          return '5InFlightPendingSig111111111111111111111111111111111111111'
        },
        async confirmTransaction() {
          throw new Error('confirm timeout')
        },
        async getSignatureStatuses() {
          return { value: [sigStatus] }
        },
      } as unknown as Connection

      // 1. Send succeeds, confirm times out, status still null -> pendingFlushTx persisted on disk!
      const r1 = await tracker1.maybeFlush({ connection: mockConn, signer, floorSol: 0.25, solUsd: 80, execute: true })
      expect(r1.action).toBe('send_failed')
      expect(sendCount).toBe(1)

      // 2. Fresh process restart sees pendingFlushTx still in-flight (blockHeight <= 500M) -> ZERO second send!
      const tracker2 = new ProceedsSplitTracker({ recipient, bps: 100, minUsd: 1.1, statePath })
      const r2 = await tracker2.maybeFlush({ connection: mockConn, signer, floorSol: 0.25, solUsd: 80, execute: true })
      expect(r2.action).toBe('send_failed')
      expect(r2.error).toContain('still in flight')
      expect(sendCount).toBe(1)

      // 3. Once tx confirms on-chain, tracker2 reconciles WITHOUT sending a 2nd transfer!
      sigStatus = { err: null, confirmationStatus: 'confirmed' }
      const r3 = await tracker2.maybeFlush({ connection: mockConn, signer, floorSol: 0.25, solUsd: 80, execute: true })
      expect(r3.action).toBe('flushed_live')
      expect(sendCount).toBe(1)
      expect(tracker2.getPendingLamports()).toBe(0n)
      expect(tracker2.getState().pendingFlushTx).toBeUndefined()

      // 4. Held lockfile blocks concurrent live flush AND accrueCrankSplit fail-closed (0 disk writes!),
      //    while dry-run maybeFlush NEVER touches/unlinks lockfiles on disk!
      fs.writeFileSync(`${statePath}.lock`, '99999:active\n')
      const rLocked = await tracker2.maybeFlush({ connection: mockConn, signer, floorSol: 0.25, solUsd: 80, execute: true })
      expect(rLocked.action).toBe('send_failed')
      expect(rLocked.error).toContain('locked')

      const diskBeforeAccrue = fs.readFileSync(statePath, 'utf8')
      const lockedAccrue = tracker2.accrueCrankSplit({
        signature: 'sig-locked-must-fail-closed',
        kind: 'crank_harvest_and_burn',
        targetAccount: Keypair.generate().publicKey.toBase58(),
        grossLamports: 1_000_000_000n,
      })
      expect(lockedAccrue.accrued).toBe(false)
      expect(fs.readFileSync(statePath, 'utf8')).toBe(diskBeforeAccrue)

      // Dry-run maybeFlush with held lockfile succeeds read-only and leaves lockfile completely untouched
      const rDryLocked = await tracker2.maybeFlush({ connection: mockConn, signer, floorSol: 0.25, solUsd: 80, execute: false })
      expect(rDryLocked.action).toBe('nothing_pending')
      expect(fs.existsSync(`${statePath}.lock`)).toBe(true)
      expect(fs.readFileSync(`${statePath}.lock`, 'utf8')).toBe('99999:active\n')
      fs.unlinkSync(`${statePath}.lock`)

      // Dry-run maybeFlush with NO lockfile MUST NOT create a lockfile on disk
      const rDryClean = await tracker2.maybeFlush({ connection: mockConn, signer, floorSol: 0.25, solUsd: 80, execute: false })
      expect(rDryClean.action).toBe('nothing_pending')
      expect(fs.existsSync(`${statePath}.lock`)).toBe(false)

      // 5. sendTransactionV1 passes skipPreflight: true (called strictly after verified simulateTransactionV1)
      let capturedBody: { params?: unknown[] } | null = null
      const origFetch = globalThis.fetch
      try {
        globalThis.fetch = (async (_url: unknown, init?: { body?: string }) => {
          capturedBody = JSON.parse(String(init?.body ?? '{}')) as { params?: unknown[] }
          return new Response(JSON.stringify({ jsonrpc: '2.0', id: 1, result: '5SkipPreflightSig' }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          })
        }) as unknown as typeof fetch
        const sig = await sendTransactionV1('http://127.0.0.1:1', new Uint8Array([0x81, 1, 2, 3]))
        expect(sig).toBe('5SkipPreflightSig')
        const sendOpts = (capturedBody as { params?: unknown[] } | null)?.params?.[1] as
          | { skipPreflight?: boolean }
          | undefined
        expect(sendOpts?.skipPreflight).toBe(true)
      } finally {
        globalThis.fetch = origFetch
      }
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true })
    }
  })
})

describe('v2.3 keeper readiness (#1241 / #1243 / #1245)', () => {
  const NOW_TS = 1_796_200_000n

  function mkV23LstState(params: {
    pdaManager: boolean
    wpLiquidity: bigint
    managedPairAddrOverride?: PublicKey
  }) {
    const lstMint = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const spAddr = Keypair.generate().publicKey
    const lst = decodeLaunchedLst(
      lstPda,
      makeLaunchedLstV22Buffer({
        mint: lstMint,
        stakePool: spAddr,
        managerFeeAccount: Keypair.generate().publicKey,
        poolFeeFlags: params.pdaManager ? POOL_FEE_FLAG_PDA_MANAGER | POOL_FEE_FLAG_INITIALIZED : 0,
        leverMode: 1,
        twapLastCrankTs: NOW_TS - 10_000n,
      }),
    )
    const [pairPda] = deriveManagedPairPda(lstMint)
    const wpAddr = Keypair.generate().publicKey
    const pair = decodeManagedPair(
      params.managedPairAddrOverride ?? pairPda,
      makeManagedPairForLst({
        assetMint: lstMint,
        whirlpool: wpAddr,
        pairKind: 0,
        backingAccount: spAddr,
        tickLower: -1024,
        tickUpper: 1024,
        pendingAddLiqAsset: 0n,
        pendingAddLiqTorosol: 0n,
      }),
    )
    const wp: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 200,
      protocolFeeRate: 2500,
      liquidity: params.wpLiquidity,
      sqrtPrice: 1n << 64n,
      tickCurrentIndex: 0,
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: TOROSOL_MINT,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: lstMint,
      tokenVaultB: Keypair.generate().publicKey,
    }
    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_500_000,
      epoch: 1104,
      unixTimestamp: NOW_TS,
      protocolConfig: null,
      launchedLsts: [lst],
      wrapVaults: [],
      managedPairs: [pair],
      whirlpools: new Map([[wpAddr.toBase58(), wp]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
      stakePoolOwners: new Map([[spAddr.toBase58(), TOROSOL_STAKE_POOL_PROGRAM]]),
      withheldByMint: new Map([
        [
          lstMint.toBase58(),
          {
            mint: lstMint,
            decimals: 9,
            supply: 1_000_000_000n,
            transferFeeBps: 386,
            activeFeeBps: 386,
            activeMaxFee: U64_MAX,
            scheduledFeeBps: 386,
            newerEpoch: 1104n,
            mintWithheld: 0n,
            sourceAccounts: [],
            totalHarvestable: 0n,
          },
        ],
      ]),
    }
    return { lst, pair, wpAddr, spAddr, state }
  }

  // Base disc 5 keys: 6 fixed accounts + 2 #[event_cpi] accounts
  const BASE_DISC5_KEYS = 8

  test('#1243 disc 5 appends ManagedPair LAST: [wp, sp_prog, sp(mut), managed_pair] and [wp, managed_pair] (v2.2 + v2.3 compatible)', () => {
    const keeper = Keypair.generate().publicKey

    // A. PDA manages StakePool -> primary [wp, sp_prog, sp(mut), mp], pre-v2.2 fallback [wp, mp]
    const a = mkV23LstState({ pdaManager: true, wpLiquidity: 50_000_000n })
    const leverA = planProfitableCranks(a.state, { keeper, allowWlMaintenanceCranks: true }).find(
      (x) => x.kind === 'crank_lst_fee_lever',
    )!
    expect(leverA).toBeDefined()
    const keysA = leverA.instructions[0]!.keys
    expect(keysA.length).toBe(BASE_DISC5_KEYS + 4)
    expect(keysA[BASE_DISC5_KEYS]!.pubkey.equals(a.wpAddr)).toBe(true)
    expect(keysA[BASE_DISC5_KEYS + 1]!.pubkey.equals(TOROSOL_STAKE_POOL_PROGRAM)).toBe(true)
    expect(keysA[BASE_DISC5_KEYS + 2]!.pubkey.equals(a.spAddr)).toBe(true)
    expect(keysA[BASE_DISC5_KEYS + 2]!.isWritable).toBe(true)
    expect(keysA[BASE_DISC5_KEYS + 3]!.pubkey.equals(a.lst.managedPairPda)).toBe(true)
    expect(keysA[BASE_DISC5_KEYS + 3]!.isWritable).toBe(false)
    // v2.2 parser mirror: rem.len() >= 3 && rem[0] != sp_prog -> (whirlpool = rem[0], sp = (rem[1], rem[2]))
    expect(keysA[BASE_DISC5_KEYS]!.pubkey.equals(a.lst.stakePoolProgram)).toBe(false)

    const fbA = leverA.v20FallbackInstructions![0]!.keys
    expect(fbA.length).toBe(BASE_DISC5_KEYS + 2)
    expect(fbA[BASE_DISC5_KEYS]!.pubkey.equals(a.wpAddr)).toBe(true)
    expect(fbA[BASE_DISC5_KEYS + 1]!.pubkey.equals(a.lst.managedPairPda)).toBe(true)

    // B. PDA does NOT manage StakePool -> [wp, mp]
    const b = mkV23LstState({ pdaManager: false, wpLiquidity: 50_000_000n })
    const leverB = planProfitableCranks(b.state, { keeper, allowWlMaintenanceCranks: true }).find(
      (x) => x.kind === 'crank_lst_fee_lever',
    )!
    const keysB = leverB.instructions[0]!.keys
    expect(keysB.length).toBe(BASE_DISC5_KEYS + 2)
    expect(keysB[BASE_DISC5_KEYS]!.pubkey.equals(b.wpAddr)).toBe(true)
    expect(keysB[BASE_DISC5_KEYS + 1]!.pubkey.equals(b.lst.managedPairPda)).toBe(true)

    // C. Pool below v2.3 MIN_ORACLE_WHIRLPOOL_LIQUIDITY -> omit wp + mp entirely (NAV floor spot, never InsufficientLiquidity)
    const c = mkV23LstState({ pdaManager: true, wpLiquidity: MIN_ORACLE_WHIRLPOOL_LIQUIDITY - 1n })
    const leverC = planProfitableCranks(c.state, { keeper, allowWlMaintenanceCranks: true }).find(
      (x) => x.kind === 'crank_lst_fee_lever',
    )!
    const keysC = leverC.instructions[0]!.keys
    expect(keysC.length).toBe(BASE_DISC5_KEYS + 2)
    expect(keysC[BASE_DISC5_KEYS]!.pubkey.equals(TOROSOL_STAKE_POOL_PROGRAM)).toBe(true)
    expect(keysC.some((k) => k.pubkey.equals(c.wpAddr))).toBe(false)
    expect(keysC.some((k) => k.pubkey.equals(c.lst.managedPairPda))).toBe(false)

    // D. ManagedPair address != LaunchedLst.managedPairPda -> omit wp + mp (v2.3 would fail InvalidPool)
    const d = mkV23LstState({
      pdaManager: false,
      wpLiquidity: 50_000_000n,
      managedPairAddrOverride: Keypair.generate().publicKey,
    })
    const leverD = planProfitableCranks(d.state, { keeper, allowWlMaintenanceCranks: true }).find(
      (x) => x.kind === 'crank_lst_fee_lever',
    )!
    expect(leverD.instructions[0]!.keys.length).toBe(BASE_DISC5_KEYS)
  })

  test('#1243 / #1245 Width candidates: skip out-of-range positions, sub-1M liquidity, and duplicate (asset, toroSOL) pools', () => {
    const lstMint = Keypair.generate().publicKey
    const [pairPda] = deriveManagedPairPda(lstMint)
    const pair = decodeManagedPair(
      pairPda,
      makeManagedPairForLst({
        assetMint: lstMint,
        whirlpool: Keypair.generate().publicKey,
        pairKind: 0,
        backingAccount: Keypair.generate().publicKey,
        tickLower: -1024,
        tickUpper: 1024,
        pendingAddLiqAsset: 0n,
        pendingAddLiqTorosol: 0n,
      }),
    )
    const memberQuote = Keypair.generate().publicKey
    const memberMintMap = new Map([[memberQuote.toBase58(), Keypair.generate().publicKey]])
    const mkWp = (overrides: Partial<DecodedOrcaWhirlpool>): DecodedOrcaWhirlpool => ({
      address: Keypair.generate().publicKey,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 200,
      protocolFeeRate: 2500,
      liquidity: 50_000_000n,
      sqrtPrice: 1n << 64n,
      tickCurrentIndex: 0,
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: TOROSOL_MINT,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: memberQuote,
      tokenVaultB: Keypair.generate().publicKey,
      ...overrides,
    })
    const mkCand = (wp: DecodedOrcaWhirlpool, tickLower: number, tickUpper: number): GraphEdgeCandidate => ({
      whirlpool: wp,
      targetPosition: Keypair.generate().publicKey,
      targetPositionTokenAccount: Keypair.generate().publicKey,
      pdaAtaA: Keypair.generate().publicKey,
      pdaAtaB: Keypair.generate().publicKey,
      tickLower,
      tickUpper,
      isNewEdge: false,
    })

    const inRange = mkCand(mkWp({}), -160, 160)
    // Live DnNSoB1K -> BDVSAJqj shape: position [16720, 17240] vs spot tick 18696
    const liveOor = mkCand(mkWp({ tickCurrentIndex: 18_696 }), 16_720, 17_240)
    const upperEdge = mkCand(mkWp({ tickCurrentIndex: 160 }), -160, 160) // tickCurrent == tickUpper -> OOR
    const thin = mkCand(mkWp({ liquidity: MIN_GRAPH_WIDTH_LIQUIDITY - 1n }), -160, 160)
    const dupPair = mkCand(mkWp({ tokenMintA: TOROSOL_MINT, tokenMintB: lstMint }), -160, 160)
    const inverted = mkCand(mkWp({}), 160, -160)

    const ranked = rankGraphExpansionCandidates({
      pair,
      candidates: [liveOor, upperEdge, thin, dupPair, inverted, inRange],
      memberMintMap,
      nowUnixSecs: NOW_TS,
    })
    expect(ranked.length).toBe(1)
    expect(ranked[0]!.candidate.targetPosition.equals(inRange.targetPosition)).toBe(true)
  })

  test('#1243 disc 29 rebalance_inventory waits out the shared v2.3 slot + timestamp cooldown', () => {
    const keeper = Keypair.generate().publicKey
    const lstMint = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const spAddr = Keypair.generate().publicKey
    const lst = decodeLaunchedLst(
      lstPda,
      makeLaunchedLstV22Buffer({ mint: lstMint, stakePool: spAddr, managerFeeAccount: Keypair.generate().publicKey }),
    )
    const [pairPda] = deriveManagedPairPda(lstMint)
    const wpAddr = Keypair.generate().publicKey
    const pair = decodeManagedPair(
      pairPda,
      makeManagedPairForLst({
        assetMint: lstMint,
        whirlpool: wpAddr,
        pairKind: 0,
        backingAccount: spAddr,
        tickLower: -1024,
        tickUpper: 1024,
        pendingAddLiqAsset: 500_000n,
        pendingAddLiqTorosol: 0n,
      }),
    )
    const wp: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 200,
      protocolFeeRate: 2500,
      liquidity: 50_000_000n,
      sqrtPrice: 1n << 64n,
      tickCurrentIndex: 0,
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: TOROSOL_MINT,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: lstMint,
      tokenVaultB: Keypair.generate().publicKey,
    }
    const mkState = (): DiscoveredProtocolState => ({
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_500_000,
      epoch: 1102,
      unixTimestamp: NOW_TS,
      protocolConfig: null,
      launchedLsts: [lst],
      wrapVaults: [],
      managedPairs: [pair],
      whirlpools: new Map([[wpAddr.toBase58(), wp]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
      stakePoolOwners: new Map([[spAddr.toBase58(), TOROSOL_STAKE_POOL_PROGRAM]]),
    })

    // Fresh recenter 5s ago with 30s cooldown -> skip (v2.3 would revert CooldownActive)
    pair.lastRebalanceTs = NOW_TS - 5n
    expect(pair.minCrankCooldownSecs).toBe(30n)
    const cooling = planProfitableCranks(mkState(), { keeper, allowWlMaintenanceCranks: true })
    expect(cooling.some((x) => x.kind === 'rebalance_inventory')).toBe(false)

    // Cooldown elapsed -> rebalance_inventory planned again
    pair.lastRebalanceTs = NOW_TS - 31n
    const ready = planProfitableCranks(mkState(), { keeper, allowWlMaintenanceCranks: true })
    expect(ready.some((x) => x.kind === 'rebalance_inventory')).toBe(true)

    // Slot cooldown also enforced
    pair.minRebalanceSlots = 100n
    pair.lastRebalanceSlot = 476_499_950n
    const slotCooling = planProfitableCranks(mkState(), { keeper, allowWlMaintenanceCranks: true })
    expect(slotCooling.some((x) => x.kind === 'rebalance_inventory')).toBe(false)
  })

  test('#1241 opt-in Helius rebate-address: only on *.helius-rpc.com, default off, CLI/env parsing fail-closed', async () => {
    const rebate = Keypair.generate().publicKey
    const heliusUrl = 'https://mainnet.helius-rpc.com/?api-key=test-key-123'

    // Default off: no address -> URL unchanged
    expect(applyHeliusRebateAddress(heliusUrl, undefined)).toBe(heliusUrl)
    expect(applyHeliusRebateAddress(heliusUrl, PublicKey.default)).toBe(heliusUrl)

    // Helius host -> appended, api-key preserved
    const withRebate = new URL(applyHeliusRebateAddress(heliusUrl, rebate))
    expect(withRebate.searchParams.get('rebate-address')).toBe(rebate.toBase58())
    expect(withRebate.searchParams.get('api-key')).toBe('test-key-123')
    expect(new URL(applyHeliusRebateAddress('https://foo-bar-fast-mainnet.helius-rpc.com', rebate)).searchParams.get('rebate-address')).toBe(
      rebate.toBase58(),
    )

    // Non-Helius / lookalike / malformed hosts -> unchanged
    expect(applyHeliusRebateAddress('https://api.mainnet-beta.solana.com', rebate)).toBe('https://api.mainnet-beta.solana.com')
    expect(applyHeliusRebateAddress('https://helius-rpc.com.evil.io/?api-key=x', rebate)).toBe(
      'https://helius-rpc.com.evil.io/?api-key=x',
    )
    expect(applyHeliusRebateAddress('https://evilhelius-rpc.com/', rebate)).toBe('https://evilhelius-rpc.com/')
    expect(applyHeliusRebateAddress('not a url', rebate)).toBe('not a url')

    // CLI: default undefined; flag and env opt-in; invalid / zero fail closed
    expect(parseCliArgs([], {}).heliusRebateAddress).toBeUndefined()
    expect(parseCliArgs(['--helius-rebate-address', rebate.toBase58()], {}).heliusRebateAddress?.equals(rebate)).toBe(true)
    expect(parseCliArgs([], { TORO_HELIUS_REBATE_ADDRESS: rebate.toBase58() }).heliusRebateAddress?.equals(rebate)).toBe(true)
    expect(() => parseCliArgs(['--helius-rebate-address', 'not-a-pubkey'], {})).toThrow()
    expect(() => parseCliArgs(['--helius-rebate-address', PublicKey.default.toBase58()], {})).toThrow()

    // sendTransactionV1 routes ONLY sendTransaction through the rebate URL
    const seenUrls: string[] = []
    const origFetch = globalThis.fetch
    try {
      globalThis.fetch = (async (url: unknown) => {
        seenUrls.push(String(url))
        return new Response(JSON.stringify({ jsonrpc: '2.0', id: 1, result: '5RebateSig' }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        })
      }) as unknown as typeof fetch
      await sendTransactionV1(heliusUrl, new Uint8Array([0x81, 1]), { heliusRebateAddress: rebate })
      await sendTransactionV1(heliusUrl, new Uint8Array([0x81, 2]))
    } finally {
      globalThis.fetch = origFetch
    }
    expect(new URL(seenUrls[0]!).searchParams.get('rebate-address')).toBe(rebate.toBase58())
    expect(seenUrls[1]).toBe(heliusUrl)
  })
})
