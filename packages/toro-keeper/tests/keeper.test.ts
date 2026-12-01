import crypto from 'crypto'
import { describe, expect, test } from 'bun:test'
import { Keypair, PublicKey } from '@solana/web3.js'
import { getAssociatedTokenAddressSync } from '@solana/spl-token'
import {
  ACCOUNT_DISCRIM,
  DEFAULT_SOL_DEPLOY_FLOOR_SOL,
  EDGE_TIER_EMPIRE_263K,
  EDGE_TIER_MEMBER,
  EDGE_TIER_PYTH_VERIFIED,
  EMPIRE_CONFIG_AUTHORITY_12NQ,
  EMPIRE_DEFAULT_ORCA_CONFIG,
  GRAPH_MODE_DEPTH,
  GRAPH_MODE_WIDTH_EXPAND,
  IX_DISCRIM,
  MAX_CRANK_TIP_BPS,
  ORCA_MAINNET_WHIRLPOOLS_CONFIG,
  PYTH_PRICE_UPDATE_V2_DISC,
  PYTH_RECEIVER_PROGRAM_ID,
  TOKEN_2022_PROGRAM_ID,
  TOROSOL_MINT,
  TOROSOL_STAKE_POOL,
  TOROSOL_STAKE_POOL_PROGRAM,
  TORO_PROTOCOL_PROGRAM_ID,
  WSOL_MINT,
  deriveEventAuthorityPda,
  deriveLaunchedLstPda,
  deriveManagedPairPda,
  deriveProtocolConfigPda,
  deriveWrapVaultPda,
} from '../src/constants.js'
import {
  LAUNCHED_LST_SIZE,
  MANAGED_PAIR_SIZE,
  PROTOCOL_CONFIG_SIZE,
  WRAP_VAULT_SIZE,
  buildMemberMintMap,
  decodeLaunchedLst,
  decodeManagedPair,
  decodeProtocolConfig,
  decodeWrapVault,
  parsePythPriceUpdateV2,
  verifyPythPriceFreshAndTight,
  type DecodedLaunchedLst,
  type DecodedManagedPair,
  type DecodedOrcaWhirlpool,
  type DecodedProtocolConfig,
  type DecodedWrapVault,
  type DiscoveredProtocolState,
} from '../src/discovery.js'
import {
  buildCrank6040Ix,
  buildCrankEpochStakePoolIx,
  buildCrankHarvestAndBurnIx,
  buildFlushWsolProtocolFeesIx,
  buildHandleGraphIx,
  buildRebalanceInventoryIx,
  buildWrapCrankHarvestAndBurnIx,
  computeWrapDutchAuctionPrice,
  decideGraphLeg,
  evaluateProfitability,
  planProfitableCranks,
  rankGraphExpansionCandidates,
  type GraphEdgeCandidate,
} from '../src/planner.js'
import { V1_MAX_TX_BYTES, V1_VERSION_PREFIX, compileAndSignTransactionV1, inspectTransactionV1Wire } from '../src/txv1.js'
import { checkSidecarBalanceFloor, generateLaunchdPlist, resolveSidecarConfig } from '../src/splice.js'
import { formatCliHelp, parseCliArgs } from '../src/cli.js'

// =============================================================================
// Synthetic Fixture Builders (Bit-Exact Zero-Copy Pod Layouts)
// =============================================================================

const FAKE_BLOCKHASH = Keypair.generate().publicKey.toBase58()

function makeProtocolConfigBuffer(authority: PublicKey): Buffer {
  const buf = Buffer.alloc(PROTOCOL_CONFIG_SIZE)
  Buffer.from(ACCOUNT_DISCRIM.ProtocolConfig).copy(buf, 0)
  TOROSOL_MINT.toBuffer().copy(buf, 8)
  TOROSOL_STAKE_POOL.toBuffer().copy(buf, 40)
  TOROSOL_STAKE_POOL_PROGRAM.toBuffer().copy(buf, 72)
  authority.toBuffer().copy(buf, 104)
  buf.writeBigUInt64LE(10_000_000n, 136) // launch_fee_lamports
  buf.writeBigUInt64LE(5_000_000_000n, 144) // total_torosol_burned
  buf.writeBigUInt64LE(12_000_000_000n, 152) // total_sol_burned_to_sink
  buf.writeBigUInt64LE(7n, 160) // total_launches
  buf.writeBigUInt64LE(3n, 168) // total_wraps
  buf.writeBigUInt64LE(10n, 176) // total_managed_pairs
  buf.writeUInt16LE(1000, 184) // protocol_fee_bps
  buf.writeUInt16LE(150, 186) // crank_tip_bps
  buf.writeUInt16LE(6000, 188) // burn_share_bps
  buf.writeUInt16LE(4000, 190) // add_liq_share_bps
  buf.writeUInt16LE(15, 192) // router_fee_bps
  buf.writeUInt8(2, 194) // aggro_preset = MostAggro
  buf.writeUInt8(254, 195) // bump
  buf.writeUInt8(253, 196) // sink_bump
  return buf
}

function makeLaunchedLstBuffer(mint: PublicKey, creator: PublicKey): Buffer {
  const buf = Buffer.alloc(LAUNCHED_LST_SIZE)
  const [pairPda] = deriveManagedPairPda(mint)
  Buffer.from(ACCOUNT_DISCRIM.LaunchedLst).copy(buf, 0)
  mint.toBuffer().copy(buf, 8)
  Keypair.generate().publicKey.toBuffer().copy(buf, 40) // stake_pool
  TOROSOL_STAKE_POOL_PROGRAM.toBuffer().copy(buf, 72)
  Keypair.generate().publicKey.toBuffer().copy(buf, 104) // withdraw_authority
  Keypair.generate().publicKey.toBuffer().copy(buf, 136) // reserve_stake
  Keypair.generate().publicKey.toBuffer().copy(buf, 168) // validator_list
  Keypair.generate().publicKey.toBuffer().copy(buf, 200) // manager_fee_account
  TOROSOL_MINT.toBuffer().copy(buf, 232) // paired_quote_mint
  pairPda.toBuffer().copy(buf, 264)
  creator.toBuffer().copy(buf, 296)
  buf.writeBigUInt64LE(500_000n, 384) // min_harvest_threshold
  buf.writeBigInt64LE(1_700_000_000n, 392) // last_harvest_ts
  buf.writeBigUInt64LE(700n, 400) // last_epoch_cranked
  buf.writeUInt32LE(60, 408) // min_crank_cooldown_secs
  buf.writeUInt16LE(250, 412) // transfer_fee_bps
  buf.writeUInt16LE(500, 414) // creator_harvest_bps
  buf.writeUInt16LE(6000, 416) // burn_share_bps
  buf.writeUInt16LE(4000, 418) // add_liq_share_bps
  buf.writeUInt16LE(300, 420) // max_spot_twap_dev_bps
  buf.writeUInt8(2, 422) // MostAggro
  buf.writeUInt8(9, 423) // decimals
  buf.writeUInt8(251, 424) // bump
  buf.writeUInt8(1, 425) // has_managed_pair
  buf.writeUInt8(0, 426) // transfer_hook_enabled
  return buf
}

function makeWrapVaultBuffer(unwrappedMint: PublicKey, wrappedMint: PublicKey, vaultId: bigint): Buffer {
  const buf = Buffer.alloc(WRAP_VAULT_SIZE)
  Buffer.from(ACCOUNT_DISCRIM.WrapVault).copy(buf, 0)
  unwrappedMint.toBuffer().copy(buf, 8)
  TOKEN_2022_PROGRAM_ID.toBuffer().copy(buf, 40)
  wrappedMint.toBuffer().copy(buf, 72)
  Keypair.generate().publicKey.toBuffer().copy(buf, 104) // escrow
  Keypair.generate().publicKey.toBuffer().copy(buf, 136) // fee_vault
  Keypair.generate().publicKey.toBuffer().copy(buf, 168) // protocol_fee_treasury
  Keypair.generate().publicKey.toBuffer().copy(buf, 200) // creator
  Keypair.generate().publicKey.toBuffer().copy(buf, 232) // creator_fee_account
  Keypair.generate().publicKey.toBuffer().copy(buf, 264) // managed_pair
  buf.writeBigUInt64LE(vaultId, 296)
  buf.writeBigUInt64LE(1_000_000_000n, 304) // max_fee
  buf.writeBigUInt64LE(1_000n, 312) // min_initial_wrap
  buf.writeBigUInt64LE(500_000n, 320) // min_harvest_threshold
  buf.writeBigInt64LE(1_700_000_000n, 392) // auction_start_ts
  buf.writeBigUInt64LE(86_400n, 400) // auction_duration_secs
  buf.writeBigUInt64LE(10_000_000n, 408) // auction_start_price_torosol
  buf.writeBigUInt64LE(100_000n, 416) // auction_min_torosol_bid
  buf.writeUInt16LE(1000, 1720) // protocol_fee_bps
  buf.writeUInt16LE(150, 1722) // crank_tip_bps
  buf.writeUInt16LE(500, 1724) // creator_harvest_bps
  buf.writeUInt16LE(6000, 1726) // burn_share_bps
  buf.writeUInt8(2, 1728) // aggro_preset
  buf.writeUInt8(0, 1729) // enable_transfer_hook
  buf.writeUInt8(9, 1730) // unwrapped_decimals
  buf.writeUInt8(250, 1731) // bump
  buf.writeUInt8(2, 1736) // wrap_depth = 2 (recursive PR #694 shield stacking)
  return buf
}

function makeManagedPairBuffer(assetMint: PublicKey, whirlpool: PublicKey): Buffer {
  const buf = Buffer.alloc(MANAGED_PAIR_SIZE)
  Buffer.from(ACCOUNT_DISCRIM.ManagedPair).copy(buf, 0)
  buf.writeBigInt64LE(1_700_000_100n, 1048) // twap_ring.last_timestamp
  buf.writeBigUInt64LE(300_000_000n, 1056) // twap_ring.last_slot
  buf.writeUInt16LE(50, 1080) // whirlpool_fee_lever.current_bps
  buf.writeUInt8(2, 1094) // Hybrid
  buf.writeUInt16LE(6000, 1104) // burn_split_lever.current_bps
  buf.writeBigUInt64LE(10_000_000n, 1264) // pending_add_liq_asset
  buf.writeBigUInt64LE(10_000_000n, 1272) // pending_add_liq_torosol
  buf.writeBigUInt64LE(5_000_000n, 1280) // pending_protocol_sink_asset
  buf.writeBigUInt64LE(8_000_000n, 1288) // pending_slot_ref_asset
  buf.writeBigUInt64LE(2_000_000n, 1296) // pending_slot_ref_torosol
  buf.writeBigUInt64LE(1_000_000n, 1352) // min_harvest_threshold
  buf.writeBigInt64LE(30n, 1360) // min_crank_cooldown_secs
  buf.writeBigUInt64LE(500_000n, 1376) // keeper_bounty_pool_asset
  buf.writeBigUInt64LE(5_000_000n, 1384) // keeper_bounty_pool_torosol
  buf.writeBigUInt64LE(20_000_000n, 1392) // depth_allocated_total
  buf.writeBigUInt64LE(10_000_000n, 1400) // width_allocated_total
  buf.writeBigUInt64LE(1_000_000n, 1408) // min_expand_surplus
  buf.writeInt32LE(-1280, 1416) // tick_lower
  buf.writeInt32LE(1280, 1420) // tick_upper
  buf.writeInt32LE(64, 1440) // tick_spacing_i32
  buf.writeUInt16LE(64, 1448) // tick_spacing
  buf.writeUInt16LE(500, 1450) // creator_harvest_bps
  buf.writeUInt16LE(150, 1452) // crank_tip_bps
  buf.writeUInt16LE(1000, 1454) // protocol_fee_bps_floor
  buf.writeUInt16LE(300, 1456) // max_spot_twap_dev_bps
  buf.writeUInt16LE(500, 1458) // inventory_imbalance_bps
  buf.writeUInt16LE(180, 1460) // keeper_bounty_bps
  buf.writeUInt16LE(1, 1462) // bridge_edges_count
  assetMint.toBuffer().copy(buf, 1464)
  TOROSOL_MINT.toBuffer().copy(buf, 1496)
  Keypair.generate().publicKey.toBuffer().copy(buf, 1528) // backing_account
  TOROSOL_STAKE_POOL_PROGRAM.toBuffer().copy(buf, 1560) // backing_program
  whirlpool.toBuffer().copy(buf, 1592)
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
  buf.writeUInt8(0, 1976) // pair_kind = StakePoolLst
  buf.writeUInt8(1, 1977) // torosol_is_a = true
  buf.writeUInt8(9, 1978) // asset_decimals
  buf.writeUInt8(249, 1979) // bump
  buf.writeUInt8(248, 1980) // sol_bridge_bump
  buf.writeUInt8(1, 1981) // graph_expand_enabled = true
  return buf
}

function makePythPriceUpdateV2Buffer(params: {
  verificationLevel: number
  price: bigint
  conf: bigint
  expo: number
  publishTime: bigint
}): Buffer {
  const buf = Buffer.alloc(134)
  Buffer.from(PYTH_PRICE_UPDATE_V2_DISC).copy(buf, 0)
  Keypair.generate().publicKey.toBuffer().copy(buf, 8)
  buf.writeUInt8(params.verificationLevel, 40)
  crypto.randomBytes(32).copy(buf, 41)
  buf.writeBigInt64LE(params.price, 73)
  buf.writeBigUInt64LE(params.conf, 81)
  buf.writeInt32LE(params.expo, 89)
  buf.writeBigInt64LE(params.publishTime, 93)
  return buf
}

function makeWhirlpool(
  mintA: PublicKey,
  mintB: PublicKey,
  config: PublicKey,
  liquidity: bigint,
): DecodedOrcaWhirlpool {
  return {
    address: Keypair.generate().publicKey,
    whirlpoolsConfig: config,
    tickSpacing: 64,
    feeRate: 500,
    protocolFeeRate: 2500,
    liquidity,
    sqrtPrice: 1n << 64n,
    tickCurrentIndex: 0,
    protocolFeeOwedA: 0n,
    protocolFeeOwedB: 0n,
    tokenMintA: mintA,
    tokenVaultA: Keypair.generate().publicKey,
    tokenMintB: mintB,
    tokenVaultB: Keypair.generate().publicKey,
  }
}

// =============================================================================
// 1. Account Discriminators & Zero-Copy Pod Decoders
// =============================================================================

describe('discovery Pod decoders & Pyth PriceUpdateV2 verification', () => {
  test('decodes ProtocolConfig, LaunchedLst, WrapVault, ManagedPair bit-exactly', () => {
    const authority = Keypair.generate().publicKey
    const [cfgPda] = deriveProtocolConfigPda()
    const cfg = decodeProtocolConfig(cfgPda, makeProtocolConfigBuffer(authority))
    expect(cfg.torosolMint.equals(TOROSOL_MINT)).toBe(true)
    expect(cfg.authority.equals(authority)).toBe(true)
    expect(cfg.crankTipBps).toBe(150)
    expect(cfg.aggroPreset).toBe(2)
    expect(cfg.totalTorosolBurned).toBe(5_000_000_000n)

    const lstMint = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const lst = decodeLaunchedLst(lstPda, makeLaunchedLstBuffer(lstMint, authority))
    expect(lst.mint.equals(lstMint)).toBe(true)
    expect(lst.pairedQuoteMint.equals(TOROSOL_MINT)).toBe(true)
    expect(lst.minHarvestThreshold).toBe(500_000n)
    expect(lst.minCrankCooldownSecs).toBe(60)
    expect(lst.hasManagedPair).toBe(true)

    const wrappedMint = Keypair.generate().publicKey
    const [wrapPda] = deriveWrapVaultPda(WSOL_MINT, 7n)
    const vault = decodeWrapVault(wrapPda, makeWrapVaultBuffer(WSOL_MINT, wrappedMint, 7n))
    expect(TORO_PROTOCOL_PROGRAM_ID.toBase58()).toBe('toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG')
    expect(vault.unwrappedMint.equals(WSOL_MINT)).toBe(true)
    expect(vault.wrappedMint.equals(wrappedMint)).toBe(true)
    expect(vault.vaultId).toBe(7n)
    expect(vault.crankTipBps).toBe(150)
    expect(vault.protocolFeeBps).toBe(1000)
    expect(vault.wrapDepth).toBe(2)

    const wp = Keypair.generate().publicKey
    const [pairPda] = deriveManagedPairPda(lstMint)
    const pair = decodeManagedPair(pairPda, makeManagedPairBuffer(lstMint, wp))
    expect(pair.assetMint.equals(lstMint)).toBe(true)
    expect(pair.whirlpool.equals(wp)).toBe(true)
    expect(pair.depthAllocatedTotal).toBe(20_000_000n)
    expect(pair.widthAllocatedTotal).toBe(10_000_000n)
    expect(pair.minExpandSurplus).toBe(1_000_000n)
    expect(pair.keeperBountyBps).toBe(180)
    expect(pair.graphExpandEnabled).toBe(true)
    expect(pair.torosolIsA).toBe(true)
  })

  test('validates Pyth PriceUpdateV2 freshness, verificationLevel, owner, and <= 5% conf band', () => {
    const addr = Keypair.generate().publicKey
    const now = 1_750_000_000n

    const freshBuf = makePythPriceUpdateV2Buffer({
      verificationLevel: 1,
      price: 15_000_000_000n,
      conf: 50_000_000n, // 33 bps
      expo: -8,
      publishTime: now - 12n,
    })
    const parsed = parsePythPriceUpdateV2(addr, freshBuf, PYTH_RECEIVER_PROGRAM_ID)
    const ok = verifyPythPriceFreshAndTight(parsed, now)
    expect(ok.valid).toBe(true)
    expect(ok.ageSecs).toBe(12n)
    expect(ok.confBps).toBe(33n)

    // Wrong owner rejected
    expect(() => parsePythPriceUpdateV2(addr, freshBuf, Keypair.generate().publicKey)).toThrow()

    // Stale > 120s rejected
    const staleParsed = parsePythPriceUpdateV2(
      addr,
      makePythPriceUpdateV2Buffer({
        verificationLevel: 1,
        price: 15_000_000_000n,
        conf: 10_000_000n,
        expo: -8,
        publishTime: now - 180n,
      }),
    )
    expect(verifyPythPriceFreshAndTight(staleParsed, now).valid).toBe(false)

    // Wide confidence (> 500 bps) rejected
    const wideParsed = parsePythPriceUpdateV2(
      addr,
      makePythPriceUpdateV2Buffer({
        verificationLevel: 1,
        price: 10_000n,
        conf: 600n, // 600 bps = 6%
        expo: -8,
        publishTime: now - 5n,
      }),
    )
    expect(verifyPythPriceFreshAndTight(wideParsed, now).valid).toBe(false)

    // Partial verificationLevel != 1 rejected
    const partialParsed = parsePythPriceUpdateV2(
      addr,
      makePythPriceUpdateV2Buffer({
        verificationLevel: 0,
        price: 15_000_000_000n,
        conf: 10_000_000n,
        expo: -8,
        publishTime: now - 5n,
      }),
    )
    expect(verifyPythPriceFreshAndTight(partialParsed, now).valid).toBe(false)

    // Small mainnet Pythnet future clock lead (<= +15s) accepted, extreme future skew (> +15s) rejected
    const smallLead = parsePythPriceUpdateV2(
      addr,
      makePythPriceUpdateV2Buffer({
        verificationLevel: 1,
        price: 15_000_000_000n,
        conf: 10_000_000n,
        expo: -8,
        publishTime: now + 5n,
      }),
    )
    expect(verifyPythPriceFreshAndTight(smallLead, now).valid).toBe(true)

    const extremeFuture = parsePythPriceUpdateV2(
      addr,
      makePythPriceUpdateV2Buffer({
        verificationLevel: 1,
        price: 15_000_000_000n,
        conf: 10_000_000n,
        expo: -8,
        publishTime: now + 60n,
      }),
    )
    expect(verifyPythPriceFreshAndTight(extremeFuture, now).valid).toBe(false)
  })
})

// =============================================================================
// 2. handle_graph 50/50 Width-vs-Depth Engine & Strict Tier 0 > 1 > 2 Ranking
// =============================================================================

describe('handle_graph 50/50 Width-vs-Depth & 3-tier ranking', () => {
  test('decideGraphLeg enforces 50/50 balance and Tier 0 +50bp bonus capped at 250bp', () => {
    // Width lagging behind Depth -> Width expand activates, Tier 0 gets +50bp bonus
    const w0 = decideGraphLeg({
      expandWidth: true,
      graphExpandEnabled: true,
      surplus: 10_000_000n,
      minExpandSurplus: 1_000_000n,
      depthAllocatedTotal: 20_000_000n,
      widthAllocatedTotal: 10_000_000n,
      edgeTier: EDGE_TIER_MEMBER,
      baseBountyBps: 180,
    })
    expect(w0.mode).toBe(GRAPH_MODE_WIDTH_EXPAND)
    expect(w0.maxBudget).toBe(10_000_000n)
    expect(w0.effBountyBps).toBe(230) // 180 + 50

    // Tier 0 bonus strictly capped at MAX_CRANK_TIP_BPS (250)
    const capped = decideGraphLeg({
      expandWidth: true,
      graphExpandEnabled: true,
      surplus: 10_000_000n,
      minExpandSurplus: 1_000_000n,
      depthAllocatedTotal: 20_000_000n,
      widthAllocatedTotal: 20_000_000n,
      edgeTier: EDGE_TIER_MEMBER,
      baseBountyBps: 230,
    })
    expect(capped.mode).toBe(GRAPH_MODE_WIDTH_EXPAND)
    expect(capped.maxBudget).toBe(5_000_000n) // 50% of surplus when depth == width
    expect(capped.effBountyBps).toBe(MAX_CRANK_TIP_BPS)

    // Tier 1 / Tier 2 do NOT receive the +50bp member bonus
    const t1 = decideGraphLeg({
      expandWidth: true,
      graphExpandEnabled: true,
      surplus: 10_000_000n,
      minExpandSurplus: 1_000_000n,
      depthAllocatedTotal: 20_000_000n,
      widthAllocatedTotal: 15_000_000n,
      edgeTier: EDGE_TIER_EMPIRE_263K,
      baseBountyBps: 180,
    })
    expect(t1.mode).toBe(GRAPH_MODE_WIDTH_EXPAND)
    expect(t1.effBountyBps).toBe(180)

    // Width already ahead of Depth -> strictly falls back to Depth leg!
    const depthFallback = decideGraphLeg({
      expandWidth: true,
      graphExpandEnabled: true,
      surplus: 10_000_000n,
      minExpandSurplus: 1_000_000n,
      depthAllocatedTotal: 10_000_000n,
      widthAllocatedTotal: 12_000_000n,
      edgeTier: EDGE_TIER_MEMBER,
      baseBountyBps: 180,
    })
    expect(depthFallback.mode).toBe(GRAPH_MODE_DEPTH)
    expect(depthFallback.maxBudget).toBe(10_000_000n)
    expect(depthFallback.effBountyBps).toBe(180)
  })

  test('rankGraphExpansionCandidates strictly prioritizes Tier 0 > Tier 1 > Tier 2 and drops invalid pools', () => {
    const assetMint = Keypair.generate().publicKey
    const memberQuoteMint = Keypair.generate().publicKey
    const empireQuoteMint = Keypair.generate().publicKey
    const pythQuoteMint = Keypair.generate().publicKey
    const junkQuoteMint = Keypair.generate().publicKey
    const now = 1_750_000_000n

    const [pairPda] = deriveManagedPairPda(assetMint)
    const pair = decodeManagedPair(pairPda, makeManagedPairBuffer(assetMint, Keypair.generate().publicKey))
    const [memberLstPda] = deriveLaunchedLstPda(memberQuoteMint)
    const memberLst = decodeLaunchedLst(
      memberLstPda,
      makeLaunchedLstBuffer(memberQuoteMint, Keypair.generate().publicKey),
    )

    const memberMintMap = buildMemberMintMap({
      launchedLsts: [memberLst],
      wrapVaults: [],
      managedPairs: [pair],
    })

    const mkCand = (wp: DecodedOrcaWhirlpool, extra?: Partial<GraphEdgeCandidate>): GraphEdgeCandidate => ({
      whirlpool: wp,
      targetPosition: Keypair.generate().publicKey,
      targetPositionTokenAccount: Keypair.generate().publicKey,
      pdaAtaA: Keypair.generate().publicKey,
      pdaAtaB: Keypair.generate().publicKey,
      tickLower: -640,
      tickUpper: 640,
      isNewEdge: true,
      ...extra,
    })

    const pythValid = parsePythPriceUpdateV2(
      Keypair.generate().publicKey,
      makePythPriceUpdateV2Buffer({
        verificationLevel: 1,
        price: 100_000_000n,
        conf: 100_000n,
        expo: -8,
        publishTime: now - 10n,
      }),
    )

    const pythStale = parsePythPriceUpdateV2(
      Keypair.generate().publicKey,
      makePythPriceUpdateV2Buffer({
        verificationLevel: 1,
        price: 100_000_000n,
        conf: 100_000n,
        expo: -8,
        publishTime: now - 500n,
      }),
    )

    const ranked = rankGraphExpansionCandidates({
      pair,
      memberMintMap,
      nowUnixSecs: now,
      candidates: [
        // Tier 2 with huge liquidity: MUST rank BELOW Tier 0 & Tier 1!
        mkCand(makeWhirlpool(TOROSOL_MINT, pythQuoteMint, ORCA_MAINNET_WHIRLPOOLS_CONFIG, 999_999_999n), {
          pythPriceUpdate: pythValid,
        }),
        // Tier 1 Empire 12Nqk2jy via feeAuthority match
        mkCand(makeWhirlpool(assetMint, empireQuoteMint, Keypair.generate().publicKey, 50_000_000n), {
          whirlpoolsConfig: {
            address: Keypair.generate().publicKey,
            feeAuthority: EMPIRE_CONFIG_AUTHORITY_12NQ,
            collectProtocolFeesAuthority: EMPIRE_CONFIG_AUTHORITY_12NQ,
            rewardEmissionsSuperAuthority: EMPIRE_CONFIG_AUTHORITY_12NQ,
            defaultProtocolFeeRate: 2500,
          },
        }),
        // Invalid stale Pyth on canonical Orca: MUST be dropped!
        mkCand(makeWhirlpool(TOROSOL_MINT, junkQuoteMint, ORCA_MAINNET_WHIRLPOOLS_CONFIG, 500_000_000n), {
          pythPriceUpdate: pythStale,
        }),
        // Tier 0 Ecosystem member (even with smaller liquidity: MUST rank #1!)
        mkCand(makeWhirlpool(assetMint, memberQuoteMint, ORCA_MAINNET_WHIRLPOOLS_CONFIG, 1_000_000n)),
      ],
    })

    expect(ranked.length).toBe(3)
    expect(ranked[0].edgeTier).toBe(EDGE_TIER_MEMBER)
    expect(ranked[0].counterpartyMint.equals(memberQuoteMint)).toBe(true)
    expect(ranked[0].counterpartyMemberPda?.equals(memberLstPda)).toBe(true)
    expect(ranked[1].edgeTier).toBe(EDGE_TIER_EMPIRE_263K)
    expect(ranked[1].counterpartyMint.equals(empireQuoteMint)).toBe(true)
    expect(ranked[2].edgeTier).toBe(EDGE_TIER_PYTH_VERIFIED)
    expect(ranked[2].counterpartyMint.equals(pythQuoteMint)).toBe(true)
  })
})

// =============================================================================
// 3. 0x81 TransactionV1 Compilation + Exact Instruction Wire Layouts
// =============================================================================

describe('0x81 TransactionV1 compilation across all keeper instructions', () => {
  test('compiles 1x <= 4,096 B 0x81 TransactionV1 for handle_graph, crank_60_40, launchpad, and wrap cranks', () => {
    const keeper = Keypair.generate()
    const creator = Keypair.generate().publicKey
    const lstMint = Keypair.generate().publicKey
    const wrappedMint = Keypair.generate().publicKey
    const wp = Keypair.generate().publicKey

    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const lst = decodeLaunchedLst(lstPda, makeLaunchedLstBuffer(lstMint, creator))
    const [wrapPda] = deriveWrapVaultPda(WSOL_MINT, 1n)
    const vault = decodeWrapVault(wrapPda, makeWrapVaultBuffer(WSOL_MINT, wrappedMint, 1n))
    const [pairPda] = deriveManagedPairPda(lstMint)
    const pair = decodeManagedPair(pairPda, makeManagedPairBuffer(lstMint, wp))

    const keeperLstAta = getAssociatedTokenAddressSync(lstMint, keeper.publicKey, false, TOKEN_2022_PROGRAM_ID)
    const keeperToroAta = getAssociatedTokenAddressSync(TOROSOL_MINT, keeper.publicKey, false, TOKEN_2022_PROGRAM_ID)
    const [eventAuth] = deriveEventAuthorityPda()

    const handleGraphIx = buildHandleGraphIx({
      caller: keeper.publicKey,
      pair,
      targetWhirlpool: pair.whirlpool,
      targetWhirlpoolsConfig: pair.whirlpoolsConfig,
      targetPosition: pair.position,
      targetPositionTokenAccount: pair.positionTokenAccount,
      targetMintA: TOROSOL_MINT,
      targetMintB: pair.assetMint,
      pdaAtaA: pair.pairTorosolAta,
      pdaAtaB: pair.pairAssetAta,
      targetVaultA: pair.tokenVaultA,
      targetVaultB: pair.tokenVaultB,
      tickArrayLower: Keypair.generate().publicKey,
      tickArrayUpper: Keypair.generate().publicKey,
      callerBountyTorosolAta: keeperToroAta,
      expandWidth: true,
      isNewEdge: true,
    })

    // Exact handle_graph wire check: 13 bytes payload, disc 30, 23 + 2 #[event_cpi] accounts
    expect(handleGraphIx.data.length).toBe(13)
    expect(handleGraphIx.data[0]).toBe(IX_DISCRIM.handle_graph)
    expect(handleGraphIx.data[1]).toBe(1)
    expect(handleGraphIx.data[2]).toBe(1)
    expect(handleGraphIx.keys.length).toBe(25)
    expect(handleGraphIx.keys[23].pubkey.equals(eventAuth)).toBe(true)
    expect(handleGraphIx.keys[24].pubkey.equals(TORO_PROTOCOL_PROGRAM_ID)).toBe(true)

    const epochIx = buildCrankEpochStakePoolIx({
      cranker: keeper.publicKey,
      launchedLst: lst,
      crankerLstAta: keeperLstAta,
    })
    // CrankEpochStakePool has NO #[event_cpi] tail (13 accounts, 1-byte disc 50)
    expect(epochIx.data.length).toBe(1)
    expect(epochIx.data[0]).toBe(IX_DISCRIM.crank_epoch_stake_pool)
    expect(epochIx.keys.length).toBe(13)

    const allIxs = [
      handleGraphIx,
      epochIx,
      buildCrankHarvestAndBurnIx({ cranker: keeper.publicKey, launchedLst: lst, crankerLstAta: keeperLstAta }),
      buildWrapCrankHarvestAndBurnIx({ cranker: keeper.publicKey, wrapVault: vault }),
      buildFlushWsolProtocolFeesIx({ cranker: keeper.publicKey, wrapVault: vault, minTorosolBurned: 1n }),
      buildCrank6040Ix({
        caller: keeper.publicKey,
        pair,
        callerTipAssetAta: keeperLstAta,
        callerTipTorosolAta: keeperToroAta,
      }),
      buildRebalanceInventoryIx({
        caller: keeper.publicKey,
        pair,
        assetReserveStake: Keypair.generate().publicKey,
        assetManagerFeeAccount: Keypair.generate().publicKey,
        callerBountyTorosolAta: keeperToroAta,
      }),
    ]

    for (const ix of allIxs) {
      const compiled = compileAndSignTransactionV1({
        feePayer: keeper,
        recentBlockhash: FAKE_BLOCKHASH,
        instructions: [ix],
        config: { computeUnitLimit: 400_000 },
      })
      const wire = inspectTransactionV1Wire(compiled.signedTxBytes)
      expect(wire.ok).toBe(true)
      expect(wire.versionByte).toBe(V1_VERSION_PREFIX)
      expect(wire.isV1).toBe(true)
      expect(wire.totalBytes).toBeLessThanOrEqual(V1_MAX_TX_BYTES)
      expect(wire.fitsV1Limit).toBe(true)
      expect(wire.numSigners).toBe(1)
      expect(wire.numInstructions).toBe(1)
    }
  })
})

// =============================================================================
// 4. Net-Profit Gate, Dutch Auction Math, Sidecar 0.25 SOL Floor, & CLI Safety
// =============================================================================

describe('profitability planner, 331n sidecar guard, and fail-closed CLI', () => {
  test('net-profit gate filters unprofitable dust and prioritizes highest net profit first', () => {
    expect(evaluateProfitability(12_000n, 5_000n, 10_000n).profitable).toBe(false)
    expect(evaluateProfitability(25_000n, 5_000n, 10_000n).profitable).toBe(true)

    const keeper = Keypair.generate().publicKey
    const lstMint = Keypair.generate().publicKey
    const [cfgPda] = deriveProtocolConfigPda()
    const protocolConfig: DecodedProtocolConfig = decodeProtocolConfig(
      cfgPda,
      makeProtocolConfigBuffer(Keypair.generate().publicKey),
    )
    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const lst: DecodedLaunchedLst = decodeLaunchedLst(
      lstPda,
      makeLaunchedLstBuffer(lstMint, Keypair.generate().publicKey),
    )
    const wpObj = makeWhirlpool(TOROSOL_MINT, lstMint, EMPIRE_DEFAULT_ORCA_CONFIG, 50_000_000n)
    const [pairPda] = deriveManagedPairPda(lstMint)
    const pair: DecodedManagedPair = decodeManagedPair(pairPda, makeManagedPairBuffer(lstMint, wpObj.address))

    const lstFeeAta = getAssociatedTokenAddressSync(lst.mint, lst.address, true, TOKEN_2022_PROGRAM_ID)
    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 300_000_500,
      epoch: 705,
      unixTimestamp: 1_700_005_000n,
      protocolConfig,
      launchedLsts: [lst],
      wrapVaults: [],
      managedPairs: [pair],
      whirlpools: new Map([[wpObj.address.toBase58(), wpObj]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map([
        [lstFeeAta.toBase58(), { address: lstFeeAta, mint: lst.mint, owner: lst.address, amount: 50_000_000n }],
      ]),
    }

    const actions = planProfitableCranks(state, {
      keeper,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 10_000n,
    })

    expect(actions.length).toBeGreaterThanOrEqual(3)
    expect(actions.some((a) => a.kind === 'handle_graph')).toBe(true)
    expect(actions.some((a) => a.kind === 'crank_60_40')).toBe(true)
    expect(actions.some((a) => a.kind === 'crank_harvest_and_burn')).toBe(true)
    // Strictly sorted by descending netProfitLamports
    for (let i = 1; i < actions.length; i += 1) {
      expect(actions[i - 1].profitability.netProfitLamports >= actions[i].profitability.netProfitLamports).toBe(true)
    }

    // Extreme minProfitLamports filters EVERYTHING out
    const blocked = planProfitableCranks(state, {
      keeper,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 100_000_000_000n,
    })
    expect(blocked.length).toBe(0)
  })

  test('computes linear WrapVault Dutch auction price decay accurately', () => {
    const [wrapPda] = deriveWrapVaultPda(WSOL_MINT, 2n)
    const vault: DecodedWrapVault = decodeWrapVault(
      wrapPda,
      makeWrapVaultBuffer(WSOL_MINT, Keypair.generate().publicKey, 2n),
    )
    expect(computeWrapDutchAuctionPrice(vault, vault.auctionStartTs)).toBe(10_000_000n)
    expect(computeWrapDutchAuctionPrice(vault, vault.auctionStartTs + 43_200n)).toBe(5_050_000n)
    expect(computeWrapDutchAuctionPrice(vault, vault.auctionStartTs + 200_000n)).toBe(100_000n)
  })

  test('enforces ancient 331n sidecar SOL_DEPLOY_FLOOR = 0.25 SOL and clean launchd XML', () => {
    const below = checkSidecarBalanceFloor(249_999_999n, DEFAULT_SOL_DEPLOY_FLOOR_SOL)
    expect(below.allowed).toBe(false)
    expect(below.headroomLamports).toBe(0n)

    const above = checkSidecarBalanceFloor(500_000_000n, DEFAULT_SOL_DEPLOY_FLOOR_SOL)
    expect(above.allowed).toBe(true)
    expect(above.headroomLamports).toBe(250_000_000n)

    const envCfg = resolveSidecarConfig({ TORO_KEEPER_FLOOR_SOL: '0.05' }, true)
    expect(envCfg.floorSol).toBe(DEFAULT_SOL_DEPLOY_FLOOR_SOL)

    const plist = generateLaunchdPlist({
      rpcUrl: 'https://rpc.example.com?a=1&b=2',
      keypairPath: '/etc/toro/keeper.json',
      execute: false,
    })
    expect(plist).toContain('<plist version="1.0">')
    expect(plist).toContain('https://rpc.example.com?a=1&amp;b=2')
    expect(plist).toContain('<string>--dry-run</string>')
    expect(plist).not.toContain('/Users/')
  })

  test('CLI parses flags fail-closed and defaults safely to dry-run', () => {
    const def = parseCliArgs([], {})
    expect(def.execute).toBe(false)
    expect(def.floorSol).toBe(DEFAULT_SOL_DEPLOY_FLOOR_SOL)

    const live = parseCliArgs(['--execute', '--once', '--interval-ms', '5000', '--floor-sol', '0.5'], {})
    expect(live.execute).toBe(true)
    expect(live.once).toBe(true)
    expect(live.intervalMs).toBe(5000)
    expect(live.floorSol).toBe(0.5)

    expect(() => parseCliArgs(['--dry-run', '--execute'], {})).toThrow()
    expect(() => parseCliArgs(['--bogus-flag'], {})).toThrow()
    expect(() => parseCliArgs(['--interval-ms', '500'], {})).toThrow()
    expect(() => parseCliArgs(['--floor-sol', '-1'], {})).toThrow()
    expect(formatCliHelp()).toContain('@staccdot/toro-keeper')
  })
})
