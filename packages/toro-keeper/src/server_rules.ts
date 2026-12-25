import { PublicKey, TransactionInstruction } from '@solana/web3.js'
import { getAssociatedTokenAddressSync } from '@solana/spl-token'
import { ORCA_WHIRLPOOL_PROGRAM_ID, TOKEN_2022_PROGRAM_ID, TOROSOL_MANAGER_FEE_ATA, TOROSOL_MINT, TOROSOL_STAKE_POOL } from './constants.js'
import type { DiscoveredProtocolState } from './discovery.js'
import type { PlannedCrankKind } from './planner.js'
import { compileMessageV1 } from './txv1.js'

// =============================================================================
// Rules of the server keeper, without any network access
// =============================================================================

/** Everything the server may do with a plan. What is not listed here is never sent. */
export const SERVER_KINDS: ReadonlySet<PlannedCrankKind> = new Set<PlannedCrankKind>([
  'crank_harvest_and_burn',
  'crank_lst_fee_lever',
  'wrap_crank_harvest_and_burn',
  'flush_wsol_protocol_fees',
  'crank_wrap_fee_levers',
  'crank_60_40',
  'rebalance_range',
  'recenter_to_floor',
  'crank_adaptive_fee',
  'flush_protocol_sink',
  'rebalance_inventory',
  'collect_graph_edge_fees',
  'crank_router_fee_lever',
  'flush_router_fee_vault_to_sink',
  'crank_protocol_fee_lever',
])

/** Cranks that set fees. They share one transaction on their own timer. */
export const LEVER_KINDS: ReadonlySet<PlannedCrankKind> = new Set<PlannedCrankKind>([
  'crank_lst_fee_lever',
  'crank_wrap_fee_levers',
  'crank_adaptive_fee',
  'crank_router_fee_lever',
  'crank_protocol_fee_lever',
])

const RANGE_KINDS = new Set(['recenter_to_floor', 'rebalance_range'])

export const LIMITS = {
  /** Below this balance the keeper only watches. */
  floorLamports: 20_000_000n,
  /** Fees and rent per UTC day. Epoch updates go through even when it is used up. */
  dailyLamports: 5_000_000n,
  /** Upper bound for an epoch update. */
  plainCostLamports: 100_000n,
  /** Upper bound for any other transaction. */
  anyCostLamports: 5_000_000n,
  /** Whatever is worth less than this waits until more has come together (ten base fees). */
  worthwhileLamports: 50_000n,
}

/**
 * Why a transaction that simulates fine is still not worth sending, or `null` to send it. The cost is the
 * network fee plus the rent of accounts it opens. Only epoch updates go without a value: holders cannot
 * unstake before them. Anything else without a known value waits.
 */
export function costVerdict(
  kind: string,
  costLamports: bigint,
  valueLamports: bigint,
  spentTodayLamports: bigint,
): string | null {
  if (costLamports > LIMITS.anyCostLamports) return `costs ${costLamports} lamports, more than the limit`
  if (kind === 'epoch_update') {
    return costLamports > LIMITS.plainCostLamports ? `costs ${costLamports} lamports, too much for an epoch update` : null
  }
  if (spentTodayLamports + costLamports > LIMITS.dailyLamports) return 'daily limit reached'
  const movesRange = RANGE_KINDS.has(kind)
  if (!movesRange && valueLamports < LIMITS.worthwhileLamports) return `only moves ${valueLamports} lamports so far`
  // A recentre moves a position, it does not earn its value: at most a twentieth may go into the move.
  const factor = movesRange ? 20n : 2n
  return valueLamports < costLamports * factor
    ? `costs ${costLamports} lamports for ${valueLamports} lamports of value`
    : null
}

// -----------------------------------------------------------------------------
// Tips: the keeper holds no tokens
// -----------------------------------------------------------------------------

/**
 * Accounts that may take a crank's tip instead of the keeper, best first. All belong to the coin or to the
 * protocol, so a tip stays with them and the keeper needs no token accounts (and pays no rent for them).
 */
export function tipCandidates(kind: PlannedCrankKind, mint: PublicKey, state: DiscoveredProtocolState): PublicKey[] {
  if (mint.equals(TOROSOL_MINT)) return [TOROSOL_MANAGER_FEE_ATA]
  const vault = state.wrapVaults.find((v) => v.wrappedMint.equals(mint))
  // Named as the caller's account, the fee vault makes the program waive the tip (disc 13 and 16).
  if (vault) return [vault.feeVault]
  const lst = state.launchedLsts.find((l) => l.mint.equals(mint))
  if (!lst) return []
  const ata = (owner: PublicKey) => getAssociatedTokenAddressSync(mint, owner, true, TOKEN_2022_PROGRAM_ID)
  const manager = state.stakePoolStates?.get(TOROSOL_STAKE_POOL.toBase58())?.manager
  return [
    // Disc 2 collects from the LST's own fee account, so that one cannot be the receiver there.
    ...(kind === 'crank_harvest_and_burn' ? [] : [ata(lst.address)]),
    ...(lst.creator.equals(PublicKey.default) ? [] : [ata(lst.creator)]),
    ...(manager ? [ata(manager)] : []),
  ]
}

export function replaceAccount(
  instructions: TransactionInstruction[],
  from: PublicKey,
  to: PublicKey,
): TransactionInstruction[] {
  return instructions.map(
    (ix) =>
      new TransactionInstruction({
        programId: ix.programId,
        data: ix.data,
        keys: ix.keys.map((k) => (k.pubkey.equals(from) ? { ...k, pubkey: to } : k)),
      }),
  )
}

// -----------------------------------------------------------------------------
// Batches
// -----------------------------------------------------------------------------

const MAX_BATCH_BYTES = 3_600
const MAX_BATCH_ACCOUNTS = 60
const DUMMY_BLOCKHASH = PublicKey.default.toBase58()

export function fitsOneTransaction(payer: PublicKey, instructions: TransactionInstruction[]): boolean {
  try {
    const message = compileMessageV1({
      feePayer: payer,
      recentBlockhash: DUMMY_BLOCKHASH,
      instructions,
      config: { computeUnitLimit: 1_400_000 },
    })
    return message.numAddresses <= MAX_BATCH_ACCOUNTS && message.messageBytes.length <= MAX_BATCH_BYTES
  } catch {
    return false
  }
}

/** Packs items into as few transactions as the size and account limits allow, in order. */
export function packBatches<T>(payer: PublicKey, items: T[], instructionsOf: (item: T) => TransactionInstruction[]): T[][] {
  const batches: T[][] = []
  for (const item of items) {
    const current = batches[batches.length - 1]
    if (current && fitsOneTransaction(payer, [...current, item].flatMap(instructionsOf))) current.push(item)
    else batches.push([item])
  }
  return batches
}

/** Index of the instruction a simulation stopped at. */
export function failedInstructionIndex(err: unknown): number | null {
  const detail = (err as { InstructionError?: [number, unknown] } | null)?.InstructionError
  return Array.isArray(detail) && typeof detail[0] === 'number' ? detail[0] : null
}

// -----------------------------------------------------------------------------
// Failures in plain words
// -----------------------------------------------------------------------------

/** `ToroError` of the live program: code 6000 plus the position in this list (order of `state.rs`). */
export const TORO_ERROR_NAMES: readonly string[] = [
  'InvalidBps', 'InvalidStakePoolProgram', 'MustPairWithToroSol', 'ZeroOutput', 'SlippageExceeded',
  'MathOverflow', 'Unauthorized', 'InvalidStakePool', 'InvalidWithdrawAuthority', 'InvalidMint',
  'InvalidTokenProgram', 'InvalidExtension', 'MissingSinkAccounts', 'ZeroAmount', 'InvalidPool',
  'InvalidPosition', 'CustodyViolation', 'CooldownActive', 'DriftBelowHysteresis', 'FeeLeverLocked',
  'InsufficientLiquidity', 'InitialWrapTooSmall', 'DuplicateAccount', 'TreasuryEmpty', 'AuctionPriceTooHigh',
  'InvalidFeeLeverMode', 'InvalidAggroPreset', 'InvalidSlotRefConfig', 'InvalidTokenAccount',
  'InvalidTransferFeeAuthority', 'NonMonotonicTimestamp', 'StakePoolGated', 'SpotTwapDeviationExceeded',
  'BelowMinHarvestThreshold', 'EpochAlreadyUpdated', 'InsufficientLaunchFee', 'InvalidAccountOwner',
]

/** Codes of the SPL stake pool program that a keeper can run into. */
const STAKE_POOL_ERROR_NAMES: Record<number, string> = {
  16: 'StakeListOutOfDate',
  17: 'StakeListAndPoolOutOfDate',
  18: 'UnknownValidatorStakeAccount',
  28: 'WithdrawalTooSmall',
  29: 'DepositTooSmall',
}

const ORCA_ERROR_NAMES: Record<number, string> = {
  6009: 'TickNotFound',
  6036: 'AmountOutBelowMinimum',
}

export function explainFailure(err: unknown, logs: string[], programId: PublicKey, stakePoolPrograms: PublicKey[]): string {
  for (const line of logs) {
    const hit = /^Program (\w+) failed: custom program error: 0x([0-9a-f]+)/.exec(line)
    if (!hit) continue
    const code = parseInt(hit[2]!, 16)
    const [who, names]: [string, Record<number, string | undefined>] =
      hit[1] === programId.toBase58()
        ? ['toro', { [code]: TORO_ERROR_NAMES[code - 6000] }]
        : hit[1] === ORCA_WHIRLPOOL_PROGRAM_ID.toBase58()
          ? ['orca', ORCA_ERROR_NAMES]
          : stakePoolPrograms.some((p) => p.toBase58() === hit[1])
            ? ['stake pool', STAKE_POOL_ERROR_NAMES]
            : [hit[1]!.slice(0, 6), {}]
    return `${who} ${code}${names[code] ? ` ${names[code]}` : ''}`
  }
  return typeof err === 'string' ? err : JSON.stringify(err)?.slice(0, 160) ?? 'unknown error'
}

// -----------------------------------------------------------------------------
// Waiting after a failure
// -----------------------------------------------------------------------------

const MINUTE = 60_000
const HOUR = 60 * MINUTE

/** Ten minutes after the first failure, twice as long after each further one, six hours at most. */
export class Backoff {
  private readonly entries = new Map<string, { until: number; failures: number }>()

  isWaiting(key: string, now: number): boolean {
    return (this.entries.get(key)?.until ?? 0) > now
  }

  failed(key: string, now: number): number {
    const failures = (this.entries.get(key)?.failures ?? 0) + 1
    const wait = Math.min(6 * HOUR, 10 * MINUTE * 2 ** Math.min(8, failures - 1))
    this.entries.set(key, { until: now + wait, failures })
    return wait
  }

  /** Nothing is wrong, it is just not worth it yet. */
  postpone(key: string, until: number): void {
    this.entries.set(key, { until, failures: this.entries.get(key)?.failures ?? 0 })
  }

  clear(key: string): void {
    this.entries.delete(key)
  }
}

// -----------------------------------------------------------------------------
// Record: what the status command shows and what has to survive a restart
// -----------------------------------------------------------------------------

export interface CrankRecord {
  at: number
  target: string
  signature: string
  costLamports: number
  count: number
}

export interface PoolRecord {
  name: string
  pool: string
  epoch: number
  /** When this keeper last updated the pool; empty when somebody else did. */
  at?: number
  signature?: string
}

export interface KeeperRecord {
  version: 1
  keeper: string
  state: string
  updatedAt: number
  epoch: number
  balanceLamports: number
  floorLamports: number
  day: string
  daySpentLamports: number
  dayTransactions: number
  totalSpentLamports: number
  totalTransactions: number
  pools: PoolRecord[]
  lastByKind: Record<string, CrankRecord>
  /** Last run per timer or target, in ms. */
  timers: Record<string, number>
  errors: Array<{ at: number; kind: string; target: string; text: string }>
  /** Work that is there but not worth a transaction yet, or not possible right now. */
  waiting: Array<{ kind: string; target: string; text: string }>
  rpc: Array<{ node: string; state: string; ok: number; failed: number; lastFault: string | null }>
  coverage: Record<string, number>
}

export function emptyRecord(keeper: string): KeeperRecord {
  return {
    version: 1,
    keeper,
    state: 'starting',
    updatedAt: 0,
    epoch: 0,
    balanceLamports: 0,
    floorLamports: Number(LIMITS.floorLamports),
    day: '',
    daySpentLamports: 0,
    dayTransactions: 0,
    totalSpentLamports: 0,
    totalTransactions: 0,
    pools: [],
    lastByKind: {},
    timers: {},
    errors: [],
    waiting: [],
    rpc: [],
    coverage: {},
  }
}

export function rollDay(record: KeeperRecord, now: number): void {
  const day = new Date(now).toISOString().slice(0, 10)
  if (record.day === day) return
  record.day = day
  record.daySpentLamports = 0
  record.dayTransactions = 0
}

export function noteCrank(
  record: KeeperRecord,
  crank: { kind: string; target: string; signature: string; costLamports: bigint },
  now: number,
): void {
  rollDay(record, now)
  const cost = Number(crank.costLamports)
  record.daySpentLamports += cost
  record.dayTransactions += 1
  record.totalSpentLamports += cost
  record.totalTransactions += 1
  record.lastByKind[crank.kind] = {
    at: now,
    target: crank.target,
    signature: crank.signature,
    costLamports: cost,
    count: (record.lastByKind[crank.kind]?.count ?? 0) + 1,
  }
}

/** Node answers end up in the journal and in terminals, so control characters have to go. */
export function plainText(text: string): string {
  return text.replace(/[\u0000-\u001f\u007f-\u009f]+/g, ' ')
}

export function noteError(record: KeeperRecord, error: { kind: string; target: string; text: string }, now: number): void {
  record.errors.push({ at: now, ...error, text: plainText(error.text) })
  record.errors = record.errors.filter((e) => now - e.at < HOUR).slice(-50)
}

const sol = (lamports: number) => (lamports / 1e9).toFixed(6)
const ago = (at: number, now: number): string => {
  const minutes = Math.max(0, Math.round((now - at) / MINUTE))
  if (minutes < 90) return `${minutes} min ago`
  const hours = Math.round(minutes / 60)
  return hours < 48 ? `${hours} h ago` : `${Math.round(hours / 24)} d ago`
}

/** The answer of `toro-keeper-status`. */
export function formatStatus(record: KeeperRecord, now: number): string {
  const errors = record.errors.filter((e) => now - e.at < HOUR)
  const stale = now - record.updatedAt > 10 * MINUTE
  const c = record.coverage
  const lines = [
    `keeper   ${record.keeper}`,
    `state    ${stale ? `NO SIGN OF LIFE, last seen ${ago(record.updatedAt, now)} (${record.state})` : record.state}`,
    `balance  ${sol(record.balanceLamports)} SOL (works above ${sol(record.floorLamports)})`,
    `today    ${record.dayTransactions} transactions, ${sol(record.daySpentLamports)} SOL; in all ${record.totalTransactions}, ${sol(record.totalSpentLamports)} SOL`,
    `covers   ${c.launchedLsts ?? 0} launched LSTs, ${c.wrappedCoins ?? 0} wrapped coins, ${c.pairs ?? 0} pairs, ${c.navWrapCoins ?? 0} of the second wrap program, ${c.closedProgramPools ?? 0} pools of closed programs`,
    `epoch    ${record.epoch}${c.torosolWithheldAtoms ? `; ${c.torosolWithheldAtoms} toroSOL atoms of fees wait for the operator's burn` : ''}`,
    ...record.pools.map(
      (p) =>
        `  pool   ${p.name.padEnd(14)} updated in epoch ${p.epoch}${p.epoch < record.epoch ? '  <- DUE' : ''}${p.at ? `, by this keeper ${ago(p.at, now)}` : ''}`,
    ),
    'last crank per kind',
    ...(Object.keys(record.lastByKind).length === 0
      ? ['  none yet']
      : Object.entries(record.lastByKind)
          .sort((a, b) => b[1].at - a[1].at)
          .map(
            ([kind, c]) =>
              `  ${kind.padEnd(32)} ${ago(c.at, now).padEnd(12)} x${c.count}  ${c.target}  ${c.signature.slice(0, 16)}`,
          )),
    `waiting: ${record.waiting.length}`,
    ...record.waiting.slice(0, 20).map((w) => `  ${w.kind.padEnd(32)} ${w.target.padEnd(10)} ${w.text}`),
    `errors in the last hour: ${errors.length}`,
    ...errors.slice(-8).map((e) => `  ${ago(e.at, now)}  ${e.kind} ${e.target}: ${e.text}`),
    'rpc',
    ...record.rpc.map((r) => `  ${r.node.padEnd(34)} ${r.state.padEnd(8)} ok ${r.ok}, failed ${r.failed}${r.lastFault ? ` (last: ${r.lastFault})` : ''}`),
  ]
  return lines.join('\n')
}
