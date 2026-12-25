import fs from 'node:fs'
import path from 'node:path'
import { Connection, Keypair, PublicKey, SYSVAR_CLOCK_PUBKEY, TransactionInstruction } from '@solana/web3.js'
import {
  createAssociatedTokenAccountIdempotentInstruction,
  createHarvestWithheldTokensToMintInstruction,
  getAssociatedTokenAddressSync,
  getTransferFeeAmount,
  unpackAccount,
} from '@solana/spl-token'
import {
  TOKEN_2022_PROGRAM_ID,
  TOROSOL_MINT,
  TOROSOL_STAKE_POOL,
  TOROSOL_STAKE_POOL_PROGRAM,
  TORO_PROTOCOL_PROGRAM_ID,
} from './constants.js'
import {
  buildMintWithheldSummaryFromAccount,
  createDiscoveryCache,
  discoverProtocolAccounts,
  scanMintWithheldSourceAccounts,
  type DecodedLaunchedLst,
  type DecodedManagedPair,
  type DiscoveredProtocolState,
  type DiscoveryCache,
} from './discovery.js'
import {
  NAV_WRAP_PROGRAM_ID,
  buildNavWrapCrankFeesIx,
  listNavWrapRegistry,
  navWrapBurnValue,
  readNavWrapFees,
  resolveNavWrapCoin,
  type NavWrapCoin,
} from './nav_wrap.js'
import {
  buildCrankEpochStakePoolIx,
  buildInitializeDynamicTickArrayIx,
  deriveWhirlpoolTickArrayPda,
  planProfitableCranks,
  tickArrayStartIndex,
  valueAtomsInLamports,
  type PlannedCrankAction,
  type PlannerOptions,
} from './planner.js'
import { RpcError, RpcUnavailableError, type RpcPool } from './rpc_pool.js'
import { checkUnderlyingSafety } from './safety.js'
import {
  Backoff,
  LEVER_KINDS,
  LIMITS,
  SERVER_KINDS,
  costVerdict,
  emptyRecord,
  explainFailure,
  failedInstructionIndex,
  noteCrank,
  noteError,
  packBatches,
  plainText,
  replaceAccount,
  rollDay,
  tipCandidates,
  type KeeperRecord,
} from './server_rules.js'
import {
  SYSVAR_EPOCH_REWARDS_PUBKEY,
  buildUpdateStakePoolBalanceIx,
  decodeClock,
  decodeEpochRewardsActive,
  decodeStakePool,
  decodeValidatorList,
  planPoolEpochUpdate,
  type StakePoolView,
  type ValidatorEntry,
} from './stake_pool.js'
import { compileAndSignTransactionV1, compileMessageV1, unsignedTransactionV1 } from './txv1.js'
import { SOL_USDC_POOL, backingLamports, leverShiftBps, readSolUsdcPrice } from './worth.js'

// =============================================================================
// Server keeper: all permissionless maintenance for toroSOL and what was launched on it
//
// Every minute one cheap read tells epoch, balance and the state of all stake pools; epoch
// updates come first. Every five minutes the whole protocol is read and planned. A transaction
// is only signed after the same message went through a simulation, and only if what it moves is
// worth more than what it costs. Until then small amounts stay where they are and add up.
// Below the floor nothing is signed at all.
// =============================================================================

const SECOND = 1_000
const MINUTE = 60 * SECOND
const HOUR = 60 * MINUTE

export const SCHEDULE = {
  probeMs: MINUTE,
  planMs: 5 * MINUTE,
  /** While waiting for funds the protocol is only read to know which pools exist. */
  idleTopologyMs: 30 * MINUTE,
  leversMs: 30 * MINUTE,
  supplySyncMs: HOUR,
  /** Any supply difference stops the toroSOL burn on the operator's machine, so it is cleared even when it is tiny. */
  burnReadySyncMs: 6 * HOUR,
  torosolScanMs: HOUR,
  navWrapRegistryMs: 30 * MINUTE,
  navWrapFeesMs: HOUR,
  rangeMs: 24 * HOUR,
  /** Simulated fine but not worth its cost: looked at again after this time. */
  notWorthItMs: HOUR,
}

/** The operator's burn loop starts at this many withheld toroSOL atoms. */
const BURN_LOOP_MIN_ATOMS = 32_000n
const TOROSOL_HARVEST_MAX_SOURCES = 24
const MAX_JOBS_PER_ROUND = 12
const MAX_UNITS = 1_400_000

/**
 * Launched under programs that no longer exist. Nobody can crank their levers, harvests or pairs any
 * more, but their stake pools still take the epoch update, without which holders cannot unstake.
 */
export const CLOSED_PROGRAM_POOLS: ReadonlyArray<{ name: string; pool: string }> = [
  { name: 'ARpP (closed)', pool: '75h5aG9VPdsVrE9jjUF79zVJJgvQMdLmyHP76RUFGyrh' },
  { name: 'stacc (closed)', pool: '3xuoskUu4hoQXeokyzn7XhtzRFJaJGCKKn1DG9dxDxwB' },
]

interface Account {
  owner: PublicKey
  data: Buffer
  lamports: number
}

interface Job {
  kind: string
  /** Short name for logs. */
  target: string
  /** Backoff and timer key. */
  key: string
  /** Tried in order; the first one that simulates cleanly is sent. */
  variants: TransactionInstruction[][]
  extraSigners?: Keypair[]
  /** What the transaction moves. Epoch updates have none; anything else without one is not sent. */
  valueLamports?: bigint
}

interface PoolSnapshot {
  name: string
  view: StakePoolView
  validators: ValidatorEntry[]
  mintSupply: bigint
  lst?: DecodedLaunchedLst
}

interface Probe {
  slot: bigint
  epoch: bigint
  unixTimestamp: bigint
  rewardsActive: boolean
  balance: bigint
  pools: PoolSnapshot[]
}

interface Simulation {
  err: unknown
  logs: string[]
  units: number
  payerLamports: bigint | null
  /** The accounts asked for, as they are after the transaction. */
  after: Array<Buffer | null>
}

export interface KeeperServerOptions {
  pool: Pick<RpcPool, 'call' | 'broadcast' | 'fetch' | 'health' | 'restFirst' | 'notBefore'>
  /** Missing in simulation mode: then nothing can be signed. */
  keypair?: Keypair
  /** Whose balance pays; the keeper's own address except in simulation mode. */
  payer: PublicKey
  programId?: PublicKey
  record?: KeeperRecord
  save?: (record: KeeperRecord) => void
  now?: () => number
  sleep?: (ms: number) => Promise<void>
  log?: (line: string) => void
}

const short = (key: PublicKey | string) => String(key).slice(0, 6)

/** Transfer fees that wait in a token account. */
function withheldIn(address: PublicKey, account: Account | null | undefined): bigint {
  if (!account) return 0n
  try {
    return getTransferFeeAmount(unpackAccount(address, { ...account, executable: false }, TOKEN_2022_PROGRAM_ID))?.withheldAmount ?? 0n
  } catch {
    return 0n
  }
}

export class KeeperServer {
  readonly record: KeeperRecord
  private readonly pool: KeeperServerOptions['pool']
  private readonly connection: Connection
  private readonly keypair?: Keypair
  private readonly payer: PublicKey
  private readonly programId: PublicKey
  private readonly save: (record: KeeperRecord) => void
  private readonly now: () => number
  private readonly sleep: (ms: number) => Promise<void>
  private readonly log: (line: string) => void
  private readonly backoff = new Backoff()
  private readonly cache: DiscoveryCache = createDiscoveryCache({
    programGpaTtlMs: 5 * MINUTE,
    withheldGpaTtlMs: 15 * MINUTE,
    graphEdgeTtlMs: HOUR,
    epochInfoTtlMs: MINUTE,
  })
  private readonly navWrapCoins = new Map<string, NavWrapCoin>()
  private launchedLsts: DecodedLaunchedLst[] = []
  private discovered = false
  private balance = 0n
  protected duePools: PoolSnapshot[] = []
  protected networkEpoch = 0n
  private nextPlanAt = 0
  private nextNavRegistryAt = 0
  /** Square root price of SOL in USDC. Without it nothing in dollars can be valued. */
  private solUsdc: bigint | null = null
  private readonly waiting = new Map<string, { kind: string; target: string; text: string; until: number }>()
  private priorityFeeLamports = 0
  private lastNote = new Map<string, number>()
  private quietRounds = 0
  private stopped = false

  constructor(options: KeeperServerOptions) {
    this.pool = options.pool
    this.keypair = options.keypair
    this.payer = options.payer
    this.programId = options.programId ?? TORO_PROTOCOL_PROGRAM_ID
    this.record = options.record ?? emptyRecord(options.payer.toBase58())
    this.save = options.save ?? (() => {})
    this.now = options.now ?? Date.now
    this.sleep = options.sleep ?? ((ms) => new Promise((resolve) => setTimeout(resolve, ms)))
    const log = options.log ?? console.log
    this.log = (line) => log(plainText(line))
    this.connection = new Connection('http://rpc-pool.invalid', {
      commitment: 'confirmed',
      disableRetryOnRateLimit: true,
      fetch: this.pool.fetch as unknown as typeof fetch,
    })
  }

  stop(): void {
    this.stopped = true
  }

  async run(): Promise<void> {
    this.log(`keeper ${this.payer.toBase58()} started, works above ${Number(LIMITS.floorLamports) / 1e9} SOL`)
    this.record.state = 'starting'
    this.persist()
    while (!this.stopped) {
      const startedAt = this.now()
      await this.round()
      const wait = Math.max(5 * SECOND, SCHEDULE.probeMs - (this.now() - startedAt))
      for (let left = wait; left > 0 && !this.stopped; left -= SECOND) await this.sleep(Math.min(left, SECOND))
    }
    this.record.state = 'stopped'
    this.persist()
    this.log('stopped')
  }

  /** One pass: probe, epoch updates, and when it is time the full plan. Never throws. */
  async round(): Promise<void> {
    const before = this.record.totalTransactions
    try {
      rollDay(this.record, this.now())
      // The probe covers the pools of launched LSTs once they are known. toroSOL does not wait for them.
      if (!this.discovered) await this.step('topology', async () => void (await this.discover()))
      const probe = await this.probe()
      this.balance = probe.balance
      this.networkEpoch = probe.epoch
      this.duePools = probe.pools.filter((p) => p.view.lastUpdateEpoch < probe.epoch).map((p) => ({ ...p }))
      this.record.epoch = Number(probe.epoch)
      this.record.balanceLamports = Number(probe.balance)
      this.notePools(probe)

      if (this.keypair && probe.balance < LIMITS.floorLamports) {
        this.record.state = 'waiting for funds'
        this.noteRarely('low-balance', HOUR, `low balance: ${this.payer.toBase58()} has ${Number(probe.balance) / 1e9} SOL, works above ${Number(LIMITS.floorLamports) / 1e9}`)
        if (this.due('topology', SCHEDULE.idleTopologyMs)) await this.step('topology', async () => void (await this.discover()))
        await this.step('nav_registry', () => this.readNavRegistry())
        return
      }
      this.record.state = 'running'
      if (probe.rewardsActive) {
        // Pools cannot be updated in these first minutes, and burns need a pool that is up to date.
        this.noteRarely('rewards', HOUR, `epoch ${probe.epoch}: rewards are still being paid out, waiting`)
        return
      }
      await this.step('epoch_update', () => this.epochUpdates(probe))
      await this.step('supply_sync', () => this.supplySyncs(probe))
      if (this.now() >= this.nextPlanAt) {
        this.nextPlanAt = this.now() + SCHEDULE.planMs
        const sentBefore = this.record.totalTransactions
        await this.step('plan', () => this.fullPlan())
        // One crank often opens the next (60/40, then the sink flush), so look again soon.
        if (this.record.totalTransactions > sentBefore) this.nextPlanAt = this.now() + MINUTE
      }
    } catch (error) {
      this.stepFailed('probe', error)
    } finally {
      this.quietRounds = this.record.totalTransactions > before ? 0 : this.quietRounds + 1
      if (this.record.state === 'running') {
        this.noteRarely('idle', HOUR, `alive: epoch ${this.record.epoch}, ${this.record.balanceLamports / 1e9} SOL, today ${this.record.dayTransactions} transactions, ${this.quietRounds} quiet rounds in a row`)
      }
      this.persist()
    }
  }

  /** A step that fails, usually because no node answers, must not keep the other steps from running. */
  private async step(name: string, run: () => Promise<void>): Promise<void> {
    try {
      await run()
    } catch (error) {
      this.stepFailed(name, error)
    }
  }

  private stepFailed(name: string, error: unknown): void {
    const text = (error instanceof Error ? error.message : String(error)).slice(0, 200)
    noteError(this.record, { kind: name, target: error instanceof RpcUnavailableError ? 'rpc' : '-', text }, this.now())
    this.noteRarely(`${name}:${text.slice(0, 40)}`, 10 * MINUTE, `${name} not finished: ${text}`)
  }

  // ---------------------------------------------------------------------------
  // Reading
  // ---------------------------------------------------------------------------

  private async probe(): Promise<Probe> {
    const pools = [
      { name: 'toroSOL', address: TOROSOL_STAKE_POOL, lst: undefined as DecodedLaunchedLst | undefined },
      ...this.launchedLsts.map((lst) => ({ name: short(lst.mint), address: lst.stakePool, lst: lst as DecodedLaunchedLst | undefined })),
      ...CLOSED_PROGRAM_POOLS.map((p) => ({ name: p.name, address: new PublicKey(p.pool), lst: undefined })),
    ]
    const first = await this.accounts([SYSVAR_CLOCK_PUBKEY, SYSVAR_EPOCH_REWARDS_PUBKEY, this.payer, SOL_USDC_POOL, ...pools.map((p) => p.address)])
    if (!first[0] || !first[1]) throw new Error('the node did not return the clock')
    const clock = decodeClock(first[0].data)
    const lagSeconds = Math.round(this.now() / 1000) - Number(clock.unixTimestamp)
    if (lagSeconds > 600) {
      this.pool.restFirst(`its clock is ${lagSeconds} s old`, 2 * MINUTE)
      throw new Error(`the node's clock is ${lagSeconds} s old`)
    }
    this.solUsdc = readSolUsdcPrice(first[3])
    const views = pools.flatMap((p, i) => {
      const account = first[4 + i]
      if (!account) return []
      try {
        return [{ ...p, view: decodeStakePool(p.address, account.owner, account.data) }]
      } catch {
        return []
      }
    })
    const second = await this.accounts(views.flatMap((v) => [v.view.validatorList, v.view.poolMint]))
    return {
      slot: clock.slot,
      epoch: clock.epoch,
      unixTimestamp: clock.unixTimestamp,
      rewardsActive: decodeEpochRewardsActive(first[1].data),
      balance: BigInt(first[2]?.lamports ?? 0),
      pools: views.flatMap((v, i) => {
        const list = second[2 * i]
        const mint = second[2 * i + 1]
        if (!list || !mint) return []
        return [{ name: v.name, view: v.view, validators: decodeValidatorList(list.data), mintSupply: mint.data.readBigUInt64LE(36), lst: v.lst }]
      }),
    }
  }

  private async accounts(keys: PublicKey[]): Promise<Array<Account | null>> {
    const out: Array<Account | null> = []
    for (let i = 0; i < keys.length; i += 100) {
      const part = await this.pool.call('getMultipleAccounts', [
        keys.slice(i, i + 100).map((k) => k.toBase58()),
        { encoding: 'base64', commitment: 'confirmed' },
      ])
      for (const a of part.value) {
        out.push(a ? { owner: new PublicKey(a.owner), data: Buffer.from(a.data[0], 'base64'), lamports: a.lamports } : null)
      }
    }
    return out
  }

  private async discover(): Promise<DiscoveredProtocolState> {
    const state = await discoverProtocolAccounts(this.connection, this.programId, {
      keeper: this.payer,
      cache: this.cache,
      nowMs: this.now(),
    })
    this.launchedLsts = state.launchedLsts
    this.discovered = true
    this.record.timers.topology = this.now()
    this.record.coverage = {
      launchedLsts: state.launchedLsts.length,
      wrappedCoins: state.wrapVaults.length,
      pairs: state.managedPairs.length,
      navWrapCoins: this.navWrapCoins.size,
      closedProgramPools: CLOSED_PROGRAM_POOLS.length,
      torosolWithheldAtoms: this.record.coverage.torosolWithheldAtoms ?? 0,
    }
    return state
  }

  private plannerOptions(state: DiscoveredProtocolState): PlannerOptions {
    // Coins on top of any harmless token are looked after too. Without a value their fees wait, but their
    // levers go along with those of other coins.
    const extraWhitelist = new Set<string>()
    for (const vault of state.wrapVaults) {
      const report = checkUnderlyingSafety(vault.wrappedMint, state)
      if (report.safeForZeroCapitalCrank && !report.whitelisted) extraWhitelist.add(report.rootUnderlying)
    }
    return {
      keeper: this.payer,
      valueLamports: (atoms, mint) => backingLamports(atoms, mint, state, this.solUsdc),
      onWait: (wait) => this.noteWait(wait.kind, this.nameOf(wait.targetAccount, state), wait.reason),
      extraWhitelist,
      allowWlMaintenanceCranks: true,
      enableV21Extensions: true,
      leversDuringPendingFeeChange: true,
      feeLeverMaintenanceMinIntervalSecs: BigInt(Math.floor(SCHEDULE.leversMs / 1000) - 120),
      // The keeper never buys at the treasury auctions.
      maxAuctionTorosolSpend: 0n,
      keeperTorosolBalance: 0n,
    }
  }

  // ---------------------------------------------------------------------------
  // Stake pools
  // ---------------------------------------------------------------------------

  /** The launch program's own epoch crank keeps its records current too. Only launched LSTs have it. */
  private epochCrank(pool: PoolSnapshot, probe: Probe): TransactionInstruction | null {
    const protocolManager = probe.pools.find((p) => p.name === 'toroSOL')?.view.manager
    if (!pool.lst || !protocolManager) return null
    // Only touched when the LST's fee account holds enough for a tip.
    const tipAccount = getAssociatedTokenAddressSync(pool.lst.mint, protocolManager, true, TOKEN_2022_PROGRAM_ID)
    return buildCrankEpochStakePoolIx({ cranker: this.payer, launchedLst: pool.lst, crankerLstAta: tipAccount, programId: this.programId })
  }

  private async epochUpdates(probe: Probe): Promise<void> {
    for (const pool of probe.pools) {
      const direct = planPoolEpochUpdate(pool.view, pool.validators, probe.epoch)
      if (direct.length === 0) continue
      const own = this.epochCrank(pool, probe)
      const parts = direct.map((instructions, i) => {
        const last = i === direct.length - 1
        return last && own ? [planPoolEpochUpdate(pool.view, pool.validators, probe.epoch, own)[i]!, instructions] : [instructions]
      })
      for (const [i, variants] of parts.entries()) {
        const done = await this.execute({
          kind: 'epoch_update',
          target: pool.name,
          key: `epoch_update:${pool.view.address.toBase58()}:${i}`,
          variants,
        })
        if (!done) break
        if (i === parts.length - 1) {
          const entry = this.record.pools.find((p) => p.pool === pool.view.address.toBase58())
          if (entry && this.keypair) {
            Object.assign(entry, { epoch: Number(probe.epoch), at: this.now(), signature: done })
          }
          pool.view = { ...pool.view, lastUpdateEpoch: probe.epoch, poolTokenSupply: pool.mintSupply }
        }
      }
    }
  }

  /** Burns lower a mint's supply at once, but the pool's price only follows with its next update. */
  private async supplySyncs(probe: Probe): Promise<void> {
    for (const pool of probe.pools) {
      if (pool.view.lastUpdateEpoch < probe.epoch || pool.view.poolTokenSupply <= pool.mintSupply) continue
      const worth = (atoms: bigint) => (atoms * pool.view.totalLamports) / pool.view.poolTokenSupply
      const value = worth(pool.view.poolTokenSupply - pool.mintSupply)
      const timer = `sync:${pool.view.address.toBase58()}`
      const feesWaiting = pool.name === 'toroSOL' ? BigInt(this.record.coverage.torosolWithheldAtoms ?? 0) : 0n
      const burnWaits = feesWaiting >= BURN_LOOP_MIN_ATOMS && this.due(timer, SCHEDULE.burnReadySyncMs)
      if (!burnWaits && !(value >= LIMITS.worthwhileLamports && this.due(timer, SCHEDULE.supplySyncMs))) continue
      const own = this.epochCrank(pool, probe)
      const direct = [buildUpdateStakePoolBalanceIx(pool.view)]
      const done = await this.execute({
        kind: 'supply_sync',
        target: pool.name,
        key: timer,
        variants: own ? [[own], direct] : [direct],
        valueLamports: burnWaits ? value + worth(feesWaiting) : value,
      })
      if (done) this.record.timers[timer] = this.now()
    }
  }

  // ---------------------------------------------------------------------------
  // The full plan
  // ---------------------------------------------------------------------------

  private async fullPlan(): Promise<void> {
    const state = await this.discover()
    const options = this.plannerOptions(state)
    // This plan says anew what waits, except for what rests until a certain time.
    for (const [key, wait] of this.waiting) {
      if ((SERVER_KINDS as ReadonlySet<string>).has(wait.kind) && wait.until <= this.now()) this.waiting.delete(key)
    }
    const actions = planProfitableCranks(state, options).filter((a) => SERVER_KINDS.has(a.kind))
    let jobs = 0
    for (const action of actions) {
      if (LEVER_KINDS.has(action.kind)) continue
      if (jobs >= MAX_JOBS_PER_ROUND || this.stopped) return
      const job = await this.jobFor(action, state, options)
      if (!job) continue
      jobs += 1
      await this.step(action.kind, async () => {
        const done = await this.execute(job)
        // What the list of holders says about this coin is no longer true.
        if (done && action.collects) this.cache.invalidateWithheldMint(action.collects.mint.toBase58())
      })
      if (action.kind === 'recenter_to_floor' || action.kind === 'rebalance_range') this.record.timers[job.key] = this.now()
    }
    await this.step('torosol_harvest', () => this.torosolHarvest(state, options))
    await this.step('nav_wrap_crank_fees', () => this.navWraps(state, options))
    if (this.due('levers', SCHEDULE.leversMs)) {
      this.record.timers.levers = this.now()
      await this.step('fee_levers', () => this.levers(actions.filter((a) => LEVER_KINDS.has(a.kind)), state, options))
    }
  }

  private mintOf(at: PublicKey, state: DiscoveredProtocolState): PublicKey | null {
    return (
      state.launchedLsts.find((l) => l.address.equals(at))?.mint ??
      state.wrapVaults.find((v) => v.address.equals(at))?.wrappedMint ??
      state.managedPairs.find((p) => p.address.equals(at))?.assetMint ??
      null
    )
  }

  private nameOf(at: PublicKey, state: DiscoveredProtocolState): string {
    const mint = this.mintOf(at, state)
    return mint ? short(mint) : 'protocol'
  }

  /** What a planned crank moves, in lamports. */
  private async worthOf(action: PlannedCrankAction, state: DiscoveredProtocolState, options: PlannerOptions): Promise<bigint> {
    if (action.kind === 'recenter_to_floor' || action.kind === 'rebalance_range') {
      const pair = state.managedPairs.find((p) => p.address.equals(action.targetAccount))
      return pair ? this.positionValue(pair.position.toBase58(), state, options) : 0n
    }
    const from = action.collects
    if (!from) return action.harvestableValueLamports ?? 0n
    // A harvest is measured right before it runs: the list of holders it was planned from can be a quarter
    // of an hour old, and what it says may have been collected since.
    const accounts = await this.accounts([from.mint, ...from.withheldIn, ...from.balancesOf])
    const mint = accounts[0] ? buildMintWithheldSummaryFromAccount(from.mint, accounts[0], []) : null
    if (!mint) return 0n
    const fees = from.withheldIn.reduce((sum, address, i) => sum + withheldIn(address, accounts[1 + i]), mint.mintWithheld)
    const balances = accounts.slice(1 + from.withheldIn.length).map((a) => (a && a.data.length >= 72 ? a.data.readBigUInt64LE(64) : 0n))
    return valueAtomsInLamports(balances.reduce((sum, b) => sum + b, fees), from.mint, state, options)
  }

  /** Turns a planned action into something that can be sent by a keeper without token accounts. */
  private async jobFor(
    action: PlannedCrankAction,
    state: DiscoveredProtocolState,
    options: PlannerOptions,
  ): Promise<Job | null> {
    const target = this.nameOf(action.targetAccount, state)
    const key = `${action.kind}:${action.targetAccount.toBase58()}`
    const isRange = action.kind === 'recenter_to_floor' || action.kind === 'rebalance_range'
    if (this.backoff.isWaiting(key, this.now())) return null
    if (isRange && !this.due(key, SCHEDULE.rangeMs)) return null
    const valueLamports = await this.worthOf(action, state, options)
    if (valueLamports < LIMITS.worthwhileLamports) {
      this.noteWait(action.kind, target, `${valueLamports} lamports so far`)
      return null
    }

    let variants = [action.instructions, ...(action.v20FallbackInstructions ? [action.v20FallbackInstructions] : [])]
    const creations: TransactionInstruction[] = []
    const createAta = (owner: PublicKey, mintKey: PublicKey) =>
      createAssociatedTokenAccountIdempotentInstruction(
        this.payer,
        getAssociatedTokenAddressSync(mintKey, owner, true, TOKEN_2022_PROGRAM_ID),
        owner,
        mintKey,
        TOKEN_2022_PROGRAM_ID,
      )

    // Accounts the program expects to exist already.
    const expected: Array<{ owner: PublicKey; mint: PublicKey }> = []
    if (action.kind === 'crank_harvest_and_burn') {
      const lst = state.launchedLsts.find((l) => l.address.equals(action.targetAccount))
      if (lst) expected.push({ owner: lst.address, mint: lst.mint }, { owner: lst.managedPairPda, mint: lst.mint })
    }
    if (action.kind === 'flush_wsol_protocol_fees') expected.push({ owner: action.targetAccount, mint: TOROSOL_MINT })
    const tips = (action.requiredKeeperAtas ?? []).map((need) => ({ need, candidates: tipCandidates(action.kind, need.mint, state) }))
    const lookups = [
      ...expected.map((e) => getAssociatedTokenAddressSync(e.mint, e.owner, true, TOKEN_2022_PROGRAM_ID)),
      ...tips.flatMap((t) => t.candidates),
    ]
    const found = lookups.length > 0 ? await this.accounts(lookups) : []
    const exists = (address: PublicKey) => found.some((a, i) => a !== null && lookups[i]!.equals(address))
    for (const [i, e] of expected.entries()) if (!found[i]) creations.push(createAta(e.owner, e.mint))
    for (const { need, candidates } of tips) {
      const receiver = candidates.find(exists)
      if (receiver) variants = variants.map((v) => replaceAccount(v, need.ata, receiver))
      else creations.push(createAta(this.payer, need.mint))
    }

    if (isRange && action.newTickRange) {
      const pair = state.managedPairs.find((p) => p.address.equals(action.targetAccount))!
      creations.push(...(await this.missingTickArrays(pair, action.newTickRange)))
    }
    return {
      kind: action.kind,
      target,
      key,
      variants: variants.map((v) => [...creations, ...v]),
      extraSigners: action.extraSigners,
      valueLamports,
    }
  }

  private positionValue(position: string, state: DiscoveredProtocolState, options: PlannerOptions): bigint {
    const pos = state.positions?.get(position)
    const wp = pos && state.whirlpools.get(pos.whirlpool.toBase58())
    if (!pos || !wp) return 0n
    const price = Number(wp.sqrtPrice) / 2 ** 64
    const low = 1.0001 ** (pos.tickLowerIndex / 2)
    const high = 1.0001 ** (pos.tickUpperIndex / 2)
    const inside = Math.min(Math.max(price, low), high)
    const liquidity = Number(pos.liquidity)
    const amountA = BigInt(Math.floor(liquidity * (1 / inside - 1 / high)))
    const amountB = BigInt(Math.floor(liquidity * (inside - low)))
    return valueAtomsInLamports(amountA, wp.tokenMintA, state, options) + valueAtomsInLamports(amountB, wp.tokenMintB, state, options)
  }

  /** A recentre needs both tick arrays of the new range to exist. */
  private async missingTickArrays(
    pair: DecodedManagedPair,
    range: { lower: number; upper: number },
  ): Promise<TransactionInstruction[]> {
    const starts = [...new Set([range.lower, range.upper].map((t) => tickArrayStartIndex(t, pair.tickSpacing)))]
    const arrays = await this.accounts(starts.map((s) => deriveWhirlpoolTickArrayPda(pair.whirlpool, s)))
    return starts
      .filter((_, i) => arrays[i] === null)
      .map((startTickIndex) => buildInitializeDynamicTickArrayIx({ whirlpool: pair.whirlpool, funder: this.payer, startTickIndex }))
  }

  /** Collects withheld toroSOL fees into the mint. Only their owner can take them out from there and burn them. */
  private async torosolHarvest(state: DiscoveredProtocolState, options: PlannerOptions): Promise<void> {
    if (!this.due('torosol_scan', SCHEDULE.torosolScanMs)) return
    this.record.timers.torosol_scan = this.now()
    const all = await scanMintWithheldSourceAccounts(this.connection, TOROSOL_MINT)
    const [mint] = await this.accounts([TOROSOL_MINT])
    const summary = mint ? buildMintWithheldSummaryFromAccount(TOROSOL_MINT, mint, all) : null
    const total = (list: typeof all) => list.reduce((sum, s) => sum + s.withheldAmount, 0n)
    this.record.coverage.torosolWithheldAtoms = Number((summary?.mintWithheld ?? 0n) + total(all))
    const sources = all.slice(0, TOROSOL_HARVEST_MAX_SOURCES)
    const value = valueAtomsInLamports(total(sources), TOROSOL_MINT, state, options)
    const tooLittle = sources.length > 0 && value < LIMITS.worthwhileLamports
    this.noteWait('torosol_harvest', 'toroSOL', tooLittle ? `${value} lamports so far` : null)
    if (value < LIMITS.worthwhileLamports) return
    await this.execute({
      kind: 'torosol_harvest',
      target: 'toroSOL',
      key: 'torosol_harvest',
      variants: [[createHarvestWithheldTokensToMintInstruction(TOROSOL_MINT, sources.map((s) => s.address), TOKEN_2022_PROGRAM_ID)]],
      valueLamports: value,
    })
  }

  /** The coins are only kept in memory, so this runs after every start. A failed look is repeated soon. */
  private async readNavRegistry(): Promise<void> {
    if (this.now() < this.nextNavRegistryAt) return
    this.nextNavRegistryAt = this.now() + SCHEDULE.planMs
    for (const entry of await listNavWrapRegistry(this.connection)) {
      const id = entry.address.toBase58()
      if (this.navWrapCoins.has(id)) continue
      const coin = await resolveNavWrapCoin(this.connection, entry)
      if (!coin) continue
      this.navWrapCoins.set(id, coin)
      this.log(`watching ${coin.wrappedMint.toBase58()} under ${short(NAV_WRAP_PROGRAM_ID)}`)
    }
    this.record.coverage.navWrapCoins = this.navWrapCoins.size
    this.nextNavRegistryAt = this.now() + SCHEDULE.navWrapRegistryMs
  }

  private async navWraps(state: DiscoveredProtocolState, options: PlannerOptions): Promise<void> {
    await this.step('nav_registry', () => this.readNavRegistry())
    for (const coin of this.navWrapCoins.values()) {
      const readTimer = `nav_read:${coin.address.toBase58()}`
      if (!this.due(readTimer, SCHEDULE.navWrapFeesMs)) continue
      this.record.timers[readTimer] = this.now()
      const fees = await readNavWrapFees(this.connection, coin)
      if (!fees) continue
      const target = short(coin.wrappedMint)
      const value = valueAtomsInLamports(navWrapBurnValue(fees), coin.unwrappedMint, state, options)
      const tooLittle = fees.pending > 0n && value < LIMITS.worthwhileLamports
      this.noteWait('nav_wrap_crank_fees', target, tooLittle ? `${value} lamports so far` : null)
      if (value < LIMITS.worthwhileLamports) continue
      await this.execute({
        kind: 'nav_wrap_crank_fees',
        target,
        key: `nav_wrap_crank_fees:${coin.address.toBase58()}`,
        variants: [[buildNavWrapCrankFeesIx(coin, fees.sources.map((s) => s.address))]],
        valueLamports: value,
      })
    }
  }

  /**
   * All due levers in as few transactions as possible. One that fails is left out, the others still run.
   * A batch is sent when the fees it moves and the price moves it writes down are worth it together.
   */
  private async levers(actions: PlannedCrankAction[], state: DiscoveredProtocolState, options: PlannerOptions): Promise<void> {
    this.noteWait('fee_levers', 'all', null)
    const items = actions
      .filter((a) => !this.backoff.isWaiting(`${a.kind}:${a.targetAccount.toBase58()}`, this.now()))
      .map((action) => ({
        action,
        key: `${action.kind}:${action.targetAccount.toBase58()}`,
        instructions: action.instructions,
        fallback: action.v20FallbackInstructions,
      }))
    for (const batch of packBatches(this.payer, items, (i) => i.instructions)) {
      let live = batch
      while (live.length > 0 && !this.stopped) {
        const instructions = live.flatMap((i) => i.instructions)
        // The account that shows what a crank did: the coin's record, for a pair its pool.
        const shown = live.map(({ action: { targetAccount: at } }) => state.managedPairs.find((p) => p.address.equals(at))?.whirlpool ?? at)
        const before = await this.accounts(shown)
        const sim = await this.simulate(instructions, shown)
        const index = failedInstructionIndex(sim.err)
        if (sim.err === null) {
          const value = live.reduce((sum, i, at) => sum + this.leverWorth(i.action, before[at]?.data, sim.after[at], state, options), 0n)
          if (value < LIMITS.worthwhileLamports) this.noteWait('fee_levers', 'all', `${live.length} levers, ${value} lamports so far`)
          else await this.execute({ kind: 'fee_levers', target: `${live.length} levers`, key: 'fee_levers', variants: [instructions], valueLamports: value })
          break
        }
        if (index === null) {
          this.fail('fee_levers', 'batch', 'fee_levers', sim)
          break
        }
        let end = 0
        const culprit = live.find((i) => index < (end += i.instructions.length))!
        if (culprit.fallback) {
          live = live.map((i) => (i === culprit ? { ...i, instructions: i.fallback!, fallback: undefined } : i))
        } else {
          this.fail(culprit.action.kind, short(culprit.action.targetAccount), culprit.key, sim)
          live = live.filter((i) => i !== culprit)
        }
      }
    }
  }

  /**
   * What a lever crank is worth: the share of the coin's reserve that the change stands for, so a fee that moves
   * by 0.5% on a reserve of 1 SOL counts as 0.005 SOL. For a pair its position is what counts, and a price
   * average it needs before it can move is worth what the move may cost, a twentieth. The router's and the
   * protocol's levers have no reserve and only go along.
   */
  private leverWorth(
    action: PlannedCrankAction,
    before: Buffer | undefined,
    after: Buffer | null | undefined,
    state: DiscoveredProtocolState,
    options: PlannerOptions,
  ): bigint {
    const mint = this.mintOf(action.targetAccount, state)
    if (!mint || !before || !after) return 0n
    const pair = state.managedPairs.find((p) => p.address.equals(action.targetAccount))
    const base = pair
      ? this.positionValue(pair.position.toBase58(), state, options)
      : valueAtomsInLamports(state.withheldByMint?.get(mint.toBase58())?.supply ?? 0n, mint, state, options)
    return action.warmsAverage ? base / 20n : (base * BigInt(leverShiftBps(action.kind, before, after))) / 10_000n
  }

  // ---------------------------------------------------------------------------
  // Simulating, signing, sending
  // ---------------------------------------------------------------------------

  private async simulate(instructions: TransactionInstruction[], watch: PublicKey[] = []): Promise<Simulation> {
    const message = compileMessageV1({
      feePayer: this.payer,
      recentBlockhash: PublicKey.default.toBase58(),
      instructions,
      config: { computeUnitLimit: MAX_UNITS, ...(this.priorityFeeLamports > 0 ? { priorityFeeLamports: BigInt(this.priorityFeeLamports) } : {}) },
    })
    const answer = await this.pool.call('simulateTransaction', [
      Buffer.from(unsignedTransactionV1(message)).toString('base64'),
      {
        encoding: 'base64',
        commitment: 'confirmed',
        sigVerify: false,
        replaceRecentBlockhash: true,
        accounts: { encoding: 'base64', addresses: [this.payer, ...watch].map((k) => k.toBase58()) },
      },
    ])
    const value = answer?.value
    if (!value || value.err === undefined) throw new RpcUnavailableError('simulateTransaction: incomplete answer')
    const post = value.accounts?.[0]?.lamports
    return {
      err: value.err,
      logs: value.logs ?? [],
      units: Number(value.unitsConsumed ?? 0),
      payerLamports: Number.isSafeInteger(post) ? BigInt(post) : null,
      after: watch.map((_, i) => {
        const data = value.accounts?.[1 + i]?.data?.[0]
        return typeof data === 'string' ? Buffer.from(data, 'base64') : null
      }),
    }
  }

  protected fail(kind: string, target: string, key: string, sim: Pick<Simulation, 'err' | 'logs'>): void {
    const text = explainFailure(sim.err, sim.logs, this.programId, [TOROSOL_STAKE_POOL_PROGRAM])
    const wait = this.backoff.failed(key, this.now())
    noteError(this.record, { kind, target, text }, this.now())
    this.log(`${kind} ${target}: ${text}, next try in ${Math.round(wait / MINUTE)} min`)
  }

  /** What a crank would find when it runs. The simulation command puts pool updates in front that are still due. */
  protected inContext(_job: Job, instructions: TransactionInstruction[]): TransactionInstruction[] {
    return instructions
  }

  protected leftAlone(job: Job, reason: string): void {
    this.log(`${job.kind} ${job.target}: left alone, ${reason}`)
  }

  /** Signature when the transaction is confirmed, `null` when nothing was sent or it failed. */
  protected async execute(job: Job): Promise<string | null> {
    if (this.backoff.isWaiting(job.key, this.now())) return null
    let chosen: { instructions: TransactionInstruction[]; sim: Simulation } | null = null
    let refused: Simulation | null = null
    for (const instructions of job.variants) {
      const sim = await this.simulate(this.inContext(job, instructions))
      if (sim.err === null) {
        chosen = { instructions, sim }
        break
      }
      refused = sim
    }
    if (!chosen) {
      this.fail(job.kind, job.target, job.key, refused!)
      return null
    }
    const { instructions, sim } = chosen
    if (sim.payerLamports === null) {
      this.fail(job.kind, job.target, job.key, { err: 'the simulation did not return the payer', logs: [] })
      return null
    }
    const cost = this.balance > sim.payerLamports ? this.balance - sim.payerLamports : 0n
    const verdict = costVerdict(job.kind, cost, job.valueLamports ?? 0n, BigInt(this.record.daySpentLamports))
    if (verdict) {
      const until = this.now() + SCHEDULE.notWorthItMs
      this.backoff.postpone(job.key, until)
      this.noteWait(job.kind, job.target, verdict, until)
      this.leftAlone(job, verdict)
      return null
    }
    return this.deliver(job, instructions, sim, cost)
  }

  protected async deliver(
    job: Job,
    instructions: TransactionInstruction[],
    sim: Simulation,
    cost: bigint,
  ): Promise<string | null> {
    if (!this.keypair) throw new Error('no key: nothing can be sent')
    if (this.balance - cost < LIMITS.floorLamports / 2n) return null
    const latest = await this.pool.call('getLatestBlockhash', [{ commitment: 'confirmed' }])
    const signed = compileAndSignTransactionV1({
      feePayer: this.keypair,
      recentBlockhash: latest.value.blockhash,
      instructions,
      extraSigners: job.extraSigners,
      config: {
        computeUnitLimit: Math.min(MAX_UNITS, Math.ceil(sim.units * 1.2) + 10_000),
        ...(this.priorityFeeLamports > 0 ? { priorityFeeLamports: BigInt(this.priorityFeeLamports) } : {}),
      },
    })
    const send = (skipPreflight: boolean) =>
      this.pool.broadcast('sendTransaction', [
        signed.signedTxBase64,
        { encoding: 'base64', skipPreflight, preflightCommitment: 'confirmed', maxRetries: 0 },
      ])
    const first = await send(false)
    if (first.accepted === 0) {
      const text = first.error instanceof RpcError ? first.error.message : (first.error?.message ?? 'no node took it')
      // The node has not seen the blockhash yet. Nothing is wrong with the crank: try again next round.
      if (/blockhash not found/i.test(text)) return null
      this.fail(job.kind, job.target, job.key, { err: text, logs: [] })
      return null
    }
    const outcome = await this.confirm(signed.signatureBase58, Number(latest.value.lastValidBlockHeight), () => send(true))
    if (outcome === 'expired') {
      // Nothing was paid. A small extra fee for the next tries, until one lands.
      this.priorityFeeLamports = Math.min(20_000, Math.max(2_000, this.priorityFeeLamports * 2))
      noteError(this.record, { kind: job.kind, target: job.target, text: 'did not land in time' }, this.now())
      this.log(`${job.kind} ${job.target}: did not land in time, next try pays ${this.priorityFeeLamports} lamports more`)
      return null
    }
    const after = await this.accounts([this.payer]).catch(() => null)
    // A top-up that arrives meanwhile must not count as a negative cost.
    const left = after?.[0] ? BigInt(after[0].lamports) : this.balance - cost
    const paid = left < this.balance ? this.balance - left : cost
    this.balance = left
    this.record.balanceLamports = Number(this.balance)
    noteCrank(this.record, { kind: job.kind, target: job.target, signature: signed.signatureBase58, costLamports: paid }, this.now())
    this.persist()
    if (outcome !== null) {
      this.fail(job.kind, job.target, job.key, { err: outcome, logs: [] })
      return null
    }
    this.priorityFeeLamports = Math.floor(this.priorityFeeLamports / 2) < 2_000 ? 0 : Math.floor(this.priorityFeeLamports / 2)
    this.backoff.clear(job.key)
    this.noteWait(job.kind, job.target, null)
    this.log(`${job.kind} ${job.target}: done, ${paid} lamports, ${signed.signatureBase58}`)
    return signed.signatureBase58
  }

  /** `null` when it worked, the error when it failed on chain, 'expired' when it can no longer land. */
  private async confirm(signature: string, lastValidBlockHeight: number, resend: () => Promise<unknown>): Promise<unknown> {
    for (let turn = 1; ; turn += 1) {
      await this.sleep(2 * SECOND)
      try {
        const status = (await this.pool.call('getSignatureStatuses', [[signature]])).value[0]
        const settled = status?.confirmationStatus === 'confirmed' || status?.confirmationStatus === 'finalized'
        // From here on only nodes that know this transaction may say what is left to collect.
        if (settled && status.slot > 0) this.pool.notBefore(status.slot)
        if (status?.err) return status.err
        if (settled) return null
        if (turn % 3 === 0) {
          const height = Number(await this.pool.call('getBlockHeight', [{ commitment: 'confirmed' }]))
          if (height > lastValidBlockHeight) {
            // One last look: it may have landed in the final blocks.
            const late = (await this.pool.call('getSignatureStatuses', [[signature]])).value[0]
            if (late?.slot > 0) this.pool.notBefore(late.slot)
            return late ? (late.err ?? null) : 'expired'
          }
          await resend()
        }
      } catch (error) {
        // A node that rests for a while says nothing about the transaction. Three minutes are well past its life.
        if (turn > 90) return 'expired'
        void error
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Small helpers
  // ---------------------------------------------------------------------------

  /** What the status command lists as waiting. `null` takes the entry away. */
  private noteWait(kind: string, target: string, text: string | null, until = 0): void {
    if (text === null) this.waiting.delete(`${kind}:${target}`)
    else this.waiting.set(`${kind}:${target}`, { kind, target, text, until })
  }

  private due(timer: string, everyMs: number): boolean {
    return this.now() - (this.record.timers[timer] ?? 0) >= everyMs
  }

  private noteRarely(key: string, everyMs: number, line: string): void {
    if (this.now() - (this.lastNote.get(key) ?? -Infinity) < everyMs) return
    this.lastNote.set(key, this.now())
    this.log(line)
  }

  private notePools(probe: Probe): void {
    this.record.pools = probe.pools.map((p) => {
      const pool = p.view.address.toBase58()
      const known = this.record.pools.find((e) => e.pool === pool)
      const epoch = Number(p.view.lastUpdateEpoch)
      return known?.at !== undefined && known.epoch === epoch
        ? { ...known, name: p.name }
        : { name: p.name, pool, epoch, ...(known?.at !== undefined && known.epoch > epoch ? known : {}) }
    })
  }

  private persist(): void {
    this.record.updatedAt = this.now()
    this.record.waiting = [...this.waiting.values()].map(({ kind, target, text }) => ({ kind, target, text }))
    this.record.rpc = this.pool.health()
    try {
      this.save(this.record)
    } catch (error) {
      this.noteRarely('save', HOUR, `could not write the status file: ${error instanceof Error ? error.message : String(error)}`)
    }
  }
}

// =============================================================================
// Simulation: the same rounds, but nothing is ever signed or sent
// =============================================================================

export interface SimulatedCrank {
  kind: string
  target: string
  units: number
  costLamports: number
  valueLamports?: number
  text: string
}

/** Runs every step with a funded public address as payer and reports what the network would say. */
export class KeeperSimulation extends KeeperServer {
  readonly results: SimulatedCrank[] = []

  protected override inContext(job: Job, instructions: TransactionInstruction[]): TransactionInstruction[] {
    if (job.kind === 'epoch_update' || job.kind === 'fee_levers') return instructions
    const touched = new Set(instructions.flatMap((ix) => ix.keys.map((k) => k.pubkey.toBase58())))
    const updates = this.duePools
      .filter((p) => touched.has(p.view.address.toBase58()))
      .flatMap((p) => planPoolEpochUpdate(p.view, p.validators, this.networkEpoch).flat())
    return [...updates, ...instructions]
  }

  protected override async deliver(job: Job, _: TransactionInstruction[], sim: Simulation, cost: bigint): Promise<string | null> {
    this.note(job.kind, job.target, 'would be sent', sim.units, cost, job.valueLamports)
    return 'simulated'
  }

  protected override leftAlone(job: Job, reason: string): void {
    this.note(job.kind, job.target, `left alone, ${reason}`, 0, 0n, job.valueLamports)
  }

  protected override fail(kind: string, target: string, key: string, sim: Pick<Simulation, 'err' | 'logs'>): void {
    super.fail(kind, target, key, sim)
    this.note(kind, target, `refused: ${this.record.errors.at(-1)?.text ?? 'unknown'}`, 0, 0n)
  }

  private note(kind: string, target: string, text: string, units: number, cost: bigint, value?: bigint): void {
    this.results.push({ kind, target, text, units, costLamports: Number(cost), valueLamports: value === undefined ? undefined : Number(value) })
  }
}

// =============================================================================
// Files
// =============================================================================

/** The stored record of `keeper`, or of whoever wrote it when `keeper` is empty. */
export function readRecord(file: string, keeper: string): KeeperRecord {
  try {
    const parsed = JSON.parse(fs.readFileSync(file, 'utf8')) as KeeperRecord
    if (parsed.version === 1 && (keeper === '' || parsed.keeper === keeper)) return { ...emptyRecord(keeper), ...parsed }
  } catch {
    // First start, or a damaged file: begin with an empty record.
  }
  return emptyRecord(keeper)
}

export function writeRecord(file: string, record: KeeperRecord): void {
  const temporary = `${file}.tmp`
  fs.writeFileSync(temporary, `${JSON.stringify(record, null, 1)}\n`, { mode: 0o644 })
  fs.renameSync(temporary, file)
}

/** Makes a new key file that only its owner can read. Refuses to touch an existing one. Returns the address. */
export function createKeyFile(file: string): string {
  const keypair = Keypair.generate()
  fs.mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 })
  fs.writeFileSync(file, JSON.stringify([...keypair.secretKey]), { flag: 'wx', mode: 0o600 })
  return keypair.publicKey.toBase58()
}
