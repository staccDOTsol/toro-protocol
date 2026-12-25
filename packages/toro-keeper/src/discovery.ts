import { Connection, PublicKey } from '@solana/web3.js'
import {
  AccountState,
  ExtensionType,
  getExtensionTypes,
  getAssociatedTokenAddressSync,
  getDefaultAccountState,
  getNonTransferable,
  getPermanentDelegate,
  getTransferFeeAmount,
  getTransferFeeConfig,
  getTransferHook,
  unpackAccount,
  unpackMint,
} from '@solana/spl-token'
import type { MintSafetySnapshot } from './safety.js'
import {
  ACCOUNT_DISCRIM,
  DEFAULT_MAX_ORACLE_AGE_SECS,
  MAX_PYTH_CONF_BPS,
  MAX_PYTH_FUTURE_SKEW_SECS,
  ORCA_DYNAMIC_TICK_ARRAY_DISC,
  ORCA_WHIRLPOOLS_CONFIG_DISC,
  ORCA_WHIRLPOOL_PROGRAM_ID,
  PYTH_PRICE_UPDATE_V2_DISC,
  PYTH_RECEIVER_PROGRAM_ID,
  TOKEN_2022_PROGRAM_ID,
  TOKEN_PROGRAM_ID,
  TOROSOL_MINT,
  TOROSOL_STAKE_POOL,
  TORO_PROTOCOL_PROGRAM_ID,
  deriveRouterConfigPda,
  deriveRouterFeeVaultPda,
} from './constants.js'

// =============================================================================
// Exact Verified On-Chain Account Byte Sizes (Bit-Exact with toro-protocol)
// =============================================================================

export const PROTOCOL_CONFIG_HEADER_MIN_SIZE = 200
export const PROTOCOL_CONFIG_SIZE = 1_440
export const ROUTER_CONFIG_MIN_SIZE = 152
export const ROUTER_CONFIG_SIZE = 1_336
export const LAUNCHED_LST_HEADER_MIN_SIZE = 432
export const LAUNCHED_LST_SIZE = 1_616
export const WRAP_VAULT_SIZE = 1_744
export const MANAGED_PAIR_SIZE = 1_984
export const PYTH_PRICE_UPDATE_V2_MIN_SIZE = 109
export const ORCA_WHIRLPOOL_MIN_SIZE = 245
export const ORCA_WHIRLPOOLS_CONFIG_MIN_SIZE = 106
export const ORCA_POSITION_MIN_SIZE = 144
export const TOKEN_ACCOUNT_MIN_SIZE = 72
export const STAKE_POOL_MIN_SIZE = 274

// =============================================================================
// Decoded Zero-Copy Account Types
// =============================================================================

export interface DecodedProtocolConfig {
  address: PublicKey
  torosolMint: PublicKey
  torosolStakePool: PublicKey
  torosolStakePoolProgram: PublicKey
  authority: PublicKey
  launchFeeLamports: bigint
  totalTorosolBurned: bigint
  totalSolBurnedToSink: bigint
  totalLaunches: bigint
  totalWraps: bigint
  totalManagedPairs: bigint
  protocolFeeBps: number
  crankTipBps: number
  burnShareBps: number
  addLiqShareBps: number
  routerFeeBps: number
  aggroPreset: number
  bump: number
  sinkBump: number
  protocolFeeLeverMode?: number
  routerFeeLeverMode?: number
  twapLastCrankTs?: bigint
  twapMinObsSpacingSecs?: number
}

export interface DecodedRouterConfig {
  address: PublicKey
  torosolMint: PublicKey
  torosolStakePool: PublicKey
  referenceWhirlpool: PublicKey
  totalRoutes: bigint
  totalSolRouted: bigint
  lastCrankedSolRouted: bigint
  totalFeesSkimmedLamports: bigint
  totalTorosolBurned: bigint
  crankTipBps: number
  aggroPreset: number
  bump: number
  feeVaultBump: number
  feeLeverCurrentBps?: number
  feeLeverMode?: number
  twapLastCrankTs?: bigint
  twapMinObsSpacingSecs?: number
}

export interface DecodedLaunchedLst {
  address: PublicKey
  mint: PublicKey
  stakePool: PublicKey
  stakePoolProgram: PublicKey
  withdrawAuthority: PublicKey
  reserveStake: PublicKey
  validatorList: PublicKey
  managerFeeAccount: PublicKey
  pairedQuoteMint: PublicKey
  managedPairPda: PublicKey
  creator: PublicKey
  totalHarvested: bigint
  totalBurned: bigint
  totalLiqRouted: bigint
  totalTorosolBurned: bigint
  totalCreatorFees: bigint
  totalCrankTips: bigint
  launchSlot: bigint
  minHarvestThreshold: bigint
  lastHarvestTs: bigint
  lastEpochCranked: bigint
  minCrankCooldownSecs: number
  transferFeeBps: number
  creatorHarvestBps: number
  burnShareBps: number
  addLiqShareBps: number
  maxSpotTwapDevBps: number
  aggroPreset: number
  decimals: number
  bump: number
  hasManagedPair: boolean
  transferHookEnabled: boolean
  /** v2.2 bit flags @ acct offset 427 (0x01 = PDA owns StakePool manager, 0x02 = initialized) */
  poolFeeFlags?: number
  /** v2.2 realtime StakePool SolDeposit/StakeDeposit fee (bps @ acct offset 428) */
  solDepositFeeBps?: number
  /** v2.2 epoch-bounded StakePool SolWithdrawal/StakeWithdrawal fee (bps @ acct offset 430) */
  solWithdrawalFeeBps?: number
  transferFeeLeverMode?: number
  twapLastCrankTs?: bigint
  twapMinObsSpacingSecs?: number
}

export interface DecodedWrapVault {
  address: PublicKey
  unwrappedMint: PublicKey
  unwrappedTokenProgram: PublicKey
  wrappedMint: PublicKey
  escrow: PublicKey
  feeVault: PublicKey
  protocolFeeTreasury: PublicKey
  creator: PublicKey
  creatorFeeAccount: PublicKey
  managedPair: PublicKey
  vaultId: bigint
  maxFee: bigint
  minInitialWrap: bigint
  minHarvestThreshold: bigint
  totalWrappedBurned: bigint
  totalTorosolBurned: bigint
  totalProtocolFeesUnwrapped: bigint
  totalReferralWrapped: bigint
  totalCreatorHarvested: bigint
  totalSlotRefFees: bigint
  totalUnwrapFeesRetained: bigint
  totalKeeperTipsPaid: bigint
  auctionStartTs: bigint
  auctionDurationSecs: bigint
  auctionStartPriceTorosol: bigint
  auctionMinTorosolBid: bigint
  protocolFeeBps: number
  crankTipBps: number
  creatorHarvestBps: number
  burnShareBps: number
  aggroPreset: number
  enableTransferHook: boolean
  unwrappedDecimals: number
  bump: number
  wrappedMintBump: number
  escrowBump: number
  feeVaultBump: number
  treasuryBump: number
  /** Recursive PR #694 Shield Stacking depth (1 = base/LST wrap, 2+ = wrap-of-a-wrap) */
  wrapDepth: number
  transferFeeLeverMode?: number
  unwrapFeeLeverMode?: number
  referralFeeLeverMode?: number
  twapLastCrankTs?: bigint
  twapMinObsSpacingSecs?: number
}

export interface PairTwapObservation {
  timestamp: bigint
  slot: bigint
  cumPriceX64: bigint
}

export interface DecodedManagedPair {
  address: PublicKey
  twapObs?: PairTwapObservation[]
  twapLastPriceX64?: bigint
  twapLastTimestamp: bigint
  twapLastSlot: bigint
  twapHead?: number
  twapCount?: number
  twapWindowSecs?: bigint
  whirlpoolFeeCurrentBps: number
  whirlpoolFeeMode: number
  burnSplitCurrentBps: number
  minRebalanceSlots: bigint
  lastRebalanceSlot: bigint
  rebalanceCount: bigint
  crankCount: bigint
  totalAssetBurned: bigint
  totalTorosolBurned: bigint
  totalLiqAddedAsset: bigint
  totalLiqAddedTorosol: bigint
  pendingAddLiqAsset: bigint
  pendingAddLiqTorosol: bigint
  pendingProtocolSinkAsset: bigint
  pendingSlotRefAsset: bigint
  pendingSlotRefTorosol: bigint
  totalCreatorHarvestedAsset: bigint
  totalCreatorHarvestedTorosol: bigint
  minHarvestThreshold: bigint
  minCrankCooldownSecs: bigint
  lastRebalanceTs: bigint
  keeperBountyPoolAsset: bigint
  keeperBountyPoolTorosol: bigint
  depthAllocatedTotal: bigint
  widthAllocatedTotal: bigint
  minExpandSurplus: bigint
  tickLower: number
  tickUpper: number
  lowerWidthTicks: number
  upperWidthTicks: number
  hysteresisTicks: number
  lastFloorTick: number
  /** Backing per wrapped atom (Q64) at the last floor update; the program ratchets the floor from it (WrappedAsset pairs) */
  lastBackingRatioX64?: bigint
  tickSpacingI32: number
  flags: number
  tickSpacing: number
  creatorHarvestBps: number
  crankTipBps: number
  protocolFeeBpsFloor: number
  maxSpotTwapDevBps: number
  inventoryImbalanceBps: number
  keeperBountyBps: number
  bridgeEdgesCount: number
  assetMint: PublicKey
  torosolMint: PublicKey
  backingAccount: PublicKey
  backingProgram: PublicKey
  whirlpool: PublicKey
  whirlpoolsConfig: PublicKey
  tokenVaultA: PublicKey
  tokenVaultB: PublicKey
  position: PublicKey
  positionMint: PublicKey
  positionTokenAccount: PublicKey
  pairAssetAta: PublicKey
  pairTorosolAta: PublicKey
  creator: PublicKey
  creatorFeeAssetAta: PublicKey
  creatorFeeTorosolAta: PublicKey
  pairKind: number
  torosolIsA: boolean
  assetDecimals: number
  bump: number
  solBridgeBump: number
  graphExpandEnabled: boolean
}

export interface ParsedPythPriceUpdateV2 {
  address: PublicKey
  writeAuthority: PublicKey
  verificationLevel: number
  feedId: Uint8Array
  price: bigint
  conf: bigint
  expo: number
  publishTime: bigint
  prevPublishTime: bigint
}

export interface PythVerificationResult {
  valid: boolean
  reason?: string
  ageSecs: bigint
  confBps: bigint
}

export interface DecodedOrcaWhirlpool {
  address: PublicKey
  whirlpoolsConfig: PublicKey
  tickSpacing: number
  feeRate: number
  protocolFeeRate: number
  liquidity: bigint
  sqrtPrice: bigint
  tickCurrentIndex: number
  protocolFeeOwedA: bigint
  protocolFeeOwedB: bigint
  tokenMintA: PublicKey
  tokenVaultA: PublicKey
  tokenMintB: PublicKey
  tokenVaultB: PublicKey
  feeGrowthGlobalA?: bigint
  feeGrowthGlobalB?: bigint
}

export interface DecodedOrcaWhirlpoolsConfig {
  address: PublicKey
  feeAuthority: PublicKey
  collectProtocolFeesAuthority: PublicKey
  rewardEmissionsSuperAuthority: PublicKey
  defaultProtocolFeeRate: number
}

export interface DecodedTokenBalance {
  address: PublicKey
  mint: PublicKey
  owner: PublicKey
  amount: bigint
}

export interface DecodedOrcaPosition {
  address: PublicKey
  whirlpool: PublicKey
  positionMint: PublicKey
  liquidity: bigint
  tickLowerIndex: number
  tickUpperIndex: number
  feeGrowthCheckpointA?: bigint
  feeOwedA: bigint
  feeGrowthCheckpointB?: bigint
  feeOwedB: bigint
  /** Live estimated uncollected fees (feeOwed + accrued feeGrowth delta), computed dynamically on discovery */
  estimatedFeeA?: bigint
  estimatedFeeB?: bigint
}

export interface DiscoveredGraphEdgePosition {
  pairAddress: PublicKey
  whirlpool: DecodedOrcaWhirlpool
  whirlpoolsConfig?: DecodedOrcaWhirlpoolsConfig
  position: DecodedOrcaPosition
  positionTokenAccount: PublicKey
  pdaAtaA: PublicKey
  pdaAtaB: PublicKey
  tokenProgramA: PublicKey
  tokenProgramB: PublicKey
}

export interface WithheldSourceAccount {
  address: PublicKey
  owner: PublicKey
  withheldAmount: bigint
}

export interface MintWithheldSummary {
  mint: PublicKey
  decimals: number
  supply: bigint
  /** Active epoch-resolved transfer fee in bps (aligned with activeFeeBps). */
  transferFeeBps: number
  /** Active epoch-resolved transfer fee in bps for the current epoch. */
  activeFeeBps?: number
  /** Active epoch-resolved Token-2022 maximumFee cap for the current epoch. */
  activeMaxFee?: bigint
  /** Scheduled newerTransferFee in bps (takes effect at newerEpoch). */
  scheduledFeeBps?: number
  /** Solana epoch at which scheduledFeeBps activates (0n if no TransferFeeConfig). */
  newerEpoch?: bigint
  mintWithheld: bigint
  /** All Token-2022 holder accounts & Orca Whirlpool vaults with withheldAmount > 0, sorted DESC. */
  sourceAccounts: WithheldSourceAccount[]
  totalHarvestable: bigint
  safetySnapshot?: MintSafetySnapshot
}

export interface DecodedStakePoolState {
  address: PublicKey
  owner: PublicKey
  manager?: PublicKey
  totalLamports: bigint
  poolTokenSupply: bigint
  lastUpdateEpoch?: bigint
}

export interface DiscoveredProtocolState {
  programId: PublicKey
  slot: number
  epoch: number
  unixTimestamp: bigint
  protocolConfig: DecodedProtocolConfig | null
  routerConfig?: DecodedRouterConfig | null
  routerFeeVaultLamports?: bigint
  routerFeeVaultRentExemptLamports?: bigint
  launchedLsts: DecodedLaunchedLst[]
  wrapVaults: DecodedWrapVault[]
  managedPairs: DecodedManagedPair[]
  whirlpools: Map<string, DecodedOrcaWhirlpool>
  whirlpoolsConfigs: Map<string, DecodedOrcaWhirlpoolsConfig>
  tokenBalances: Map<string, DecodedTokenBalance>
  positions?: Map<string, DecodedOrcaPosition>
  graphEdgePositionsByPair?: Map<string, DiscoveredGraphEdgePosition[]>
  withheldByMint?: Map<string, MintWithheldSummary>
  stakePoolOwners?: Map<string, PublicKey>
  stakePoolStates?: Map<string, DecodedStakePoolState>
  mintSafety?: Map<string, MintSafetySnapshot>
  /** Optional keeper-owned token account balances (populated when discoverProtocolAccounts receives options.keeper) */
  keeperTokenBalances?: Map<string, bigint>
  /** Optional keeper native SOL balance folded into batched discovery (0 extra getBalance RPCs) */
  keeperBalanceLamports?: bigint
}

// =============================================================================
// Low-Level Little-Endian Buffer Helpers
// =============================================================================

function toBuffer(data: Uint8Array | Buffer): Buffer {
  return Buffer.isBuffer(data) ? data : Buffer.from(data.buffer, data.byteOffset, data.byteLength)
}

export function hasDiscriminator(data: Uint8Array, expected: Uint8Array): boolean {
  if (data.length < expected.length) return false
  for (let i = 0; i < expected.length; i += 1) {
    if (data[i] !== expected[i]) return false
  }
  return true
}

function readPubkey(buf: Buffer, offset: number): PublicKey {
  return new PublicKey(buf.subarray(offset, offset + 32))
}

function readU128LE(buf: Buffer, offset: number): bigint {
  const lo = buf.readBigUInt64LE(offset)
  const hi = buf.readBigUInt64LE(offset + 8)
  return lo | (hi << 64n)
}

// =============================================================================
// Zero-Copy Account Decoders (Verified Offset-by-Offset Against Rust Source)
// =============================================================================

export function decodeProtocolConfig(address: PublicKey, raw: Uint8Array): DecodedProtocolConfig {
  const buf = toBuffer(raw)
  if (buf.length < PROTOCOL_CONFIG_HEADER_MIN_SIZE || !hasDiscriminator(buf, ACCOUNT_DISCRIM.ProtocolConfig)) {
    throw new Error(`Invalid ProtocolConfig account ${address.toBase58()} (len=${buf.length})`)
  }
  const hasFull = buf.length >= PROTOCOL_CONFIG_SIZE
  return {
    address,
    torosolMint: readPubkey(buf, 8),
    torosolStakePool: readPubkey(buf, 40),
    torosolStakePoolProgram: readPubkey(buf, 72),
    authority: readPubkey(buf, 104),
    launchFeeLamports: buf.readBigUInt64LE(136),
    totalTorosolBurned: buf.readBigUInt64LE(144),
    totalSolBurnedToSink: buf.readBigUInt64LE(152),
    totalLaunches: buf.readBigUInt64LE(160),
    totalWraps: buf.readBigUInt64LE(168),
    totalManagedPairs: buf.readBigUInt64LE(176),
    protocolFeeBps: buf.readUInt16LE(184),
    crankTipBps: buf.readUInt16LE(186),
    burnShareBps: buf.readUInt16LE(188),
    addLiqShareBps: buf.readUInt16LE(190),
    routerFeeBps: buf.readUInt16LE(192),
    aggroPreset: buf.readUInt8(194),
    bump: buf.readUInt8(195),
    sinkBump: buf.readUInt8(196),
    ...(hasFull
      ? {
          protocolFeeLeverMode: buf.readUInt8(246),
          routerFeeLeverMode: buf.readUInt8(302),
          twapLastCrankTs: buf.readBigInt64LE(384),
          twapMinObsSpacingSecs: buf.readUInt32LE(400),
        }
      : {}),
  }
}

export function decodeRouterConfig(address: PublicKey, raw: Uint8Array): DecodedRouterConfig {
  const buf = toBuffer(raw)
  if (buf.length < ROUTER_CONFIG_MIN_SIZE || !hasDiscriminator(buf, ACCOUNT_DISCRIM.RouterConfig)) {
    throw new Error(`Invalid RouterConfig account ${address.toBase58()} (len=${buf.length})`)
  }
  const hasFull = buf.length >= ROUTER_CONFIG_SIZE
  return {
    address,
    torosolMint: readPubkey(buf, 8),
    torosolStakePool: readPubkey(buf, 40),
    referenceWhirlpool: readPubkey(buf, 72),
    totalRoutes: buf.readBigUInt64LE(104),
    totalSolRouted: buf.readBigUInt64LE(112),
    lastCrankedSolRouted: buf.readBigUInt64LE(120),
    totalFeesSkimmedLamports: buf.readBigUInt64LE(128),
    totalTorosolBurned: buf.readBigUInt64LE(136),
    crankTipBps: buf.readUInt16LE(144),
    aggroPreset: buf.readUInt8(146),
    bump: buf.readUInt8(147),
    feeVaultBump: buf.readUInt8(148),
    ...(hasFull
      ? {
          feeLeverCurrentBps: buf.readUInt16LE(184),
          feeLeverMode: buf.readUInt8(198),
          twapLastCrankTs: buf.readBigInt64LE(280),
          twapMinObsSpacingSecs: buf.readUInt32LE(296),
        }
      : {}),
  }
}

export function decodeLaunchedLst(address: PublicKey, raw: Uint8Array): DecodedLaunchedLst {
  const buf = toBuffer(raw)
  if (buf.length < LAUNCHED_LST_HEADER_MIN_SIZE || !hasDiscriminator(buf, ACCOUNT_DISCRIM.LaunchedLst)) {
    throw new Error(`Invalid LaunchedLst account ${address.toBase58()} (len=${buf.length})`)
  }
  const hasFull = buf.length >= LAUNCHED_LST_SIZE
  return {
    address,
    mint: readPubkey(buf, 8),
    stakePool: readPubkey(buf, 40),
    stakePoolProgram: readPubkey(buf, 72),
    withdrawAuthority: readPubkey(buf, 104),
    reserveStake: readPubkey(buf, 136),
    validatorList: readPubkey(buf, 168),
    managerFeeAccount: readPubkey(buf, 200),
    pairedQuoteMint: readPubkey(buf, 232),
    managedPairPda: readPubkey(buf, 264),
    creator: readPubkey(buf, 296),
    totalHarvested: buf.readBigUInt64LE(328),
    totalBurned: buf.readBigUInt64LE(336),
    totalLiqRouted: buf.readBigUInt64LE(344),
    totalTorosolBurned: buf.readBigUInt64LE(352),
    totalCreatorFees: buf.readBigUInt64LE(360),
    totalCrankTips: buf.readBigUInt64LE(368),
    launchSlot: buf.readBigUInt64LE(376),
    minHarvestThreshold: buf.readBigUInt64LE(384),
    lastHarvestTs: buf.readBigInt64LE(392),
    lastEpochCranked: buf.readBigUInt64LE(400),
    minCrankCooldownSecs: buf.readUInt32LE(408),
    transferFeeBps: buf.readUInt16LE(412),
    creatorHarvestBps: buf.readUInt16LE(414),
    burnShareBps: buf.readUInt16LE(416),
    addLiqShareBps: buf.readUInt16LE(418),
    maxSpotTwapDevBps: buf.readUInt16LE(420),
    aggroPreset: buf.readUInt8(422),
    decimals: buf.readUInt8(423),
    bump: buf.readUInt8(424),
    hasManagedPair: buf.readUInt8(425) !== 0,
    transferHookEnabled: buf.readUInt8(426) !== 0,
    poolFeeFlags: buf.readUInt8(427),
    solDepositFeeBps: buf.readUInt16LE(428),
    solWithdrawalFeeBps: buf.readUInt16LE(430),
    ...(hasFull
      ? {
          transferFeeLeverMode: buf.readUInt8(478),
          twapLastCrankTs: buf.readBigInt64LE(560),
          twapMinObsSpacingSecs: buf.readUInt32LE(576),
        }
      : {}),
  }
}

export function decodeWrapVault(address: PublicKey, raw: Uint8Array): DecodedWrapVault {
  const buf = toBuffer(raw)
  if (buf.length < WRAP_VAULT_SIZE || !hasDiscriminator(buf, ACCOUNT_DISCRIM.WrapVault)) {
    throw new Error(`Invalid WrapVault account ${address.toBase58()} (len=${buf.length})`)
  }
  return {
    address,
    unwrappedMint: readPubkey(buf, 8),
    unwrappedTokenProgram: readPubkey(buf, 40),
    wrappedMint: readPubkey(buf, 72),
    escrow: readPubkey(buf, 104),
    feeVault: readPubkey(buf, 136),
    protocolFeeTreasury: readPubkey(buf, 168),
    creator: readPubkey(buf, 200),
    creatorFeeAccount: readPubkey(buf, 232),
    managedPair: readPubkey(buf, 264),
    vaultId: buf.readBigUInt64LE(296),
    maxFee: buf.readBigUInt64LE(304),
    minInitialWrap: buf.readBigUInt64LE(312),
    minHarvestThreshold: buf.readBigUInt64LE(320),
    totalWrappedBurned: buf.readBigUInt64LE(328),
    totalTorosolBurned: buf.readBigUInt64LE(336),
    totalProtocolFeesUnwrapped: buf.readBigUInt64LE(344),
    totalReferralWrapped: buf.readBigUInt64LE(352),
    totalCreatorHarvested: buf.readBigUInt64LE(360),
    totalSlotRefFees: buf.readBigUInt64LE(368),
    totalUnwrapFeesRetained: buf.readBigUInt64LE(376),
    totalKeeperTipsPaid: buf.readBigUInt64LE(384),
    auctionStartTs: buf.readBigInt64LE(392),
    auctionDurationSecs: buf.readBigUInt64LE(400),
    auctionStartPriceTorosol: buf.readBigUInt64LE(408),
    auctionMinTorosolBid: buf.readBigUInt64LE(416),
    protocolFeeBps: buf.readUInt16LE(1720),
    crankTipBps: buf.readUInt16LE(1722),
    creatorHarvestBps: buf.readUInt16LE(1724),
    burnShareBps: buf.readUInt16LE(1726),
    aggroPreset: buf.readUInt8(1728),
    enableTransferHook: buf.readUInt8(1729) !== 0,
    unwrappedDecimals: buf.readUInt8(1730),
    bump: buf.readUInt8(1731),
    wrappedMintBump: buf.readUInt8(1732),
    escrowBump: buf.readUInt8(1733),
    feeVaultBump: buf.readUInt8(1734),
    treasuryBump: buf.readUInt8(1735),
    wrapDepth: buf.readUInt8(1736),
    transferFeeLeverMode: buf.readUInt8(470),
    unwrapFeeLeverMode: buf.readUInt8(526),
    referralFeeLeverMode: buf.readUInt8(582),
    twapLastCrankTs: buf.readBigInt64LE(664),
    twapMinObsSpacingSecs: buf.readUInt32LE(680),
  }
}

const TWAP_RING_LEN = 16
const PAIR_TWAP_OBS_BYTES = 64
const U128_MASK = (1n << 128n) - 1n
const MIN_SQRT_PRICE_X64 = 4_295_048_016n
const MAX_SQRT_PRICE_X64 = 79_226_673_515_401_279_992_447_579_055n

function clampSqrtPriceX64(v: bigint): bigint {
  if (v < MIN_SQRT_PRICE_X64) return MIN_SQRT_PRICE_X64
  if (v > MAX_SQRT_PRICE_X64) return MAX_SQRT_PRICE_X64
  return v
}

/**
 * Mirrors `liq_manager::PairTwapRing::reference_price_x64` (liq_manager.rs:366-415):
 * computes the time-weighted average `sqrt_price_x64` over `twapWindowSecs` when `count >= 2`,
 * falling back to `twapLastPriceX64` when `count == 1` (or `elapsed <= 0`).
 * Returns `null` if no valid observation exists (or if the caller did not decode the TWAP ring).
 */
export function computePairTwapReferencePriceX64(
  pair: Pick<DecodedManagedPair, 'twapObs' | 'twapLastPriceX64' | 'twapHead' | 'twapCount' | 'twapWindowSecs'>,
): bigint | null {
  const count = pair.twapCount ?? 0
  if (count <= 0) return null

  const obs = pair.twapObs
  const head = pair.twapHead ?? 0
  const windowSecs = pair.twapWindowSecs && pair.twapWindowSecs > 0n ? pair.twapWindowSecs : 120n

  if (count >= 2 && obs && obs.length >= TWAP_RING_LEN && head >= 0 && head < TWAP_RING_LEN) {
    const latest = obs[head]!
    const targetTs = latest.timestamp - windowSecs
    let chosen = latest
    const valid = Math.min(count, TWAP_RING_LEN)
    for (let step = 1; step < valid; step += 1) {
      const idx = (head + TWAP_RING_LEN - step) % TWAP_RING_LEN
      const cand = obs[idx]!
      if (cand.timestamp >= latest.timestamp) continue
      chosen = cand
      if (cand.timestamp <= targetTs) break
    }
    const elapsed = latest.timestamp - chosen.timestamp
    if (elapsed > 0n) {
      const dCum = (latest.cumPriceX64 - chosen.cumPriceX64) & U128_MASK
      const avg = dCum / elapsed
      if (avg > 0n) return clampSqrtPriceX64(avg)
    }
  }

  const lastP = pair.twapLastPriceX64 ?? 0n
  if (lastP >= MIN_SQRT_PRICE_X64 && lastP <= MAX_SQRT_PRICE_X64) {
    return lastP
  }
  return null
}

/**
 * Mirrors `liq_manager::price_delta_bps(sp1, sp2)` (liq_manager.rs:1964-1981) bit-for-bit:
 * symmetric shift-normalized `((hi >> shift)^2 - (lo >> shift)^2) * 10_000 / (lo >> shift)^2`
 * where `hi = max(sp1, sp2)` and `lo = min(sp1, sp2)`.
 */
export function computeSqrtPriceDeltaBps(refSqrtPriceX64: bigint, spotSqrtPriceX64: bigint): number {
  if (refSqrtPriceX64 <= 0n || spotSqrtPriceX64 <= 0n) return Number.POSITIVE_INFINITY
  if (refSqrtPriceX64 === spotSqrtPriceX64) return 0
  const [hi, lo] =
    spotSqrtPriceX64 > refSqrtPriceX64 ? [spotSqrtPriceX64, refSqrtPriceX64] : [refSqrtPriceX64, spotSqrtPriceX64]
  const hiBits = hi.toString(2).length
  const shift = hiBits > 56 ? BigInt(hiBits - 56) : 0n
  const h = hi >> shift
  const lRaw = lo >> shift
  const l = lRaw > 0n ? lRaw : 1n
  const h2 = h * h
  const l2 = l * l
  if (h2 <= l2) return 0
  const bps = ((h2 - l2) * 10_000n) / l2
  return bps > 1_000_000_000n ? 1_000_000_000 : Number(bps)
}

export function decodeManagedPair(address: PublicKey, raw: Uint8Array): DecodedManagedPair {
  const buf = toBuffer(raw)
  if (buf.length < MANAGED_PAIR_SIZE || !hasDiscriminator(buf, ACCOUNT_DISCRIM.ManagedPair)) {
    throw new Error(`Invalid ManagedPair account ${address.toBase58()} (len=${buf.length})`)
  }
  const twapObs: PairTwapObservation[] = []
  for (let i = 0; i < TWAP_RING_LEN; i += 1) {
    const off = 8 + i * PAIR_TWAP_OBS_BYTES
    twapObs.push({
      timestamp: buf.readBigInt64LE(off),
      slot: buf.readBigUInt64LE(off + 8),
      cumPriceX64: readU128LE(buf, off + 16),
    })
  }
  return {
    address,
    // PairTwapRing occupies 8..1072 (obs[16]: 8..1032, last_price_x64: 1032..1048, last_timestamp: 1048..1056, last_slot: 1056..1064, head: 1064, count: 1065)
    twapObs,
    twapLastPriceX64: readU128LE(buf, 1032),
    twapLastTimestamp: buf.readBigInt64LE(1048),
    twapLastSlot: buf.readBigUInt64LE(1056),
    twapHead: buf.readUInt8(1064),
    twapCount: buf.readUInt8(1065),
    // PairFeeLever whirlpool_fee_lever occupies 1072..1096 (twap_window_secs: 1072..1080, current_bps: 1080..1082, mode: 1094)
    twapWindowSecs: buf.readBigInt64LE(1072),
    whirlpoolFeeCurrentBps: buf.readUInt16LE(1080),
    whirlpoolFeeMode: buf.readUInt8(1094),
    // PairFeeLever burn_split_lever occupies 1096..1120 (current_bps: 1104..1106)
    burnSplitCurrentBps: buf.readUInt16LE(1104),
    // last_backing_ratio_x64: [u64; 2] occupies 1184..1200
    lastBackingRatioX64: readU128LE(buf, 1184),
    // 27 * u64/i64 starting at offset 1200
    minRebalanceSlots: buf.readBigUInt64LE(1200),
    lastRebalanceSlot: buf.readBigUInt64LE(1208),
    rebalanceCount: buf.readBigUInt64LE(1216),
    crankCount: buf.readBigUInt64LE(1224),
    totalAssetBurned: buf.readBigUInt64LE(1232),
    totalTorosolBurned: buf.readBigUInt64LE(1240),
    totalLiqAddedAsset: buf.readBigUInt64LE(1248),
    totalLiqAddedTorosol: buf.readBigUInt64LE(1256),
    pendingAddLiqAsset: buf.readBigUInt64LE(1264),
    pendingAddLiqTorosol: buf.readBigUInt64LE(1272),
    pendingProtocolSinkAsset: buf.readBigUInt64LE(1280),
    pendingSlotRefAsset: buf.readBigUInt64LE(1288),
    pendingSlotRefTorosol: buf.readBigUInt64LE(1296),
    totalCreatorHarvestedAsset: buf.readBigUInt64LE(1304),
    totalCreatorHarvestedTorosol: buf.readBigUInt64LE(1312),
    minHarvestThreshold: buf.readBigUInt64LE(1352),
    minCrankCooldownSecs: buf.readBigInt64LE(1360),
    lastRebalanceTs: buf.readBigInt64LE(1368),
    keeperBountyPoolAsset: buf.readBigUInt64LE(1376),
    keeperBountyPoolTorosol: buf.readBigUInt64LE(1384),
    depthAllocatedTotal: buf.readBigUInt64LE(1392),
    widthAllocatedTotal: buf.readBigUInt64LE(1400),
    minExpandSurplus: buf.readBigUInt64LE(1408),
    // 8 * i32/u32 at 1416..1448
    tickLower: buf.readInt32LE(1416),
    tickUpper: buf.readInt32LE(1420),
    lowerWidthTicks: buf.readInt32LE(1424),
    upperWidthTicks: buf.readInt32LE(1428),
    hysteresisTicks: buf.readInt32LE(1432),
    lastFloorTick: buf.readInt32LE(1436),
    tickSpacingI32: buf.readInt32LE(1440),
    flags: buf.readUInt32LE(1444),
    // 8 * u16 at 1448..1464
    tickSpacing: buf.readUInt16LE(1448),
    creatorHarvestBps: buf.readUInt16LE(1450),
    crankTipBps: buf.readUInt16LE(1452),
    protocolFeeBpsFloor: buf.readUInt16LE(1454),
    maxSpotTwapDevBps: buf.readUInt16LE(1456),
    inventoryImbalanceBps: buf.readUInt16LE(1458),
    keeperBountyBps: buf.readUInt16LE(1460),
    bridgeEdgesCount: buf.readUInt16LE(1462),
    // 16 * 32B addresses at 1464..1976
    assetMint: readPubkey(buf, 1464),
    torosolMint: readPubkey(buf, 1496),
    backingAccount: readPubkey(buf, 1528),
    backingProgram: readPubkey(buf, 1560),
    whirlpool: readPubkey(buf, 1592),
    whirlpoolsConfig: readPubkey(buf, 1624),
    tokenVaultA: readPubkey(buf, 1656),
    tokenVaultB: readPubkey(buf, 1688),
    position: readPubkey(buf, 1720),
    positionMint: readPubkey(buf, 1752),
    positionTokenAccount: readPubkey(buf, 1784),
    pairAssetAta: readPubkey(buf, 1816),
    pairTorosolAta: readPubkey(buf, 1848),
    creator: readPubkey(buf, 1880),
    creatorFeeAssetAta: readPubkey(buf, 1912),
    creatorFeeTorosolAta: readPubkey(buf, 1944),
    // 8 * u8 at 1976..1984
    pairKind: buf.readUInt8(1976),
    torosolIsA: buf.readUInt8(1977) !== 0,
    assetDecimals: buf.readUInt8(1978),
    bump: buf.readUInt8(1979),
    solBridgeBump: buf.readUInt8(1980),
    graphExpandEnabled: buf.readUInt8(1981) !== 0,
  }
}

// =============================================================================
// Pyth PriceUpdateV2 Decoder & Freshness/Confidence Validator (Tier 2 Fallback)
// =============================================================================

export function parsePythPriceUpdateV2(
  address: PublicKey,
  raw: Uint8Array,
  owner?: PublicKey,
): ParsedPythPriceUpdateV2 {
  if (owner && !owner.equals(PYTH_RECEIVER_PROGRAM_ID)) {
    throw new Error(
      `Pyth PriceUpdateV2 ${address.toBase58()} has invalid owner ${owner.toBase58()} (expected ${PYTH_RECEIVER_PROGRAM_ID.toBase58()})`,
    )
  }
  const buf = toBuffer(raw)
  if (buf.length < PYTH_PRICE_UPDATE_V2_MIN_SIZE || !hasDiscriminator(buf, PYTH_PRICE_UPDATE_V2_DISC)) {
    throw new Error(`Invalid Pyth PriceUpdateV2 account ${address.toBase58()} (len=${buf.length})`)
  }
  return {
    address,
    writeAuthority: readPubkey(buf, 8),
    verificationLevel: buf.readUInt8(40),
    feedId: Uint8Array.from(buf.subarray(41, 73)),
    price: buf.readBigInt64LE(73),
    conf: buf.readBigUInt64LE(81),
    expo: buf.readInt32LE(89),
    publishTime: buf.readBigInt64LE(93),
    prevPublishTime: buf.readBigInt64LE(101),
  }
}

export function verifyPythPriceFreshAndTight(
  parsed: ParsedPythPriceUpdateV2,
  nowUnixSecs: bigint,
  maxOracleAgeSecs = BigInt(DEFAULT_MAX_ORACLE_AGE_SECS),
  maxConfBps = BigInt(MAX_PYTH_CONF_BPS),
): PythVerificationResult {
  if (parsed.verificationLevel !== 1) {
    return { valid: false, reason: 'verification_level_not_full', ageSecs: 0n, confBps: 0n }
  }
  if (parsed.price <= 0n) {
    return { valid: false, reason: 'non_positive_price', ageSecs: 0n, confBps: 0n }
  }
  if (parsed.prevPublishTime >= parsed.publishTime) {
    return { valid: false, reason: 'non_monotonic_publish_time', ageSecs: 0n, confBps: 0n }
  }
  if (parsed.publishTime > nowUnixSecs + BigInt(MAX_PYTH_FUTURE_SKEW_SECS)) {
    return { valid: false, reason: 'future_publish_time_skew', ageSecs: 0n, confBps: 0n }
  }
  const ageSecs = nowUnixSecs >= parsed.publishTime ? nowUnixSecs - parsed.publishTime : 0n
  if (ageSecs > maxOracleAgeSecs) {
    return { valid: false, reason: `stale_oracle_age_${ageSecs}s`, ageSecs, confBps: 0n }
  }
  const confBps = (parsed.conf * 10_000n) / parsed.price
  if (parsed.conf * 10_000n > parsed.price * maxConfBps) {
    return { valid: false, reason: `wide_confidence_${confBps}bps`, ageSecs, confBps }
  }
  return { valid: true, ageSecs, confBps }
}

// =============================================================================
// Orca Whirlpool & SPL/Token-2022 Decoders
// =============================================================================

export function decodeOrcaWhirlpool(address: PublicKey, raw: Uint8Array): DecodedOrcaWhirlpool {
  const buf = toBuffer(raw)
  if (buf.length < ORCA_WHIRLPOOL_MIN_SIZE) {
    throw new Error(`Invalid Orca Whirlpool account ${address.toBase58()} (len=${buf.length})`)
  }
  return {
    address,
    whirlpoolsConfig: readPubkey(buf, 8),
    tickSpacing: buf.readUInt16LE(41),
    feeRate: buf.readUInt16LE(45),
    protocolFeeRate: buf.readUInt16LE(47),
    liquidity: readU128LE(buf, 49),
    sqrtPrice: readU128LE(buf, 65),
    tickCurrentIndex: buf.readInt32LE(81),
    protocolFeeOwedA: buf.readBigUInt64LE(85),
    protocolFeeOwedB: buf.readBigUInt64LE(93),
    tokenMintA: readPubkey(buf, 101),
    tokenVaultA: readPubkey(buf, 133),
    tokenMintB: readPubkey(buf, 181),
    tokenVaultB: readPubkey(buf, 213),
    ...(buf.length >= 261
      ? {
          feeGrowthGlobalA: readU128LE(buf, 165),
          feeGrowthGlobalB: readU128LE(buf, 245),
        }
      : {}),
  }
}

export function decodeOrcaWhirlpoolsConfig(address: PublicKey, raw: Uint8Array): DecodedOrcaWhirlpoolsConfig {
  const buf = toBuffer(raw)
  if (buf.length < ORCA_WHIRLPOOLS_CONFIG_MIN_SIZE || !hasDiscriminator(buf, ORCA_WHIRLPOOLS_CONFIG_DISC)) {
    throw new Error(`Invalid Orca WhirlpoolsConfig account ${address.toBase58()} (len=${buf.length})`)
  }
  return {
    address,
    feeAuthority: readPubkey(buf, 8),
    collectProtocolFeesAuthority: readPubkey(buf, 40),
    rewardEmissionsSuperAuthority: readPubkey(buf, 72),
    defaultProtocolFeeRate: buf.readUInt16LE(104),
  }
}

export function decodeOrcaPosition(address: PublicKey, raw: Uint8Array): DecodedOrcaPosition {
  const buf = toBuffer(raw)
  if (buf.length < ORCA_POSITION_MIN_SIZE) {
    throw new Error(`Invalid Orca Position account ${address.toBase58()} (len=${buf.length})`)
  }
  return {
    address,
    whirlpool: readPubkey(buf, 8),
    positionMint: readPubkey(buf, 40),
    liquidity: readU128LE(buf, 72),
    tickLowerIndex: buf.readInt32LE(88),
    tickUpperIndex: buf.readInt32LE(92),
    feeGrowthCheckpointA: readU128LE(buf, 96),
    feeOwedA: buf.readBigUInt64LE(112),
    feeGrowthCheckpointB: readU128LE(buf, 120),
    feeOwedB: buf.readBigUInt64LE(136),
  }
}

function subU128Wrap(a: bigint, b: bigint): bigint {
  return (a - b) & U128_MASK
}

export function readTickFeeGrowthOutside(
  tickArrayData: Buffer | undefined,
  tickIndex: number,
  tickSpacing: number,
): { a: bigint; b: bigint } | null {
  if (!tickArrayData || tickSpacing <= 0) return null

  // Orca V2 DynamicTickArray: 8B disc + 4B start_tick_index + 32B whirlpool + 16B tick_bitmap (60B header)
  // followed by 88 variable-length DynamicTick entries (tag 0 = 1B uninitialized, tag 1 = 113B initialized).
  if (hasDiscriminator(tickArrayData, ORCA_DYNAMIC_TICK_ARRAY_DISC)) {
    if (tickArrayData.length < 60 + 88) return null
    const startTickIndex = tickArrayData.readInt32LE(8)
    const offset = (tickIndex - startTickIndex) / tickSpacing
    if (!Number.isInteger(offset) || offset < 0 || offset >= 88) return null
    let pos = 60
    for (let i = 0; i <= offset; i++) {
      if (pos >= tickArrayData.length) return null
      const tag = tickArrayData[pos]
      if (tag === 0) {
        if (i === offset) return { a: 0n, b: 0n }
        pos += 1
      } else if (tag === 1) {
        if (pos + 113 > tickArrayData.length) return null
        if (i === offset) {
          return {
            a: readU128LE(tickArrayData, pos + 33),
            b: readU128LE(tickArrayData, pos + 49),
          }
        }
        pos += 113
      } else {
        return null
      }
    }
    return null
  }

  // Legacy Orca FixedTickArray: 8B disc + 4B start_tick_index + 88 * 113B Tick entries
  if (tickArrayData.length < 12 + 88 * 113) return null
  const startTickIndex = tickArrayData.readInt32LE(8)
  const offset = (tickIndex - startTickIndex) / tickSpacing
  if (!Number.isInteger(offset) || offset < 0 || offset >= 88) return null
  const base = 12 + offset * 113
  return {
    a: readU128LE(tickArrayData, base + 33),
    b: readU128LE(tickArrayData, base + 49),
  }
}

/**
 * Computes exact live uncollected Orca Whirlpool LP fees (including un-updated `feeGrowthGlobal`
 * minus tick-boundary `feeGrowthOutside` minus `feeGrowthCheckpoint`), so `crank_60_40` and
 * `collect_graph_edge_fees` fire whenever real trading fees accrue (never blind on `feeOwed === 0`)!
 */
export function estimateOrcaPositionFees(
  whirlpool: DecodedOrcaWhirlpool | undefined,
  pos: DecodedOrcaPosition,
  lowerTickArrayData?: Buffer,
  upperTickArrayData?: Buffer,
): { feeA: bigint; feeB: bigint } {
  let feeA = pos.feeOwedA
  let feeB = pos.feeOwedB
  if (
    !whirlpool ||
    pos.liquidity <= 0n ||
    whirlpool.feeGrowthGlobalA === undefined ||
    whirlpool.feeGrowthGlobalB === undefined ||
    pos.feeGrowthCheckpointA === undefined ||
    pos.feeGrowthCheckpointB === undefined
  ) {
    return { feeA, feeB }
  }

  const loOut = readTickFeeGrowthOutside(lowerTickArrayData, pos.tickLowerIndex, whirlpool.tickSpacing)
  const hiOut = readTickFeeGrowthOutside(upperTickArrayData, pos.tickUpperIndex, whirlpool.tickSpacing)

  let insideA: bigint
  let insideB: bigint
  if (loOut && hiOut) {
    const belowA =
      whirlpool.tickCurrentIndex >= pos.tickLowerIndex
        ? loOut.a
        : subU128Wrap(whirlpool.feeGrowthGlobalA, loOut.a)
    const belowB =
      whirlpool.tickCurrentIndex >= pos.tickLowerIndex
        ? loOut.b
        : subU128Wrap(whirlpool.feeGrowthGlobalB, loOut.b)
    const aboveA =
      whirlpool.tickCurrentIndex < pos.tickUpperIndex
        ? hiOut.a
        : subU128Wrap(whirlpool.feeGrowthGlobalA, hiOut.a)
    const aboveB =
      whirlpool.tickCurrentIndex < pos.tickUpperIndex
        ? hiOut.b
        : subU128Wrap(whirlpool.feeGrowthGlobalB, hiOut.b)
    insideA = subU128Wrap(subU128Wrap(whirlpool.feeGrowthGlobalA, belowA), aboveA)
    insideB = subU128Wrap(subU128Wrap(whirlpool.feeGrowthGlobalB, belowB), aboveB)
  } else {
    insideA = whirlpool.feeGrowthGlobalA
    insideB = whirlpool.feeGrowthGlobalB
  }

  const deltaA = subU128Wrap(insideA, pos.feeGrowthCheckpointA)
  const deltaB = subU128Wrap(insideB, pos.feeGrowthCheckpointB)
  // Guard against absurd u128 wraparound on synthetic/stale tick data (> 1e15 atoms cap)
  const accruedA = (deltaA * pos.liquidity) >> 64n
  const accruedB = (deltaB * pos.liquidity) >> 64n
  if (accruedA < 10n ** 15n) feeA += accruedA
  if (accruedB < 10n ** 15n) feeB += accruedB
  return { feeA, feeB }
}

export function decodeTokenAccountBalance(address: PublicKey, raw: Uint8Array): DecodedTokenBalance {
  const buf = toBuffer(raw)
  if (buf.length < TOKEN_ACCOUNT_MIN_SIZE) {
    throw new Error(`Invalid SPL/T22 TokenAccount ${address.toBase58()} (len=${buf.length})`)
  }
  return {
    address,
    mint: readPubkey(buf, 0),
    owner: readPubkey(buf, 32),
    amount: buf.readBigUInt64LE(64),
  }
}

// =============================================================================
// Ecosystem Member Index (Tier 0 Priority Lookup)
// =============================================================================

export function buildMemberMintMap(state: Pick<DiscoveredProtocolState, 'launchedLsts' | 'wrapVaults' | 'managedPairs'>): Map<string, PublicKey> {
  const map = new Map<string, PublicKey>()
  map.set(TOROSOL_MINT.toBase58(), TOROSOL_MINT)
  for (const lst of state.launchedLsts) {
    map.set(lst.mint.toBase58(), lst.address)
  }
  for (const vault of state.wrapVaults) {
    map.set(vault.wrappedMint.toBase58(), vault.address)
  }
  for (const pair of state.managedPairs) {
    if (!map.has(pair.assetMint.toBase58())) {
      map.set(pair.assetMint.toBase58(), pair.address)
    }
  }
  return map
}

// =============================================================================
// Live RPC Program Auto-Discovery (Merged GPA + TTL Cache + Batched Enrichment)
// =============================================================================

export const DEFAULT_PROGRAM_GPA_TTL_MS = 60_000
export const DEFAULT_WITHHELD_GPA_TTL_MS = 60_000
export const DEFAULT_GRAPH_EDGE_TTL_MS = 300_000
export const DEFAULT_EPOCH_INFO_TTL_MS = 60_000

export interface DiscoveryCacheOptions {
  /** TTL for full program getProgramAccounts topology scan (default 60_000 ms). */
  programGpaTtlMs?: number
  /** TTL for Token-2022 withheld-holder getProgramAccounts scans (default 60_000 ms). */
  withheldGpaTtlMs?: number
  /** TTL for ManagedPair external Orca NFT getTokenAccountsByOwner scans (default 300_000 ms). */
  graphEdgeTtlMs?: number
  /** TTL for getEpochInfo calls (default 60_000 ms; live slot updates free via context.slot). */
  epochInfoTtlMs?: number
}

export interface CachedGraphEdgeCandidate {
  pairAddress: PublicKey
  positionTokenAccount: PublicKey
  positionPda: PublicKey
}

export interface DiscoveryCache {
  programGpaTtlMs: number
  withheldGpaTtlMs: number
  graphEdgeTtlMs: number
  epochInfoTtlMs: number
  programGpaFetchedAtMs: number
  knownProgramAccountKeys: PublicKey[]
  withheldGpaFetchedAtMs: number
  withheldSourcesByMint: Map<string, WithheldSourceAccount[]>
  graphEdgeFetchedAtMs: number
  graphEdgeCandidates: CachedGraphEdgeCandidate[]
  scannedGraphPairKeys: Set<string>
  epochInfoFetchedAtMs: number
  cachedEpochInfo?: { epoch: number; absoluteSlot: number }
  rentExempt0?: number
  /** Forces immediate T22 withheld refresh for one mint (or all mints when omitted) on the next cycle. */
  invalidateWithheldMint(mintBase58?: string): void
  /** Forces immediate ManagedPair external bridge NFT rescan on the next cycle. */
  invalidateGraphEdges(): void
  /** Forces immediate unfiltered toroWtvp GPA topology rescan on the next cycle. */
  invalidateProgramTopology(): void
}

export function createDiscoveryCache(options: DiscoveryCacheOptions = {}): DiscoveryCache {
  const cache: DiscoveryCache = {
    programGpaTtlMs: options.programGpaTtlMs ?? DEFAULT_PROGRAM_GPA_TTL_MS,
    withheldGpaTtlMs: options.withheldGpaTtlMs ?? DEFAULT_WITHHELD_GPA_TTL_MS,
    graphEdgeTtlMs: options.graphEdgeTtlMs ?? DEFAULT_GRAPH_EDGE_TTL_MS,
    epochInfoTtlMs: options.epochInfoTtlMs ?? DEFAULT_EPOCH_INFO_TTL_MS,
    programGpaFetchedAtMs: 0,
    knownProgramAccountKeys: [],
    withheldGpaFetchedAtMs: 0,
    withheldSourcesByMint: new Map(),
    graphEdgeFetchedAtMs: 0,
    graphEdgeCandidates: [],
    scannedGraphPairKeys: new Set(),
    epochInfoFetchedAtMs: 0,
    cachedEpochInfo: undefined,
    rentExempt0: undefined,
    invalidateWithheldMint(mintBase58?: string) {
      if (mintBase58) {
        cache.withheldSourcesByMint.delete(mintBase58)
      } else {
        cache.withheldSourcesByMint.clear()
        cache.withheldGpaFetchedAtMs = 0
      }
    },
    invalidateGraphEdges() {
      cache.graphEdgeFetchedAtMs = 0
      cache.scannedGraphPairKeys.clear()
    },
    invalidateProgramTopology() {
      cache.programGpaFetchedAtMs = 0
      cache.knownProgramAccountKeys = []
    },
  }
  return cache
}

interface BatchAccountEntry {
  owner: PublicKey
  data: Buffer
  lamports: number
}

async function batchGetMultipleAccounts(
  connection: Connection,
  pubkeys: PublicKey[],
): Promise<{ accounts: Map<string, BatchAccountEntry>; contextSlot?: number }> {
  const unique: PublicKey[] = []
  const seen = new Set<string>()
  for (const pk of pubkeys) {
    const key = pk.toBase58()
    if (!seen.has(key) && key !== PublicKey.default.toBase58()) {
      seen.add(key)
      unique.push(pk)
    }
  }
  const accounts = new Map<string, BatchAccountEntry>()
  let contextSlot: number | undefined
  const CHUNK_SIZE = 100
  const hasAndContext = typeof connection.getMultipleAccountsInfoAndContext === 'function'
  for (let i = 0; i < unique.length; i += CHUNK_SIZE) {
    const slice = unique.slice(i, i + CHUNK_SIZE)
    let infos: Array<{ owner: PublicKey; data: Buffer | Uint8Array; lamports: number } | null>
    if (hasAndContext) {
      const res = await connection.getMultipleAccountsInfoAndContext(slice, 'confirmed')
      if (typeof res.context?.slot === 'number') {
        contextSlot = contextSlot === undefined ? res.context.slot : Math.max(contextSlot, res.context.slot)
      }
      infos = res.value
    } else {
      infos = await connection.getMultipleAccountsInfo(slice, 'confirmed')
    }
    for (let j = 0; j < slice.length; j += 1) {
      const pk = slice[j]
      const info = infos[j]
      if (pk && info) {
        accounts.set(pk.toBase58(), {
          owner: info.owner,
          data: toBuffer(info.data),
          lamports: info.lamports ?? 0,
        })
      }
    }
  }
  return { accounts, contextSlot }
}

export function decodeStakePoolState(
  address: PublicKey,
  owner: PublicKey,
  raw: Uint8Array,
): DecodedStakePoolState {
  const buf = toBuffer(raw)
  if (buf.length < STAKE_POOL_MIN_SIZE) {
    throw new Error(`Invalid StakePool account ${address.toBase58()} (len=${buf.length})`)
  }
  return {
    address,
    owner,
    manager: readPubkey(buf, 1),
    totalLamports: buf.readBigUInt64LE(258),
    poolTokenSupply: buf.readBigUInt64LE(266),
    lastUpdateEpoch: buf.length >= 282 ? buf.readBigUInt64LE(274) : undefined,
  }
}

export function resolveTransferFeeSchedule(
  feeCfg: ReturnType<typeof getTransferFeeConfig>,
  currentEpoch?: number,
): { activeFeeBps: number; activeMaxFee: bigint; scheduledFeeBps: number; newerEpoch: bigint } {
  if (!feeCfg) {
    return { activeFeeBps: 0, activeMaxFee: 0n, scheduledFeeBps: 0, newerEpoch: 0n }
  }
  const newerEpoch = feeCfg.newerTransferFee.epoch
  const scheduledFeeBps = feeCfg.newerTransferFee.transferFeeBasisPoints
  const useNewer = currentEpoch !== undefined ? BigInt(currentEpoch) >= newerEpoch : false
  const activeFeeBps =
    currentEpoch !== undefined
      ? useNewer
        ? feeCfg.newerTransferFee.transferFeeBasisPoints
        : feeCfg.olderTransferFee.transferFeeBasisPoints
      : Math.max(feeCfg.olderTransferFee.transferFeeBasisPoints, feeCfg.newerTransferFee.transferFeeBasisPoints)
  const activeMaxFee =
    currentEpoch !== undefined
      ? useNewer
        ? feeCfg.newerTransferFee.maximumFee
        : feeCfg.olderTransferFee.maximumFee
      : feeCfg.newerTransferFee.maximumFee >= feeCfg.olderTransferFee.maximumFee
        ? feeCfg.newerTransferFee.maximumFee
        : feeCfg.olderTransferFee.maximumFee
  return { activeFeeBps, activeMaxFee, scheduledFeeBps, newerEpoch }
}

export async function scanMintWithheldSourceAccounts(
  connection: Connection,
  mint: PublicKey,
): Promise<WithheldSourceAccount[]> {
  const rawAccounts = await connection.getProgramAccounts(TOKEN_2022_PROGRAM_ID, {
    commitment: 'confirmed',
    filters: [{ memcmp: { offset: 0, bytes: mint.toBase58() } }],
  })
  const sourceAccounts: WithheldSourceAccount[] = []
  for (const row of rawAccounts) {
    try {
      const unpacked = unpackAccount(row.pubkey, row.account, TOKEN_2022_PROGRAM_ID)
      const feeAmt = getTransferFeeAmount(unpacked)
      if (feeAmt && feeAmt.withheldAmount > 0n) {
        sourceAccounts.push({
          address: row.pubkey,
          owner: unpacked.owner,
          withheldAmount: feeAmt.withheldAmount,
        })
      }
    } catch {
      // Skip non-standard or closed account gracefully
    }
  }
  sourceAccounts.sort((a, b) => {
    if (a.withheldAmount !== b.withheldAmount) return a.withheldAmount > b.withheldAmount ? -1 : 1
    return a.address.toBase58().localeCompare(b.address.toBase58())
  })
  return sourceAccounts
}

export function buildMintWithheldSummaryFromAccount(
  mint: PublicKey,
  mintEntry: { owner: PublicKey; data: Buffer; lamports?: number },
  sourceAccounts: WithheldSourceAccount[],
  currentEpoch?: number,
): MintWithheldSummary | null {
  if (!mintEntry.owner.equals(TOKEN_2022_PROGRAM_ID) || mintEntry.data.length === 0) return null
  const unpackedMint = unpackMint(
    mint,
    {
      data: mintEntry.data,
      executable: false,
      lamports: mintEntry.lamports ?? 0,
      owner: mintEntry.owner,
    },
    TOKEN_2022_PROGRAM_ID,
  )
  const extensions = getExtensionTypes(unpackedMint.tlvData)
  const feeCfg = getTransferFeeConfig(unpackedMint)
  const mintWithheld = feeCfg?.withheldAmount ?? 0n
  const { activeFeeBps, activeMaxFee, scheduledFeeBps, newerEpoch } = resolveTransferFeeSchedule(feeCfg, currentEpoch)
  const transferFeeBps = activeFeeBps

  const permanentDelegate = getPermanentDelegate(unpackedMint)
  const nonTransferable = getNonTransferable(unpackedMint)
  const defaultState = getDefaultAccountState(unpackedMint)
  const transferHook = getTransferHook(unpackedMint)
  const hookProgram =
    transferHook && !transferHook.programId.equals(PublicKey.default) ? transferHook.programId : null

  const safetySnapshot: MintSafetySnapshot = {
    mint,
    mintAuthority: unpackedMint.mintAuthority,
    freezeAuthority: unpackedMint.freezeAuthority,
    hasPermanentDelegate: Boolean(permanentDelegate && !permanentDelegate.delegate.equals(PublicKey.default)),
    hasNonTransferable: Boolean(nonTransferable),
    hasFrozenDefaultState: defaultState?.state === AccountState.Frozen,
    hasScaledUiAmount: extensions.includes(ExtensionType.ScaledUiAmountConfig),
    hasInterestBearing: extensions.includes(ExtensionType.InterestBearingConfig),
    hasPausable: extensions.includes(ExtensionType.PausableConfig),
    activeFeeBps,
    activeMaxFee,
    transferHookProgramId: hookProgram,
  }

  let accWithheldTotal = 0n
  for (const s of sourceAccounts) {
    accWithheldTotal += s.withheldAmount
  }

  return {
    mint,
    decimals: unpackedMint.decimals,
    supply: unpackedMint.supply,
    transferFeeBps,
    activeFeeBps,
    activeMaxFee,
    scheduledFeeBps,
    newerEpoch,
    mintWithheld,
    sourceAccounts,
    totalHarvestable: mintWithheld + accWithheldTotal,
    safetySnapshot,
  }
}

export async function scanMintWithheldAccounts(
  connection: Connection,
  mint: PublicKey,
  currentEpoch?: number,
): Promise<MintWithheldSummary | null> {
  const [mintInfo, sourceAccounts] = await Promise.all([
    connection.getAccountInfo(mint, 'confirmed'),
    scanMintWithheldSourceAccounts(connection, mint),
  ])
  if (!mintInfo || !mintInfo.owner.equals(TOKEN_2022_PROGRAM_ID)) return null
  return buildMintWithheldSummaryFromAccount(
    mint,
    { owner: mintInfo.owner, data: toBuffer(mintInfo.data), lamports: mintInfo.lamports },
    sourceAccounts,
    currentEpoch,
  )
}

function deriveTickArrayPdaLocal(whirlpool: PublicKey, tickIndex: number, tickSpacing: number): PublicKey {
  const ticksInArray = tickSpacing * 88
  const startTick = Math.floor(tickIndex / ticksInArray) * ticksInArray
  return PublicKey.findProgramAddressSync(
    [Buffer.from('tick_array'), whirlpool.toBuffer(), Buffer.from(String(startTick))],
    ORCA_WHIRLPOOL_PROGRAM_ID,
  )[0]
}

export async function discoverProtocolAccounts(
  connection: Connection,
  programId = TORO_PROTOCOL_PROGRAM_ID,
  options?: {
    keeper?: PublicKey
    cache?: DiscoveryCache
    nowMs?: number
    /** Optional secondary RPC used only when the primary returns an empty topology gPA result. */
    fallbackConnection?: Connection
  },
): Promise<DiscoveredProtocolState> {
  const [routerConfigPda] = deriveRouterConfigPda(programId)
  const [routerFeeVaultPda] = deriveRouterFeeVaultPda(programId)
  const cache = options?.cache
  const nowMs = options?.nowMs ?? Date.now()

  // 1. Constant rentExempt0 (cached forever), epochInfo (cached 60s; live slot updated free via context.slot),
  //    and SINGLE merged toroWtvp GPA (cached 60s -> warm cycles use 1 getMultipleAccountsInfo = 1 credit vs 40!)
  const needEpochInfo =
    !cache || !cache.cachedEpochInfo || nowMs - cache.epochInfoFetchedAtMs >= cache.epochInfoTtlMs
  const needRent = !cache || cache.rentExempt0 === undefined
  const needProgramGpa =
    !cache ||
    cache.knownProgramAccountKeys.length === 0 ||
    nowMs - cache.programGpaFetchedAtMs >= cache.programGpaTtlMs

  let liveSlot = cache?.cachedEpochInfo?.absoluteSlot ?? 0

  const fetchProgramRows = async (): Promise<Array<{ pubkey: PublicKey; data: Buffer }>> => {
    let parsed = (await connection.getProgramAccounts(programId, { commitment: 'confirmed' })).map((a) => ({
      pubkey: a.pubkey,
      data: toBuffer(a.account.data),
    }))
    // An indexed RPC can return an empty gPA array while accounts exist on-chain. Fail over to the
    // secondary RPC on empty topology instead of treating it as a real zero-account discovery.
    if (parsed.length === 0 && options?.fallbackConnection) {
      try {
        const fbRows = await options.fallbackConnection.getProgramAccounts(programId, {
          commitment: 'confirmed',
        })
        if (fbRows.length > 0) {
          parsed = fbRows.map((a) => ({ pubkey: a.pubkey, data: toBuffer(a.account.data) }))
        }
      } catch {
        // Keep the primary empty result; preservation / retry logic below handles it.
      }
    }
    if (parsed.length > 0) {
      if (cache) {
        cache.knownProgramAccountKeys = parsed
          .filter(
            (r) =>
              r.pubkey.equals(routerConfigPda) ||
              hasDiscriminator(r.data, ACCOUNT_DISCRIM.ProtocolConfig) ||
              hasDiscriminator(r.data, ACCOUNT_DISCRIM.RouterConfig) ||
              hasDiscriminator(r.data, ACCOUNT_DISCRIM.LaunchedLst) ||
              hasDiscriminator(r.data, ACCOUNT_DISCRIM.WrapVault) ||
              hasDiscriminator(r.data, ACCOUNT_DISCRIM.ManagedPair),
          )
          .map((r) => r.pubkey)
        cache.programGpaFetchedAtMs = nowMs
      }
      return parsed
    }
    // Never wipe a previously known non-empty topology with an empty refresh.
    if (cache && cache.knownProgramAccountKeys.length > 0) {
      const preserved = await batchGetMultipleAccounts(connection, cache.knownProgramAccountKeys)
      const rows: Array<{ pubkey: PublicKey; data: Buffer }> = []
      for (const pk of cache.knownProgramAccountKeys) {
        const entry = preserved.accounts.get(pk.toBase58())
        if (entry && entry.owner.equals(programId) && entry.data.length > 0) {
          rows.push({ pubkey: pk, data: entry.data })
        }
      }
      if (rows.length > 0) {
        cache.programGpaFetchedAtMs = nowMs
        return rows
      }
    }
    // Empty topology: throttle the next heavy gPA attempt to the normal TTL instead of retrying every tick.
    if (cache) cache.programGpaFetchedAtMs = nowMs
    return parsed
  }

  const [epochInfo, rentExempt0, rawProgramRows] = await Promise.all([
    needEpochInfo
      ? connection.getEpochInfo('confirmed').then((ei) => {
          if (cache) {
            cache.cachedEpochInfo = { epoch: ei.epoch, absoluteSlot: ei.absoluteSlot }
            cache.epochInfoFetchedAtMs = nowMs
          }
          return { epoch: ei.epoch, absoluteSlot: ei.absoluteSlot }
        })
      : Promise.resolve(cache!.cachedEpochInfo!),
    needRent
      ? connection
          .getMinimumBalanceForRentExemption(0, 'confirmed')
          .catch(() => 890_880)
          .then((r) => {
            if (cache) cache.rentExempt0 = r
            return r
          })
      : Promise.resolve(cache!.rentExempt0!),
    needProgramGpa
      ? fetchProgramRows()
      : batchGetMultipleAccounts(connection, cache!.knownProgramAccountKeys).then((batch) => {
          if (batch.contextSlot !== undefined) {
            liveSlot = Math.max(liveSlot, batch.contextSlot)
          }
          const rows: Array<{ pubkey: PublicKey; data: Buffer }> = []
          for (const pk of cache!.knownProgramAccountKeys) {
            const entry = batch.accounts.get(pk.toBase58())
            if (entry && entry.owner.equals(programId) && entry.data.length > 0) {
              rows.push({ pubkey: pk, data: entry.data })
            }
          }
          return rows
        }),
  ])

  liveSlot = Math.max(liveSlot, epochInfo.absoluteSlot)

  // Local unix clock avoids 10,800 getBlockTime RPCs/day on cached loop ticks; still optional when uncached
  let unixTimestamp = BigInt(Math.floor(nowMs / 1000))
  if (!cache && typeof connection.getBlockTime === 'function') {
    try {
      const bt = await connection.getBlockTime(epochInfo.absoluteSlot)
      if (typeof bt === 'number' && bt > 0) {
        unixTimestamp = BigInt(bt)
      }
    } catch {
      // Fallback to local wall-clock seconds if RPC blockTime is unavailable for the tip slot.
    }
  }

  let protocolConfig: DecodedProtocolConfig | null = null
  let routerConfig: DecodedRouterConfig | null = null
  const launchedLsts: DecodedLaunchedLst[] = []
  const wrapVaults: DecodedWrapVault[] = []
  const managedPairs: DecodedManagedPair[] = []

  for (const row of rawProgramRows) {
    if (!protocolConfig && hasDiscriminator(row.data, ACCOUNT_DISCRIM.ProtocolConfig)) {
      try {
        protocolConfig = decodeProtocolConfig(row.pubkey, row.data)
      } catch {
        // Skip malformed account gracefully
      }
    } else if (
      !routerConfig &&
      (row.pubkey.equals(routerConfigPda) || hasDiscriminator(row.data, ACCOUNT_DISCRIM.RouterConfig)) &&
      row.data.length >= ROUTER_CONFIG_MIN_SIZE
    ) {
      try {
        routerConfig = decodeRouterConfig(row.pubkey, row.data)
      } catch {
        // Skip malformed account gracefully
      }
    } else if (hasDiscriminator(row.data, ACCOUNT_DISCRIM.LaunchedLst)) {
      try {
        launchedLsts.push(decodeLaunchedLst(row.pubkey, row.data))
      } catch {
        // Skip malformed account gracefully
      }
    } else if (hasDiscriminator(row.data, ACCOUNT_DISCRIM.WrapVault)) {
      try {
        wrapVaults.push(decodeWrapVault(row.pubkey, row.data))
      } catch {
        // Skip malformed account gracefully
      }
    } else if (hasDiscriminator(row.data, ACCOUNT_DISCRIM.ManagedPair)) {
      try {
        managedPairs.push(decodeManagedPair(row.pubkey, row.data))
      } catch {
        // Skip malformed account gracefully
      }
    }
  }

  const routerFeeVaultRentExemptLamports = BigInt(rentExempt0)

  // Enrich Whirlpools, Positions, WhirlpoolsConfigs, TickArrays, T22 mints, fee/treasury token accounts,
  // routerFeeVaultPda, and optional keeper SOL account in ONE batched getMultipleAccountsInfo call!
  const whirlpoolKeys: PublicKey[] = []
  const positionKeys: PublicKey[] = []
  const configKeys: PublicKey[] = []
  const tokenKeys: PublicKey[] = []
  const stakePoolKeys: PublicKey[] = [TOROSOL_STAKE_POOL]
  // Always inspect canonical TOROSOL_MINT alongside unwrapped mints (0 extra RPC calls, batched)
  // so live Epoch 1104 activeFeeBps + activeMaxFee are available for handle_graph T22 dust checks!
  const unwrappedMintKeys: PublicKey[] = [TOROSOL_MINT]
  const tickArrayKeys: PublicKey[] = []
  const t22MintsToScan = new Map<string, PublicKey>()

  for (const lst of launchedLsts) {
    const lstFeeAta = getAssociatedTokenAddressSync(lst.mint, lst.address, true, TOKEN_2022_PROGRAM_ID)
    tokenKeys.push(lstFeeAta)
    // v2.2: also fetch StakePool manager_fee_account so PDA-owned SolDeposit fees trigger auto-burn!
    if (!lst.managerFeeAccount.equals(lstFeeAta)) {
      tokenKeys.push(lst.managerFeeAccount)
    }
    stakePoolKeys.push(lst.stakePool)
    t22MintsToScan.set(lst.mint.toBase58(), lst.mint)
  }
  for (const vault of wrapVaults) {
    tokenKeys.push(vault.escrow, vault.feeVault, vault.protocolFeeTreasury)
    unwrappedMintKeys.push(vault.unwrappedMint)
    t22MintsToScan.set(vault.wrappedMint.toBase58(), vault.wrappedMint)
  }
  const pairByAddr = new Map<string, DecodedManagedPair>()
  for (const pair of managedPairs) {
    pairByAddr.set(pair.address.toBase58(), pair)
    whirlpoolKeys.push(pair.whirlpool)
    positionKeys.push(pair.position)
    configKeys.push(pair.whirlpoolsConfig)
    tokenKeys.push(pair.pairAssetAta, pair.pairTorosolAta)
    if (pair.pairKind === 0) {
      stakePoolKeys.push(pair.backingAccount)
    }
    if (pair.tickSpacing > 0) {
      tickArrayKeys.push(
        deriveTickArrayPdaLocal(pair.whirlpool, pair.tickLower, pair.tickSpacing),
        deriveTickArrayPdaLocal(pair.whirlpool, pair.tickUpper, pair.tickSpacing),
      )
    }
  }

  // Optional keeper toroSOL ATA for disc 15 Dutch auction budgeting + native SOL balance folded into batch
  const keeperAtaKeys: PublicKey[] = []
  const extraLamportKeys: PublicKey[] = [routerFeeVaultPda]
  if (options?.keeper) {
    const keeperToroAta = getAssociatedTokenAddressSync(TOROSOL_MINT, options.keeper, false, TOKEN_2022_PROGRAM_ID)
    keeperAtaKeys.push(keeperToroAta)
    tokenKeys.push(keeperToroAta)
    extraLamportKeys.push(options.keeper)
  }

  // Dynamically scan each ManagedPair PDA's Token-2022 & SPL NFT accounts to discover ALL external
  // Width-expansion Orca Position NFTs (cached 300s when DiscoveryCache is provided -> -97% calls!)
  const scanPairGraphPositionCandidates = async (): Promise<
    Array<{ pair: DecodedManagedPair; positionTokenAccount: PublicKey; positionPda: PublicKey }>
  > => {
    if (managedPairs.length === 0) return []
    const hasNewPair =
      cache !== undefined && managedPairs.some((p) => !cache.scannedGraphPairKeys.has(p.address.toBase58()))
    const needEdgeScan =
      !cache ||
      cache.graphEdgeFetchedAtMs === 0 ||
      nowMs - cache.graphEdgeFetchedAtMs >= cache.graphEdgeTtlMs ||
      hasNewPair
    if (!needEdgeScan && cache) {
      const hydrated: Array<{ pair: DecodedManagedPair; positionTokenAccount: PublicKey; positionPda: PublicKey }> = []
      for (const c of cache.graphEdgeCandidates) {
        const pair = pairByAddr.get(c.pairAddress.toBase58())
        if (pair) hydrated.push({ pair, positionTokenAccount: c.positionTokenAccount, positionPda: c.positionPda })
      }
      return hydrated
    }
    const discovered: Array<{ pair: DecodedManagedPair; positionTokenAccount: PublicKey; positionPda: PublicKey }> = []
    await Promise.all(
      managedPairs.map(async (pair) => {
        const [t22Accs, splAccs] = await Promise.all([
          connection
            .getTokenAccountsByOwner(pair.address, { programId: TOKEN_2022_PROGRAM_ID }, 'confirmed')
            .catch(() => ({ value: [] })),
          connection
            .getTokenAccountsByOwner(pair.address, { programId: TOKEN_PROGRAM_ID }, 'confirmed')
            .catch(() => ({ value: [] })),
        ])
        for (const row of [...t22Accs.value, ...splAccs.value]) {
          if (row.pubkey.equals(pair.positionTokenAccount)) continue
          const data = toBuffer(row.account.data)
          if (data.length < TOKEN_ACCOUNT_MIN_SIZE) continue
          const amt = data.readBigUInt64LE(64)
          if (amt !== 1n) continue
          const posMint = readPubkey(data, 0)
          const [positionPda] = PublicKey.findProgramAddressSync(
            [Buffer.from('position'), posMint.toBuffer()],
            ORCA_WHIRLPOOL_PROGRAM_ID,
          )
          discovered.push({ pair, positionTokenAccount: row.pubkey, positionPda })
        }
      }),
    )
    if (cache) {
      cache.graphEdgeCandidates = discovered.map((d) => ({
        pairAddress: d.pair.address,
        positionTokenAccount: d.positionTokenAccount,
        positionPda: d.positionPda,
      }))
      cache.scannedGraphPairKeys = new Set(managedPairs.map((p) => p.address.toBase58()))
      cache.graphEdgeFetchedAtMs = nowMs
    }
    return discovered
  }

  // Throttle T22 withheld-holder GPAs to 60s when cached; mint supply/withheld/feeConfig ALWAYS refresh
  // in the batched getMultipleAccountsInfo call (0 individual getAccountInfo(mint) calls!).
  const t22MintList = Array.from(t22MintsToScan.values())
  const withheldGpaExpired =
    !cache || cache.withheldGpaFetchedAtMs === 0 || nowMs - cache.withheldGpaFetchedAtMs >= cache.withheldGpaTtlMs
  const mintsNeedingWithheldGpa = t22MintList.filter(
    (m) => withheldGpaExpired || !cache!.withheldSourcesByMint.has(m.toBase58()),
  )

  const [enrichBatch, refreshedSources, rawGraphEdgeCandidates] = await Promise.all([
    batchGetMultipleAccounts(connection, [
      ...whirlpoolKeys,
      ...positionKeys,
      ...configKeys,
      ...tokenKeys,
      ...stakePoolKeys,
      ...unwrappedMintKeys,
      ...t22MintList,
      ...tickArrayKeys,
      ...extraLamportKeys,
    ]),
    Promise.all(
      mintsNeedingWithheldGpa.map(async (mint) => {
        try {
          const sources = await scanMintWithheldSourceAccounts(connection, mint)
          return { key: mint.toBase58(), sources }
        } catch {
          return { key: mint.toBase58(), sources: null }
        }
      }),
    ),
    scanPairGraphPositionCandidates(),
  ])

  const fetched = enrichBatch.accounts
  if (enrichBatch.contextSlot !== undefined) {
    liveSlot = Math.max(liveSlot, enrichBatch.contextSlot)
  }

  const freshSourceMap = new Map<string, WithheldSourceAccount[]>()
  for (const row of refreshedSources) {
    if (row.sources !== null) {
      freshSourceMap.set(row.key, row.sources)
      if (cache) cache.withheldSourcesByMint.set(row.key, row.sources)
    }
  }
  if (cache && withheldGpaExpired && mintsNeedingWithheldGpa.length > 0) {
    cache.withheldGpaFetchedAtMs = nowMs
  }

  const routerFeeVaultLamports = BigInt(fetched.get(routerFeeVaultPda.toBase58())?.lamports ?? 0)
  // If the keeper account is absent from the batch response, leave the balance undefined so the
  // runner falls back to a direct getBalance instead of treating an RPC omission as 0 SOL.
  const keeperEntry = options?.keeper ? fetched.get(options.keeper.toBase58()) : undefined
  const keeperBalanceLamports =
    options?.keeper && keeperEntry ? BigInt(keeperEntry.lamports ?? 0) : undefined

  const scannedWithheld: Array<MintWithheldSummary | null> = t22MintList.map((mint) => {
    const key = mint.toBase58()
    const mintEntry = fetched.get(key)
    if (!mintEntry) return null
    const sources = freshSourceMap.get(key) ?? cache?.withheldSourcesByMint.get(key) ?? []
    try {
      return buildMintWithheldSummaryFromAccount(mint, mintEntry, sources, epochInfo.epoch)
    } catch {
      return null
    }
  })

  const whirlpools = new Map<string, DecodedOrcaWhirlpool>()
  for (const pk of whirlpoolKeys) {
    const entry = fetched.get(pk.toBase58())
    if (entry && entry.owner.equals(ORCA_WHIRLPOOL_PROGRAM_ID) && entry.data.length >= ORCA_WHIRLPOOL_MIN_SIZE) {
      whirlpools.set(pk.toBase58(), decodeOrcaWhirlpool(pk, entry.data))
    }
  }

  const positions = new Map<string, DecodedOrcaPosition>()
  for (const pk of positionKeys) {
    const entry = fetched.get(pk.toBase58())
    if (entry && entry.owner.equals(ORCA_WHIRLPOOL_PROGRAM_ID) && entry.data.length >= ORCA_POSITION_MIN_SIZE) {
      const pos = decodeOrcaPosition(pk, entry.data)
      const wp = whirlpools.get(pos.whirlpool.toBase58())
      if (wp && wp.tickSpacing > 0) {
        const taLo = fetched.get(deriveTickArrayPdaLocal(wp.address, pos.tickLowerIndex, wp.tickSpacing).toBase58())?.data
        const taHi = fetched.get(deriveTickArrayPdaLocal(wp.address, pos.tickUpperIndex, wp.tickSpacing).toBase58())?.data
        const est = estimateOrcaPositionFees(wp, pos, taLo, taHi)
        pos.estimatedFeeA = est.feeA
        pos.estimatedFeeB = est.feeB
      }
      positions.set(pk.toBase58(), pos)
    }
  }

  const whirlpoolsConfigs = new Map<string, DecodedOrcaWhirlpoolsConfig>()
  for (const pk of configKeys) {
    const entry = fetched.get(pk.toBase58())
    if (
      entry &&
      entry.owner.equals(ORCA_WHIRLPOOL_PROGRAM_ID) &&
      entry.data.length >= ORCA_WHIRLPOOLS_CONFIG_MIN_SIZE
    ) {
      whirlpoolsConfigs.set(pk.toBase58(), decodeOrcaWhirlpoolsConfig(pk, entry.data))
    }
  }

  // Enrich dynamically discovered external Graph Edge positions (2 batched RPC calls max)
  const graphEdgePositionsByPair = new Map<string, DiscoveredGraphEdgePosition[]>()
  if (rawGraphEdgeCandidates.length > 0) {
    const edgePosBatch = await batchGetMultipleAccounts(
      connection,
      rawGraphEdgeCandidates.map((c) => c.positionPda),
    )
    const edgePosInfos = edgePosBatch.accounts
    const validEdgePositions: Array<{
      pair: DecodedManagedPair
      positionTokenAccount: PublicKey
      position: DecodedOrcaPosition
    }> = []
    const edgeWpKeys: PublicKey[] = []
    for (const c of rawGraphEdgeCandidates) {
      const info = edgePosInfos.get(c.positionPda.toBase58())
      if (!info || !info.owner.equals(ORCA_WHIRLPOOL_PROGRAM_ID) || info.data.length < ORCA_POSITION_MIN_SIZE) continue
      try {
        const pos = decodeOrcaPosition(c.positionPda, info.data)
        if (pos.whirlpool.equals(c.pair.whirlpool)) continue
        validEdgePositions.push({ pair: c.pair, positionTokenAccount: c.positionTokenAccount, position: pos })
        edgeWpKeys.push(pos.whirlpool)
      } catch {}
    }

    if (validEdgePositions.length > 0) {
      const edgeWpBatch = await batchGetMultipleAccounts(connection, edgeWpKeys)
      const edgeWpInfos = edgeWpBatch.accounts
      const extraMetaKeys: PublicKey[] = []
      const decodedEdgeWps = new Map<string, DecodedOrcaWhirlpool>()
      for (const item of validEdgePositions) {
        const wpInfo = edgeWpInfos.get(item.position.whirlpool.toBase58())
        if (!wpInfo || !wpInfo.owner.equals(ORCA_WHIRLPOOL_PROGRAM_ID) || wpInfo.data.length < ORCA_WHIRLPOOL_MIN_SIZE) {
          continue
        }
        const wp = decodeOrcaWhirlpool(item.position.whirlpool, wpInfo.data)
        decodedEdgeWps.set(wp.address.toBase58(), wp)
        whirlpools.set(wp.address.toBase58(), wp)
        extraMetaKeys.push(wp.whirlpoolsConfig, wp.tokenMintA, wp.tokenMintB)
        if (wp.tickSpacing > 0) {
          extraMetaKeys.push(
            deriveTickArrayPdaLocal(wp.address, item.position.tickLowerIndex, wp.tickSpacing),
            deriveTickArrayPdaLocal(wp.address, item.position.tickUpperIndex, wp.tickSpacing),
          )
        }
      }
      const extraMetaBatch = await batchGetMultipleAccounts(connection, extraMetaKeys)
      const extraMetaInfos = extraMetaBatch.accounts
      for (const item of validEdgePositions) {
        const wp = decodedEdgeWps.get(item.position.whirlpool.toBase58())
        if (!wp) continue
        const cfgEntry = extraMetaInfos.get(wp.whirlpoolsConfig.toBase58())
        let wpCfg = whirlpoolsConfigs.get(wp.whirlpoolsConfig.toBase58())
        if (
          !wpCfg &&
          cfgEntry &&
          cfgEntry.owner.equals(ORCA_WHIRLPOOL_PROGRAM_ID) &&
          cfgEntry.data.length >= ORCA_WHIRLPOOLS_CONFIG_MIN_SIZE
        ) {
          try {
            wpCfg = decodeOrcaWhirlpoolsConfig(wp.whirlpoolsConfig, cfgEntry.data)
            whirlpoolsConfigs.set(wp.whirlpoolsConfig.toBase58(), wpCfg)
          } catch {}
        }
        const tokProgA = extraMetaInfos.get(wp.tokenMintA.toBase58())?.owner ?? TOKEN_2022_PROGRAM_ID
        const tokProgB = extraMetaInfos.get(wp.tokenMintB.toBase58())?.owner ?? TOKEN_2022_PROGRAM_ID
        if (wp.tickSpacing > 0) {
          const taLo = extraMetaInfos.get(
            deriveTickArrayPdaLocal(wp.address, item.position.tickLowerIndex, wp.tickSpacing).toBase58(),
          )?.data
          const taHi = extraMetaInfos.get(
            deriveTickArrayPdaLocal(wp.address, item.position.tickUpperIndex, wp.tickSpacing).toBase58(),
          )?.data
          const est = estimateOrcaPositionFees(wp, item.position, taLo, taHi)
          item.position.estimatedFeeA = est.feeA
          item.position.estimatedFeeB = est.feeB
        }
        positions.set(item.position.address.toBase58(), item.position)
        const pdaAtaA = getAssociatedTokenAddressSync(wp.tokenMintA, item.pair.address, true, tokProgA)
        const pdaAtaB = getAssociatedTokenAddressSync(wp.tokenMintB, item.pair.address, true, tokProgB)
        const pairKey = item.pair.address.toBase58()
        const list = graphEdgePositionsByPair.get(pairKey) ?? []
        list.push({
          pairAddress: item.pair.address,
          whirlpool: wp,
          whirlpoolsConfig: wpCfg,
          position: item.position,
          positionTokenAccount: item.positionTokenAccount,
          pdaAtaA,
          pdaAtaB,
          tokenProgramA: tokProgA,
          tokenProgramB: tokProgB,
        })
        graphEdgePositionsByPair.set(pairKey, list)
      }
    }
  }

  const tokenBalances = new Map<string, DecodedTokenBalance>()
  for (const pk of tokenKeys) {
    const entry = fetched.get(pk.toBase58())
    if (entry && entry.data.length >= TOKEN_ACCOUNT_MIN_SIZE) {
      tokenBalances.set(pk.toBase58(), decodeTokenAccountBalance(pk, entry.data))
    }
  }

  const keeperTokenBalances = new Map<string, bigint>()
  for (const pk of keeperAtaKeys) {
    const bal = tokenBalances.get(pk.toBase58())
    if (bal) keeperTokenBalances.set(bal.mint.toBase58(), bal.amount)
  }

  const stakePoolOwners = new Map<string, PublicKey>()
  const stakePoolStates = new Map<string, DecodedStakePoolState>()
  for (const pk of stakePoolKeys) {
    const entry = fetched.get(pk.toBase58())
    if (entry) {
      stakePoolOwners.set(pk.toBase58(), entry.owner)
      if (entry.data.length >= STAKE_POOL_MIN_SIZE) {
        stakePoolStates.set(pk.toBase58(), decodeStakePoolState(pk, entry.owner, entry.data))
      }
    }
  }

  const withheldByMint = new Map<string, MintWithheldSummary>()
  const mintSafety = new Map<string, MintSafetySnapshot>()
  for (const summary of scannedWithheld) {
    if (summary) {
      withheldByMint.set(summary.mint.toBase58(), summary)
      if (summary.safetySnapshot) {
        mintSafety.set(summary.mint.toBase58(), summary.safetySnapshot)
      }
    }
  }
  for (const pk of unwrappedMintKeys) {
    const key = pk.toBase58()
    if (mintSafety.has(key)) continue
    const entry = fetched.get(key)
    if (!entry || !entry.owner.equals(TOKEN_2022_PROGRAM_ID)) continue
    try {
      const unpacked = unpackMint(
        pk,
        {
          data: entry.data,
          executable: false,
          lamports: 0,
          owner: entry.owner,
        },
        TOKEN_2022_PROGRAM_ID,
      )
      const extensions = getExtensionTypes(unpacked.tlvData)
      const feeCfg = getTransferFeeConfig(unpacked)
      const { activeFeeBps, activeMaxFee } = resolveTransferFeeSchedule(feeCfg, epochInfo.epoch)
      const permanentDelegate = getPermanentDelegate(unpacked)
      const nonTransferable = getNonTransferable(unpacked)
      const defaultState = getDefaultAccountState(unpacked)
      const transferHook = getTransferHook(unpacked)
      const hookProgram =
        transferHook && !transferHook.programId.equals(PublicKey.default) ? transferHook.programId : null
      mintSafety.set(key, {
        mint: pk,
        mintAuthority: unpacked.mintAuthority,
        freezeAuthority: unpacked.freezeAuthority,
        hasPermanentDelegate: Boolean(permanentDelegate && !permanentDelegate.delegate.equals(PublicKey.default)),
        hasNonTransferable: Boolean(nonTransferable),
        hasFrozenDefaultState: defaultState?.state === AccountState.Frozen,
        hasScaledUiAmount: extensions.includes(ExtensionType.ScaledUiAmountConfig),
        hasInterestBearing: extensions.includes(ExtensionType.InterestBearingConfig),
        hasPausable: extensions.includes(ExtensionType.PausableConfig),
        activeFeeBps,
        activeMaxFee,
        transferHookProgramId: hookProgram,
      })
    } catch {
      // Skip non-mint or malformed account gracefully
    }
  }

  return {
    programId,
    slot: liveSlot,
    epoch: epochInfo.epoch,
    unixTimestamp,
    protocolConfig,
    routerConfig,
    routerFeeVaultLamports,
    routerFeeVaultRentExemptLamports,
    launchedLsts,
    wrapVaults,
    managedPairs,
    whirlpools,
    whirlpoolsConfigs,
    tokenBalances,
    positions,
    graphEdgePositionsByPair,
    withheldByMint,
    stakePoolOwners,
    stakePoolStates,
    mintSafety,
    keeperTokenBalances,
    keeperBalanceLamports,
  }
}
