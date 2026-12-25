import { PublicKey, SYSVAR_CLOCK_PUBKEY } from '@solana/web3.js'
import { getAssociatedTokenAddressSync } from '@solana/spl-token'
import { TOKEN_2022_PROGRAM_ID, TOROSOL_MINT } from '../src/constants.js'
import { NAV_WRAP_PROGRAM_ID, NAV_WRAP_REGISTRY_SIZE, deriveNavWrapAuthority, deriveNavWrapRegistry } from '../src/nav_wrap.js'
import { RpcError, RpcUnavailableError } from '../src/rpc_pool.js'
import { SYSVAR_EPOCH_REWARDS_PUBKEY } from '../src/stake_pool.js'
import { inspectTransactionV1Wire } from '../src/txv1.js'
import launch from './fixtures/launched_lst.json'
import fixture from './fixtures/torosol_pool.json'

export interface FakeTransaction {
  payer: string
  signature: string
  signed: boolean
  /** Program, first data byte and accounts of every instruction. */
  steps: Array<{ program: string; kind: number; accounts: string[] }>
  kinds: number[]
  hasPriorityFee: boolean
}

export function readTransaction(base64: string): FakeTransaction {
  const wire = Buffer.from(base64, 'base64')
  const head = inspectTransactionV1Wire(wire)
  const addresses = Array.from({ length: head.numAddresses }, (_, i) => new PublicKey(wire.subarray(42 + 32 * i, 74 + 32 * i)).toBase58())
  let at = 42 + 32 * head.numAddresses
  const hasPriorityFee = (head.configMask & 3) !== 0
  at += (hasPriorityFee ? 8 : 0) + (head.configMask & 4 ? 4 : 0) + (head.configMask & 8 ? 4 : 0) + (head.configMask & 16 ? 4 : 0)
  const heads = Array.from({ length: head.numInstructions }, (_, i) => ({
    program: addresses[wire[at + 4 * i]!]!,
    accounts: wire[at + 4 * i + 1]!,
    data: wire.readUInt16LE(at + 4 * i + 2),
  }))
  at += 4 * heads.length
  const steps = heads.map((h) => {
    const kind = wire[at + h.accounts] ?? -1
    const accounts = [...wire.subarray(at, at + h.accounts)].map((i) => addresses[i]!)
    at += h.accounts + h.data
    return { program: h.program, kind, accounts }
  })
  const signed = wire.subarray(wire.length - 64 * head.numSigners).some((b) => b !== 0)
  return { payer: head.feePayer, signature: head.firstSignature, signed, steps, kinds: steps.map((s) => s.kind), hasPriorityFee }
}

/** The toroSOL pool as read from mainnet, one keeper, and nothing else. Stands in for the node pool. */
export class FakeChain {
  epoch = 1124n
  slot = 485_900_000
  height = 1_000
  time = Date.parse('2026-12-25T18:00:00Z')
  rewardsActive = false
  clockLagSeconds = 0
  /** What a simulated transaction runs into, `null` when it works. */
  refuse: (tx: FakeTransaction) => { err: unknown; logs?: string[] } | null = () => null
  cost: (tx: FakeTransaction) => number = () => 5_000
  lands = true
  /** Runs when a transaction lands, before the keeper looks at its balance again. */
  onLanding: () => void = () => {}
  offline = new Set<string>()
  launched = false
  /** What the accounts look like after a simulated transaction, where it changes them. */
  after: (tx: FakeTransaction) => Record<string, Buffer> = () => ({})
  /** The nodes answer for the block of the last transaction or later. */
  notBeforeSlot = 0
  /** Coins of the second wrap program: registry account and the wrapped mint. */
  readonly navCoins: Array<{ registry: PublicKey; mint: PublicKey; feeAccount: PublicKey; authority: PublicKey }> = []
  readonly simulated: FakeTransaction[] = []
  readonly sent: FakeTransaction[] = []
  readonly rested: string[] = []
  readonly lines: string[] = []
  private readonly landed = new Map<string, number>()
  private readonly holders = new Set<string>()
  private oldLists = new Map<string, unknown>()
  private readonly accounts = new Map<string, { owner: string; lamports: number; data: Buffer }>()

  constructor(readonly keeper: PublicKey, balance: number) {
    this.put(keeper, '11111111111111111111111111111111', Buffer.alloc(0), balance)
    this.put(new PublicKey(fixture.pool), fixture.program, Buffer.from(fixture.poolData, 'base64'))
    this.put(new PublicKey(fixture.validatorList), fixture.program, Buffer.from(fixture.listData, 'base64'))
    this.put(TOROSOL_MINT, TOKEN_2022_PROGRAM_ID.toBase58(), Buffer.alloc(82))
    this.mintSupply = this.poolSupply
  }

  put(key: PublicKey, owner: string, data: Buffer, lamports = 1_000_000): void {
    this.accounts.set(key.toBase58(), { owner, data, lamports })
  }

  /** Somebody launches an LST on the live program (accounts of a real one). */
  launch(): PublicKey {
    this.launched = true
    this.put(new PublicKey(launch.launch), launch.program, Buffer.from(launch.launchData, 'base64'))
    this.put(new PublicKey(launch.pool), launch.poolProgram, Buffer.from(launch.poolData, 'base64'))
    this.put(new PublicKey(launch.validatorList), launch.poolProgram, Buffer.from(launch.listData, 'base64'))
    this.put(new PublicKey(launch.mint), TOKEN_2022_PROGRAM_ID.toBase58(), Buffer.from(launch.mintData, 'base64'))
    return new PublicKey(launch.pool)
  }

  /** A token account in which transfer fees wait. */
  holder(mint: PublicKey, withheld: bigint): PublicKey {
    const address = new PublicKey(Buffer.alloc(32, 40 + this.holders.size))
    const data = Buffer.alloc(178)
    mint.toBuffer().copy(data, 0)
    data[108] = 1
    data[165] = 2
    data.writeUInt16LE(2, 166)
    data.writeUInt16LE(8, 168)
    this.put(address, TOKEN_2022_PROGRAM_ID.toBase58(), data)
    this.holders.add(address.toBase58())
    this.withhold(address, withheld)
    return address
  }

  /** From now on lists of holders show the amounts of this moment, as from a node that lags behind. */
  freezeLists(): void {
    this.oldLists = new Map([...this.holders].map((h) => [h, this.read(h)]))
  }

  /** A transfer to this account pays its toll. */
  withhold(holder: PublicKey, atoms: bigint): void {
    const { data } = this.accounts.get(holder.toBase58())!
    data.writeBigUInt64LE(data.readBigUInt64LE(170) + atoms, 170)
  }

  data(key: PublicKey | string): Buffer {
    return this.accounts.get(String(key))!.data
  }

  /** Somebody wraps a new coin with the second wrap program. */
  wrapCoin(mint: PublicKey): PublicKey {
    const [authority, bump] = deriveNavWrapAuthority(mint)
    const registry = deriveNavWrapRegistry(mint)
    const escrow = new PublicKey(Buffer.alloc(32, 7))
    const entry = Buffer.alloc(NAV_WRAP_REGISTRY_SIZE)
    escrow.toBuffer().copy(entry, 32)
    entry[128] = bump
    this.put(registry, NAV_WRAP_PROGRAM_ID.toBase58(), entry)
    const escrowData = Buffer.alloc(165)
    authority.toBuffer().copy(escrowData, 32)
    this.put(escrow, TOKEN_2022_PROGRAM_ID.toBase58(), escrowData)
    this.navCoins.push({ registry, mint, authority, feeAccount: getAssociatedTokenAddressSync(mint, authority, true, TOKEN_2022_PROGRAM_ID) })
    return mint
  }

  get balance(): number {
    return this.accounts.get(this.keeper.toBase58())!.lamports
  }
  set balance(lamports: number) {
    this.accounts.get(this.keeper.toBase58())!.lamports = lamports
  }
  get poolSupply(): bigint {
    return this.accounts.get(fixture.pool)!.data.readBigUInt64LE(266)
  }
  get poolEpoch(): bigint {
    return this.accounts.get(fixture.pool)!.data.readBigUInt64LE(274)
  }
  set poolEpoch(epoch: bigint) {
    this.accounts.get(fixture.pool)!.data.writeBigUInt64LE(epoch, 274)
  }
  set mintSupply(atoms: bigint) {
    this.accounts.get(TOROSOL_MINT.toBase58())!.data.writeBigUInt64LE(atoms, 36)
  }
  get mintSupply(): bigint {
    return this.accounts.get(TOROSOL_MINT.toBase58())!.data.readBigUInt64LE(36)
  }

  readonly now = () => this.time
  readonly sleep = async (ms: number) => {
    this.time += ms
    this.height += Math.ceil(ms / 400)
  }
  readonly log = (line: string) => void this.lines.push(line)

  // The node pool's side ------------------------------------------------------

  readonly call = async (method: string, params: any[] = []): Promise<any> => {
    if (this.offline.has(method)) throw new RpcUnavailableError(`${method}: every node is resting`)
    const context = { slot: this.slot }
    switch (method) {
      case 'getMultipleAccounts':
        return { context, value: params[0].map((key: string) => this.read(key)) }
      case 'getAccountInfo':
        return { context, value: this.read(params[0]) }
      case 'getProgramAccounts':
        if (params[0] === NAV_WRAP_PROGRAM_ID.toBase58()) return this.navCoins.map((c) => ({ pubkey: c.registry.toBase58(), account: this.read(c.registry.toBase58()) }))
        if (params[0] === TOKEN_2022_PROGRAM_ID.toBase58()) {
          const mint = params[1]?.filters?.find((f: any) => f.memcmp?.offset === 0)?.memcmp.bytes
          if (mint) {
            return [...this.holders]
              .filter((h) => new PublicKey(this.data(h).subarray(0, 32)).toBase58() === mint)
              .map((h) => ({ pubkey: h, account: this.oldLists.get(h) ?? this.read(h) }))
          }
          const owner = params[1]?.filters?.find((f: any) => f.memcmp?.offset === 32)?.memcmp.bytes
          return this.navCoins
            .filter((c) => c.authority.toBase58() === owner)
            .map((c) => ({ pubkey: c.feeAccount.toBase58(), account: { owner: params[0], lamports: 1, data: [c.mint.toBuffer().toString('base64'), 'base64'], executable: false, rentEpoch: 0 } }))
        }
        return this.launched && params[0] === launch.program ? [{ pubkey: launch.launch, account: this.read(launch.launch) }] : []
      case 'getTokenAccountsByOwner':
        return { context, value: [] }
      case 'getMinimumBalanceForRentExemption':
        return 329_600
      case 'getEpochInfo':
        return { epoch: Number(this.epoch), absoluteSlot: this.slot, blockHeight: this.height, slotIndex: 1, slotsInEpoch: 432_000, transactionCount: 1 }
      case 'getBlockHeight':
        return this.height
      case 'getLatestBlockhash':
        return { context, value: { blockhash: this.blockhash(), lastValidBlockHeight: this.height + 150 } }
      case 'getSignatureStatuses':
        return { context, value: params[0].map((s: string) => (this.landed.has(s) ? { slot: this.landed.get(s), err: null, confirmationStatus: 'confirmed' } : null)) }
      case 'simulateTransaction': {
        const tx = readTransaction(params[0])
        this.simulated.push(tx)
        const refusal = this.refuse(tx)
        const changed = refusal ? {} : this.after(tx)
        return {
          context,
          value: {
            err: refusal?.err ?? null,
            logs: refusal?.logs ?? [],
            unitsConsumed: 40_000,
            accounts: params[1].accounts.addresses.map((key: string) => {
              if (key === this.keeper.toBase58()) return { lamports: refusal ? this.balance : this.balance - this.cost(tx), owner: '', data: ['', 'base64'] }
              const now = this.read(key)
              return now && changed[key] ? { ...now, data: [changed[key]!.toString('base64'), 'base64'] } : now
            }),
          },
        }
      }
      default:
        throw new RpcError(`unexpected ${method}`, -32000)
    }
  }

  readonly broadcast = async (_method: string, params: unknown[]): Promise<{ accepted: number; error: Error | null }> => {
    const tx = readTransaction(String(params[0]))
    if (this.sent.some((s) => s.signature === tx.signature)) return { accepted: 1, error: null }
    this.sent.push(tx)
    if (this.lands) {
      this.slot += 3
      this.landed.set(tx.signature, this.slot)
      this.balance -= this.cost(tx)
      for (const [key, data] of Object.entries(this.after(tx))) data.copy(this.data(key))
      for (const step of tx.steps.filter((s) => s.program === launch.program && s.kind === 2)) {
        for (const key of step.accounts.filter((a) => this.holders.has(a))) this.data(key).writeBigUInt64LE(0n, 170)
      }
      if (tx.steps.some((s) => s.program === fixture.program && s.kind === 7)) {
        const pool = this.accounts.get(fixture.pool)!.data
        pool.writeBigUInt64LE(this.epoch, 274)
        pool.writeBigUInt64LE(this.mintSupply, 266)
      }
      if (tx.steps.some((s) => s.program === launch.program && s.kind === 50)) {
        this.accounts.get(launch.pool)!.data.writeBigUInt64LE(this.epoch, 274)
      }
      this.onLanding()
    }
    return { accepted: 1, error: null }
  }

  readonly fetch = async (_input: unknown, init?: { body?: unknown }): Promise<Response> => {
    const { id, method, params } = JSON.parse(String(init?.body))
    return new Response(JSON.stringify({ jsonrpc: '2.0', id, result: await this.call(method, params) }))
  }

  readonly notBefore = (slot: number) => void (this.notBeforeSlot = Math.max(this.notBeforeSlot, slot))
  readonly health = () => []
  readonly restFirst = (reason: string) => void this.rested.push(reason)

  /** A new one with every block, so that the same instructions give a new signature. */
  private blockhash(): string {
    const bytes = Buffer.alloc(32, 1)
    bytes.writeUInt32LE(this.height, 0)
    return new PublicKey(bytes).toBase58()
  }

  private read(key: string) {
    if (key === SYSVAR_CLOCK_PUBKEY.toBase58()) {
      const data = Buffer.alloc(40)
      data.writeBigUInt64LE(BigInt(this.slot), 0)
      data.writeBigUInt64LE(this.epoch, 16)
      data.writeBigInt64LE(BigInt(Math.floor(this.time / 1000) - this.clockLagSeconds), 32)
      return { owner: 'Sysvar1111111111111111111111111111111111111', lamports: 1, data: [data.toString('base64'), 'base64'], executable: false, rentEpoch: 0 }
    }
    if (key === SYSVAR_EPOCH_REWARDS_PUBKEY.toBase58()) {
      const data = Buffer.alloc(81)
      data[80] = this.rewardsActive ? 1 : 0
      return { owner: 'Sysvar1111111111111111111111111111111111111', lamports: 1, data: [data.toString('base64'), 'base64'], executable: false, rentEpoch: 0 }
    }
    const a = this.accounts.get(key)
    return a ? { owner: a.owner, lamports: a.lamports, data: [a.data.toString('base64'), 'base64'], executable: false, rentEpoch: 0 } : null
  }
}
