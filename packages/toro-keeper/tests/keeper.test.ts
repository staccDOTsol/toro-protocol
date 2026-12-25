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
  ORCA_NFT_UPDATE_AUTH,
  ORCA_SOL_TOROSOL_POOL,
  PAIR_FLAG_FLOOR_HARD_BOUND,
  PAIR_FLAG_HAS_FEE_AUTHORITY,
  PYTH_PRICE_UPDATE_V2_DISC,
  PYTH_RECEIVER_PROGRAM_ID,
  PYUSD_MINT,
  SANCTUM_MULTI_STAKE_POOL_PROGRAM,
  TOKEN_2022_PROGRAM_ID,
  TOKEN_PROGRAM_ID,
  TOROSOL_MINT,
  TOROSOL_STAKE_POOL,
  TOROSOL_STAKE_POOL_PROGRAM,
  TORO_PROTOCOL_PROGRAM_ID,
  USDC_MINT,
  USDG_MINT,
  WSOL_MINT,
  deriveEventAuthorityPda,
  deriveLaunchedLstPda,
  deriveManagedPairPda,
  deriveProtocolConfigPda,
  deriveRouterConfigPda,
  deriveWrapVaultPda,
} from '../src/constants.js'
import {
  EXPLICIT_UNDERLYING_WHITELIST,
  checkUnderlyingSafety,
  isCanonicalStakePoolProgram,
  summarizeProtocolSafety,
} from '../src/safety.js'
import {
  LAUNCHED_LST_SIZE,
  MANAGED_PAIR_SIZE,
  PROTOCOL_CONFIG_SIZE,
  ROUTER_CONFIG_SIZE,
  WRAP_VAULT_SIZE,
  buildMemberMintMap,
  decodeLaunchedLst,
  decodeManagedPair,
  decodeProtocolConfig,
  decodeRouterConfig,
  decodeStakePoolState,
  decodeWrapVault,
  estimateOrcaPositionFees,
  parsePythPriceUpdateV2,
  verifyPythPriceFreshAndTight,
  type DecodedLaunchedLst,
  type DecodedManagedPair,
  type DecodedOrcaPosition,
  type DecodedOrcaWhirlpool,
  type DecodedProtocolConfig,
  type DecodedWrapVault,
  type DiscoveredProtocolState,
} from '../src/discovery.js'
import {
  ORCA_MAX_SQRT_PRICE_X64,
  ORCA_MIN_SQRT_PRICE_X64,
  buildCollectGraphEdgeFeesIx,
  buildCrank6040Ix,
  buildCrankEpochStakePoolIx,
  buildCrankHarvestAndBurnIx,
  buildCrankRouterFeeLeverIx,
  buildFlushRouterFeeVaultToSinkIx,
  buildFlushWsolProtocolFeesIx,
  buildHandleGraphIx,
  buildRebalanceInventoryIx,
  buildWrapCrankHarvestAndBurnIx,
  computeWrapDutchAuctionPrice,
  decideGraphLeg,
  evaluateProfitability,
  planProfitableCranks,
  rankGraphExpansionCandidates,
  valueAtomsInLamports,
  type GraphEdgeCandidate,
} from '../src/planner.js'
import { ToroKeeperRunner } from '../src/runner.js'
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
    expect(TORO_PROTOCOL_PROGRAM_ID.toBase58()).toBe('62sN5ruWpmEssLxmfwgvEPpsE9oAcUAhJgtWeDdNahHP')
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
        config: { computeUnitLimit: 800_000 },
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

  test('auto-harvests T22 withheld fees from Orca vaults with 6-dec USD recursive floor valuation & explicit WL safety', () => {
    const keeper = Keypair.generate().publicKey
    const toroUsdcMint = Keypair.generate().publicKey
    const toro2UsdcMint = Keypair.generate().publicKey
    const lstMint = Keypair.generate().publicKey
    const scamMemeMint = Keypair.generate().publicKey
    const toroScamMint = Keypair.generate().publicKey

    const [wrap1Pda] = deriveWrapVaultPda(USDC_MINT, 1n)
    const buf1 = makeWrapVaultBuffer(USDC_MINT, toroUsdcMint, 1n)
    buf1.writeBigUInt64LE(100n, 320) // min_harvest_threshold = 100 atoms (live toroUSDC)
    buf1.writeUInt8(6, 1730)
    buf1.writeUInt8(1, 1736)
    const vault1 = decodeWrapVault(wrap1Pda, buf1)

    const [wrap2Pda] = deriveWrapVaultPda(toroUsdcMint, 2n)
    const buf2 = makeWrapVaultBuffer(toroUsdcMint, toro2UsdcMint, 2n)
    buf2.writeBigUInt64LE(100n, 320)
    buf2.writeUInt8(6, 1730)
    buf2.writeUInt8(2, 1736)
    const vault2 = decodeWrapVault(wrap2Pda, buf2)

    // Non-whitelisted arbitrary meme WrapVault (must NEVER be valued at SOL parity to grief keeper SOL!)
    const [scamWrapPda] = deriveWrapVaultPda(scamMemeMint, 3n)
    const bufScam = makeWrapVaultBuffer(scamMemeMint, toroScamMint, 3n)
    bufScam.writeBigUInt64LE(100n, 320)
    bufScam.writeUInt8(9, 1730)
    bufScam.writeUInt8(1, 1736)
    const scamVault = decodeWrapVault(scamWrapPda, bufScam)

    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const lst = decodeLaunchedLst(lstPda, makeLaunchedLstBuffer(lstMint, Keypair.generate().publicKey))

    const orcaVaultWithheld = Keypair.generate().publicKey
    const lstVaultWithheld = Keypair.generate().publicKey
    const scamVaultWithheld = Keypair.generate().publicKey
    const [cfgPda] = deriveProtocolConfigPda()
    const protocolConfig = decodeProtocolConfig(cfgPda, makeProtocolConfigBuffer(Keypair.generate().publicKey))

    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_030_000,
      epoch: 1101,
      unixTimestamp: 1_796_100_000n,
      protocolConfig,
      launchedLsts: [lst],
      wrapVaults: [vault1, vault2, scamVault],
      managedPairs: [],
      whirlpools: new Map(),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map([
        [vault1.escrow.toBase58(), { address: vault1.escrow, mint: USDC_MINT, owner: vault1.address, amount: 2_300_000n }],
        [vault2.escrow.toBase58(), { address: vault2.escrow, mint: toroUsdcMint, owner: vault2.address, amount: 530_000n }],
      ]),
      withheldByMint: new Map([
        [
          toroUsdcMint.toBase58(),
          {
            mint: toroUsdcMint,
            decimals: 6,
            supply: 2_270_000n, // ~1.0132x USDC floor
            transferFeeBps: 300,
            mintWithheld: 0n,
            sourceAccounts: [{ address: orcaVaultWithheld, owner: Keypair.generate().publicKey, withheldAmount: 80_000n }],
            totalHarvestable: 80_000n,
          },
        ],
        [
          toro2UsdcMint.toBase58(),
          {
            mint: toro2UsdcMint,
            decimals: 6,
            supply: 520_000n, // ~1.0192x toroUSDC -> ~1.0327x stacked USDC floor!
            transferFeeBps: 300,
            mintWithheld: 0n,
            sourceAccounts: [],
            totalHarvestable: 0n,
          },
        ],
        [
          toroScamMint.toBase58(),
          {
            mint: toroScamMint,
            decimals: 9,
            supply: 1_000_000_000_000n,
            transferFeeBps: 500,
            mintWithheld: 0n,
            sourceAccounts: [{ address: scamVaultWithheld, owner: Keypair.generate().publicKey, withheldAmount: 500_000_000n }],
            totalHarvestable: 500_000_000n,
          },
        ],
        [
          lstMint.toBase58(),
          {
            mint: lstMint,
            decimals: 9,
            supply: 100_000_000n,
            transferFeeBps: 200,
            mintWithheld: 0n,
            sourceAccounts: [{ address: lstVaultWithheld, owner: Keypair.generate().publicKey, withheldAmount: 2_000_000n }],
            totalHarvestable: 2_000_000n,
          },
        ],
      ]),
    }

    // Explicit Whitelist checks (recursive toro2USDC -> toroUSDC -> USDC passes; arbitrary meme fails closed!)
    expect(EXPLICIT_UNDERLYING_WHITELIST.length).toBeGreaterThanOrEqual(20)
    const safety2 = checkUnderlyingSafety(toro2UsdcMint, state)
    expect(safety2.whitelisted).toBe(true)
    expect(safety2.wrapDepth).toBe(2)
    expect(safety2.rootUnderlying).toBe(USDC_MINT.toBase58())
    expect(safety2.category).toBe('usd_stable')

    const safetyScam = checkUnderlyingSafety(toroScamMint, state)
    expect(safetyScam.whitelisted).toBe(false)
    expect(safetyScam.reason).toBe('NON_WHITELISTED_UNDERLYING')
    expect(valueAtomsInLamports(500_000_000n, toroScamMint, state, { solUsd: 85 })).toBe(0n)

    const safetyLst = checkUnderlyingSafety(lstMint, state)
    expect(safetyLst.whitelisted).toBe(true)
    expect(safetyLst.category).toBe('canonical_launched_lst')

    const summary = summarizeProtocolSafety(state)
    expect(summary).toEqual({
      whitelistedVaults: 2,
      nonWhitelistedVaults: 1,
      whitelistedLsts: 1,
      nonWhitelistedLsts: 0,
    })

    // 1.00 toro2USDC (1_000_000 atoms) at SOL=$85 with stacked floor ~1.0327x -> ~12,149,000 lamports (~0.01215 SOL!)
    const stackedVal = valueAtomsInLamports(1_000_000n, toro2UsdcMint, state, { solUsd: 85 })
    expect(stackedVal).toBeGreaterThan(12_000_000n)
    expect(stackedVal).toBeLessThan(12_300_000n)

    const actions = planProfitableCranks(state, {
      keeper,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 3_000n,
      solUsd: 85,
    })

    const wrapHarvest = actions.find((a) => a.kind === 'wrap_crank_harvest_and_burn' && a.targetAccount.equals(wrap1Pda))
    expect(wrapHarvest).toBeDefined()
    expect(wrapHarvest!.whitelisted).toBe(true)
    expect(wrapHarvest!.rootUnderlying).toBe(USDC_MINT.toBase58())
    // Orca vault with withheld T22 fee MUST be passed in remaining_accounts after [__event_authority, program_id]!
    expect(wrapHarvest!.instructions[0]!.keys.some((k) => k.pubkey.equals(orcaVaultWithheld) && k.isWritable)).toBe(true)

    // Non-whitelisted meme vault MUST NOT burn keeper SOL for unpriced token bounties!
    expect(actions.some((a) => a.targetAccount.equals(scamWrapPda))).toBe(false)

    const lstHarvest = actions.find((a) => a.kind === 'crank_harvest_and_burn')
    expect(lstHarvest).toBeDefined()
    expect(lstHarvest!.whitelisted).toBe(true)
    expect(lstHarvest!.instructions[0]!.keys.some((k) => k.pubkey.equals(lstVaultWithheld) && k.isWritable)).toBe(true)

    // Gotcha #1 (#848/#849): Explicit-WL Paxos PYUSD with issuer permanentDelegate + freezeAuthority + 0bp fee + null hook PASSES,
    // while non-zero fee or non-null TransferHook on PYUSD HARD-REJECTS!
    const toroPyusdMint = Keypair.generate().publicKey
    const [pyusdWrapPda] = deriveWrapVaultPda(PYUSD_MINT, 10n)
    const pyusdBuf = makeWrapVaultBuffer(PYUSD_MINT, toroPyusdMint, 10n)
    pyusdBuf.writeUInt8(6, 1730)
    pyusdBuf.writeUInt8(1, 1736)
    const pyusdVault = decodeWrapVault(pyusdWrapPda, pyusdBuf)
    const paxosAuth = Keypair.generate().publicKey

    const paxosCleanState: DiscoveredProtocolState = {
      ...state,
      wrapVaults: [...state.wrapVaults, pyusdVault],
      mintSafety: new Map([
        [
          PYUSD_MINT.toBase58(),
          {
            mint: PYUSD_MINT,
            mintAuthority: paxosAuth,
            freezeAuthority: paxosAuth,
            hasPermanentDelegate: true,
            hasNonTransferable: false,
            hasFrozenDefaultState: false,
            activeFeeBps: 0,
            transferHookProgramId: null,
          },
        ],
      ]),
    }
    const pyusdPass = checkUnderlyingSafety(toroPyusdMint, paxosCleanState)
    expect(pyusdPass.whitelisted).toBe(true)
    expect(pyusdPass.category).toBe('usd_stable')
    expect(pyusdPass.symbol).toBe('PYUSD')

    const paxosFeeFlipState: DiscoveredProtocolState = {
      ...paxosCleanState,
      mintSafety: new Map([
        [
          PYUSD_MINT.toBase58(),
          {
            mint: PYUSD_MINT,
            mintAuthority: paxosAuth,
            freezeAuthority: paxosAuth,
            hasPermanentDelegate: true,
            hasNonTransferable: false,
            hasFrozenDefaultState: false,
            activeFeeBps: 25,
            transferHookProgramId: null,
          },
        ],
      ]),
    }
    const pyusdFeeReject = checkUnderlyingSafety(toroPyusdMint, paxosFeeFlipState)
    expect(pyusdFeeReject.whitelisted).toBe(false)
    expect(pyusdFeeReject.reason).toBe('ROOT_UNDERLYING_NONZERO_FEE')

    const paxosHookState: DiscoveredProtocolState = {
      ...paxosCleanState,
      mintSafety: new Map([
        [
          PYUSD_MINT.toBase58(),
          {
            mint: PYUSD_MINT,
            mintAuthority: paxosAuth,
            freezeAuthority: paxosAuth,
            hasPermanentDelegate: true,
            hasNonTransferable: false,
            hasFrozenDefaultState: false,
            activeFeeBps: 0,
            transferHookProgramId: Keypair.generate().publicKey,
          },
        ],
      ]),
    }
    const pyusdHookReject = checkUnderlyingSafety(toroPyusdMint, paxosHookState)
    expect(pyusdHookReject.whitelisted).toBe(false)
    expect(pyusdHookReject.reason).toBe('ROOT_UNDERLYING_TRANSFER_HOOK')

    // USDG (Paxos) and cbBTC (Coinbase freezeAuthority) also PASS explicit WL
    const usdgPass = checkUnderlyingSafety(USDG_MINT, {
      ...state,
      mintSafety: new Map([
        [
          USDG_MINT.toBase58(),
          {
            mint: USDG_MINT,
            mintAuthority: paxosAuth,
            freezeAuthority: paxosAuth,
            hasPermanentDelegate: true,
            hasNonTransferable: false,
            hasFrozenDefaultState: false,
            activeFeeBps: 0,
            transferHookProgramId: null,
          },
        ],
      ]),
    })
    expect(usdgPass.whitelisted).toBe(true)
    expect(usdgPass.symbol).toBe('USDG')

    const cbbtcMint = new PublicKey('cbbtcf3aa214zXHbiAZQwf4122FBYbraNdFqgw4iMij')
    const cbbtcPass = checkUnderlyingSafety(cbbtcMint, {
      ...state,
      mintSafety: new Map([
        [
          cbbtcMint.toBase58(),
          {
            mint: cbbtcMint,
            mintAuthority: paxosAuth,
            freezeAuthority: paxosAuth,
            hasPermanentDelegate: false,
            hasNonTransferable: false,
            hasFrozenDefaultState: false,
            activeFeeBps: 0,
            transferHookProgramId: null,
          },
        ],
      ]),
    })
    expect(cbbtcPass.whitelisted).toBe(true)
    expect(cbbtcPass.symbol).toBe('cbBTC')

    // WrapVault unexpected TransferHook rejects (#852 Item #2)
    const wrapUnexpectedHook = checkUnderlyingSafety(toroPyusdMint, {
      ...paxosCleanState,
      mintSafety: new Map([
        ...paxosCleanState.mintSafety!.entries(),
        [
          toroPyusdMint.toBase58(),
          {
            mint: toroPyusdMint,
            mintAuthority: pyusdWrapPda,
            freezeAuthority: null,
            hasPermanentDelegate: false,
            hasNonTransferable: false,
            hasFrozenDefaultState: false,
            activeFeeBps: 300,
            transferHookProgramId: Keypair.generate().publicKey,
          },
        ],
      ]),
    })
    expect(wrapUnexpectedHook.whitelisted).toBe(false)
    expect(wrapUnexpectedHook.reason).toBe('WRAPPED_MINT_UNEXPECTED_TRANSFER_HOOK')

    // LaunchedLst fail-closed verification (#852 Item #2): missing stakePoolStates / mintSafety / NAV < 1.0 SOL reject; >= 1.0 SOL passes!
    expect(
      checkUnderlyingSafety(lstMint, {
        ...state,
        stakePoolOwners: new Map(),
      }).reason,
    ).toBe('STAKE_POOL_UNVERIFIED')

    expect(
      checkUnderlyingSafety(lstMint, {
        ...state,
        stakePoolOwners: new Map([[lst.stakePool.toBase58(), TOROSOL_STAKE_POOL_PROGRAM]]),
        stakePoolStates: new Map([
          [
            lst.stakePool.toBase58(),
            {
              address: lst.stakePool,
              owner: TOROSOL_STAKE_POOL_PROGRAM,
              totalLamports: 900_000_000n,
              poolTokenSupply: 1_000_000_000n,
            },
          ],
        ]),
      }).reason,
    ).toBe('STAKE_POOL_NAV_BELOW_PAR')

    const lstVerified = checkUnderlyingSafety(lstMint, {
      ...state,
      stakePoolOwners: new Map([[lst.stakePool.toBase58(), TOROSOL_STAKE_POOL_PROGRAM]]),
      stakePoolStates: new Map([
        [
          lst.stakePool.toBase58(),
          {
            address: lst.stakePool,
            owner: TOROSOL_STAKE_POOL_PROGRAM,
            totalLamports: 1_015_192_000n,
            poolTokenSupply: 1_000_000_000n,
          },
        ],
      ]),
      mintSafety: new Map([
        [
          lstMint.toBase58(),
          {
            mint: lstMint,
            mintAuthority: lst.withdrawAuthority,
            freezeAuthority: null,
            hasPermanentDelegate: false,
            hasNonTransferable: false,
            hasFrozenDefaultState: false,
            activeFeeBps: 200,
            transferHookProgramId: null,
          },
        ],
      ]),
    })
    expect(lstVerified.whitelisted).toBe(true)
    expect(lstVerified.reason).toBe('CANONICAL_SOL_STAKE_POOL_LST')
  })
})

describe('Wave B: P1-1..P1-4, P1-7, P3-4, v2.1 disc 31 & trailing ManagedPairs', () => {
  function makeRouterConfigBuffer(): Buffer {
    const buf = Buffer.alloc(ROUTER_CONFIG_SIZE)
    Buffer.from(ACCOUNT_DISCRIM.RouterConfig).copy(buf, 0)
    TOROSOL_MINT.toBuffer().copy(buf, 8)
    TOROSOL_STAKE_POOL.toBuffer().copy(buf, 40)
    ORCA_SOL_TOROSOL_POOL.toBuffer().copy(buf, 72)
    buf.writeBigUInt64LE(42n, 104) // total_routes
    buf.writeBigUInt64LE(10_000_000_000n, 112) // total_sol_routed
    buf.writeBigUInt64LE(9_500_000_000n, 120) // last_cranked_sol_routed
    buf.writeBigUInt64LE(15_000_000n, 128) // total_fees_skimmed_lamports
    buf.writeBigUInt64LE(7_000_000n, 136) // total_torosol_burned
    buf.writeUInt16LE(100, 144) // crank_tip_bps
    buf.writeUInt8(2, 146) // aggro_preset
    buf.writeUInt8(255, 147) // bump
    buf.writeUInt8(254, 148) // fee_vault_bump
    buf.writeUInt16LE(15, 184) // fee_lever.current_bps
    buf.writeUInt8(2, 198) // fee_lever.mode = Hybrid
    buf.writeBigInt64LE(1_796_099_000n, 280) // twap_ring.last_crank_ts
    buf.writeUInt32LE(60, 296) // twap_ring.min_obs_spacing_secs
    return buf
  }

  function makeTickArrayBuffer(startTick: number, tickSpacing: number, targetTick: number, fgOutA: bigint, fgOutB: bigint): Buffer {
    const buf = Buffer.alloc(9988)
    buf.writeInt32LE(startTick, 8)
    const offsetIdx = Math.floor((targetTick - startTick) / tickSpacing)
    const tickOff = 12 + offsetIdx * 113
    buf.writeUInt8(1, tickOff) // initialized
    const mask64 = (1n << 64n) - 1n
    buf.writeBigUInt64LE(fgOutA & mask64, tickOff + 33)
    buf.writeBigUInt64LE((fgOutA >> 64n) & mask64, tickOff + 41)
    buf.writeBigUInt64LE(fgOutB & mask64, tickOff + 49)
    buf.writeBigUInt64LE((fgOutB >> 64n) & mask64, tickOff + 57)
    return buf
  }

  test('P1-7: accepts Sanctum Multi StakePool program SPMBzsVU as canonical while rejecting spoofed programs', () => {
    expect(isCanonicalStakePoolProgram(SANCTUM_MULTI_STAKE_POOL_PROGRAM)).toBe(true)
    expect(isCanonicalStakePoolProgram(TOROSOL_STAKE_POOL_PROGRAM)).toBe(true)
    expect(isCanonicalStakePoolProgram(Keypair.generate().publicKey)).toBe(false)

    const lstMint = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const lstBuf = makeLaunchedLstBuffer(lstMint, Keypair.generate().publicKey)
    SANCTUM_MULTI_STAKE_POOL_PROGRAM.toBuffer().copy(lstBuf, 72) // stake_pool_program
    const lst = decodeLaunchedLst(lstPda, lstBuf)

    const spBuf = Buffer.alloc(300)
    spBuf.writeBigUInt64LE(2_500_000_000n, 258)
    spBuf.writeBigUInt64LE(2_000_000_000n, 266)
    spBuf.writeBigUInt64LE(1102n, 274)
    const spState = decodeStakePoolState(lst.stakePool, SANCTUM_MULTI_STAKE_POOL_PROGRAM, spBuf)
    expect(spState.lastUpdateEpoch).toBe(1102n)

    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_068_000,
      epoch: 1102,
      unixTimestamp: 1_796_105_000n,
      protocolConfig: null,
      launchedLsts: [lst],
      wrapVaults: [],
      managedPairs: [],
      whirlpools: new Map(),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
      stakePoolOwners: new Map([[lst.stakePool.toBase58(), SANCTUM_MULTI_STAKE_POOL_PROGRAM]]),
      stakePoolStates: new Map([[lst.stakePool.toBase58(), spState]]),
      mintSafety: new Map([
        [
          lstMint.toBase58(),
          {
            mint: lstMint,
            mintAuthority: lst.withdrawAuthority,
            freezeAuthority: null,
            hasPermanentDelegate: false,
            hasNonTransferable: false,
            hasFrozenDefaultState: false,
            activeFeeBps: 200,
            transferHookProgramId: null,
          },
        ],
      ]),
    }

    const safety = checkUnderlyingSafety(lstMint, state)
    expect(safety.whitelisted).toBe(true)
    expect(safety.reason).toBe('CANONICAL_SOL_STAKE_POOL_LST')

    // Spoofed StakePool owner mismatch fails closed with STAKE_POOL_OWNER_MISMATCH
    const spoofProg = Keypair.generate().publicKey
    const mismatchSafety = checkUnderlyingSafety(lstMint, {
      ...state,
      stakePoolOwners: new Map([[lst.stakePool.toBase58(), spoofProg]]),
    })
    expect(mismatchSafety.whitelisted).toBe(false)
    expect(mismatchSafety.reason).toBe('STAKE_POOL_OWNER_MISMATCH')

    // Non-canonical StakePool program on both LaunchedLst & account owner fails closed with NON_CANONICAL_STAKE_POOL
    const spoofLstBuf = makeLaunchedLstBuffer(lstMint, Keypair.generate().publicKey)
    spoofProg.toBuffer().copy(spoofLstBuf, 72)
    const spoofLst = decodeLaunchedLst(lstPda, spoofLstBuf)
    const spoofSafety = checkUnderlyingSafety(lstMint, {
      ...state,
      launchedLsts: [spoofLst],
      stakePoolOwners: new Map([[spoofLst.stakePool.toBase58(), spoofProg]]),
    })
    expect(spoofSafety.whitelisted).toBe(false)
    expect(spoofSafety.reason).toBe('NON_CANONICAL_STAKE_POOL_PROGRAM')
  })

  test('P1-1: disc 15 buy_protocol_fees_with_torosol schedules strictly +EV WL Dutch auctions and rejects negative-EV / non-WL / low-balance', () => {
    const keeper = Keypair.generate().publicKey
    const toroUsdcMint = Keypair.generate().publicKey
    const scamMint = Keypair.generate().publicKey
    const toroScamMint = Keypair.generate().publicKey

    const [wrapPda] = deriveWrapVaultPda(USDC_MINT, 1n)
    const buf = makeWrapVaultBuffer(USDC_MINT, toroUsdcMint, 1n)
    buf.writeBigInt64LE(1_796_090_000n, 392) // auction_start_ts
    buf.writeBigUInt64LE(3_600n, 400) // auction_duration_secs (expired -> at min bid!)
    buf.writeBigUInt64LE(50_000_000n, 408) // auction_start_price_torosol (0.05)
    buf.writeBigUInt64LE(10_000_000n, 416) // auction_min_torosol_bid (0.01 toroSOL = ~0.0215 SOL)
    buf.writeUInt8(6, 1730)
    buf.writeUInt8(1, 1736)
    const vault = decodeWrapVault(wrapPda, buf)

    const [scamPda] = deriveWrapVaultPda(scamMint, 2n)
    const scamBuf = makeWrapVaultBuffer(scamMint, toroScamMint, 2n)
    scamBuf.writeBigInt64LE(1_796_090_000n, 392)
    scamBuf.writeBigUInt64LE(3_600n, 400)
    scamBuf.writeBigUInt64LE(10_000_000n, 408)
    scamBuf.writeBigUInt64LE(1_000n, 416)
    const scamVault = decodeWrapVault(scamPda, scamBuf)

    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_068_000,
      epoch: 1102,
      unixTimestamp: 1_796_100_000n,
      protocolConfig: null,
      launchedLsts: [],
      wrapVaults: [vault, scamVault],
      managedPairs: [],
      whirlpools: new Map(),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map([
        // $10.00 USDC in protocolFeeTreasury (~0.1176 SOL at $85/SOL >> 0.0215 SOL toroSOL cost!)
        [vault.protocolFeeTreasury.toBase58(), { address: vault.protocolFeeTreasury, mint: USDC_MINT, owner: vault.address, amount: 10_000_000n }],
        [scamVault.protocolFeeTreasury.toBase58(), { address: scamVault.protocolFeeTreasury, mint: scamMint, owner: scamVault.address, amount: 999_999_999n }],
      ]),
      keeperTokenBalances: new Map([[TOROSOL_MINT.toBase58(), 100_000_000n]]),
    }

    const actions = planProfitableCranks(state, {
      keeper,
      solUsd: 85,
      torosolNavSol: 2.15,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 10_000n,
    })

    const auction = actions.find((a) => a.kind === 'buy_protocol_fees_with_torosol')
    expect(auction).toBeDefined()
    expect(auction!.targetAccount.equals(wrapPda)).toBe(true)
    expect(auction!.instructions[0]!.data.readUInt8(0)).toBe(IX_DISCRIM.buy_protocol_fees_with_torosol)
    expect(auction!.instructions[0]!.data.readBigUInt64LE(1)).toBe(10_000_000n)
    expect(auction!.profitability.profitable).toBe(true)
    // Non-WL scam vault MUST NEVER trigger Dutch auction!
    expect(actions.some((a) => a.targetAccount.equals(scamPda))).toBe(false)

    // Insufficient keeper toroSOL balance blocks auction cleanly
    const noFunds = planProfitableCranks(state, {
      keeper,
      solUsd: 85,
      torosolNavSol: 2.15,
      keeperTorosolBalance: 5_000_000n,
    })
    expect(noFunds.some((a) => a.kind === 'buy_protocol_fees_with_torosol')).toBe(false)

    // Negative EV ($0.50 USDC treasury vs 0.01 toroSOL = $1.83 cost) blocks auction even with allowWlMaintenanceCranks: true
    const negEvState: DiscoveredProtocolState = {
      ...state,
      tokenBalances: new Map([
        [vault.protocolFeeTreasury.toBase58(), { address: vault.protocolFeeTreasury, mint: USDC_MINT, owner: vault.address, amount: 500_000n }],
      ]),
    }
    const negEv = planProfitableCranks(negEvState, {
      keeper,
      solUsd: 85,
      torosolNavSol: 2.15,
      allowWlMaintenanceCranks: true,
    })
    expect(negEv.some((a) => a.kind === 'buy_protocol_fees_with_torosol')).toBe(false)
  })

  test('P1-2 + v2.1 disc 31: discovered graphEdgePositionsByPair drives handle_graph WIDTH and collect_graph_edge_fees (22 accts, 3 B)', () => {
    const keeperKp = Keypair.generate()
    const keeper = keeperKp.publicKey
    const toroUsdcMint = Keypair.generate().publicKey
    const [wrapPda] = deriveWrapVaultPda(USDC_MINT, 1n)
    const wrapBuf = makeWrapVaultBuffer(USDC_MINT, toroUsdcMint, 1n)
    wrapBuf.writeUInt8(6, 1730)
    wrapBuf.writeUInt8(1, 1736)
    const vault = decodeWrapVault(wrapPda, wrapBuf)

    const [pairPda] = deriveManagedPairPda(toroUsdcMint)
    const coreWp = Keypair.generate().publicKey
    const pairBuf = makeManagedPairBuffer(toroUsdcMint, coreWp)
    pairBuf.writeUInt8(1, 1976) // PairKind::WrappedAsset
    wrapPda.toBuffer().copy(pairBuf, 1528) // backing_account = wrapPda
    pairBuf.writeBigUInt64LE(500_000n, 1264) // pending_add_liq_asset
    pairBuf.writeBigUInt64LE(500_000n, 1272) // pending_add_liq_torosol
    pairBuf.writeBigUInt64LE(100_000_000n, 1384) // keeper_bounty_pool_torosol
    pairBuf.writeBigUInt64LE(100_000n, 1408) // min_expand_surplus
    const pair = decodeManagedPair(pairPda, pairBuf)

    const bridgeWpAddr = Keypair.generate().publicKey
    const bridgePosAddr = Keypair.generate().publicKey
    const bridgePosAta = Keypair.generate().publicKey
    const bridgeWhirlpool: DecodedOrcaWhirlpool = {
      address: bridgeWpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 3000,
      protocolFeeRate: 2500,
      liquidity: 500_000_000n,
      sqrtPrice: 1n << 64n,
      tickCurrentIndex: 0,
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: toroUsdcMint,
      tokenVaultA: Keypair.generate().publicKey,
      tokenMintB: USDC_MINT,
      tokenVaultB: Keypair.generate().publicKey,
    }
    const bridgePos: DecodedOrcaPosition = {
      address: bridgePosAddr,
      whirlpool: bridgeWpAddr,
      positionMint: Keypair.generate().publicKey,
      liquidity: 10_000_000n,
      tickLowerIndex: -160,
      tickUpperIndex: 160,
      feeOwedA: 0n,
      feeOwedB: 0n,
      estimatedFeeA: 100_000n, // $0.10 toroUSDC accrued live
      estimatedFeeB: 100_000n, // $0.10 USDC accrued live
    }
    const coreWhirlpool: DecodedOrcaWhirlpool = {
      ...bridgeWhirlpool,
      address: coreWp,
      tokenMintA: TOROSOL_MINT,
      tokenMintB: toroUsdcMint,
      tokenVaultA: pair.tokenVaultA,
      tokenVaultB: pair.tokenVaultB,
    }

    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_068_000,
      epoch: 1102,
      unixTimestamp: 1_796_100_000n,
      protocolConfig: null,
      launchedLsts: [],
      wrapVaults: [vault],
      managedPairs: [pair],
      whirlpools: new Map([
        [coreWp.toBase58(), coreWhirlpool],
        [bridgeWpAddr.toBase58(), bridgeWhirlpool],
      ]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
      graphEdgePositionsByPair: new Map([
        [
          pairPda.toBase58(),
          [
            {
              pairAddress: pairPda,
              whirlpool: bridgeWhirlpool,
              position: bridgePos,
              positionTokenAccount: bridgePosAta,
              pdaAtaA: pair.pairAssetAta,
              pdaAtaB: Keypair.generate().publicKey,
              tokenProgramA: TOKEN_2022_PROGRAM_ID,
              tokenProgramB: TOKEN_PROGRAM_ID,
            },
          ],
        ],
      ]),
    }

    const actions = planProfitableCranks(state, {
      keeper,
      allowWlMaintenanceCranks: true,
      solUsd: 85,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 1_000n,
    })

    // WIDTH handle_graph auto-selected from state.graphEdgePositionsByPair without manual graphCandidatesByPair!
    const widthAct = actions.find((a) => a.kind === 'handle_graph')
    expect(widthAct).toBeDefined()
    expect(widthAct!.graphMode).toBe(GRAPH_MODE_WIDTH_EXPAND)
    expect(widthAct!.edgeTier).toBe(EDGE_TIER_EMPIRE_263K)

    // v2.1 disc 31 collect_graph_edge_fees planned with exact 22 accounts + 3-byte data [31, 0, 0]
    const collectAct = actions.find((a) => a.kind === 'collect_graph_edge_fees')
    expect(collectAct).toBeDefined()
    const collectIx = collectAct!.instructions[0]!
    expect(collectIx.keys.length).toBe(22)
    expect(collectIx.data.length).toBe(3)
    expect(collectIx.data.readUInt8(0)).toBe(IX_DISCRIM.collect_graph_edge_fees)

    const compiled = compileAndSignTransactionV1({
      feePayer: keeperKp,
      recentBlockhash: FAKE_BLOCKHASH,
      instructions: [collectIx],
    })
    expect(compiled.fitsV1Limit).toBe(true)
    expect(inspectTransactionV1Wire(compiled.signedTxBytes).versionByte).toBe(V1_VERSION_PREFIX)
  })

  test('P1-3 & P1-4: fee levers (5,16,43,51), recenter_to_floor (23, 2 signers), flush_protocol_sink (28), rebalance_inventory (29 LST+Wrapped), flush_router_fee_vault (47)', () => {
    const keeperKp = Keypair.generate()
    const keeper = keeperKp.publicKey
    const lstMint = Keypair.generate().publicKey
    const toroUsdcMint = Keypair.generate().publicKey

    const [cfgPda] = deriveProtocolConfigPda()
    const cfgBuf = makeProtocolConfigBuffer(Keypair.generate().publicKey)
    cfgBuf.writeUInt8(2, 246) // protocol_fee_lever.mode = Hybrid
    cfgBuf.writeBigInt64LE(1_796_099_000n, 384) // twap_ring.last_crank_ts
    cfgBuf.writeUInt32LE(60, 400) // twap_ring.min_obs_spacing_secs
    const protocolConfig = decodeProtocolConfig(cfgPda, cfgBuf)
    expect(protocolConfig.protocolFeeLeverMode).toBe(2)

    const [routerPda] = deriveRouterConfigPda()
    const routerConfig = decodeRouterConfig(routerPda, makeRouterConfigBuffer())
    expect(routerConfig.feeLeverMode).toBe(2)
    expect(routerConfig.feeLeverCurrentBps).toBe(15)

    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const lstBuf = makeLaunchedLstBuffer(lstMint, Keypair.generate().publicKey)
    lstBuf.writeUInt8(1, 478) // transfer_fee_lever.mode = AutoTwap
    lstBuf.writeBigInt64LE(1_796_099_000n, 560)
    lstBuf.writeUInt32LE(60, 576)
    const lst = decodeLaunchedLst(lstPda, lstBuf)

    const [wrapPda] = deriveWrapVaultPda(USDC_MINT, 1n)
    const wrapBuf = makeWrapVaultBuffer(USDC_MINT, toroUsdcMint, 1n)
    wrapBuf.writeUInt8(2, 470) // transfer_fee_lever.mode = Hybrid
    wrapBuf.writeBigInt64LE(1_796_099_000n, 664)
    wrapBuf.writeUInt32LE(60, 680)
    wrapBuf.writeUInt8(6, 1730)
    wrapBuf.writeUInt8(1, 1736)
    const vault = decodeWrapVault(wrapPda, wrapBuf)

    // WrappedAsset ManagedPair that is deeply OOR + has protocol sink + imbalanced pendingAddLiqAsset
    const [wrapPairPda] = deriveManagedPairPda(toroUsdcMint)
    const wrapWpAddr = Keypair.generate().publicKey
    const wrapPairBuf = makeManagedPairBuffer(toroUsdcMint, wrapWpAddr)
    wrapPairBuf.writeUInt8(1, 1976) // PairKind::WrappedAsset
    wrapPda.toBuffer().copy(wrapPairBuf, 1528) // backing_account = wrapPda
    wrapPairBuf.writeBigUInt64LE(5_000_000n, 1264) // pending_add_liq_asset ($5)
    wrapPairBuf.writeBigUInt64LE(0n, 1272) // pending_add_liq_torosol (0 -> 100% imbalanced!)
    wrapPairBuf.writeBigUInt64LE(1_000_000n, 1280) // pending_protocol_sink_asset ($1)
    wrapPairBuf.writeBigUInt64LE(0n, 1384) // keeper_bounty_pool_torosol = 0 (P3-4!)
    wrapPairBuf.writeUInt32LE(PAIR_FLAG_FLOOR_HARD_BOUND | PAIR_FLAG_HAS_FEE_AUTHORITY, 1444)
    const wrapPair = decodeManagedPair(wrapPairPda, wrapPairBuf)

    const wrapWp: DecodedOrcaWhirlpool = {
      address: wrapWpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 64,
      feeRate: 3000,
      protocolFeeRate: 2500,
      liquidity: 1_000_000_000n,
      sqrtPrice: 1n << 64n,
      tickCurrentIndex: -6_000, // deeply outside [-1280, +1280] on toroSOL-only side (recenter_to_floor + valid rebalance_inventory!)
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: TOROSOL_MINT,
      tokenMintB: toroUsdcMint,
      tokenVaultA: wrapPair.tokenVaultA,
      tokenVaultB: wrapPair.tokenVaultB,
    }

    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_068_000,
      epoch: 1102,
      unixTimestamp: 1_796_101_000n, // 2,000s > 1,800s (30m) maintenance fee-lever cadence
      protocolConfig,
      routerConfig,
      routerFeeVaultLamports: 1_700_000n,
      routerFeeVaultRentExemptLamports: 650_240n, // 1,049,760 distributable >= 10,000!
      launchedLsts: [lst],
      wrapVaults: [vault],
      managedPairs: [wrapPair],
      whirlpools: new Map([[wrapWpAddr.toBase58(), wrapWp]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
    }

    // Anti-jitter check (#990): at 120s (2m) since last crank (< 1800s default), zero-bounty
    // maintenance fee-lever cranks MUST be suppressed so program-keeper stops burning 5k lam/2m,
    // while strictly +EV (bounty-funded) router fee-lever cranks remain unblocked.
    const earlyMaintenanceState: DiscoveredProtocolState = {
      ...state,
      unixTimestamp: 1_796_099_120n, // only 120s since twapLastCrankTs=1_796_099_000n
      routerFeeVaultLamports: state.routerFeeVaultRentExemptLamports, // zero bounty -> maintenance mode
    }
    const earlyMaintActions = planProfitableCranks(earlyMaintenanceState, {
      keeper,
      allowWlMaintenanceCranks: true,
      solUsd: 85,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 3_000n,
    })
    const earlyMaintKinds = new Set(earlyMaintActions.map((a) => a.kind))
    expect(earlyMaintKinds.has('crank_lst_fee_lever')).toBe(false)
    expect(earlyMaintKinds.has('crank_wrap_fee_levers')).toBe(false)
    expect(earlyMaintKinds.has('crank_protocol_fee_lever')).toBe(false)
    expect(earlyMaintKinds.has('crank_router_fee_lever')).toBe(false)

    // When routerFeeVault actually funds a +EV bounty, crank_router_fee_lever is NOT throttled to 30m:
    const earlyFundedRouterActions = planProfitableCranks(
      { ...state, unixTimestamp: 1_796_099_120n },
      {
        keeper,
        allowWlMaintenanceCranks: true,
        solUsd: 85,
        estimatedTxFeeLamports: 5_000n,
        minProfitLamports: 3_000n,
      },
    )
    expect(earlyFundedRouterActions.some((a) => a.kind === 'crank_router_fee_lever' && !a.isMaintenance)).toBe(true)

    const actions = planProfitableCranks(state, {
      keeper,
      allowWlMaintenanceCranks: true,
      solUsd: 85,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 3_000n,
    })

    const kinds = new Set(actions.map((a) => a.kind))
    expect(kinds.has('crank_lst_fee_lever')).toBe(true)
    expect(kinds.has('crank_wrap_fee_levers')).toBe(true)
    expect(kinds.has('crank_router_fee_lever')).toBe(true)
    expect(kinds.has('crank_protocol_fee_lever')).toBe(true)
    expect(kinds.has('flush_router_fee_vault_to_sink')).toBe(true)
    expect(kinds.has('crank_adaptive_fee')).toBe(true)
    expect(kinds.has('recenter_to_floor')).toBe(true)
    expect(kinds.has('flush_protocol_sink')).toBe(true)
    expect(kinds.has('rebalance_inventory')).toBe(true)

    // disc 43 uses v2.1 1-byte `[43]` primary + 41-byte legacy v2.0 fallback
    const routerLever = actions.find((a) => a.kind === 'crank_router_fee_lever')!
    expect(routerLever.instructions[0]!.data.length).toBe(1)
    expect(routerLever.instructions[0]!.data[0]).toBe(IX_DISCRIM.crank_router_fee_lever)
    expect(routerLever.v20FallbackInstructions![0]!.data.length).toBe(41)

    // disc 23 recenter_to_floor has extraSigners: [newPosMint] + ORCA_NFT_UPDATE_AUTH and compiles cleanly in ToroKeeperRunner!
    const recenter = actions.find((a) => a.kind === 'recenter_to_floor')!
    expect(recenter.extraSigners?.length).toBe(1)
    expect(recenter.instructions[0]!.keys.some((k) => k.pubkey.equals(ORCA_NFT_UPDATE_AUTH))).toBe(true)
    const runner = new ToroKeeperRunner({ rpcUrl: 'http://127.0.0.1:8899', keypair: keeperKp, execute: false })
    const recenterTx = runner.buildSignedActionTxV1(recenter, FAKE_BLOCKHASH)
    expect(recenterTx.headerHex).toBe('0x81')
    expect(inspectTransactionV1Wire(recenterTx.wireBytes).numSigners).toBe(2)

    // disc 28 flush_protocol_sink encodes exact ORCA_MAX_SQRT_PRICE_X64 when torosolIsA === true (B -> A)
    const sinkAct = actions.find((a) => a.kind === 'flush_protocol_sink')!
    const sinkData = sinkAct.instructions[0]!.data
    expect(sinkData.readUInt8(0)).toBe(IX_DISCRIM.flush_protocol_sink)
    const spLo = sinkData.readBigUInt64LE(9)
    const spHi = sinkData.readBigUInt64LE(17)
    expect(spLo | (spHi << 64n)).toBe(ORCA_MAX_SQRT_PRICE_X64)

    // disc 29 rebalance_inventory for WrappedAsset sets whirlpool writable + ALL 6 #[account(mut)] StakePool slots writable + 10-account Whirlpool tail (25 + 2 + 10 = 37 accounts)
    const rebalInv = actions.find((a) => a.kind === 'rebalance_inventory')!
    expect(rebalInv.instructions[0]!.keys.length).toBe(37)
    for (const mutIdx of [3, 5, 6, 8, 10, 11, 16]) {
      expect(rebalInv.instructions[0]!.keys[mutIdx]!.isWritable).toBe(true)
    }

    // disc 16 crank_wrap_fee_levers in maintenance mode waives tip (uses vault.feeVault) & requires $0 ATA rent
    const wrapLever = actions.find((a) => a.kind === 'crank_wrap_fee_levers')!
    expect(wrapLever.isMaintenance).toBe(true)
    expect(wrapLever.requiredKeeperAtas).toBeUndefined()
    expect(wrapLever.instructions[0]!.keys[5]!.pubkey.equals(vault.feeVault)).toBe(true)

    // disc 47 flush_router_fee_vault_to_sink has 16 accounts (14 + 2 event_cpi) and compiles cleanly
    const routerFlush = actions.find((a) => a.kind === 'flush_router_fee_vault_to_sink')!
    expect(routerFlush.instructions[0]!.keys.length).toBe(16)
    const routerFlushTx = runner.buildSignedActionTxV1(routerFlush, FAKE_BLOCKHASH)
    expect(routerFlushTx.wireBytes.length).toBeLessThanOrEqual(V1_MAX_TX_BYTES)

    // Pure +EV mode (allowWlMaintenanceCranks: false) STILL filters zero-bounty maintenance cranks!
    const strictOnly = planProfitableCranks(state, {
      keeper,
      allowWlMaintenanceCranks: false,
      solUsd: 85,
      minProfitLamports: 100_000_000n,
    })
    expect(strictOnly.length).toBe(0)
  })

  test('v2.1 trailing ManagedPairs (disc 2, disc 13), backingAuthority (disc 21), and live estimateOrcaPositionFees', () => {
    const keeper = Keypair.generate().publicKey
    const lstMint = Keypair.generate().publicKey
    const toroUsdcMint = Keypair.generate().publicKey

    const [lstPda] = deriveLaunchedLstPda(lstMint)
    const lst = decodeLaunchedLst(lstPda, makeLaunchedLstBuffer(lstMint, Keypair.generate().publicKey))
    const [lstPairPda] = deriveManagedPairPda(lstMint)
    const lstWpAddr = Keypair.generate().publicKey
    const lstPair = decodeManagedPair(lstPairPda, makeManagedPairBuffer(lstMint, lstWpAddr))

    const [wrapPda] = deriveWrapVaultPda(USDC_MINT, 1n)
    const wrapBuf = makeWrapVaultBuffer(USDC_MINT, toroUsdcMint, 1n)
    wrapBuf.writeBigUInt64LE(100n, 320)
    wrapBuf.writeUInt8(6, 1730)
    wrapBuf.writeUInt8(1, 1736)
    const vault = decodeWrapVault(wrapPda, wrapBuf)
    const [wrapPairPda] = deriveManagedPairPda(toroUsdcMint)
    const wrapWpAddr = Keypair.generate().publicKey
    const wrapPairBuf = makeManagedPairBuffer(toroUsdcMint, wrapWpAddr)
    wrapPairBuf.writeUInt8(1, 1976) // PairKind::WrappedAsset
    wrapPda.toBuffer().copy(wrapPairBuf, 1528) // backing_account = wrapPda
    wrapPairBuf.writeBigUInt64LE(100n, 1352) // min_harvest_threshold
    const wrapPair = decodeManagedPair(wrapPairPda, wrapPairBuf)

    // Verify exact Orca uncollected fee math when pos.feeOwedA/B === 0n!
    const wp: DecodedOrcaWhirlpool = {
      address: wrapWpAddr,
      whirlpoolsConfig: EMPIRE_DEFAULT_ORCA_CONFIG,
      tickSpacing: 8,
      feeRate: 3000,
      protocolFeeRate: 2500,
      liquidity: 100_000_000n,
      sqrtPrice: 1n << 64n,
      tickCurrentIndex: 16, // strictly in-range [0, 64]
      protocolFeeOwedA: 0n,
      protocolFeeOwedB: 0n,
      tokenMintA: TOROSOL_MINT,
      tokenMintB: toroUsdcMint,
      tokenVaultA: wrapPair.tokenVaultA,
      tokenVaultB: wrapPair.tokenVaultB,
      feeGrowthGlobalA: 10n << 64n,
      feeGrowthGlobalB: 25n << 64n,
    }
    const pos: DecodedOrcaPosition = {
      address: wrapPair.position,
      whirlpool: wrapWpAddr,
      positionMint: wrapPair.positionMint,
      liquidity: 1_000_000n,
      tickLowerIndex: 0,
      tickUpperIndex: 64,
      feeGrowthCheckpointA: 2n << 64n,
      feeOwedA: 0n,
      feeGrowthCheckpointB: 5n << 64n,
      feeOwedB: 0n,
    }
    const taBuf = makeTickArrayBuffer(0, 8, 0, 1n << 64n, 2n << 64n)
    const est = estimateOrcaPositionFees(wp, pos, taBuf, makeTickArrayBuffer(0, 8, 64, 1n << 64n, 3n << 64n))
    // feeGrowthInsideA = (10 - 1 - 1) - 2 = 6 -> 6 * 1_000_000 = 6_000_000
    // feeGrowthInsideB = (25 - 2 - 3) - 5 = 15 -> 15 * 1_000_000 = 15_000_000
    expect(est.feeA).toBe(6_000_000n)
    expect(est.feeB).toBe(15_000_000n)
    pos.estimatedFeeA = est.feeA
    pos.estimatedFeeB = est.feeB

    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_068_000,
      epoch: 1102,
      unixTimestamp: 1_796_100_000n,
      protocolConfig: null,
      launchedLsts: [lst],
      wrapVaults: [vault],
      managedPairs: [lstPair, wrapPair],
      whirlpools: new Map([[wrapWpAddr.toBase58(), wp]]),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map(),
      positions: new Map([[wrapPair.position.toBase58(), pos]]),
      withheldByMint: new Map([
        [
          lstMint.toBase58(),
          {
            mint: lstMint,
            decimals: 9,
            supply: 1_000_000_000n,
            transferFeeBps: 200,
            mintWithheld: 0n,
            sourceAccounts: [{ address: Keypair.generate().publicKey, owner: Keypair.generate().publicKey, withheldAmount: 3_000_000n }],
            totalHarvestable: 3_000_000n,
          },
        ],
        [
          toroUsdcMint.toBase58(),
          {
            mint: toroUsdcMint,
            decimals: 6,
            supply: 10_000_000n,
            transferFeeBps: 300,
            mintWithheld: 0n,
            sourceAccounts: [{ address: Keypair.generate().publicKey, owner: Keypair.generate().publicKey, withheldAmount: 500_000n }],
            totalHarvestable: 500_000n,
          },
        ],
      ]),
    }

    const actions = planProfitableCranks(state, {
      keeper,
      solUsd: 85,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 1_000n,
    })

    // disc 2 appends trailing writable ManagedPair + carries v2.0 fallback without ManagedPair
    const lstHarvest = actions.find((a) => a.kind === 'crank_harvest_and_burn')!
    const lstKeys = lstHarvest.instructions[0]!.keys
    expect(lstKeys[lstKeys.length - 1]!.pubkey.equals(lstPairPda)).toBe(true)
    expect(lstKeys[lstKeys.length - 1]!.isWritable).toBe(true)
    expect(lstHarvest.v20FallbackInstructions![0]!.keys.some((k) => k.pubkey.equals(lstPairPda))).toBe(false)

    // disc 13 appends trailing writable [ManagedPair, pairAssetAta] + carries v2.0 fallback
    const wrapHarvest = actions.find((a) => a.kind === 'wrap_crank_harvest_and_burn')!
    const wrapKeys = wrapHarvest.instructions[0]!.keys
    expect(wrapKeys[wrapKeys.length - 2]!.pubkey.equals(wrapPairPda)).toBe(true)
    expect(wrapKeys[wrapKeys.length - 1]!.pubkey.equals(wrapPair.pairAssetAta)).toBe(true)
    expect(wrapHarvest.v20FallbackInstructions![0]!.keys.some((k) => k.pubkey.equals(wrapPairPda))).toBe(false)

    // disc 21 triggers from live estimatedFeeA/B (even though feeOwedA/B === 0!) and appends backingAuthority = wrapPda
    const c6040 = actions.find((a) => a.kind === 'crank_60_40' && a.targetAccount.equals(wrapPairPda))!
    expect(c6040).toBeDefined()
    const c6040Keys = c6040.instructions[0]!.keys
    expect(c6040Keys[c6040Keys.length - 1]!.pubkey.equals(wrapPda)).toBe(true)
    expect(c6040.instructions[0]!.data[1]).toBe(1) // harvestWithheldMint = true on v2.1
    expect(c6040.v20FallbackInstructions![0]!.data[1]).toBe(0) // harvestWithheldMint = false on v2.0 fallback
  })

  test('CLI parses external +EV default and --operator-maintenance / --no-wl-maintenance / --no-v21 flags fail-closed', () => {
    // External default is strictly +EV (allowWlMaintenanceCranks: false) so third-party bots never burn SOL on 0-bounty maintenance
    const def = parseCliArgs([], {})
    expect(def.allowWlMaintenanceCranks).toBe(false)
    expect(def.enableV21Extensions).toBe(true)
    expect(def.maintenanceCooldownMs).toBe(120_000)

    const opFlag = parseCliArgs(['--operator-maintenance'], {})
    expect(opFlag.allowWlMaintenanceCranks).toBe(true)

    const opEnv = parseCliArgs([], { TORO_OPERATOR_MAINTENANCE: '1' })
    expect(opEnv.allowWlMaintenanceCranks).toBe(true)

    const custom = parseCliArgs(['--no-wl-maintenance', '--no-v21', '--maintenance-cooldown-ms', '30000'], {})
    expect(custom.allowWlMaintenanceCranks).toBe(false)
    expect(custom.enableV21Extensions).toBe(false)
    expect(custom.maintenanceCooldownMs).toBe(30_000)

    expect(() => parseCliArgs(['--operator-maintenance', '--no-wl-maintenance'], {})).toThrow()
    expect(() => parseCliArgs(['--maintenance-cooldown-ms', '500'], {})).toThrow()
  })

  test('#946 stacc renounced creator & stranded-only v2.1 crank_60_40 guards', () => {
    const keeper = Keypair.generate().publicKey
    const staccMint = Keypair.generate().publicKey
    const [lstPda] = deriveLaunchedLstPda(staccMint)
    const lstBuf = makeLaunchedLstBuffer(staccMint, PublicKey.default) // renounced creator = 111111...
    lstBuf.writeBigUInt64LE(1_000n, 384)
    lstBuf.writeBigInt64LE(0n, 392) // never harvested yet
    const lst = decodeLaunchedLst(lstPda, lstBuf)
    expect(lst.creator.equals(PublicKey.default)).toBe(true)

    const [pairPda] = deriveManagedPairPda(staccMint)
    const wpAddr = Keypair.generate().publicKey
    const pairBuf = makeManagedPairBuffer(staccMint, wpAddr)
    pairBuf.writeBigUInt64LE(0n, 1264) // pending_add_liq_asset = 0
    pairBuf.writeBigUInt64LE(0n, 1272) // pending_add_liq_torosol = 0
    pairBuf.writeBigUInt64LE(0n, 1280) // pending_protocol_sink_asset = 0
    pairBuf.writeBigUInt64LE(0n, 1288) // pending_slot_ref_asset = 0
    pairBuf.writeBigUInt64LE(0n, 1296) // pending_slot_ref_torosol = 0
    pairBuf.writeBigUInt64LE(0n, 1376) // keeper_bounty_pool_asset = 0
    pairBuf.writeBigUInt64LE(0n, 1384) // keeper_bounty_pool_torosol = 0
    pairBuf.writeBigUInt64LE(1_000n, 1352) // min_harvest_threshold
    const pair = decodeManagedPair(pairPda, pairBuf)

    const state: DiscoveredProtocolState = {
      programId: TORO_PROTOCOL_PROGRAM_ID,
      slot: 476_068_000,
      epoch: 1102,
      unixTimestamp: 1_796_105_000n,
      protocolConfig: null,
      launchedLsts: [lst],
      wrapVaults: [],
      managedPairs: [pair],
      whirlpools: new Map(),
      whirlpoolsConfigs: new Map(),
      tokenBalances: new Map([
        // Stranded 3.48M lamports sitting unreserved in pairAssetAta (like live toroLST-ARpP)
        [pair.pairAssetAta.toBase58(), { address: pair.pairAssetAta, mint: staccMint, owner: pair.address, amount: 3_480_441n }],
      ]),
      withheldByMint: new Map([
        [
          staccMint.toBase58(),
          {
            mint: staccMint,
            decimals: 9,
            supply: 283_400_000n,
            transferFeeBps: 200,
            mintWithheld: 0n,
            sourceAccounts: [
              { address: Keypair.generate().publicKey, owner: Keypair.generate().publicKey, withheldAmount: 4_732_775n },
            ],
            totalHarvestable: 4_732_775n,
          },
        ],
      ]),
    }

    const actions = planProfitableCranks(state, {
      keeper,
      allowWlMaintenanceCranks: true,
      estimatedTxFeeLamports: 5_000n,
      minProfitLamports: 3_000n,
    })

    // 1. Renounced creator LST routes creatorLstAta cleanly to crankerLstAta and sets harvestableValueLamports = 4,732,775n (> ATA rent!)
    const harvest = actions.find((a) => a.kind === 'crank_harvest_and_burn')!
    expect(harvest).toBeDefined()
    expect(harvest.harvestableValueLamports).toBe(4_732_775n)
    const crankerAta = getAssociatedTokenAddressSync(staccMint, keeper, false, TOKEN_2022_PROGRAM_ID)
    expect(harvest.instructions[0]!.keys[6]!.pubkey.equals(crankerAta)).toBe(true)
    expect(harvest.instructions[0]!.keys[7]!.pubkey.equals(crankerAta)).toBe(true)

    // 2. Stranded-only crank_60_40 (lpFees=0, pendingSlotRef=0) MUST NOT attach an empty v2.0 fallback!
    const c6040 = actions.find((a) => a.kind === 'crank_60_40')!
    expect(c6040).toBeDefined()
    expect(c6040.v20FallbackInstructions).toBeUndefined()
  })
})
