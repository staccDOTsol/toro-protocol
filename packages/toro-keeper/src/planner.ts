import {
  AccountMeta,
  Keypair,
  PublicKey,
  SYSVAR_CLOCK_PUBKEY,
  SYSVAR_STAKE_HISTORY_PUBKEY,
  SystemProgram,
  TransactionInstruction,
} from '@solana/web3.js'
import { getAssociatedTokenAddressSync } from '@solana/spl-token'
import {
  ASSOCIATED_TOKEN_PROGRAM_ID,
  DEFAULT_MAX_ORACLE_AGE_SECS,
  DEFAULT_SOL_USD,
  EDGE_TIER_EMPIRE_263K,
  EDGE_TIER_MEMBER,
  EDGE_TIER_PYTH_VERIFIED,
  EMPIRE_CONFIG_AUTHORITY_12NQ,
  EMPIRE_DEFAULT_ORCA_CONFIG,
  GRAPH_MODE_DEPTH,
  GRAPH_MODE_WIDTH_EXPAND,
  GraphEdgeTier,
  GraphLegMode,
  IX_DISCRIM,
  MAX_CRANK_TIP_BPS,
  MAX_WITHHELD_ACCOUNTS_PER_TX,
  MEMBER_PRIORITY_BOUNTY_BONUS_BPS,
  MEMO_PROGRAM_ID,
  MIN_SINK_BURN_LAMPORTS,
  ORCA_MAINNET_WHIRLPOOLS_CONFIG,
  ORCA_NFT_UPDATE_AUTH,
  ORCA_SOL_TOROSOL_POOL,
  ORCA_WHIRLPOOL_PROGRAM_ID,
  PAIR_FLAG_FLOOR_HARD_BOUND,
  PAIR_FLAG_HAS_FEE_AUTHORITY,
  POOL_FEE_FLAG_PDA_MANAGER,
  STAKE_PROGRAM_ID,
  TOKEN_2022_PROGRAM_ID,
  TOKEN_PROGRAM_ID,
  TOROSOL_MANAGER_FEE_ATA,
  TOROSOL_MINT,
  TOROSOL_RESERVE_STAKE,
  TOROSOL_STAKE_POOL,
  TOROSOL_STAKE_POOL_PROGRAM,
  TORO_PROTOCOL_PROGRAM_ID,
  WSOL_MINT,
  deriveEventAuthorityPda,
  derivePairSolBridgePda,
  deriveProtocolConfigPda,
  deriveRouterConfigPda,
  deriveRouterFeeVaultPda,
  deriveStakePoolWithdrawAuthority,
  deriveTorosolSinkPda,
  deriveWrapSolBridgePda,
  deriveWrapWsolUnwrapPda,
} from './constants.js'
import { checkUnderlyingSafety } from './safety.js'
import {
  DecodedLaunchedLst,
  DecodedManagedPair,
  DecodedOrcaWhirlpool,
  DecodedOrcaWhirlpoolsConfig,
  DecodedWrapVault,
  DiscoveredGraphEdgePosition,
  DiscoveredProtocolState,
  ParsedPythPriceUpdateV2,
  buildMemberMintMap,
  computePairTwapReferencePriceX64,
  computeSqrtPriceDeltaBps,
  verifyPythPriceFreshAndTight,
} from './discovery.js'

// =============================================================================
// Orca Whirlpool Helper PDAs & Math
// =============================================================================

export const TICK_ARRAY_SIZE = 88

export function tickArrayStartIndex(tickIndex: number, tickSpacing: number): number {
  const ticksInArray = tickSpacing * TICK_ARRAY_SIZE
  const realIndex = Math.floor(tickIndex / ticksInArray)
  return realIndex * ticksInArray
}

export function deriveWhirlpoolTickArrayPda(
  whirlpool: PublicKey,
  startTickIndex: number,
  orcaProgram = ORCA_WHIRLPOOL_PROGRAM_ID,
): PublicKey {
  const [pda] = PublicKey.findProgramAddressSync(
    [Buffer.from('tick_array'), whirlpool.toBuffer(), Buffer.from(String(startTickIndex))],
    orcaProgram,
  )
  return pda
}

export function deriveWhirlpoolOraclePda(
  whirlpool: PublicKey,
  orcaProgram = ORCA_WHIRLPOOL_PROGRAM_ID,
): PublicKey {
  const [pda] = PublicKey.findProgramAddressSync([Buffer.from('oracle'), whirlpool.toBuffer()], orcaProgram)
  return pda
}

export function deriveWhirlpoolPositionPda(
  positionMint: PublicKey,
  orcaProgram = ORCA_WHIRLPOOL_PROGRAM_ID,
): PublicKey {
  const [pda] = PublicKey.findProgramAddressSync([Buffer.from('position'), positionMint.toBuffer()], orcaProgram)
  return pda
}

// =============================================================================
// Anchor v2 Single-Byte Wire Encoders + #[event_cpi] Tail
// =============================================================================

function withEventCpi(keys: AccountMeta[], programId: PublicKey): AccountMeta[] {
  const [eventAuthority] = deriveEventAuthorityPda(programId)
  return [
    ...keys,
    { pubkey: eventAuthority, isSigner: false, isWritable: false },
    { pubkey: programId, isSigner: false, isWritable: false },
  ]
}

function encodeDiscOnly(disc: number): Buffer {
  return Buffer.from([disc])
}

function encodeDiscU64(disc: number, v0: bigint): Buffer {
  const buf = Buffer.alloc(9)
  buf.writeUInt8(disc, 0)
  buf.writeBigUInt64LE(v0, 1)
  return buf
}

function encodeDiscU64U64(disc: number, v0: bigint, v1: bigint): Buffer {
  const buf = Buffer.alloc(17)
  buf.writeUInt8(disc, 0)
  buf.writeBigUInt64LE(v0, 1)
  buf.writeBigUInt64LE(v1, 9)
  return buf
}

function writeU128LE(buf: Buffer, value: bigint, offset: number): void {
  const mask64 = (1n << 64n) - 1n
  buf.writeBigUInt64LE(value & mask64, offset)
  buf.writeBigUInt64LE((value >> 64n) & mask64, offset + 8)
}

// =============================================================================
// 1. Launchpad Permissionless Crank Instruction Builders (Discs 2, 5, 50, 51)
// =============================================================================

export interface BuildCrankHarvestAndBurnParams {
  cranker: PublicKey
  launchedLst: DecodedLaunchedLst
  crankerLstAta: PublicKey
  creatorLstAta?: PublicKey
  minTorosolBurned?: bigint
  /** Token-2022 accounts (holder ATAs & Orca Whirlpool vaults) holding withheld transfer fees */
  withheldSourceAccounts?: PublicKey[]
  /** Optional v2.1 trailing ManagedPair PDA to atomically credit pending_add_liq_asset with the 40% LP share */
  managedPair?: PublicKey
  programId?: PublicKey
}

export function buildCrankHarvestAndBurnIx(params: BuildCrankHarvestAndBurnParams): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const [sinkPda] = deriveTorosolSinkPda(programId)
  const [torosolWithdrawAuth] = deriveStakePoolWithdrawAuthority(TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM)

  const lstFeeAta = getAssociatedTokenAddressSync(
    params.launchedLst.mint,
    params.launchedLst.address,
    true,
    TOKEN_2022_PROGRAM_ID,
  )
  const managedPairLstAta = getAssociatedTokenAddressSync(
    params.launchedLst.mint,
    params.launchedLst.managedPairPda,
    true,
    TOKEN_2022_PROGRAM_ID,
  )
  const sinkTorosolAta = getAssociatedTokenAddressSync(TOROSOL_MINT, sinkPda, true, TOKEN_2022_PROGRAM_ID)
  const creatorLstAta =
    params.creatorLstAta ??
    (params.launchedLst.creator.equals(PublicKey.default)
      ? params.crankerLstAta
      : getAssociatedTokenAddressSync(
          params.launchedLst.mint,
          params.launchedLst.creator,
          true,
          TOKEN_2022_PROGRAM_ID,
        ))

  const keys: AccountMeta[] = [
    { pubkey: params.cranker, isSigner: true, isWritable: false },
    { pubkey: configPda, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.address, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.mint, isSigner: false, isWritable: true },
    { pubkey: lstFeeAta, isSigner: false, isWritable: true },
    { pubkey: managedPairLstAta, isSigner: false, isWritable: true },
    { pubkey: params.crankerLstAta, isSigner: false, isWritable: true },
    { pubkey: creatorLstAta, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.stakePoolProgram, isSigner: false, isWritable: false },
    { pubkey: params.launchedLst.stakePool, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.withdrawAuthority, isSigner: false, isWritable: false },
    { pubkey: params.launchedLst.reserveStake, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.validatorList, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.managerFeeAccount, isSigner: false, isWritable: true },
    { pubkey: sinkPda, isSigner: false, isWritable: true },
    { pubkey: sinkTorosolAta, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_STAKE_POOL_PROGRAM, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: true },
    { pubkey: torosolWithdrawAuth, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_RESERVE_STAKE, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MANAGER_FEE_ATA, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
    { pubkey: SYSVAR_CLOCK_PUBKEY, isSigner: false, isWritable: false },
    { pubkey: SYSVAR_STAKE_HISTORY_PUBKEY, isSigner: false, isWritable: false },
    { pubkey: STAKE_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
  ]

  const allKeys = withEventCpi(keys, programId)
  const maxSources = params.managedPair ? Math.max(0, MAX_WITHHELD_ACCOUNTS_PER_TX - 1) : MAX_WITHHELD_ACCOUNTS_PER_TX
  for (const src of (params.withheldSourceAccounts ?? []).slice(0, maxSources)) {
    allKeys.push({ pubkey: src, isSigner: false, isWritable: true })
  }
  if (params.managedPair) {
    allKeys.push({ pubkey: params.managedPair, isSigner: false, isWritable: true })
  }

  return new TransactionInstruction({
    programId,
    keys: allKeys,
    data: encodeDiscU64(IX_DISCRIM.crank_harvest_and_burn, params.minTorosolBurned ?? 0n),
  })
}

/** v2.3 `launchpad.rs::MIN_ORACLE_WHIRLPOOL_LIQUIDITY`: min active liquidity for a disc 5 spot-oracle Whirlpool. */
export const MIN_ORACLE_WHIRLPOOL_LIQUIDITY = 1_000_000n
/** v2.3 `liq_manager.rs::MIN_GRAPH_WIDTH_LIQUIDITY`: min active liquidity for a disc 30 Width target. */
export const MIN_GRAPH_WIDTH_LIQUIDITY = 1_000_000n

/**
 * disc 5 `crank_lst_fee_lever` trailing accounts (v2.2 AND v2.3 compatible):
 * - `[]` or `[stakePoolProgram, stakePool(mut)]` when no spot Whirlpool is supplied.
 * - `[whirlpool, managedPair]` or `[whirlpool, stakePoolProgram, stakePool(mut), managedPair]` when the
 *   pinned `ManagedPair.whirlpool` is supplied. v2.3 requires the ManagedPair PDA next to any Whirlpool
 *   (`InvalidPool` otherwise); live v2.2 ignores the extra trailing ManagedPair account. ManagedPair goes
 *   LAST because v2.2 reads `rem[1..3]` as `[stakePoolProgram, stakePool]`.
 */
export function buildCrankLstFeeLeverIx(params: {
  cranker: PublicKey
  launchedLst: DecodedLaunchedLst
  optionalSpotWhirlpool?: PublicKey
  /** v2.3: ManagedPair PDA pinning `optionalSpotWhirlpool` (must equal `launchedLst.managedPairPda`) */
  managedPair?: PublicKey
  /** v2.2: append [stakePoolProgram, stakePool(mut)] so PDA-managed pools adjust SolDeposit/SolWithdrawal live */
  enableStakePoolSetFee?: boolean
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const keys: AccountMeta[] = [
    { pubkey: params.cranker, isSigner: true, isWritable: false },
    { pubkey: params.launchedLst.address, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.mint, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.stakePool, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: false },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  const withCpi = withEventCpi(keys, programId)
  if (params.optionalSpotWhirlpool) {
    withCpi.push({ pubkey: params.optionalSpotWhirlpool, isSigner: false, isWritable: false })
  }
  if (params.enableStakePoolSetFee) {
    withCpi.push(
      { pubkey: params.launchedLst.stakePoolProgram, isSigner: false, isWritable: false },
      { pubkey: params.launchedLst.stakePool, isSigner: false, isWritable: true },
    )
  }
  if (params.optionalSpotWhirlpool && params.managedPair) {
    withCpi.push({ pubkey: params.managedPair, isSigner: false, isWritable: false })
  }
  return new TransactionInstruction({
    programId,
    keys: withCpi,
    data: encodeDiscOnly(IX_DISCRIM.crank_lst_fee_lever),
  })
}

export function buildCrankEpochStakePoolIx(params: {
  cranker: PublicKey
  launchedLst: DecodedLaunchedLst
  crankerLstAta: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const lstFeeAta = getAssociatedTokenAddressSync(
    params.launchedLst.mint,
    params.launchedLst.address,
    true,
    TOKEN_2022_PROGRAM_ID,
  )
  // Note: CrankEpochStakePool does NOT have #[event_cpi] in launchpad.rs!
  const keys: AccountMeta[] = [
    { pubkey: params.cranker, isSigner: true, isWritable: false },
    { pubkey: configPda, isSigner: false, isWritable: false },
    { pubkey: params.launchedLst.address, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.stakePoolProgram, isSigner: false, isWritable: false },
    { pubkey: params.launchedLst.stakePool, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.withdrawAuthority, isSigner: false, isWritable: false },
    { pubkey: params.launchedLst.validatorList, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.reserveStake, isSigner: false, isWritable: false },
    { pubkey: params.launchedLst.managerFeeAccount, isSigner: false, isWritable: true },
    { pubkey: params.launchedLst.mint, isSigner: false, isWritable: true },
    { pubkey: lstFeeAta, isSigner: false, isWritable: true },
    { pubkey: params.crankerLstAta, isSigner: false, isWritable: true },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  return new TransactionInstruction({
    programId,
    keys,
    data: encodeDiscOnly(IX_DISCRIM.crank_epoch_stake_pool),
  })
}

export function buildCrankProtocolFeeLeverIx(params: {
  cranker: PublicKey
  optionalSpotWhirlpool?: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const keys = withEventCpi(
    [
      { pubkey: params.cranker, isSigner: true, isWritable: false },
      { pubkey: configPda, isSigner: false, isWritable: true },
      { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: false },
    ],
    programId,
  )
  if (params.optionalSpotWhirlpool) {
    keys.push({ pubkey: params.optionalSpotWhirlpool, isSigner: false, isWritable: false })
  }
  return new TransactionInstruction({
    programId,
    keys,
    data: encodeDiscOnly(IX_DISCRIM.crank_protocol_fee_lever),
  })
}

// =============================================================================
// 2. WrapVault Permissionless Crank Instruction Builders (Discs 13, 14, 15, 16)
// =============================================================================

export function buildWrapCrankHarvestAndBurnIx(params: {
  cranker: PublicKey
  wrapVault: DecodedWrapVault
  crankerWrappedAta?: PublicKey
  withheldSourceAccounts?: PublicKey[]
  /** Optional v2.1 trailing (ManagedPair, pairAssetAta) to route 40% Auto-LP & credit pending_add_liq_asset */
  managedPair?: PublicKey
  managedPairWrappedAta?: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const crankerWrappedAta = params.crankerWrappedAta ?? params.wrapVault.feeVault
  const creatorFeeAta = params.wrapVault.creatorFeeAccount.equals(PublicKey.default)
    ? params.wrapVault.feeVault
    : params.wrapVault.creatorFeeAccount

  const baseKeys: AccountMeta[] = [
    { pubkey: params.cranker, isSigner: true, isWritable: false },
    { pubkey: configPda, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.address, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.unwrappedMint, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.wrappedMint, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.escrow, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.feeVault, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.protocolFeeTreasury, isSigner: false, isWritable: true },
    { pubkey: crankerWrappedAta, isSigner: false, isWritable: true },
    { pubkey: creatorFeeAta, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.unwrappedTokenProgram, isSigner: false, isWritable: false },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  const keys = withEventCpi(baseKeys, programId)
  const hasManagedPairTail = Boolean(params.managedPair && params.managedPairWrappedAta)
  const maxSources = hasManagedPairTail ? Math.max(0, MAX_WITHHELD_ACCOUNTS_PER_TX - 2) : MAX_WITHHELD_ACCOUNTS_PER_TX
  for (const src of (params.withheldSourceAccounts ?? []).slice(0, maxSources)) {
    keys.push({ pubkey: src, isSigner: false, isWritable: true })
  }
  if (params.managedPair && params.managedPairWrappedAta) {
    keys.push(
      { pubkey: params.managedPair, isSigner: false, isWritable: true },
      { pubkey: params.managedPairWrappedAta, isSigner: false, isWritable: true },
    )
  }
  return new TransactionInstruction({
    programId,
    keys,
    data: encodeDiscOnly(IX_DISCRIM.wrap_crank_harvest_and_burn),
  })
}

export function buildFlushWsolProtocolFeesIx(params: {
  cranker: PublicKey
  wrapVault: DecodedWrapVault
  minTorosolBurned?: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const [wsolUnwrapBuffer] = deriveWrapWsolUnwrapPda(params.wrapVault.address, programId)
  const [solBridge] = deriveWrapSolBridgePda(params.wrapVault.address, programId)
  const [torosolWithdrawAuth] = deriveStakePoolWithdrawAuthority(TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM)
  const vaultTorosolSinkAta = getAssociatedTokenAddressSync(
    TOROSOL_MINT,
    params.wrapVault.address,
    true,
    TOKEN_2022_PROGRAM_ID,
  )

  const keys: AccountMeta[] = [
    { pubkey: params.cranker, isSigner: true, isWritable: true },
    { pubkey: configPda, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.address, isSigner: false, isWritable: true },
    { pubkey: WSOL_MINT, isSigner: false, isWritable: false },
    { pubkey: params.wrapVault.protocolFeeTreasury, isSigner: false, isWritable: true },
    { pubkey: wsolUnwrapBuffer, isSigner: false, isWritable: true },
    { pubkey: solBridge, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_STAKE_POOL_PROGRAM, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: true },
    { pubkey: torosolWithdrawAuth, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_RESERVE_STAKE, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MANAGER_FEE_ATA, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
    { pubkey: vaultTorosolSinkAta, isSigner: false, isWritable: true },
    { pubkey: TOKEN_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
  ]

  return new TransactionInstruction({
    programId,
    keys: withEventCpi(keys, programId),
    data: encodeDiscU64(IX_DISCRIM.flush_wsol_protocol_fees, params.minTorosolBurned ?? 0n),
  })
}

export function buildBuyProtocolFeesWithToroSolIx(params: {
  buyer: PublicKey
  wrapVault: DecodedWrapVault
  buyerUnwrappedAta: PublicKey
  buyerTorosolAta: PublicKey
  maxTorosolIn: bigint
  minTokensOut: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const keys: AccountMeta[] = [
    { pubkey: params.buyer, isSigner: true, isWritable: false },
    { pubkey: configPda, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.address, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.unwrappedMint, isSigner: false, isWritable: false },
    { pubkey: params.wrapVault.protocolFeeTreasury, isSigner: false, isWritable: true },
    { pubkey: params.buyerUnwrappedAta, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
    { pubkey: params.buyerTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.unwrappedTokenProgram, isSigner: false, isWritable: false },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  return new TransactionInstruction({
    programId,
    keys: withEventCpi(keys, programId),
    data: encodeDiscU64U64(
      IX_DISCRIM.buy_protocol_fees_with_torosol,
      params.maxTorosolIn,
      params.minTokensOut,
    ),
  })
}

export function buildCrankWrapFeeLeversIx(params: {
  cranker: PublicKey
  wrapVault: DecodedWrapVault
  crankerWrappedAta?: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const keys: AccountMeta[] = [
    { pubkey: params.cranker, isSigner: true, isWritable: false },
    { pubkey: params.wrapVault.address, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.wrappedMint, isSigner: false, isWritable: true },
    { pubkey: params.wrapVault.escrow, isSigner: false, isWritable: false },
    { pubkey: params.wrapVault.feeVault, isSigner: false, isWritable: true },
    { pubkey: params.crankerWrappedAta ?? params.wrapVault.feeVault, isSigner: false, isWritable: true },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  return new TransactionInstruction({
    programId,
    keys: withEventCpi(keys, programId),
    data: encodeDiscOnly(IX_DISCRIM.crank_wrap_fee_levers),
  })
}

// =============================================================================
// 3. ManagedPair & 50/50 Graph Expansion Instruction Builders (Discs 21..30)
// =============================================================================

export function buildCrank6040Ix(params: {
  caller: PublicKey
  pair: DecodedManagedPair
  callerTipAssetAta: PublicKey
  callerTipTorosolAta: PublicKey
  tokenProgramA?: PublicKey
  tokenProgramB?: PublicKey
  harvestWithheldMint?: boolean
  collectLpFees?: boolean
  withheldSourceAccounts?: PublicKey[]
  /** Optional v2.1 backing PDA (`LaunchedLst` or `WrapVault`) enabling cross-module T22 harvest in crank_60_40 */
  backingAuthority?: PublicKey
  hookALen?: number
  hookBLen?: number
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const taLower = deriveWhirlpoolTickArrayPda(
    params.pair.whirlpool,
    tickArrayStartIndex(params.pair.tickLower, params.pair.tickSpacing),
  )
  const taUpper = deriveWhirlpoolTickArrayPda(
    params.pair.whirlpool,
    tickArrayStartIndex(params.pair.tickUpper, params.pair.tickSpacing),
  )
  const creatorAssetAta = params.pair.creatorFeeAssetAta.equals(PublicKey.default)
    ? params.pair.pairAssetAta
    : params.pair.creatorFeeAssetAta
  const creatorTorosolAta = params.pair.creatorFeeTorosolAta.equals(PublicKey.default)
    ? params.pair.pairTorosolAta
    : params.pair.creatorFeeTorosolAta

  const baseKeys: AccountMeta[] = [
    { pubkey: params.caller, isSigner: true, isWritable: false },
    { pubkey: configPda, isSigner: false, isWritable: true },
    { pubkey: params.pair.address, isSigner: false, isWritable: true },
    { pubkey: params.pair.assetMint, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
    { pubkey: params.pair.whirlpool, isSigner: false, isWritable: true },
    { pubkey: params.pair.position, isSigner: false, isWritable: true },
    { pubkey: params.pair.positionTokenAccount, isSigner: false, isWritable: false },
    { pubkey: params.pair.pairAssetAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.tokenVaultA, isSigner: false, isWritable: true },
    { pubkey: params.pair.tokenVaultB, isSigner: false, isWritable: true },
    { pubkey: taLower, isSigner: false, isWritable: true },
    { pubkey: taUpper, isSigner: false, isWritable: true },
    { pubkey: params.callerTipAssetAta, isSigner: false, isWritable: true },
    { pubkey: params.callerTipTorosolAta, isSigner: false, isWritable: true },
    { pubkey: creatorAssetAta, isSigner: false, isWritable: true },
    { pubkey: creatorTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.tokenProgramA ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: params.tokenProgramB ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: MEMO_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: ORCA_WHIRLPOOL_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  const keys = withEventCpi(baseKeys, programId)
  const withheldSources = (params.withheldSourceAccounts ?? []).slice(0, MAX_WITHHELD_ACCOUNTS_PER_TX)
  for (const src of withheldSources) {
    keys.push({ pubkey: src, isSigner: false, isWritable: true })
  }
  // v2.1 cross-module T22 harvest authority sits at remaining_accounts[withheld_source_count + hook_a_len + hook_b_len]
  if (params.backingAuthority) {
    keys.push({ pubkey: params.backingAuthority, isSigner: false, isWritable: true })
  }
  const data = Buffer.from([
    IX_DISCRIM.crank_60_40,
    params.harvestWithheldMint === false ? 0 : 1,
    params.collectLpFees === false ? 0 : 1,
    withheldSources.length & 0xff,
    (params.hookALen ?? 0) & 0xff,
    (params.hookBLen ?? 0) & 0xff,
  ])
  return new TransactionInstruction({ programId, keys, data })
}

export function buildRebalanceRangeIx(params: {
  funder: PublicKey
  pair: DecodedManagedPair
  newTickLower: number
  newTickUpper: number
  wrappedEscrow?: PublicKey
  wrappedUnderlyingMint?: PublicKey
  tokenProgramA?: PublicKey
  tokenProgramB?: PublicKey
  hookALen?: number
  hookBLen?: number
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const oldLower = deriveWhirlpoolTickArrayPda(
    params.pair.whirlpool,
    tickArrayStartIndex(params.pair.tickLower, params.pair.tickSpacing),
  )
  const oldUpper = deriveWhirlpoolTickArrayPda(
    params.pair.whirlpool,
    tickArrayStartIndex(params.pair.tickUpper, params.pair.tickSpacing),
  )
  const newLower = deriveWhirlpoolTickArrayPda(
    params.pair.whirlpool,
    tickArrayStartIndex(params.newTickLower, params.pair.tickSpacing),
  )
  const newUpper = deriveWhirlpoolTickArrayPda(
    params.pair.whirlpool,
    tickArrayStartIndex(params.newTickUpper, params.pair.tickSpacing),
  )

  const keys: AccountMeta[] = [
    { pubkey: params.funder, isSigner: true, isWritable: true },
    { pubkey: params.pair.address, isSigner: false, isWritable: true },
    { pubkey: params.pair.backingAccount, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: false },
    { pubkey: params.wrappedEscrow ?? params.pair.backingAccount, isSigner: false, isWritable: false },
    { pubkey: params.wrappedUnderlyingMint ?? params.pair.assetMint, isSigner: false, isWritable: false },
    { pubkey: params.pair.assetMint, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: false },
    { pubkey: params.pair.whirlpool, isSigner: false, isWritable: true },
    { pubkey: params.pair.position, isSigner: false, isWritable: true },
    { pubkey: params.pair.positionTokenAccount, isSigner: false, isWritable: false },
    { pubkey: params.pair.pairAssetAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.tokenVaultA, isSigner: false, isWritable: true },
    { pubkey: params.pair.tokenVaultB, isSigner: false, isWritable: true },
    { pubkey: oldLower, isSigner: false, isWritable: true },
    { pubkey: oldUpper, isSigner: false, isWritable: true },
    { pubkey: newLower, isSigner: false, isWritable: true },
    { pubkey: newUpper, isSigner: false, isWritable: true },
    { pubkey: params.tokenProgramA ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: params.tokenProgramB ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: MEMO_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: ORCA_WHIRLPOOL_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
  ]
  return new TransactionInstruction({
    programId,
    keys: withEventCpi(keys, programId),
    data: Buffer.from([IX_DISCRIM.rebalance_range, (params.hookALen ?? 0) & 0xff, (params.hookBLen ?? 0) & 0xff]),
  })
}

/** Orca `initialize_dynamic_tick_array` with `idempotent = true`: a recentre needs both arrays of the new range. */
export function buildInitializeDynamicTickArrayIx(params: {
  whirlpool: PublicKey
  funder: PublicKey
  startTickIndex: number
}): TransactionInstruction {
  const data = Buffer.alloc(13)
  Buffer.from([41, 33, 165, 200, 120, 231, 142, 50]).copy(data)
  data.writeInt32LE(params.startTickIndex, 8)
  data.writeUInt8(1, 12)
  return new TransactionInstruction({
    programId: ORCA_WHIRLPOOL_PROGRAM_ID,
    keys: [
      { pubkey: params.whirlpool, isSigner: false, isWritable: false },
      { pubkey: params.funder, isSigner: true, isWritable: true },
      { pubkey: deriveWhirlpoolTickArrayPda(params.whirlpool, params.startTickIndex), isSigner: false, isWritable: true },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    ],
    data,
  })
}

export function buildRecenterToFloorIx(params: {
  funder: PublicKey
  newPositionMint: PublicKey
  pair: DecodedManagedPair
  newTickLower: number
  newTickUpper: number
  metadataUpdateAuth: PublicKey
  wrappedEscrow?: PublicKey
  wrappedUnderlyingMint?: PublicKey
  tokenProgramA?: PublicKey
  tokenProgramB?: PublicKey
  hookALen?: number
  hookBLen?: number
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const newPosition = deriveWhirlpoolPositionPda(params.newPositionMint)
  const newPositionTokenAccount = getAssociatedTokenAddressSync(
    params.newPositionMint,
    params.pair.address,
    true,
    TOKEN_2022_PROGRAM_ID,
  )
  const oldLower = deriveWhirlpoolTickArrayPda(
    params.pair.whirlpool,
    tickArrayStartIndex(params.pair.tickLower, params.pair.tickSpacing),
  )
  const oldUpper = deriveWhirlpoolTickArrayPda(
    params.pair.whirlpool,
    tickArrayStartIndex(params.pair.tickUpper, params.pair.tickSpacing),
  )
  const newLower = deriveWhirlpoolTickArrayPda(
    params.pair.whirlpool,
    tickArrayStartIndex(params.newTickLower, params.pair.tickSpacing),
  )
  const newUpper = deriveWhirlpoolTickArrayPda(
    params.pair.whirlpool,
    tickArrayStartIndex(params.newTickUpper, params.pair.tickSpacing),
  )

  const keys: AccountMeta[] = [
    { pubkey: params.funder, isSigner: true, isWritable: true },
    { pubkey: params.newPositionMint, isSigner: true, isWritable: true },
    { pubkey: params.pair.address, isSigner: false, isWritable: true },
    { pubkey: params.pair.backingAccount, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: false },
    { pubkey: params.wrappedEscrow ?? params.pair.backingAccount, isSigner: false, isWritable: false },
    { pubkey: params.wrappedUnderlyingMint ?? params.pair.assetMint, isSigner: false, isWritable: false },
    { pubkey: params.pair.assetMint, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: false },
    { pubkey: params.pair.whirlpool, isSigner: false, isWritable: true },
    { pubkey: params.pair.position, isSigner: false, isWritable: true },
    { pubkey: params.pair.positionMint, isSigner: false, isWritable: true },
    { pubkey: params.pair.positionTokenAccount, isSigner: false, isWritable: true },
    { pubkey: newPosition, isSigner: false, isWritable: true },
    { pubkey: newPositionTokenAccount, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairAssetAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.tokenVaultA, isSigner: false, isWritable: true },
    { pubkey: params.pair.tokenVaultB, isSigner: false, isWritable: true },
    { pubkey: oldLower, isSigner: false, isWritable: true },
    { pubkey: oldUpper, isSigner: false, isWritable: true },
    { pubkey: newLower, isSigner: false, isWritable: true },
    { pubkey: newUpper, isSigner: false, isWritable: true },
    { pubkey: params.tokenProgramA ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: params.tokenProgramB ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: ASSOCIATED_TOKEN_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: params.metadataUpdateAuth, isSigner: false, isWritable: false },
    { pubkey: MEMO_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: ORCA_WHIRLPOOL_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
  ]
  return new TransactionInstruction({
    programId,
    keys: withEventCpi(keys, programId),
    data: Buffer.from([IX_DISCRIM.recenter_to_floor, (params.hookALen ?? 0) & 0xff, (params.hookBLen ?? 0) & 0xff]),
  })
}

export function buildCrankAdaptiveFeeIx(params: {
  caller: PublicKey
  pair: DecodedManagedPair
  wrappedEscrow?: PublicKey
  wrappedUnderlyingMint?: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const keys: AccountMeta[] = [
    { pubkey: params.caller, isSigner: true, isWritable: false },
    { pubkey: params.pair.address, isSigner: false, isWritable: true },
    { pubkey: params.pair.backingAccount, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: false },
    { pubkey: params.wrappedEscrow ?? params.pair.backingAccount, isSigner: false, isWritable: false },
    { pubkey: params.wrappedUnderlyingMint ?? params.pair.assetMint, isSigner: false, isWritable: false },
    { pubkey: params.pair.assetMint, isSigner: false, isWritable: false },
    { pubkey: params.pair.whirlpoolsConfig, isSigner: false, isWritable: false },
    { pubkey: params.pair.whirlpool, isSigner: false, isWritable: true },
    { pubkey: ORCA_WHIRLPOOL_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  return new TransactionInstruction({
    programId,
    keys: withEventCpi(keys, programId),
    data: encodeDiscOnly(IX_DISCRIM.crank_adaptive_fee),
  })
}

export function buildFlushProtocolSinkIx(params: {
  caller: PublicKey
  pair: DecodedManagedPair
  currentTick: number
  minTorosolBurned: bigint
  sqrtPriceLimit: bigint
  tokenProgramA?: PublicKey
  tokenProgramB?: PublicKey
  hookALen?: number
  hookBLen?: number
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const ticksInArray = params.pair.tickSpacing * TICK_ARRAY_SIZE
  const start0 = tickArrayStartIndex(params.currentTick, params.pair.tickSpacing)
  const dir = params.pair.torosolIsA ? 1 : -1 // B -> A moves tick up; A -> B moves tick down
  const ta0 = deriveWhirlpoolTickArrayPda(params.pair.whirlpool, start0)
  const ta1 = deriveWhirlpoolTickArrayPda(params.pair.whirlpool, start0 + dir * ticksInArray)
  const ta2 = deriveWhirlpoolTickArrayPda(params.pair.whirlpool, start0 + dir * 2 * ticksInArray)
  const oracle = deriveWhirlpoolOraclePda(params.pair.whirlpool)

  const keys: AccountMeta[] = [
    { pubkey: params.caller, isSigner: true, isWritable: false },
    { pubkey: configPda, isSigner: false, isWritable: true },
    { pubkey: params.pair.address, isSigner: false, isWritable: true },
    { pubkey: params.pair.assetMint, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
    { pubkey: params.pair.whirlpool, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairAssetAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.tokenVaultA, isSigner: false, isWritable: true },
    { pubkey: params.pair.tokenVaultB, isSigner: false, isWritable: true },
    { pubkey: ta0, isSigner: false, isWritable: true },
    { pubkey: ta1, isSigner: false, isWritable: true },
    { pubkey: ta2, isSigner: false, isWritable: true },
    { pubkey: oracle, isSigner: false, isWritable: true },
    { pubkey: params.tokenProgramA ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: params.tokenProgramB ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: MEMO_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: ORCA_WHIRLPOOL_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  const data = Buffer.alloc(27)
  data.writeUInt8(IX_DISCRIM.flush_protocol_sink, 0)
  data.writeBigUInt64LE(params.minTorosolBurned, 1)
  writeU128LE(data, params.sqrtPriceLimit, 9)
  data.writeUInt8((params.hookALen ?? 0) & 0xff, 25)
  data.writeUInt8((params.hookBLen ?? 0) & 0xff, 26)
  return new TransactionInstruction({ programId, keys: withEventCpi(keys, programId), data })
}

export function buildRebalanceInventoryIx(params: {
  caller: PublicKey
  pair: DecodedManagedPair
  assetReserveStake?: PublicKey
  assetManagerFeeAccount?: PublicKey
  callerBountyTorosolAta: PublicKey
  minTorosolOut?: bigint
  /** Required for v2.1 PairKind::WrappedAsset (pairKind === 1) Whirlpool swap tail */
  currentTick?: number
  tokenProgramA?: PublicKey
  tokenProgramB?: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const isWrapped = params.pair.pairKind === 1
  const [solBridge] = derivePairSolBridgePda(params.pair.address, programId)
  const assetWithdrawAuth = isWrapped
    ? params.pair.backingAccount
    : deriveStakePoolWithdrawAuthority(params.pair.backingAccount, params.pair.backingProgram)[0]
  const [torosolWithdrawAuth] = deriveStakePoolWithdrawAuthority(TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM)

  const keys: AccountMeta[] = [
    { pubkey: params.caller, isSigner: true, isWritable: false },
    { pubkey: params.pair.address, isSigner: false, isWritable: true },
    { pubkey: solBridge, isSigner: false, isWritable: true },
    { pubkey: params.pair.backingAccount, isSigner: false, isWritable: true },
    { pubkey: assetWithdrawAuth, isSigner: false, isWritable: false },
    { pubkey: params.assetReserveStake ?? params.pair.backingAccount, isSigner: false, isWritable: true },
    { pubkey: params.assetManagerFeeAccount ?? params.pair.pairAssetAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.assetMint, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: true },
    { pubkey: torosolWithdrawAuth, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_RESERVE_STAKE, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MANAGER_FEE_ATA, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairAssetAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.callerBountyTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.whirlpool, isSigner: false, isWritable: isWrapped },
    { pubkey: params.pair.position, isSigner: false, isWritable: false },
    { pubkey: SYSVAR_CLOCK_PUBKEY, isSigner: false, isWritable: false },
    { pubkey: SYSVAR_STAKE_HISTORY_PUBKEY, isSigner: false, isWritable: false },
    { pubkey: STAKE_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: params.pair.backingProgram, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_STAKE_POOL_PROGRAM, isSigner: false, isWritable: false },
  ]
  const allKeys = withEventCpi(keys, programId)
  if (isWrapped) {
    const curTick = params.currentTick ?? Math.floor((params.pair.tickLower + params.pair.tickUpper) / 2)
    const ticksInArray = params.pair.tickSpacing * TICK_ARRAY_SIZE
    const start0 = tickArrayStartIndex(curTick, params.pair.tickSpacing)
    const dir = params.pair.torosolIsA ? 1 : -1
    const ta0 = deriveWhirlpoolTickArrayPda(params.pair.whirlpool, start0)
    const ta1 = deriveWhirlpoolTickArrayPda(params.pair.whirlpool, start0 + dir * ticksInArray)
    const ta2 = deriveWhirlpoolTickArrayPda(params.pair.whirlpool, start0 + dir * 2 * ticksInArray)
    const oracle = deriveWhirlpoolOraclePda(params.pair.whirlpool)
    allKeys.push(
      { pubkey: params.pair.tokenVaultA, isSigner: false, isWritable: true },
      { pubkey: params.pair.tokenVaultB, isSigner: false, isWritable: true },
      { pubkey: ta0, isSigner: false, isWritable: true },
      { pubkey: ta1, isSigner: false, isWritable: true },
      { pubkey: ta2, isSigner: false, isWritable: true },
      { pubkey: oracle, isSigner: false, isWritable: true },
      { pubkey: params.tokenProgramA ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: params.tokenProgramB ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: MEMO_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: ORCA_WHIRLPOOL_PROGRAM_ID, isSigner: false, isWritable: false },
    )
  }
  return new TransactionInstruction({
    programId,
    keys: allKeys,
    data: encodeDiscU64(IX_DISCRIM.rebalance_inventory, params.minTorosolOut ?? 0n),
  })
}

export interface BuildHandleGraphParams {
  caller: PublicKey
  pair: DecodedManagedPair
  targetWhirlpool: PublicKey
  targetWhirlpoolsConfig: PublicKey
  /** Optional Tier 0 counterparty member PDA; defaults to pair.address if N/A */
  counterpartyMember?: PublicKey
  /** Optional Tier 2 Pyth PriceUpdateV2 account; defaults to pair.address if Tier 0/1 */
  pythPriceUpdate?: PublicKey
  targetPosition: PublicKey
  targetPositionTokenAccount: PublicKey
  targetMintA: PublicKey
  targetMintB: PublicKey
  pdaAtaA: PublicKey
  pdaAtaB: PublicKey
  targetVaultA: PublicKey
  targetVaultB: PublicKey
  tickArrayLower: PublicKey
  tickArrayUpper: PublicKey
  callerBountyTorosolAta: PublicKey
  tokenProgramA?: PublicKey
  tokenProgramB?: PublicKey
  expandWidth: boolean
  isNewEdge: boolean
  maxOracleAgeSecs?: bigint
  hookALen?: number
  hookBLen?: number
  programId?: PublicKey
}

export function buildHandleGraphIx(params: BuildHandleGraphParams): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const keys: AccountMeta[] = [
    { pubkey: params.caller, isSigner: true, isWritable: false },
    { pubkey: params.pair.address, isSigner: false, isWritable: true },
    { pubkey: params.targetWhirlpool, isSigner: false, isWritable: true },
    { pubkey: params.targetWhirlpoolsConfig, isSigner: false, isWritable: false },
    { pubkey: params.counterpartyMember ?? params.pair.address, isSigner: false, isWritable: false },
    { pubkey: params.pythPriceUpdate ?? params.pair.address, isSigner: false, isWritable: false },
    { pubkey: params.targetPosition, isSigner: false, isWritable: true },
    { pubkey: params.targetPositionTokenAccount, isSigner: false, isWritable: false },
    { pubkey: params.targetMintA, isSigner: false, isWritable: false },
    { pubkey: params.targetMintB, isSigner: false, isWritable: false },
    { pubkey: params.pdaAtaA, isSigner: false, isWritable: true },
    { pubkey: params.pdaAtaB, isSigner: false, isWritable: true },
    { pubkey: params.targetVaultA, isSigner: false, isWritable: true },
    { pubkey: params.targetVaultB, isSigner: false, isWritable: true },
    { pubkey: params.tickArrayLower, isSigner: false, isWritable: true },
    { pubkey: params.tickArrayUpper, isSigner: false, isWritable: true },
    { pubkey: params.callerBountyTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairTorosolAta, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: false },
    { pubkey: params.tokenProgramA ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: params.tokenProgramB ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: MEMO_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: ORCA_WHIRLPOOL_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  // Exact Anchor v2 arg layout: [disc(1), expand_width(1), is_new_edge(1), max_oracle_age_secs(i64=8), hook_a_len(1), hook_b_len(1)] = 13 bytes
  const data = Buffer.alloc(13)
  data.writeUInt8(IX_DISCRIM.handle_graph, 0)
  data.writeUInt8(params.expandWidth ? 1 : 0, 1)
  data.writeUInt8(params.isNewEdge ? 1 : 0, 2)
  data.writeBigInt64LE(params.maxOracleAgeSecs ?? BigInt(DEFAULT_MAX_ORACLE_AGE_SECS), 3)
  data.writeUInt8((params.hookALen ?? 0) & 0xff, 11)
  data.writeUInt8((params.hookBLen ?? 0) & 0xff, 12)

  return new TransactionInstruction({ programId, keys: withEventCpi(keys, programId), data })
}

export interface BuildCollectGraphEdgeFeesParams {
  caller: PublicKey
  pair: DecodedManagedPair
  bridgeWhirlpool: PublicKey
  bridgePosition: PublicKey
  bridgePositionTokenAccount: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  pdaAtaA: PublicKey
  pdaAtaB: PublicKey
  vaultA: PublicKey
  vaultB: PublicKey
  tickArrayLower: PublicKey
  tickArrayUpper: PublicKey
  callerBountyTorosolAta: PublicKey
  tokenProgramA?: PublicKey
  tokenProgramB?: PublicKey
  hookALen?: number
  hookBLen?: number
  programId?: PublicKey
}

/**
 * v2.1 disc 31 `collect_graph_edge_fees` (Board #932):
 * Exact 22-account layout incl. #[event_cpi], 3-byte data `[31, hook_a_len, hook_b_len]`.
 */
export function buildCollectGraphEdgeFeesIx(params: BuildCollectGraphEdgeFeesParams): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const keys: AccountMeta[] = [
    { pubkey: params.caller, isSigner: true, isWritable: false },
    { pubkey: params.pair.address, isSigner: false, isWritable: true },
    { pubkey: params.bridgeWhirlpool, isSigner: false, isWritable: true },
    { pubkey: params.bridgePosition, isSigner: false, isWritable: true },
    { pubkey: params.bridgePositionTokenAccount, isSigner: false, isWritable: false },
    { pubkey: params.mintA, isSigner: false, isWritable: false },
    { pubkey: params.mintB, isSigner: false, isWritable: false },
    { pubkey: params.pdaAtaA, isSigner: false, isWritable: true },
    { pubkey: params.pdaAtaB, isSigner: false, isWritable: true },
    { pubkey: params.vaultA, isSigner: false, isWritable: true },
    { pubkey: params.vaultB, isSigner: false, isWritable: true },
    { pubkey: params.tickArrayLower, isSigner: false, isWritable: true },
    { pubkey: params.tickArrayUpper, isSigner: false, isWritable: true },
    { pubkey: params.callerBountyTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairTorosolAta, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: false },
    { pubkey: params.tokenProgramA ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: params.tokenProgramB ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: MEMO_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: ORCA_WHIRLPOOL_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  const data = Buffer.from([
    IX_DISCRIM.collect_graph_edge_fees,
    (params.hookALen ?? 0) & 0xff,
    (params.hookBLen ?? 0) & 0xff,
  ])
  return new TransactionInstruction({ programId, keys: withEventCpi(keys, programId), data })
}

// =============================================================================
// 3b. Router Permissionless Cranks (Discs 43, 47 - router.rs)
// =============================================================================

export function buildCrankRouterFeeLeverIx(params: {
  caller: PublicKey
  referenceWhirlpool?: PublicKey
  /** Set true ONLY for pre-v2.1 deployments expecting 40-byte zeroed legacy args */
  legacyArgs?: boolean
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [routerConfig] = deriveRouterConfigPda(programId)
  const [routerFeeVault] = deriveRouterFeeVaultPda(programId)
  const refWp =
    params.referenceWhirlpool && !params.referenceWhirlpool.equals(PublicKey.default)
      ? params.referenceWhirlpool
      : TOROSOL_STAKE_POOL
  const keys: AccountMeta[] = [
    { pubkey: params.caller, isSigner: true, isWritable: true },
    { pubkey: routerConfig, isSigner: false, isWritable: true },
    { pubkey: routerFeeVault, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: false },
    { pubkey: refWp, isSigner: false, isWritable: false },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
  ]
  const data = params.legacyArgs
    ? (() => {
        const b = Buffer.alloc(41)
        b.writeUInt8(IX_DISCRIM.crank_router_fee_lever, 0)
        return b
      })()
    : encodeDiscOnly(IX_DISCRIM.crank_router_fee_lever)
  return new TransactionInstruction({ programId, keys: withEventCpi(keys, programId), data })
}

export function buildFlushRouterFeeVaultToSinkIx(params: {
  caller: PublicKey
  minTorosolBurned?: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [routerConfig] = deriveRouterConfigPda(programId)
  const [protocolConfig] = deriveProtocolConfigPda(programId)
  const [routerFeeVault] = deriveRouterFeeVaultPda(programId)
  const [sinkPda] = deriveTorosolSinkPda(programId)
  const sinkTorosolAta = getAssociatedTokenAddressSync(TOROSOL_MINT, sinkPda, true, TOKEN_2022_PROGRAM_ID)
  const [torosolWithdrawAuth] = deriveStakePoolWithdrawAuthority(TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM)

  const keys: AccountMeta[] = [
    { pubkey: params.caller, isSigner: true, isWritable: true },
    { pubkey: routerConfig, isSigner: false, isWritable: true },
    { pubkey: protocolConfig, isSigner: false, isWritable: true },
    { pubkey: routerFeeVault, isSigner: false, isWritable: true },
    { pubkey: sinkPda, isSigner: false, isWritable: false },
    { pubkey: sinkTorosolAta, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_STAKE_POOL_PROGRAM, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: true },
    { pubkey: torosolWithdrawAuth, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_RESERVE_STAKE, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MANAGER_FEE_ATA, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
  ]
  return new TransactionInstruction({
    programId,
    keys: withEventCpi(keys, programId),
    data: encodeDiscU64(IX_DISCRIM.flush_router_fee_vault_to_sink, params.minTorosolBurned ?? 1n),
  })
}

// =============================================================================
// 4. Board #760/#761/#763 Conditional 50/50 Width-vs-Depth & 3-Tier Ranking
// =============================================================================

export interface GraphLegDecision {
  mode: GraphLegMode
  maxBudget: bigint
  effBountyBps: number
}

/**
 * Exact TypeScript port of Rust `liq_manager::decide_graph_leg`:
 * - Width expansion activates ONLY when `expandWidth && graphExpandEnabled && surplus >= minExpandSurplus && widthAllocatedTotal <= depthAllocatedTotal`.
 * - Tier 0 (`EDGE_TIER_MEMBER`) grants `+50 bps` keeper bonus (capped `<= 250 bps`).
 */
export function decideGraphLeg(params: {
  expandWidth: boolean
  graphExpandEnabled: boolean
  surplus: bigint
  minExpandSurplus: bigint
  depthAllocatedTotal: bigint
  widthAllocatedTotal: bigint
  edgeTier: GraphEdgeTier
  baseBountyBps: number
}): GraphLegDecision {
  if (params.surplus <= 0n) {
    throw new Error('decideGraphLeg requires surplus > 0')
  }
  const canExpand =
    params.expandWidth &&
    params.graphExpandEnabled &&
    params.surplus >= params.minExpandSurplus &&
    params.widthAllocatedTotal <= params.depthAllocatedTotal

  if (canExpand) {
    const lag =
      params.depthAllocatedTotal > params.widthAllocatedTotal
        ? params.depthAllocatedTotal - params.widthAllocatedTotal
        : 0n
    const half = params.surplus / 2n > 1n ? params.surplus / 2n : 1n
    const desired = lag > half ? lag : half
    const widthBudget = params.surplus < desired ? params.surplus : desired
    const bonus = params.edgeTier === EDGE_TIER_MEMBER ? MEMBER_PRIORITY_BOUNTY_BONUS_BPS : 0
    const effBountyBps = Math.min(params.baseBountyBps + bonus, MAX_CRANK_TIP_BPS)
    return { mode: GRAPH_MODE_WIDTH_EXPAND, maxBudget: widthBudget, effBountyBps }
  }

  return {
    mode: GRAPH_MODE_DEPTH,
    maxBudget: params.surplus,
    effBountyBps: Math.min(params.baseBountyBps, MAX_CRANK_TIP_BPS),
  }
}

export interface GraphEdgeCandidate {
  whirlpool: DecodedOrcaWhirlpool
  whirlpoolsConfig?: DecodedOrcaWhirlpoolsConfig
  targetPosition: PublicKey
  targetPositionTokenAccount: PublicKey
  pdaAtaA: PublicKey
  pdaAtaB: PublicKey
  tickLower: number
  tickUpper: number
  isNewEdge: boolean
  pythPriceUpdate?: ParsedPythPriceUpdateV2
  tokenProgramA?: PublicKey
  tokenProgramB?: PublicKey
}

export interface RankedGraphEdgeCandidate {
  candidate: GraphEdgeCandidate
  edgeTier: GraphEdgeTier
  counterpartyMint: PublicKey
  counterpartyMemberPda?: PublicKey
  tierLabel: 'PreferredMember' | 'Empire263kFallback' | 'PythVerifiedFallback'
}

export function classifyGraphEdgeTier(params: {
  pair: DecodedManagedPair
  candidate: GraphEdgeCandidate
  memberMintMap: Map<string, PublicKey>
  nowUnixSecs: bigint
  maxOracleAgeSecs?: bigint
}): RankedGraphEdgeCandidate | null {
  const { pair, candidate, memberMintMap, nowUnixSecs } = params
  const wp = candidate.whirlpool

  // Width expansion must target a distinct, non-empty external Whirlpool (never the core Depth pool!)
  if (wp.address.equals(pair.whirlpool) || wp.liquidity <= 0n) return null

  const aIsOurs = wp.tokenMintA.equals(pair.assetMint) || wp.tokenMintA.equals(TOROSOL_MINT)
  const bIsOurs = wp.tokenMintB.equals(pair.assetMint) || wp.tokenMintB.equals(TOROSOL_MINT)
  if (!aIsOurs && !bIsOurs) return null

  // v2.3 (liq_manager.rs:7039-7046) Width target rules, mirrored so the keeper never wastes a sim:
  // no duplicate (asset, toroSOL) pool, active liquidity >= MIN_GRAPH_WIDTH_LIQUIDITY, and a strictly
  // in-range two-sided position (`tickLower <= tickCurrent < tickUpper`).
  if (aIsOurs && bIsOurs) return null
  if (wp.liquidity < MIN_GRAPH_WIDTH_LIQUIDITY) return null
  if (
    !(candidate.tickLower < candidate.tickUpper) ||
    wp.tickCurrentIndex < candidate.tickLower ||
    wp.tickCurrentIndex >= candidate.tickUpper
  ) {
    return null
  }

  const counterpartyMint = aIsOurs ? wp.tokenMintB : wp.tokenMintA
  const memberPda = memberMintMap.get(counterpartyMint.toBase58())

  // Tier 0: Any live toro-protocol member (LaunchedLst / WrapVault / ManagedPair / toroSOL)
  if (memberPda) {
    return {
      candidate,
      edgeTier: EDGE_TIER_MEMBER,
      counterpartyMint,
      counterpartyMemberPda: memberPda,
      tierLabel: 'PreferredMember',
    }
  }

  // Tier 1: Stacc's $263K+ 12Nqk2jy proto25 Empire Orca configs
  const isEmpireConfig =
    wp.whirlpoolsConfig.equals(EMPIRE_DEFAULT_ORCA_CONFIG) ||
    Boolean(
      candidate.whirlpoolsConfig &&
        (candidate.whirlpoolsConfig.feeAuthority.equals(EMPIRE_CONFIG_AUTHORITY_12NQ) ||
          candidate.whirlpoolsConfig.collectProtocolFeesAuthority.equals(EMPIRE_CONFIG_AUTHORITY_12NQ)),
    )
  if (isEmpireConfig) {
    return {
      candidate,
      edgeTier: EDGE_TIER_EMPIRE_263K,
      counterpartyMint,
      tierLabel: 'Empire263kFallback',
    }
  }

  // Tier 2: Any token with a live, fresh, tight Pyth PriceUpdateV2 oracle on canonical Orca
  if (wp.whirlpoolsConfig.equals(ORCA_MAINNET_WHIRLPOOLS_CONFIG) && candidate.pythPriceUpdate) {
    const check = verifyPythPriceFreshAndTight(
      candidate.pythPriceUpdate,
      nowUnixSecs,
      params.maxOracleAgeSecs ?? BigInt(DEFAULT_MAX_ORACLE_AGE_SECS),
    )
    if (check.valid) {
      return {
        candidate,
        edgeTier: EDGE_TIER_PYTH_VERIFIED,
        counterpartyMint,
        tierLabel: 'PythVerifiedFallback',
      }
    }
  }

  return null
}

export function rankGraphExpansionCandidates(params: {
  pair: DecodedManagedPair
  candidates: GraphEdgeCandidate[]
  memberMintMap: Map<string, PublicKey>
  nowUnixSecs: bigint
  maxOracleAgeSecs?: bigint
}): RankedGraphEdgeCandidate[] {
  const ranked: RankedGraphEdgeCandidate[] = []
  for (const candidate of params.candidates) {
    const classified = classifyGraphEdgeTier({
      pair: params.pair,
      candidate,
      memberMintMap: params.memberMintMap,
      nowUnixSecs: params.nowUnixSecs,
      maxOracleAgeSecs: params.maxOracleAgeSecs,
    })
    if (classified) ranked.push(classified)
  }
  // Strict Tier 0 > Tier 1 > Tier 2 ordering, then highest pool liquidity, then deterministic pubkey tiebreak
  ranked.sort((a, b) => {
    if (a.edgeTier !== b.edgeTier) return a.edgeTier - b.edgeTier
    if (a.candidate.whirlpool.liquidity !== b.candidate.whirlpool.liquidity) {
      return a.candidate.whirlpool.liquidity > b.candidate.whirlpool.liquidity ? -1 : 1
    }
    return a.candidate.whirlpool.address.toBase58().localeCompare(b.candidate.whirlpool.address.toBase58())
  })
  return ranked
}

// =============================================================================
// 5. Dutch Auction Price, Graph Edge Conversion & Net-Profitability Planner
// =============================================================================

export const ORCA_MIN_SQRT_PRICE_X64 = 4_295_048_016n
export const ORCA_MAX_SQRT_PRICE_X64 = 79_226_673_515_401_279_992_447_579_055n
export const FEE_LEVER_MODE_CREATOR_SET = 0
export const DEFAULT_FEE_LEVER_MIN_INTERVAL_SECS = 60n
export const DEFAULT_FEE_LEVER_MAINTENANCE_MIN_INTERVAL_SECS = 1_800n // 30m anti-jitter cadence for zero-bounty maintenance fee-lever cranks
export const DEFAULT_MAX_AUCTION_TOROSOL_SPEND = 500_000_000n

/**
 * Exact TypeScript mirror of `wrap::current_auction_price_torosol` (wrap.rs:466-492).
 */
export function computeWrapDutchAuctionPrice(vault: DecodedWrapVault, nowUnixSecs: bigint): bigint {
  if (vault.auctionMinTorosolBid <= 0n || vault.auctionDurationSecs <= 0n) {
    return vault.auctionStartPriceTorosol
  }
  if (vault.auctionStartPriceTorosol <= vault.auctionMinTorosolBid) {
    return vault.auctionMinTorosolBid
  }
  if (nowUnixSecs <= vault.auctionStartTs) {
    return vault.auctionStartPriceTorosol
  }
  const elapsed = nowUnixSecs - vault.auctionStartTs
  if (elapsed >= vault.auctionDurationSecs) {
    return vault.auctionMinTorosolBid
  }
  const remaining = vault.auctionDurationSecs - elapsed
  const spread = vault.auctionStartPriceTorosol - vault.auctionMinTorosolBid
  const decayPart = (spread * remaining + vault.auctionDurationSecs - 1n) / vault.auctionDurationSecs
  return vault.auctionMinTorosolBid + decayPart
}

/**
 * Converts dynamically discovered PDA-owned Orca external bridge positions (`state.graphEdgePositionsByPair`)
 * into `GraphEdgeCandidate[]` for `handle_graph` (disc 30) 50/50 Width expansion.
 */
export function discoveredGraphEdgesToCandidates(
  edges: DiscoveredGraphEdgePosition[],
): GraphEdgeCandidate[] {
  return edges.map((edge) => ({
    whirlpool: edge.whirlpool,
    whirlpoolsConfig: edge.whirlpoolsConfig,
    targetPosition: edge.position.address,
    targetPositionTokenAccount: edge.positionTokenAccount,
    pdaAtaA: edge.pdaAtaA,
    pdaAtaB: edge.pdaAtaB,
    tickLower: edge.position.tickLowerIndex,
    tickUpper: edge.position.tickUpperIndex,
    isNewEdge: false,
    tokenProgramA: edge.tokenProgramA,
    tokenProgramB: edge.tokenProgramB,
  }))
}

const LOG_TICK_BASE = Math.log(1.0001)

/** `floor(log_1.0001(ratio))`; the epsilon keeps exact tick prices from dropping one tick through float rounding. */
export function ratioToTick(ratio: number): number | null {
  if (!Number.isFinite(ratio) || ratio <= 0) return null
  const tick = Math.floor(Math.log(ratio) / LOG_TICK_BASE + 1e-7)
  return Number.isFinite(tick) ? tick : null
}

export function sqrtPriceX64ToTick(sqrtPriceX64: bigint): number | null {
  const sp = Number(sqrtPriceX64) / 2 ** 64
  return ratioToTick(sp * sp)
}

/**
 * Mirrors `liq_manager::resolve_live_floor_tick`: the program works the floor out from live accounts,
 * and the tick arrays we pass have to match the range that follows from it (else Orca `TickNotFound`).
 * - StakePoolLst: price of the LST against toroSOL from both stake pools.
 * - WrappedAsset over toroSOL or wSOL: exact backing per wrapped atom.
 * - WrappedAsset over anything else: the last floor plus the growth of the backing ratio since then.
 * Falls back to `pair.lastFloorTick` when an account is not in `state`.
 */
export function resolveLiveFloorTick(
  pair: DecodedManagedPair,
  state: Pick<DiscoveredProtocolState, 'stakePoolStates'> &
    Partial<Pick<DiscoveredProtocolState, 'wrapVaults' | 'tokenBalances' | 'withheldByMint'>>,
  anchorTick?: number,
): number {
  const navOf = (pool: PublicKey): number | null => {
    const sp = state.stakePoolStates?.get(pool.toBase58())
    return sp && sp.totalLamports > 0n && sp.poolTokenSupply > 0n
      ? Number(sp.totalLamports) / Number(sp.poolTokenSupply)
      : null
  }
  const oriented = (torosolPerAsset: number): number =>
    ratioToTick(pair.torosolIsA ? 1 / torosolPerAsset : torosolPerAsset) ?? pair.lastFloorTick

  const toroNav = navOf(TOROSOL_STAKE_POOL)
  if (pair.pairKind === 0) {
    const assetNav = navOf(pair.backingAccount)
    return assetNav && toroNav ? oriented(assetNav / toroNav) : pair.lastFloorTick
  }

  const vault = state.wrapVaults?.find((v) => v.wrappedMint.equals(pair.assetMint))
  const escrow = vault ? (state.tokenBalances?.get(vault.escrow.toBase58())?.amount ?? 0n) : 0n
  const supply = state.withheldByMint?.get(pair.assetMint.toBase58())?.supply ?? 0n
  if (!vault || escrow <= 0n || supply <= 0n) return pair.lastFloorTick
  const backing = Number(escrow) / Number(supply)
  if (vault.unwrappedMint.equals(TOROSOL_MINT)) return oriented(backing)
  if (vault.unwrappedMint.equals(WSOL_MINT) && toroNav) return oriented(backing / toroNav)
  const lastRatio = pair.lastBackingRatioX64
  if (lastRatio === undefined) return pair.lastFloorTick
  if (lastRatio === 0n) return anchorTick ?? pair.lastFloorTick
  const growth = ratioToTick(Number((escrow << 64n) / supply) / Number(lastRatio)) ?? 0
  const ratcheted = pair.torosolIsA ? pair.lastFloorTick - growth : pair.lastFloorTick + growth
  return Math.min(443_636, Math.max(-443_636, ratcheted))
}

/**
 * Mirrors `liq_manager::compute_floor_anchored_range` to derive accurate new tick-array PDAs
 * for `rebalance_range` (disc 22) and `recenter_to_floor` (disc 23).
 */
export function computeFloorAnchoredRangeTicks(
  pair: DecodedManagedPair,
  spotTick: number,
  liveFloorTick?: number,
): { newTickLower: number; newTickUpper: number } {
  const ts = Math.max(1, pair.tickSpacing)
  const floorTick = liveFloorTick ?? pair.lastFloorTick
  const floorHardBound = (pair.flags & PAIR_FLAG_FLOOR_HARD_BOUND) !== 0
  const center = floorHardBound
    ? pair.torosolIsA
      ? Math.min(spotTick, floorTick)
      : Math.max(spotTick, floorTick)
    : floorTick
  const lowerWidth = Math.max(ts, pair.lowerWidthTicks)
  const upperWidth = Math.max(ts, pair.upperWidthTicks)
  const alignFloor = (t: number) => Math.floor(t / ts) * ts
  const alignCeil = (t: number) => Math.ceil(t / ts) * ts
  let newTickLower = alignFloor(center - lowerWidth)
  let newTickUpper = alignCeil(center + upperWidth)
  if (newTickLower >= newTickUpper) {
    newTickLower = alignFloor(center) - ts
    newTickUpper = newTickLower + ts * 2
  }
  return { newTickLower, newTickUpper }
}

export interface ProfitabilityAssessment {
  profitable: boolean
  expectedBountyLamports: bigint
  estimatedTxFeeLamports: bigint
  minProfitLamports: bigint
  netProfitLamports: bigint
}

export function evaluateProfitability(
  expectedBountyLamports: bigint,
  estimatedTxFeeLamports: bigint,
  minProfitLamports: bigint,
): ProfitabilityAssessment {
  const netProfitLamports = expectedBountyLamports - estimatedTxFeeLamports
  return {
    profitable: expectedBountyLamports > estimatedTxFeeLamports + minProfitLamports,
    expectedBountyLamports,
    estimatedTxFeeLamports,
    minProfitLamports,
    netProfitLamports,
  }
}

export const U64_MAX = (1n << 64n) - 1n

/**
 * Exact TypeScript mirror of `liq_manager::net_deposit_cap_after_t22_fee` (`liq_manager.rs:2164-2172`):
 * `max(0, grossAvail - min(ceil(grossAvail * t22Bps / 10_000), maxFee) - 2)`.
 * Evaluates to `0n` for ALL `grossAvail <= 3n` whenever `t22Bps >= 1` and `maxFee >= 1n`,
 * eliminating live dust `Custom: 6020` (`InsufficientLiquidity`) sims (e.g. `pendingToro = 2` or `3`).
 */
export function netDepositCapAfterT22Fee(
  grossAvail: bigint,
  t22Bps: number,
  maxFee: bigint = U64_MAX,
): bigint {
  if (grossAvail <= 0n || t22Bps <= 0) return grossAvail > 0n ? grossAvail : 0n
  const bps = BigInt(Math.min(10_000, Math.floor(t22Bps)))
  const rawFee = (grossAvail * bps + 9_999n) / 10_000n
  const cap = maxFee >= 0n ? maxFee : 0n
  const effFee = rawFee < cap ? rawFee : cap
  const afterFee = grossAvail > effFee ? grossAvail - effFee : 0n
  return afterFee > 2n ? afterFee - 2n : 0n
}

/**
 * Exact TypeScript mirror of `liq_manager::compute_pda_floor_value_in_torosol` (`liq_manager.rs:2352-2376`).
 * Normalizes `(assetAmount, torosolAmount)` into canonical 9-decimal `toroSOL` atoms using exact
 * integer `floorSqrtPriceX64` arithmetic, eliminating 6-dec vs 9-dec skew on `toroUSDC`/`toro2USDC`.
 */
export function computePdaFloorValueInTorosol(
  assetAmount: bigint,
  torosolAmount: bigint,
  floorSqrtPriceX64: bigint,
  torosolIsA: boolean,
): bigint {
  const safeToro = torosolAmount > 0n ? torosolAmount : 0n
  if (assetAmount <= 0n || floorSqrtPriceX64 <= 0n) return safeToro
  const sp2 = floorSqrtPriceX64 * floorSqrtPriceX64
  const assetInToro = torosolIsA
    ? (assetAmount << 128n) / sp2
    : (assetAmount * (sp2 >> 64n)) >> 64n
  return assetInToro + safeToro
}

/**
 * Computes a conservative quoted `minTorosolOut` / `minTorosolBurned` slippage guard (never blind `1n`)
 * for `flush_protocol_sink` (disc 28) and `rebalance_inventory` (disc 29) using exact integer
 * `computePdaFloorValueInTorosol` discounted by `allowanceBps` (clamped `0..2_500`, output `>= 1n`).
 */
export function computeQuotedMinTorosolOut(
  grossAssetAtoms: bigint,
  refSqrtPriceX64: bigint,
  torosolIsA: boolean,
  allowanceBps = 1_500,
): bigint {
  if (grossAssetAtoms <= 0n || refSqrtPriceX64 <= 0n) return 1n
  const expectedToro = computePdaFloorValueInTorosol(grossAssetAtoms, 0n, refSqrtPriceX64, torosolIsA)
  if (expectedToro <= 1n) return 1n
  const clampedBps = Math.max(0, Math.min(2_500, Math.floor(allowanceBps)))
  const minOut = (expectedToro * BigInt(10_000 - clampedBps)) / 10_000n
  return minOut > 0n ? minOut : 1n
}

/**
 * Why a pair's coins should not be swapped for toroSOL in its pool right now, or `null` when they can.
 *
 * The program asks for the average price minus an allowance, and it caps that allowance (disc 29 at 10%,
 * disc 28 at 15%). When the coin's toll, toroSOL's toll and the pool's fee take more than that, no swap can
 * pass and the caller cannot change it: `minTorosolOut` only raises what is asked for. Besides, a swap has
 * to bring what the coins are worth by their reserves, give or take a tenth.
 */
export function swapObstacle(swap: {
  assetFeeBps: number
  torosolFeeBps: number
  /** Orca's unit, a hundredth of a basis point. */
  poolFeeRate: number
  liveSqrtPriceX64: bigint
  averageSqrtPriceX64: bigint
  torosolIsA: boolean
  allowanceBps: number
  lamportsGiven: bigint
  lamportsFromPool: bigint
}): string | null {
  const drift = (Number(swap.liveSqrtPriceX64) / Number(swap.averageSqrtPriceX64)) ** 2
  const arrives =
    (1 - swap.assetFeeBps / 10_000) *
    (1 - swap.poolFeeRate / 1_000_000) *
    (1 - swap.torosolFeeBps / 10_000) *
    (swap.torosolIsA ? 1 / drift : drift)
  const asked = 1 - swap.allowanceBps / 10_000
  const percent = (share: number) => `${(share * 100).toFixed(1)}%`
  if (arrives < asked) return `tolls and fees leave ${percent(arrives)} of a swap, the program asks for ${percent(asked)}`
  if (swap.lamportsFromPool * 10n < swap.lamportsGiven * 9n) {
    return `the pool pays ${swap.lamportsFromPool} lamports for coins worth ${swap.lamportsGiven}`
  }
  return null
}

/**
 * Returns true when a Token-2022 mint already has a pending `newerTransferFee` scheduled for a
 * future epoch (`currentEpoch < newerEpoch`). Calling upstream Token-2022 `SetTransferFee` while
 * `currentEpoch < newerEpoch` overwrites `newerTransferFee.epoch = currentEpoch + 2`, starving
 * scheduled Epoch 1104 activation indefinitely.
 */
export function isT22ActivationPending(newerEpoch: bigint | undefined, currentEpoch: number): boolean {
  return newerEpoch !== undefined && BigInt(currentEpoch) < newerEpoch
}

/**
 * Exact Orca CLMM liquidity-deposit feasibility check mirroring `compute_liquidity_for_amounts`
 * (`liq_manager.rs:6690-6697`):
 * - Below range (`tickCurrent < tickLower`): position requires token A only (`netA > 0`).
 * - Above range (`tickCurrent >= tickUpper`): position requires token B only (`netB > 0`).
 * - In-range (`tickLower <= tickCurrent < tickUpper`): requires BOTH sides (`netA > 0 && netB > 0`);
 *   single-sided or post-T22-fee dust surplus guarantees `liq_delta == 0` -> `Custom: 6020`.
 */
export function isOrcaRangeDepositFeasible(
  tickCurrent: number,
  tickLower: number,
  tickUpper: number,
  availA: bigint,
  availB: bigint,
): boolean {
  if (tickLower >= tickUpper) return false
  if (tickCurrent < tickLower) return availA > 0n
  if (tickCurrent >= tickUpper) return availB > 0n
  return availA > 0n && availB > 0n
}

/**
 * Computes Epoch-1104-safe `minTokensOut` for `buy_protocol_fees_with_torosol` (disc 15) using
 * exact Token-2022 ceiling fee deduction (`ceil(gross * activeFeeBps / 10_000)`) plus a 50bp
 * safety cushion, so `minTokensOut <= gross - ceil_fee` holds for every fee tier (0..9,999bp).
 */
export function computeAuctionMinTokensOut(treasuryBal: bigint, activeFeeBps: number): bigint {
  if (treasuryBal <= 1n) return 1n
  const clampedBps = Math.max(0, Math.min(9_999, Math.floor(activeFeeBps)))
  const exactFee = (treasuryBal * BigInt(clampedBps) + 9_999n) / 10_000n
  const expectedNet = treasuryBal > exactFee ? treasuryBal - exactFee : 0n
  if (expectedNet <= 1n) return 1n
  const withCushion = (expectedNet * 9_950n) / 10_000n
  return withCushion > 0n ? withCushion : 1n
}

/**
 * Deterministic dependency-order phase priority used as a strict total-order tiebreak when
 * `(isMaintenance, netProfitLamports)` are equal:
 * 0: TWAP warmup / adaptive fee (`crank_adaptive_fee`)
 * 1: Fee harvesting (`crank_harvest_and_burn`, `wrap_crank_harvest_and_burn`, `crank_60_40`, `collect_graph_edge_fees`)
 * 2: Range recenter & sink flushes (`recenter_to_floor`, `rebalance_range`, `flush_*`, `buy_protocol_fees_with_torosol`)
 * 3: Inventory balancing (`rebalance_inventory`) - MUST run strictly before `handle_graph`!
 * 4: LP compounding (`handle_graph`)
 * 5: Epoch & fee-lever maintenance (`crank_epoch_stake_pool`, `crank_*_fee_lever*`)
 */
export function actionPhasePriority(kind: PlannedCrankKind): number {
  switch (kind) {
    case 'crank_adaptive_fee':
      return 0
    case 'crank_harvest_and_burn':
    case 'wrap_crank_harvest_and_burn':
    case 'crank_60_40':
    case 'collect_graph_edge_fees':
      return 1
    case 'recenter_to_floor':
    case 'rebalance_range':
    case 'flush_protocol_sink':
    case 'flush_wsol_protocol_fees':
    case 'flush_router_fee_vault_to_sink':
    case 'buy_protocol_fees_with_torosol':
      return 2
    case 'rebalance_inventory':
      return 3
    case 'handle_graph':
      return 4
    case 'crank_epoch_stake_pool':
    case 'crank_lst_fee_lever':
    case 'crank_wrap_fee_levers':
    case 'crank_protocol_fee_lever':
    case 'crank_router_fee_lever':
      return 5
  }
}

export type PlannedCrankKind =
  | 'crank_harvest_and_burn'
  | 'crank_epoch_stake_pool'
  | 'crank_lst_fee_lever'
  | 'crank_protocol_fee_lever'
  | 'wrap_crank_harvest_and_burn'
  | 'flush_wsol_protocol_fees'
  | 'buy_protocol_fees_with_torosol'
  | 'crank_wrap_fee_levers'
  | 'crank_60_40'
  | 'rebalance_range'
  | 'recenter_to_floor'
  | 'crank_adaptive_fee'
  | 'flush_protocol_sink'
  | 'rebalance_inventory'
  | 'handle_graph'
  | 'collect_graph_edge_fees'
  | 'crank_router_fee_lever'
  | 'flush_router_fee_vault_to_sink'

export interface RequiredKeeperAta {
  ata: PublicKey
  mint: PublicKey
  tokenProgram: PublicKey
}

export interface PlannedCrankAction {
  kind: PlannedCrankKind
  targetAccount: PublicKey
  description: string
  instructions: TransactionInstruction[]
  /** Optional additional signers (e.g. fresh `newPositionMint` Keypair for `recenter_to_floor` disc 23) */
  extraSigners?: Keypair[]
  /** Optional pre-v2.1 wire fallback instructions used automatically if v2.1 simulation reverts prior to program upgrade */
  v20FallbackInstructions?: TransactionInstruction[]
  profitability: ProfitabilityAssessment
  whitelisted: boolean
  rootUnderlying: string
  safetyReason: string
  requiredKeeperAtas?: RequiredKeeperAta[]
  edgeTier?: GraphEdgeTier
  graphMode?: GraphLegMode
  /** True when scheduled under explicit-WL maintenance mode rather than pure keeper-bounty +EV */
  isMaintenance?: boolean
  /** Total lamport value of protocol fees / burn / sink lift unlocked by this crank */
  harvestableValueLamports?: bigint
  /** Range the position moves to (disc 22, 23): both of its tick arrays have to exist */
  newTickRange?: { lower: number; upper: number }
  /** Where a harvest (disc 2, 13) takes its coins from: withheld fees of these accounts and the whole balance of those */
  collects?: { mint: PublicKey; withheldIn: PublicKey[]; balancesOf: PublicKey[] }
  /** Disc 24 only: the pair's price average is cold or off, and its swaps and range moves wait for it */
  warmsAverage?: boolean
}

export interface PlannerOptions {
  keeper: PublicKey
  estimatedTxFeeLamports?: bigint
  minProfitLamports?: bigint
  /** Live SOL/USD reference price for accurate 6-decimal USD wrap (USDC/toroUSDC/toro2USDC) bounty valuation */
  solUsd?: number
  /** Live toroSOL floor NAV in SOL for accurate toroSOL bounty valuation (default 2.15) */
  torosolNavSol?: number
  /** Optional discovered external Orca width-expansion candidates per ManagedPair base58 address */
  graphCandidatesByPair?: Map<string, GraphEdgeCandidate[]>
  /** Optional Lamports-per-raw-unit valuation override per mint base58 */
  lamportsPerAtomByMint?: Map<string, bigint>
  /** Optional extra explicitly whitelisted root underlying mints */
  extraWhitelist?: ReadonlySet<string>
  /**
   * Exact value of an amount, `null` when nobody can tell. Replaces every other price here, and then the
   * value alone decides whether a harvest is due, not the coin's own minimum in atoms.
   */
  valueLamports?: (atoms: bigint, mint: PublicKey) => bigint | null
  /** Hears about work that is there but has to wait, and why. */
  onWait?: (wait: { kind: PlannedCrankKind; targetAccount: PublicKey; reason: string }) => void
  /**
   * P3-4: Allow explicit-WL / canonical StakePool maintenance cranks (adaptive fees, rebalance,
   * recenter, sink flush, inventory rebalance, handle_graph, fee levers, edge fee collection)
   * even when `keeperBountyPoolTorosol === 0`. Default `false` to preserve pure +EV filtering
   * for third-party keepers; `ToroKeeperRunner` enables `true` by default for WL protocol ops.
   */
  allowWlMaintenanceCranks?: boolean
  /** Enable v2.1 protocol extensions (trailing ManagedPair on disc 2/13, backingAuthority on disc 21, WrappedAsset disc 29, disc 31, 1-byte disc 43). Default `true`. */
  enableV21Extensions?: boolean
  /** Keeper wallet toroSOL raw balance (atoms) for disc 15 Dutch auction budgeting; defaults to `state.keeperTokenBalances` */
  keeperTorosolBalance?: bigint
  /** Max toroSOL raw atoms willing to spend on a single disc 15 Dutch auction (default 0.5 toroSOL) */
  maxAuctionTorosolSpend?: bigint
  /** Minimum interval in seconds between profitable fee-lever cranks (default 60s) */
  feeLeverMinIntervalSecs?: bigint
  /** Minimum interval in seconds between zero-bounty maintenance fee-lever cranks (default 1800s = 30m to eliminate 2m tx-fee jitter) */
  feeLeverMaintenanceMinIntervalSecs?: bigint
  /**
   * Run fee levers (disc 5, 16) also while a Token-2022 fee change is still waiting for its epoch.
   * Mainnet simulations left the waiting change untouched. Default `false`.
   */
  leversDuringPendingFeeChange?: boolean
  /** Prefer `recenter_to_floor` (disc 23) over `rebalance_range` (disc 22) when a ManagedPair is OOR */
  preferRecenterToFloor?: boolean
}

/**
 * Fail-closed valuation converting raw token atoms into lamports.
 * Walks recursive canonical `WrapVault` chains (e.g. `toro2USDC -> toroUSDC -> USDC`),
 * applies live `escrow / supply` floor multipliers, and ONLY prices verified whitelisted
 * USD stables (`solUsd`), `toroSOL` (`torosolNavSol`), SOL/canonical LSTs (`>= 1.0 SOL`),
 * or explicit caller oracle overrides (`lamportsPerAtomByMint`). Unknown non-whitelisted
 * memes evaluate to `0n` so scammers can never grief keeper SOL via worthless-token bounties.
 */
export function valueAtomsInLamports(
  atoms: bigint,
  mint: PublicKey,
  state: DiscoveredProtocolState,
  options: Pick<
    PlannerOptions,
    'lamportsPerAtomByMint' | 'solUsd' | 'torosolNavSol' | 'extraWhitelist' | 'valueLamports'
  >,
): bigint {
  if (atoms <= 0n) return 0n
  if (options.valueLamports) return options.valueLamports(atoms, mint) ?? 0n
  const explicit = options.lamportsPerAtomByMint?.get(mint.toBase58())
  if (explicit !== undefined) return atoms * explicit

  const safety = checkUnderlyingSafety(mint, state, { extraWhitelist: options.extraWhitelist })
  if (!safety.whitelisted) return 0n

  const wrapByMint = new Map<string, DecodedWrapVault>()
  for (const v of state.wrapVaults) {
    wrapByMint.set(v.wrappedMint.toBase58(), v)
  }

  let curMint = mint
  let num = 1n
  let den = 1n
  const visited = new Set<string>()
  for (let depth = 0; depth < 8; depth += 1) {
    const key = curMint.toBase58()
    if (visited.has(key)) break
    visited.add(key)
    const vault = wrapByMint.get(key)
    if (!vault) break
    const escrowAmt = state.tokenBalances.get(vault.escrow.toBase58())?.amount ?? 0n
    const supply = state.withheldByMint?.get(key)?.supply ?? 0n
    if (escrowAmt > 0n && supply > 0n) {
      num *= escrowAmt
      den *= supply
    }
    curMint = vault.unwrappedMint
  }

  // Root regulated USD stables (6 decimals): 1e6 atoms = 1 USD = (1e9 / solUsd) lamports
  if (safety.category === 'usd_stable') {
    const solUsdCents = BigInt(Math.max(1, Math.round((options.solUsd ?? DEFAULT_SOL_USD) * 100)))
    return (atoms * 100_000n * num) / (solUsdCents * den)
  }

  // Root toroSOL (9 decimals): 1 atom = torosolNavSol lamports
  if (safety.category === 'torosol') {
    const navBps = BigInt(Math.max(10_000, Math.round((options.torosolNavSol ?? 2.15) * 10_000)))
    return (atoms * navBps * num) / (10_000n * den)
  }

  // Root WSOL, canonical bluechip SOL LSTs, or verified canonical StakePool LaunchedLst (9 decimals, >= 1.0 SOL)
  if (
    safety.category === 'sol' ||
    safety.category === 'sol_lst' ||
    safety.category === 'canonical_launched_lst'
  ) {
    return (atoms * num) / den
  }

  // Major BTC/ETH (8 decimals) or extra-whitelisted mints require explicit lamportsPerAtomByMint oracle
  return 0n
}

export function planProfitableCranks(
  state: DiscoveredProtocolState,
  options: PlannerOptions,
): PlannedCrankAction[] {
  const txFee = options.estimatedTxFeeLamports ?? 5_000n
  const minProfit = options.minProfitLamports ?? 10_000n
  const allowWlMaintenance = options.allowWlMaintenanceCranks ?? false
  const enableV21 = options.enableV21Extensions ?? true
  const feeLeverMinInterval = options.feeLeverMinIntervalSecs ?? DEFAULT_FEE_LEVER_MIN_INTERVAL_SECS
  const feeLeverMaintMinInterval =
    options.feeLeverMaintenanceMinIntervalSecs ?? DEFAULT_FEE_LEVER_MAINTENANCE_MIN_INTERVAL_SECS
  const maxAuctionSpend = options.maxAuctionTorosolSpend ?? DEFAULT_MAX_AUCTION_TOROSOL_SPEND
  const keeperTorosolBal =
    options.keeperTorosolBalance ?? state.keeperTokenBalances?.get(TOROSOL_MINT.toBase58()) ?? 0n

  const memberMintMap = buildMemberMintMap(state)
  const actions: PlannedCrankAction[] = []

  const keeperTorosolAta = getAssociatedTokenAddressSync(
    TOROSOL_MINT,
    options.keeper,
    false,
    TOKEN_2022_PROGRAM_ID,
  )

  const valLamports = (atoms: bigint, mint: PublicKey): bigint => valueAtomsInLamports(atoms, mint, state, options)
  const worthSoFar = (atoms: bigint, mint: PublicKey): string =>
    options.valueLamports?.(atoms, mint) === null ? 'nobody can tell what it is worth' : `${valLamports(atoms, mint)} lamports so far`
  const safetyFor = (mint: PublicKey) => checkUnderlyingSafety(mint, state, { extraWhitelist: options.extraWhitelist })

  const twapSpacingElapsed = (
    lastTs: bigint | undefined,
    minObsSpacingSecs: number | undefined,
    isMaintenanceCrank = false,
  ): boolean => {
    const floorInterval = isMaintenanceCrank ? Number(feeLeverMaintMinInterval) : Number(feeLeverMinInterval)
    const spacing = BigInt(Math.max(floorInterval, minObsSpacingSecs ?? 0))
    if (lastTs === undefined || lastTs === 0n) return true
    return state.unixTimestamp >= lastTs + spacing
  }

  const pairByAssetMint = new Map<string, DecodedManagedPair>()
  for (const p of state.managedPairs) pairByAssetMint.set(p.assetMint.toBase58(), p)

  const lstByMint = new Map<string, DecodedLaunchedLst>()
  for (const l of state.launchedLsts) lstByMint.set(l.mint.toBase58(), l)

  const wrapByMint = new Map<string, DecodedWrapVault>()
  for (const v of state.wrapVaults) wrapByMint.set(v.wrappedMint.toBase58(), v)

  // ---------------------------------------------------------------------------
  // A. LaunchedLst Cranks (disc 2 harvest+burn, disc 50 epoch, disc 5 fee lever)
  // ---------------------------------------------------------------------------
  const tipBpsGlobal = BigInt(Math.min(state.protocolConfig?.crankTipBps ?? 100, MAX_CRANK_TIP_BPS))
  for (const lst of state.launchedLsts) {
    const safety = safetyFor(lst.mint)
    if (!safety.safeForZeroCapitalCrank) continue

    const matchingPair = pairByAssetMint.get(lst.mint.toBase58())
    const lstFeeAta = getAssociatedTokenAddressSync(lst.mint, lst.address, true, TOKEN_2022_PROGRAM_ID)
    const feeBalance = state.tokenBalances.get(lstFeeAta.toBase58())?.amount ?? 0n
    const mgrFeeEntry = !lst.managerFeeAccount.equals(lstFeeAta)
      ? state.tokenBalances.get(lst.managerFeeAccount.toBase58())
      : undefined
    const mgrFeeBal = mgrFeeEntry && mgrFeeEntry.owner.equals(lst.address) ? mgrFeeEntry.amount : 0n
    const withheldSummary = state.withheldByMint?.get(lst.mint.toBase58())
    const maxSources = enableV21 && matchingPair ? MAX_WITHHELD_ACCOUNTS_PER_TX - 1 : MAX_WITHHELD_ACCOUNTS_PER_TX
    const harvestSources = (withheldSummary?.sourceAccounts ?? [])
      .slice(0, maxSources)
      .map((s) => s.address)
    const harvestSourcesTotal = (withheldSummary?.sourceAccounts ?? [])
      .slice(0, maxSources)
      .reduce((acc, s) => acc + s.withheldAmount, 0n)
    const t22Harvestable = feeBalance + (withheldSummary?.mintWithheld ?? 0n) + harvestSourcesTotal
    const totalHarvestable = t22Harvestable + mgrFeeBal

    const keeperLstAta = getAssociatedTokenAddressSync(lst.mint, options.keeper, false, TOKEN_2022_PROGRAM_ID)
    const cooldownElapsed =
      lst.lastHarvestTs === 0n || state.unixTimestamp - lst.lastHarvestTs >= BigInt(lst.minCrankCooldownSecs)

    // A1. disc 2 crank_harvest_and_burn (T22 withheld + v2.2 PDA-owned manager_fee_account SolDeposit burn)
    const harvestReady =
      totalHarvestable > 0n &&
      cooldownElapsed &&
      (options.valueLamports !== undefined ||
        t22Harvestable >= lst.minHarvestThreshold ||
        (mgrFeeBal > 0n && allowWlMaintenance && safety.whitelisted))
    if (harvestReady) {
      const harvestableValueLamports = valLamports(totalHarvestable, lst.mint)
      const bountyAtoms = t22Harvestable >= lst.minHarvestThreshold ? (t22Harvestable * tipBpsGlobal) / 10_000n : 0n
      const bountyLamports = valLamports(bountyAtoms, lst.mint)
      const prof = evaluateProfitability(bountyLamports, txFee, minProfit)
      const wlMaintenanceOk =
        allowWlMaintenance && safety.whitelisted && harvestableValueLamports >= txFee * 10n
      if (prof.profitable || wlMaintenanceOk) {
        const useV21Tail = enableV21 && Boolean(matchingPair)
        const primaryIx = buildCrankHarvestAndBurnIx({
          cranker: options.keeper,
          launchedLst: lst,
          crankerLstAta: keeperLstAta,
          withheldSourceAccounts: harvestSources,
          managedPair: useV21Tail ? matchingPair?.address : undefined,
          programId: state.programId,
        })
        const v20Fallback = useV21Tail
          ? [
              buildCrankHarvestAndBurnIx({
                cranker: options.keeper,
                launchedLst: lst,
                crankerLstAta: keeperLstAta,
                withheldSourceAccounts: harvestSources,
                programId: state.programId,
              }),
            ]
          : undefined
        const mgrSuffix = mgrFeeBal > 0n ? ` +${mgrFeeBal} SolDeposit mgrFee` : ''
        actions.push({
          kind: 'crank_harvest_and_burn',
          targetAccount: lst.address,
          description: `Harvest & burn ${totalHarvestable} LST fee atoms (${harvestSources.length} T22 sources${mgrSuffix}${useV21Tail ? ' +v2.1 ManagedPair' : ''}) -> 60/40 + burnt-toroSOL`,
          instructions: [primaryIx],
          v20FallbackInstructions: v20Fallback,
          profitability: prof,
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
          requiredKeeperAtas: [{ ata: keeperLstAta, mint: lst.mint, tokenProgram: TOKEN_2022_PROGRAM_ID }],
          isMaintenance: !prof.profitable,
          harvestableValueLamports,
          collects: {
            mint: lst.mint,
            withheldIn: harvestSources,
            balancesOf: [lstFeeAta, ...(mgrFeeEntry?.owner.equals(lst.address) ? [lst.managerFeeAccount] : [])],
          },
        })
      } else {
        options.onWait?.({ kind: 'crank_harvest_and_burn', targetAccount: lst.address, reason: worthSoFar(totalHarvestable, lst.mint) })
      }
    }

    // A2. disc 50 crank_epoch_stake_pool (epoch rollover OR post-burn StakePool supply-drift resync)
    const spState = state.stakePoolStates?.get(lst.stakePool.toBase58())
    const spAlreadyCurrent =
      spState?.lastUpdateEpoch !== undefined && spState.lastUpdateEpoch >= BigInt(state.epoch)
    const mintSupply = withheldSummary?.supply ?? 0n
    const hasSupplyDrift =
      spState !== undefined &&
      spAlreadyCurrent &&
      mintSupply > 0n &&
      spState.poolTokenSupply > mintSupply + 10_000n
    const needsEpochRollover = !spAlreadyCurrent && BigInt(state.epoch) > lst.lastEpochCranked
    if (
      (needsEpochRollover && (feeBalance > 0n || (allowWlMaintenance && safety.whitelisted))) ||
      (hasSupplyDrift && allowWlMaintenance && safety.whitelisted)
    ) {
      const epochBountyAtoms = needsEpochRollover ? (feeBalance * tipBpsGlobal) / 10_000n : 0n
      const epochBountyLamports = valLamports(epochBountyAtoms, lst.mint)
      const prof = evaluateProfitability(epochBountyLamports, txFee, minProfit)
      if (prof.profitable || (allowWlMaintenance && safety.whitelisted)) {
        const desc = hasSupplyDrift
          ? `Resync StakePool supply drift (${spState!.poolTokenSupply} -> ${mintSupply}, ep=${state.epoch})`
          : `Crank StakePool epoch ${state.epoch} (last=${lst.lastEpochCranked})`
        actions.push({
          kind: 'crank_epoch_stake_pool',
          targetAccount: lst.address,
          description: desc,
          instructions: [
            buildCrankEpochStakePoolIx({
              cranker: options.keeper,
              launchedLst: lst,
              crankerLstAta: keeperLstAta,
              programId: state.programId,
            }),
          ],
          profitability: prof,
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
          requiredKeeperAtas: [{ ata: keeperLstAta, mint: lst.mint, tokenProgram: TOKEN_2022_PROGRAM_ID }],
          isMaintenance: !prof.profitable,
        })
      }
    }

    // A3. P1-3 disc 5 crank_lst_fee_lever (AutoTwap/Hybrid TWAP obs + T22 fee + v2.2 realtime StakePool SetFee)
    // Enforces 30m maintenance cadence (`isMaintenanceCrank=true`) AND skips whenever a scheduled T22 fee
    // is pending activation (`epoch < newerEpoch`, e.g. Epoch 1104) so SetTransferFee never pushes
    // `newer_epoch` forward to `epoch + 2` and starves activation!
    const lstLeverMode = lst.transferFeeLeverMode ?? FEE_LEVER_MODE_CREATOR_SET
    if (
      allowWlMaintenance &&
      safety.whitelisted &&
      lstLeverMode !== FEE_LEVER_MODE_CREATOR_SET &&
      (options.leversDuringPendingFeeChange || !isT22ActivationPending(withheldSummary?.newerEpoch, state.epoch)) &&
      twapSpacingElapsed(lst.twapLastCrankTs, lst.twapMinObsSpacingSecs, true)
    ) {
      const pdaManagesPool =
        ((lst.poolFeeFlags ?? 0) & POOL_FEE_FLAG_PDA_MANAGER) !== 0 ||
        Boolean(spState?.manager?.equals(lst.address))
      const useV22PoolFees = enableV21 && pdaManagesPool
      // v2.3 pinned-pool oracle: only pass the spot Whirlpool together with its verified ManagedPair PDA
      // (`launchedLst.managedPairPda`) and only when it meets MIN_ORACLE_WHIRLPOOL_LIQUIDITY; otherwise fall
      // back cleanly to the StakePool NAV floor spot (no trailing Whirlpool) so v2.3 never reverts InvalidPool.
      const pinnedSpotWp = matchingPair ? state.whirlpools.get(matchingPair.whirlpool.toBase58()) : undefined
      const usePinnedSpot = Boolean(
        matchingPair &&
          matchingPair.address.equals(lst.managedPairPda) &&
          pinnedSpotWp &&
          pinnedSpotWp.liquidity >= MIN_ORACLE_WHIRLPOOL_LIQUIDITY,
      )
      const spotWhirlpool = usePinnedSpot ? matchingPair!.whirlpool : undefined
      const spotManagedPair = usePinnedSpot ? matchingPair!.address : undefined
      const primaryLeverIx = buildCrankLstFeeLeverIx({
        cranker: options.keeper,
        launchedLst: lst,
        optionalSpotWhirlpool: spotWhirlpool,
        managedPair: spotManagedPair,
        enableStakePoolSetFee: useV22PoolFees,
        programId: state.programId,
      })
      const v20LeverFallback = useV22PoolFees
        ? [
            buildCrankLstFeeLeverIx({
              cranker: options.keeper,
              launchedLst: lst,
              optionalSpotWhirlpool: spotWhirlpool,
              managedPair: spotManagedPair,
              enableStakePoolSetFee: false,
              programId: state.programId,
            }),
          ]
        : undefined
      actions.push({
        kind: 'crank_lst_fee_lever',
        targetAccount: lst.address,
        description: `crank_lst_fee_lever on LaunchedLst (${lst.mint.toBase58().slice(0, 6)}.., mode=${lstLeverMode}${useV22PoolFees ? ', +v2.2 SetFee' : ''})`,
        instructions: [primaryLeverIx],
        v20FallbackInstructions: v20LeverFallback,
        profitability: evaluateProfitability(0n, txFee, minProfit),
        whitelisted: safety.whitelisted,
        rootUnderlying: safety.rootUnderlying,
        safetyReason: safety.reason,
        isMaintenance: true,
      })
    }
  }

  // ---------------------------------------------------------------------------
  // B. WrapVault Cranks (disc 13 harvest+burn, disc 14 wSOL flush,
  //    disc 15 Dutch auction -> burnt-toroSOL, disc 16 wrap fee levers)
  // ---------------------------------------------------------------------------
  for (const vault of state.wrapVaults) {
    const safety = safetyFor(vault.wrappedMint)
    if (!safety.safeForZeroCapitalCrank) continue

    const matchingPair = pairByAssetMint.get(vault.wrappedMint.toBase58())
    const feeVaultBal = state.tokenBalances.get(vault.feeVault.toBase58())?.amount ?? 0n
    const treasuryBal = state.tokenBalances.get(vault.protocolFeeTreasury.toBase58())?.amount ?? 0n
    const withheldSummary = state.withheldByMint?.get(vault.wrappedMint.toBase58())
    const maxSources = enableV21 && matchingPair ? MAX_WITHHELD_ACCOUNTS_PER_TX - 2 : MAX_WITHHELD_ACCOUNTS_PER_TX
    const harvestSources = (withheldSummary?.sourceAccounts ?? [])
      .slice(0, maxSources)
      .map((s) => s.address)
    const harvestSourcesTotal = (withheldSummary?.sourceAccounts ?? [])
      .slice(0, maxSources)
      .reduce((acc, s) => acc + s.withheldAmount, 0n)
    const totalHarvestable = feeVaultBal + (withheldSummary?.mintWithheld ?? 0n) + harvestSourcesTotal

    const keeperWrappedAta = getAssociatedTokenAddressSync(
      vault.wrappedMint,
      options.keeper,
      false,
      TOKEN_2022_PROGRAM_ID,
    )

    // B1. disc 13 wrap_crank_harvest_and_burn (with v2.1 trailing [managedPair, pairAssetAta] + v2.0 fallback)
    if ((options.valueLamports !== undefined || totalHarvestable >= vault.minHarvestThreshold) && totalHarvestable > 0n) {
      const harvestableValueLamports = valLamports(totalHarvestable, vault.wrappedMint)
      const bountyAtoms =
        vault.crankTipBps > 0
          ? (totalHarvestable * BigInt(Math.min(vault.crankTipBps, MAX_CRANK_TIP_BPS))) / 10_000n
          : 0n
      const bountyLamports = valLamports(bountyAtoms, vault.wrappedMint)
      const prof = evaluateProfitability(bountyLamports, txFee, minProfit)
      const wlMaintenanceOk =
        allowWlMaintenance && safety.whitelisted && harvestableValueLamports >= txFee * 10n
      if (prof.profitable || wlMaintenanceOk) {
        const useV21Tail = enableV21 && Boolean(matchingPair)
        const primaryIx = buildWrapCrankHarvestAndBurnIx({
          cranker: options.keeper,
          wrapVault: vault,
          crankerWrappedAta: keeperWrappedAta,
          withheldSourceAccounts: harvestSources,
          managedPair: useV21Tail ? matchingPair?.address : undefined,
          managedPairWrappedAta: useV21Tail ? matchingPair?.pairAssetAta : undefined,
          programId: state.programId,
        })
        const v20Fallback = useV21Tail
          ? [
              buildWrapCrankHarvestAndBurnIx({
                cranker: options.keeper,
                wrapVault: vault,
                crankerWrappedAta: keeperWrappedAta,
                withheldSourceAccounts: harvestSources,
                programId: state.programId,
              }),
            ]
          : undefined
        actions.push({
          kind: 'wrap_crank_harvest_and_burn',
          targetAccount: vault.address,
          description: `WrapVault(d=${vault.wrapDepth}) harvest+burn ${totalHarvestable} atoms (${harvestSources.length} T22 sources${useV21Tail ? ' +v2.1 60/40' : ''})`,
          instructions: [primaryIx],
          v20FallbackInstructions: v20Fallback,
          profitability: prof,
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
          requiredKeeperAtas: [{ ata: keeperWrappedAta, mint: vault.wrappedMint, tokenProgram: TOKEN_2022_PROGRAM_ID }],
          isMaintenance: !prof.profitable,
          harvestableValueLamports,
          collects: { mint: vault.wrappedMint, withheldIn: harvestSources, balancesOf: [vault.feeVault] },
        })
      } else {
        options.onWait?.({ kind: 'wrap_crank_harvest_and_burn', targetAccount: vault.address, reason: worthSoFar(totalHarvestable, vault.wrappedMint) })
      }
    }

    // B2. disc 14 flush_wsol_protocol_fees (wSOL treasury -> burnt-toroSOL sink; pays 0 caller bounty on-chain!)
    if (
      vault.unwrappedMint.equals(WSOL_MINT) &&
      treasuryBal >= MIN_SINK_BURN_LAMPORTS &&
      allowWlMaintenance &&
      safety.whitelisted
    ) {
      const prof = evaluateProfitability(0n, txFee, minProfit)
      actions.push({
        kind: 'flush_wsol_protocol_fees',
        targetAccount: vault.address,
        description: `Flush ${treasuryBal} lamports wSOL treasury -> burnt-toroSOL sink`,
        instructions: [
          buildFlushWsolProtocolFeesIx({
            cranker: options.keeper,
            wrapVault: vault,
            minTorosolBurned: 1n,
            programId: state.programId,
          }),
        ],
        profitability: prof,
        whitelisted: safety.whitelisted,
        rootUnderlying: safety.rootUnderlying,
        safetyReason: safety.reason,
        isMaintenance: true,
        harvestableValueLamports: treasuryBal,
      })
    }

    // B3. P1-1 disc 15 buy_protocol_fees_with_torosol (Dutch auction clearing non-wSOL protocol treasury -> burnt-toroSOL!)
    // Strictly +EV only (never runs as maintenance because it spends keeper toroSOL) & strictly explicit WL!
    if (
      safety.whitelisted &&
      !vault.unwrappedMint.equals(WSOL_MINT) &&
      !vault.unwrappedMint.equals(TOROSOL_MINT) &&
      treasuryBal > 0n &&
      vault.auctionMinTorosolBid > 0n &&
      vault.auctionDurationSecs > 0n
    ) {
      const requiredTorosol = computeWrapDutchAuctionPrice(vault, state.unixTimestamp)
      if (requiredTorosol > 0n && requiredTorosol <= maxAuctionSpend && keeperTorosolBal >= requiredTorosol) {
        const treasuryValueLamports = valLamports(treasuryBal, vault.unwrappedMint)
        const torosolCostLamports = valLamports(requiredTorosol, TOROSOL_MINT)
        const grossMarginLamports =
          treasuryValueLamports > torosolCostLamports ? treasuryValueLamports - torosolCostLamports : 0n
        const prof = evaluateProfitability(grossMarginLamports, txFee, minProfit)
        if (prof.profitable) {
          const buyerUnwrappedAta = getAssociatedTokenAddressSync(
            vault.unwrappedMint,
            options.keeper,
            false,
            vault.unwrappedTokenProgram,
          )
          // Epoch-1104-safe dynamic minTokensOut using exact ceiling T22 transfer fee + 50bp cushion
          const unwrappedKey = vault.unwrappedMint.toBase58()
          const unwrappedActiveFeeBps =
            state.mintSafety?.get(unwrappedKey)?.activeFeeBps ??
            state.withheldByMint?.get(unwrappedKey)?.activeFeeBps ??
            state.withheldByMint?.get(unwrappedKey)?.transferFeeBps ??
            0
          const minTokensOut = computeAuctionMinTokensOut(treasuryBal, unwrappedActiveFeeBps)
          actions.push({
            kind: 'buy_protocol_fees_with_torosol',
            targetAccount: vault.address,
            description: `Dutch auction buy ${treasuryBal} ${safety.symbol} treasury atoms for ${requiredTorosol} burnt-toroSOL atoms`,
            instructions: [
              buildBuyProtocolFeesWithToroSolIx({
                buyer: options.keeper,
                wrapVault: vault,
                buyerUnwrappedAta,
                buyerTorosolAta: keeperTorosolAta,
                maxTorosolIn: requiredTorosol,
                minTokensOut,
                programId: state.programId,
              }),
            ],
            profitability: prof,
            whitelisted: safety.whitelisted,
            rootUnderlying: safety.rootUnderlying,
            safetyReason: safety.reason,
            requiredKeeperAtas: [
              { ata: buyerUnwrappedAta, mint: vault.unwrappedMint, tokenProgram: vault.unwrappedTokenProgram },
              { ata: keeperTorosolAta, mint: TOROSOL_MINT, tokenProgram: TOKEN_2022_PROGRAM_ID },
            ],
            harvestableValueLamports: treasuryValueLamports,
          })
        }
      }
    }

    // B4. P1-3 disc 16 crank_wrap_fee_levers (TWAP ring + transfer/unwrap/referral fee levers)
    // Skip whenever a scheduled T22 fee is pending activation (`epoch < newerEpoch`, e.g. Epoch 1104)
    // so upstream Token-2022 SetTransferFee cannot overwrite `newer_epoch = epoch + 2` and starve activation.
    const anyWrapLeverAuto =
      (vault.transferFeeLeverMode ?? FEE_LEVER_MODE_CREATOR_SET) !== FEE_LEVER_MODE_CREATOR_SET ||
      (vault.unwrapFeeLeverMode ?? FEE_LEVER_MODE_CREATOR_SET) !== FEE_LEVER_MODE_CREATOR_SET ||
      (vault.referralFeeLeverMode ?? FEE_LEVER_MODE_CREATOR_SET) !== FEE_LEVER_MODE_CREATOR_SET
    if (
      anyWrapLeverAuto &&
      (options.leversDuringPendingFeeChange || !isT22ActivationPending(withheldSummary?.newerEpoch, state.epoch)) &&
      twapSpacingElapsed(vault.twapLastCrankTs, vault.twapMinObsSpacingSecs, false)
    ) {
      // On-chain wrap.rs:114,3782-3784 pays FEE_LEVER_CRANK_BOUNTY_BPS = 25bp when fee_vault >= min_harvest_threshold
      const bountyAtoms =
        feeVaultBal > 0n && feeVaultBal >= vault.minHarvestThreshold ? (feeVaultBal * 25n) / 10_000n : 0n
      const prof = evaluateProfitability(valLamports(bountyAtoms, vault.wrappedMint), txFee, minProfit)
      const maintDue =
        allowWlMaintenance &&
        safety.whitelisted &&
        twapSpacingElapsed(vault.twapLastCrankTs, vault.twapMinObsSpacingSecs, true)
      if (prof.profitable || maintDue) {
        actions.push({
          kind: 'crank_wrap_fee_levers',
          targetAccount: vault.address,
          description: `crank_wrap_fee_levers on WrapVault(d=${vault.wrapDepth}, ${vault.wrappedMint.toBase58().slice(0, 6)}..)`,
          instructions: [
            buildCrankWrapFeeLeversIx({
              cranker: options.keeper,
              wrapVault: vault,
              // In maintenance mode, pass vault.feeVault to waive keeper tip so $0 ATA rent is ever needed
              crankerWrappedAta: prof.profitable ? keeperWrappedAta : vault.feeVault,
              programId: state.programId,
            }),
          ],
          profitability: prof,
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
          requiredKeeperAtas: prof.profitable
            ? [{ ata: keeperWrappedAta, mint: vault.wrappedMint, tokenProgram: TOKEN_2022_PROGRAM_ID }]
            : undefined,
          isMaintenance: !prof.profitable,
        })
      }
    }
  }

  // ---------------------------------------------------------------------------
  // C. ManagedPair Cranks (disc 21 60/40, disc 22 rebalance_range,
  //    disc 23 recenter_to_floor, disc 24 crank_adaptive_fee,
  //    disc 28 flush_protocol_sink, disc 29 rebalance_inventory,
  //    disc 30 handle_graph 50/50 Width+Depth, disc 31 collect_graph_edge_fees)
  // ---------------------------------------------------------------------------
  for (const pair of state.managedPairs) {
    const safety = safetyFor(pair.assetMint)
    if (!safety.safeForZeroCapitalCrank) continue

    const wp = state.whirlpools.get(pair.whirlpool.toBase58())
    const pos = state.positions?.get(pair.position.toBase58())
    const backingLst = lstByMint.get(pair.assetMint.toBase58())
    const backingVault = wrapByMint.get(pair.assetMint.toBase58())
    const keeperAssetAta = getAssociatedTokenAddressSync(
      pair.assetMint,
      options.keeper,
      false,
      TOKEN_2022_PROGRAM_ID,
    )

    // C1. disc 21 crank_60_40 (uses live estimated uncollected Orca LP fees + pendingSlotRef + v2.1 stranded recovery)
    const liveFeeA = pos ? (pos.estimatedFeeA ?? pos.feeOwedA) : 0n
    const liveFeeB = pos ? (pos.estimatedFeeB ?? pos.feeOwedB) : 0n
    const lpFeeAsset = pair.torosolIsA ? liveFeeB : liveFeeA
    const lpFeeToro = pair.torosolIsA ? liveFeeA : liveFeeB

    const pairAssetBal = state.tokenBalances.get(pair.pairAssetAta.toBase58())?.amount ?? 0n
    const pairToroBal = state.tokenBalances.get(pair.pairTorosolAta.toBase58())?.amount ?? 0n
    const reservedAsset =
      pair.pendingProtocolSinkAsset + pair.pendingSlotRefAsset + pair.keeperBountyPoolAsset
    const reservedToro = pair.pendingSlotRefTorosol + pair.keeperBountyPoolTorosol
    const strandedAsset =
      pairAssetBal > reservedAsset + pair.pendingAddLiqAsset
        ? pairAssetBal - reservedAsset - pair.pendingAddLiqAsset
        : 0n
    const strandedToro =
      pairToroBal > reservedToro + pair.pendingAddLiqTorosol
        ? pairToroBal - reservedToro - pair.pendingAddLiqTorosol
        : 0n

    const v20Pending = pair.pendingSlotRefAsset + pair.pendingSlotRefTorosol + lpFeeAsset + lpFeeToro
    const harvestableAsset = pair.pendingSlotRefAsset + lpFeeAsset + (enableV21 ? strandedAsset : 0n)
    const harvestableToro = pair.pendingSlotRefTorosol + lpFeeToro + (enableV21 ? strandedToro : 0n)
    const totalPending = harvestableAsset + harvestableToro

    if (totalPending >= pair.minHarvestThreshold && totalPending > 0n) {
      const harvestableValueLamports =
        valLamports(harvestableAsset, pair.assetMint) + valLamports(harvestableToro, TOROSOL_MINT)
      const tipBps = BigInt(Math.min(pair.crankTipBps, MAX_CRANK_TIP_BPS))
      const expectedBounty = (harvestableValueLamports * tipBps) / 10_000n
      const prof = evaluateProfitability(expectedBounty, txFee, minProfit)
      // In WL maintenance mode, only spend txFee when unlocked protocol value >= 2x txFee (never burn gas on dust)
      const wlMaintenanceOk = allowWlMaintenance && safety.whitelisted && harvestableValueLamports >= txFee * 2n
      if (prof.profitable || wlMaintenanceOk) {
        const backingAuthority = pair.pairKind === 0 ? backingLst?.address : backingVault?.address
        const useV21Backing = enableV21 && Boolean(backingAuthority)
        const primaryIx = buildCrank6040Ix({
          caller: options.keeper,
          pair,
          callerTipAssetAta: keeperAssetAta,
          callerTipTorosolAta: keeperTorosolAta,
          harvestWithheldMint: useV21Backing,
          collectLpFees: true,
          backingAuthority: useV21Backing ? backingAuthority : undefined,
          programId: state.programId,
        })
        // Only fall back to v2.0 crank_60_40 when non-stranded fees alone meet threshold (avoid empty v2.0 no-op!)
        const v20Fallback =
          useV21Backing && v20Pending >= pair.minHarvestThreshold
            ? [
                buildCrank6040Ix({
                  caller: options.keeper,
                  pair,
                  callerTipAssetAta: keeperAssetAta,
                  callerTipTorosolAta: keeperTorosolAta,
                  harvestWithheldMint: false,
                  collectLpFees: true,
                  programId: state.programId,
                }),
              ]
            : undefined
        actions.push({
          kind: 'crank_60_40',
          targetAccount: pair.address,
          description: `crank_60_40 on ManagedPair (${pair.assetMint.toBase58().slice(0, 6)}../toroSOL, lpFees=${lpFeeAsset + lpFeeToro}, stranded=${strandedAsset + strandedToro})`,
          instructions: [primaryIx],
          v20FallbackInstructions: v20Fallback,
          profitability: prof,
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
          requiredKeeperAtas: [
            { ata: keeperAssetAta, mint: pair.assetMint, tokenProgram: TOKEN_2022_PROGRAM_ID },
            { ata: keeperTorosolAta, mint: TOROSOL_MINT, tokenProgram: TOKEN_2022_PROGRAM_ID },
          ],
          isMaintenance: !prof.profitable,
          harvestableValueLamports,
        })
      }
    }

    // Shared OOR & Spot-vs-TWAP deviation evaluation (mirrors liq_manager::verify_spot_vs_twap_guard!)
    const isOor = Boolean(wp && (wp.tickCurrentIndex < pair.tickLower || wp.tickCurrentIndex >= pair.tickUpper))
    const twapRefPriceX64 = computePairTwapReferencePriceX64(pair)
    const twapDevBps =
      wp && twapRefPriceX64 !== null ? computeSqrtPriceDeltaBps(twapRefPriceX64, wp.sqrtPrice) : null
    const twapGuardBlocked =
      twapDevBps !== null && pair.maxSpotTwapDevBps > 0 && twapDevBps > pair.maxSpotTwapDevBps
    const needsTwapWarm =
      Boolean(wp) &&
      (twapGuardBlocked || (typeof pair.twapCount === 'number' && pair.twapCount < 3))

    // C2. disc 24 crank_adaptive_fee (P3-4: never starved on keeperBountyPoolTorosol === 0 for WL pairs)
    // liq_manager::handle_crank_adaptive_fee ALWAYS records fresh twap_ring obs + updates last_floor_tick
    // even when PAIR_FLAG_HAS_FEE_AUTHORITY is unset, so emit without fee-auth whenever TWAP needs warming!
    // Once count >= 3 and twapLastPriceX64 already matches live spot (Step 1 stamped), wait full
    // twapWindowSecs before Step 2 so zero redundant mid-window warmup txs burn gas.
    const hasFeeAuth = (pair.flags & PAIR_FLAG_HAS_FEE_AUTHORITY) !== 0
    const lastPriceMatchesSpot =
      wp !== undefined &&
      pair.twapLastPriceX64 !== undefined &&
      pair.twapLastPriceX64 > 0n &&
      pair.maxSpotTwapDevBps > 0 &&
      computeSqrtPriceDeltaBps(pair.twapLastPriceX64, wp.sqrtPrice) <= pair.maxSpotTwapDevBps
    const effectiveTwapSpacing =
      twapGuardBlocked && (pair.twapCount ?? 0) >= 3 && lastPriceMatchesSpot && (pair.twapWindowSecs ?? 0n) > 15n
        ? pair.twapWindowSecs!
        : 15n
    const twapSpacingReady =
      state.unixTimestamp - pair.twapLastTimestamp >= effectiveTwapSpacing &&
      BigInt(state.slot) > pair.twapLastSlot
    const feeAuthDiverged =
      hasFeeAuth &&
      wp !== undefined &&
      Math.abs(wp.tickCurrentIndex - pair.lastFloorTick) >= Math.max(pair.hysteresisTicks, pair.tickSpacing)
    if (wp && twapSpacingReady && (needsTwapWarm || feeAuthDiverged)) {
      // On-chain disc 24 crank_adaptive_fee (liq_manager.rs:4931) pays 0 caller bounty -> strictly operator maintenance!
      if (allowWlMaintenance && safety.whitelisted) {
        const prof = evaluateProfitability(0n, txFee, minProfit)
        const warmSuffix = needsTwapWarm
          ? `, twapWarm:dev=${twapDevBps ?? 'cold'}bp/${pair.maxSpotTwapDevBps}bp,count=${pair.twapCount ?? '?'}`
          : ''
        actions.push({
          kind: 'crank_adaptive_fee',
          targetAccount: pair.address,
          description: `crank_adaptive_fee on ManagedPair (spotTick=${wp.tickCurrentIndex}, floorTick=${pair.lastFloorTick}${warmSuffix})`,
          instructions: [
            buildCrankAdaptiveFeeIx({
              caller: options.keeper,
              pair,
              wrappedEscrow: backingVault?.escrow,
              wrappedUnderlyingMint: backingVault?.unwrappedMint,
              programId: state.programId,
            }),
          ],
          profitability: prof,
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
          isMaintenance: true,
          warmsAverage: needsTwapWarm,
        })
      }
    }

    // Shared reference price & active T22 fees for exact slippage quoting, recenter feasibility & dust checks
    const pairRefSp =
      twapRefPriceX64 !== null && twapRefPriceX64 > 0n
        ? twapRefPriceX64
        : wp && wp.sqrtPrice > 0n
          ? wp.sqrtPrice
          : 1n << 64n
    const assetKey = pair.assetMint.toBase58()
    const toroKey = TOROSOL_MINT.toBase58()
    const assetWh = state.withheldByMint?.get(assetKey)
    const assetMs = state.mintSafety?.get(assetKey)
    const assetFeeBps =
      assetWh?.activeFeeBps ?? assetMs?.activeFeeBps ?? assetWh?.transferFeeBps ?? backingLst?.transferFeeBps ?? 0
    const assetMaxFee = assetWh?.activeMaxFee ?? assetMs?.activeMaxFee ?? U64_MAX
    const toroWh = state.withheldByMint?.get(toroKey)
    const toroMs = state.mintSafety?.get(toroKey)
    const toroFeeBps = toroWh?.activeFeeBps ?? toroMs?.activeFeeBps ?? toroWh?.transferFeeBps ?? 200
    const toroMaxFee = toroWh?.activeMaxFee ?? toroMs?.activeMaxFee ?? U64_MAX

    // C3. disc 22 rebalance_range & P1-4 disc 23 recenter_to_floor (pays 0 caller bounty on-chain -> operator maintenance!)
    // Skip cleanly while spot diverges > maxSpotTwapDevBps so C2 crank_adaptive_fee warms TWAP first (0 Custom:6032 quarantine!)
    let effectiveTickLower = pair.tickLower
    let effectiveTickUpper = pair.tickUpper
    const rebalanceSlotReady = BigInt(state.slot) >= pair.lastRebalanceSlot + pair.minRebalanceSlots
    const rebalanceTsReady = state.unixTimestamp >= pair.lastRebalanceTs + pair.minCrankCooldownSecs
    if (wp && isOor && rebalanceSlotReady && rebalanceTsReady && !twapGuardBlocked) {
      if (allowWlMaintenance && safety.whitelisted) {
        const prof = evaluateProfitability(0n, txFee, minProfit)
        // The program anchors on its price average, not on the live spot (verify_spot_vs_twap_guard).
        const anchorTick = (twapRefPriceX64 !== null ? sqrtPriceX64ToTick(twapRefPriceX64) : null) ?? wp.tickCurrentIndex
        const liveFloorTick = resolveLiveFloorTick(pair, state, anchorTick)
        const { newTickLower, newTickUpper } = computeFloorAnchoredRangeTicks(pair, anchorTick, liveFloorTick)
        // Skip pure no-op recenter/rebalance when the computed floor-anchored target range is
        // identical to the current on-chain position range (e.g. OOR spot above hard-bound floor).
        // Also pre-check single-sided OOR -> straddling redeposit feasibility (liq_manager.rs:5021-5030):
        // when the old position holds 0 of one side and the new target range strictly requires that side,
        // non-reserved PDA balance after T22 fee must be > 0 or on-chain returns Custom:6003 (ZeroOutput).
        const hasAssetBal = state.tokenBalances.has(pair.pairAssetAta.toBase58())
        const hasToroBal = state.tokenBalances.has(pair.pairTorosolAta.toBase58())
        const unreservedAsset = pairAssetBal > reservedAsset ? pairAssetBal - reservedAsset : 0n
        const unreservedToro = pairToroBal > reservedToro ? pairToroBal - reservedToro : 0n
        const netSideA = pair.torosolIsA
          ? netDepositCapAfterT22Fee(unreservedToro, toroFeeBps, toroMaxFee)
          : netDepositCapAfterT22Fee(unreservedAsset, assetFeeBps, assetMaxFee)
        const netSideB = pair.torosolIsA
          ? netDepositCapAfterT22Fee(unreservedAsset, assetFeeBps, assetMaxFee)
          : netDepositCapAfterT22Fee(unreservedToro, toroFeeBps, toroMaxFee)
        const hasSideABal = pair.torosolIsA ? hasToroBal : hasAssetBal
        const hasSideBBal = pair.torosolIsA ? hasAssetBal : hasToroBal
        const missingSideBBlocked =
          wp.tickCurrentIndex < pair.tickLower && wp.tickCurrentIndex > newTickLower && hasSideBBal && netSideB === 0n
        const missingSideABlocked =
          wp.tickCurrentIndex >= pair.tickUpper && wp.tickCurrentIndex < newTickUpper && hasSideABal && netSideA === 0n
        const recenterDepositFeasible = !missingSideBBlocked && !missingSideABlocked

        if ((newTickLower !== pair.tickLower || newTickUpper !== pair.tickUpper) && recenterDepositFeasible) {
          effectiveTickLower = newTickLower
          effectiveTickUpper = newTickUpper
          const oldMid = Math.floor((pair.tickLower + pair.tickUpper) / 2)
          const bandWidth = Math.max(pair.tickSpacing, pair.tickUpper - pair.tickLower)
          const isDeepDrift = Math.abs(wp.tickCurrentIndex - oldMid) > Math.max(bandWidth * 2, pair.hysteresisTicks * 4)
          // Default to disc 23 `recenter_to_floor` (immune to disc 22 T22 withdrawal CustodyViolation across 0..1000bp).
          const preferRecenter = options.preferRecenterToFloor ?? true
          const useRecenter = Boolean(
            preferRecenter || (pos !== undefined && pos.liquidity === 0n) || isDeepDrift,
          )

          if (useRecenter) {
            const newPosMintKp = Keypair.generate()
            actions.push({
              kind: 'recenter_to_floor',
              targetAccount: pair.address,
              description: `recenter_to_floor ManagedPair (tick=${wp.tickCurrentIndex} outside [${pair.tickLower},${pair.tickUpper}] -> [${newTickLower},${newTickUpper}])`,
              instructions: [
                buildRecenterToFloorIx({
                  funder: options.keeper,
                  newPositionMint: newPosMintKp.publicKey,
                  pair,
                  newTickLower,
                  newTickUpper,
                  metadataUpdateAuth: ORCA_NFT_UPDATE_AUTH,
                  wrappedEscrow: backingVault?.escrow,
                  wrappedUnderlyingMint: backingVault?.unwrappedMint,
                  programId: state.programId,
                }),
              ],
              extraSigners: [newPosMintKp],
              profitability: prof,
              whitelisted: safety.whitelisted,
              rootUnderlying: safety.rootUnderlying,
              safetyReason: safety.reason,
              isMaintenance: true,
              newTickRange: { lower: newTickLower, upper: newTickUpper },
            })
          } else {
            actions.push({
              kind: 'rebalance_range',
              targetAccount: pair.address,
              description: `rebalance_range ManagedPair (tick=${wp.tickCurrentIndex} outside [${pair.tickLower},${pair.tickUpper}] -> [${newTickLower},${newTickUpper}])`,
              instructions: [
                buildRebalanceRangeIx({
                  funder: options.keeper,
                  pair,
                  newTickLower,
                  newTickUpper,
                  wrappedEscrow: backingVault?.escrow,
                  wrappedUnderlyingMint: backingVault?.unwrappedMint,
                  programId: state.programId,
                }),
              ],
              profitability: prof,
              whitelisted: safety.whitelisted,
              rootUnderlying: safety.rootUnderlying,
              safetyReason: safety.reason,
              isMaintenance: true,
              newTickRange: { lower: newTickLower, upper: newTickUpper },
            })
          }
        }
      }
    }

    const poolSwapObstacle = (wp: DecodedOrcaWhirlpool, assetAtoms: bigint, allowanceBps: number): string | null =>
      swapObstacle({
        assetFeeBps,
        torosolFeeBps: toroFeeBps,
        poolFeeRate: wp.feeRate,
        liveSqrtPriceX64: wp.sqrtPrice,
        averageSqrtPriceX64: pairRefSp,
        torosolIsA: pair.torosolIsA,
        allowanceBps,
        // Rough prices cannot tell whether a pool is cheap, only exact ones can.
        lamportsGiven: options.valueLamports ? valLamports(assetAtoms, pair.assetMint) : 0n,
        lamportsFromPool: valLamports(computePdaFloorValueInTorosol(assetAtoms, 0n, wp.sqrtPrice, pair.torosolIsA), TOROSOL_MINT),
      })

    // C4. P1-4 disc 28 flush_protocol_sink (swaps pendingProtocolSinkAsset -> 100% burnt-toroSOL sink)
    if (wp && pair.pendingProtocolSinkAsset > 0n && allowWlMaintenance && safety.whitelisted && !twapGuardBlocked) {
      const sinkValueLamports = valLamports(pair.pendingProtocolSinkAsset, pair.assetMint)
      const tollsBps = Math.floor(wp.feeRate / 100) + assetFeeBps + toroFeeBps
      const sinkAllowanceBps = Math.min(1_500, tollsBps + 300)
      const obstacle = poolSwapObstacle(
        wp,
        pair.pendingProtocolSinkAsset,
        Math.min(sinkAllowanceBps, tollsBps + pair.maxSpotTwapDevBps),
      )
      if (sinkValueLamports >= txFee * 2n && obstacle !== null) {
        options.onWait?.({ kind: 'flush_protocol_sink', targetAccount: pair.address, reason: obstacle })
      } else if (sinkValueLamports >= txFee * 2n) {
        const aToB = !pair.torosolIsA
        const minTorosolBurned = computeQuotedMinTorosolOut(
          pair.pendingProtocolSinkAsset,
          pairRefSp,
          pair.torosolIsA,
          sinkAllowanceBps,
        )
        actions.push({
          kind: 'flush_protocol_sink',
          targetAccount: pair.address,
          description: `flush_protocol_sink ${pair.pendingProtocolSinkAsset} asset atoms -> 100% burnt-toroSOL`,
          instructions: [
            buildFlushProtocolSinkIx({
              caller: options.keeper,
              pair,
              currentTick: wp.tickCurrentIndex,
              minTorosolBurned,
              sqrtPriceLimit: aToB ? ORCA_MIN_SQRT_PRICE_X64 : ORCA_MAX_SQRT_PRICE_X64,
              programId: state.programId,
            }),
          ],
          profitability: evaluateProfitability(0n, txFee, minProfit),
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
          isMaintenance: true,
          harvestableValueLamports: sinkValueLamports,
        })
      }
    }

    // C5. P1-4 disc 29 rebalance_inventory (StakePoolLst WithdrawSol->DepositSol OR v2.1 WrappedAsset Whirlpool swap!)
    // WrappedAsset rebalance_inventory requires twap_ring.count >= 3 on-chain (liq_manager.rs:5989).
    // v2.3 (liq_manager.rs:6011-6027) shares the per-pair slot + timestamp cooldown with disc 22/23, so gate
    // on the same rebalanceSlotReady && rebalanceTsReady (harmless on v2.2: just waits out a fresh recenter).
    const wrappedTwapCold =
      pair.pairKind === 1 && pair.twapCount !== undefined && pair.twapCount > 0 && pair.twapCount < 3
    // Mirror liq_manager.rs:2349-2356 (`compute_lst_balancing_convert_amount`) + 6234 (`active_asset_depth / 10`):
    // when the LP range is OOR on the Asset-only side, target toroSOL share is 0% so converting Asset -> toroSOL
    // returns convert_asset = 0 (Custom: 6003 ZeroOutput). WrappedAsset also requires active wp.liquidity > 0.
    const posNeedsZeroTorosol = Boolean(
      wp &&
        ((wp.tickCurrentIndex < effectiveTickLower && !pair.torosolIsA) ||
          (wp.tickCurrentIndex >= effectiveTickUpper && pair.torosolIsA)),
    )
    const wrappedPoolEmpty = pair.pairKind === 1 && wp !== undefined && wp.liquidity === 0n
    if (
      wp &&
      pair.pendingAddLiqAsset > 0n &&
      !twapGuardBlocked &&
      !wrappedTwapCold &&
      !posNeedsZeroTorosol &&
      !wrappedPoolEmpty &&
      rebalanceSlotReady &&
      rebalanceTsReady &&
      (pair.pairKind === 0 ? Boolean(backingLst) : enableV21)
    ) {
      const assetVal = valLamports(pair.pendingAddLiqAsset, pair.assetMint)
      const toroVal = valLamports(pair.pendingAddLiqTorosol, TOROSOL_MINT)
      const totalVal = assetVal + toroVal
      const imbalanceBps =
        totalVal > 0n && assetVal > toroVal ? ((assetVal - toroVal) * 10_000n) / totalVal : 0n
      if (imbalanceBps >= BigInt(Math.max(pair.inventoryImbalanceBps, 1))) {
        const bountyLamports =
          pair.keeperBountyPoolTorosol > 0n ? valLamports(pair.keeperBountyPoolTorosol, TOROSOL_MINT) : 0n
        const prof = evaluateProfitability(bountyLamports, txFee, minProfit)
        // Mirrors `allowance_bps` of the wrapped branch, which is capped at 10%. LST pairs go through the
        // stake pools instead of the Whirlpool, so neither tolls nor the pool's price are in their way.
        const obstacle =
          pair.pairKind === 1
            ? poolSwapObstacle(
                wp,
                pair.pendingAddLiqAsset,
                Math.min(1_000, Math.floor(wp.feeRate / 100) + assetFeeBps + toroFeeBps + 150),
              )
            : null
        if (obstacle !== null) {
          options.onWait?.({ kind: 'rebalance_inventory', targetAccount: pair.address, reason: obstacle })
        } else if (
          (pair.keeperBountyPoolTorosol > 0n && prof.profitable) ||
          (allowWlMaintenance && safety.whitelisted && assetVal >= txFee * 2n)
        ) {
          // Quote a safe lower-bound minTorosolOut when StakePoolLst converts exact 50% (pendingToro === 0n);
          // WrappedAsset on-chain already enforces TWAP min_guard_toro (liq_manager.rs:6053).
          const rebalAllowanceBps = Math.min(1_500, assetFeeBps + toroFeeBps + 300)
          const minTorosolOut =
            pair.pairKind === 0 && pair.pendingAddLiqTorosol === 0n
              ? computeQuotedMinTorosolOut(
                  pair.pendingAddLiqAsset / 2n,
                  pairRefSp,
                  pair.torosolIsA,
                  rebalAllowanceBps,
                )
              : 1n
          actions.push({
            kind: 'rebalance_inventory',
            targetAccount: pair.address,
            description: `rebalance_inventory (${pair.pairKind === 0 ? 'StakePoolLst' : 'WrappedAsset v2.1'}, imbalance=${imbalanceBps}bp)`,
            instructions: [
              buildRebalanceInventoryIx({
                caller: options.keeper,
                pair,
                assetReserveStake: backingLst?.reserveStake,
                assetManagerFeeAccount: backingLst?.managerFeeAccount,
                callerBountyTorosolAta: keeperTorosolAta,
                minTorosolOut,
                currentTick: wp.tickCurrentIndex,
                programId: state.programId,
              }),
            ],
            profitability: prof,
            whitelisted: safety.whitelisted,
            rootUnderlying: safety.rootUnderlying,
            safetyReason: safety.reason,
            requiredKeeperAtas: [{ ata: keeperTorosolAta, mint: TOROSOL_MINT, tokenProgram: TOKEN_2022_PROGRAM_ID }],
            isMaintenance: !(pair.keeperBountyPoolTorosol > 0n && prof.profitable),
            // About half of the surplus is converted, the rest stays the coin it is.
            harvestableValueLamports: (assetVal - toroVal) / 2n,
          })
        }
      }
    }

    // C6. P1-2 disc 30 handle_graph (50/50 Width+Depth using live discovered PDA bridge positions + caller candidates!)
    // Normalize surplus into canonical 9-decimal toroSOL atoms matching liq_manager.rs:6613 (fixes 6-dec skew).
    const surplus = computePdaFloorValueInTorosol(
      pair.pendingAddLiqAsset,
      pair.pendingAddLiqTorosol,
      pairRefSp,
      pair.torosolIsA,
    )
    if ((surplus > 0n || pair.pendingAddLiqAsset > 0n || pair.pendingAddLiqTorosol > 0n) && wp) {
      const pairKey = pair.address.toBase58()
      const explicitCandidates = options.graphCandidatesByPair?.get(pairKey) ?? []
      const discoveredCandidates = discoveredGraphEdgesToCandidates(
        state.graphEdgePositionsByPair?.get(pairKey) ?? [],
      )
      const mergedCandidates: GraphEdgeCandidate[] = []
      const seenPos = new Set<string>()
      for (const c of [...explicitCandidates, ...discoveredCandidates]) {
        const k = c.targetPosition.toBase58()
        if (!seenPos.has(k)) {
          seenPos.add(k)
          mergedCandidates.push(c)
        }
      }

      const rankedExt = rankGraphExpansionCandidates({
        pair,
        candidates: mergedCandidates,
        memberMintMap,
        nowUnixSecs: state.unixTimestamp,
      })

      const topWidthCandidate = rankedExt[0]
      const wantWidth = Boolean(topWidthCandidate)
      const edgeTier: GraphEdgeTier = topWidthCandidate ? topWidthCandidate.edgeTier : EDGE_TIER_MEMBER
      const decision = decideGraphLeg({
        expandWidth: wantWidth,
        graphExpandEnabled: pair.graphExpandEnabled,
        surplus,
        minExpandSurplus: pair.minExpandSurplus,
        depthAllocatedTotal: pair.depthAllocatedTotal,
        widthAllocatedTotal: pair.widthAllocatedTotal,
        edgeTier,
        baseBountyBps: pair.keeperBountyBps || pair.crankTipBps,
      })

      const rawBounty = (decision.maxBudget * BigInt(decision.effBountyBps)) / 10_000n
      const cappedBounty = rawBounty < pair.keeperBountyPoolTorosol ? rawBounty : pair.keeperBountyPoolTorosol
      const prof = evaluateProfitability(valLamports(cappedBounty, TOROSOL_MINT), txFee, minProfit)
      const surplusValLamports =
        valLamports(pair.pendingAddLiqAsset, pair.assetMint) + valLamports(pair.pendingAddLiqTorosol, TOROSOL_MINT)

      if (
        (pair.keeperBountyPoolTorosol > 0n && prof.profitable) ||
        (allowWlMaintenance && safety.whitelisted && surplusValLamports >= txFee * 2n)
      ) {
        if (decision.mode === GRAPH_MODE_WIDTH_EXPAND && topWidthCandidate) {
          const c = topWidthCandidate.candidate
          const taLower = deriveWhirlpoolTickArrayPda(
            c.whirlpool.address,
            tickArrayStartIndex(c.tickLower, c.whirlpool.tickSpacing),
          )
          const taUpper = deriveWhirlpoolTickArrayPda(
            c.whirlpool.address,
            tickArrayStartIndex(c.tickUpper, c.whirlpool.tickSpacing),
          )
          actions.push({
            kind: 'handle_graph',
            targetAccount: pair.address,
            description: `handle_graph WIDTH (${topWidthCandidate.tierLabel}, tier=${topWidthCandidate.edgeTier}, bounty=${decision.effBountyBps}bp)`,
            instructions: [
              buildHandleGraphIx({
                caller: options.keeper,
                pair,
                targetWhirlpool: c.whirlpool.address,
                targetWhirlpoolsConfig: c.whirlpool.whirlpoolsConfig,
                counterpartyMember: topWidthCandidate.counterpartyMemberPda,
                pythPriceUpdate: c.pythPriceUpdate?.address,
                targetPosition: c.targetPosition,
                targetPositionTokenAccount: c.targetPositionTokenAccount,
                targetMintA: c.whirlpool.tokenMintA,
                targetMintB: c.whirlpool.tokenMintB,
                pdaAtaA: c.pdaAtaA,
                pdaAtaB: c.pdaAtaB,
                targetVaultA: c.whirlpool.tokenVaultA,
                targetVaultB: c.whirlpool.tokenVaultB,
                tickArrayLower: taLower,
                tickArrayUpper: taUpper,
                callerBountyTorosolAta: keeperTorosolAta,
                tokenProgramA: c.tokenProgramA,
                tokenProgramB: c.tokenProgramB,
                expandWidth: true,
                isNewEdge: c.isNewEdge,
                programId: state.programId,
              }),
            ],
            profitability: prof,
            whitelisted: safety.whitelisted,
            rootUnderlying: safety.rootUnderlying,
            safetyReason: safety.reason,
            requiredKeeperAtas: [{ ata: keeperTorosolAta, mint: TOROSOL_MINT, tokenProgram: TOKEN_2022_PROGRAM_ID }],
            edgeTier: topWidthCandidate.edgeTier,
            graphMode: GRAPH_MODE_WIDTH_EXPAND,
            isMaintenance: !(pair.keeperBountyPoolTorosol > 0n && prof.profitable),
            harvestableValueLamports: surplusValLamports,
          })
        } else if (!twapGuardBlocked) {
          // Depth leg back into mandatory Asset/toroSOL Whirlpool (TWAP-guarded in liq_manager.rs:6575-6582).
          // Pre-check Orca range feasibility (liq_manager.rs:6690-6697) so single-sided in-range surplus
          // lets rebalance_inventory run FIRST instead of wasting a Custom: 6020 sim & 60s quarantine!
          const hasAssetBal = state.tokenBalances.has(pair.pairAssetAta.toBase58())
          const hasToroBal = state.tokenBalances.has(pair.pairTorosolAta.toBase58())
          const unreservedAsset = hasAssetBal
            ? pairAssetBal > reservedAsset
              ? pairAssetBal - reservedAsset
              : 0n
            : pair.pendingAddLiqAsset
          const unreservedToro = hasToroBal
            ? pairToroBal > reservedToro
              ? pairToroBal - reservedToro
              : 0n
            : pair.pendingAddLiqTorosol
          const availAsset = pair.pendingAddLiqAsset < unreservedAsset ? pair.pendingAddLiqAsset : unreservedAsset
          const availToro = pair.pendingAddLiqTorosol < unreservedToro ? pair.pendingAddLiqTorosol : unreservedToro
          const netAsset = netDepositCapAfterT22Fee(availAsset, assetFeeBps, assetMaxFee)
          const netToro = netDepositCapAfterT22Fee(availToro, toroFeeBps, toroMaxFee)
          const netA = pair.torosolIsA ? netToro : netAsset
          const netB = pair.torosolIsA ? netAsset : netToro
          if (isOrcaRangeDepositFeasible(wp.tickCurrentIndex, pair.tickLower, pair.tickUpper, netA, netB)) {
            const pdaAtaA = pair.torosolIsA ? pair.pairTorosolAta : pair.pairAssetAta
            const pdaAtaB = pair.torosolIsA ? pair.pairAssetAta : pair.pairTorosolAta
            const taLower = deriveWhirlpoolTickArrayPda(
              pair.whirlpool,
              tickArrayStartIndex(pair.tickLower, pair.tickSpacing),
            )
            const taUpper = deriveWhirlpoolTickArrayPda(
              pair.whirlpool,
              tickArrayStartIndex(pair.tickUpper, pair.tickSpacing),
            )
            actions.push({
              kind: 'handle_graph',
              targetAccount: pair.address,
              description: `handle_graph DEPTH (mandatory Asset/toroSOL pool, bounty=${decision.effBountyBps}bp)`,
              instructions: [
                buildHandleGraphIx({
                  caller: options.keeper,
                  pair,
                  targetWhirlpool: pair.whirlpool,
                  targetWhirlpoolsConfig: pair.whirlpoolsConfig,
                  targetPosition: pair.position,
                  targetPositionTokenAccount: pair.positionTokenAccount,
                  targetMintA: wp.tokenMintA,
                  targetMintB: wp.tokenMintB,
                  pdaAtaA,
                  pdaAtaB,
                  targetVaultA: pair.tokenVaultA,
                  targetVaultB: pair.tokenVaultB,
                  tickArrayLower: taLower,
                  tickArrayUpper: taUpper,
                  callerBountyTorosolAta: keeperTorosolAta,
                  expandWidth: false,
                  isNewEdge: false,
                  programId: state.programId,
                }),
              ],
              profitability: prof,
              whitelisted: safety.whitelisted,
              rootUnderlying: safety.rootUnderlying,
              safetyReason: safety.reason,
              requiredKeeperAtas: [{ ata: keeperTorosolAta, mint: TOROSOL_MINT, tokenProgram: TOKEN_2022_PROGRAM_ID }],
              edgeTier: EDGE_TIER_MEMBER,
              graphMode: GRAPH_MODE_DEPTH,
              isMaintenance: !(pair.keeperBountyPoolTorosol > 0n && prof.profitable),
              harvestableValueLamports: surplusValLamports,
            })
          }
        }
      }
    }

    // C7. v2.1 disc 31 collect_graph_edge_fees (harvests accrued LP fees on PDA-owned external bridge positions!)
    if (enableV21) {
      const edges = state.graphEdgePositionsByPair?.get(pair.address.toBase58()) ?? []
      for (const edge of edges) {
        if (edge.whirlpool.address.equals(pair.whirlpool)) continue
        const edgeFeeA = edge.position.estimatedFeeA ?? edge.position.feeOwedA
        const edgeFeeB = edge.position.estimatedFeeB ?? edge.position.feeOwedB
        if (edgeFeeA + edgeFeeB === 0n) continue

        const edgeFeeLamports =
          valLamports(edgeFeeA, edge.whirlpool.tokenMintA) + valLamports(edgeFeeB, edge.whirlpool.tokenMintB)
        const tipBps = BigInt(Math.min(pair.keeperBountyBps || pair.crankTipBps, MAX_CRANK_TIP_BPS))
        const rawBountyLamports = (edgeFeeLamports * tipBps) / 10_000n
        const maxPoolLamports = valLamports(pair.keeperBountyPoolTorosol, TOROSOL_MINT)
        const cappedBountyLamports = rawBountyLamports < maxPoolLamports ? rawBountyLamports : maxPoolLamports
        const prof = evaluateProfitability(cappedBountyLamports, txFee, minProfit)

        if (prof.profitable || (allowWlMaintenance && safety.whitelisted && edgeFeeLamports >= txFee * 2n)) {
          const taLower = deriveWhirlpoolTickArrayPda(
            edge.whirlpool.address,
            tickArrayStartIndex(edge.position.tickLowerIndex, edge.whirlpool.tickSpacing),
          )
          const taUpper = deriveWhirlpoolTickArrayPda(
            edge.whirlpool.address,
            tickArrayStartIndex(edge.position.tickUpperIndex, edge.whirlpool.tickSpacing),
          )
          actions.push({
            kind: 'collect_graph_edge_fees',
            targetAccount: edge.position.address,
            description: `collect_graph_edge_fees on bridge ${edge.whirlpool.address.toBase58().slice(0, 6)}.. (feeA=${edgeFeeA}, feeB=${edgeFeeB})`,
            instructions: [
              buildCollectGraphEdgeFeesIx({
                caller: options.keeper,
                pair,
                bridgeWhirlpool: edge.whirlpool.address,
                bridgePosition: edge.position.address,
                bridgePositionTokenAccount: edge.positionTokenAccount,
                mintA: edge.whirlpool.tokenMintA,
                mintB: edge.whirlpool.tokenMintB,
                pdaAtaA: edge.pdaAtaA,
                pdaAtaB: edge.pdaAtaB,
                vaultA: edge.whirlpool.tokenVaultA,
                vaultB: edge.whirlpool.tokenVaultB,
                tickArrayLower: taLower,
                tickArrayUpper: taUpper,
                callerBountyTorosolAta: keeperTorosolAta,
                tokenProgramA: edge.tokenProgramA,
                tokenProgramB: edge.tokenProgramB,
                programId: state.programId,
              }),
            ],
            profitability: prof,
            whitelisted: safety.whitelisted,
            rootUnderlying: safety.rootUnderlying,
            safetyReason: safety.reason,
            requiredKeeperAtas: [{ ata: keeperTorosolAta, mint: TOROSOL_MINT, tokenProgram: TOKEN_2022_PROGRAM_ID }],
            isMaintenance: !prof.profitable,
            harvestableValueLamports: edgeFeeLamports,
          })
        }
      }
    }
  }

  // ---------------------------------------------------------------------------
  // D. Global Protocol & Router Cranks (disc 51 protocol lever,
  //    disc 43 router fee lever, disc 47 router fee vault -> burnt-toroSOL sink)
  // ---------------------------------------------------------------------------
  if (state.protocolConfig && allowWlMaintenance) {
    const protoAuto =
      (state.protocolConfig.protocolFeeLeverMode ?? FEE_LEVER_MODE_CREATOR_SET) !== FEE_LEVER_MODE_CREATOR_SET ||
      (state.protocolConfig.routerFeeLeverMode ?? FEE_LEVER_MODE_CREATOR_SET) !== FEE_LEVER_MODE_CREATOR_SET
    if (protoAuto && twapSpacingElapsed(state.protocolConfig.twapLastCrankTs, state.protocolConfig.twapMinObsSpacingSecs, true)) {
      actions.push({
        kind: 'crank_protocol_fee_lever',
        targetAccount: state.protocolConfig.address,
        description: `crank_protocol_fee_lever (protoMode=${state.protocolConfig.protocolFeeLeverMode}, routerMode=${state.protocolConfig.routerFeeLeverMode})`,
        instructions: [
          buildCrankProtocolFeeLeverIx({
            cranker: options.keeper,
            optionalSpotWhirlpool: ORCA_SOL_TOROSOL_POOL,
            programId: state.programId,
          }),
        ],
        profitability: evaluateProfitability(0n, txFee, minProfit),
        whitelisted: true,
        rootUnderlying: TOROSOL_MINT.toBase58(),
        safetyReason: 'CANONICAL_PROTOCOL_CONFIG',
        isMaintenance: true,
      })
    }
  }

  if (state.routerConfig) {
    const routerDistributable =
      (state.routerFeeVaultLamports ?? 0n) > (state.routerFeeVaultRentExemptLamports ?? 0n)
        ? (state.routerFeeVaultLamports ?? 0n) - (state.routerFeeVaultRentExemptLamports ?? 0n)
        : 0n
    const routerTipBps = BigInt(Math.min(state.routerConfig.crankTipBps, MAX_CRANK_TIP_BPS))

    // D2. P1-3 disc 43 crank_router_fee_lever (v2.1 1-byte `[43]` with v2.0 41-byte fallback)
    const routerLeverAuto =
      (state.routerConfig.feeLeverMode ?? FEE_LEVER_MODE_CREATOR_SET) !== FEE_LEVER_MODE_CREATOR_SET
    if (routerLeverAuto && twapSpacingElapsed(state.routerConfig.twapLastCrankTs, state.routerConfig.twapMinObsSpacingSecs, false)) {
      const bountyLamports =
        routerDistributable >= MIN_SINK_BURN_LAMPORTS ? (routerDistributable * routerTipBps) / 10_000n : 0n
      const prof = evaluateProfitability(bountyLamports, txFee, minProfit)
      const routerMaintDue =
        allowWlMaintenance &&
        twapSpacingElapsed(state.routerConfig.twapLastCrankTs, state.routerConfig.twapMinObsSpacingSecs, true)
      if (prof.profitable || routerMaintDue) {
        const primaryIx = buildCrankRouterFeeLeverIx({
          caller: options.keeper,
          referenceWhirlpool: state.routerConfig.referenceWhirlpool,
          legacyArgs: !enableV21,
          programId: state.programId,
        })
        const v20Fallback = enableV21
          ? [
              buildCrankRouterFeeLeverIx({
                caller: options.keeper,
                referenceWhirlpool: state.routerConfig.referenceWhirlpool,
                legacyArgs: true,
                programId: state.programId,
              }),
            ]
          : undefined
        actions.push({
          kind: 'crank_router_fee_lever',
          targetAccount: state.routerConfig.address,
          description: `crank_router_fee_lever (mode=${state.routerConfig.feeLeverMode}, currentBps=${state.routerConfig.feeLeverCurrentBps ?? 0})`,
          instructions: [primaryIx],
          v20FallbackInstructions: v20Fallback,
          profitability: prof,
          whitelisted: true,
          rootUnderlying: TOROSOL_MINT.toBase58(),
          safetyReason: 'CANONICAL_ROUTER_CONFIG',
          isMaintenance: !prof.profitable,
        })
      }
    }

    // D3. P1-4 disc 47 flush_router_fee_vault_to_sink (flushes router SOL fees >= 10k lamports -> burnt-toroSOL sink!)
    if (routerDistributable >= MIN_SINK_BURN_LAMPORTS) {
      const tipLamports = (routerDistributable * routerTipBps) / 10_000n
      const prof = evaluateProfitability(tipLamports, txFee, minProfit)
      if (prof.profitable || allowWlMaintenance) {
        actions.push({
          kind: 'flush_router_fee_vault_to_sink',
          targetAccount: state.routerConfig.address,
          description: `flush_router_fee_vault_to_sink (${routerDistributable} lamports -> burnt-toroSOL sink)`,
          instructions: [
            buildFlushRouterFeeVaultToSinkIx({
              caller: options.keeper,
              minTorosolBurned: 1n,
              programId: state.programId,
            }),
          ],
          profitability: prof,
          whitelisted: true,
          rootUnderlying: TOROSOL_MINT.toBase58(),
          safetyReason: 'CANONICAL_ROUTER_CONFIG',
          isMaintenance: !prof.profitable,
          harvestableValueLamports: routerDistributable,
        })
      }
    }
  }

  // Strict total-order sort:
  // (1) pure +EV actions before maintenance actions,
  // (2) highest netProfitLamports,
  // (3) dependency phase priority (crank_adaptive_fee -> harvests -> recenter/sink -> rebalance_inventory -> handle_graph -> fee_levers),
  // (4) highest harvestableValueLamports,
  // (5) deterministic target+kind tiebreak.
  actions.sort((a, b) => {
    const aMaint = a.isMaintenance ? 1 : 0
    const bMaint = b.isMaintenance ? 1 : 0
    if (aMaint !== bMaint) return aMaint - bMaint
    if (a.profitability.netProfitLamports !== b.profitability.netProfitLamports) {
      return a.profitability.netProfitLamports > b.profitability.netProfitLamports ? -1 : 1
    }
    const phaseDiff = actionPhasePriority(a.kind) - actionPhasePriority(b.kind)
    if (phaseDiff !== 0) return phaseDiff
    const aVal = a.harvestableValueLamports ?? 0n
    const bVal = b.harvestableValueLamports ?? 0n
    if (aVal !== bVal) return aVal > bVal ? -1 : 1
    const cmpAddr = a.targetAccount.toBase58().localeCompare(b.targetAccount.toBase58())
    return cmpAddr !== 0 ? cmpAddr : a.kind.localeCompare(b.kind)
  })

  return actions
}
