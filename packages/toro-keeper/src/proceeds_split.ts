import fs from 'fs'
import path from 'path'
import {
  ComputeBudgetProgram,
  Connection,
  Keypair,
  LAMPORTS_PER_SOL,
  PublicKey,
  SystemProgram,
  TransactionMessage,
  VersionedTransaction,
} from '@solana/web3.js'
import { DEFAULT_SOL_USD } from './constants.js'
import type { PlannedCrankAction } from './planner.js'

export const PROCEEDS_SPLIT_LEDGER_VERSION = '1.0.0'
export const DEFAULT_PROCEEDS_SPLIT_BPS = 100
export const MAX_PROCEEDS_SPLIT_BPS = 5_000
export const DEFAULT_PROCEEDS_SPLIT_MIN_USD = 1.1
export const MIN_PROCEEDS_SPLIT_USD = 1.0
export const MAX_PROCEEDS_SPLIT_USD = 10_000
export const PROCEEDS_SPLIT_MIN_LAMPORTS_FLOOR = 12_000_000n // 0.012 SOL anti-dust floor
export const PROCEEDS_SPLIT_MIN_LAMPORTS_CEIL = 25_000_000n // 0.025 SOL cap for ~$1.10 batching
export const PROCEEDS_SPLIT_TX_FEE_BUFFER_LAMPORTS = 50_000n
export const PROCEEDS_SPLIT_FLUSH_CU_LIMIT = 15_000
export const PROCEEDS_SPLIT_DEFAULT_PRIO_MICROLAMPORTS = 4_000

const MAX_SEEN_SIGNATURES = 500
const MAX_RECENT_ENTRIES = 50

/**
 * Primary harvest / fee-realizing crank kinds that directly extract fresh protocol/LP/T22/router fees.
 * Secondary re-routing cranks (`handle_graph`, `rebalance_inventory`, `flush_protocol_sink`) and pure
 * maintenance cranks accrue ONLY on positive realized keeper bounty (`expectedBountyLamports`) so
 * harvested fees are never double-taxed and principal LP is never taxed.
 */
const PRIMARY_FEE_REALIZING_KINDS = new Set<PlannedCrankAction['kind']>([
  'crank_harvest_and_burn',
  'wrap_crank_harvest_and_burn',
  'crank_60_40',
  'collect_graph_edge_fees',
  'flush_wsol_protocol_fees',
  'flush_router_fee_vault_to_sink',
])

export interface ProceedsSplitConfig {
  recipient: PublicKey
  bps?: number
  minUsd?: number
  statePath?: string
  priorityMicroLamports?: number
}

export interface ProceedsSplitLedgerEntry {
  ts: string
  kind: string
  targetAccount: string
  signature: string
  grossLamports: string
  splitDueLamports: string
  sentLamports: string
}

export interface PendingProceedsSplitFlushTx {
  signature: string
  sendLamports: string
  lastValidBlockHeight: number
  submittedAt: string
}

export interface ProceedsSplitLedgerState {
  version: string
  source: string
  recipient: string
  bps: number
  updatedAt: string
  totalGrossLamports: string
  totalSplitDueLamports: string
  totalSentLamports: string
  totalSentSol: number
  pendingLamports: string
  pendingSol: number
  txCount: number
  seenSignatures: string[]
  recentEntries: ProceedsSplitLedgerEntry[]
  pendingFlushTx?: PendingProceedsSplitFlushTx
}

export interface AccrueCrankSplitResult {
  accrued: boolean
  duplicate: boolean
  grossLamports: bigint
  splitLamports: bigint
  pendingLamports: bigint
}

export type ProceedsSplitFlushAction =
  | 'nothing_pending'
  | 'below_min_threshold'
  | 'insufficient_headroom'
  | 'simulated_dry_run'
  | 'sim_failed'
  | 'flushed_live'
  | 'send_failed'

export interface ProceedsSplitFlushResult {
  action: ProceedsSplitFlushAction
  execute: boolean
  recipient: string
  solUsd: number
  minUsd: number
  minSendLamports: bigint
  pendingBeforeLamports: bigint
  sendLamports: bigint
  pendingAfterLamports: bigint
  simOk: boolean
  broadcast: boolean
  signature?: string
  unitsConsumed: number
  wireBytes: number
  payerBeforeLamports: bigint
  payerAfterLamports: bigint
  recipientDeltaLamports: bigint
  error?: string
}

function toBigIntSafe(raw: string | bigint | number | undefined): bigint {
  if (typeof raw === 'bigint') return raw >= 0n ? raw : 0n
  if (typeof raw === 'number') return Number.isFinite(raw) && raw > 0 ? BigInt(Math.floor(raw)) : 0n
  if (typeof raw === 'string' && /^\d+$/.test(raw.trim())) return BigInt(raw.trim())
  return 0n
}

function roundSol(lamports: bigint): number {
  return Number((Number(lamports) / LAMPORTS_PER_SOL).toFixed(9))
}

/**
 * Exact floor division: `floor(grossLamports * bps / 10_000)`.
 */
export function computeProceedsSplitLamports(
  grossLamports: bigint,
  bps = DEFAULT_PROCEEDS_SPLIT_BPS,
): bigint {
  if (grossLamports <= 0n || !Number.isInteger(bps) || bps <= 0) return 0n
  const clampedBps = Math.min(bps, MAX_PROCEEDS_SPLIT_BPS)
  return (grossLamports * BigInt(clampedBps)) / 10_000n
}

/**
 * Computes minimum native SOL transfer threshold in lamports for `minUsd` at live `solUsd`.
 * Enforces an anti-dust floor (`>= 0.012 SOL`); for default ~$1.10 batching (`<= $1.25`),
 * clamps to `[0.012, 0.025]` SOL to guarantee zero-dust Swig deposits across SOL volatility.
 */
export function computeProceedsSplitMinSendLamports(
  solUsd?: number,
  minUsd = DEFAULT_PROCEEDS_SPLIT_MIN_USD,
): bigint {
  const effectiveSolUsd =
    typeof solUsd === 'number' && Number.isFinite(solUsd) && solUsd > 1 ? solUsd : DEFAULT_SOL_USD
  const effectiveMinUsd =
    typeof minUsd === 'number' && Number.isFinite(minUsd) && minUsd >= MIN_PROCEEDS_SPLIT_USD
      ? minUsd
      : DEFAULT_PROCEEDS_SPLIT_MIN_USD
  const raw = BigInt(Math.ceil((effectiveMinUsd / effectiveSolUsd) * LAMPORTS_PER_SOL))
  if (raw < PROCEEDS_SPLIT_MIN_LAMPORTS_FLOOR) return PROCEEDS_SPLIT_MIN_LAMPORTS_FLOOR
  if (effectiveMinUsd <= 1.25 && raw > PROCEEDS_SPLIT_MIN_LAMPORTS_CEIL) {
    return PROCEEDS_SPLIT_MIN_LAMPORTS_CEIL
  }
  return raw
}

/**
 * Computes realized SOL-equivalent gross proceeds lamports for a confirmed crank:
 * - Primary fee-realizing cranks (`crank_harvest_and_burn`, `wrap_crank_harvest_and_burn`, `crank_60_40`,
 *   `collect_graph_edge_fees`, `flush_wsol_protocol_fees`, `flush_router_fee_vault_to_sink`):
 *   uses `max(harvestableValueLamports, expectedBountyLamports)` (captures 100% of freshly harvested fee value once).
 * - Secondary / bounty-bearing cranks (`handle_graph`, `rebalance_inventory`, `flush_protocol_sink`,
 *   `buy_protocol_fees_with_torosol`, `crank_epoch_stake_pool`, `recenter_to_floor`, `rebalance_range`, fee levers):
 *   uses `expectedBountyLamports` only (realized keeper bounty / auction surplus, never double-taxing harvested fees
 *   and never taxing principal LP).
 */
export function computeCrankGrossSolLamports(
  action: Pick<PlannedCrankAction, 'kind' | 'harvestableValueLamports' | 'profitability'>,
): bigint {
  const bounty = action.profitability.expectedBountyLamports > 0n ? action.profitability.expectedBountyLamports : 0n
  if (PRIMARY_FEE_REALIZING_KINDS.has(action.kind)) {
    const harvested =
      action.harvestableValueLamports !== undefined && action.harvestableValueLamports > 0n
        ? action.harvestableValueLamports
        : 0n
    return harvested > bounty ? harvested : bounty
  }
  return bounty
}

function emptyLedgerState(recipient: PublicKey, bps: number): ProceedsSplitLedgerState {
  return {
    version: PROCEEDS_SPLIT_LEDGER_VERSION,
    source: 'program-keeper',
    recipient: recipient.toBase58(),
    bps,
    updatedAt: new Date().toISOString(),
    totalGrossLamports: '0',
    totalSplitDueLamports: '0',
    totalSentLamports: '0',
    totalSentSol: 0,
    pendingLamports: '0',
    pendingSol: 0,
    txCount: 0,
    seenSignatures: [],
    recentEntries: [],
  }
}

function writeLedgerAtomic(statePath: string, state: ProceedsSplitLedgerState): void {
  const dir = path.dirname(statePath)
  fs.mkdirSync(dir, { recursive: true })
  const tmpPath = `${statePath}.tmp.${process.pid}.${Date.now()}`
  fs.writeFileSync(tmpPath, `${JSON.stringify(state, null, 2)}\n`, { mode: 0o600 })
  fs.renameSync(tmpPath, statePath)
}

const LOCK_STALE_MS = 30_000

function acquireLedgerLock(statePath: string): (() => void) | null {
  const dir = path.dirname(statePath)
  fs.mkdirSync(dir, { recursive: true })
  const lockPath = `${statePath}.lock`
  for (let attempt = 0; attempt < 2; attempt += 1) {
    try {
      const fd = fs.openSync(lockPath, 'wx', 0o600)
      fs.writeFileSync(fd, `${process.pid}:${Date.now()}\n`)
      fs.closeSync(fd)
      return () => {
        try {
          fs.unlinkSync(lockPath)
        } catch {
          // Lock already removed
        }
      }
    } catch (err) {
      const code = (err as NodeJS.ErrnoException)?.code
      if (code !== 'EEXIST') return null
      try {
        const stat = fs.statSync(lockPath)
        if (Date.now() - stat.mtimeMs > LOCK_STALE_MS) {
          fs.unlinkSync(lockPath)
          continue
        }
      } catch {
        continue
      }
      return null
    }
  }
  return null
}

function loadLedgerFromDisk(statePath: string, recipient: PublicKey, bps: number): ProceedsSplitLedgerState {
  try {
    if (!fs.existsSync(statePath)) return emptyLedgerState(recipient, bps)
    const parsed = JSON.parse(fs.readFileSync(statePath, 'utf8')) as Partial<ProceedsSplitLedgerState>
    const totalGross = toBigIntSafe(parsed.totalGrossLamports)
    const totalSplitDue = toBigIntSafe(parsed.totalSplitDueLamports)
    const totalSent = toBigIntSafe(parsed.totalSentLamports)
    const pending = toBigIntSafe(parsed.pendingLamports)
    const seen = Array.isArray(parsed.seenSignatures)
      ? parsed.seenSignatures.filter((s): s is string => typeof s === 'string' && s.length > 0).slice(-MAX_SEEN_SIGNATURES)
      : []
    const recent = Array.isArray(parsed.recentEntries) ? parsed.recentEntries.slice(-MAX_RECENT_ENTRIES) : []
    const rawPendingTx = parsed.pendingFlushTx
    const pendingFlushTx: PendingProceedsSplitFlushTx | undefined =
      rawPendingTx &&
      typeof rawPendingTx.signature === 'string' &&
      rawPendingTx.signature.length > 0 &&
      typeof rawPendingTx.lastValidBlockHeight === 'number' &&
      Number.isFinite(rawPendingTx.lastValidBlockHeight)
        ? {
            signature: rawPendingTx.signature,
            sendLamports: toBigIntSafe(rawPendingTx.sendLamports).toString(),
            lastValidBlockHeight: rawPendingTx.lastValidBlockHeight,
            submittedAt:
              typeof rawPendingTx.submittedAt === 'string' ? rawPendingTx.submittedAt : new Date().toISOString(),
          }
        : undefined
    return {
      version: PROCEEDS_SPLIT_LEDGER_VERSION,
      source: 'program-keeper',
      recipient: recipient.toBase58(),
      bps,
      updatedAt: typeof parsed.updatedAt === 'string' ? parsed.updatedAt : new Date().toISOString(),
      totalGrossLamports: totalGross.toString(),
      totalSplitDueLamports: totalSplitDue.toString(),
      totalSentLamports: totalSent.toString(),
      totalSentSol: roundSol(totalSent),
      pendingLamports: pending.toString(),
      pendingSol: roundSol(pending),
      txCount: typeof parsed.txCount === 'number' && Number.isFinite(parsed.txCount) ? parsed.txCount : 0,
      seenSignatures: seen,
      recentEntries: recent,
      ...(pendingFlushTx ? { pendingFlushTx } : {}),
    }
  } catch {
    return emptyLedgerState(recipient, bps)
  }
}

export class ProceedsSplitTracker {
  public readonly recipient: PublicKey
  public readonly bps: number
  public readonly minUsd: number
  public readonly statePath?: string
  public readonly priorityMicroLamports: number
  private state: ProceedsSplitLedgerState

  constructor(config: ProceedsSplitConfig) {
    if (config.recipient.equals(PublicKey.default)) {
      throw new Error('Proceeds split recipient cannot be the default/zero PublicKey')
    }
    const bps = config.bps ?? DEFAULT_PROCEEDS_SPLIT_BPS
    if (!Number.isInteger(bps) || bps < 0 || bps > MAX_PROCEEDS_SPLIT_BPS) {
      throw new Error(`Invalid proceeds split bps (expected integer 0..${MAX_PROCEEDS_SPLIT_BPS}): ${bps}`)
    }
    const minUsd = config.minUsd ?? DEFAULT_PROCEEDS_SPLIT_MIN_USD
    if (!Number.isFinite(minUsd) || minUsd < MIN_PROCEEDS_SPLIT_USD || minUsd > MAX_PROCEEDS_SPLIT_USD) {
      throw new Error(
        `Invalid proceeds split minUsd (expected ${MIN_PROCEEDS_SPLIT_USD}..${MAX_PROCEEDS_SPLIT_USD}): ${minUsd}`,
      )
    }
    this.recipient = config.recipient
    this.bps = bps
    this.minUsd = minUsd
    this.statePath = config.statePath?.trim() || undefined
    this.priorityMicroLamports = config.priorityMicroLamports ?? PROCEEDS_SPLIT_DEFAULT_PRIO_MICROLAMPORTS
    this.state = this.statePath
      ? loadLedgerFromDisk(this.statePath, this.recipient, this.bps)
      : emptyLedgerState(this.recipient, this.bps)
  }

  public getState(): ProceedsSplitLedgerState {
    return {
      ...this.state,
      seenSignatures: [...this.state.seenSignatures],
      recentEntries: [...this.state.recentEntries],
    }
  }

  public getPendingLamports(): bigint {
    return toBigIntSafe(this.state.pendingLamports)
  }

  /**
   * Idempotently accrues `floor(grossLamports * bps / 10_000)` for a confirmed crank tx signature.
   * Never mutates disk when `dryRun === true`.
   */
  public accrueCrankSplit(params: {
    signature: string
    kind: string
    targetAccount: string
    grossLamports: bigint
    dryRun?: boolean
  }): AccrueCrankSplitResult {
    const sig = params.signature.trim()
    if (!sig) {
      return {
        accrued: false,
        duplicate: false,
        grossLamports: 0n,
        splitLamports: 0n,
        pendingLamports: this.getPendingLamports(),
      }
    }
    const needLock = !params.dryRun && Boolean(this.statePath)
    const releaseLock = needLock && this.statePath ? acquireLedgerLock(this.statePath) : null
    if (needLock && !releaseLock) {
      return {
        accrued: false,
        duplicate: false,
        grossLamports: 0n,
        splitLamports: 0n,
        pendingLamports: this.getPendingLamports(),
      }
    }
    try {
      if (this.statePath) {
        this.state = loadLedgerFromDisk(this.statePath, this.recipient, this.bps)
      }
      if (this.state.seenSignatures.includes(sig)) {
        return {
          accrued: false,
          duplicate: true,
          grossLamports: 0n,
          splitLamports: 0n,
          pendingLamports: this.getPendingLamports(),
        }
      }
      const splitLamports = computeProceedsSplitLamports(params.grossLamports, this.bps)
      if (params.grossLamports <= 0n || splitLamports <= 0n) {
        return {
          accrued: false,
          duplicate: false,
          grossLamports: params.grossLamports > 0n ? params.grossLamports : 0n,
          splitLamports: 0n,
          pendingLamports: this.getPendingLamports(),
        }
      }

      const nextGross = toBigIntSafe(this.state.totalGrossLamports) + params.grossLamports
      const nextSplitDue = toBigIntSafe(this.state.totalSplitDueLamports) + splitLamports
      const nextPending = toBigIntSafe(this.state.pendingLamports) + splitLamports
      const nowIso = new Date().toISOString()

      const nextState: ProceedsSplitLedgerState = {
        ...this.state,
        recipient: this.recipient.toBase58(),
        bps: this.bps,
        updatedAt: nowIso,
        totalGrossLamports: nextGross.toString(),
        totalSplitDueLamports: nextSplitDue.toString(),
        pendingLamports: nextPending.toString(),
        pendingSol: roundSol(nextPending),
        txCount: this.state.txCount + 1,
        seenSignatures: [...this.state.seenSignatures, sig].slice(-MAX_SEEN_SIGNATURES),
        recentEntries: [
          ...this.state.recentEntries,
          {
            ts: nowIso,
            kind: params.kind,
            targetAccount: params.targetAccount,
            signature: sig,
            grossLamports: params.grossLamports.toString(),
            splitDueLamports: splitLamports.toString(),
            sentLamports: '0',
          },
        ].slice(-MAX_RECENT_ENTRIES),
      }

      if (!params.dryRun) {
        this.state = nextState
        if (this.statePath) {
          writeLedgerAtomic(this.statePath, this.state)
        }
      }

      return {
        accrued: true,
        duplicate: false,
        grossLamports: params.grossLamports,
        splitLamports,
        pendingLamports: nextPending,
      }
    } finally {
      releaseLock?.()
    }
  }

  /**
   * Flushes accrued pending split as native SOL once `pendingLamports >= minSendLamports` (`>= minUsd`).
   * Strictly enforces:
   * - Zero RPC traffic when pending < minSendLamports.
   * - `signer` post-tx native SOL >= `floorSol`.
   * - Pre-broadcast simulation with `sigVerify: true, replaceRecentBlockhash: false` + exact post-tx recipient delta check.
   * - Zero state mutations when `execute === false`.
   */
  public async maybeFlush(params: {
    connection: Connection
    signer: Keypair
    floorSol: number
    solUsd: number
    execute: boolean
  }): Promise<ProceedsSplitFlushResult> {
    // Dry-run MUST never create or unlink lockfiles on disk (zero filesystem mutation / zero race with live daemon).
    const needLock = params.execute && Boolean(this.statePath)
    const releaseLock = needLock && this.statePath ? acquireLedgerLock(this.statePath) : null
    if (needLock && !releaseLock) {
      const pendingCur = this.getPendingLamports()
      return {
        action: 'send_failed',
        execute: params.execute,
        recipient: this.recipient.toBase58(),
        solUsd: params.solUsd,
        minUsd: this.minUsd,
        minSendLamports: computeProceedsSplitMinSendLamports(params.solUsd, this.minUsd),
        pendingBeforeLamports: pendingCur,
        sendLamports: 0n,
        pendingAfterLamports: pendingCur,
        simOk: false,
        broadcast: false,
        unitsConsumed: 0,
        wireBytes: 0,
        payerBeforeLamports: 0n,
        payerAfterLamports: 0n,
        recipientDeltaLamports: 0n,
        error: 'Proceeds split ledger locked by another active flush',
      }
    }
    try {
      if (this.statePath) {
        this.state = loadLedgerFromDisk(this.statePath, this.recipient, this.bps)
      }
      return await this.maybeFlushUnlocked(params)
    } finally {
      releaseLock?.()
    }
  }

  private async maybeFlushUnlocked(params: {
    connection: Connection
    signer: Keypair
    floorSol: number
    solUsd: number
    execute: boolean
  }): Promise<ProceedsSplitFlushResult> {
    const pendingBefore = this.getPendingLamports()
    const minSendLamports = computeProceedsSplitMinSendLamports(params.solUsd, this.minUsd)
    const recipientStr = this.recipient.toBase58()

    const base = (
      action: ProceedsSplitFlushAction,
      overrides: Partial<ProceedsSplitFlushResult> = {},
    ): ProceedsSplitFlushResult => ({
      action,
      execute: params.execute,
      recipient: recipientStr,
      solUsd: params.solUsd,
      minUsd: this.minUsd,
      minSendLamports,
      pendingBeforeLamports: pendingBefore,
      sendLamports: 0n,
      pendingAfterLamports: pendingBefore,
      simOk: false,
      broadcast: false,
      unitsConsumed: 0,
      wireBytes: 0,
      payerBeforeLamports: 0n,
      payerAfterLamports: 0n,
      recipientDeltaLamports: 0n,
      ...overrides,
    })

    const commitFlushedAmount = (
      signature: string,
      flushedLamports: bigint,
      meta: {
        unitsConsumed: number
        wireBytes: number
        payerBeforeLamports: bigint
        payerAfterLamports: bigint
        recipientDeltaLamports: bigint
      },
    ): ProceedsSplitFlushResult => {
      const curPending = this.getPendingLamports()
      const nextPending = curPending > flushedLamports ? curPending - flushedLamports : 0n
      const nextSent = toBigIntSafe(this.state.totalSentLamports) + flushedLamports
      const nowIso = new Date().toISOString()

      const { pendingFlushTx: _cleared, ...restState } = this.state
      this.state = {
        ...restState,
        updatedAt: nowIso,
        totalSentLamports: nextSent.toString(),
        totalSentSol: roundSol(nextSent),
        pendingLamports: nextPending.toString(),
        pendingSol: roundSol(nextPending),
        recentEntries: [
          ...this.state.recentEntries,
          {
            ts: nowIso,
            kind: 'proceeds_split_flush',
            targetAccount: recipientStr,
            signature,
            grossLamports: '0',
            splitDueLamports: '0',
            sentLamports: flushedLamports.toString(),
          },
        ].slice(-MAX_RECENT_ENTRIES),
      }
      if (this.statePath) {
        writeLedgerAtomic(this.statePath, this.state)
      }

      return base('flushed_live', {
        sendLamports: flushedLamports,
        pendingAfterLamports: nextPending,
        simOk: true,
        broadcast: true,
        signature,
        ...meta,
      })
    }

    // Reconcile any previously submitted in-flight flush tx BEFORE sending another transfer!
    if (params.execute && this.state.pendingFlushTx) {
      const inflight = this.state.pendingFlushTx
      const inflightLamports = toBigIntSafe(inflight.sendLamports)
      if (typeof params.connection.getSignatureStatuses === 'function') {
        try {
          const statuses = await params.connection.getSignatureStatuses([inflight.signature], {
            searchTransactionHistory: true,
          })
          const st = statuses?.value?.[0]
          if (
            st &&
            st.err === null &&
            (st.confirmationStatus === 'confirmed' || st.confirmationStatus === 'finalized')
          ) {
            return commitFlushedAmount(inflight.signature, inflightLamports, {
              unitsConsumed: 0,
              wireBytes: 0,
              payerBeforeLamports: 0n,
              payerAfterLamports: 0n,
              recipientDeltaLamports: inflightLamports,
            })
          }
          if (st && st.err !== null) {
            const { pendingFlushTx: _dropped, ...rest } = this.state
            this.state = rest
            if (this.statePath) writeLedgerAtomic(this.statePath, this.state)
          } else {
            const curBh =
              typeof params.connection.getBlockHeight === 'function'
                ? await params.connection.getBlockHeight('confirmed').catch(() => 0)
                : 0
            if (curBh > inflight.lastValidBlockHeight && inflight.lastValidBlockHeight > 0) {
              const { pendingFlushTx: _expired, ...rest } = this.state
              this.state = rest
              if (this.statePath) writeLedgerAtomic(this.statePath, this.state)
            } else {
              return base('send_failed', {
                sendLamports: inflightLamports,
                signature: inflight.signature,
                error: `Previous proceeds split flush ${inflight.signature} still in flight (valid <= ${inflight.lastValidBlockHeight})`,
              })
            }
          }
        } catch (err) {
          return base('send_failed', {
            sendLamports: inflightLamports,
            signature: inflight.signature,
            error: `Failed to verify pending flush ${inflight.signature}: ${err instanceof Error ? err.message : String(err)}`,
          })
        }
      } else {
        return base('send_failed', {
          sendLamports: inflightLamports,
          signature: inflight.signature,
          error: `Pending flush ${inflight.signature} cannot be verified without getSignatureStatuses`,
        })
      }
    }

    if (this.bps <= 0 || pendingBefore <= 0n) {
      return base('nothing_pending')
    }
    if (pendingBefore < minSendLamports) {
      return base('below_min_threshold')
    }
    if (this.recipient.equals(params.signer.publicKey)) {
      return base('sim_failed', { error: 'Proceeds split recipient matches keeper signer pubkey' })
    }

    const [payerBeforeNum, recipientBeforeNum, bh] = await Promise.all([
      params.connection.getBalance(params.signer.publicKey, 'confirmed'),
      params.connection.getBalance(this.recipient, 'confirmed'),
      params.connection.getLatestBlockhash('confirmed'),
    ])
    const payerBeforeLam = BigInt(payerBeforeNum)
    const recipientBeforeLam = BigInt(recipientBeforeNum)
    const floorLam = BigInt(Math.ceil(Math.max(0, params.floorSol) * LAMPORTS_PER_SOL))
    const headroom =
      payerBeforeLam > floorLam + PROCEEDS_SPLIT_TX_FEE_BUFFER_LAMPORTS
        ? payerBeforeLam - floorLam - PROCEEDS_SPLIT_TX_FEE_BUFFER_LAMPORTS
        : 0n

    if (headroom < minSendLamports) {
      return base('insufficient_headroom', {
        payerBeforeLamports: payerBeforeLam,
        error: `Insufficient SOL headroom above floor (${params.floorSol} SOL): headroom=${headroom} < minSend=${minSendLamports}`,
      })
    }

    const sendLamports = pendingBefore <= headroom ? pendingBefore : headroom

    const ixs = [
      ComputeBudgetProgram.setComputeUnitLimit({ units: PROCEEDS_SPLIT_FLUSH_CU_LIMIT }),
      ...(this.priorityMicroLamports > 0
        ? [ComputeBudgetProgram.setComputeUnitPrice({ microLamports: this.priorityMicroLamports })]
        : []),
      SystemProgram.transfer({
        fromPubkey: params.signer.publicKey,
        toPubkey: this.recipient,
        lamports: sendLamports,
      }),
    ]
    const msg = new TransactionMessage({
      payerKey: params.signer.publicKey,
      recentBlockhash: bh.blockhash,
      instructions: ixs,
    }).compileToV0Message()
    const vtx = new VersionedTransaction(msg)
    vtx.sign([params.signer])
    const wireBytes = vtx.serialize()

    const sim = await params.connection.simulateTransaction(vtx, {
      sigVerify: true,
      replaceRecentBlockhash: false,
      commitment: 'confirmed',
      accounts: {
        encoding: 'base64',
        addresses: [params.signer.publicKey.toBase58(), recipientStr],
      },
    })

    const cu = sim.value.unitsConsumed ?? 0
    if (sim.value.err) {
      return base('sim_failed', {
        sendLamports,
        unitsConsumed: cu,
        wireBytes: wireBytes.length,
        payerBeforeLamports: payerBeforeLam,
        error: `Simulation failed: ${JSON.stringify(sim.value.err)}`,
      })
    }

    const accs = sim.value.accounts ?? []
    if (accs.length < 2 || !accs[0] || !accs[1]) {
      return base('sim_failed', {
        sendLamports,
        unitsConsumed: cu,
        wireBytes: wireBytes.length,
        payerBeforeLamports: payerBeforeLam,
        error: 'Simulation returned incomplete post-tx account states',
      })
    }

    const payerAfterLam = BigInt(accs[0].lamports)
    const recipientAfterLam = BigInt(accs[1].lamports)
    const recipientDeltaLam = recipientAfterLam - recipientBeforeLam

    if (recipientDeltaLam !== sendLamports) {
      return base('sim_failed', {
        sendLamports,
        unitsConsumed: cu,
        wireBytes: wireBytes.length,
        payerBeforeLamports: payerBeforeLam,
        payerAfterLamports: payerAfterLam,
        recipientDeltaLamports: recipientDeltaLam,
        error: `Recipient delta mismatch: got ${recipientDeltaLam}, expected ${sendLamports}`,
      })
    }

    if (payerAfterLam < floorLam) {
      return base('insufficient_headroom', {
        sendLamports,
        unitsConsumed: cu,
        wireBytes: wireBytes.length,
        payerBeforeLamports: payerBeforeLam,
        payerAfterLamports: payerAfterLam,
        recipientDeltaLamports: recipientDeltaLam,
        error: `Post-tx SOL balance ${payerAfterLam} below floor ${floorLam}`,
      })
    }

    if (!params.execute) {
      return base('simulated_dry_run', {
        sendLamports,
        simOk: true,
        unitsConsumed: cu,
        wireBytes: wireBytes.length,
        payerBeforeLamports: payerBeforeLam,
        payerAfterLamports: payerAfterLam,
        recipientDeltaLamports: recipientDeltaLam,
      })
    }

    const commitFlushedLedger = (signature: string): ProceedsSplitFlushResult =>
      commitFlushedAmount(signature, sendLamports, {
        unitsConsumed: cu,
        wireBytes: wireBytes.length,
        payerBeforeLamports: payerBeforeLam,
        payerAfterLamports: payerAfterLam,
        recipientDeltaLamports: recipientDeltaLam,
      })

    let submittedSig: string | undefined
    try {
      const signature = await params.connection.sendRawTransaction(wireBytes, {
        skipPreflight: false,
        preflightCommitment: 'confirmed',
      })
      submittedSig = signature
      // Persist in-flight flush signature BEFORE waiting on confirmTransaction so a crash or
      // confirm timeout can NEVER double-send the same split transfer on retry!
      this.state = {
        ...this.state,
        pendingFlushTx: {
          signature,
          sendLamports: sendLamports.toString(),
          lastValidBlockHeight: bh.lastValidBlockHeight,
          submittedAt: new Date().toISOString(),
        },
      }
      if (this.statePath) {
        writeLedgerAtomic(this.statePath, this.state)
      }
      const conf = await params.connection.confirmTransaction(
        { signature, blockhash: bh.blockhash, lastValidBlockHeight: bh.lastValidBlockHeight },
        'confirmed',
      )
      if (conf?.value?.err) {
        const { pendingFlushTx: _failed, ...rest } = this.state
        this.state = rest
        if (this.statePath) writeLedgerAtomic(this.statePath, this.state)
        throw new Error(`Confirmed transaction failed on-chain: ${JSON.stringify(conf.value.err)}`)
      }

      return commitFlushedLedger(signature)
    } catch (err) {
      // If confirmTransaction timed out or threw transiently after sendRawTransaction succeeded,
      // check final on-chain status once so a landed SOL transfer is never double-sent next cycle!
      if (submittedSig && typeof params.connection.getSignatureStatuses === 'function') {
        try {
          const statuses = await params.connection.getSignatureStatuses([submittedSig], {
            searchTransactionHistory: true,
          })
          const st = statuses?.value?.[0]
          if (
            st &&
            st.err === null &&
            (st.confirmationStatus === 'confirmed' || st.confirmationStatus === 'finalized')
          ) {
            return commitFlushedLedger(submittedSig)
          }
          if (st && st.err !== null) {
            const { pendingFlushTx: _errored, ...rest } = this.state
            this.state = rest
            if (this.statePath) writeLedgerAtomic(this.statePath, this.state)
          }
        } catch {
          // Preserve pendingFlushTx on disk + original send/confirm error below
        }
      }
      return base('send_failed', {
        sendLamports,
        simOk: true,
        signature: submittedSig,
        unitsConsumed: cu,
        wireBytes: wireBytes.length,
        payerBeforeLamports: payerBeforeLam,
        payerAfterLamports: payerAfterLam,
        recipientDeltaLamports: recipientDeltaLam,
        error: err instanceof Error ? err.message : String(err),
      })
    }
  }
}
