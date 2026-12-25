// =============================================================================
// Several RPC nodes behind one door
//
// Requests go to the first node that is fit for them. A node that refuses, lags or
// times out rests for a while and the next one takes over. Few requests run at once,
// with a little space between them, so that public nodes stay usable.
// =============================================================================

export interface RpcEndpoint {
  url: string
  /** Smallest gap between two requests to this node. */
  minSpacingMs?: number
}

export interface RpcPoolOptions {
  endpoints: RpcEndpoint[]
  timeoutMs?: number
  /** How long a request may wait for a resting node when no other one can serve it. */
  patienceMs?: number
  maxConcurrent?: number
  fetchImpl?: (url: string, init: { method: string; headers: Record<string, string>; body: string; signal: AbortSignal }) => Promise<Response>
  now?: () => number
  sleep?: (ms: number) => Promise<void>
  /** One line per node that starts to rest. Never contains a path or query: those can hold a key. */
  log?: (line: string) => void
}

export class RpcError extends Error {
  constructor(
    message: string,
    readonly code: number,
    readonly data?: unknown,
  ) {
    super(message)
  }
}

/** Every node is resting or refused. The caller tries again in its next round. */
export class RpcUnavailableError extends Error {}

/** Answers that say something about the node, not about the request. */
const NODE_FAULT_CODES = new Set([-32004, -32005, -32007, -32009, -32010, -32014, -32016, -32601, -32603, -32429])
const LASTING_FAULT_CODES = new Set([-32010, -32601])
/** A node that cannot read version 1 transactions says so with an ordinary parameter error. */
const CANNOT_READ_TRANSACTION = /deseriali[sz]e|unsupported transaction version/i

const HOUR = 3_600_000
const MAX_SLOT_LAG = 150

interface NodeState {
  endpoint: RpcEndpoint
  label: string
  restUntil: number
  methodRestUntil: Map<string, number>
  failures: number
  failedAt: number
  nextFreeAt: number
  slot: number
  ok: number
  failed: number
  lastFault: string | null
}

export function endpointLabel(url: string): string {
  try {
    return new URL(url).host
  } catch {
    return 'invalid-url'
  }
}

export class RpcPool {
  private readonly nodes: NodeState[]
  private readonly timeoutMs: number
  private readonly patienceMs: number
  private readonly maxConcurrent: number
  private readonly fetchImpl: NonNullable<RpcPoolOptions['fetchImpl']>
  private readonly now: () => number
  private readonly sleep: (ms: number) => Promise<void>
  private readonly log: (line: string) => void
  private running = 0
  private readonly waiting: Array<() => void> = []
  private highestSlot = 0
  private oldestUsefulSlot = 0
  private nextId = 1

  constructor(options: RpcPoolOptions) {
    if (options.endpoints.length === 0) throw new Error('RpcPool needs at least one endpoint')
    this.nodes = options.endpoints.map((endpoint) => ({
      endpoint,
      label: endpointLabel(endpoint.url),
      restUntil: 0,
      methodRestUntil: new Map(),
      failures: 0,
      failedAt: -1,
      nextFreeAt: 0,
      slot: 0,
      ok: 0,
      failed: 0,
      lastFault: null,
    }))
    this.timeoutMs = options.timeoutMs ?? 12_000
    this.patienceMs = options.patienceMs ?? 45_000
    this.maxConcurrent = options.maxConcurrent ?? 2
    this.fetchImpl = options.fetchImpl ?? ((url, init) => fetch(url, init))
    this.now = options.now ?? Date.now
    this.sleep = options.sleep ?? ((ms) => new Promise((resolve) => setTimeout(resolve, ms)))
    this.log = options.log ?? (() => {})
  }

  /** Result of `method` from the first node that can serve it. Errors about the request itself are thrown as `RpcError`. */
  async call<T = any>(method: string, params: unknown[] = []): Promise<T> {
    const giveUpAt = this.now() + this.patienceMs
    const faults = new Map<string, string>()
    for (;;) {
      for (const node of this.nodes) {
        if (!this.isFit(node, method)) continue
        const answer = await this.ask(node, method, params)
        if (answer.kind === 'result') return answer.value as T
        if (answer.kind === 'request-error') throw answer.error
        faults.set(node.label, answer.reason)
      }
      const backAt = Math.min(...this.nodes.map((n) => Math.max(n.restUntil, n.methodRestUntil.get(method) ?? 0)))
      if (backAt > giveUpAt) {
        const reasons = [...faults].map(([label, reason]) => `${label}: ${reason}`)
        throw new RpcUnavailableError(`${method}: ${reasons.length > 0 ? reasons.join('; ') : 'every node is resting'}`)
      }
      await this.sleep(Math.max(50, backAt - this.now()))
    }
  }

  /** Sends the same request to every fit node. For signed transactions: more nodes, better odds to land. */
  async broadcast(method: string, params: unknown[]): Promise<{ accepted: number; error: Error | null }> {
    const fit = this.nodes.filter((node) => this.isFit(node, method))
    const answers = await Promise.all(fit.map((node) => this.ask(node, method, params)))
    const accepted = answers.filter((a) => a.kind === 'result').length
    const refused = answers.find((a) => a.kind === 'request-error')
    const error =
      accepted > 0
        ? null
        : refused?.kind === 'request-error'
          ? refused.error
          : new RpcUnavailableError(`${method}: no node took it`)
    return { accepted, error }
  }

  /** Drop-in `fetch` for the web3.js `Connection`. */
  readonly fetch = async (_input: unknown, init?: { body?: unknown }): Promise<Response> => {
    const request = JSON.parse(String(init?.body ?? '{}')) as { id?: unknown; method?: string; params?: unknown[] }
    if (typeof request.method !== 'string') throw new Error('RpcPool.fetch takes single JSON-RPC requests only')
    const reply = (body: object) =>
      new Response(JSON.stringify({ jsonrpc: '2.0', id: request.id ?? null, ...body }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    try {
      return reply({ result: await this.call(request.method, request.params ?? []) })
    } catch (error) {
      if (error instanceof RpcError) {
        return reply({ error: { code: error.code, message: error.message, data: error.data } })
      }
      throw error
    }
  }

  health(): Array<{ node: string; state: 'ok' | 'resting'; ok: number; failed: number; lastFault: string | null }> {
    const now = this.now()
    return this.nodes.map((n) => ({
      node: n.label,
      state: n.restUntil > now ? 'resting' : 'ok',
      ok: n.ok,
      failed: n.failed,
      lastFault: n.lastFault,
    }))
  }

  private isFit(node: NodeState, method: string): boolean {
    const now = this.now()
    return node.restUntil <= now && (node.methodRestUntil.get(method) ?? 0) <= now
  }

  private async ask(
    node: NodeState,
    method: string,
    params: unknown[],
  ): Promise<
    { kind: 'result'; value: unknown } | { kind: 'request-error'; error: RpcError } | { kind: 'fault'; reason: string }
  > {
    await this.enter(node)
    const startedAt = this.now()
    // Requests that were under way together are one failure, not several.
    const sameBurst = () => node.failedAt >= startedAt
    const fault = (reason: string, restMs: number, scope: 'node' | 'method') => {
      node.failed += 1
      node.lastFault = `${method}: ${reason}`
      const until = this.now() + restMs
      if (scope === 'node') node.restUntil = Math.max(node.restUntil, until)
      else node.methodRestUntil.set(method, until)
      if (!sameBurst()) this.log(`rpc ${node.label} ${method}: ${reason}, rests ${Math.round(restMs / 1000)} s`)
      node.failedAt = this.now()
      return { kind: 'fault' as const, reason }
    }
    const growing = (firstMs: number, maxMs: number) => {
      if (node.failures === 0 || !sameBurst()) node.failures += 1
      return Math.min(maxMs, firstMs * 2 ** Math.min(10, node.failures - 1))
    }
    try {
      let status: number
      let text: string
      try {
        const response = await this.fetchImpl(node.endpoint.url, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ jsonrpc: '2.0', id: this.nextId++, method, params }),
          signal: AbortSignal.timeout(this.timeoutMs),
        })
        status = response.status
        text = await response.text()
      } catch (error) {
        const timedOut = error instanceof Error && error.name === 'TimeoutError'
        return fault(timedOut ? 'no answer in time' : 'not reachable', growing(5_000, 300_000), 'node')
      }
      if (status === 429) return fault('too many requests', growing(10_000, 120_000), 'method')
      if (status === 401 || status === 402 || status === 403 || status === 404 || status === 405) {
        return fault(`HTTP ${status}`, HOUR, 'method')
      }
      let body: { result?: unknown; error?: { code?: number; message?: string; data?: unknown } }
      try {
        body = JSON.parse(text)
      } catch {
        return fault(`HTTP ${status} without JSON`, growing(5_000, 300_000), 'node')
      }
      if (body.error) {
        const code = Number(body.error.code ?? 0)
        const message = String(body.error.message ?? 'unknown error')
        if (code === 429 || /too many requests|rate limit/i.test(message)) {
          return fault('too many requests', growing(10_000, 120_000), 'method')
        }
        if (CANNOT_READ_TRANSACTION.test(message)) return fault('cannot read this transaction version', HOUR, 'method')
        if (NODE_FAULT_CODES.has(code)) {
          return fault(`node error ${code}`, LASTING_FAULT_CODES.has(code) ? HOUR : growing(10_000, 300_000), 'method')
        }
        if (status < 500) {
          node.ok += 1
          return { kind: 'request-error', error: new RpcError(message.slice(0, 300), code, body.error.data) }
        }
      }
      if (status >= 400 || !('result' in body)) return fault(`HTTP ${status}`, growing(5_000, 300_000), 'node')

      const slot = Number((body.result as { context?: { slot?: number } } | null)?.context?.slot ?? 0)
      if (slot > 0) {
        node.slot = slot
        if (this.highestSlot - slot > MAX_SLOT_LAG) {
          return fault(`${this.highestSlot - slot} slots behind`, 120_000, 'node')
        }
        this.highestSlot = Math.max(this.highestSlot, slot)
        if (slot < this.oldestUsefulSlot) {
          return fault(`does not know our last transaction yet (${this.oldestUsefulSlot - slot} slots)`, growing(2_000, 30_000), 'node')
        }
      }
      node.ok += 1
      node.failures = 0
      return { kind: 'result', value: body.result }
    } finally {
      this.leave()
    }
  }

  /**
   * From now on only answers from this slot or later count. Called with the slot of every transaction that
   * landed: a node that is a few blocks behind would still show the fees that were just collected.
   */
  notBefore(slot: number): void {
    this.oldestUsefulSlot = Math.max(this.oldestUsefulSlot, Math.min(slot, this.highestSlot))
  }

  /** Rests the first node in line. The caller knows its answers are no good, e.g. because its clock stands still. */
  restFirst(reason: string, restMs: number): void {
    const node = this.nodes.find((n) => n.restUntil <= this.now())
    if (!node) return
    node.restUntil = this.now() + restMs
    node.lastFault = reason
    this.log(`rpc ${node.label}: ${reason}, rests ${Math.round(restMs / 1000)} s`)
  }

  private async enter(node: NodeState): Promise<void> {
    if (this.running >= this.maxConcurrent) await new Promise<void>((resolve) => this.waiting.push(resolve))
    else this.running += 1
    const now = this.now()
    const startAt = Math.max(now, node.nextFreeAt)
    node.nextFreeAt = startAt + (node.endpoint.minSpacingMs ?? 250)
    if (startAt > now) await this.sleep(startAt - now)
  }

  private leave(): void {
    const next = this.waiting.shift()
    if (next) next()
    else this.running -= 1
  }
}
