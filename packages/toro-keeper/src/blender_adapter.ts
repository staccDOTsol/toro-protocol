import { PublicKey, TransactionInstruction } from '@solana/web3.js'
import { TOKEN_2022_PROGRAM_ID } from './constants.js'

/**
 * Permissionless BlenderVaults & BlenderBinary crank adapter for toro-keeper.
 *
 * Mirrors staccDOTsol/blender-vaults Lean 4.36 invariants:
 * - Factored unsigned Q64.64 CLMM base weight w_b(s) (Lean T6-T7)
 * - Master Delta-Neutral split f_LP = L/(L+w_b), f_perp = w_b/(L+w_b) (Lean T1-T5)
 * - Strict slot window for blender_binary oracle settlement: mintEndSlot < slot <= decideEndSlot (Lean T21)
 */

export const BLENDER_VAULTS_PROGRAM_ID = new PublicKey('8gyrzcYivmXj4itFgTTbXbdnusVUQRQ6AyqhQvqo8XXQ')
export const BLENDER_BINARY_PROGRAM_ID = new PublicKey('55U6wiXKCSjh8YzN1hmcaag2cEmRKW7NXGVpC15dKwen')
export const BLENDER_VENUE_PROGRAM_ID = new PublicKey('9ENg28pf5XrzQb9syLZyb9VWmUT4widnNyR3aaCN43k7')
export const PREDICT_PM_AMM_PROGRAM_ID = new PublicKey('EvWE8LGzzyZRDASKLnLBy9qZRuL8iaJYiPf2mRZh75yV')

/** Live initialized Solana Mainnet BlenderVaults x toroSOL/USDC accounts (vaultId=1, shortPoolId=1). */
export const BLENDER_MAINNET_ACCOUNTS = {
  vault: new PublicKey('DjZvjPiaZKgmfmgZoypAME6xJKPware2RTb1d62bxFon'),
  vaultShareMint: new PublicKey('6gVze9WAr9e5qY8NQ2eZdw2BiGvLN7h3dFgJR7ZezkL6'),
  shortPool: new PublicKey('GnsbrqxuWD2bgAow7DYxJAdnbEBFANmt2jjKBK7zWDJP'),
  shortShareMint: new PublicKey('85uVh4QS9aC3vwhbTaXE8K36QKaV64CRQctzkarysRTe'),
  venueMarket: new PublicKey('FwX2X3iFyk41A6PwQAYnBfMCf313j4YbptgWWUbiyERi'),
  venueBank: new PublicKey('DeNZ5P3ohEDJ4YjRKEMfTPYtDLVVF2BSyLrAYGQu3xuh'),
  binaryMarket: new PublicKey('HnmDxSe9Bmn1cw6LkEhPa46w3avycMMVxjRVjLqCsdDJ'),
  perpPosition: new PublicKey('5FwcY6KVbQBKw3Sxe5fvvsv1uZkuZSU9VSfHRXgUW8hd'),
  lpPosition: new PublicKey('Gy6fq3NZErM1vVxwwwW6ZXzFpAyXgiXTk8aN9KtcgNS1'),
} as const

export const BLENDER_VAULTS_IX_DISCRIM = {
  initShortPool: 0,
  mintShortReceipt: 1,
  burnShortReceipt: 2,
  crankRebalanceShort: 3,
  initVault: 4,
  deposit: 5,
  withdraw: 6,
  crankRebalance: 7,
  buyBinaryHedge: 8,
  redeemBinaryHedge: 9,
  updateVaultParams: 10,
  setDepositsPaused: 11,
  harvestFees: 12,
  initLongPool: 13,
  mintLongReceipt: 14,
  burnLongReceipt: 15,
  crankRebalanceLong: 16,
} as const

const BPS = 10_000n

export interface BlenderVaultSnapshot {
  address: PublicKey
  baseMint: PublicKey
  quoteMint: PublicKey
  leverageBps: bigint
  sqrtPriceX64: bigint
  sqrtLowerX64: bigint
  sqrtUpperX64: bigint
  lpEquityQuote: bigint
  perpShortNotionalQuote: bigint
  totalEquityQuote: bigint
  minRebalanceDriftBps: bigint
  lastRebalanceTs: bigint
  cooldownSecs: bigint
  crankBountyLamports: bigint
}

export interface BlenderBinarySnapshot {
  address: PublicKey
  marketKind: 'OUT_OF_RANGE' | 'FUNDING_NEG' | 'PRICE_ABOVE'
  settled: boolean
  mintEndSlot: bigint
  decideEndSlot: bigint
  settleBountyLamports: bigint
}

export interface PlannedBlenderCrank {
  kind: 'blender_crank_rebalance' | 'blender_settle_oracle'
  programId: PublicKey
  targetAccount: PublicKey
  reason: string
  expectedBountyLamports: bigint
  netProfitLamports: bigint
  deltaDriftBps?: bigint
  wbBps?: bigint
}

export function clmmBaseWeightBps(s: bigint, sa: bigint, sb: bigint): bigint {
  if (sa <= 0n || sb <= sa) throw new RangeError('Invalid CLMM bounds')
  if (s <= sa) return BPS
  if (s >= sb) return 0n
  const A = s * (sb - s)
  const B = sb * (s - sa)
  return (A * BPS) / (A + B)
}

export function computeBlenderDeltaDriftBps(vault: BlenderVaultSnapshot): {
  wbBps: bigint
  targetShortNotionalQuote: bigint
  deltaDriftBps: bigint
} {
  const wbBps = clmmBaseWeightBps(vault.sqrtPriceX64, vault.sqrtLowerX64, vault.sqrtUpperX64)
  const targetShortNotionalQuote = (vault.lpEquityQuote * wbBps) / BPS
  if (vault.totalEquityQuote <= 0n) {
    return { wbBps, targetShortNotionalQuote, deltaDriftBps: 0n }
  }
  const diff =
    targetShortNotionalQuote >= vault.perpShortNotionalQuote
      ? targetShortNotionalQuote - vault.perpShortNotionalQuote
      : vault.perpShortNotionalQuote - targetShortNotionalQuote
  const deltaDriftBps = (diff * BPS) / vault.totalEquityQuote
  return { wbBps, targetShortNotionalQuote, deltaDriftBps }
}

export function isBlenderBinarySettleable(market: BlenderBinarySnapshot, currentSlot: bigint): boolean {
  if (market.settled) return false
  // Lean T21 strict slot disjointness: mintEndSlot < slot <= decideEndSlot
  return currentSlot > market.mintEndSlot && currentSlot <= market.decideEndSlot
}

export function planBlenderCranks(params: {
  vaults: BlenderVaultSnapshot[]
  binaries: BlenderBinarySnapshot[]
  nowTs: bigint
  currentSlot: bigint
  txFeeLamports?: bigint
  minProfitLamports?: bigint
}): PlannedBlenderCrank[] {
  const txFee = params.txFeeLamports ?? 5_000n
  const minProfit = params.minProfitLamports ?? 3_000n
  const out: PlannedBlenderCrank[] = []

  for (const v of params.vaults) {
    if (params.nowTs < v.lastRebalanceTs + v.cooldownSecs) continue
    const { wbBps, deltaDriftBps } = computeBlenderDeltaDriftBps(v)
    if (deltaDriftBps < v.minRebalanceDriftBps) continue
    const netProfit = v.crankBountyLamports - txFee
    if (netProfit < minProfit) continue
    out.push({
      kind: 'blender_crank_rebalance',
      programId: BLENDER_VAULTS_PROGRAM_ID,
      targetAccount: v.address,
      reason: `crank_rebalance (wb=${wbBps}bp, drift=${deltaDriftBps}bp >= ${v.minRebalanceDriftBps}bp)`,
      expectedBountyLamports: v.crankBountyLamports,
      netProfitLamports: netProfit,
      deltaDriftBps,
      wbBps,
    })
  }

  for (const m of params.binaries) {
    if (!isBlenderBinarySettleable(m, params.currentSlot)) continue
    const netProfit = m.settleBountyLamports - txFee
    if (netProfit < minProfit) continue
    out.push({
      kind: 'blender_settle_oracle',
      programId: BLENDER_BINARY_PROGRAM_ID,
      targetAccount: m.address,
      reason: `settle_oracle (${m.marketKind}, slot=${params.currentSlot} in (${m.mintEndSlot}, ${m.decideEndSlot}])`,
      expectedBountyLamports: m.settleBountyLamports,
      netProfitLamports: netProfit,
    })
  }

  out.sort((a, b) => (b.netProfitLamports > a.netProfitLamports ? 1 : b.netProfitLamports < a.netProfitLamports ? -1 : 0))
  return out
}

function u64LeBytes(value: bigint | number): Uint8Array {
  const buf = new Uint8Array(8)
  const view = new DataView(buf.buffer)
  view.setBigUint64(0, BigInt(value), true)
  return buf
}

export interface BlenderTorosolVaultPdas {
  vault: PublicKey
  vaultShareMint: PublicKey
  quoteVault: PublicKey
  baseVault: PublicKey
  shortReceiptVault: PublicKey
  shortPool: PublicKey
  shortShareMint: PublicKey
  shortQuoteVault: PublicKey
  venueMarket: PublicKey
  venueBaseVault: PublicKey
  venueQuoteVault: PublicKey
  venuePerpVault: PublicKey
  perpPosition: PublicKey
  lpPosition: PublicKey
  shortPerpPosition: PublicKey
}

/**
 * Derives canonical BlenderVaults + BlenderVenue PDAs for any (quoteMint, baseMint) pair
 * (e.g. quoteMint=WSOL or USDC, baseMint=toroSOL) matching staccDOTsol/blender-vaults/packages/sdk/src/pdas.ts.
 */
export function deriveBlenderTorosolVaultPdas(params: {
  quoteMint: PublicKey
  baseMint: PublicKey
  vaultId?: bigint | number
  shortPoolId?: bigint | number
  vaultsProgramId?: PublicKey
  venueProgramId?: PublicKey
}): BlenderTorosolVaultPdas {
  const vaultsProgram = params.vaultsProgramId ?? BLENDER_VAULTS_PROGRAM_ID
  const venueProgram = params.venueProgramId ?? BLENDER_VENUE_PROGRAM_ID
  const vaultId = params.vaultId ?? 0n
  const shortPoolId = params.shortPoolId ?? 0n
  const enc = new TextEncoder()

  const [vault] = PublicKey.findProgramAddressSync(
    [enc.encode('vault'), params.quoteMint.toBytes(), params.baseMint.toBytes(), u64LeBytes(vaultId)],
    vaultsProgram,
  )
  const [vaultShareMint] = PublicKey.findProgramAddressSync(
    [enc.encode('vault_mint'), vault.toBytes()],
    vaultsProgram,
  )
  const [quoteVault] = PublicKey.findProgramAddressSync(
    [enc.encode('vault_qvault'), vault.toBytes()],
    vaultsProgram,
  )
  const [baseVault] = PublicKey.findProgramAddressSync(
    [enc.encode('vault_bvault'), vault.toBytes()],
    vaultsProgram,
  )
  const [shortReceiptVault] = PublicKey.findProgramAddressSync(
    [enc.encode('vault_short_rcpt'), vault.toBytes()],
    vaultsProgram,
  )

  const [shortPool] = PublicKey.findProgramAddressSync(
    [enc.encode('short_pool'), params.quoteMint.toBytes(), params.baseMint.toBytes(), u64LeBytes(shortPoolId)],
    vaultsProgram,
  )
  const [shortShareMint] = PublicKey.findProgramAddressSync(
    [enc.encode('short_mint'), shortPool.toBytes()],
    vaultsProgram,
  )
  const [shortQuoteVault] = PublicKey.findProgramAddressSync(
    [enc.encode('short_qvault'), shortPool.toBytes()],
    vaultsProgram,
  )

  const [venueMarket] = PublicKey.findProgramAddressSync(
    [enc.encode('venue_market'), params.baseMint.toBytes(), params.quoteMint.toBytes()],
    venueProgram,
  )
  const [venueBaseVault] = PublicKey.findProgramAddressSync(
    [enc.encode('venue_base_vault'), venueMarket.toBytes()],
    venueProgram,
  )
  const [venueQuoteVault] = PublicKey.findProgramAddressSync(
    [enc.encode('venue_quote_vault'), venueMarket.toBytes()],
    venueProgram,
  )
  const [venuePerpVault] = PublicKey.findProgramAddressSync(
    [enc.encode('venue_perp_vault'), venueMarket.toBytes()],
    venueProgram,
  )
  const [perpPosition] = PublicKey.findProgramAddressSync(
    [enc.encode('perp_pos'), venueMarket.toBytes(), vault.toBytes()],
    venueProgram,
  )
  const [lpPosition] = PublicKey.findProgramAddressSync(
    [enc.encode('lp_pos'), venueMarket.toBytes(), vault.toBytes()],
    venueProgram,
  )
  const [shortPerpPosition] = PublicKey.findProgramAddressSync(
    [enc.encode('perp_pos'), venueMarket.toBytes(), shortPool.toBytes()],
    venueProgram,
  )

  return {
    vault,
    vaultShareMint,
    quoteVault,
    baseVault,
    shortReceiptVault,
    shortPool,
    shortShareMint,
    shortQuoteVault,
    venueMarket,
    venueBaseVault,
    venueQuoteVault,
    venuePerpVault,
    perpPosition,
    lpPosition,
    shortPerpPosition,
  }
}

/**
 * Builds the Anchor v2 1-byte discriminator (disc=7) permissionless crank_rebalance instruction
 * for blender_vaults (exact 22-account layout from staccDOTsol/blender-vaults/packages/sdk/src/instructions/vaults.ts).
 */
export function buildBlenderCrankRebalanceIx(args: {
  keeper: PublicKey
  keeperQuoteAccount: PublicKey
  quoteMint: PublicKey
  baseMint: PublicKey
  pdas: BlenderTorosolVaultPdas
  venueProgram?: PublicKey
  quoteTokenProgram?: PublicKey
  baseTokenProgram?: PublicKey
  shareTokenProgram?: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = args.programId ?? BLENDER_VAULTS_PROGRAM_ID
  return new TransactionInstruction({
    programId,
    keys: [
      { pubkey: args.keeper, isSigner: true, isWritable: false },
      { pubkey: args.keeperQuoteAccount, isSigner: false, isWritable: true },
      { pubkey: args.pdas.vault, isSigner: false, isWritable: true },
      { pubkey: args.pdas.quoteVault, isSigner: false, isWritable: true },
      { pubkey: args.pdas.baseVault, isSigner: false, isWritable: true },
      { pubkey: args.quoteMint, isSigner: false, isWritable: false },
      { pubkey: args.baseMint, isSigner: false, isWritable: false },
      { pubkey: args.pdas.venueMarket, isSigner: false, isWritable: true },
      { pubkey: args.pdas.venueBaseVault, isSigner: false, isWritable: true },
      { pubkey: args.pdas.venueQuoteVault, isSigner: false, isWritable: true },
      { pubkey: args.pdas.venuePerpVault, isSigner: false, isWritable: true },
      { pubkey: args.pdas.perpPosition, isSigner: false, isWritable: true },
      { pubkey: args.pdas.lpPosition, isSigner: false, isWritable: true },
      { pubkey: args.pdas.shortPool, isSigner: false, isWritable: true },
      { pubkey: args.pdas.shortShareMint, isSigner: false, isWritable: true },
      { pubkey: args.pdas.shortQuoteVault, isSigner: false, isWritable: true },
      { pubkey: args.pdas.shortPerpPosition, isSigner: false, isWritable: true },
      { pubkey: args.pdas.shortReceiptVault, isSigner: false, isWritable: true },
      { pubkey: args.venueProgram ?? BLENDER_VENUE_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: args.quoteTokenProgram ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: args.baseTokenProgram ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: args.shareTokenProgram ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    ],
    data: Buffer.from([BLENDER_VAULTS_IX_DISCRIM.crankRebalance]),
  })
}

/**
 * Builds the Anchor v2 1-byte discriminator (disc=12) permissionless harvest_fees instruction
 * for blender_vaults (exact 5-account layout).
 */
export function buildBlenderHarvestFeesIx(args: {
  caller: PublicKey
  vault: PublicKey
  shareMint: PublicKey
  feeRecipientShareAccount: PublicKey
  shareTokenProgram?: PublicKey
  programId?: PublicKey
}): TransactionInstruction {
  const programId = args.programId ?? BLENDER_VAULTS_PROGRAM_ID
  return new TransactionInstruction({
    programId,
    keys: [
      { pubkey: args.caller, isSigner: true, isWritable: false },
      { pubkey: args.vault, isSigner: false, isWritable: true },
      { pubkey: args.shareMint, isSigner: false, isWritable: true },
      { pubkey: args.feeRecipientShareAccount, isSigner: false, isWritable: true },
      { pubkey: args.shareTokenProgram ?? TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
    ],
    data: Buffer.from([BLENDER_VAULTS_IX_DISCRIM.harvestFees]),
  })
}
