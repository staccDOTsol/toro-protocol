import {
  AccountMeta,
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
  ORCA_MAINNET_WHIRLPOOLS_CONFIG,
  ORCA_WHIRLPOOL_PROGRAM_ID,
  PAIR_FLAG_HAS_FEE_AUTHORITY,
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
  DiscoveredProtocolState,
  ParsedPythPriceUpdateV2,
  buildMemberMintMap,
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
  for (const src of (params.withheldSourceAccounts ?? []).slice(0, MAX_WITHHELD_ACCOUNTS_PER_TX)) {
    allKeys.push({ pubkey: src, isSigner: false, isWritable: true })
  }

  return new TransactionInstruction({
    programId,
    keys: allKeys,
    data: encodeDiscU64(IX_DISCRIM.crank_harvest_and_burn, params.minTorosolBurned ?? 0n),
  })
}

export function buildCrankLstFeeLeverIx(params: {
  cranker: PublicKey
  launchedLst: DecodedLaunchedLst
  optionalSpotWhirlpool?: PublicKey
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
  for (const src of (params.withheldSourceAccounts ?? []).slice(0, MAX_WITHHELD_ACCOUNTS_PER_TX)) {
    keys.push({ pubkey: src, isSigner: false, isWritable: true })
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
  const withheldSources = params.withheldSourceAccounts ?? []
  for (const src of withheldSources) {
    keys.push({ pubkey: src, isSigner: false, isWritable: true })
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
  assetReserveStake: PublicKey
  assetManagerFeeAccount: PublicKey
  callerBountyTorosolAta: PublicKey
  minTorosolOut?: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [solBridge] = derivePairSolBridgePda(params.pair.address, programId)
  const [assetWithdrawAuth] = deriveStakePoolWithdrawAuthority(params.pair.backingAccount, params.pair.backingProgram)
  const [torosolWithdrawAuth] = deriveStakePoolWithdrawAuthority(TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM)

  const keys: AccountMeta[] = [
    { pubkey: params.caller, isSigner: true, isWritable: false },
    { pubkey: params.pair.address, isSigner: false, isWritable: true },
    { pubkey: solBridge, isSigner: false, isWritable: true },
    { pubkey: params.pair.backingAccount, isSigner: false, isWritable: true },
    { pubkey: assetWithdrawAuth, isSigner: false, isWritable: false },
    { pubkey: params.assetReserveStake, isSigner: false, isWritable: true },
    { pubkey: params.assetManagerFeeAccount, isSigner: false, isWritable: true },
    { pubkey: params.pair.assetMint, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: true },
    { pubkey: torosolWithdrawAuth, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_RESERVE_STAKE, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MANAGER_FEE_ATA, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairAssetAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.pairTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.callerBountyTorosolAta, isSigner: false, isWritable: true },
    { pubkey: params.pair.whirlpool, isSigner: false, isWritable: false },
    { pubkey: params.pair.position, isSigner: false, isWritable: false },
    { pubkey: SYSVAR_CLOCK_PUBKEY, isSigner: false, isWritable: false },
    { pubkey: SYSVAR_STAKE_HISTORY_PUBKEY, isSigner: false, isWritable: false },
    { pubkey: STAKE_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: params.pair.backingProgram, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_STAKE_POOL_PROGRAM, isSigner: false, isWritable: false },
  ]
  return new TransactionInstruction({
    programId,
    keys: withEventCpi(keys, programId),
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
// 5. Dutch Auction Price & Net-Profitability Planner
// =============================================================================

export function computeWrapDutchAuctionPrice(vault: DecodedWrapVault, nowUnixSecs: bigint): bigint {
  if (vault.auctionDurationSecs <= 0n || nowUnixSecs <= vault.auctionStartTs) {
    return vault.auctionStartPriceTorosol
  }
  const elapsed = nowUnixSecs - vault.auctionStartTs
  if (elapsed >= vault.auctionDurationSecs) {
    return vault.auctionMinTorosolBid
  }
  const spread =
    vault.auctionStartPriceTorosol > vault.auctionMinTorosolBid
      ? vault.auctionStartPriceTorosol - vault.auctionMinTorosolBid
      : 0n
  const decayed = (spread * elapsed) / vault.auctionDurationSecs
  return vault.auctionStartPriceTorosol - decayed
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

export type PlannedCrankKind =
  | 'crank_harvest_and_burn'
  | 'crank_epoch_stake_pool'
  | 'crank_lst_fee_lever'
  | 'wrap_crank_harvest_and_burn'
  | 'flush_wsol_protocol_fees'
  | 'crank_wrap_fee_levers'
  | 'crank_60_40'
  | 'rebalance_range'
  | 'crank_adaptive_fee'
  | 'flush_protocol_sink'
  | 'rebalance_inventory'
  | 'handle_graph'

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
  profitability: ProfitabilityAssessment
  whitelisted: boolean
  rootUnderlying: string
  safetyReason: string
  requiredKeeperAtas?: RequiredKeeperAta[]
  edgeTier?: GraphEdgeTier
  graphMode?: GraphLegMode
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
  options: Pick<PlannerOptions, 'lamportsPerAtomByMint' | 'solUsd' | 'torosolNavSol' | 'extraWhitelist'>,
): bigint {
  if (atoms <= 0n) return 0n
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
  const memberMintMap = buildMemberMintMap(state)
  const actions: PlannedCrankAction[] = []

  const keeperTorosolAta = getAssociatedTokenAddressSync(
    TOROSOL_MINT,
    options.keeper,
    false,
    TOKEN_2022_PROGRAM_ID,
  )

  const valLamports = (atoms: bigint, mint: PublicKey): bigint => valueAtomsInLamports(atoms, mint, state, options)
  const safetyFor = (mint: PublicKey) => checkUnderlyingSafety(mint, state, { extraWhitelist: options.extraWhitelist })

  // ---------------------------------------------------------------------------
  // A. LaunchedLst Cranks (disc 2 T22 withheld harvest+burn, disc 50 epoch crank)
  // ---------------------------------------------------------------------------
  const tipBpsGlobal = BigInt(Math.min(state.protocolConfig?.crankTipBps ?? 100, MAX_CRANK_TIP_BPS))
  for (const lst of state.launchedLsts) {
    const safety = safetyFor(lst.mint)
    if (!safety.safeForZeroCapitalCrank) continue

    const lstFeeAta = getAssociatedTokenAddressSync(lst.mint, lst.address, true, TOKEN_2022_PROGRAM_ID)
    const feeBalance = state.tokenBalances.get(lstFeeAta.toBase58())?.amount ?? 0n
    const withheldSummary = state.withheldByMint?.get(lst.mint.toBase58())
    const harvestSources = (withheldSummary?.sourceAccounts ?? [])
      .slice(0, MAX_WITHHELD_ACCOUNTS_PER_TX)
      .map((s) => s.address)
    const harvestSourcesTotal = (withheldSummary?.sourceAccounts ?? [])
      .slice(0, MAX_WITHHELD_ACCOUNTS_PER_TX)
      .reduce((acc, s) => acc + s.withheldAmount, 0n)
    const totalHarvestable = feeBalance + (withheldSummary?.mintWithheld ?? 0n) + harvestSourcesTotal

    const keeperLstAta = getAssociatedTokenAddressSync(lst.mint, options.keeper, false, TOKEN_2022_PROGRAM_ID)
    const cooldownElapsed =
      lst.lastHarvestTs === 0n || state.unixTimestamp - lst.lastHarvestTs >= BigInt(lst.minCrankCooldownSecs)

    if (totalHarvestable >= lst.minHarvestThreshold && totalHarvestable > 0n && cooldownElapsed) {
      const bountyAtoms = (totalHarvestable * tipBpsGlobal) / 10_000n
      const bountyLamports = valLamports(bountyAtoms, lst.mint)
      const prof = evaluateProfitability(bountyLamports, txFee, minProfit)
      if (prof.profitable) {
        actions.push({
          kind: 'crank_harvest_and_burn',
          targetAccount: lst.address,
          description: `Harvest & burn ${totalHarvestable} LST fee atoms (${harvestSources.length} T22 sources) -> 60/40 + burnt-toroSOL`,
          instructions: [
            buildCrankHarvestAndBurnIx({
              cranker: options.keeper,
              launchedLst: lst,
              crankerLstAta: keeperLstAta,
              withheldSourceAccounts: harvestSources,
              programId: state.programId,
            }),
          ],
          profitability: prof,
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
          requiredKeeperAtas: [{ ata: keeperLstAta, mint: lst.mint, tokenProgram: TOKEN_2022_PROGRAM_ID }],
        })
      }
    }

    if (BigInt(state.epoch) > lst.lastEpochCranked && feeBalance > 0n) {
      const epochBountyAtoms = (feeBalance * tipBpsGlobal) / 10_000n
      const epochBountyLamports = valLamports(epochBountyAtoms, lst.mint)
      const prof = evaluateProfitability(epochBountyLamports, txFee, minProfit)
      if (prof.profitable) {
        actions.push({
          kind: 'crank_epoch_stake_pool',
          targetAccount: lst.address,
          description: `Crank StakePool epoch ${state.epoch} (last=${lst.lastEpochCranked})`,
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
        })
      }
    }
  }

  // ---------------------------------------------------------------------------
  // B. WrapVault Cranks (disc 13 T22 withheld harvest+burn, disc 14 wSOL flush)
  // ---------------------------------------------------------------------------
  for (const vault of state.wrapVaults) {
    const safety = safetyFor(vault.wrappedMint)
    if (!safety.safeForZeroCapitalCrank) continue

    const feeVaultBal = state.tokenBalances.get(vault.feeVault.toBase58())?.amount ?? 0n
    const treasuryBal = state.tokenBalances.get(vault.protocolFeeTreasury.toBase58())?.amount ?? 0n
    const withheldSummary = state.withheldByMint?.get(vault.wrappedMint.toBase58())
    const harvestSources = (withheldSummary?.sourceAccounts ?? [])
      .slice(0, MAX_WITHHELD_ACCOUNTS_PER_TX)
      .map((s) => s.address)
    const harvestSourcesTotal = (withheldSummary?.sourceAccounts ?? [])
      .slice(0, MAX_WITHHELD_ACCOUNTS_PER_TX)
      .reduce((acc, s) => acc + s.withheldAmount, 0n)
    const totalHarvestable = feeVaultBal + (withheldSummary?.mintWithheld ?? 0n) + harvestSourcesTotal

    const keeperWrappedAta = getAssociatedTokenAddressSync(
      vault.wrappedMint,
      options.keeper,
      false,
      TOKEN_2022_PROGRAM_ID,
    )

    if (totalHarvestable >= vault.minHarvestThreshold && totalHarvestable > 0n && vault.crankTipBps > 0) {
      const bountyAtoms = (totalHarvestable * BigInt(Math.min(vault.crankTipBps, MAX_CRANK_TIP_BPS))) / 10_000n
      const bountyLamports = valLamports(bountyAtoms, vault.wrappedMint)
      const prof = evaluateProfitability(bountyLamports, txFee, minProfit)
      if (prof.profitable) {
        actions.push({
          kind: 'wrap_crank_harvest_and_burn',
          targetAccount: vault.address,
          description: `WrapVault(d=${vault.wrapDepth}) harvest+burn ${totalHarvestable} atoms (${harvestSources.length} T22 sources)`,
          instructions: [
            buildWrapCrankHarvestAndBurnIx({
              cranker: options.keeper,
              wrapVault: vault,
              crankerWrappedAta: keeperWrappedAta,
              withheldSourceAccounts: harvestSources,
              programId: state.programId,
            }),
          ],
          profitability: prof,
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
          requiredKeeperAtas: [{ ata: keeperWrappedAta, mint: vault.wrappedMint, tokenProgram: TOKEN_2022_PROGRAM_ID }],
        })
      }
    }

    if (vault.unwrappedMint.equals(WSOL_MINT) && treasuryBal > 0n && vault.crankTipBps > 0) {
      const bountyLamports = (treasuryBal * BigInt(Math.min(vault.crankTipBps, MAX_CRANK_TIP_BPS))) / 10_000n
      const prof = evaluateProfitability(bountyLamports, txFee, minProfit)
      if (prof.profitable) {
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
        })
      }
    }
  }

  // ---------------------------------------------------------------------------
  // C. ManagedPair Cranks (disc 21 60/40, disc 22 rebalance_range,
  //    disc 24 crank_adaptive_fee, disc 30 handle_graph 50/50 Tier 0/1/2!)
  // ---------------------------------------------------------------------------
  const wrapByMint = new Map<string, DecodedWrapVault>()
  for (const v of state.wrapVaults) wrapByMint.set(v.wrappedMint.toBase58(), v)

  for (const pair of state.managedPairs) {
    const safety = safetyFor(pair.assetMint)
    if (!safety.safeForZeroCapitalCrank) continue

    const wp = state.whirlpools.get(pair.whirlpool.toBase58())
    const pos = state.positions?.get(pair.position.toBase58())
    const keeperAssetAta = getAssociatedTokenAddressSync(
      pair.assetMint,
      options.keeper,
      false,
      TOKEN_2022_PROGRAM_ID,
    )

    // C1. crank_60_40 when pending PR #1508 fees OR uncollected Orca LP fees are ready
    const lpFeeAsset = pos ? (pair.torosolIsA ? pos.feeOwedB : pos.feeOwedA) : 0n
    const lpFeeToro = pos ? (pair.torosolIsA ? pos.feeOwedA : pos.feeOwedB) : 0n
    const harvestableAsset = pair.pendingSlotRefAsset + lpFeeAsset
    const harvestableToro = pair.pendingSlotRefTorosol + lpFeeToro
    const totalPending = harvestableAsset + harvestableToro

    if (totalPending >= pair.minHarvestThreshold && totalPending > 0n) {
      const tipBps = BigInt(Math.min(pair.crankTipBps, MAX_CRANK_TIP_BPS))
      const expectedBounty =
        ((valLamports(harvestableAsset, pair.assetMint) + valLamports(harvestableToro, TOROSOL_MINT)) * tipBps) /
        10_000n
      const prof = evaluateProfitability(expectedBounty, txFee, minProfit)
      if (prof.profitable) {
        actions.push({
          kind: 'crank_60_40',
          targetAccount: pair.address,
          description: `crank_60_40 on ManagedPair (${pair.assetMint.toBase58().slice(0, 6)}../toroSOL, lpFees=${lpFeeAsset + lpFeeToro})`,
          instructions: [
            buildCrank6040Ix({
              caller: options.keeper,
              pair,
              callerTipAssetAta: keeperAssetAta,
              callerTipTorosolAta: keeperTorosolAta,
              // Only harvest mint directly if pair owns withdraw authority (StakePoolLst); WrappedAsset is harvested via WrapVault!
              harvestWithheldMint: pair.pairKind === 0,
              collectLpFees: true,
              programId: state.programId,
            }),
          ],
          profitability: prof,
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
          requiredKeeperAtas: [
            { ata: keeperAssetAta, mint: pair.assetMint, tokenProgram: TOKEN_2022_PROGRAM_ID },
            { ata: keeperTorosolAta, mint: TOROSOL_MINT, tokenProgram: TOKEN_2022_PROGRAM_ID },
          ],
        })
      }
    }

    // C2. crank_adaptive_fee when fee authority is delegated & spot drifted beyond hysteresis
    if (
      wp &&
      (pair.flags & PAIR_FLAG_HAS_FEE_AUTHORITY) !== 0 &&
      state.unixTimestamp - pair.twapLastTimestamp >= 15n &&
      Math.abs(wp.tickCurrentIndex - pair.lastFloorTick) >= Math.max(pair.hysteresisTicks, pair.tickSpacing) &&
      pair.keeperBountyPoolTorosol > 0n
    ) {
      const bountyLamports = valLamports(pair.keeperBountyPoolTorosol, TOROSOL_MINT)
      const prof = evaluateProfitability(bountyLamports, txFee, minProfit)
      if (prof.profitable) {
        const backingVault = wrapByMint.get(pair.assetMint.toBase58())
        actions.push({
          kind: 'crank_adaptive_fee',
          targetAccount: pair.address,
          description: `crank_adaptive_fee on ManagedPair (spotTick=${wp.tickCurrentIndex}, floorTick=${pair.lastFloorTick})`,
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
        })
      }
    }

    // C3. rebalance_range when live Whirlpool tick exits [tickLower, tickUpper] and slot cooldown elapsed
    if (
      wp &&
      (wp.tickCurrentIndex < pair.tickLower || wp.tickCurrentIndex > pair.tickUpper) &&
      BigInt(state.slot) >= pair.lastRebalanceSlot + pair.minRebalanceSlots &&
      pair.keeperBountyPoolTorosol > 0n
    ) {
      const bountyLamports = valLamports(pair.keeperBountyPoolTorosol, TOROSOL_MINT)
      const prof = evaluateProfitability(bountyLamports, txFee, minProfit)
      if (prof.profitable) {
        const backingVault = wrapByMint.get(pair.assetMint.toBase58())
        const alignedCenter = Math.floor(wp.tickCurrentIndex / pair.tickSpacing) * pair.tickSpacing
        actions.push({
          kind: 'rebalance_range',
          targetAccount: pair.address,
          description: `rebalance_range ManagedPair (tick=${wp.tickCurrentIndex} outside [${pair.tickLower},${pair.tickUpper}])`,
          instructions: [
            buildRebalanceRangeIx({
              funder: options.keeper,
              pair,
              newTickLower: alignedCenter - pair.lowerWidthTicks,
              newTickUpper: alignedCenter + pair.upperWidthTicks,
              wrappedEscrow: backingVault?.escrow,
              wrappedUnderlyingMint: backingVault?.unwrappedMint,
              programId: state.programId,
            }),
          ],
          profitability: prof,
          whitelisted: safety.whitelisted,
          rootUnderlying: safety.rootUnderlying,
          safetyReason: safety.reason,
        })
      }
    }

    // C4. handle_graph (disc 30): Conditional 50/50 Width-vs-Depth + Tier 0 > Tier 1 > Tier 2!
    const surplus = pair.pendingAddLiqAsset + pair.pendingAddLiqTorosol
    if (surplus > 0n && pair.keeperBountyPoolTorosol > 0n && wp) {
      const extCandidates = options.graphCandidatesByPair?.get(pair.address.toBase58()) ?? []
      const rankedExt = rankGraphExpansionCandidates({
        pair,
        candidates: extCandidates,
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

      if (prof.profitable) {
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
          })
        } else {
          // Depth leg back into mandatory Asset/toroSOL Whirlpool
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
          })
        }
      }
    }
  }

  // Sort strictly by highest expected net profit first!
  actions.sort((a, b) => {
    if (a.profitability.netProfitLamports !== b.profitability.netProfitLamports) {
      return a.profitability.netProfitLamports > b.profitability.netProfitLamports ? -1 : 1
    }
    return a.targetAccount.toBase58().localeCompare(b.targetAccount.toBase58())
  })

  return actions
}
