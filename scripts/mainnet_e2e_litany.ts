#!/usr/bin/env bun
/**
 * Gate 3 Full-Spec Mainnet E2E Litany & Receipt Cataloguer for `toro-protocol`
 * Program ID: `toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG`
 *
 * Fail-closed safety:
 * - Defaults to DRY_RUN=1 (simulates/validates 0x81 wire packing & prints full plan; ZERO broadcasts!).
 * - Requires BOTH `DRY_RUN=0` env var AND `--execute` CLI flag to submit live mainnet transactions.
 * - Compiles EVERY transaction as `1x <= 4,096 B` `0x81` `TransactionV1` (SIMD-0385) with mandatory
 *   preflight simulation (`sigVerify: true`) before submission.
 * - Enforces wallet SOL floor (`>= 0.25 SOL` default) and hard total E2E net spend cap (`<= 0.45 SOL`).
 * - Catalogues EVERY mint, PDA, pool, wire size, decoded `emit_cpi!` event, NAV proof, and Solscan
 *   tx link into:
 *     - `toro-launchpad-v2/receipts/mainnet_e2e_catalog.json`
 *     - `toro-launchpad-v2/docs/MAINNET_E2E_RECEIPTS.md`
 *   with ZERO secrets, ZERO private keys, and ZERO local filesystem paths.
 *
 * Usage:
 *   DRY_RUN=1 bun run scripts/mainnet_e2e_litany.ts --rpc <url> --keypair <path>
 *   DRY_RUN=1 bun run scripts/mainnet_e2e_litany.ts --plan-only
 *   DRY_RUN=0 bun run scripts/mainnet_e2e_litany.ts --execute --rpc <url> --keypair <path>
 */

import crypto from 'crypto'
import fs from 'fs'
import path from 'path'
import bs58 from 'bs58'
import {
  AccountMeta,
  Authorized,
  Connection,
  Keypair,
  LAMPORTS_PER_SOL,
  Lockup,
  PublicKey,
  SYSVAR_CLOCK_PUBKEY,
  SYSVAR_RENT_PUBKEY,
  SYSVAR_STAKE_HISTORY_PUBKEY,
  StakeProgram,
  SystemProgram,
  TransactionInstruction,
} from '@solana/web3.js'
import {
  AuthorityType,
  ExtensionType,
  createAssociatedTokenAccountIdempotentInstruction,
  createCloseAccountInstruction,
  createInitializeAccount3Instruction,
  createInitializeMintInstruction,
  createInitializeTransferFeeConfigInstruction,
  createSetAuthorityInstruction,
  createSyncNativeInstruction,
  createTransferCheckedInstruction,
  getAccountLen,
  getAssociatedTokenAddressSync,
  getMintLen,
} from '@solana/spl-token'
import {
  ASSOCIATED_TOKEN_PROGRAM_ID,
  DEFAULT_SOL_DEPLOY_FLOOR_SOL,
  EMPIRE_DEFAULT_ORCA_CONFIG,
  IX_DISCRIM,
  MEMO_PROGRAM_ID,
  ORCA_MAINNET_WHIRLPOOLS_CONFIG,
  ORCA_WHIRLPOOL_PROGRAM_ID,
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
  deriveLaunchedLstPda,
  deriveManagedPairPda,
  derivePairSolBridgePda,
  deriveProtocolConfigPda,
  deriveStakePoolWithdrawAuthority,
  deriveTorosolSinkPda,
  deriveWrapVaultPda,
} from '../packages/toro-keeper/src/constants.js'
import {
  V1_MAX_TX_BYTES,
  V1_VERSION_PREFIX,
  compileAndSignTransactionV1,
  inspectTransactionV1Wire,
} from '../packages/toro-keeper/src/txv1.js'
import {
  decodeLaunchedLst,
  decodeManagedPair,
  decodeProtocolConfig,
  decodeWrapVault,
  discoverProtocolAccounts,
} from '../packages/toro-keeper/src/discovery.js'
import {
  buildCrank6040Ix,
  buildCrankAdaptiveFeeIx,
  buildCrankHarvestAndBurnIx,
  buildCrankLstFeeLeverIx,
  buildHandleGraphIx,
  buildWrapCrankHarvestAndBurnIx,
  deriveWhirlpoolOraclePda,
  deriveWhirlpoolPositionPda,
  deriveWhirlpoolTickArrayPda,
  planProfitableCranks,
  tickArrayStartIndex,
} from '../packages/toro-keeper/src/planner.js'
import { loadKeeperKeypair, sendTransactionV1, simulateTransactionV1 } from '../packages/toro-keeper/src/runner.js'

// =============================================================================
// Canonical Mainnet Constants & Seeds (Bit-Exact with toro-protocol Rust)
// =============================================================================

export const USDC_MINT = new PublicKey('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v')
export const FLAGSHIP_SOL_TOROSOL_WHIRLPOOL = new PublicKey('3m5V1UfeYiFUiMRQxvdZQv6kktUcSCHzbMa4HsVSt2Up')
export const ORCA_NFT_UPDATE_AUTH = new PublicKey('3axbTs2z5GBy6usVbNVoqEgZMng3vZvMnAoX29BFfwhr')
export const DEFAULT_TOROSOL_API_BASE = 'https://torosol.fun'
export const DEFAULT_JUPITER_API = 'https://lite-api.jup.ag'
export const MAX_TOTAL_E2E_SPEND_SOL = 0.45

export const GATE2_DEPLOY_METADATA = {
  programId: 'toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG',
  programData: '4jGmdfREbvB4s4sfF8HD2JMnbbJBQ6TeE73j8YvZoYcw',
  upgradeAuthority: '331nEBz4i3XjyaUHVyHnpw9xBoW7D6P1qMPnUPd76Mth',
  deployedSlot: 476023942,
  binaryBytes: 729864,
  binarySha256: 'e35d6f41fb9850c1b87ef00a2f77d9acf191d2c40198bf0a73b808de7fba175d',
  rentSol: 3.70858796,
  deploySignature: '3Td1CENn4c91EwQNrHBm6dEXYAQ7rpimm6ARU5K6c4ZtfieaPpTutFCDyF1cWwqyQmem5UMHsPdpJPuF7kgsiCNR',
  deploySolscanUrl:
    'https://solscan.io/tx/3Td1CENn4c91EwQNrHBm6dEXYAQ7rpimm6ARU5K6c4ZtfieaPpTutFCDyF1cWwqyQmem5UMHsPdpJPuF7kgsiCNR',
} as const

// Exact Anchor self-CPI tag (little-endian) from `programs/toro-protocol/src/cpi.rs`
const EVENT_IX_TAG_LE = Uint8Array.from([0xe4, 0x45, 0xa5, 0x2e, 0x51, 0xcb, 0x9a, 0x1d])

const SEED = {
  ACTOR_REF: Buffer.from('actor-ref'),
  ROUTER_CONFIG: Buffer.from('router-config'),
  ROUTER_FEE_VAULT: Buffer.from('router-fee-vault'),
  ROUTER_SOL_BRIDGE: Buffer.from('sol'),
  ROUTER_WSOL_BRIDGE: Buffer.from('wsol'),
  ROUTER_REFERRAL: Buffer.from('fee'),
  WRAP_MINT: Buffer.from('wrapped-mint'),
  WRAP_ESCROW: Buffer.from('wrap-escrow'),
  WRAP_FEE_VAULT: Buffer.from('wrap-fee-vault'),
  WRAP_TREASURY: Buffer.from('wrap-treasury'),
} as const

// Orca Whirlpool 8-byte discriminators (verified against `torosol/src/whirlpool.ts`)
const ORCA_DISC = {
  initializePoolV2: Buffer.from([207, 45, 87, 242, 27, 63, 204, 67]),
  initializeDynamicTickArray: Buffer.from([41, 33, 165, 200, 120, 231, 142, 50]),
  openPositionWithTokenExtensions: Buffer.from([212, 47, 95, 92, 114, 102, 131, 250]),
  increaseLiquidityV2: Buffer.from([133, 29, 89, 223, 69, 238, 176, 10]),
  setFeeRate: Buffer.from([53, 243, 137, 65, 8, 140, 158, 6]),
} as const

const STAKE_POOL_ACCOUNT_SIZE = 611
const STAKE_ACCOUNT_SIZE = 200
const VALIDATOR_LIST_HEADER_SIZE = 9
const VALIDATOR_STAKE_INFO_SIZE = 73
const Q64 = 1n << 64n

const KNOWN_ANCHOR_EVENTS = [
  'ProtocolInitialized',
  'LstLaunched',
  'LstCrankHarvested',
  'ToroSolBurnedToSink',
  'FeeLeverCranked',
  'SlotRefFeeAssessed',
  'CreatorRenounced',
  'WrappedMintCreated',
  'TokensWrapped',
  'TokensUnwrapped',
  'WrappedFeesHarvestedAndBurned',
  'WsolProtocolFeesFlushed',
  'ProtocolFeesAuctionedToToroSolBurn',
  'WrapFeeLeversUpdated',
  'WrapCreatorRenounced',
  'ManagedPairBootstrapped',
  'Crank6040Executed',
  'RangeManaged',
  'AdaptiveFeeCranked',
  'ManagedSwapExecuted',
  'PairCreatorRenounced',
  'InventoryRebalanced',
  'GraphHandled',
  'RouterConfigInitialized',
  'RouterSwapEvent',
  'RouterFeeLeverUpdated',
  'RouterSinkBurnEvent',
  'RouterQuoteResult',
] as const

const EVENT_DISCRIM_MAP = new Map<string, string>(
  KNOWN_ANCHOR_EVENTS.map((name) => [
    crypto.createHash('sha256').update(`event:${name}`).digest().subarray(0, 8).toString('hex'),
    name,
  ]),
)

// =============================================================================
// PDA Derivations (100% Matched to state.rs / wrap.rs / router.rs / liq_manager.rs)
// =============================================================================

export function deriveRouterConfigPda(programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEED.ROUTER_CONFIG], programId)
}

export function deriveRouterFeeVaultPda(programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEED.ROUTER_FEE_VAULT], programId)
}

export function deriveRouterReferralPda(lstMint: PublicKey, programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEED.ROUTER_REFERRAL, lstMint.toBuffer()], programId)
}

export function deriveRouterSolBridgePda(actor: PublicKey, programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEED.ROUTER_SOL_BRIDGE, actor.toBuffer()], programId)
}

export function deriveRouterWsolBridgePda(
  actor: PublicKey,
  wsolMint = WSOL_MINT,
  programId = TORO_PROTOCOL_PROGRAM_ID,
): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEED.ROUTER_WSOL_BRIDGE, actor.toBuffer(), wsolMint.toBuffer()], programId)
}

export function deriveActorRefPda(
  scope: PublicKey,
  actor: PublicKey,
  programId = TORO_PROTOCOL_PROGRAM_ID,
): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEED.ACTOR_REF, scope.toBuffer(), actor.toBuffer()], programId)
}

export function deriveWrapVaultSubPdas(
  unwrappedMint: PublicKey,
  vaultId: bigint,
  programId = TORO_PROTOCOL_PROGRAM_ID,
) {
  const [wrapVault] = deriveWrapVaultPda(unwrappedMint, vaultId, programId)
  const [wrappedMint] = PublicKey.findProgramAddressSync([SEED.WRAP_MINT, wrapVault.toBuffer()], programId)
  const [escrow] = PublicKey.findProgramAddressSync([SEED.WRAP_ESCROW, wrapVault.toBuffer()], programId)
  const [feeVault] = PublicKey.findProgramAddressSync([SEED.WRAP_FEE_VAULT, wrapVault.toBuffer()], programId)
  const [protocolFeeTreasury] = PublicKey.findProgramAddressSync(
    [SEED.WRAP_TREASURY, wrapVault.toBuffer()],
    programId,
  )
  return { wrapVault, wrappedMint, escrow, feeVault, protocolFeeTreasury }
}

function orderMints(a: PublicKey, b: PublicKey): [PublicKey, PublicKey] {
  return Buffer.compare(a.toBuffer(), b.toBuffer()) < 0 ? [a, b] : [b, a]
}

function deriveOrcaFeeTierPda(config: PublicKey, tickSpacing: number): PublicKey {
  const ts = Buffer.alloc(2)
  ts.writeUInt16LE(tickSpacing, 0)
  return PublicKey.findProgramAddressSync([Buffer.from('fee_tier'), config.toBuffer(), ts], ORCA_WHIRLPOOL_PROGRAM_ID)[0]
}

function deriveOrcaTokenBadgePda(config: PublicKey, mint: PublicKey): PublicKey {
  return PublicKey.findProgramAddressSync(
    [Buffer.from('token_badge'), config.toBuffer(), mint.toBuffer()],
    ORCA_WHIRLPOOL_PROGRAM_ID,
  )[0]
}

function deriveOrcaWhirlpoolPda(config: PublicKey, mintA: PublicKey, mintB: PublicKey, tickSpacing: number): PublicKey {
  const ts = Buffer.alloc(2)
  ts.writeUInt16LE(tickSpacing, 0)
  return PublicKey.findProgramAddressSync(
    [Buffer.from('whirlpool'), config.toBuffer(), mintA.toBuffer(), mintB.toBuffer(), ts],
    ORCA_WHIRLPOOL_PROGRAM_ID,
  )[0]
}

// =============================================================================
// Little-Endian Encoding & CLMM Math Helpers
// =============================================================================

function u16le(v: number): Buffer {
  const b = Buffer.alloc(2)
  b.writeUInt16LE(v, 0)
  return b
}

function u32le(v: number): Buffer {
  const b = Buffer.alloc(4)
  b.writeUInt32LE(v, 0)
  return b
}

function i32le(v: number): Buffer {
  const b = Buffer.alloc(4)
  b.writeInt32LE(v, 0)
  return b
}

function u64le(v: bigint): Buffer {
  const b = Buffer.alloc(8)
  b.writeBigUInt64LE(v, 0)
  return b
}

function u128le(v: bigint): Buffer {
  const b = Buffer.alloc(16)
  b.writeBigUInt64LE(v & 0xffffffffffffffffn, 0)
  b.writeBigUInt64LE(v >> 64n, 8)
  return b
}

function withEventCpi(keys: AccountMeta[], programId = TORO_PROTOCOL_PROGRAM_ID): AccountMeta[] {
  const [eventAuth] = deriveEventAuthorityPda(programId)
  return [
    ...keys,
    { pubkey: eventAuth, isSigner: false, isWritable: false },
    { pubkey: programId, isSigner: false, isWritable: false },
  ]
}

function priceToSqrtPriceX64(priceBPerA: number, decimalsA: number, decimalsB: number): bigint {
  const rawPrice = priceBPerA * Math.pow(10, decimalsB - decimalsA)
  const sqrtP = Math.sqrt(rawPrice)
  const hi = Math.floor(sqrtP * 4294967296)
  const lo = Math.round((sqrtP * 4294967296 - hi) * 4294967296)
  return (BigInt(hi) << 32n) + BigInt(lo)
}

function priceToTickIndex(priceBPerA: number, decimalsA: number, decimalsB: number): number {
  const rawPrice = priceBPerA * Math.pow(10, decimalsB - decimalsA)
  return Math.floor(Math.log(rawPrice) / Math.log(1.0001))
}

function tickIndexToSqrtPriceX64(tickIndex: number): bigint {
  const sqrtP = Math.pow(1.0001, tickIndex / 2)
  const hi = Math.floor(sqrtP * 4294967296)
  const lo = Math.round((sqrtP * 4294967296 - hi) * 4294967296)
  return (BigInt(hi) << 32n) + BigInt(lo)
}

function alignTickFloor(tick: number, tickSpacing: number): number {
  return Math.floor(tick / tickSpacing) * tickSpacing
}

function alignTickCeil(tick: number, tickSpacing: number): number {
  return Math.ceil(tick / tickSpacing) * tickSpacing
}

function computeLiquidityForAmounts(
  sqrtPrice: bigint,
  tickLower: number,
  tickUpper: number,
  maxA: bigint,
  maxB: bigint,
): { liquidity: bigint; reqA: bigint; reqB: bigint } {
  const sqrtA = tickIndexToSqrtPriceX64(tickLower)
  const sqrtB = tickIndexToSqrtPriceX64(tickUpper)
  const ceilDiv = (a: bigint, b: bigint) => (a === 0n ? 0n : (a + b - 1n) / b)

  const liqFromA = (sa: bigint, sb: bigint, amt: bigint) =>
    sb <= sa || amt <= 0n ? 0n : ((amt * sa) / Q64) * sb / (sb - sa)
  const liqFromB = (sa: bigint, sb: bigint, amt: bigint) =>
    sb <= sa || amt <= 0n ? 0n : (amt * Q64) / (sb - sa)

  let L = 0n
  if (sqrtPrice <= sqrtA) L = liqFromA(sqrtA, sqrtB, maxA)
  else if (sqrtPrice >= sqrtB) L = liqFromB(sqrtA, sqrtB, maxB)
  else {
    const la = liqFromA(sqrtPrice, sqrtB, maxA)
    const lb = liqFromB(sqrtA, sqrtPrice, maxB)
    L = la < lb ? la : lb
  }

  let reqA = 0n
  let reqB = 0n
  if (sqrtPrice <= sqrtA) reqA = ceilDiv(L * (sqrtB - sqrtA) * Q64, sqrtA * sqrtB)
  else if (sqrtPrice >= sqrtB) reqB = ceilDiv(L * (sqrtB - sqrtA), Q64)
  else {
    reqA = ceilDiv(L * (sqrtB - sqrtPrice) * Q64, sqrtPrice * sqrtB)
    reqB = ceilDiv(L * (sqrtPrice - sqrtA), Q64)
  }
  return { liquidity: L, reqA, reqB }
}

// =============================================================================
// Exact Anchor v2 Instruction Builders (Bit-Exact with lib.rs)
// =============================================================================

function ixInitProtocolConfig(params: {
  payer: PublicKey
  protocolFeeBps: number
  crankTipBps: number
  launchFeeLamports: bigint
  routerFeeBps: number
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const data = Buffer.concat([
    Buffer.from([0]),
    u16le(params.protocolFeeBps),
    u16le(params.crankTipBps),
    u64le(params.launchFeeLamports),
    u16le(params.routerFeeBps),
  ])
  return new TransactionInstruction({
    programId,
    keys: withEventCpi(
      [
        { pubkey: params.payer, isSigner: true, isWritable: true },
        { pubkey: configPda, isSigner: false, isWritable: true },
        { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
      ],
      programId,
    ),
    data,
  })
}

function ixInitRouterConfig(params: {
  payer: PublicKey
  aggroPreset: number
  mode: number
  initialFeeBps: number
  minFeeBps: number
  maxFeeBps: number
  crankTipBps: number
  referenceWhirlpool?: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [routerConfig] = deriveRouterConfigPda(programId)
  const [routerFeeVault] = deriveRouterFeeVaultPda(programId)
  const keys: AccountMeta[] = [
    { pubkey: params.payer, isSigner: true, isWritable: true },
    { pubkey: routerConfig, isSigner: false, isWritable: true },
    { pubkey: routerFeeVault, isSigner: false, isWritable: true },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
  ]
  if (params.referenceWhirlpool) {
    keys.push({ pubkey: params.referenceWhirlpool, isSigner: false, isWritable: false })
  }
  const data = Buffer.concat([
    Buffer.from([42]),
    Buffer.from([params.aggroPreset, params.mode]),
    u16le(params.initialFeeBps),
    u16le(params.minFeeBps),
    u16le(params.maxFeeBps),
    u16le(params.crankTipBps),
  ])
  return new TransactionInstruction({ programId, keys, data })
}

function ixInitActorRefCounter(params: {
  payer: PublicKey
  actor: PublicKey
  scope: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [actorRef] = deriveActorRefPda(params.scope, params.actor, programId)
  return new TransactionInstruction({
    programId,
    keys: [
      { pubkey: params.payer, isSigner: true, isWritable: true },
      { pubkey: params.actor, isSigner: false, isWritable: false },
      { pubkey: actorRef, isSigner: false, isWritable: true },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    ],
    data: Buffer.concat([Buffer.from([8]), params.scope.toBuffer()]),
  })
}

function ixRouterInitReferral(params: {
  payer: PublicKey
  lstMint: PublicKey
  lstTokenProgram: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [referral] = deriveRouterReferralPda(params.lstMint, programId)
  return new TransactionInstruction({
    programId,
    keys: [
      { pubkey: params.payer, isSigner: true, isWritable: true },
      { pubkey: params.lstMint, isSigner: false, isWritable: false },
      { pubkey: referral, isSigner: false, isWritable: true },
      { pubkey: params.lstTokenProgram, isSigner: false, isWritable: false },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    ],
    data: Buffer.from([33]),
  })
}

function buildRouterSinkTail(actor: PublicKey, programId = TORO_PROTOCOL_PROGRAM_ID): AccountMeta[] {
  const [routerConfig] = deriveRouterConfigPda(programId)
  const [routerFeeVault] = deriveRouterFeeVaultPda(programId)
  const [protocolConfig] = deriveProtocolConfigPda(programId)
  const [actorRef] = deriveActorRefPda(routerConfig, actor, programId)
  const [sinkPda] = deriveTorosolSinkPda(programId)
  const sinkAta = getAssociatedTokenAddressSync(TOROSOL_MINT, sinkPda, true, TOKEN_2022_PROGRAM_ID)
  const [toroWa] = deriveStakePoolWithdrawAuthority(TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM)
  const [eventAuth] = deriveEventAuthorityPda(programId)
  return [
    { pubkey: routerConfig, isSigner: false, isWritable: true },
    { pubkey: routerFeeVault, isSigner: false, isWritable: true },
    { pubkey: protocolConfig, isSigner: false, isWritable: true },
    { pubkey: actorRef, isSigner: false, isWritable: true },
    { pubkey: sinkPda, isSigner: false, isWritable: true },
    { pubkey: sinkAta, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_STAKE_POOL_PROGRAM, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: true },
    { pubkey: toroWa, isSigner: false, isWritable: false },
    { pubkey: TOROSOL_RESERVE_STAKE, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MANAGER_FEE_ATA, isSigner: false, isWritable: true },
    { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: SYSVAR_CLOCK_PUBKEY, isSigner: false, isWritable: false },
    // Optional emit_cpi tail detected by `detect_event_authority`
    { pubkey: eventAuth, isSigner: false, isWritable: false },
    { pubkey: programId, isSigner: false, isWritable: false },
  ]
}

function ixLstMintFromWsol(params: {
  payer: PublicKey
  wsolSource: PublicKey
  lstDestination: PublicKey
  lstMint: PublicKey
  stakePool: PublicKey
  reserveStake: PublicKey
  managerFeeAccount: PublicKey
  stakePoolProgram?: PublicKey
  lstTokenProgram?: PublicKey
  amountIn: bigint
  minOut: bigint
  includeSinkTail?: boolean
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const spProg = params.stakePoolProgram ?? TOROSOL_STAKE_POOL_PROGRAM
  const lstTp = params.lstTokenProgram ?? TOKEN_2022_PROGRAM_ID
  const [withdrawAuth] = deriveStakePoolWithdrawAuthority(params.stakePool, spProg)
  const [referral] = deriveRouterReferralPda(params.lstMint, programId)
  const [solBridge] = deriveRouterSolBridgePda(params.payer, programId)
  const [wsolBridge] = deriveRouterWsolBridgePda(params.payer, WSOL_MINT, programId)

  const keys: AccountMeta[] = [
    { pubkey: params.payer, isSigner: true, isWritable: true },
    { pubkey: params.payer, isSigner: true, isWritable: false },
    { pubkey: params.wsolSource, isSigner: false, isWritable: true },
    { pubkey: params.lstDestination, isSigner: false, isWritable: true },
    { pubkey: WSOL_MINT, isSigner: false, isWritable: false },
    { pubkey: params.lstMint, isSigner: false, isWritable: true },
    { pubkey: referral, isSigner: false, isWritable: true },
    { pubkey: TOKEN_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: lstTp, isSigner: false, isWritable: false },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    { pubkey: spProg, isSigner: false, isWritable: false },
    { pubkey: params.stakePool, isSigner: false, isWritable: true },
    { pubkey: withdrawAuth, isSigner: false, isWritable: false },
    { pubkey: params.reserveStake, isSigner: false, isWritable: true },
    { pubkey: params.managerFeeAccount, isSigner: false, isWritable: true },
    { pubkey: solBridge, isSigner: false, isWritable: true },
    { pubkey: wsolBridge, isSigner: false, isWritable: true },
  ]
  if (params.includeSinkTail !== false) {
    keys.push(...buildRouterSinkTail(params.payer, programId))
  }
  return new TransactionInstruction({
    programId,
    keys,
    data: Buffer.concat([Buffer.from([34]), u64le(params.amountIn), u64le(params.minOut)]),
  })
}

function ixLstRedeemToWsol(params: {
  payer: PublicKey
  lstSource: PublicKey
  wsolDestination: PublicKey
  lstMint: PublicKey
  stakePool: PublicKey
  reserveStake: PublicKey
  managerFeeAccount: PublicKey
  stakePoolProgram?: PublicKey
  lstTokenProgram?: PublicKey
  amountIn: bigint
  minOut: bigint
  includeSinkTail?: boolean
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const spProg = params.stakePoolProgram ?? TOROSOL_STAKE_POOL_PROGRAM
  const lstTp = params.lstTokenProgram ?? TOKEN_2022_PROGRAM_ID
  const [withdrawAuth] = deriveStakePoolWithdrawAuthority(params.stakePool, spProg)
  const [solBridge] = deriveRouterSolBridgePda(params.payer, programId)

  const keys: AccountMeta[] = [
    { pubkey: params.payer, isSigner: true, isWritable: false },
    { pubkey: params.lstSource, isSigner: false, isWritable: true },
    { pubkey: params.wsolDestination, isSigner: false, isWritable: true },
    { pubkey: WSOL_MINT, isSigner: false, isWritable: false },
    { pubkey: params.lstMint, isSigner: false, isWritable: true },
    { pubkey: lstTp, isSigner: false, isWritable: false },
    { pubkey: TOKEN_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: spProg, isSigner: false, isWritable: false },
    { pubkey: params.stakePool, isSigner: false, isWritable: true },
    { pubkey: withdrawAuth, isSigner: false, isWritable: false },
    { pubkey: params.reserveStake, isSigner: false, isWritable: true },
    { pubkey: params.managerFeeAccount, isSigner: false, isWritable: true },
    { pubkey: SYSVAR_CLOCK_PUBKEY, isSigner: false, isWritable: false },
    { pubkey: SYSVAR_STAKE_HISTORY_PUBKEY, isSigner: false, isWritable: false },
    { pubkey: STAKE_PROGRAM_ID, isSigner: false, isWritable: false },
  ]
  if (params.includeSinkTail !== false) {
    keys.push(
      { pubkey: solBridge, isSigner: false, isWritable: true },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
      ...buildRouterSinkTail(params.payer, programId),
    )
  }
  return new TransactionInstruction({
    programId,
    keys,
    data: Buffer.concat([Buffer.from([35]), u64le(params.amountIn), u64le(params.minOut)]),
  })
}

function ixSwapLstToLst(params: {
  payer: PublicKey
  lstASource: PublicKey
  lstBDestination: PublicKey
  poolA: {
    mint: PublicKey
    tokenProgram: PublicKey
    stakePoolProgram: PublicKey
    stakePool: PublicKey
    reserveStake: PublicKey
    managerFeeAccount: PublicKey
  }
  poolB: {
    mint: PublicKey
    tokenProgram: PublicKey
    stakePoolProgram: PublicKey
    stakePool: PublicKey
    reserveStake: PublicKey
    managerFeeAccount: PublicKey
  }
  amountIn: bigint
  minOut: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [solBridge] = deriveRouterSolBridgePda(params.payer, programId)
  const [waA] = deriveStakePoolWithdrawAuthority(params.poolA.stakePool, params.poolA.stakePoolProgram)
  const [waB] = deriveStakePoolWithdrawAuthority(params.poolB.stakePool, params.poolB.stakePoolProgram)
  const [refB] = deriveRouterReferralPda(params.poolB.mint, programId)

  const keys: AccountMeta[] = [
    { pubkey: params.payer, isSigner: true, isWritable: false },
    { pubkey: params.lstASource, isSigner: false, isWritable: true },
    { pubkey: params.lstBDestination, isSigner: false, isWritable: true },
    { pubkey: solBridge, isSigner: false, isWritable: true },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    { pubkey: SYSVAR_CLOCK_PUBKEY, isSigner: false, isWritable: false },
    { pubkey: SYSVAR_STAKE_HISTORY_PUBKEY, isSigner: false, isWritable: false },
    { pubkey: STAKE_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: params.poolA.mint, isSigner: false, isWritable: true },
    { pubkey: params.poolA.tokenProgram, isSigner: false, isWritable: false },
    { pubkey: params.poolA.stakePoolProgram, isSigner: false, isWritable: false },
    { pubkey: params.poolA.stakePool, isSigner: false, isWritable: true },
    { pubkey: waA, isSigner: false, isWritable: false },
    { pubkey: params.poolA.reserveStake, isSigner: false, isWritable: true },
    { pubkey: params.poolA.managerFeeAccount, isSigner: false, isWritable: true },
    { pubkey: params.poolB.mint, isSigner: false, isWritable: true },
    { pubkey: params.poolB.tokenProgram, isSigner: false, isWritable: false },
    { pubkey: params.poolB.stakePoolProgram, isSigner: false, isWritable: false },
    { pubkey: params.poolB.stakePool, isSigner: false, isWritable: true },
    { pubkey: waB, isSigner: false, isWritable: false },
    { pubkey: params.poolB.reserveStake, isSigner: false, isWritable: true },
    { pubkey: params.poolB.managerFeeAccount, isSigner: false, isWritable: true },
    { pubkey: refB, isSigner: false, isWritable: true },
    ...buildRouterSinkTail(params.payer, programId),
  ]
  return new TransactionInstruction({
    programId,
    keys,
    data: Buffer.concat([Buffer.from([36]), u64le(params.amountIn), u64le(params.minOut)]),
  })
}

function ixBurnToToroSolSink(params: {
  funder: PublicKey
  lamports: bigint
  minTorosolBurned: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const [sinkPda] = deriveTorosolSinkPda(programId)
  const sinkAta = getAssociatedTokenAddressSync(TOROSOL_MINT, sinkPda, true, TOKEN_2022_PROGRAM_ID)
  const [toroWa] = deriveStakePoolWithdrawAuthority(TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM)

  return new TransactionInstruction({
    programId,
    keys: withEventCpi(
      [
        { pubkey: params.funder, isSigner: true, isWritable: true },
        { pubkey: configPda, isSigner: false, isWritable: true },
        { pubkey: sinkPda, isSigner: false, isWritable: true },
        { pubkey: sinkAta, isSigner: false, isWritable: true },
        { pubkey: TOROSOL_STAKE_POOL_PROGRAM, isSigner: false, isWritable: false },
        { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: true },
        { pubkey: toroWa, isSigner: false, isWritable: false },
        { pubkey: TOROSOL_RESERVE_STAKE, isSigner: false, isWritable: true },
        { pubkey: TOROSOL_MANAGER_FEE_ATA, isSigner: false, isWritable: true },
        { pubkey: sinkAta, isSigner: false, isWritable: true },
        { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
        { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
        { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
      ],
      programId,
    ),
    data: Buffer.concat([Buffer.from([3]), u64le(params.lamports), u64le(params.minTorosolBurned)]),
  })
}

function ixBurnToroSolSink(params: {
  authority: PublicKey
  sourceTorosolAta: PublicKey
  amount: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  return new TransactionInstruction({
    programId,
    keys: withEventCpi(
      [
        { pubkey: params.authority, isSigner: true, isWritable: false },
        { pubkey: configPda, isSigner: false, isWritable: true },
        { pubkey: params.sourceTorosolAta, isSigner: false, isWritable: true },
        { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
        { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
      ],
      programId,
    ),
    data: Buffer.concat([Buffer.from([4]), u64le(params.amount)]),
  })
}

function ixCreateWrappedMint(params: {
  payer: PublicKey
  unwrappedMint: PublicKey
  unwrappedTokenProgram: PublicKey
  vaultId: bigint
  launchFeeTorosol: bigint
  payerTorosolAta: PublicKey
  parentWrapVault?: PublicKey
  aggroPreset?: number
  feeLeverMode?: number
  transferFeeBps?: number
  unwrapFeeBps?: number
  wrapReferralBps?: number
  creatorHarvestBps?: number
  protocolFeeBps?: number
  crankTipBps?: number
  burnShareBps?: number
  minHarvestThreshold?: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const pdas = deriveWrapVaultSubPdas(params.unwrappedMint, params.vaultId, programId)

  const baseKeys: AccountMeta[] = [
    { pubkey: params.payer, isSigner: true, isWritable: true },
    { pubkey: configPda, isSigner: false, isWritable: true },
    { pubkey: pdas.wrapVault, isSigner: false, isWritable: true },
    { pubkey: params.unwrappedMint, isSigner: false, isWritable: false },
    { pubkey: pdas.wrappedMint, isSigner: false, isWritable: true },
    { pubkey: pdas.escrow, isSigner: false, isWritable: true },
    { pubkey: pdas.feeVault, isSigner: false, isWritable: true },
    { pubkey: pdas.protocolFeeTreasury, isSigner: false, isWritable: true },
    { pubkey: params.unwrappedTokenProgram, isSigner: false, isWritable: false },
    { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
  ]
  const keys = withEventCpi(baseKeys, programId)

  // Remaining accounts for launch fee burn (exact live NAV via TOROSOL_STAKE_POOL) + optional parent WrapVault
  if (params.launchFeeTorosol > 0n) {
    keys.push(
      { pubkey: params.payerTorosolAta, isSigner: false, isWritable: true },
      { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
      { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: false },
    )
  }
  if (params.parentWrapVault) {
    keys.push({ pubkey: params.parentWrapVault, isSigner: false, isWritable: false })
  }

  // Exact CreateWrappedMintParams borsh layout (70 bytes + 1 disc + 8 vault_id = 79 bytes)
  const data = Buffer.concat([
    Buffer.from([10]),
    u64le(params.vaultId),
    Buffer.from([params.aggroPreset ?? 2, params.feeLeverMode ?? 2]), // MostAggro, Hybrid
    u16le(params.transferFeeBps ?? 200),
    u16le(50),
    u16le(500),
    u64le(0n), // max_fee = u64::MAX
    u16le(params.unwrapFeeBps ?? 25),
    u16le(params.wrapReferralBps ?? 25),
    u16le(params.creatorHarvestBps ?? 0),
    u16le(params.protocolFeeBps ?? 1000),
    u16le(params.crankTipBps ?? 150),
    u16le(params.burnShareBps ?? 6000),
    u64le(params.minHarvestThreshold ?? 100n),
    u64le(86_400n),
    u64le(10_000_000n),
    u64le(1_000n),
    u64le(params.launchFeeTorosol),
    Buffer.from([0, 1]), // enable_transfer_hook = 0 (DEX-safe), enable_slot_ref_fee = 1 (PR #1508!)
  ])
  return new TransactionInstruction({ programId, keys, data })
}

function ixInitWrapActorRef(params: {
  payer: PublicKey
  wrapVault: PublicKey
  actor: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [actorRef] = deriveActorRefPda(params.wrapVault, params.actor, programId)
  return new TransactionInstruction({
    programId,
    keys: [
      { pubkey: params.payer, isSigner: true, isWritable: true },
      { pubkey: params.wrapVault, isSigner: false, isWritable: false },
      { pubkey: params.actor, isSigner: false, isWritable: false },
      { pubkey: actorRef, isSigner: false, isWritable: true },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    ],
    data: Buffer.from([19]),
  })
}

function ixWrapTokens(params: {
  user: PublicKey
  unwrappedMint: PublicKey
  unwrappedTokenProgram: PublicKey
  vaultId: bigint
  userUnwrappedAta: PublicKey
  userWrappedAta: PublicKey
  referrerWrappedAta?: PublicKey
  amount: bigint
  minWrappedOut: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const pdas = deriveWrapVaultSubPdas(params.unwrappedMint, params.vaultId, programId)
  const [actorRef] = deriveActorRefPda(pdas.wrapVault, params.user, programId)
  const keys = withEventCpi(
    [
      { pubkey: params.user, isSigner: true, isWritable: false },
      { pubkey: pdas.wrapVault, isSigner: false, isWritable: true },
      { pubkey: params.unwrappedMint, isSigner: false, isWritable: true },
      { pubkey: pdas.wrappedMint, isSigner: false, isWritable: true },
      { pubkey: pdas.escrow, isSigner: false, isWritable: true },
      { pubkey: params.userUnwrappedAta, isSigner: false, isWritable: true },
      { pubkey: params.userWrappedAta, isSigner: false, isWritable: true },
      { pubkey: params.unwrappedTokenProgram, isSigner: false, isWritable: false },
      { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    ],
    programId,
  )
  // Mandatory PR #1508 remaining_accounts: [referrer_wrapped_ata, actor_ref, protocol_fee_treasury]
  keys.push(
    { pubkey: params.referrerWrappedAta ?? params.userWrappedAta, isSigner: false, isWritable: true },
    { pubkey: actorRef, isSigner: false, isWritable: true },
    { pubkey: pdas.protocolFeeTreasury, isSigner: false, isWritable: true },
  )
  return new TransactionInstruction({
    programId,
    keys,
    data: Buffer.concat([Buffer.from([11]), u64le(params.amount), u64le(params.minWrappedOut)]),
  })
}

function ixUnwrapTokens(params: {
  user: PublicKey
  unwrappedMint: PublicKey
  unwrappedTokenProgram: PublicKey
  vaultId: bigint
  userWrappedAta: PublicKey
  userUnwrappedAta: PublicKey
  amount: bigint
  minUnwrappedOut: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const pdas = deriveWrapVaultSubPdas(params.unwrappedMint, params.vaultId, programId)
  const [actorRef] = deriveActorRefPda(pdas.wrapVault, params.user, programId)
  const keys = withEventCpi(
    [
      { pubkey: params.user, isSigner: true, isWritable: false },
      { pubkey: pdas.wrapVault, isSigner: false, isWritable: true },
      { pubkey: params.unwrappedMint, isSigner: false, isWritable: false },
      { pubkey: pdas.wrappedMint, isSigner: false, isWritable: true },
      { pubkey: pdas.escrow, isSigner: false, isWritable: true },
      { pubkey: params.userWrappedAta, isSigner: false, isWritable: true },
      { pubkey: params.userUnwrappedAta, isSigner: false, isWritable: true },
      { pubkey: params.unwrappedTokenProgram, isSigner: false, isWritable: false },
      { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    ],
    programId,
  )
  keys.push({ pubkey: actorRef, isSigner: false, isWritable: true })
  return new TransactionInstruction({
    programId,
    keys,
    data: Buffer.concat([Buffer.from([12]), u64le(params.amount), u64le(params.minUnwrappedOut)]),
  })
}

function ixRegisterOrLaunchLst(params: {
  payer: PublicKey
  stakePool: PublicKey
  lstMint: PublicKey
  payerTorosolAta: PublicKey
  torosolLaunchFeeAmount: bigint
  stakePoolProgram?: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const spProg = params.stakePoolProgram ?? TOROSOL_STAKE_POOL_PROGRAM
  const [configPda] = deriveProtocolConfigPda(programId)
  const [launchedLst] = deriveLaunchedLstPda(params.lstMint, programId)
  const [withdrawAuth] = deriveStakePoolWithdrawAuthority(params.stakePool, spProg)
  const [sinkPda] = deriveTorosolSinkPda(programId)
  const [toroWa] = deriveStakePoolWithdrawAuthority(TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM)

  const keys = withEventCpi(
    [
      { pubkey: params.payer, isSigner: true, isWritable: true },
      { pubkey: configPda, isSigner: false, isWritable: true },
      { pubkey: launchedLst, isSigner: false, isWritable: true },
      { pubkey: spProg, isSigner: false, isWritable: false },
      { pubkey: params.stakePool, isSigner: false, isWritable: false },
      { pubkey: withdrawAuth, isSigner: false, isWritable: false },
      { pubkey: params.lstMint, isSigner: false, isWritable: false },
      { pubkey: TOROSOL_MINT, isSigner: false, isWritable: false },
      { pubkey: sinkPda, isSigner: false, isWritable: true },
      { pubkey: params.payerTorosolAta, isSigner: false, isWritable: true },
      { pubkey: TOROSOL_STAKE_POOL_PROGRAM, isSigner: false, isWritable: false },
      { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: true },
      { pubkey: toroWa, isSigner: false, isWritable: false },
      { pubkey: TOROSOL_RESERVE_STAKE, isSigner: false, isWritable: true },
      { pubkey: TOROSOL_MANAGER_FEE_ATA, isSigner: false, isWritable: true },
      { pubkey: params.payerTorosolAta, isSigner: false, isWritable: true },
      { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
      { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    ],
    programId,
  )

  const data = Buffer.concat([
    Buffer.from([1]),
    Buffer.from([2, 2]), // MostAggro, Hybrid
    u16le(200), // creator_harvest_bps = 2%
    u16le(6000), // burn_share_bps = 60%
    u64le(1_000n), // min_harvest_threshold
    u32le(1), // min_crank_cooldown_secs
    Buffer.from([1]), // pay_in_torosol = 1 (direct burnt-toroSOL burn!)
    u64le(params.torosolLaunchFeeAmount),
    u64le(1n), // min_torosol_burned
    Buffer.from([0]), // allow_transfer_hook = 0 (DEX-safe)
  ])
  return new TransactionInstruction({ programId, keys, data })
}

function ixDepositSolWithReferral(params: {
  depositor: PublicKey
  lstMint: PublicKey
  stakePool: PublicKey
  reserveStake: PublicKey
  managerFeeAccount: PublicKey
  referrerLstAta: PublicKey
  depositorLstAta: PublicKey
  lamports: bigint
  minLstOut: bigint
  stakePoolProgram?: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const spProg = params.stakePoolProgram ?? TOROSOL_STAKE_POOL_PROGRAM
  const [configPda] = deriveProtocolConfigPda(programId)
  const [launchedLst] = deriveLaunchedLstPda(params.lstMint, programId)
  const [actorRef] = deriveActorRefPda(params.lstMint, params.depositor, programId)
  const [withdrawAuth] = deriveStakePoolWithdrawAuthority(params.stakePool, spProg)
  const [sinkPda] = deriveTorosolSinkPda(programId)
  const sinkAta = getAssociatedTokenAddressSync(TOROSOL_MINT, sinkPda, true, TOKEN_2022_PROGRAM_ID)
  const [toroWa] = deriveStakePoolWithdrawAuthority(TOROSOL_STAKE_POOL, TOROSOL_STAKE_POOL_PROGRAM)

  const keys = withEventCpi(
    [
      { pubkey: params.depositor, isSigner: true, isWritable: true },
      { pubkey: configPda, isSigner: false, isWritable: true },
      { pubkey: launchedLst, isSigner: false, isWritable: true },
      { pubkey: actorRef, isSigner: false, isWritable: true },
      { pubkey: spProg, isSigner: false, isWritable: false },
      { pubkey: params.stakePool, isSigner: false, isWritable: true },
      { pubkey: withdrawAuth, isSigner: false, isWritable: false },
      { pubkey: params.reserveStake, isSigner: false, isWritable: true },
      { pubkey: params.managerFeeAccount, isSigner: false, isWritable: true },
      { pubkey: params.referrerLstAta, isSigner: false, isWritable: true },
      { pubkey: params.depositorLstAta, isSigner: false, isWritable: true },
      { pubkey: params.lstMint, isSigner: false, isWritable: true },
      { pubkey: sinkPda, isSigner: false, isWritable: true },
      { pubkey: sinkAta, isSigner: false, isWritable: true },
      { pubkey: TOROSOL_STAKE_POOL_PROGRAM, isSigner: false, isWritable: false },
      { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: true },
      { pubkey: toroWa, isSigner: false, isWritable: false },
      { pubkey: TOROSOL_RESERVE_STAKE, isSigner: false, isWritable: true },
      { pubkey: TOROSOL_MANAGER_FEE_ATA, isSigner: false, isWritable: true },
      { pubkey: TOROSOL_MINT, isSigner: false, isWritable: true },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
      { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    ],
    programId,
  )
  return new TransactionInstruction({
    programId,
    keys,
    data: Buffer.concat([Buffer.from([9]), u64le(params.lamports), u64le(params.minLstOut)]),
  })
}

function ixBootstrapMandatoryToroSolPool(params: {
  payer: PublicKey
  assetMint: PublicKey
  backingAccount: PublicKey
  whirlpool: PublicKey
  position: PublicKey
  positionTokenAccount: PublicKey
  pairAssetAta: PublicKey
  pairTorosolAta: PublicKey
  tickSpacing: number
  pairKind: 0 | 1 // 0 = StakePoolLst, 1 = WrappedAsset
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [configPda] = deriveProtocolConfigPda(programId)
  const [managedPair] = deriveManagedPairPda(params.assetMint, programId)
  const [, solBridgeBump] = derivePairSolBridgePda(managedPair, programId)
  const width = params.tickSpacing * 16

  const keys = withEventCpi(
    [
      { pubkey: params.payer, isSigner: true, isWritable: true },
      { pubkey: params.payer, isSigner: true, isWritable: false }, // creator
      { pubkey: configPda, isSigner: false, isWritable: true },
      { pubkey: params.assetMint, isSigner: false, isWritable: false },
      { pubkey: params.backingAccount, isSigner: false, isWritable: false },
      { pubkey: TOROSOL_STAKE_POOL, isSigner: false, isWritable: false },
      { pubkey: params.whirlpool, isSigner: false, isWritable: false },
      { pubkey: params.position, isSigner: false, isWritable: false },
      { pubkey: params.positionTokenAccount, isSigner: false, isWritable: false },
      { pubkey: params.pairAssetAta, isSigner: false, isWritable: false },
      { pubkey: params.pairTorosolAta, isSigner: false, isWritable: false },
      { pubkey: params.pairAssetAta, isSigner: false, isWritable: false }, // creator_fee_asset_ata (0 creator_harvest_bps)
      { pubkey: params.pairTorosolAta, isSigner: false, isWritable: false }, // creator_fee_torosol_ata
      { pubkey: managedPair, isSigner: false, isWritable: true },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    ],
    programId,
  )

  // Exact BootstrapPairArgs borsh layout (54 bytes + 1 disc = 55 bytes)
  const data = Buffer.concat([
    Buffer.from([20]),
    Buffer.from([params.pairKind, 2, 2, 2]), // pair_kind, MostAggro, Hybrid, Hybrid
    u16le(6000), // burn_bps
    u16le(0), // creator_harvest_bps
    u16le(150), // crank_tip_bps
    i32le(width),
    i32le(width),
    i32le(params.tickSpacing * 2),
    u64le(10n), // min_rebalance_slots
    u64le(100n), // slot_ref_min_amount
    u64le(10n), // min_harvest_threshold
    u16le(500), // max_spot_twap_dev_bps
    u32le(0), // flags (no config fee_authority required)
    Buffer.from([solBridgeBump]),
  ])
  return new TransactionInstruction({ programId, keys, data })
}

function ixSwapManagedPair(params: {
  trader: PublicKey
  managedPair: PublicKey
  assetMint: PublicKey
  whirlpool: PublicKey
  traderAtaA: PublicKey
  traderAtaB: PublicKey
  pairAssetAta: PublicKey
  pairTorosolAta: PublicKey
  tokenVaultA: PublicKey
  tokenVaultB: PublicKey
  tickSpacing: number
  currentTick: number
  aToB: boolean
  amountIn: bigint
  minAmountOut: bigint
  sqrtPriceLimit: bigint
  programId?: PublicKey
}): TransactionInstruction {
  const programId = params.programId ?? TORO_PROTOCOL_PROGRAM_ID
  const [actorRef] = deriveActorRefPda(params.managedPair, params.trader, programId)
  const ticksInArray = params.tickSpacing * 88
  const start0 = tickArrayStartIndex(params.currentTick, params.tickSpacing)
  const dir = params.aToB ? -1 : 1
  const ta0 = deriveWhirlpoolTickArrayPda(params.whirlpool, start0)
  const ta1 = deriveWhirlpoolTickArrayPda(params.whirlpool, start0 + dir * ticksInArray)
  const ta2 = deriveWhirlpoolTickArrayPda(params.whirlpool, start0 + dir * 2 * ticksInArray)
  const oracle = deriveWhirlpoolOraclePda(params.whirlpool)

  const keys = withEventCpi(
    [
      { pubkey: params.trader, isSigner: true, isWritable: true },
      { pubkey: params.managedPair, isSigner: false, isWritable: true },
      { pubkey: actorRef, isSigner: false, isWritable: true },
      { pubkey: params.assetMint, isSigner: false, isWritable: false },
      { pubkey: TOROSOL_MINT, isSigner: false, isWritable: false },
      { pubkey: params.whirlpool, isSigner: false, isWritable: true },
      { pubkey: params.traderAtaA, isSigner: false, isWritable: true },
      { pubkey: params.traderAtaB, isSigner: false, isWritable: true },
      { pubkey: params.pairAssetAta, isSigner: false, isWritable: true },
      { pubkey: params.pairTorosolAta, isSigner: false, isWritable: true },
      { pubkey: params.tokenVaultA, isSigner: false, isWritable: true },
      { pubkey: params.tokenVaultB, isSigner: false, isWritable: true },
      { pubkey: ta0, isSigner: false, isWritable: true },
      { pubkey: ta1, isSigner: false, isWritable: true },
      { pubkey: ta2, isSigner: false, isWritable: true },
      { pubkey: oracle, isSigner: false, isWritable: true },
      { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: MEMO_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: ORCA_WHIRLPOOL_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    ],
    programId,
  )

  const data = Buffer.concat([
    Buffer.from([27]),
    u64le(params.amountIn),
    u64le(params.minAmountOut),
    u128le(params.sqrtPriceLimit),
    Buffer.from([params.aToB ? 1 : 0, 0, 0]),
  ])
  return new TransactionInstruction({ programId, keys, data })
}

// =============================================================================
// Self-Contained Sanctum StakePool & Orca Whirlpool Setup Instruction Builders
// =============================================================================

function ixSanctumInitialize(args: {
  stakePool: PublicKey
  manager: PublicKey
  validatorList: PublicKey
  reserveStake: PublicKey
  poolMint: PublicKey
  managerFeeAccount: PublicKey
  maxValidators: number
}): TransactionInstruction {
  const [withdrawAuth] = deriveStakePoolWithdrawAuthority(args.stakePool, TOROSOL_STAKE_POOL_PROGRAM)
  const zeroFee = Buffer.concat([u64le(100n), u64le(0n)])
  const data = Buffer.concat([
    Buffer.from([0]),
    zeroFee, // epoch_fee = 0
    zeroFee, // withdrawal_fee = 0
    zeroFee, // deposit_fee = 0
    Buffer.from([0]), // referral_fee = 0%
    u32le(args.maxValidators),
  ])
  return new TransactionInstruction({
    programId: TOROSOL_STAKE_POOL_PROGRAM,
    keys: [
      { pubkey: args.stakePool, isSigner: false, isWritable: true },
      { pubkey: args.manager, isSigner: true, isWritable: false },
      { pubkey: args.manager, isSigner: false, isWritable: false },
      { pubkey: withdrawAuth, isSigner: false, isWritable: false },
      { pubkey: args.validatorList, isSigner: false, isWritable: true },
      { pubkey: args.reserveStake, isSigner: false, isWritable: false },
      { pubkey: args.poolMint, isSigner: false, isWritable: true },
      { pubkey: args.managerFeeAccount, isSigner: false, isWritable: true },
      { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    ],
    data,
  })
}

function ixOrcaInitializePoolV2(args: {
  config: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  tokenProgramA: PublicKey
  tokenProgramB: PublicKey
  funder: PublicKey
  tokenVaultA: PublicKey
  tokenVaultB: PublicKey
  tickSpacing: number
  initialSqrtPrice: bigint
}): TransactionInstruction {
  const whirlpool = deriveOrcaWhirlpoolPda(args.config, args.mintA, args.mintB, args.tickSpacing)
  const feeTier = deriveOrcaFeeTierPda(args.config, args.tickSpacing)
  const badgeA = deriveOrcaTokenBadgePda(args.config, args.mintA)
  const badgeB = deriveOrcaTokenBadgePda(args.config, args.mintB)
  return new TransactionInstruction({
    programId: ORCA_WHIRLPOOL_PROGRAM_ID,
    keys: [
      { pubkey: args.config, isSigner: false, isWritable: false },
      { pubkey: args.mintA, isSigner: false, isWritable: false },
      { pubkey: args.mintB, isSigner: false, isWritable: false },
      { pubkey: badgeA, isSigner: false, isWritable: false },
      { pubkey: badgeB, isSigner: false, isWritable: false },
      { pubkey: args.funder, isSigner: true, isWritable: true },
      { pubkey: whirlpool, isSigner: false, isWritable: true },
      { pubkey: args.tokenVaultA, isSigner: true, isWritable: true },
      { pubkey: args.tokenVaultB, isSigner: true, isWritable: true },
      { pubkey: feeTier, isSigner: false, isWritable: false },
      { pubkey: args.tokenProgramA, isSigner: false, isWritable: false },
      { pubkey: args.tokenProgramB, isSigner: false, isWritable: false },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
      { pubkey: SYSVAR_RENT_PUBKEY, isSigner: false, isWritable: false },
    ],
    data: Buffer.concat([ORCA_DISC.initializePoolV2, u16le(args.tickSpacing), u128le(args.initialSqrtPrice)]),
  })
}

function ixOrcaInitializeDynamicTickArray(args: {
  whirlpool: PublicKey
  funder: PublicKey
  startTickIndex: number
}): TransactionInstruction {
  const tickArray = deriveWhirlpoolTickArrayPda(args.whirlpool, args.startTickIndex)
  return new TransactionInstruction({
    programId: ORCA_WHIRLPOOL_PROGRAM_ID,
    keys: [
      { pubkey: args.whirlpool, isSigner: false, isWritable: false },
      { pubkey: args.funder, isSigner: true, isWritable: true },
      { pubkey: tickArray, isSigner: false, isWritable: true },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
    ],
    data: Buffer.concat([ORCA_DISC.initializeDynamicTickArray, i32le(args.startTickIndex), Buffer.from([1])]),
  })
}

function ixOrcaOpenPositionT22(args: {
  funder: PublicKey
  owner: PublicKey
  positionMint: PublicKey
  whirlpool: PublicKey
  tickLower: number
  tickUpper: number
}): TransactionInstruction {
  const position = deriveWhirlpoolPositionPda(args.positionMint)
  const posAta = getAssociatedTokenAddressSync(args.positionMint, args.owner, true, TOKEN_2022_PROGRAM_ID)
  return new TransactionInstruction({
    programId: ORCA_WHIRLPOOL_PROGRAM_ID,
    keys: [
      { pubkey: args.funder, isSigner: true, isWritable: true },
      { pubkey: args.owner, isSigner: false, isWritable: false },
      { pubkey: position, isSigner: false, isWritable: true },
      { pubkey: args.positionMint, isSigner: true, isWritable: true },
      { pubkey: posAta, isSigner: false, isWritable: true },
      { pubkey: args.whirlpool, isSigner: false, isWritable: false },
      { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
      { pubkey: ASSOCIATED_TOKEN_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: ORCA_NFT_UPDATE_AUTH, isSigner: false, isWritable: false },
    ],
    data: Buffer.concat([
      ORCA_DISC.openPositionWithTokenExtensions,
      i32le(args.tickLower),
      i32le(args.tickUpper),
      Buffer.from([0]), // with_token_metadata = false (cheaper rent for E2E)
    ]),
  })
}

function ixOrcaIncreaseLiquidityV2(args: {
  whirlpool: PublicKey
  tokenProgramA: PublicKey
  tokenProgramB: PublicKey
  positionAuthority: PublicKey
  position: PublicKey
  positionTokenAccount: PublicKey
  mintA: PublicKey
  mintB: PublicKey
  ownerAtaA: PublicKey
  ownerAtaB: PublicKey
  vaultA: PublicKey
  vaultB: PublicKey
  tickArrayLower: PublicKey
  tickArrayUpper: PublicKey
  liquidity: bigint
  tokenMaxA: bigint
  tokenMaxB: bigint
}): TransactionInstruction {
  return new TransactionInstruction({
    programId: ORCA_WHIRLPOOL_PROGRAM_ID,
    keys: [
      { pubkey: args.whirlpool, isSigner: false, isWritable: true },
      { pubkey: args.tokenProgramA, isSigner: false, isWritable: false },
      { pubkey: args.tokenProgramB, isSigner: false, isWritable: false },
      { pubkey: MEMO_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: args.positionAuthority, isSigner: true, isWritable: false },
      { pubkey: args.position, isSigner: false, isWritable: true },
      { pubkey: args.positionTokenAccount, isSigner: false, isWritable: false },
      { pubkey: args.mintA, isSigner: false, isWritable: false },
      { pubkey: args.mintB, isSigner: false, isWritable: false },
      { pubkey: args.ownerAtaA, isSigner: false, isWritable: true },
      { pubkey: args.ownerAtaB, isSigner: false, isWritable: true },
      { pubkey: args.vaultA, isSigner: false, isWritable: true },
      { pubkey: args.vaultB, isSigner: false, isWritable: true },
      { pubkey: args.tickArrayLower, isSigner: false, isWritable: true },
      { pubkey: args.tickArrayUpper, isSigner: false, isWritable: true },
    ],
    data: Buffer.concat([
      ORCA_DISC.increaseLiquidityV2,
      u128le(args.liquidity),
      u64le(args.tokenMaxA),
      u64le(args.tokenMaxB),
      Buffer.from([0]),
    ]),
  })
}

// =============================================================================
// Truncation-Proof `emit_cpi!` Event Decoder & Receipt Cataloguer
// =============================================================================

export interface DecodedEmitCpiEvent {
  eventName: string
  discriminatorHex: string
  payloadBytes: number
}

export interface E2eTxReceipt {
  stepId: string
  stepNumber: number
  title: string
  discrims: number[]
  status: 'planned' | 'simulated' | 'confirmed' | 'skipped_already_initialized'
  wireBytes: number
  headerHex: string
  fitsV1Limit: boolean
  unitsConsumed: number
  signature?: string
  solscanUrl?: string
  events: DecodedEmitCpiEvent[]
  notes?: string
}

export interface E2eCatalog {
  schemaVersion: '1.0.0'
  generatedAt: string
  mode: 'DRY_RUN_PLAN' | 'MAINNET_LIVE'
  programId: string
  deploy: typeof GATE2_DEPLOY_METADATA
  payer: string
  budget: {
    solDeployFloor: number
    maxTotalE2eSpendSol: number
    startBalanceSol: number
    endBalanceSol: number
    netSpentSol: number
  }
  addresses: {
    protocolConfig: string
    torosolSinkPda: string
    torosolSinkAta: string
    routerConfig: string
    routerFeeVault: string
    referenceWhirlpool: string
    usdcMint: string
    toroUsdcVault?: string
    toroUsdcMint?: string
    toroUsdcEscrow?: string
    toro2UsdcVault?: string
    toro2UsdcMint?: string
    toro2UsdcEscrow?: string
    launchedLstMint?: string
    launchedLstPda?: string
    launchedLstStakePool?: string
    managedPairPda?: string
    coreWhirlpool?: string
    corePosition?: string
    widthWhirlpool?: string
    widthPosition?: string
  }
  proofs: {
    toroUsdcWrapDepth?: number
    toro2UsdcWrapDepth?: number
    toroUsdcNavBefore?: number
    toroUsdcNavAfter?: number
    toro2UsdcNavBefore?: number
    toro2UsdcNavAfter?: number
    stackedUsdcFloorMultiplier?: number
    launchedLstNavBefore?: number
    launchedLstNavAfter?: number
    torosolFunEventsIndexed?: number
    torosolFunAssetsCount?: number
    keeperDiscovered?: {
      hasConfig: boolean
      launchedLsts: number
      wrapVaults: number
      managedPairs: number
      plannedActions: number
    }
  }
  receipts: E2eTxReceipt[]
}

function decodeEmitCpiFromInnerInstructions(
  innerInstructions: Array<{ instructions: Array<{ data?: string }> }> | null | undefined,
): DecodedEmitCpiEvent[] {
  const out: DecodedEmitCpiEvent[] = []
  if (!innerInstructions) return out
  for (const group of innerInstructions) {
    for (const ix of group.instructions ?? []) {
      if (!ix.data) continue
      try {
        const raw = bs58.decode(ix.data)
        if (raw.length < 16) continue
        let tagMatch = true
        for (let i = 0; i < 8; i += 1) {
          if (raw[i] !== EVENT_IX_TAG_LE[i]) {
            tagMatch = false
            break
          }
        }
        if (!tagMatch) continue
        const discHex = Buffer.from(raw.subarray(8, 16)).toString('hex')
        const eventName = EVENT_DISCRIM_MAP.get(discHex) ?? `UnknownEvent_${discHex}`
        out.push({ eventName, discriminatorHex: discHex, payloadBytes: raw.length - 16 })
      } catch {
        // Ignore non-base58 inner ix entries
      }
    }
  }
  return out
}

function renderReceiptsMarkdown(catalog: E2eCatalog): string {
  const lines: string[] = [
    '# toro-protocol Mainnet Gate 3 E2E Receipts',
    '',
    `- **Mode**: \`${catalog.mode}\``,
    `- **Generated**: \`${catalog.generatedAt}\``,
    `- **Program ID**: \`${catalog.programId}\` ([Solscan](https://solscan.io/account/${catalog.programId}))`,
    `- **ProgramData**: \`${catalog.deploy.programData}\` (Upgrade Authority: \`${catalog.deploy.upgradeAuthority}\`, Slot: \`${catalog.deploy.deployedSlot}\`, \`${catalog.deploy.binaryBytes} B\`, SHA-256: \`${catalog.deploy.binarySha256}\`)`,
    `- **Gate 2 Deploy Tx**: [\`${catalog.deploy.deploySignature}\`](${catalog.deploy.deploySolscanUrl})`,
    `- **Payer**: \`${catalog.payer}\``,
    `- **Budget**: Start \`${catalog.budget.startBalanceSol.toFixed(6)} SOL\` -> End \`${catalog.budget.endBalanceSol.toFixed(6)} SOL\` | Net Spent \`${catalog.budget.netSpentSol.toFixed(6)} SOL\` (Cap \`<= ${catalog.budget.maxTotalE2eSpendSol} SOL\`, Floor \`>= ${catalog.budget.solDeployFloor} SOL\`)`,
    '',
    '## Deployed Mainnet Addresses & PDAs',
    '',
    '| Entity | Address | Solscan |',
    '| --- | --- | --- |',
  ]

  for (const [k, v] of Object.entries(catalog.addresses)) {
    if (!v) continue
    lines.push(`| \`${k}\` | \`${v}\` | [View](https://solscan.io/account/${v}) |`)
  }

  lines.push(
    '',
    '## On-Chain NAV & Recursive PR #694 Shield Stacking Proofs',
    '',
    `- **\`toroUSDC\` (depth ${catalog.proofs.toroUsdcWrapDepth ?? 1})**: \`${catalog.proofs.toroUsdcNavBefore?.toFixed(6) ?? 'planned'} -> ${catalog.proofs.toroUsdcNavAfter?.toFixed(6) ?? 'planned'} USDC\``,
    `- **\`toro2USDC\` (depth ${catalog.proofs.toro2UsdcWrapDepth ?? 2})**: \`${catalog.proofs.toro2UsdcNavBefore?.toFixed(6) ?? 'planned'} -> ${catalog.proofs.toro2UsdcNavAfter?.toFixed(6) ?? 'planned'} toroUSDC\``,
    `- **Stacked USDC Floor Multiplier**: \`${catalog.proofs.stackedUsdcFloorMultiplier?.toFixed(6) ?? 'planned'}x USDC\``,
    `- **Launched T22 StakePool LST NAV**: \`${catalog.proofs.launchedLstNavBefore?.toFixed(6) ?? 'planned'} -> ${catalog.proofs.launchedLstNavAfter?.toFixed(6) ?? 'planned'} SOL\``,
    `- **\`torosol.fun\` Indexer**: events=\`${catalog.proofs.torosolFunEventsIndexed ?? 0}\`, assets=\`${catalog.proofs.torosolFunAssetsCount ?? 0}\``,
    '',
    '## Transaction Receipts (`1x <= 4,096 B` `0x81` `TransactionV1`)',
    '',
    '| Step | Title | Discrims | Status | Wire | CU | `emit_cpi!` Events | Receipt |',
    '| --- | --- | --- | --- | --- | --- | --- | --- |',
  )

  for (const r of catalog.receipts) {
    const evList = r.events.length > 0 ? r.events.map((e) => `\`${e.eventName}\``).join(', ') : '-'
    const link = r.solscanUrl ? `[${r.signature?.slice(0, 10)}...](${r.solscanUrl})` : '-'
    lines.push(
      `| ${r.stepNumber} (\`${r.stepId}\`) | ${r.title} | \`${r.discrims.join(',')}\` | \`${r.status}\` | \`${r.headerHex} ${r.wireBytes}B\` | \`${r.unitsConsumed}\` | ${evList} | ${link} |`,
    )
  }
  lines.push('')
  return lines.join('\n')
}

async function fetchAndDecodeEventsRpc(rpcUrl: string, signature: string): Promise<DecodedEmitCpiEvent[]> {
  for (let attempt = 0; attempt < 5; attempt += 1) {
    try {
      const res = await fetch(rpcUrl, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          jsonrpc: '2.0',
          id: 1,
          method: 'getTransaction',
          params: [signature, { encoding: 'json', commitment: 'confirmed', maxSupportedTransactionVersion: 1 }],
        }),
      })
      if (res.ok) {
        const body = (await res.json()) as {
          result?: {
            meta?: {
              innerInstructions?: Array<{ instructions: Array<{ data?: string }> }>
              logMessages?: string[]
            }
          }
        }
        if (body.result?.meta) {
          return decodeEmitCpiFromInnerInstructions(body.result.meta.innerInstructions)
        }
      }
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 1_200))
  }
  return []
}

// =============================================================================
// Transaction V1 Preflight / Execute Runner with Strict Budget & Floor Guard
// =============================================================================

async function submitOrSimulateStep(params: {
  connection: Connection
  rpcUrl: string
  payer: Keypair
  extraSigners?: Keypair[]
  instructions: TransactionInstruction[]
  stepId: string
  stepNumber: number
  title: string
  discrims: number[]
  execute: boolean
  planOnly: boolean
  recentBlockhash: string
  lastValidBlockHeight: number
  cuLimit?: number
  priorityFeeLamports?: bigint
  notes?: string
}): Promise<E2eTxReceipt> {
  const compiled = compileAndSignTransactionV1({
    feePayer: params.payer,
    extraSigners: params.extraSigners,
    recentBlockhash: params.recentBlockhash,
    instructions: params.instructions,
    config: {
      computeUnitLimit: params.cuLimit ?? 400_000,
      priorityFeeLamports: params.priorityFeeLamports ?? 5_000n,
    },
  })
  const wire = inspectTransactionV1Wire(compiled.signedTxBytes)
  if (!wire.ok || wire.versionByte !== V1_VERSION_PREFIX || wire.totalBytes > V1_MAX_TX_BYTES) {
    throw new Error(
      `Step ${params.stepId} violated 1x <= 4,096 B 0x81 TransactionV1 invariant (bytes=${wire.totalBytes}, ver=0x${wire.versionByte.toString(16)})`,
    )
  }

  const baseReceipt: E2eTxReceipt = {
    stepId: params.stepId,
    stepNumber: params.stepNumber,
    title: params.title,
    discrims: params.discrims,
    status: 'planned',
    wireBytes: wire.totalBytes,
    headerHex: `0x${wire.versionByte.toString(16)}`,
    fitsV1Limit: wire.fitsV1Limit,
    unitsConsumed: 0,
    events: [],
    notes: params.notes,
  }

  if (params.planOnly) {
    return baseReceipt
  }

  // Mandatory preflight simulation (sigVerify=true)
  const sim = await simulateTransactionV1(params.rpcUrl, compiled.signedTxBytes)
  baseReceipt.unitsConsumed = sim.unitsConsumed
  if (!sim.ok) {
    throw new Error(
      `Preflight simulation FAILED on ${params.stepId}: ${JSON.stringify(sim.err)}\nLogs:\n${sim.logs.slice(-12).join('\n')}`,
    )
  }
  baseReceipt.status = 'simulated'

  if (!params.execute) {
    return baseReceipt
  }

  const sig = await sendTransactionV1(params.rpcUrl, compiled.signedTxBytes)
  await params.connection.confirmTransaction(
    { signature: sig, blockhash: params.recentBlockhash, lastValidBlockHeight: params.lastValidBlockHeight },
    'confirmed',
  )

  // Fetch confirmed transaction via raw JSON-RPC (version-1 safe!) to decode truncation-proof `emit_cpi!` events
  const decodedEvents = await fetchAndDecodeEventsRpc(params.rpcUrl, sig)

  baseReceipt.status = 'confirmed'
  baseReceipt.signature = sig
  baseReceipt.solscanUrl = `https://solscan.io/tx/${sig}`
  baseReceipt.events = decodedEvents
  return baseReceipt
}

// =============================================================================
// Live Helpers: Price Feed, StakePool NAV, and Jupiter SOL -> USDC Acquisition
// =============================================================================

async function fetchLiveMarketPricing(connection: Connection): Promise<{ navSolPerToro: number; solUsd: number }> {
  let navSolPerToro = 2.138
  let solUsd = 85.0

  // 1. Live on-chain toroSOL StakePool NAV (offsets 258 total_lamports, 266 pool_token_supply)
  try {
    const spInfo = await connection.getAccountInfo(TOROSOL_STAKE_POOL, 'confirmed')
    if (spInfo && spInfo.data.length >= 274) {
      const totalLamports = spInfo.data.readBigUInt64LE(258)
      const supply = spInfo.data.readBigUInt64LE(266)
      if (supply > 0n) navSolPerToro = Number(totalLamports) / Number(supply)
    }
  } catch {
    // Keep fallback
  }

  // 2. Live SOL/USD from torosol.fun/api/state
  try {
    const res = await fetch(`${DEFAULT_TOROSOL_API_BASE}/api/state`)
    if (res.ok) {
      const data = (await res.json()) as { solUsd?: number; navSol?: number }
      if (typeof data.solUsd === 'number' && data.solUsd > 1) solUsd = data.solUsd
      if (typeof data.navSol === 'number' && data.navSol > 0.5) navSolPerToro = data.navSol
    }
  } catch {
    // Keep fallback
  }
  return { navSolPerToro, solUsd }
}

async function fetchJupiterSolToUsdcIxs(
  payer: PublicKey,
  lamportsIn: bigint,
): Promise<TransactionInstruction[]> {
  const apiKey = process.env.JUPITER_API_KEY?.trim()
  const baseUrl = apiKey ? 'https://api.jup.ag' : DEFAULT_JUPITER_API
  const headers: Record<string, string> = { 'content-type': 'application/json' }
  if (apiKey) headers['x-api-key'] = apiKey

  const quoteUrl = `${baseUrl}/swap/v1/quote?inputMint=${WSOL_MINT.toBase58()}&outputMint=${USDC_MINT.toBase58()}&amount=${lamportsIn.toString()}&slippageBps=100&onlyDirectRoutes=true&asLegacyTransaction=true`
  const qRes = await fetch(quoteUrl, { headers })
  if (!qRes.ok) throw new Error(`Jupiter quote failed: HTTP ${qRes.status}`)
  const quoteResponse = await qRes.json()

  const sRes = await fetch(`${baseUrl}/swap/v1/swap-instructions`, {
    method: 'POST',
    headers,
    body: JSON.stringify({
      quoteResponse,
      userPublicKey: payer.toBase58(),
      wrapAndUnwrapSol: true,
      asLegacyTransaction: true,
    }),
  })
  if (!sRes.ok) throw new Error(`Jupiter swap-instructions failed: HTTP ${sRes.status}`)
  const body = (await sRes.json()) as {
    setupInstructions?: RawJupIx[]
    swapInstruction?: RawJupIx
    cleanupInstruction?: RawJupIx
  }
  const toIx = (raw: RawJupIx): TransactionInstruction =>
    new TransactionInstruction({
      programId: new PublicKey(raw.programId),
      keys: raw.accounts.map((a) => ({
        pubkey: new PublicKey(a.pubkey),
        isSigner: a.isSigner,
        isWritable: a.isWritable,
      })),
      data: Buffer.from(raw.data, 'base64'),
    })
  const ixs: TransactionInstruction[] = []
  for (const s of body.setupInstructions ?? []) ixs.push(toIx(s))
  if (body.swapInstruction) ixs.push(toIx(body.swapInstruction))
  if (body.cleanupInstruction) ixs.push(toIx(body.cleanupInstruction))
  return ixs
}

interface RawJupIx {
  programId: string
  accounts: Array<{ pubkey: string; isSigner: boolean; isWritable: boolean }>
  data: string
}

async function readTokenAmount(connection: Connection, account: PublicKey): Promise<bigint> {
  const info = await connection.getAccountInfo(account, 'confirmed')
  if (!info || info.data.length < 72) return 0n
  return info.data.readBigUInt64LE(64)
}

async function readMintSupply(connection: Connection, mint: PublicKey): Promise<bigint> {
  const info = await connection.getAccountInfo(mint, 'confirmed')
  if (!info || info.data.length < 44) return 0n
  return info.data.readBigUInt64LE(36)
}

// =============================================================================
// CLI Argument Parser (Fail-Closed: Requires BOTH DRY_RUN=0 AND --execute!)
// =============================================================================

export interface LitanyCliOptions {
  rpcUrl: string
  keypairPath?: string
  execute: boolean
  planOnly: boolean
  floorSol: number
  usdcVaultId: bigint
  usdc2VaultId: bigint
  help: boolean
}

export function parseLitanyCli(
  argv: string[],
  env: Record<string, string | undefined> = process.env,
): LitanyCliOptions {
  let rpcUrl = env.SOLANA_RPC_URL?.trim() || 'https://api.mainnet-beta.solana.com'
  let keypairPath = env.KEEPER_KEYPAIR_PATH?.trim() || env.TORO_E2E_KEYPAIR?.trim()
  let sawExecuteFlag = false
  let planOnly = false
  let floorSol = DEFAULT_SOL_DEPLOY_FLOOR_SOL
  let usdcVaultId = 1n
  let usdc2VaultId = 2n
  let help = false

  const nextVal = (idx: number, flag: string): string => {
    const v = argv[idx + 1]
    if (!v || v.startsWith('-')) throw new Error(`Missing value for ${flag}`)
    return v
  }

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    switch (arg) {
      case '-h':
      case '--help':
        help = true
        break
      case '--rpc':
        rpcUrl = nextVal(i, arg)
        i += 1
        break
      case '--keypair':
        keypairPath = nextVal(i, arg)
        i += 1
        break
      case '--execute':
        sawExecuteFlag = true
        break
      case '--plan-only':
        planOnly = true
        break
      case '--floor-sol':
        floorSol = Number(nextVal(i, arg))
        i += 1
        break
      case '--usdc-vault-id':
        usdcVaultId = BigInt(nextVal(i, arg))
        i += 1
        break
      case '--usdc2-vault-id':
        usdc2VaultId = BigInt(nextVal(i, arg))
        i += 1
        break
      default:
        throw new Error(`Unknown CLI flag: ${arg}`)
    }
  }

  // FAIL-CLOSED GATE: require BOTH DRY_RUN=0 AND --execute to ever submit live txs!
  if (sawExecuteFlag && env.DRY_RUN !== '0') {
    throw new Error('SAFETY BLOCK: --execute requires DRY_RUN=0 explicitly in the environment!')
  }
  if (sawExecuteFlag && planOnly) {
    throw new Error('Cannot pass both --execute and --plan-only')
  }

  return {
    rpcUrl,
    keypairPath,
    execute: sawExecuteFlag && env.DRY_RUN === '0',
    planOnly,
    floorSol,
    usdcVaultId,
    usdc2VaultId,
    help,
  }
}

// =============================================================================
// Full-Spec 7-Step Mainnet E2E Litany
// =============================================================================

async function main(): Promise<void> {
  const opts = parseLitanyCli(process.argv.slice(2), process.env)
  if (opts.help) {
    console.log(
      [
        'toro-protocol Gate 3 Full-Spec Mainnet E2E Litany & Receipt Cataloguer',
        `Program ID: ${TORO_PROTOCOL_PROGRAM_ID.toBase58()}`,
        '',
        'Usage:',
        '  DRY_RUN=1 bun run scripts/mainnet_e2e_litany.ts --plan-only',
        '  DRY_RUN=1 bun run scripts/mainnet_e2e_litany.ts --rpc <url> --keypair <path>',
        '  DRY_RUN=0 bun run scripts/mainnet_e2e_litany.ts --execute --rpc <url> --keypair <path>',
      ].join('\n'),
    )
    return
  }

  const repoRoot = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..')
  const receiptsJsonPath = path.join(repoRoot, 'receipts', 'mainnet_e2e_catalog.json')
  const receiptsMdPath = path.join(repoRoot, 'docs', 'MAINNET_E2E_RECEIPTS.md')

  const payer = opts.planOnly
    ? Keypair.generate()
    : loadKeeperKeypair({ keypairPath: opts.keypairPath, keypairJsonEnv: process.env.KEEPER_KEYPAIR_JSON })

  const connection = new Connection(opts.rpcUrl, 'confirmed')
  const programId = TORO_PROTOCOL_PROGRAM_ID
  const [protocolConfigPda] = deriveProtocolConfigPda(programId)
  const [sinkPda] = deriveTorosolSinkPda(programId)
  const sinkTorosolAta = getAssociatedTokenAddressSync(TOROSOL_MINT, sinkPda, true, TOKEN_2022_PROGRAM_ID)
  const [routerConfigPda] = deriveRouterConfigPda(programId)
  const [routerFeeVaultPda] = deriveRouterFeeVaultPda(programId)
  const payerTorosolAta = getAssociatedTokenAddressSync(TOROSOL_MINT, payer.publicKey, false, TOKEN_2022_PROGRAM_ID)
  const payerWsolAta = getAssociatedTokenAddressSync(WSOL_MINT, payer.publicKey, false, TOKEN_PROGRAM_ID)
  const payerUsdcAta = getAssociatedTokenAddressSync(USDC_MINT, payer.publicKey, false, TOKEN_PROGRAM_ID)

  // Deterministic wrap PDAs for Layer 1 (`USDC -> toroUSDC`) & Layer 2 (`toroUSDC -> toro2USDC`)
  const layer1Pdas = deriveWrapVaultSubPdas(USDC_MINT, opts.usdcVaultId, programId)
  const layer2Pdas = deriveWrapVaultSubPdas(layer1Pdas.wrappedMint, opts.usdc2VaultId, programId)
  const payerToroUsdcAta = getAssociatedTokenAddressSync(
    layer1Pdas.wrappedMint,
    payer.publicKey,
    false,
    TOKEN_2022_PROGRAM_ID,
  )
  const payerToro2UsdcAta = getAssociatedTokenAddressSync(
    layer2Pdas.wrappedMint,
    payer.publicKey,
    false,
    TOKEN_2022_PROGRAM_ID,
  )

  // Ephemeral keypairs for Step 5 (actual StakePool T22 LST) & Step 6 (0-custody Orca Whirlpools)
  const lstMintKp = Keypair.generate()
  const lstStakePoolKp = Keypair.generate()
  const lstValidatorListKp = Keypair.generate()
  const lstReserveStakeKp = Keypair.generate()
  const [launchedLstPda] = deriveLaunchedLstPda(lstMintKp.publicKey, programId)
  const [lstWithdrawAuth] = deriveStakePoolWithdrawAuthority(lstStakePoolKp.publicKey, TOROSOL_STAKE_POOL_PROGRAM)
  const [managedPairPda] = deriveManagedPairPda(layer1Pdas.wrappedMint, programId)

  let startBalanceSol = 0
  let recentBlockhash = Keypair.generate().publicKey.toBase58()
  let lastValidBlockHeight = 0
  let navSolPerToro = 2.138
  let solUsd = 85.0
  let programDeployed = false
  let orcaConfig = EMPIRE_DEFAULT_ORCA_CONFIG
  let orcaTickSpacing = 8

  if (!opts.planOnly) {
    const [balLamports, bh, pricing, progInfo, feeTierInfo] = await Promise.all([
      connection.getBalance(payer.publicKey, 'confirmed'),
      connection.getLatestBlockhash('confirmed'),
      fetchLiveMarketPricing(connection),
      connection.getAccountInfo(programId, 'confirmed'),
      connection.getAccountInfo(deriveOrcaFeeTierPda(EMPIRE_DEFAULT_ORCA_CONFIG, 8), 'confirmed'),
    ])
    startBalanceSol = balLamports / LAMPORTS_PER_SOL
    recentBlockhash = bh.blockhash
    lastValidBlockHeight = bh.lastValidBlockHeight
    navSolPerToro = pricing.navSolPerToro
    solUsd = pricing.solUsd
    programDeployed = Boolean(progInfo?.executable)
    if (!feeTierInfo) {
      orcaConfig = ORCA_MAINNET_WHIRLPOOLS_CONFIG
      orcaTickSpacing = 64
    }
    if (opts.execute && startBalanceSol < opts.floorSol + 0.15) {
      throw new Error(
        `Insufficient balance ${startBalanceSol.toFixed(4)} SOL (need >= ${(opts.floorSol + 0.15).toFixed(4)} SOL to keep floor >= ${opts.floorSol} SOL)`,
      )
    }
  }

  // Exact launch fee in toroSOL equivalent to 0.005 SOL (+2% buffer for live NAV safety)
  const launchFeeLamports = 5_000_000n
  const launchFeeTorosol = BigInt(Math.ceil((Number(launchFeeLamports) / navSolPerToro) * 1.02))

  // Orca Whirlpool PDAs for Step 6: Core `toroUSDC / toroSOL` + Width Tier-0 `toro2USDC / toroSOL`
  const [coreMintA, coreMintB] = orderMints(layer1Pdas.wrappedMint, TOROSOL_MINT)
  const coreToroIsA = coreMintA.equals(TOROSOL_MINT)
  const coreWhirlpool = deriveOrcaWhirlpoolPda(orcaConfig, coreMintA, coreMintB, orcaTickSpacing)
  const coreVaultAKp = Keypair.generate()
  const coreVaultBKp = Keypair.generate()
  const corePosMintKp = Keypair.generate()
  const corePositionPda = deriveWhirlpoolPositionPda(corePosMintKp.publicKey)

  const [widthMintA, widthMintB] = orderMints(layer2Pdas.wrappedMint, TOROSOL_MINT)
  const widthWhirlpool = deriveOrcaWhirlpoolPda(orcaConfig, widthMintA, widthMintB, orcaTickSpacing)
  const widthVaultAKp = Keypair.generate()
  const widthVaultBKp = Keypair.generate()
  const widthPosMintKp = Keypair.generate()
  const widthPositionPda = deriveWhirlpoolPositionPda(widthPosMintKp.publicKey)

  const catalog: E2eCatalog = {
    schemaVersion: '1.0.0',
    generatedAt: new Date().toISOString(),
    mode: opts.execute ? 'MAINNET_LIVE' : 'DRY_RUN_PLAN',
    programId: programId.toBase58(),
    deploy: GATE2_DEPLOY_METADATA,
    payer: payer.publicKey.toBase58(),
    budget: {
      solDeployFloor: opts.floorSol,
      maxTotalE2eSpendSol: MAX_TOTAL_E2E_SPEND_SOL,
      startBalanceSol,
      endBalanceSol: startBalanceSol,
      netSpentSol: 0,
    },
    addresses: {
      protocolConfig: protocolConfigPda.toBase58(),
      torosolSinkPda: sinkPda.toBase58(),
      torosolSinkAta: sinkTorosolAta.toBase58(),
      routerConfig: routerConfigPda.toBase58(),
      routerFeeVault: routerFeeVaultPda.toBase58(),
      referenceWhirlpool: FLAGSHIP_SOL_TOROSOL_WHIRLPOOL.toBase58(),
      usdcMint: USDC_MINT.toBase58(),
      toroUsdcVault: layer1Pdas.wrapVault.toBase58(),
      toroUsdcMint: layer1Pdas.wrappedMint.toBase58(),
      toroUsdcEscrow: layer1Pdas.escrow.toBase58(),
      toro2UsdcVault: layer2Pdas.wrapVault.toBase58(),
      toro2UsdcMint: layer2Pdas.wrappedMint.toBase58(),
      toro2UsdcEscrow: layer2Pdas.escrow.toBase58(),
      launchedLstMint: lstMintKp.publicKey.toBase58(),
      launchedLstPda: launchedLstPda.toBase58(),
      launchedLstStakePool: lstStakePoolKp.publicKey.toBase58(),
      managedPairPda: managedPairPda.toBase58(),
      coreWhirlpool: coreWhirlpool.toBase58(),
      corePosition: corePositionPda.toBase58(),
      widthWhirlpool: widthWhirlpool.toBase58(),
      widthPosition: widthPositionPda.toBase58(),
    },
    proofs: {},
    receipts: [],
  }

  const refreshBlockhash = async () => {
    if (opts.planOnly) return
    const bh = await connection.getLatestBlockhash('confirmed')
    recentBlockhash = bh.blockhash
    lastValidBlockHeight = bh.lastValidBlockHeight
  }

  const shouldRunChainSim = !opts.planOnly && programDeployed

  // Resume existing MAINNET_LIVE receipts if present so partial runs continue seamlessly!
  const confirmedByStepId = new Map<string, E2eTxReceipt>()
  if (opts.execute && fs.existsSync(receiptsJsonPath)) {
    try {
      const prev = JSON.parse(fs.readFileSync(receiptsJsonPath, 'utf8')) as Partial<E2eCatalog>
      if (prev.mode === 'MAINNET_LIVE' && Array.isArray(prev.receipts)) {
        if (typeof prev.budget?.startBalanceSol === 'number' && prev.budget.startBalanceSol > 0) {
          startBalanceSol = prev.budget.startBalanceSol
          catalog.budget.startBalanceSol = startBalanceSol
        }
        for (const r of prev.receipts) {
          if (r.status === 'confirmed' && r.signature) {
            if (!r.events || r.events.length === 0) {
              r.events = await fetchAndDecodeEventsRpc(opts.rpcUrl, r.signature)
            }
            confirmedByStepId.set(r.stepId, r)
            catalog.receipts.push(r)
          }
        }
        if (prev.proofs) {
          catalog.proofs = { ...prev.proofs, ...catalog.proofs }
        }
        if (prev.addresses) {
          if (confirmedByStepId.has('5a_create_sp12_stakepool_t22_lst')) {
            catalog.addresses.launchedLstMint = prev.addresses.launchedLstMint
            catalog.addresses.launchedLstPda = prev.addresses.launchedLstPda
            catalog.addresses.launchedLstStakePool = prev.addresses.launchedLstStakePool
          }
          if (confirmedByStepId.has('6b_deposit_lp_transfer_nft_and_bootstrap_pair')) {
            catalog.addresses.coreWhirlpool = prev.addresses.coreWhirlpool
            catalog.addresses.corePosition = prev.addresses.corePosition
          }
        }
        console.log(`Resumed ${confirmedByStepId.size} confirmed mainnet receipt(s) from checkpoint!`)
      }
    } catch {
      // Start fresh if unreadable
    }
  }

  const persistCatalogNow = () => {
    if (!opts.execute) return
    catalog.generatedAt = new Date().toISOString()
    fs.mkdirSync(path.dirname(receiptsJsonPath), { recursive: true })
    fs.mkdirSync(path.dirname(receiptsMdPath), { recursive: true })
    fs.writeFileSync(receiptsJsonPath, `${JSON.stringify(catalog, null, 2)}\n`, 'utf8')
    fs.writeFileSync(receiptsMdPath, renderReceiptsMarkdown(catalog), 'utf8')
  }

  const runStep = async (args: {
    stepId: string
    stepNumber: number
    title: string
    discrims: number[]
    instructions: TransactionInstruction[]
    extraSigners?: Keypair[]
    cuLimit?: number
    notes?: string
  }) => {
    const prevConfirmed = confirmedByStepId.get(args.stepId)
    if (prevConfirmed) {
      console.log(
        `[step ${args.stepNumber} | ${args.stepId}] RESUMED_CONFIRMED | ${prevConfirmed.headerHex} ${prevConfirmed.wireBytes}B | sig=${prevConfirmed.signature} | events=[${prevConfirmed.events.map((e) => e.eventName).join(',')}]`,
      )
      return prevConfirmed
    }
    if (opts.execute) {
      const liveBal = (await connection.getBalance(payer.publicKey, 'confirmed')) / LAMPORTS_PER_SOL
      const spentSoFar = Math.max(0, startBalanceSol - liveBal)
      catalog.budget.endBalanceSol = liveBal
      catalog.budget.netSpentSol = spentSoFar
      if (liveBal < opts.floorSol) {
        throw new Error(`SAFETY FLOOR BREACH before ${args.stepId}: live=${liveBal.toFixed(6)} < floor=${opts.floorSol}`)
      }
      if (spentSoFar > MAX_TOTAL_E2E_SPEND_SOL) {
        throw new Error(`BUDGET CAP BREACH before ${args.stepId}: spent=${spentSoFar.toFixed(6)} > cap=${MAX_TOTAL_E2E_SPEND_SOL}`)
      }
    }
    const receipt = await submitOrSimulateStep({
      connection,
      rpcUrl: opts.rpcUrl,
      payer,
      extraSigners: args.extraSigners,
      instructions: args.instructions,
      stepId: args.stepId,
      stepNumber: args.stepNumber,
      title: args.title,
      discrims: args.discrims,
      execute: opts.execute,
      // When program isn't yet deployed on mainnet (pre-Gate 2 DRY_RUN), compile & verify 0x81 wire packing!
      planOnly: !shouldRunChainSim,
      recentBlockhash,
      lastValidBlockHeight,
      cuLimit: args.cuLimit,
      notes: args.notes,
    })
    catalog.receipts.push(receipt)
    persistCatalogNow()
    console.log(
      `[step ${args.stepNumber} | ${args.stepId}] ${receipt.status.toUpperCase()} | ${receipt.headerHex} ${receipt.wireBytes}B (<=4096B) | CU=${receipt.unitsConsumed}` +
        (receipt.signature ? ` | sig=${receipt.signature}` : '') +
        (receipt.events.length > 0 ? ` | events=[${receipt.events.map((e) => e.eventName).join(',')}]` : ''),
    )
    return receipt
  }

  console.log(
    `=== toro-protocol Gate 3 Mainnet E2E Litany (${opts.execute ? 'MAINNET LIVE EXECUTE' : 'DRY_RUN SAFE'}) ===`,
  )
  console.log(`programId: ${programId.toBase58()} | deployed=${programDeployed} | payer=${payer.publicKey.toBase58()}`)
  console.log(
    `market:    toroSOL NAV=${navSolPerToro.toFixed(6)} SOL | SOL=$${solUsd.toFixed(2)} | orcaConfig=${orcaConfig.toBase58()} (ts=${orcaTickSpacing})`,
  )

  // ===========================================================================
  // STEP 1: init_protocol_config (disc 0) + sink_torosol_ata
  // ===========================================================================
  if (confirmedByStepId.has('1a_init_protocol_config')) {
    const r = confirmedByStepId.get('1a_init_protocol_config')!
    console.log(`[step 1 | 1a_init_protocol_config] RESUMED_CONFIRMED | sig=${r.signature} | events=[${r.events.map((e) => e.eventName).join(',')}]`)
  } else {
    const existingCfg = !opts.planOnly ? await connection.getAccountInfo(protocolConfigPda, 'confirmed') : null
    if (existingCfg && existingCfg.owner.equals(programId)) {
      const cfg = decodeProtocolConfig(protocolConfigPda, existingCfg.data)
      catalog.receipts.push({
        stepId: '1a_init_protocol_config',
        stepNumber: 1,
        title: 'ProtocolConfig already initialized on mainnet',
        discrims: [0],
        status: 'skipped_already_initialized',
        wireBytes: 0,
        headerHex: '0x81',
        fitsV1Limit: true,
        unitsConsumed: 0,
        events: [],
        notes: `totalLaunches=${cfg.totalLaunches}, totalTorosolBurned=${cfg.totalTorosolBurned}`,
      })
    } else {
      await runStep({
        stepId: '1a_init_protocol_config',
        stepNumber: 1,
        title: 'init_protocol_config (MostAggro, 0.005 SOL launch fee) + sink toroSOL ATA',
        discrims: [0],
        instructions: [
          ixInitProtocolConfig({
            payer: payer.publicKey,
            protocolFeeBps: 1000,
            crankTipBps: 150,
            launchFeeLamports,
            routerFeeBps: 15,
            programId,
          }),
          createAssociatedTokenAccountIdempotentInstruction(
            payer.publicKey,
            sinkTorosolAta,
            sinkPda,
            TOROSOL_MINT,
            TOKEN_2022_PROGRAM_ID,
          ),
        ],
        cuLimit: 250_000,
      })
    }
  }

  // ===========================================================================
  // STEP 2: init_router_config (disc 42) + init_actor_ref_counter (disc 8) + router_init_referral (disc 33)
  // ===========================================================================
  await refreshBlockhash()
  if (confirmedByStepId.has('2a_init_router_and_actor_ref')) {
    const r = confirmedByStepId.get('2a_init_router_and_actor_ref')!
    console.log(`[step 2 | 2a_init_router_and_actor_ref] RESUMED_CONFIRMED | sig=${r.signature} | events=[${r.events.map((e) => e.eventName).join(',')}]`)
  } else {
    const existingRc = !opts.planOnly ? await connection.getAccountInfo(routerConfigPda, 'confirmed') : null
    if (!existingRc) {
      await runStep({
        stepId: '2a_init_router_and_actor_ref',
        stepNumber: 2,
        title: 'init_router_config (Flagship SOL/toroSOL oracle) + ActorRefCounter + toroSOL referral',
        discrims: [42, 8, 33],
        instructions: [
          ixInitRouterConfig({
            payer: payer.publicKey,
            aggroPreset: 2, // MostAggro
            mode: 2, // Hybrid
            initialFeeBps: 15,
            minFeeBps: 5,
            maxFeeBps: 50,
            crankTipBps: 150,
            referenceWhirlpool: FLAGSHIP_SOL_TOROSOL_WHIRLPOOL,
            programId,
          }),
          ixInitActorRefCounter({
            payer: payer.publicKey,
            actor: payer.publicKey,
            scope: routerConfigPda,
            programId,
          }),
          ixRouterInitReferral({
            payer: payer.publicKey,
            lstMint: TOROSOL_MINT,
            lstTokenProgram: TOKEN_2022_PROGRAM_ID,
            programId,
          }),
        ],
        cuLimit: 350_000,
      })
    } else {
      catalog.receipts.push({
        stepId: '2a_init_router_and_actor_ref',
        stepNumber: 2,
        title: 'RouterConfig already initialized on mainnet',
        discrims: [42, 8, 33],
        status: 'skipped_already_initialized',
        wireBytes: 0,
        headerHex: '0x81',
        fitsV1Limit: true,
        unitsConsumed: 0,
        events: [],
      })
    }
  }

  // ===========================================================================
  // STEP 3: Permissionless Router PR #4 (disc 34 & 35) + Direct burnt-toroSOL Sinks (disc 3 & 4)
  // ===========================================================================
  await refreshBlockhash()
  const mintWsolIn = 55_000_000n // 0.055 SOL -> ~0.0256 toroSOL (funds Steps 3b-6 cleanly!)
  await runStep({
    stepId: '3a_router_wsol_to_torosol',
    stepNumber: 3,
    title: 'Router PR #4 lst_mint_from_wsol (0.055 SOL -> live toroSOL + sink tail)',
    discrims: [34],
    instructions: [
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        payerWsolAta,
        payer.publicKey,
        WSOL_MINT,
        TOKEN_PROGRAM_ID,
      ),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        payerTorosolAta,
        payer.publicKey,
        TOROSOL_MINT,
        TOKEN_2022_PROGRAM_ID,
      ),
      SystemProgram.transfer({ fromPubkey: payer.publicKey, toPubkey: payerWsolAta, lamports: Number(mintWsolIn) }),
      createSyncNativeInstruction(payerWsolAta, TOKEN_PROGRAM_ID),
      ixLstMintFromWsol({
        payer: payer.publicKey,
        wsolSource: payerWsolAta,
        lstDestination: payerTorosolAta,
        lstMint: TOROSOL_MINT,
        stakePool: TOROSOL_STAKE_POOL,
        reserveStake: TOROSOL_RESERVE_STAKE,
        managerFeeAccount: TOROSOL_MANAGER_FEE_ATA,
        amountIn: mintWsolIn,
        minOut: 1n,
        includeSinkTail: true,
        programId,
      }),
    ],
    cuLimit: 400_000,
  })

  await refreshBlockhash()
  await runStep({
    stepId: '3b_router_torosol_to_wsol',
    stepNumber: 3,
    title: 'Router PR #4 lst_redeem_to_wsol (0.001 toroSOL -> wSOL + sink skim & rent check)',
    discrims: [35],
    instructions: [
      ixLstRedeemToWsol({
        payer: payer.publicKey,
        lstSource: payerTorosolAta,
        wsolDestination: payerWsolAta,
        lstMint: TOROSOL_MINT,
        stakePool: TOROSOL_STAKE_POOL,
        reserveStake: TOROSOL_RESERVE_STAKE,
        managerFeeAccount: TOROSOL_MANAGER_FEE_ATA,
        amountIn: 1_000_000n,
        minOut: 1n,
        includeSinkTail: true,
        programId,
      }),
    ],
    cuLimit: 400_000,
  })

  await refreshBlockhash()
  await runStep({
    stepId: '3c_direct_burnt_torosol_sinks',
    stepNumber: 3,
    title: 'burn_to_torosol_sink (0.002 SOL) + burn_torosol_sink (200,000 atoms)',
    discrims: [3, 4],
    instructions: [
      ixBurnToToroSolSink({
        funder: payer.publicKey,
        lamports: 2_000_000n,
        minTorosolBurned: 1n,
        programId,
      }),
      ixBurnToroSolSink({
        authority: payer.publicKey,
        sourceTorosolAta: payerTorosolAta,
        amount: 200_000n,
        programId,
      }),
    ],
    cuLimit: 350_000,
  })

  // ===========================================================================
  // STEP 4: Real Mainnet USDC PR #694 Wrap (`toroUSDC` depth 1) + Recursive Shield Stack (`toro2USDC` depth 2!)
  // ===========================================================================
  await refreshBlockhash()
  if (opts.execute && !confirmedByStepId.has('4a_acquire_usdc_jupiter')) {
    const usdcBal = await readTokenAmount(connection, payerUsdcAta)
    if (usdcBal < 3_000_000n) {
      const jupIxs = await fetchJupiterSolToUsdcIxs(payer.publicKey, 45_000_000n)
      await runStep({
        stepId: '4a_acquire_usdc_jupiter',
        stepNumber: 4,
        title: 'Acquire ~$3.30 real mainnet USDC via Jupiter (0.045 SOL -> USDC)',
        discrims: [],
        instructions: jupIxs,
        cuLimit: 400_000,
      })
      await refreshBlockhash()
    }
  }

  // Layer 1 (depth=1): USDC -> toroUSDC
  await runStep({
    stepId: '4b_create_torousdc_depth1',
    stepNumber: 4,
    title: 'create_wrapped_mint Layer 1: real USDC -> toroUSDC (depth=1, burnt-toroSOL launch fee)',
    discrims: [10, 19],
    instructions: [
      ixCreateWrappedMint({
        payer: payer.publicKey,
        unwrappedMint: USDC_MINT,
        unwrappedTokenProgram: TOKEN_PROGRAM_ID,
        vaultId: opts.usdcVaultId,
        launchFeeTorosol,
        payerTorosolAta,
        programId,
      }),
      ixInitWrapActorRef({
        payer: payer.publicKey,
        wrapVault: layer1Pdas.wrapVault,
        actor: payer.publicKey,
        programId,
      }),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        payerToroUsdcAta,
        payer.publicKey,
        layer1Pdas.wrappedMint,
        TOKEN_2022_PROGRAM_ID,
      ),
    ],
    cuLimit: 450_000,
  })

  await refreshBlockhash()
  // Wrap $2.50 USDC -> toroUSDC + self-transfer to accrue real T22 withheld fee!
  const wrapUsdcAmount = 2_500_000n // 2.50 USDC (6 decimals)
  await runStep({
    stepId: '4c_wrap_usdc_and_accrue_t22_fee',
    stepNumber: 4,
    title: 'wrap 2.50 USDC -> toroUSDC (PR #1508 ActorRef) + T22 transfer accruing withheld fees',
    discrims: [11],
    instructions: [
      ixWrapTokens({
        user: payer.publicKey,
        unwrappedMint: USDC_MINT,
        unwrappedTokenProgram: TOKEN_PROGRAM_ID,
        vaultId: opts.usdcVaultId,
        userUnwrappedAta: payerUsdcAta,
        userWrappedAta: payerToroUsdcAta,
        amount: wrapUsdcAmount,
        minWrappedOut: 1n,
        programId,
      }),
      createTransferCheckedInstruction(
        payerToroUsdcAta,
        layer1Pdas.wrappedMint,
        payerToroUsdcAta,
        payer.publicKey,
        500_000n,
        6,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
    ],
    cuLimit: 350_000,
  })

  // Record Layer 1 pre-crank NAV & run wrap_crank_harvest_and_burn (disc 13) + partial unwrap (disc 12)
  await refreshBlockhash()
  if (opts.execute && !confirmedByStepId.has('4d_crank_and_unwrap_torousdc')) {
    const [e1, s1] = await Promise.all([
      readTokenAmount(connection, layer1Pdas.escrow),
      readMintSupply(connection, layer1Pdas.wrappedMint),
    ])
    catalog.proofs.toroUsdcNavBefore = s1 > 0n ? Number(e1) / Number(s1) : 1.0
  }

  const syntheticLayer1Vault = {
    address: layer1Pdas.wrapVault,
    unwrappedMint: USDC_MINT,
    unwrappedTokenProgram: TOKEN_PROGRAM_ID,
    wrappedMint: layer1Pdas.wrappedMint,
    escrow: layer1Pdas.escrow,
    feeVault: layer1Pdas.feeVault,
    protocolFeeTreasury: layer1Pdas.protocolFeeTreasury,
    creator: payer.publicKey,
    creatorFeeAccount: PublicKey.default,
    managedPair: managedPairPda,
    vaultId: opts.usdcVaultId,
    maxFee: 0n,
    minInitialWrap: 1_000n,
    minHarvestThreshold: 100n,
    totalWrappedBurned: 0n,
    totalTorosolBurned: 0n,
    totalProtocolFeesUnwrapped: 0n,
    totalReferralWrapped: 0n,
    totalCreatorHarvested: 0n,
    totalSlotRefFees: 0n,
    totalUnwrapFeesRetained: 0n,
    totalKeeperTipsPaid: 0n,
    auctionStartTs: 0n,
    auctionDurationSecs: 86_400n,
    auctionStartPriceTorosol: 10_000_000n,
    auctionMinTorosolBid: 1_000n,
    protocolFeeBps: 1000,
    crankTipBps: 150,
    creatorHarvestBps: 0,
    burnShareBps: 6000,
    aggroPreset: 2,
    enableTransferHook: false,
    unwrappedDecimals: 6,
    bump: 0,
    wrappedMintBump: 0,
    escrowBump: 0,
    feeVaultBump: 0,
    treasuryBump: 0,
    wrapDepth: 1,
  }

  const t22AccSpace = getAccountLen([ExtensionType.TransferFeeAmount])
  const t22AccRent = opts.planOnly
    ? 2_157_600
    : await connection.getMinimumBalanceForRentExemption(t22AccSpace)

  // Atomic T22 transfer-fee round-trip via ephemeral distinct account (self-transfer charges 0 fee in T22!)
  const tempUsdcAccKp = Keypair.generate()
  const roundTripAmt1 = 500_000n
  // After 2% T22 transfer fee (MostAggro default <= 200bps), temp receives >= 490_000 atoms; return 450_000 so temp drains cleanly after harvest!
  const returnAmt1 = 450_000n
  await runStep({
    stepId: '4d_crank_and_unwrap_torousdc',
    stepNumber: 4,
    title: 'T22 fee round-trip -> wrap_crank_harvest_and_burn toroUSDC (NAV > 1.0 USDC) + unwrap (disc 13, 12)',
    discrims: [13, 12],
    extraSigners: [tempUsdcAccKp],
    instructions: [
      SystemProgram.createAccount({
        fromPubkey: payer.publicKey,
        newAccountPubkey: tempUsdcAccKp.publicKey,
        space: t22AccSpace,
        lamports: t22AccRent,
        programId: TOKEN_2022_PROGRAM_ID,
      }),
      createInitializeAccount3Instruction(
        tempUsdcAccKp.publicKey,
        layer1Pdas.wrappedMint,
        payer.publicKey,
        TOKEN_2022_PROGRAM_ID,
      ),
      createTransferCheckedInstruction(
        payerToroUsdcAta,
        layer1Pdas.wrappedMint,
        tempUsdcAccKp.publicKey,
        payer.publicKey,
        roundTripAmt1,
        6,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
      createTransferCheckedInstruction(
        tempUsdcAccKp.publicKey,
        layer1Pdas.wrappedMint,
        payerToroUsdcAta,
        payer.publicKey,
        returnAmt1,
        6,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
      buildWrapCrankHarvestAndBurnIx({
        cranker: payer.publicKey,
        wrapVault: syntheticLayer1Vault,
        crankerWrappedAta: payerToroUsdcAta,
        withheldSourceAccounts: [tempUsdcAccKp.publicKey, payerToroUsdcAta],
        programId,
      }),
      ixUnwrapTokens({
        user: payer.publicKey,
        unwrappedMint: USDC_MINT,
        unwrappedTokenProgram: TOKEN_PROGRAM_ID,
        vaultId: opts.usdcVaultId,
        userWrappedAta: payerToroUsdcAta,
        userUnwrappedAta: payerUsdcAta,
        amount: 200_000n,
        minUnwrappedOut: 1n,
        programId,
      }),
    ],
    cuLimit: 500_000,
  })

  if (opts.execute) {
    const [e1After, s1After, v1Info] = await Promise.all([
      readTokenAmount(connection, layer1Pdas.escrow),
      readMintSupply(connection, layer1Pdas.wrappedMint),
      connection.getAccountInfo(layer1Pdas.wrapVault, 'confirmed'),
    ])
    catalog.proofs.toroUsdcNavAfter = s1After > 0n ? Number(e1After) / Number(s1After) : 1.0
    if (v1Info) catalog.proofs.toroUsdcWrapDepth = decodeWrapVault(layer1Pdas.wrapVault, v1Info.data).wrapDepth
  }

  // Layer 2 (depth=2, Recursive PR #694 Shield Stack!): toroUSDC -> toro2USDC
  await refreshBlockhash()
  await runStep({
    stepId: '4e_create_toro2usdc_depth2',
    stepNumber: 4,
    title: 'create_wrapped_mint Layer 2 Recursive Shield Stack: toroUSDC -> toro2USDC (wrap_depth=2)',
    discrims: [10, 19],
    instructions: [
      ixCreateWrappedMint({
        payer: payer.publicKey,
        unwrappedMint: layer1Pdas.wrappedMint,
        unwrappedTokenProgram: TOKEN_2022_PROGRAM_ID,
        vaultId: opts.usdc2VaultId,
        launchFeeTorosol,
        payerTorosolAta,
        parentWrapVault: layer1Pdas.wrapVault, // triggers wrap_depth == 2!
        programId,
      }),
      ixInitWrapActorRef({
        payer: payer.publicKey,
        wrapVault: layer2Pdas.wrapVault,
        actor: payer.publicKey,
        programId,
      }),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        payerToro2UsdcAta,
        payer.publicKey,
        layer2Pdas.wrappedMint,
        TOKEN_2022_PROGRAM_ID,
      ),
    ],
    cuLimit: 450_000,
  })

  await refreshBlockhash()
  await runStep({
    stepId: '4f_wrap_toro2usdc_and_accrue_fee',
    stepNumber: 4,
    title: 'wrap toroUSDC -> toro2USDC (T22 actual_in delta!) + T22 transfer accruing fees',
    discrims: [11],
    instructions: [
      ixWrapTokens({
        user: payer.publicKey,
        unwrappedMint: layer1Pdas.wrappedMint,
        unwrappedTokenProgram: TOKEN_2022_PROGRAM_ID,
        vaultId: opts.usdc2VaultId,
        userUnwrappedAta: payerToroUsdcAta,
        userWrappedAta: payerToro2UsdcAta,
        amount: 600_000n,
        minWrappedOut: 1n,
        programId,
      }),
      createTransferCheckedInstruction(
        payerToro2UsdcAta,
        layer2Pdas.wrappedMint,
        payerToro2UsdcAta,
        payer.publicKey,
        200_000n,
        6,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
    ],
    cuLimit: 350_000,
  })

  await refreshBlockhash()
  if (opts.execute && !confirmedByStepId.has('4g_crank_and_unwrap_toro2usdc')) {
    const [e2, s2] = await Promise.all([
      readTokenAmount(connection, layer2Pdas.escrow),
      readMintSupply(connection, layer2Pdas.wrappedMint),
    ])
    catalog.proofs.toro2UsdcNavBefore = s2 > 0n ? Number(e2) / Number(s2) : 1.0
  }

  const syntheticLayer2Vault = {
    ...syntheticLayer1Vault,
    address: layer2Pdas.wrapVault,
    unwrappedMint: layer1Pdas.wrappedMint,
    unwrappedTokenProgram: TOKEN_2022_PROGRAM_ID,
    wrappedMint: layer2Pdas.wrappedMint,
    escrow: layer2Pdas.escrow,
    feeVault: layer2Pdas.feeVault,
    protocolFeeTreasury: layer2Pdas.protocolFeeTreasury,
    vaultId: opts.usdc2VaultId,
    wrapDepth: 2,
  }

  const tempUsdc2AccKp = Keypair.generate()
  await runStep({
    stepId: '4g_crank_and_unwrap_toro2usdc',
    stepNumber: 4,
    title: 'T22 fee round-trip -> wrap_crank_harvest_and_burn + unwrap toro2USDC (stacked floor > 1.0 USDC)',
    discrims: [13, 12],
    extraSigners: [tempUsdc2AccKp],
    instructions: [
      SystemProgram.createAccount({
        fromPubkey: payer.publicKey,
        newAccountPubkey: tempUsdc2AccKp.publicKey,
        space: t22AccSpace,
        lamports: t22AccRent,
        programId: TOKEN_2022_PROGRAM_ID,
      }),
      createInitializeAccount3Instruction(
        tempUsdc2AccKp.publicKey,
        layer2Pdas.wrappedMint,
        payer.publicKey,
        TOKEN_2022_PROGRAM_ID,
      ),
      createTransferCheckedInstruction(
        payerToro2UsdcAta,
        layer2Pdas.wrappedMint,
        tempUsdc2AccKp.publicKey,
        payer.publicKey,
        200_000n,
        6,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
      createTransferCheckedInstruction(
        tempUsdc2AccKp.publicKey,
        layer2Pdas.wrappedMint,
        payerToro2UsdcAta,
        payer.publicKey,
        180_000n,
        6,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
      buildWrapCrankHarvestAndBurnIx({
        cranker: payer.publicKey,
        wrapVault: syntheticLayer2Vault,
        crankerWrappedAta: payerToro2UsdcAta,
        withheldSourceAccounts: [tempUsdc2AccKp.publicKey, payerToro2UsdcAta],
        programId,
      }),
      ixUnwrapTokens({
        user: payer.publicKey,
        unwrappedMint: layer1Pdas.wrappedMint,
        unwrappedTokenProgram: TOKEN_2022_PROGRAM_ID,
        vaultId: opts.usdc2VaultId,
        userWrappedAta: payerToro2UsdcAta,
        userUnwrappedAta: payerToroUsdcAta,
        amount: 50_000n,
        minUnwrappedOut: 1n,
        programId,
      }),
    ],
    cuLimit: 500_000,
  })

  if (opts.execute) {
    const [e2After, s2After, v2Info] = await Promise.all([
      readTokenAmount(connection, layer2Pdas.escrow),
      readMintSupply(connection, layer2Pdas.wrappedMint),
      connection.getAccountInfo(layer2Pdas.wrapVault, 'confirmed'),
    ])
    catalog.proofs.toro2UsdcNavAfter = s2After > 0n ? Number(e2After) / Number(s2After) : 1.0
    if (v2Info) {
      const dec2 = decodeWrapVault(layer2Pdas.wrapVault, v2Info.data)
      catalog.proofs.toro2UsdcWrapDepth = dec2.wrapDepth
      if (dec2.wrapDepth !== 2) {
        throw new Error(`Expected recursive Layer-2 wrap_depth == 2, got ${dec2.wrapDepth}`)
      }
    }
    catalog.proofs.stackedUsdcFloorMultiplier =
      (catalog.proofs.toroUsdcNavAfter ?? 1) * (catalog.proofs.toro2UsdcNavAfter ?? 1)
  }

  // ===========================================================================
  // STEP 5: Actual Live Mainnet StakePool T22 Transfer-Fee LST Launch (discs 1, 8, 9, 2, 5, 36!)
  // ===========================================================================
  await refreshBlockhash()
  const lstMintLen = getMintLen([ExtensionType.TransferFeeConfig])
  const vListLen = VALIDATOR_LIST_HEADER_SIZE + VALIDATOR_STAKE_INFO_SIZE * 1 // maxValidators = 1 (minimal rent!)
  const [mintRent, poolRent, vListRent, stakeRent] = opts.planOnly
    ? [2_500_000, 5_150_000, 1_460_000, 2_282_880]
    : await Promise.all([
        connection.getMinimumBalanceForRentExemption(lstMintLen),
        connection.getMinimumBalanceForRentExemption(STAKE_POOL_ACCOUNT_SIZE),
        connection.getMinimumBalanceForRentExemption(vListLen),
        connection.getMinimumBalanceForRentExemption(STAKE_ACCOUNT_SIZE),
      ])

  const payerLstAta = getAssociatedTokenAddressSync(
    lstMintKp.publicKey,
    payer.publicKey,
    false,
    TOKEN_2022_PROGRAM_ID,
  )
  const lstFeeAta = getAssociatedTokenAddressSync(
    lstMintKp.publicKey,
    launchedLstPda,
    true,
    TOKEN_2022_PROGRAM_ID,
  )
  const [lstManagedPairPda] = deriveManagedPairPda(lstMintKp.publicKey, programId)
  const lstManagedPairAta = getAssociatedTokenAddressSync(
    lstMintKp.publicKey,
    lstManagedPairPda,
    true,
    TOKEN_2022_PROGRAM_ID,
  )

  await runStep({
    stepId: '5a_create_sp12_stakepool_t22_lst',
    stepNumber: 5,
    title: 'Create real SP12tWFx StakePool + T22 TransferFee LST mint (both fee auths -> LaunchedLst PDA)',
    discrims: [],
    extraSigners: [lstMintKp, lstStakePoolKp, lstValidatorListKp, lstReserveStakeKp],
    instructions: [
      SystemProgram.createAccount({
        fromPubkey: payer.publicKey,
        newAccountPubkey: lstMintKp.publicKey,
        space: lstMintLen,
        lamports: mintRent,
        programId: TOKEN_2022_PROGRAM_ID,
      }),
      // #765 HIGH #2: BOTH transfer_fee_config_authority AND withdraw_withheld_authority pinned to launchedLstPda!
      createInitializeTransferFeeConfigInstruction(
        lstMintKp.publicKey,
        launchedLstPda,
        launchedLstPda,
        200, // 2% transfer fee
        1_000_000_000_000n,
        TOKEN_2022_PROGRAM_ID,
      ),
      createInitializeMintInstruction(lstMintKp.publicKey, 9, payer.publicKey, null, TOKEN_2022_PROGRAM_ID),
      createSetAuthorityInstruction(
        lstMintKp.publicKey,
        payer.publicKey,
        AuthorityType.MintTokens,
        lstWithdrawAuth,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        payerLstAta,
        payer.publicKey,
        lstMintKp.publicKey,
        TOKEN_2022_PROGRAM_ID,
      ),
      SystemProgram.createAccount({
        fromPubkey: payer.publicKey,
        newAccountPubkey: lstStakePoolKp.publicKey,
        space: STAKE_POOL_ACCOUNT_SIZE,
        lamports: poolRent,
        programId: TOROSOL_STAKE_POOL_PROGRAM,
      }),
      SystemProgram.createAccount({
        fromPubkey: payer.publicKey,
        newAccountPubkey: lstValidatorListKp.publicKey,
        space: vListLen,
        lamports: vListRent,
        programId: TOROSOL_STAKE_POOL_PROGRAM,
      }),
      SystemProgram.createAccount({
        fromPubkey: payer.publicKey,
        newAccountPubkey: lstReserveStakeKp.publicKey,
        space: STAKE_ACCOUNT_SIZE,
        lamports: stakeRent,
        programId: StakeProgram.programId,
      }),
      StakeProgram.initialize({
        stakePubkey: lstReserveStakeKp.publicKey,
        authorized: new Authorized(lstWithdrawAuth, lstWithdrawAuth),
        lockup: new Lockup(0, 0, PublicKey.default),
      }),
      ixSanctumInitialize({
        stakePool: lstStakePoolKp.publicKey,
        manager: payer.publicKey,
        validatorList: lstValidatorListKp.publicKey,
        reserveStake: lstReserveStakeKp.publicKey,
        poolMint: lstMintKp.publicKey,
        managerFeeAccount: payerLstAta,
        maxValidators: 1,
      }),
    ],
    cuLimit: 500_000,
  })

  await refreshBlockhash()
  await runStep({
    stepId: '5b_register_lst_and_init_pdas',
    stepNumber: 5,
    title: 'register_or_launch_lst (disc 1, burnt-toroSOL fee) + ActorRef + fee/pair ATAs + referral',
    discrims: [1, 8, 33],
    instructions: [
      ixRegisterOrLaunchLst({
        payer: payer.publicKey,
        stakePool: lstStakePoolKp.publicKey,
        lstMint: lstMintKp.publicKey,
        payerTorosolAta,
        torosolLaunchFeeAmount: launchFeeTorosol,
        programId,
      }),
      ixInitActorRefCounter({
        payer: payer.publicKey,
        actor: payer.publicKey,
        scope: lstMintKp.publicKey,
        programId,
      }),
      ixRouterInitReferral({
        payer: payer.publicKey,
        lstMint: lstMintKp.publicKey,
        lstTokenProgram: TOKEN_2022_PROGRAM_ID,
        programId,
      }),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        lstFeeAta,
        launchedLstPda,
        lstMintKp.publicKey,
        TOKEN_2022_PROGRAM_ID,
      ),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        lstManagedPairAta,
        lstManagedPairPda,
        lstMintKp.publicKey,
        TOKEN_2022_PROGRAM_ID,
      ),
    ],
    cuLimit: 450_000,
  })

  await refreshBlockhash()
  const tempLstAccKp = Keypair.generate()
  await runStep({
    stepId: '5c_deposit_sol_with_referral_and_transfer',
    stepNumber: 5,
    title: 'deposit_sol_with_referral (0.008 SOL -> new LST, disc 9) + distinct T22 transfer accruing fees',
    discrims: [9],
    extraSigners: [tempLstAccKp],
    instructions: [
      ixDepositSolWithReferral({
        depositor: payer.publicKey,
        lstMint: lstMintKp.publicKey,
        stakePool: lstStakePoolKp.publicKey,
        reserveStake: lstReserveStakeKp.publicKey,
        managerFeeAccount: payerLstAta,
        referrerLstAta: payerLstAta,
        depositorLstAta: payerLstAta,
        lamports: 8_000_000n,
        minLstOut: 1n,
        programId,
      }),
      SystemProgram.createAccount({
        fromPubkey: payer.publicKey,
        newAccountPubkey: tempLstAccKp.publicKey,
        space: t22AccSpace,
        lamports: t22AccRent,
        programId: TOKEN_2022_PROGRAM_ID,
      }),
      createInitializeAccount3Instruction(
        tempLstAccKp.publicKey,
        lstMintKp.publicKey,
        payer.publicKey,
        TOKEN_2022_PROGRAM_ID,
      ),
      createTransferCheckedInstruction(
        payerLstAta,
        lstMintKp.publicKey,
        tempLstAccKp.publicKey,
        payer.publicKey,
        6_000_000n,
        9,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
      createTransferCheckedInstruction(
        tempLstAccKp.publicKey,
        lstMintKp.publicKey,
        payerLstAta,
        payer.publicKey,
        5_500_000n,
        9,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
    ],
    cuLimit: 500_000,
  })

  await refreshBlockhash()
  const syntheticLaunchedLst = {
    address: launchedLstPda,
    mint: lstMintKp.publicKey,
    stakePool: lstStakePoolKp.publicKey,
    stakePoolProgram: TOROSOL_STAKE_POOL_PROGRAM,
    withdrawAuthority: lstWithdrawAuth,
    reserveStake: lstReserveStakeKp.publicKey,
    validatorList: lstValidatorListKp.publicKey,
    managerFeeAccount: payerLstAta,
    pairedQuoteMint: TOROSOL_MINT,
    managedPairPda: lstManagedPairPda,
    creator: payer.publicKey,
    totalHarvested: 0n,
    totalBurned: 0n,
    totalLiqRouted: 0n,
    totalTorosolBurned: 0n,
    totalCreatorFees: 0n,
    totalCrankTips: 0n,
    launchSlot: 0n,
    minHarvestThreshold: 1_000n,
    lastHarvestTs: 0n,
    lastEpochCranked: 0n,
    minCrankCooldownSecs: 1,
    transferFeeBps: 200,
    creatorHarvestBps: 200,
    burnShareBps: 6000,
    addLiqShareBps: 4000,
    maxSpotTwapDevBps: 300,
    aggroPreset: 2,
    decimals: 9,
    bump: 0,
    hasManagedPair: false,
    transferHookEnabled: false,
  }

  const harvestLstIx = buildCrankHarvestAndBurnIx({
    cranker: payer.publicKey,
    launchedLst: syntheticLaunchedLst,
    crankerLstAta: payerLstAta,
    creatorLstAta: payerLstAta,
    minTorosolBurned: 0n,
    programId,
  })
  // Pass BOTH tempLstAccKp and payerLstAta in remaining_accounts so all withheld T22 fees harvest atomically!
  harvestLstIx.keys.push(
    { pubkey: tempLstAccKp.publicKey, isSigner: false, isWritable: true },
    { pubkey: payerLstAta, isSigner: false, isWritable: true },
  )

  await runStep({
    stepId: '5d_crank_lst_harvest_and_lever',
    stepNumber: 5,
    title: 'crank_harvest_and_burn (disc 2, 60/40 + burnt-toroSOL) + crank_lst_fee_lever (disc 5)',
    discrims: [2, 5],
    instructions: [
      harvestLstIx,
      buildCrankLstFeeLeverIx({
        cranker: payer.publicKey,
        launchedLst: syntheticLaunchedLst,
        programId,
      }),
    ],
    cuLimit: 450_000,
  })

  await refreshBlockhash()
  await runStep({
    stepId: '5e_router_swap_newlst_to_torosol',
    stepNumber: 5,
    title: 'OKX PR #4 swap_lst_to_lst (disc 36: atomic newLST -> toroSOL + burnt-toroSOL sink)',
    discrims: [36],
    instructions: [
      ixSwapLstToLst({
        payer: payer.publicKey,
        lstASource: payerLstAta,
        lstBDestination: payerTorosolAta,
        poolA: {
          mint: lstMintKp.publicKey,
          tokenProgram: TOKEN_2022_PROGRAM_ID,
          stakePoolProgram: TOROSOL_STAKE_POOL_PROGRAM,
          stakePool: lstStakePoolKp.publicKey,
          reserveStake: lstReserveStakeKp.publicKey,
          managerFeeAccount: payerLstAta,
        },
        poolB: {
          mint: TOROSOL_MINT,
          tokenProgram: TOKEN_2022_PROGRAM_ID,
          stakePoolProgram: TOROSOL_STAKE_POOL_PROGRAM,
          stakePool: TOROSOL_STAKE_POOL,
          reserveStake: TOROSOL_RESERVE_STAKE,
          managerFeeAccount: TOROSOL_MANAGER_FEE_ATA,
        },
        amountIn: 1_000_000n,
        minOut: 1n,
        programId,
      }),
    ],
    cuLimit: 450_000,
  })

  // ===========================================================================
  // STEP 6: 0-Custody `toroUSDC / toroSOL` Orca Whirlpool + `60/40` POL + `handle_graph` (disc 30)!
  // ===========================================================================
  await refreshBlockhash()
  // Price: 1 toroSOL = (navSolPerToro * solUsd) toroUSDC
  const toroUsd = navSolPerToro * solUsd
  const corePriceBPerA = coreToroIsA ? toroUsd : 1 / toroUsd
  const coreDecA = coreToroIsA ? 9 : 6
  const coreDecB = coreToroIsA ? 6 : 9
  const coreSqrtPrice = priceToSqrtPriceX64(corePriceBPerA, coreDecA, coreDecB)
  const coreCenterTick = priceToTickIndex(corePriceBPerA, coreDecA, coreDecB)
  const coreTickLower = alignTickFloor(coreCenterTick - orcaTickSpacing * 32, orcaTickSpacing)
  const coreTickUpper = alignTickCeil(coreCenterTick + orcaTickSpacing * 32, orcaTickSpacing)
  const coreStarts = Array.from(
    new Set([
      tickArrayStartIndex(coreTickLower, orcaTickSpacing),
      tickArrayStartIndex(coreCenterTick, orcaTickSpacing),
      tickArrayStartIndex(coreTickUpper, orcaTickSpacing),
    ]),
  ).sort((a, b) => a - b)

  const setFeeIx = orcaConfig.equals(EMPIRE_DEFAULT_ORCA_CONFIG)
    ? [
        new TransactionInstruction({
          programId: ORCA_WHIRLPOOL_PROGRAM_ID,
          keys: [
            { pubkey: orcaConfig, isSigner: false, isWritable: false },
            { pubkey: coreWhirlpool, isSigner: false, isWritable: true },
            { pubkey: payer.publicKey, isSigner: true, isWritable: false },
          ],
          data: Buffer.concat([ORCA_DISC.setFeeRate, u16le(3000)]), // 30 bp so swap_managed_pair accrues clean LP fees!
        }),
      ]
    : []

  await runStep({
    stepId: '6a_init_torousdc_torosol_whirlpool',
    stepNumber: 6,
    title: 'Initialize 0-custody toroUSDC / toroSOL Orca Whirlpool (30bp) + Dynamic Tick Arrays',
    discrims: [],
    extraSigners: [coreVaultAKp, coreVaultBKp],
    instructions: [
      ixOrcaInitializePoolV2({
        config: orcaConfig,
        mintA: coreMintA,
        mintB: coreMintB,
        tokenProgramA: TOKEN_2022_PROGRAM_ID,
        tokenProgramB: TOKEN_2022_PROGRAM_ID,
        funder: payer.publicKey,
        tokenVaultA: coreVaultAKp.publicKey,
        tokenVaultB: coreVaultBKp.publicKey,
        tickSpacing: orcaTickSpacing,
        initialSqrtPrice: coreSqrtPrice,
      }),
      ...setFeeIx,
      ...coreStarts.map((st) =>
        ixOrcaInitializeDynamicTickArray({
          whirlpool: coreWhirlpool,
          funder: payer.publicKey,
          startTickIndex: st,
        }),
      ),
    ],
    cuLimit: 500_000,
  })

  await refreshBlockhash()
  const pairAssetAta = getAssociatedTokenAddressSync(
    layer1Pdas.wrappedMint,
    managedPairPda,
    true,
    TOKEN_2022_PROGRAM_ID,
  )
  const pairTorosolAta = getAssociatedTokenAddressSync(TOROSOL_MINT, managedPairPda, true, TOKEN_2022_PROGRAM_ID)
  const payerCorePosAta = getAssociatedTokenAddressSync(
    corePosMintKp.publicKey,
    payer.publicKey,
    false,
    TOKEN_2022_PROGRAM_ID,
  )
  const pairCorePosAta = getAssociatedTokenAddressSync(
    corePosMintKp.publicKey,
    managedPairPda,
    true,
    TOKEN_2022_PROGRAM_ID,
  )
  const coreTaLower = deriveWhirlpoolTickArrayPda(coreWhirlpool, tickArrayStartIndex(coreTickLower, orcaTickSpacing))
  const coreTaUpper = deriveWhirlpoolTickArrayPda(coreWhirlpool, tickArrayStartIndex(coreTickUpper, orcaTickSpacing))

  // Compute tight initial LP liquidity (~$1.00 toroUSDC + ~$1.00 toroSOL)
  const maxUsdcLp = 900_000n // 0.90 toroUSDC
  const maxToroLp = BigInt(Math.floor((0.9 / toroUsd) * 1e9))
  const { liquidity: coreLiq } = computeLiquidityForAmounts(
    coreSqrtPrice,
    coreTickLower,
    coreTickUpper,
    coreToroIsA ? maxToroLp : maxUsdcLp,
    coreToroIsA ? maxUsdcLp : maxToroLp,
  )

  await runStep({
    stepId: '6b_deposit_lp_transfer_nft_and_bootstrap_pair',
    stepNumber: 6,
    title: 'Open Position NFT -> seed toroUSDC/toroSOL LP -> lock NFT in ManagedPair PDA -> bootstrap (disc 20)',
    discrims: [20],
    extraSigners: [corePosMintKp],
    instructions: [
      ixOrcaOpenPositionT22({
        funder: payer.publicKey,
        owner: payer.publicKey,
        positionMint: corePosMintKp.publicKey,
        whirlpool: coreWhirlpool,
        tickLower: coreTickLower,
        tickUpper: coreTickUpper,
      }),
      ixOrcaIncreaseLiquidityV2({
        whirlpool: coreWhirlpool,
        tokenProgramA: TOKEN_2022_PROGRAM_ID,
        tokenProgramB: TOKEN_2022_PROGRAM_ID,
        positionAuthority: payer.publicKey,
        position: corePositionPda,
        positionTokenAccount: payerCorePosAta,
        mintA: coreMintA,
        mintB: coreMintB,
        ownerAtaA: coreToroIsA ? payerTorosolAta : payerToroUsdcAta,
        ownerAtaB: coreToroIsA ? payerToroUsdcAta : payerTorosolAta,
        vaultA: coreVaultAKp.publicKey,
        vaultB: coreVaultBKp.publicKey,
        tickArrayLower: coreTaLower,
        tickArrayUpper: coreTaUpper,
        liquidity: coreLiq > 0n ? coreLiq : 10_000n,
        tokenMaxA: coreToroIsA ? maxToroLp * 2n : maxUsdcLp * 2n,
        tokenMaxB: coreToroIsA ? maxUsdcLp * 2n : maxToroLp * 2n,
      }),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        pairCorePosAta,
        managedPairPda,
        corePosMintKp.publicKey,
        TOKEN_2022_PROGRAM_ID,
      ),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        pairAssetAta,
        managedPairPda,
        layer1Pdas.wrappedMint,
        TOKEN_2022_PROGRAM_ID,
      ),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        pairTorosolAta,
        managedPairPda,
        TOROSOL_MINT,
        TOKEN_2022_PROGRAM_ID,
      ),
      createTransferCheckedInstruction(
        payerCorePosAta,
        corePosMintKp.publicKey,
        pairCorePosAta,
        payer.publicKey,
        1n,
        0,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
      createCloseAccountInstruction(payerCorePosAta, payer.publicKey, payer.publicKey, [], TOKEN_2022_PROGRAM_ID),
      ixBootstrapMandatoryToroSolPool({
        payer: payer.publicKey,
        assetMint: layer1Pdas.wrappedMint,
        backingAccount: layer1Pdas.wrapVault,
        whirlpool: coreWhirlpool,
        position: corePositionPda,
        positionTokenAccount: pairCorePosAta,
        pairAssetAta,
        pairTorosolAta,
        tickSpacing: orcaTickSpacing,
        pairKind: 1, // WrappedAsset
        programId,
      }),
    ],
    cuLimit: 600_000,
  })

  await refreshBlockhash()
  const MIN_SQRT_PRICE = 4295048016n + 1n
  const MAX_SQRT_PRICE = 79226673515401279992447579055n - 1n

  await runStep({
    stepId: '6c_swap_managed_pair_dual_pr1508',
    stepNumber: 6,
    title: 'swap_managed_pair x2 same-slot (disc 27: generates 2-sided LP fees + triggers PR #1508!)',
    discrims: [27, 27],
    instructions: [
      ixSwapManagedPair({
        trader: payer.publicKey,
        managedPair: managedPairPda,
        assetMint: layer1Pdas.wrappedMint,
        whirlpool: coreWhirlpool,
        traderAtaA: coreToroIsA ? payerTorosolAta : payerToroUsdcAta,
        traderAtaB: coreToroIsA ? payerToroUsdcAta : payerTorosolAta,
        pairAssetAta,
        pairTorosolAta,
        tokenVaultA: coreVaultAKp.publicKey,
        tokenVaultB: coreVaultBKp.publicKey,
        tickSpacing: orcaTickSpacing,
        currentTick: coreCenterTick,
        aToB: coreToroIsA, // leg 1: toroSOL -> toroUSDC
        amountIn: 500_000n,
        minAmountOut: 1n,
        sqrtPriceLimit: coreToroIsA ? MIN_SQRT_PRICE : MAX_SQRT_PRICE,
        programId,
      }),
      ixSwapManagedPair({
        trader: payer.publicKey,
        managedPair: managedPairPda,
        assetMint: layer1Pdas.wrappedMint,
        whirlpool: coreWhirlpool,
        traderAtaA: coreToroIsA ? payerTorosolAta : payerToroUsdcAta,
        traderAtaB: coreToroIsA ? payerToroUsdcAta : payerTorosolAta,
        pairAssetAta,
        pairTorosolAta,
        tokenVaultA: coreVaultAKp.publicKey,
        tokenVaultB: coreVaultBKp.publicKey,
        tickSpacing: orcaTickSpacing,
        currentTick: coreCenterTick,
        aToB: !coreToroIsA, // leg 2: toroUSDC -> toroSOL (same slot triggers PR #1508!)
        amountIn: 50_000n,
        minAmountOut: 1n,
        sqrtPriceLimit: !coreToroIsA ? MIN_SQRT_PRICE : MAX_SQRT_PRICE,
        programId,
      }),
    ],
    cuLimit: 600_000,
  })

  await refreshBlockhash()
  const syntheticPair = {
    address: managedPairPda,
    twapLastTimestamp: 0n,
    twapLastSlot: 0n,
    whirlpoolFeeCurrentBps: 50,
    whirlpoolFeeMode: 2,
    burnSplitCurrentBps: 6000,
    minRebalanceSlots: 10n,
    lastRebalanceSlot: 0n,
    rebalanceCount: 0n,
    crankCount: 0n,
    totalAssetBurned: 0n,
    totalTorosolBurned: 0n,
    totalLiqAddedAsset: 0n,
    totalLiqAddedTorosol: 0n,
    pendingAddLiqAsset: 0n,
    pendingAddLiqTorosol: 0n,
    pendingProtocolSinkAsset: 0n,
    pendingSlotRefAsset: 0n,
    pendingSlotRefTorosol: 0n,
    totalCreatorHarvestedAsset: 0n,
    totalCreatorHarvestedTorosol: 0n,
    minHarvestThreshold: 10n,
    minCrankCooldownSecs: 0n,
    lastRebalanceTs: 0n,
    keeperBountyPoolAsset: 0n,
    keeperBountyPoolTorosol: 0n,
    depthAllocatedTotal: 0n,
    widthAllocatedTotal: 0n,
    minExpandSurplus: 1n,
    tickLower: coreTickLower,
    tickUpper: coreTickUpper,
    lowerWidthTicks: orcaTickSpacing * 16,
    upperWidthTicks: orcaTickSpacing * 16,
    hysteresisTicks: orcaTickSpacing * 2,
    lastFloorTick: coreCenterTick,
    tickSpacingI32: orcaTickSpacing,
    flags: 0,
    tickSpacing: orcaTickSpacing,
    creatorHarvestBps: 0,
    crankTipBps: 150,
    protocolFeeBpsFloor: 1000,
    maxSpotTwapDevBps: 500,
    inventoryImbalanceBps: 500,
    keeperBountyBps: 150,
    bridgeEdgesCount: 0,
    assetMint: layer1Pdas.wrappedMint,
    torosolMint: TOROSOL_MINT,
    backingAccount: layer1Pdas.wrapVault,
    backingProgram: programId,
    whirlpool: coreWhirlpool,
    whirlpoolsConfig: orcaConfig,
    tokenVaultA: coreVaultAKp.publicKey,
    tokenVaultB: coreVaultBKp.publicKey,
    position: corePositionPda,
    positionMint: corePosMintKp.publicKey,
    positionTokenAccount: pairCorePosAta,
    pairAssetAta,
    pairTorosolAta,
    creator: payer.publicKey,
    creatorFeeAssetAta: pairAssetAta,
    creatorFeeTorosolAta: pairTorosolAta,
    pairKind: 1,
    torosolIsA: coreToroIsA,
    assetDecimals: 6,
    bump: 0,
    solBridgeBump: 0,
    graphExpandEnabled: true,
  }

  let livePair = syntheticPair
  if (opts.execute) {
    const livePairInfo = await connection.getAccountInfo(managedPairPda, 'confirmed')
    if (livePairInfo && livePairInfo.owner.equals(programId)) {
      livePair = decodeManagedPair(managedPairPda, livePairInfo.data)
      catalog.addresses.coreWhirlpool = livePair.whirlpool.toBase58()
      catalog.addresses.corePosition = livePair.position.toBase58()
    }
    if (catalog.addresses.launchedLstStakePool) {
      const spInfo = await connection.getAccountInfo(new PublicKey(catalog.addresses.launchedLstStakePool), 'confirmed')
      if (spInfo && spInfo.data.length >= 274) {
        const tl = spInfo.data.readBigUInt64LE(258)
        const sup = spInfo.data.readBigUInt64LE(266)
        catalog.proofs.launchedLstNavBefore = 1.0
        if (sup > 0n) catalog.proofs.launchedLstNavAfter = Number(tl) / Number(sup)
      }
    }
  }
  const activeCoreTaLower = deriveWhirlpoolTickArrayPda(
    livePair.whirlpool,
    tickArrayStartIndex(livePair.tickLower, livePair.tickSpacing),
  )
  const activeCoreTaUpper = deriveWhirlpoolTickArrayPda(
    livePair.whirlpool,
    tickArrayStartIndex(livePair.tickUpper, livePair.tickSpacing),
  )

  await runStep({
    stepId: '6d_crank_60_40_and_adaptive_fee',
    stepNumber: 6,
    title: 'crank_60_40 (disc 21, 60% burn / 40% LP surplus) + crank_adaptive_fee (disc 24)',
    discrims: [21, 24],
    instructions: [
      buildCrank6040Ix({
        caller: payer.publicKey,
        pair: livePair,
        callerTipAssetAta: payerToroUsdcAta,
        callerTipTorosolAta: payerTorosolAta,
        harvestWithheldMint: false, // mint withdraw authority belongs to WrapVault; collect LP + slot-ref fees!
        collectLpFees: true,
        programId,
      }),
      buildCrankAdaptiveFeeIx({
        caller: payer.publicKey,
        pair: livePair,
        wrappedEscrow: layer1Pdas.escrow,
        wrappedUnderlyingMint: USDC_MINT,
        programId,
      }),
    ],
    cuLimit: 850_000,
  })

  // Step 6e: Tier 0 PreferredMember WIDTH edge pool setup (`toro2USDC / toroSOL`, liquidity > 0 per #785!)
  await refreshBlockhash()
  const widthToroIsA = widthMintA.equals(TOROSOL_MINT)
  const widthPriceBPerA = widthToroIsA ? toroUsd : 1 / toroUsd
  const widthSqrtPrice = priceToSqrtPriceX64(widthPriceBPerA, widthToroIsA ? 9 : 6, widthToroIsA ? 6 : 9)
  const widthCenterTick = priceToTickIndex(widthPriceBPerA, widthToroIsA ? 9 : 6, widthToroIsA ? 6 : 9)
  const widthTickLower = alignTickFloor(widthCenterTick - orcaTickSpacing * 32, orcaTickSpacing)
  const widthTickUpper = alignTickCeil(widthCenterTick + orcaTickSpacing * 32, orcaTickSpacing)
  const widthTaLower = deriveWhirlpoolTickArrayPda(
    widthWhirlpool,
    tickArrayStartIndex(widthTickLower, orcaTickSpacing),
  )
  const widthTaUpper = deriveWhirlpoolTickArrayPda(
    widthWhirlpool,
    tickArrayStartIndex(widthTickUpper, orcaTickSpacing),
  )
  const pairToro2UsdcAta = getAssociatedTokenAddressSync(
    layer2Pdas.wrappedMint,
    managedPairPda,
    true,
    TOKEN_2022_PROGRAM_ID,
  )
  const pairWidthPosAta = getAssociatedTokenAddressSync(
    widthPosMintKp.publicKey,
    managedPairPda,
    true,
    TOKEN_2022_PROGRAM_ID,
  )
  const payerWidthPosAta = getAssociatedTokenAddressSync(
    widthPosMintKp.publicKey,
    payer.publicKey,
    false,
    TOKEN_2022_PROGRAM_ID,
  )
  const maxUsdc2Lp = 100_000n // 0.10 toro2USDC seed liquidity so widthWhirlpool.liquidity > 0 (#785 #2!)
  const maxToroWidthLp = BigInt(Math.floor((0.1 / toroUsd) * 1e9))
  const { liquidity: widthSeedLiq } = computeLiquidityForAmounts(
    widthSqrtPrice,
    widthTickLower,
    widthTickUpper,
    widthToroIsA ? maxToroWidthLp : maxUsdc2Lp,
    widthToroIsA ? maxUsdc2Lp : maxToroWidthLp,
  )

  await runStep({
    stepId: '6e_handle_graph_width_tier0_setup',
    stepNumber: 6,
    title: 'Setup Tier-0 toro2USDC/toroSOL pool (liquidity > 0 per #785) + 0-custody PDA Position NFT',
    discrims: [],
    extraSigners: [widthVaultAKp, widthVaultBKp, widthPosMintKp],
    instructions: [
      ixOrcaInitializePoolV2({
        config: orcaConfig,
        mintA: widthMintA,
        mintB: widthMintB,
        tokenProgramA: TOKEN_2022_PROGRAM_ID,
        tokenProgramB: TOKEN_2022_PROGRAM_ID,
        funder: payer.publicKey,
        tokenVaultA: widthVaultAKp.publicKey,
        tokenVaultB: widthVaultBKp.publicKey,
        tickSpacing: orcaTickSpacing,
        initialSqrtPrice: widthSqrtPrice,
      }),
      ...Array.from(
        new Set([
          tickArrayStartIndex(widthTickLower, orcaTickSpacing),
          tickArrayStartIndex(widthCenterTick, orcaTickSpacing),
          tickArrayStartIndex(widthTickUpper, orcaTickSpacing),
        ]),
      ).map((st) =>
        ixOrcaInitializeDynamicTickArray({
          whirlpool: widthWhirlpool,
          funder: payer.publicKey,
          startTickIndex: st,
        }),
      ),
      ixOrcaOpenPositionT22({
        funder: payer.publicKey,
        owner: payer.publicKey,
        positionMint: widthPosMintKp.publicKey,
        whirlpool: widthWhirlpool,
        tickLower: widthTickLower,
        tickUpper: widthTickUpper,
      }),
      ixOrcaIncreaseLiquidityV2({
        whirlpool: widthWhirlpool,
        tokenProgramA: TOKEN_2022_PROGRAM_ID,
        tokenProgramB: TOKEN_2022_PROGRAM_ID,
        positionAuthority: payer.publicKey,
        position: widthPositionPda,
        positionTokenAccount: payerWidthPosAta,
        mintA: widthMintA,
        mintB: widthMintB,
        ownerAtaA: widthToroIsA ? payerTorosolAta : payerToro2UsdcAta,
        ownerAtaB: widthToroIsA ? payerToro2UsdcAta : payerTorosolAta,
        vaultA: widthVaultAKp.publicKey,
        vaultB: widthVaultBKp.publicKey,
        tickArrayLower: widthTaLower,
        tickArrayUpper: widthTaUpper,
        liquidity: widthSeedLiq > 0n ? widthSeedLiq : 1_000n,
        tokenMaxA: widthToroIsA ? maxToroWidthLp * 2n : maxUsdc2Lp * 2n,
        tokenMaxB: widthToroIsA ? maxUsdc2Lp * 2n : maxToroWidthLp * 2n,
      }),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        pairWidthPosAta,
        managedPairPda,
        widthPosMintKp.publicKey,
        TOKEN_2022_PROGRAM_ID,
      ),
      createAssociatedTokenAccountIdempotentInstruction(
        payer.publicKey,
        pairToro2UsdcAta,
        managedPairPda,
        layer2Pdas.wrappedMint,
        TOKEN_2022_PROGRAM_ID,
      ),
      createTransferCheckedInstruction(
        payerWidthPosAta,
        widthPosMintKp.publicKey,
        pairWidthPosAta,
        payer.publicKey,
        1n,
        0,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
      createCloseAccountInstruction(payerWidthPosAta, payer.publicKey, payer.publicKey, [], TOKEN_2022_PROGRAM_ID),
      // Seed counterparty toro2USDC in PDA ATA so 2-sided Width LP expansion adds cleanly
      createTransferCheckedInstruction(
        payerToro2UsdcAta,
        layer2Pdas.wrappedMint,
        pairToro2UsdcAta,
        payer.publicKey,
        50_000n,
        6,
        [],
        TOKEN_2022_PROGRAM_ID,
      ),
    ],
    cuLimit: 800_000,
  })

  await refreshBlockhash()
  // Step 6f: 1-sided toroSOL swaps x2 (same-slot PR #1508 + LP fees!) + crank_60_40 accruing toroSOL surplus for handle_graph!
  await runStep({
    stepId: '6f_accrue_surplus_for_handle_graph',
    stepNumber: 6,
    title: 'swap_managed_pair x2 (PR #1508 toroSOL fees) + crank_60_40 funding handle_graph surplus',
    discrims: [27, 27, 21],
    instructions: [
      ixSwapManagedPair({
        trader: payer.publicKey,
        managedPair: managedPairPda,
        assetMint: layer1Pdas.wrappedMint,
        whirlpool: livePair.whirlpool,
        traderAtaA: livePair.torosolIsA ? payerTorosolAta : payerToroUsdcAta,
        traderAtaB: livePair.torosolIsA ? payerToroUsdcAta : payerTorosolAta,
        pairAssetAta: livePair.pairAssetAta,
        pairTorosolAta: livePair.pairTorosolAta,
        tokenVaultA: livePair.tokenVaultA,
        tokenVaultB: livePair.tokenVaultB,
        tickSpacing: livePair.tickSpacing,
        currentTick: coreCenterTick,
        aToB: livePair.torosolIsA,
        amountIn: 2_000_000n,
        minAmountOut: 1n,
        sqrtPriceLimit: livePair.torosolIsA ? MIN_SQRT_PRICE : MAX_SQRT_PRICE,
        programId,
      }),
      ixSwapManagedPair({
        trader: payer.publicKey,
        managedPair: managedPairPda,
        assetMint: layer1Pdas.wrappedMint,
        whirlpool: livePair.whirlpool,
        traderAtaA: livePair.torosolIsA ? payerTorosolAta : payerToroUsdcAta,
        traderAtaB: livePair.torosolIsA ? payerToroUsdcAta : payerTorosolAta,
        pairAssetAta: livePair.pairAssetAta,
        pairTorosolAta: livePair.pairTorosolAta,
        tokenVaultA: livePair.tokenVaultA,
        tokenVaultB: livePair.tokenVaultB,
        tickSpacing: livePair.tickSpacing,
        currentTick: coreCenterTick,
        aToB: livePair.torosolIsA,
        amountIn: 2_000_000n,
        minAmountOut: 1n,
        sqrtPriceLimit: livePair.torosolIsA ? MIN_SQRT_PRICE : MAX_SQRT_PRICE,
        programId,
      }),
      buildCrank6040Ix({
        caller: payer.publicKey,
        pair: livePair,
        callerTipAssetAta: payerToroUsdcAta,
        callerTipTorosolAta: payerTorosolAta,
        harvestWithheldMint: false,
        collectLpFees: true,
        programId,
      }),
    ],
    cuLimit: 1_100_000,
  })

  await refreshBlockhash()
  await runStep({
    stepId: '6g_handle_graph_width_tier0_expand',
    stepNumber: 6,
    title: 'handle_graph WIDTH leg (disc 30, Tier 0 PreferredMember toro2USDC/toroSOL +50bp bonus)',
    discrims: [30],
    instructions: [
      buildHandleGraphIx({
        caller: payer.publicKey,
        pair: livePair,
        targetWhirlpool: widthWhirlpool,
        targetWhirlpoolsConfig: orcaConfig,
        counterpartyMember: layer2Pdas.wrapVault, // Tier 0 live toro-protocol member!
        targetPosition: widthPositionPda,
        targetPositionTokenAccount: pairWidthPosAta,
        targetMintA: widthMintA,
        targetMintB: widthMintB,
        pdaAtaA: widthToroIsA ? livePair.pairTorosolAta : pairToro2UsdcAta,
        pdaAtaB: widthToroIsA ? pairToro2UsdcAta : livePair.pairTorosolAta,
        targetVaultA: widthVaultAKp.publicKey,
        targetVaultB: widthVaultBKp.publicKey,
        tickArrayLower: widthTaLower,
        tickArrayUpper: widthTaUpper,
        callerBountyTorosolAta: payerTorosolAta,
        expandWidth: true,
        isNewEdge: true,
        programId,
      }),
    ],
    cuLimit: 650_000,
  })

  // ===========================================================================
  // STEP 7: Live `torosol.fun` Indexer Proof + `@staccdot/toro-keeper` Auto-Discovery Check
  // ===========================================================================
  try {
    const [evRes, assetsRes] = await Promise.all([
      fetch(`${DEFAULT_TOROSOL_API_BASE}/api/events?limit=25`),
      fetch(`${DEFAULT_TOROSOL_API_BASE}/api/assets`),
    ])
    if (evRes.ok) {
      const evJson = (await evRes.json()) as { events?: unknown[] }
      catalog.proofs.torosolFunEventsIndexed = Array.isArray(evJson.events) ? evJson.events.length : 0
    }
    if (assetsRes.ok) {
      const aJson = (await assetsRes.json()) as { assets?: unknown[] }
      catalog.proofs.torosolFunAssetsCount = Array.isArray(aJson.assets) ? aJson.assets.length : 0
    }
  } catch {
    // Non-fatal in offline/plan-only verification
  }

  if (!opts.planOnly) {
    try {
      const discovered = await discoverProtocolAccounts(connection, programId)
      const planned = planProfitableCranks(discovered, { keeper: payer.publicKey })
      catalog.proofs.keeperDiscovered = {
        hasConfig: Boolean(discovered.protocolConfig),
        launchedLsts: discovered.launchedLsts.length,
        wrapVaults: discovered.wrapVaults.length,
        managedPairs: discovered.managedPairs.length,
        plannedActions: planned.length,
      }
      const endBal = (await connection.getBalance(payer.publicKey, 'confirmed')) / LAMPORTS_PER_SOL
      catalog.budget.endBalanceSol = endBal
      catalog.budget.netSpentSol = Math.max(0, startBalanceSol - endBal)
    } catch {
      // Non-fatal if program is not deployed yet during dry-run
    }
  }

  // Persist catalog & markdown receipts cleanly (never clobber MAINNET_LIVE with DRY_RUN_PLAN!)
  let existingIsLive = false
  if (fs.existsSync(receiptsJsonPath)) {
    try {
      const prev = JSON.parse(fs.readFileSync(receiptsJsonPath, 'utf8')) as { mode?: string }
      existingIsLive = prev.mode === 'MAINNET_LIVE'
    } catch {
      existingIsLive = false
    }
  }

  if (opts.execute || !existingIsLive) {
    fs.mkdirSync(path.dirname(receiptsJsonPath), { recursive: true })
    fs.mkdirSync(path.dirname(receiptsMdPath), { recursive: true })
    fs.writeFileSync(receiptsJsonPath, `${JSON.stringify(catalog, null, 2)}\n`, 'utf8')
    fs.writeFileSync(receiptsMdPath, renderReceiptsMarkdown(catalog), 'utf8')
  }

  const maxWire = Math.max(...catalog.receipts.map((r) => r.wireBytes), 0)
  const allFitV1 = catalog.receipts.every((r) => r.fitsV1Limit && r.wireBytes <= V1_MAX_TX_BYTES)
  console.log('')
  console.log('=== E2E LITANY SUMMARY ===')
  console.log(
    `mode=${catalog.mode} | steps=${catalog.receipts.length} | maxTxV1WireBytes=${maxWire}B (<=4096B: ${allFitV1}) | torosol.fun events=${catalog.proofs.torosolFunEventsIndexed ?? 0}, assets=${catalog.proofs.torosolFunAssetsCount ?? 0}`,
  )
  console.log(`catalog:  receipts/mainnet_e2e_catalog.json`)
  console.log(`markdown: docs/MAINNET_E2E_RECEIPTS.md`)
}

if (import.meta.main) {
  main().catch((err) => {
    console.error(`[mainnet_e2e_litany] fatal: ${err instanceof Error ? err.message : String(err)}`)
    process.exit(1)
  })
}
