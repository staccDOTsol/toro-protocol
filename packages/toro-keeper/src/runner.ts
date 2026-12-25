import fs from 'fs'
import bs58 from 'bs58'
import { Connection, Keypair, LAMPORTS_PER_SOL, PublicKey, SystemProgram } from '@solana/web3.js'
import { createAssociatedTokenAccountIdempotentInstruction } from '@solana/spl-token'
import {
  ATA_RENT_LAMPORTS,
  DEFAULT_SOL_DEPLOY_FLOOR_SOL,
  DEFAULT_SOL_USD,
  GRAPH_MODE_WIDTH_EXPAND,
  TORO_PROTOCOL_PROGRAM_ID,
} from './constants.js'
import {
  DiscoveredProtocolState,
  DiscoveryCache,
  createDiscoveryCache,
  discoverProtocolAccounts,
} from './discovery.js'
import { PlannedCrankAction, PlannerOptions, planProfitableCranks } from './planner.js'
import {
  ProceedsSplitConfig,
  ProceedsSplitFlushResult,
  ProceedsSplitTracker,
  computeCrankGrossSolLamports,
} from './proceeds_split.js'
import { summarizeProtocolSafety } from './safety.js'
import { checkSidecarBalanceFloor } from './splice.js'
import { V1_MAX_TX_BYTES, compileAndSignTransactionV1, inspectTransactionV1Wire } from './txv1.js'

// =============================================================================
// Keypair Loading (Never Logs Secrets)
// =============================================================================

export function loadKeeperKeypair(options: { keypairPath?: string; keypairJsonEnv?: string }): Keypair {
  let rawText: string | undefined
  if (options.keypairPath) {
    rawText = fs.readFileSync(options.keypairPath, 'utf8').trim()
  } else if (options.keypairJsonEnv) {
    rawText = options.keypairJsonEnv.trim()
  }
  if (!rawText) {
    throw new Error('Missing keeper keypair: pass --keypair <path> or set KEEPER_KEYPAIR_JSON')
  }

  if (rawText.startsWith('[')) {
    const parsed: unknown = JSON.parse(rawText)
    if (!Array.isArray(parsed) || parsed.length !== 64 || !parsed.every((n) => typeof n === 'number')) {
      throw new Error('Invalid JSON keypair format (expected 64-byte numeric array)')
    }
    return Keypair.fromSecretKey(Uint8Array.from(parsed))
  }

  const decoded = bs58.decode(rawText)
  if (decoded.length !== 64) {
    throw new Error(`Invalid base58 secret key length: ${decoded.length} (expected 64)`)
  }
  return Keypair.fromSecretKey(decoded)
}

// =============================================================================
// JSON-RPC Raw 0x81 TransactionV1 Preflight Simulation & Broadcast
// =============================================================================

export interface RpcSimulationOutcome {
  ok: boolean
  unitsConsumed: number
  err: unknown
  logs: string[]
  payerPostLamports?: number
}

async function rpcJsonCall<T>(rpcUrl: string, method: string, params: unknown[]): Promise<T> {
  const res = await fetch(rpcUrl, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }),
  })
  if (!res.ok) {
    throw new Error(`RPC HTTP ${res.status} on ${method}`)
  }
  const body = (await res.json()) as { result?: T; error?: { code?: number; message?: string } }
  if (body.error) {
    throw new Error(`RPC ${method} error (${body.error.code ?? 'unknown'}): ${body.error.message ?? 'unknown'}`)
  }
  return body.result as T
}

export async function simulateTransactionV1(
  rpcUrl: string,
  wireBytes: Uint8Array,
  feePayer?: PublicKey,
): Promise<RpcSimulationOutcome> {
  const b64 = Buffer.from(wireBytes).toString('base64')
  const result = await rpcJsonCall<{
    value?: { err?: unknown; logs?: string[] | null; unitsConsumed?: number; accounts?: ({lamports?: number; owner?: string; executable?: boolean} | null)[] }
  }>(rpcUrl, 'simulateTransaction', [
    b64,
    {
      encoding: 'base64',
      sigVerify: true,
      commitment: 'confirmed',
      replaceRecentBlockhash: false,
      ...(feePayer ? {accounts:{encoding:'base64',addresses:[feePayer.toBase58()]}} : {}),
    },
  ])
  const val = result?.value
  const post = val?.accounts?.[0]
  const payerProof = !feePayer || Boolean(post && Number.isSafeInteger(post.lamports) && post.owner === SystemProgram.programId.toBase58() && !post.executable)
  return {
    ok: val?.err === null && payerProof,
    unitsConsumed: val?.unitsConsumed ?? 0,
    err: val?.err === null && !payerProof ? 'Unverified simulated payer account'
      : val?.err === undefined ? 'Incomplete simulation response' : val.err,
    logs: val?.logs ?? [],
    payerPostLamports: payerProof ? post?.lamports : undefined,
  }
}

/**
 * Appends Helius `rebate-address=<pubkey>` (50% backrun MEV rebates) to the RPC URL ONLY when:
 * - a rebate address is explicitly configured (opt-in, default off), AND
 * - the RPC host is a Helius endpoint (`*.helius-rpc.com`).
 * Any other host, a malformed URL, or no configured address returns `rpcUrl` unchanged.
 */
export function applyHeliusRebateAddress(rpcUrl: string, rebateAddress?: PublicKey): string {
  if (!rebateAddress || rebateAddress.equals(PublicKey.default)) return rpcUrl
  let parsed: URL
  try {
    parsed = new URL(rpcUrl)
  } catch {
    return rpcUrl
  }
  const host = parsed.hostname.toLowerCase()
  if (host !== 'helius-rpc.com' && !host.endsWith('.helius-rpc.com')) return rpcUrl
  parsed.searchParams.set('rebate-address', rebateAddress.toBase58())
  return parsed.toString()
}

/**
 * Returns true iff `rebateAddress` is configured and `rpcUrl` targets a Helius endpoint
 * (`*.helius-rpc.com`) so `sendTransaction` will carry `&rebate-address=...`.
 */
export function isHeliusRebateActive(rpcUrl: string, rebateAddress?: PublicKey): boolean {
  if (!rebateAddress || rebateAddress.equals(PublicKey.default)) return false
  try {
    const url = new URL(applyHeliusRebateAddress(rpcUrl, rebateAddress))
    return (url.hostname === 'helius-rpc.com' || url.hostname.endsWith('.helius-rpc.com')) &&
      url.searchParams.get('rebate-address') === rebateAddress.toBase58()
  } catch {
    return false
  }
}

export async function sendTransactionV1(
  rpcUrl: string,
  wireBytes: Uint8Array,
  opts?: { heliusRebateAddress?: PublicKey },
): Promise<string> {
  const b64 = Buffer.from(wireBytes).toString('base64')
  const params = [
    b64,
    {
      encoding: 'base64',
      // Called strictly after simulateTransactionV1(sigVerify: true) passed -> skip redundant double-preflight!
      skipPreflight: true,
      preflightCommitment: 'confirmed',
      maxRetries: 2,
    },
  ]
  const rebateUrl = applyHeliusRebateAddress(rpcUrl, opts?.heliusRebateAddress)
  if (rebateUrl !== rpcUrl) {
    try {
      return await rpcJsonCall<string>(rebateUrl, 'sendTransaction', params)
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err)
      // Preserve real JSON-RPC execution errors; only fall back to base rpcUrl on HTTP/transport hiccups
      if (msg.startsWith('RPC sendTransaction error')) {
        throw err
      }
    }
  }
  return rpcJsonCall<string>(rpcUrl, 'sendTransaction', params)
}

// =============================================================================
// Permissionless Keeper Execution Loop
// =============================================================================

export interface KeeperRunnerConfig {
  rpcUrl: string
  /** Optional secondary RPC used only when the primary returns an empty program topology. */
  fallbackRpcUrl?: string
  programId?: PublicKey
  keypair: Keypair
  /** Default false (dry-run safe). Must pass explicit --execute to submit live transactions. */
  execute: boolean
  /** Minimum wallet balance floor in SOL (default 0.25 SOL to protect 331n sidecar). */
  floorSol?: number
  minProfitLamports?: bigint
  estimatedTxFeeLamports?: bigint
  computeUnitLimit?: number
  priorityMicroLamports?: number
  intervalMs?: number
  /** P3-4: Allow explicit-WL maintenance cranks when keeperBountyPoolTorosol === 0 (default true). */
  allowWlMaintenanceCranks?: boolean
  /** Enable v2.1 extensions with automatic preflight v2.0 fallback (default true). */
  enableV21Extensions?: boolean
  /** Cooldown between repeated WL maintenance cranks on the same (kind, target) (default 120000 ms). */
  maintenanceCooldownMs?: number
  /** Minimum interval in seconds between zero-bounty maintenance fee-lever cranks (default 1800s = 30m). */
  feeLeverMaintenanceMinIntervalSecs?: bigint
  /** Cap on WL maintenance cranks submitted per cycle (default 3). */
  maxMaintenanceActionsPerCycle?: number
  /** Max toroSOL raw atoms to spend in a single disc 15 Dutch auction (default 0.5 toroSOL). */
  maxAuctionTorosolSpend?: bigint
  /** Optional native SOL proceeds-split configuration (disabled when omitted). */
  proceedsSplit?: ProceedsSplitConfig
  /** Optional Helius backrun rebate address (opt-in, default off; applied only on `*.helius-rpc.com` sendTransaction). */
  heliusRebateAddress?: PublicKey
  logger?: (entry: Record<string, unknown>) => void
}

export const MIN_TIGHT_CU_LIMIT = 25_000
export const TIGHT_CU_HEADROOM_FLAT = 10_000

/**
 * Tightens TransactionV1 CU limit from verified simulation `unitsConsumed`:
 * `clamp(ceil(unitsConsumed * 5 / 4) + 10_000, 25_000, maxCuLimit)`.
 * Guarantees `tightCu <= maxCuLimit` and (when `unitsConsumed <= maxCuLimit`) `tightCu >= unitsConsumed`.
 */
export function computeTightCuLimit(unitsConsumed: number, maxCuLimit: number): number {
  const safeMax = Math.max(MIN_TIGHT_CU_LIMIT, Math.floor(maxCuLimit))
  if (!Number.isFinite(unitsConsumed) || unitsConsumed <= 0) return safeMax
  const padded = Math.ceil((Math.floor(unitsConsumed) * 5) / 4) + TIGHT_CU_HEADROOM_FLAT
  return Math.min(safeMax, Math.max(MIN_TIGHT_CU_LIMIT, padded))
}

export interface KeeperActionReport {
  kind: PlannedCrankAction['kind']
  targetAccount: string
  description: string
  whitelisted: boolean
  rootUnderlying: string
  safetyReason: string
  wireBytes: number
  headerHex: string
  expectedBountyLamports: string
  netProfitLamports: string
  simulatedOk: boolean
  unitsConsumed: number
  computeUnitLimit?: number
  submitted: boolean
  isMaintenance?: boolean
  usedV20Fallback?: boolean
  splitGrossLamports?: string
  splitAccruedLamports?: string
  signature?: string
  error?: string
}

export interface KeeperCycleSummary {
  timestamp: string
  slot: number
  epoch: number
  keeper: string
  balanceSol: number
  floorSol: number
  floorBlocked: boolean
  discovered: {
    hasConfig: boolean
    hasRouterConfig: boolean
    launchedLsts: number
    wrapVaults: number
    managedPairs: number
    graphEdges: number
  }
  plannedCount: number
  reports: KeeperActionReport[]
  proceedsSplitFlush?: ProceedsSplitFlushResult
}

/** Confirm over HTTP. The local Holosol proxy serves no websocket, so subscription-based
 *  confirmation never settles and stalls the cycle until the blockhash expires. */
export async function confirmByPolling(
  connection: Pick<Connection, 'getSignatureStatuses' | 'getBlockHeight'>,
  signature: string,
  lastValidBlockHeight: number,
  pollMs = 1000,
): Promise<{ value: { err: unknown } }> {
  for (;;) {
    const expired = (await connection.getBlockHeight('confirmed')) > lastValidBlockHeight
    const status = (await connection.getSignatureStatuses([signature])).value[0]
    if (status && (status.err || status.confirmationStatus === 'confirmed' || status.confirmationStatus === 'finalized')) {
      return { value: { err: status.err } }
    }
    if (expired) throw new Error(`Signature ${signature} has expired: block height exceeded.`)
    await new Promise((resolve) => setTimeout(resolve, pollMs))
  }
}

export class ToroKeeperRunner {
  private readonly connection: Connection
  private readonly fallbackConnection?: Connection
  private readonly programId: PublicKey
  private readonly floorSol: number
  private readonly logger: (entry: Record<string, unknown>) => void
  private stopped = false
  private cachedSolUsd = DEFAULT_SOL_USD
  private cachedTorosolNavSol = 2.15
  private lastPriceFetchMs = 0
  /** Cooldown map preventing repeated simulation of reverting/hostile accounts (exponential backoff up to 10m) */
  private readonly simQuarantineUntilMs = new Map<string, number>()
  private readonly simQuarantineStreak = new Map<string, number>()
  private readonly simQuarantineMs = 60_000
  private readonly simQuarantineMaxMs = 600_000
  /** Per-target cooldown map preventing rapid re-firing of WL maintenance cranks */
  private readonly maintenanceCooldownUntilMs = new Map<string, number>()
  private readonly proceedsSplitTracker?: ProceedsSplitTracker
  private readonly discoveryCache: DiscoveryCache = createDiscoveryCache()

  constructor(private readonly config: KeeperRunnerConfig) {
    this.connection = new Connection(config.rpcUrl, 'confirmed')
    const fallbackRpcUrl = config.fallbackRpcUrl?.trim()
    this.fallbackConnection =
      fallbackRpcUrl && fallbackRpcUrl !== config.rpcUrl
        ? new Connection(fallbackRpcUrl, 'confirmed')
        : undefined
    this.programId = config.programId ?? TORO_PROTOCOL_PROGRAM_ID
    this.floorSol = config.floorSol ?? DEFAULT_SOL_DEPLOY_FLOOR_SOL
    this.logger = config.logger ?? ((entry) => console.log(JSON.stringify(entry)))
    if (config.proceedsSplit) {
      this.proceedsSplitTracker = new ProceedsSplitTracker(config.proceedsSplit)
    }
  }

  public getDiscoveryCache(): DiscoveryCache {
    return this.discoveryCache
  }

  public getProceedsSplitTracker(): ProceedsSplitTracker | undefined {
    return this.proceedsSplitTracker
  }

  private async maybeFlushProceedsSplit(): Promise<ProceedsSplitFlushResult | undefined> {
    if (!this.proceedsSplitTracker) return undefined
    const res = await this.proceedsSplitTracker.maybeFlush({
      connection: this.connection,
      signer: this.config.keypair,
      floorSol: this.floorSol,
      solUsd: this.cachedSolUsd,
      execute: this.config.execute,
    })
    if (res.action !== 'nothing_pending' && res.action !== 'below_min_threshold') {
      this.logger({
        event: 'keeper_proceeds_split_flush',
        action: res.action,
        execute: res.execute,
        recipient: res.recipient,
        solUsd: res.solUsd,
        minUsd: res.minUsd,
        minSendLamports: res.minSendLamports.toString(),
        pendingBeforeLamports: res.pendingBeforeLamports.toString(),
        sendLamports: res.sendLamports.toString(),
        pendingAfterLamports: res.pendingAfterLamports.toString(),
        simOk: res.simOk,
        broadcast: res.broadcast,
        signature: res.signature,
        unitsConsumed: res.unitsConsumed,
        wireBytes: res.wireBytes,
        error: res.error,
      })
    }
    return res
  }

  private async refreshMarketPricingIfStale(): Promise<void> {
    const now = Date.now()
    if (now - this.lastPriceFetchMs < 300_000) return
    this.lastPriceFetchMs = now
    try {
      const res = await fetch('https://torosol.fun/api/state')
      if (res.ok) {
        const d = (await res.json()) as {
          solUsd?: number
          navSol?: number
          prices?: { solUsd?: number; navSol?: number }
        }
        const solUsd = d.prices?.solUsd ?? d.solUsd
        const navSol = d.prices?.navSol ?? d.navSol
        if (typeof solUsd === 'number' && Number.isFinite(solUsd) && solUsd > 1) {
          this.cachedSolUsd = solUsd
        }
        if (typeof navSol === 'number' && Number.isFinite(navSol) && navSol > 0.5) {
          this.cachedTorosolNavSol = navSol
        }
      }
    } catch {
      // Keep last cached pricing safely if offline
    }
  }

  public stop(): void {
    this.stopped = true
  }

  public buildSignedActionTxV1(
    action: PlannedCrankAction,
    recentBlockhash: string,
    cuLimitOverride?: number,
  ): { wireBytes: Uint8Array; headerHex: string; signatureBase58: string; computeUnitLimit: number } {
    const cuLimit = cuLimitOverride ?? this.config.computeUnitLimit ?? 600_000
    const priorityMicro = this.config.priorityMicroLamports ?? 0
    const priorityFeeLamports =
      priorityMicro > 0 ? BigInt(Math.ceil((cuLimit * priorityMicro) / 1_000_000)) : undefined

    const compiled = compileAndSignTransactionV1({
      feePayer: this.config.keypair,
      recentBlockhash,
      instructions: action.instructions,
      extraSigners: action.extraSigners,
      config: {
        computeUnitLimit: cuLimit,
        priorityFeeLamports,
      },
    })
    const inspected = inspectTransactionV1Wire(compiled.signedTxBytes)
    if (!inspected.ok || inspected.totalBytes > V1_MAX_TX_BYTES) {
      throw new Error(`Compiled tx exceeded 4,096 B limit or invalid 0x81 header: ${inspected.totalBytes} B`)
    }
    return {
      wireBytes: compiled.signedTxBytes,
      headerHex: `0x${inspected.versionByte.toString(16)}`,
      signatureBase58: compiled.signatureBase58,
      computeUnitLimit: cuLimit,
    }
  }

  public async runOnce(preloadedState?: DiscoveredProtocolState): Promise<KeeperCycleSummary> {
    const keeperPubkey = this.config.keypair.publicKey
    const state =
      preloadedState ??
      (await discoverProtocolAccounts(this.connection, this.programId, {
        keeper: keeperPubkey,
        cache: this.discoveryCache,
        fallbackConnection: this.fallbackConnection,
      }))
    const balanceLamports =
      state.keeperBalanceLamports !== undefined
        ? state.keeperBalanceLamports
        : BigInt(await this.connection.getBalance(keeperPubkey, 'confirmed'))
    const floorCheck = checkSidecarBalanceFloor(balanceLamports, this.floorSol)

    let totalGraphEdges = 0
    for (const edges of state.graphEdgePositionsByPair?.values() ?? []) {
      totalGraphEdges += edges.length
    }

    const summary: KeeperCycleSummary = {
      timestamp: new Date().toISOString(),
      slot: state.slot,
      epoch: state.epoch,
      keeper: keeperPubkey.toBase58(),
      balanceSol: Number(balanceLamports) / LAMPORTS_PER_SOL,
      floorSol: this.floorSol,
      floorBlocked: !floorCheck.allowed,
      discovered: {
        hasConfig: Boolean(state.protocolConfig),
        hasRouterConfig: Boolean(state.routerConfig),
        launchedLsts: state.launchedLsts.length,
        wrapVaults: state.wrapVaults.length,
        managedPairs: state.managedPairs.length,
        graphEdges: totalGraphEdges,
      },
      plannedCount: 0,
      reports: [],
    }

    if (!floorCheck.allowed) {
      this.logger({
        event: 'keeper_floor_guard_blocked',
        keeper: summary.keeper,
        balanceSol: summary.balanceSol,
        floorSol: summary.floorSol,
        execute: this.config.execute,
      })
      return summary
    }

    await this.refreshMarketPricingIfStale()

    const allowWlMaintenance = this.config.allowWlMaintenanceCranks ?? false
    const enableV21 = this.config.enableV21Extensions ?? true
    const maintenanceCooldownMs = this.config.maintenanceCooldownMs ?? 120_000
    const maxMaintenancePerCycle = this.config.maxMaintenanceActionsPerCycle ?? 3

    const plannerOptions: PlannerOptions = {
      keeper: keeperPubkey,
      estimatedTxFeeLamports: this.config.estimatedTxFeeLamports ?? 5_000n,
      minProfitLamports: this.config.minProfitLamports ?? 10_000n,
      solUsd: this.cachedSolUsd,
      torosolNavSol: this.cachedTorosolNavSol,
      allowWlMaintenanceCranks: allowWlMaintenance,
      enableV21Extensions: enableV21,
      maxAuctionTorosolSpend: this.config.maxAuctionTorosolSpend,
      feeLeverMaintenanceMinIntervalSecs: this.config.feeLeverMaintenanceMinIntervalSecs,
      preferRecenterToFloor: true,
    }
    const planned = planProfitableCranks(state, plannerOptions)
    summary.plannedCount = planned.length
    const safetySummary = summarizeProtocolSafety(state)

    if (planned.length === 0) {
      let withheldSources = 0
      for (const m of state.withheldByMint?.values() ?? []) {
        withheldSources += m.sourceAccounts.length
      }
      this.logger({
        event: 'keeper_cycle_idle',
        slot: state.slot,
        epoch: state.epoch,
        solUsd: this.cachedSolUsd,
        withheldSources,
        safety: safetySummary,
        discovered: summary.discovered,
      })
      summary.proceedsSplitFlush = await this.maybeFlushProceedsSplit()
      return summary
    }

    // Pre-filter sim quarantine & maintenance cooldowns BEFORE calling getMultipleAccountsInfo(ataCheckList)
    // and getLatestBlockhash, eliminating wasted RPCs on quarantined/cooldown cycles!
    const nowMs = Date.now()
    let skippedQuarantine = 0
    let skippedCooldown = 0
    let skippedRentGate = 0
    let skippedMaintCap = 0
    const eligibleActions: PlannedCrankAction[] = []
    for (const action of planned) {
      const qKey = `${action.kind}:${action.targetAccount.toBase58()}`
      const quarantineUntil = this.simQuarantineUntilMs.get(qKey) ?? 0
      if (nowMs < quarantineUntil) {
        skippedQuarantine += 1
        continue
      }
      if (action.isMaintenance) {
        const maintUntil = this.maintenanceCooldownUntilMs.get(qKey) ?? 0
        if (nowMs < maintUntil) {
          skippedCooldown += 1
          continue
        }
      }
      eligibleActions.push(action)
    }

    if (eligibleActions.length === 0) {
      this.logger({
        event: 'keeper_cycle_skipped',
        slot: state.slot,
        epoch: state.epoch,
        plannedCount: planned.length,
        skippedQuarantine,
        skippedCooldown,
        skippedRentGate,
        skippedMaintCap,
        discovered: summary.discovered,
      })
      summary.proceedsSplitFlush = await this.maybeFlushProceedsSplit()
      return summary
    }

    // Batch-check existence of any required keeper bounty ATAs so net-new launches never revert or lose rent
    const ataCheckList: PublicKey[] = []
    const ataSeen = new Set<string>()
    for (const action of eligibleActions) {
      for (const req of action.requiredKeeperAtas ?? []) {
        const key = req.ata.toBase58()
        if (!ataSeen.has(key)) {
          ataSeen.add(key)
          ataCheckList.push(req.ata)
        }
      }
    }
    const existingAtas = new Set<string>()
    if (ataCheckList.length > 0) {
      const infos = await this.connection.getMultipleAccountsInfo(ataCheckList, 'confirmed')
      for (let i = 0; i < ataCheckList.length; i += 1) {
        if (infos[i] !== null) existingAtas.add(ataCheckList[i]!.toBase58())
      }
    }

    const { blockhash, lastValidBlockHeight } = await this.connection.getLatestBlockhash('confirmed')
    const txFee = this.config.estimatedTxFeeLamports ?? 5_000n
    const minProfit = this.config.minProfitLamports ?? 10_000n
    const floorLamports = BigInt(Math.round(this.floorSol * LAMPORTS_PER_SOL))
    let remainingHeadroomLamports = balanceLamports > floorLamports ? balanceLamports - floorLamports : 0n

    let maintenanceProcessed = 0

    for (const action of eligibleActions) {
      if (this.stopped) break
      const qKey = `${action.kind}:${action.targetAccount.toBase58()}`
      if (action.isMaintenance && maintenanceProcessed >= maxMaintenancePerCycle) {
        skippedMaintCap += 1
        continue
      }

      const missingAtas = (action.requiredKeeperAtas ?? []).filter((r) => !existingAtas.has(r.ata.toBase58()))
      const createIxs = missingAtas.map((r) =>
        createAssociatedTokenAccountIdempotentInstruction(
          keeperPubkey,
          r.ata,
          keeperPubkey,
          r.mint,
          r.tokenProgram,
        ),
      )

      let effectiveAction = action
      let rentNeeded = 0n
      if (missingAtas.length > 0) {
        rentNeeded = ATA_RENT_LAMPORTS * BigInt(missingAtas.length)
        const strictProfitable = action.profitability.expectedBountyLamports > txFee + rentNeeded + minProfit
        // #946/#959 fix: for explicitly whitelisted launches (e.g. stacc with 0.00473 SOL withheld),
        // allow one-time refundable ATA creation STRICTLY when protocol burn/sink floor lift > ATA rent
        // AND keeper balance stays strictly above SOL_DEPLOY_FLOOR.
        const wlAmortizedOk =
          allowWlMaintenance &&
          action.whitelisted &&
          remainingHeadroomLamports >= rentNeeded + txFee &&
          (action.harvestableValueLamports ?? 0n) > rentNeeded
        if (!strictProfitable && !wlAmortizedOk) {
          skippedRentGate += 1
          continue
        }
        effectiveAction = {
          ...action,
          instructions: [...createIxs, ...action.instructions],
        }
      }

      // #959 fix: enforce floorSol headroom guard even when missingAtas.length === 0 so maintenance
      // cranks can never dip keeper wallet below SOL_DEPLOY_FLOOR (0.25 SOL).
      if (action.isMaintenance && remainingHeadroomLamports < rentNeeded + txFee) {
        skippedRentGate += 1
        continue
      }

      let activeAction = effectiveAction
      let built = this.buildSignedActionTxV1(activeAction, blockhash)
      let sim = await simulateTransactionV1(this.config.rpcUrl, built.wireBytes, keeperPubkey)
      let usedV20Fallback = false

      if (!sim.ok && action.v20FallbackInstructions && action.v20FallbackInstructions.length > 0) {
        const fallbackAction: PlannedCrankAction = {
          ...action,
          instructions: [...createIxs, ...action.v20FallbackInstructions],
        }
        const fallbackBuilt = this.buildSignedActionTxV1(fallbackAction, blockhash)
        const fallbackSim = await simulateTransactionV1(this.config.rpcUrl, fallbackBuilt.wireBytes, keeperPubkey)
        if (fallbackSim.ok) {
          activeAction = fallbackAction
          built = fallbackBuilt
          sim = fallbackSim
          usedV20Fallback = true
        }
      }

      // Sim-driven CU tightening: shrink over-provisioned CU limit (400k-600k -> ~1.25x + 10k)
      // before broadcast so priority fee reservations and block-packing CU density are optimal.
      if (sim.ok && sim.unitsConsumed > 0) {
        const tightCu = computeTightCuLimit(sim.unitsConsumed, built.computeUnitLimit)
        if (tightCu < built.computeUnitLimit) {
          built = this.buildSignedActionTxV1(activeAction, blockhash, tightCu)
          sim = await simulateTransactionV1(this.config.rpcUrl, built.wireBytes, keeperPubkey)
        }
      }
      // Bounty valuation is not actual spendable SOL. Require the real
      // simulated payer balance on the exact final wire to preserve its floor.
      if (sim.ok && (sim.payerPostLamports === undefined || BigInt(sim.payerPostLamports) < floorLamports)) {
        sim = {...sim, ok:false, err:`Post-fee payer floor: ${sim.payerPostLamports ?? 'unverified'} < ${floorLamports}`}
      }

      const report: KeeperActionReport = {
        kind: action.kind,
        targetAccount: action.targetAccount.toBase58(),
        description: action.description,
        whitelisted: action.whitelisted,
        rootUnderlying: action.rootUnderlying,
        safetyReason: action.safetyReason,
        wireBytes: built.wireBytes.length,
        headerHex: built.headerHex,
        expectedBountyLamports: action.profitability.expectedBountyLamports.toString(),
        netProfitLamports: action.profitability.netProfitLamports.toString(),
        simulatedOk: sim.ok,
        unitsConsumed: sim.unitsConsumed,
        computeUnitLimit: built.computeUnitLimit,
        submitted: false,
        isMaintenance: action.isMaintenance,
        usedV20Fallback,
      }

      if (!sim.ok) {
        report.error = typeof sim.err === 'string' ? sim.err : JSON.stringify(sim.err)
        const streak = (this.simQuarantineStreak.get(qKey) ?? 0) + 1
        this.simQuarantineStreak.set(qKey, streak)
        const backoffMs = Math.min(this.simQuarantineMaxMs, this.simQuarantineMs * 2 ** Math.min(streak - 1, 4))
        this.simQuarantineUntilMs.set(qKey, nowMs + backoffMs)
      } else {
        this.simQuarantineStreak.delete(qKey)
        if (action.isMaintenance) {
          maintenanceProcessed += 1
        }
        if (this.config.execute) {
          try {
            const sig = await sendTransactionV1(this.config.rpcUrl, built.wireBytes, {
              heliusRebateAddress: this.config.heliusRebateAddress,
            })
            const conf = await confirmByPolling(this.connection, sig, lastValidBlockHeight)
            if (conf?.value?.err) {
              throw new Error(`Confirmed crank failed on-chain (${sig}): ${JSON.stringify(conf.value.err)}`)
            }
            report.submitted = true
            report.signature = sig
            if (this.proceedsSplitTracker) {
              const grossLamports = computeCrankGrossSolLamports(action)
              if (grossLamports > 0n) {
                const accrued = this.proceedsSplitTracker.accrueCrankSplit({
                  signature: sig,
                  kind: action.kind,
                  targetAccount: action.targetAccount.toBase58(),
                  grossLamports,
                  dryRun: false,
                })
                if (accrued.accrued) {
                  report.splitGrossLamports = accrued.grossLamports.toString()
                  report.splitAccruedLamports = accrued.splitLamports.toString()
                }
              }
            }
            for (const r of missingAtas) existingAtas.add(r.ata.toBase58())
            if (remainingHeadroomLamports > rentNeeded + txFee) {
              remainingHeadroomLamports -= rentNeeded + txFee
            } else {
              remainingHeadroomLamports = 0n
            }
            if (action.isMaintenance) {
              this.maintenanceCooldownUntilMs.set(qKey, nowMs + maintenanceCooldownMs)
            }
            if (
              action.kind === 'crank_harvest_and_burn' ||
              action.kind === 'wrap_crank_harvest_and_burn' ||
              action.kind === 'crank_60_40'
            ) {
              this.discoveryCache.invalidateWithheldMint()
            } else if (action.kind === 'handle_graph' && action.graphMode === GRAPH_MODE_WIDTH_EXPAND) {
              this.discoveryCache.invalidateGraphEdges()
            }
          } catch (err) {
            report.error = err instanceof Error ? err.message : String(err)
            this.simQuarantineUntilMs.set(qKey, nowMs + this.simQuarantineMs)
          }
        }
      }

      summary.reports.push(report)
      this.logger({ event: 'keeper_action', execute: this.config.execute, ...report })
    }

    if (summary.reports.length === 0) {
      this.logger({
        event: 'keeper_cycle_skipped',
        slot: state.slot,
        epoch: state.epoch,
        plannedCount: planned.length,
        skippedQuarantine,
        skippedCooldown,
        skippedRentGate,
        skippedMaintCap,
        discovered: summary.discovered,
      })
    }

    summary.proceedsSplitFlush = await this.maybeFlushProceedsSplit()
    return summary
  }

  public async runLoop(): Promise<void> {
    const intervalMs = Math.max(this.config.intervalMs ?? 15_000, 2_000)
    let consecutiveErrors = 0
    while (!this.stopped) {
      let nextDelayMs = intervalMs
      try {
        await this.runOnce()
        consecutiveErrors = 0
      } catch (err) {
        consecutiveErrors += 1
        // Exponential backoff (intervalMs up to 8x) on RPC/429/upstream errors to avoid retry storms.
        nextDelayMs = intervalMs * 2 ** Math.min(consecutiveErrors - 1, 3)
        this.logger({
          event: 'keeper_cycle_error',
          error: err instanceof Error ? err.message : String(err),
          consecutiveErrors,
          nextDelayMs,
        })
      }
      if (this.stopped) break
      await new Promise((resolve) => setTimeout(resolve, nextDelayMs))
    }
  }
}
