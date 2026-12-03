import { describe, expect, test } from 'bun:test'
import { Keypair, PublicKey } from '@solana/web3.js'
import {
  ACCOUNT_DISCRIM,
  EMPIRE_DEFAULT_ORCA_CONFIG,
  IX_DISCRIM,
  TOROSOL_MINT,
  TORO_PROTOCOL_PROGRAM_ID,
  USDC_MINT,
  deriveManagedPairPda,
  deriveWrapVaultPda,
  TOKEN_2022_PROGRAM_ID,
} from '../src/constants.js'
import {
  MANAGED_PAIR_SIZE,
  WRAP_VAULT_SIZE,
  computePairTwapReferencePriceX64,
  computeSqrtPriceDeltaBps,
  decodeManagedPair,
  decodeWrapVault,
  type DecodedOrcaWhirlpool,
  type DiscoveredProtocolState,
} from '../src/discovery.js'
import { planProfitableCranks } from '../src/planner.js'

const U128_MASK = (1n << 128n) - 1n

function writeU128LE(buf: Buffer, val: bigint, offset: number): void {
  const mask64 = (1n << 64n) - 1n
  buf.writeBigUInt64LE(val & mask64, offset)
  buf.writeBigUInt64LE((val >> 64n) & mask64, offset + 8)
}

interface RawTwapObs {
  timestamp: bigint
  slot: bigint
  cumPriceX64: bigint
}

function makeWrapVaultForUsdc(wrappedMint: PublicKey, vaultId: bigint): Buffer {
  const buf = Buffer.alloc(WRAP_VAULT_SIZE)
  Buffer.from(ACCOUNT_DISCRIM.WrapVault).copy(buf, 0)
  USDC_MINT.toBuffer().copy(buf, 8)
  new PublicKey('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA').toBuffer().copy(buf, 40)
  wrappedMint.toBuffer().copy(buf, 72)
  Keypair.generate().publicKey.toBuffer().copy(buf, 104) // escrow
  Keypair.generate().publicKey.toBuffer().copy(buf, 136) // fee_vault
  Keypair.generate().publicKey.toBuffer().copy(buf, 168) // protocol_fee_treasury
  Keypair.generate().publicKey.toBuffer().copy(buf, 200) // creator
  Keypair.generate().publicKey.toBuffer().copy(buf, 232) // creator_fee_account
  deriveManagedPairPda(wrappedMint)[0].toBuffer().copy(buf, 264)
  buf.writeBigUInt64LE(vaultId, 296)
  buf.writeBigUInt64LE(1_000_000_000n, 304)
  buf.writeBigUInt64LE(1_000n, 312)
  buf.writeBigUInt64LE(500_000n, 320)
  buf.writeUInt16LE(1000, 1720)
  buf.writeUInt16LE(150, 1722)
  buf.writeUInt16LE(500, 1724)
  buf.writeUInt16LE(6000, 1726)
  buf.writeUInt8(2, 1728)
  buf.writeUInt8(0, 1729)
  buf.writeUInt8(6, 1730)
  buf.writeUInt8(250, 1731)
  buf.writeUInt8(1, 1736)
  return buf
}

/**
 * Constructs a zero-copy ManagedPair buffer (1,984 B) bit-exact with `liq_manager.rs`,
 * parameterized with live DnNSoB1K (`toroUSDC/toroSOL`) TWAP ring & range geometry.
 */
function makeDnNSoB1KPairBuffer(params: {
  assetMint: PublicKey
  wrapVaultPda: PublicKey
  whirlpool: PublicKey
  twapObs: RawTwapObs[]
  twapLastPriceX64: bigint
  twapLastTimestamp: bigint
  twapLastSlot: bigint
  twapHead: number
  twapCount: number
  twapWindowSecs: bigint
  flags?: number
  tickLower?: number
  tickUpper?: number
  maxSpotTwapDevBps?: number
  pendingSinkAsset?: bigint
  pendingAddLiqAsset?: bigint
  torosolIsA?: boolean
}): Buffer {
  const buf = Buffer.alloc(MANAGED_PAIR_SIZE)
  Buffer.from(ACCOUNT_DISCRIM.ManagedPair).copy(buf, 0)

  // PairTwapRing.obs[16] @ 8..1032 (each slot 64 B: timestamp@+0, slot@+8, cum_price_x64@+16..32)
  for (let i = 0; i < Math.min(16, params.twapObs.length); i += 1) {
    const o = params.twapObs[i]!
    const off = 8 + i * 64
    buf.writeBigInt64LE(o.timestamp, off)
    buf.writeBigUInt64LE(o.slot, off + 8)
    writeU128LE(buf, o.cumPriceX64, off + 16)
  }
  writeU128LE(buf, params.twapLastPriceX64, 1032)
  buf.writeBigInt64LE(params.twapLastTimestamp, 1048)
  buf.writeBigUInt64LE(params.twapLastSlot, 1056)
  buf.writeUInt8(params.twapHead, 1064)
  buf.writeUInt8(params.twapCount, 1065)

  // PairFeeLever whirlpool_fee_lever @ 1072..1096
  buf.writeBigInt64LE(params.twapWindowSecs, 1072)
  buf.writeUInt16LE(30, 1080)
  buf.writeUInt8(2, 1094)

  // Counters & pending balances
  buf.writeBigUInt64LE(10n, 1200) // min_rebalance_slots
  buf.writeBigUInt64LE(476_000_000n, 1208) // last_rebalance_slot
  buf.writeBigUInt64LE(params.pendingAddLiqAsset ?? 0n, 1264)
  buf.writeBigUInt64LE(0n, 1272)
  buf.writeBigUInt64LE(params.pendingSinkAsset ?? 0n, 1280)
  buf.writeBigUInt64LE(1_000n, 1352) // min_harvest_threshold
  buf.writeBigInt64LE(30n, 1360) // min_crank_cooldown_secs
  buf.writeBigInt64LE(1_796_090_000n, 1368) // last_rebalance_ts
  buf.writeBigUInt64LE(0n, 1376) // keeper_bounty_pool_asset = 0 (WL maintenance path!)
  buf.writeBigUInt64LE(0n, 1384) // keeper_bounty_pool_torosol = 0

  // Range ticks matching live DnNSoB1K [16728, 17248], tickSpacing=8, flags=0x0 (no fee auth!)
  buf.writeInt32LE(params.tickLower ?? 16728, 1416)
  buf.writeInt32LE(params.tickUpper ?? 17248, 1420)
  buf.writeInt32LE(256, 1424) // lower_width_ticks
  buf.writeInt32LE(256, 1428) // upper_width_ticks
  buf.writeInt32LE(16, 1432) // hysteresis_ticks
  buf.writeInt32LE(17094, 1436) // last_floor_tick
  buf.writeInt32LE(8, 1440) // tick_spacing_i32
  buf.writeUInt32LE(params.flags ?? 0, 1444) // flags = 0x0 (NO PAIR_FLAG_HAS_FEE_AUTHORITY)

  buf.writeUInt16LE(8, 1448) // tick_spacing
  buf.writeUInt16LE(500, 1450) // creator_harvest_bps
  buf.writeUInt16LE(150, 1452) // crank_tip_bps
  buf.writeUInt16LE(1000, 1454) // protocol_fee_bps_floor
  buf.writeUInt16LE(params.maxSpotTwapDevBps ?? 500, 1456) // max_spot_twap_dev_bps = 500
  buf.writeUInt16LE(500, 1458) // inventory_imbalance_bps
  buf.writeUInt16LE(180, 1460) // keeper_bounty_bps

  // 16 pubkeys @ 1464..1976
  params.assetMint.toBuffer().copy(buf, 1464)
  TOROSOL_MINT.toBuffer().copy(buf, 1496)
  params.wrapVaultPda.toBuffer().copy(buf, 1528)
  TORO_PROTOCOL_PROGRAM_ID.toBuffer().copy(buf, 1560)
  params.whirlpool.toBuffer().copy(buf, 1592)
  EMPIRE_DEFAULT_ORCA_CONFIG.toBuffer().copy(buf, 1624)
  Keypair.generate().publicKey.toBuffer().copy(buf, 1656) // token_vault_a
  Keypair.generate().publicKey.toBuffer().copy(buf, 1688) // token_vault_b
  Keypair.generate().publicKey.toBuffer().copy(buf, 1720) // position
  Keypair.generate().publicKey.toBuffer().copy(buf, 1752) // position_mint
  Keypair.generate().publicKey.toBuffer().copy(buf, 1784) // position_token_account
  Keypair.generate().publicKey.toBuffer().copy(buf, 1816) // pair_asset_ata
  Keypair.generate().publicKey.toBuffer().copy(buf, 1848) // pair_torosol_ata
  Keypair.generate().publicKey.toBuffer().copy(buf, 1880) // creator
  Keypair.generate().publicKey.toBuffer().copy(buf, 1912) // creator_fee_asset_ata
  Keypair.generate().publicKey.toBuffer().copy(buf, 1944) // creator_fee_torosol_ata

  buf.writeUInt8(1, 1976) // PairKind::WrappedAsset
  buf.writeUInt8(params.torosolIsA === false ? 0 : 1, 1977) // torosol_is_a
  buf.writeUInt8(6, 1978) // asset_decimals = 6 (toroUSDC)
  buf.writeUInt8(254, 1979)
  buf.writeUInt8(253, 1980)
  buf.writeUInt8(0, 1981)
  return buf
}

/** Simulates on-chain `PairTwapRing::record` lag integration (`sum(prev_price * dt)`). */
function simulateTwapRecord(
  obs: RawTwapObs[],
  head: number,
  count: number,
  lastPriceX64: bigint,
  lastTs: bigint,
  newTs: bigint,
  newSlot: bigint,
  newSpotPriceX64: bigint,
): { obs: RawTwapObs[]; head: number; count: number; lastPriceX64: bigint; lastTs: bigint; lastSlot: bigint } {
  const nextObs = obs.map((o) => ({ ...o }))
  while (nextObs.length < 16) {
    nextObs.push({ timestamp: 0n, slot: 0n, cumPriceX64: 0n })
  }
  const dt = newTs - lastTs
  const prev = nextObs[head]!
  const heldPrice = lastPriceX64 > 0n ? lastPriceX64 : newSpotPriceX64
  const newCum = (prev.cumPriceX64 + heldPrice * dt) & U128_MASK
  const nextHead = (head + 1) % 16
  nextObs[nextHead] = { timestamp: newTs, slot: newSlot, cumPriceX64: newCum }
  return {
    obs: nextObs,
    head: nextHead,
    count: Math.min(16, count + 1),
    lastPriceX64: newSpotPriceX64,
    lastTs: newTs,
    lastSlot: newSlot,
  }
}

describe('TWAP Recenter Guard & Non-Fee-Auth Warmup (#1057/#1061 Bug #1)', () => {
  // Exact live DnNSoB1K mainnet sqrtPrices (stale tick ~17094 vs live OOR tick 18738)
  const STALE_SP = 43_389_971_018_360_448_405n
  const LIVE_SPOT_SP = 47_077_304_990_750_605_312n

  test('decodeManagedPair decodes PairTwapRing (obs[16], lastPriceX64, head, count, twapWindowSecs) bit-exactly', () => {
    const toroUsdcMint = Keypair.generate().publicKey
    const [wrapPda] = deriveWrapVaultPda(USDC_MINT, 1n)
    const [pairPda] = deriveManagedPairPda(toroUsdcMint)
    const wpAddr = Keypair.generate().publicKey

    const t0 = 1_796_098_000n
    const t1 = 1_796_098_300n
    const t2 = 1_796_098_631n
    const obs: RawTwapObs[] = [
      { timestamp: t0, slot: 476_050_000n, cumPriceX64: 0n },
      { timestamp: t1, slot: 476_050_750n, cumPriceX64: STALE_SP * (t1 - t0) },
      { timestamp: t2, slot: 476_051_580n, cumPriceX64: STALE_SP * (t2 - t0) },
    ]
    const raw = makeDnNSoB1KPairBuffer({
      assetMint: toroUsdcMint,
      wrapVaultPda: wrapPda,
      whirlpool: wpAddr,
      twapObs: obs,
      twapLastPriceX64: STALE_SP,
      twapLastTimestamp: t2,
      twapLastSlot: 476_051_580n,
      twapHead: 2,
      twapCount: 3,
      twapWindowSecs: 120n,
    })

    const pair = decodeManagedPair(pairPda, raw)
    expect(pair.twapObs?.length).toBe(16)
    expect(pair.twapObs![0]!.timestamp).toBe(t0)
    expect(pair.twapObs![2]!.timestamp).toBe(t2)
    expect(pair.twapObs![2]!.cumPriceX64).toBe(STALE_SP * (t2 - t0))
    expect(pair.twapLastPriceX64).toBe(STALE_SP)
    expect(pair.twapLastTimestamp).toBe(t2)
    expect(pair.twapLastSlot).toBe(476_051_580n)
    expect(pair.twapHead).toBe(2)
    expect(pair.twapCount).toBe(3)
    expect(pair.twapWindowSecs).toBe(120n)

    const refSp = computePairTwapReferencePriceX64(pair)
    expect(refSp).toBe(STALE_SP)

    // Matches live DnNSoB1K ~1,771 bps deviation (> 500 bps cap) symmetrically in both directions!
    const devUp = computeSqrtPriceDeltaBps(STALE_SP, LIVE_SPOT_SP)
    const devDown = computeSqrtPriceDeltaBps(LIVE_SPOT_SP, STALE_SP)
    expect(devUp).toBe(1771)
    expect(devDown).toBe(1771)
    expect(devUp).toBeGreaterThan(pair.maxSpotTwapDevBps)
  })

  test('computePairTwapReferencePriceX64 handles empty ring, count=1 fallback, and ring-index wrap-around (15 -> 0)', () => {
    expect(computePairTwapReferencePriceX64({ twapCount: 0 })).toBeNull()
    expect(
      computePairTwapReferencePriceX64({
        twapCount: 1,
        twapHead: 0,
        twapLastPriceX64: STALE_SP,
        twapWindowSecs: 120n,
      }),
    ).toBe(STALE_SP)

    // Wrap-around across slot 15 -> 0 -> 1
    const obs: RawTwapObs[] = Array.from({ length: 16 }, () => ({ timestamp: 0n, slot: 0n, cumPriceX64: 0n }))
    const baseCum = 1_000_000n * STALE_SP
    obs[15] = { timestamp: 2_000n, slot: 100n, cumPriceX64: baseCum }
    obs[0] = { timestamp: 2_060n, slot: 200n, cumPriceX64: (baseCum + LIVE_SPOT_SP * 60n) & U128_MASK }
    obs[1] = { timestamp: 2_125n, slot: 300n, cumPriceX64: (baseCum + LIVE_SPOT_SP * 125n) & U128_MASK }

    const ref = computePairTwapReferencePriceX64({
      twapObs: obs,
      twapHead: 1,
      twapCount: 16,
      twapLastPriceX64: LIVE_SPOT_SP,
      twapWindowSecs: 120n,
    })
    expect(ref).toBe(LIVE_SPOT_SP)
    expect(computeSqrtPriceDeltaBps(ref!, LIVE_SPOT_SP)).toBe(0)
  })

  test('DnNSoB1K 2-step lag-integrated TWAP warmup: blocks Custom:6032 cranks while stale, warms with non-fee-auth disc 24, then auto-recenters cleanly', () => {
    const keeper = Keypair.generate().publicKey
    const toroUsdcMint = Keypair.generate().publicKey
    const [wrapPda] = deriveWrapVaultPda(USDC_MINT, 1n)
    const vault = decodeWrapVault(wrapPda, makeWrapVaultForUsdc(toroUsdcMint, 1n))
    const [pairPda] = deriveManagedPairPda(toroUsdcMint)
    const wpAddr = Keypair.generate().publicKey

    const liveWp: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 3000,
      protocolFeeRate: 2500,
      liquidity: 1_000_000_000n,
      sqrtPrice: LIVE_SPOT_SP,
      tickCurrentIndex: 18738, // OOR vs [16728, 17248]
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: toroUsdcMint,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: TOROSOL_MINT,
      tokenVaultB: Keypair.generate().publicKey,
    }

    const buildState = (pairBuf: Buffer, slot: number, unixTimestamp: bigint): DiscoveredProtocolState => {
      const pair = decodeManagedPair(pairPda, pairBuf)
      return {
        programId: TORO_PROTOCOL_PROGRAM_ID,
        slot,
        epoch: 1102,
        unixTimestamp,
        protocolConfig: null,
        launchedLsts: [],
        wrapVaults: [vault],
        managedPairs: [pair],
        whirlpools: new Map([[wpAddr.toBase58(), liveWp]]),
        whirlpoolsConfigs: new Map(),
        tokenBalances: new Map(),
        withheldByMint: new Map(),
      }
    }

    // Phase 1: Stale DnNSoB1K ring (count=3, head=2, dev=1771 bps > 500 bps, flags=0x0)
    const t0 = 1_796_098_000n
    const t1 = 1_796_098_300n
    const t2 = 1_796_098_631n
    const phase1Obs: RawTwapObs[] = [
      { timestamp: t0, slot: 476_050_000n, cumPriceX64: 0n },
      { timestamp: t1, slot: 476_050_750n, cumPriceX64: STALE_SP * (t1 - t0) },
      { timestamp: t2, slot: 476_051_580n, cumPriceX64: STALE_SP * (t2 - t0) },
    ]
    const phase1Buf = makeDnNSoB1KPairBuffer({
      assetMint: toroUsdcMint,
      wrapVaultPda: wrapPda,
      whirlpool: wpAddr,
      twapObs: phase1Obs,
      twapLastPriceX64: STALE_SP,
      twapLastTimestamp: t2,
      twapLastSlot: 476_051_580n,
      twapHead: 2,
      twapCount: 3,
      twapWindowSecs: 120n,
      flags: 0, // NO PAIR_FLAG_HAS_FEE_AUTHORITY
      torosolIsA: false, // matches live mainnet DnNSoB1K (mintA=asset, mintB=toroSOL -> OOR above needs toroSOL)
      pendingSinkAsset: 5_000_000n, // $5 pending sink (also TWAP-guarded!)
      pendingAddLiqAsset: 5_000_000n, // $5 pending add-liq (also TWAP-guarded!)
    })

    const crank1Ts = t2 + 20_000n
    const crank1Slot = 476_100_000
    const phase1Actions = planProfitableCranks(buildState(phase1Buf, crank1Slot, crank1Ts), {
      keeper,
      allowWlMaintenanceCranks: true,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 10_000n,
    })
    const phase1Kinds = new Set(phase1Actions.map((a) => a.kind))
    // MUST NOT emit any Custom:6032-reverting action while TWAP diverges 1,771 bps > 500 bps!
    expect(phase1Kinds.has('recenter_to_floor')).toBe(false)
    expect(phase1Kinds.has('rebalance_range')).toBe(false)
    expect(phase1Kinds.has('flush_protocol_sink')).toBe(false)
    expect(phase1Kinds.has('rebalance_inventory')).toBe(false)
    expect(phase1Kinds.has('handle_graph')).toBe(false)
    // MUST emit crank_adaptive_fee (disc 24) even without PAIR_FLAG_HAS_FEE_AUTHORITY!
    const warm1 = phase1Actions.find((a) => a.kind === 'crank_adaptive_fee')!
    expect(warm1).toBeDefined()
    expect(warm1.instructions[0]!.data[0]).toBe(IX_DISCRIM.crank_adaptive_fee)
    expect(warm1.description).toContain('twapWarm:dev=1771bp/500bp')

    // Phase 2: After 1st lag-integrated crank_adaptive_fee at crank1Ts (stamps last_price_x64 = LIVE_SPOT_SP,
    // but cumulative interval [t2, crank1Ts] integrated held STALE_SP -> dev STILL 1,771 bps > 500 bps!)
    const ringAfter1 = simulateTwapRecord(
      phase1Obs,
      2,
      3,
      STALE_SP,
      t2,
      crank1Ts,
      BigInt(crank1Slot),
      LIVE_SPOT_SP,
    )
    const phase2Buf = makeDnNSoB1KPairBuffer({
      assetMint: toroUsdcMint,
      wrapVaultPda: wrapPda,
      whirlpool: wpAddr,
      twapObs: ringAfter1.obs,
      twapLastPriceX64: ringAfter1.lastPriceX64,
      twapLastTimestamp: ringAfter1.lastTs,
      twapLastSlot: ringAfter1.lastSlot,
      twapHead: ringAfter1.head,
      twapCount: ringAfter1.count,
      twapWindowSecs: 120n,
      flags: 0,
      torosolIsA: false,
      pendingSinkAsset: 5_000_000n,
      pendingAddLiqAsset: 5_000_000n,
    })

    const crank2Ts = crank1Ts + 128n // >= 120s window
    const crank2Slot = crank1Slot + 320
    const phase2Actions = planProfitableCranks(buildState(phase2Buf, crank2Slot, crank2Ts), {
      keeper,
      allowWlMaintenanceCranks: true,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 10_000n,
    })
    const phase2Kinds = new Set(phase2Actions.map((a) => a.kind))
    expect(phase2Kinds.has('recenter_to_floor')).toBe(false)
    expect(phase2Kinds.has('crank_adaptive_fee')).toBe(true)

    // Phase 3: After 2nd lag-integrated crank_adaptive_fee at crank2Ts (elapsed=128s >= 120s at LIVE_SPOT_SP ->
    // twap_price_x64(120) === LIVE_SPOT_SP -> dev = 0 bps <= 500 bps!)
    const ringAfter2 = simulateTwapRecord(
      ringAfter1.obs,
      ringAfter1.head,
      ringAfter1.count,
      ringAfter1.lastPriceX64,
      ringAfter1.lastTs,
      crank2Ts,
      BigInt(crank2Slot),
      LIVE_SPOT_SP,
    )
    const phase3Buf = makeDnNSoB1KPairBuffer({
      assetMint: toroUsdcMint,
      wrapVaultPda: wrapPda,
      whirlpool: wpAddr,
      twapObs: ringAfter2.obs,
      twapLastPriceX64: ringAfter2.lastPriceX64,
      twapLastTimestamp: ringAfter2.lastTs,
      twapLastSlot: ringAfter2.lastSlot,
      twapHead: ringAfter2.head,
      twapCount: ringAfter2.count,
      twapWindowSecs: 120n,
      flags: 0,
      torosolIsA: false,
      pendingSinkAsset: 5_000_000n,
      pendingAddLiqAsset: 5_000_000n,
    })

    const nextTs = crank2Ts + 20n
    const nextSlot = crank2Slot + 50
    const phase3Actions = planProfitableCranks(buildState(phase3Buf, nextSlot, nextTs), {
      keeper,
      allowWlMaintenanceCranks: true,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 10_000n,
    })
    const phase3Kinds = new Set(phase3Actions.map((a) => a.kind))
    // TWAP is warm (dev=0 bps, count=5 >= 3): recenter_to_floor + sink + inventory unlock cleanly and warmup stops!
    expect(phase3Kinds.has('recenter_to_floor')).toBe(true)
    expect(phase3Kinds.has('flush_protocol_sink')).toBe(true)
    expect(phase3Kinds.has('rebalance_inventory')).toBe(true)
    expect(phase3Kinds.has('crank_adaptive_fee')).toBe(false)
  })

  test('Cold TWAP ring (count < 3) on non-fee-auth pair triggers warmup until count reaches 3 then goes idle', () => {
    const keeper = Keypair.generate().publicKey
    const toroUsdcMint = Keypair.generate().publicKey
    const [wrapPda] = deriveWrapVaultPda(USDC_MINT, 2n)
    const vault = decodeWrapVault(wrapPda, makeWrapVaultForUsdc(toroUsdcMint, 2n))
    const [pairPda] = deriveManagedPairPda(toroUsdcMint)
    const wpAddr = Keypair.generate().publicKey

    const inRangeWp: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 3000,
      protocolFeeRate: 2500,
      liquidity: 1_000_000_000n,
      sqrtPrice: LIVE_SPOT_SP,
      tickCurrentIndex: 17000, // in-range inside [16728, 17248]
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: toroUsdcMint,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: TOROSOL_MINT,
      tokenVaultB: Keypair.generate().publicKey,
    }

    const coldBuf = makeDnNSoB1KPairBuffer({
      assetMint: toroUsdcMint,
      wrapVaultPda: wrapPda,
      whirlpool: wpAddr,
      twapObs: [{ timestamp: 1_796_100_000n, slot: 476_100_000n, cumPriceX64: 0n }],
      twapLastPriceX64: LIVE_SPOT_SP,
      twapLastTimestamp: 1_796_100_000n,
      twapLastSlot: 476_100_000n,
      twapHead: 0,
      twapCount: 1, // cold (< 3)
      twapWindowSecs: 120n,
      flags: 0,
    })

    const actions = planProfitableCranks(
      {
        programId: TORO_PROTOCOL_PROGRAM_ID,
        slot: 476_100_100,
        epoch: 1102,
        unixTimestamp: 1_796_100_030n,
        protocolConfig: null,
        launchedLsts: [],
        wrapVaults: [vault],
        managedPairs: [decodeManagedPair(pairPda, coldBuf)],
        whirlpools: new Map([[wpAddr.toBase58(), inRangeWp]]),
        whirlpoolsConfigs: new Map(),
        tokenBalances: new Map(),
        withheldByMint: new Map(),
      },
      {
        keeper,
        allowWlMaintenanceCranks: true,
        estimatedTxFeeLamports: 5_000n,
        minProfitLamports: 10_000n,
      },
    )
    const warm = actions.find((a) => a.kind === 'crank_adaptive_fee')
    expect(warm).toBeDefined()
    expect(warm!.description).toContain('twapWarm:dev=0bp/500bp,count=1')

    // Once count === 3 with dev=0 and in-range, non-fee-auth pair does NOT spam crank_adaptive_fee!
    const warmBuf = makeDnNSoB1KPairBuffer({
      assetMint: toroUsdcMint,
      wrapVaultPda: wrapPda,
      whirlpool: wpAddr,
      twapObs: [
        { timestamp: 1_796_100_000n, slot: 476_100_000n, cumPriceX64: 0n },
        { timestamp: 1_796_100_060n, slot: 476_100_150n, cumPriceX64: LIVE_SPOT_SP * 60n },
        { timestamp: 1_796_100_130n, slot: 476_100_325n, cumPriceX64: LIVE_SPOT_SP * 130n },
      ],
      twapLastPriceX64: LIVE_SPOT_SP,
      twapLastTimestamp: 1_796_100_130n,
      twapLastSlot: 476_100_325n,
      twapHead: 2,
      twapCount: 3,
      twapWindowSecs: 120n,
      flags: 0,
    })
    const idleActions = planProfitableCranks(
      {
        programId: TORO_PROTOCOL_PROGRAM_ID,
        slot: 476_100_500,
        epoch: 1102,
        unixTimestamp: 1_796_100_200n,
        protocolConfig: null,
        launchedLsts: [],
        wrapVaults: [vault],
        managedPairs: [decodeManagedPair(pairPda, warmBuf)],
        whirlpools: new Map([[wpAddr.toBase58(), inRangeWp]]),
        whirlpoolsConfigs: new Map(),
        tokenBalances: new Map(),
        withheldByMint: new Map(),
      },
      {
        keeper,
        allowWlMaintenanceCranks: true,
        estimatedTxFeeLamports: 5_000n,
        minProfitLamports: 10_000n,
      },
    )
    expect(idleActions.some((a) => a.kind === 'crank_adaptive_fee')).toBe(false)
  })

  test('OOR pair whose computed floor-anchored target range equals current [tickLower, tickUpper] emits ZERO recenter_to_floor / rebalance_range (#1074 Bug #5)', () => {
    const keeper = Keypair.generate().publicKey
    const toroUsdcMint = Keypair.generate().publicKey
    const [wrapPda] = deriveWrapVaultPda(USDC_MINT, 3n)
    const vault = decodeWrapVault(wrapPda, makeWrapVaultForUsdc(toroUsdcMint, 3n))
    const [pairPda] = deriveManagedPairPda(toroUsdcMint)
    const wpAddr = Keypair.generate().publicKey

    // Exact live DnNSoB1K state post-recenter: spot tick=18738 OOR above [17696, 17960],
    // floor tick=17828 with widths=128 -> target [17696, 17960] === current [17696, 17960]!
    const sameRangeBuf = makeDnNSoB1KPairBuffer({
      assetMint: toroUsdcMint,
      wrapVaultPda: wrapPda,
      whirlpool: wpAddr,
      twapObs: [
        { timestamp: 1_796_200_000n, slot: 476_200_000n, cumPriceX64: 0n },
        { timestamp: 1_796_200_060n, slot: 476_200_150n, cumPriceX64: LIVE_SPOT_SP * 60n },
        { timestamp: 1_796_200_130n, slot: 476_200_325n, cumPriceX64: LIVE_SPOT_SP * 130n },
      ],
      twapLastPriceX64: LIVE_SPOT_SP,
      twapLastTimestamp: 1_796_200_130n,
      twapLastSlot: 476_200_325n,
      twapHead: 2,
      twapCount: 3,
      twapWindowSecs: 120n,
      flags: 0,
      tickLower: 17696,
      tickUpper: 17960,
    })
    sameRangeBuf.writeInt32LE(128, 1424) // lower_width_ticks = 128
    sameRangeBuf.writeInt32LE(128, 1428) // upper_width_ticks = 128
    sameRangeBuf.writeInt32LE(17828, 1436) // last_floor_tick = 17828 -> alignFloor(17700)=17696, alignCeil(17956)=17960

    const oorWp: DecodedOrcaWhirlpool = {
      address: wpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 3000,
      protocolFeeRate: 2500,
      liquidity: 1_000_000_000n,
      sqrtPrice: LIVE_SPOT_SP,
      tickCurrentIndex: 18738, // OOR vs [17696, 17960]
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: toroUsdcMint,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: TOROSOL_MINT,
      tokenVaultB: Keypair.generate().publicKey,
    }

    const baseState: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_275_000,
      epoch: 1102,
      unixTimestamp: 1_796_200_300n,
      protocolConfig: null,
      launchedLsts: [],
      wrapVaults: [vault],
      managedPairs: [decodeManagedPair(pairPda, sameRangeBuf)],
      whirlpools: new Map([[wpAddr.toBase58(), oorWp]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
      withheldByMint: new Map(),
    }

    // Both default (deep drift -> recenter_to_floor) and near-OOR (rebalance_range) MUST skip when target === current!
    const deepActions = planProfitableCranks(baseState, {
      keeper,
      allowWlMaintenanceCranks: true,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 10_000n,
    })
    expect(deepActions.some((a) => a.kind === 'recenter_to_floor')).toBe(false)
    expect(deepActions.some((a) => a.kind === 'rebalance_range')).toBe(false)

    const nearOorWp: DecodedOrcaWhirlpool = { ...oorWp, tickCurrentIndex: 17968 }
    const nearActions = planProfitableCranks(
      { ...baseState, whirlpools: new Map([[wpAddr.toBase58(), nearOorWp]]) },
      {
        keeper,
        allowWlMaintenanceCranks: true,
        estimatedTxFeeLamports: 5_000n,
        minProfitLamports: 10_000n,
      },
    )
    expect(nearActions.some((a) => a.kind === 'recenter_to_floor')).toBe(false)
    expect(nearActions.some((a) => a.kind === 'rebalance_range')).toBe(false)

    // Once lastFloorTick actually moves (e.g. 17828 -> 17900 => [17768, 18032] != [17696, 17960]), recenter fires!
    const movedFloorBuf = Buffer.from(sameRangeBuf)
    movedFloorBuf.writeInt32LE(17900, 1436)
    const movedActions = planProfitableCranks(
      { ...baseState, managedPairs: [decodeManagedPair(pairPda, movedFloorBuf)] },
      {
        keeper,
        allowWlMaintenanceCranks: true,
        estimatedTxFeeLamports: 5_000n,
        minProfitLamports: 10_000n,
      },
    )
    expect(movedActions.some((a) => a.kind === 'recenter_to_floor')).toBe(true)
  })
})
