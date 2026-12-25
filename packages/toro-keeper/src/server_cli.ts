import { PublicKey } from '@solana/web3.js'
import { fetchMarketPrices } from './prices.js'
import { RpcPool } from './rpc_pool.js'
import { loadKeeperKeypair } from './runner.js'
import { KeeperServer, KeeperSimulation, createKeyFile, readRecord, writeRecord } from './server.js'
import { formatStatus } from './server_rules.js'

export const SERVER_COMMANDS = ['serve', 'simulate', 'status', 'keygen'] as const
export type ServerCommand = (typeof SERVER_COMMANDS)[number]

const DEFAULT_RPC_URLS = ['https://api.mainnet-beta.solana.com', 'https://solana-rpc.publicnode.com']
const DEFAULT_DIRECTORY = '/var/lib/toro-keeper'

export interface ServerCliOptions {
  keypair: string
  record: string
  payer?: string
  rpcUrls: string[]
}

/** RPC addresses can hold a key, so they come from the environment and never from the command line. */
export function parseServerArgs(args: string[], env: Record<string, string | undefined>): ServerCliOptions {
  const directory = env.STATE_DIRECTORY ?? DEFAULT_DIRECTORY
  const options: ServerCliOptions = {
    keypair: `${directory}/keeper.json`,
    record: `${directory}/status.json`,
    rpcUrls: (env.TORO_KEEPER_RPC_URLS ?? DEFAULT_RPC_URLS.join(','))
      .split(',')
      .map((url) => url.trim())
      .filter(Boolean),
  }
  for (let i = 0; i < args.length; i += 2) {
    const value = args[i + 1]
    if (value === undefined) throw new Error(`${args[i]} needs a value`)
    if (args[i] === '--keypair') options.keypair = value
    else if (args[i] === '--record') options.record = value
    else if (args[i] === '--payer') options.payer = value
    else throw new Error(`unknown option ${args[i]}`)
  }
  return options
}

const fetchSolUsd = async (): Promise<number | null> => (await fetchMarketPrices()).solUsd ?? null

function openPool(rpcUrls: string[], log: (line: string) => void): RpcPool {
  return new RpcPool({
    endpoints: rpcUrls.map((url) => ({ url, minSpacingMs: /^https?:\/\/(127\.0\.0\.1|localhost)[:/]/.test(url) ? 60 : 280 })),
    log,
  })
}

/** The same lines within an hour are folded into one, so that a node that is away does not fill the journal. */
function foldRepeats(log: (line: string) => void, everyMs = 3_600_000): (line: string) => void {
  const seen = new Map<string, { at: number; more: number }>()
  return (line) => {
    const key = line.replace(/\d+/g, '#')
    const entry = seen.get(key)
    if (entry && Date.now() - entry.at < everyMs) {
      entry.more += 1
      return
    }
    log(entry && entry.more > 0 ? `${line} (and ${entry.more} more like it)` : line)
    seen.set(key, { at: Date.now(), more: 0 })
  }
}

export async function runServerCommand(
  command: ServerCommand,
  args: string[],
  env: Record<string, string | undefined>,
): Promise<void> {
  const options = parseServerArgs(args, env)
  if (command === 'keygen') {
    console.log(createKeyFile(options.keypair))
    return
  }
  if (command === 'status') {
    const record = readRecord(options.record, '')
    console.log(record.updatedAt === 0 ? `no record at ${options.record}` : formatStatus(record, Date.now()))
    return
  }
  if (command === 'simulate') {
    if (!options.payer) throw new Error('simulate needs --payer <a funded public address>; nothing is signed')
    const simulation = new KeeperSimulation({
      pool: openPool(options.rpcUrls, (line) => console.error(line)),
      payer: new PublicKey(options.payer),
      log: (line) => console.error(line),
      fetchSolUsd,
    })
    await simulation.round()
    for (const r of simulation.results) {
      const value = r.valueLamports === undefined ? '' : `, moves ${r.valueLamports}`
      console.log(`${r.kind.padEnd(30)} ${r.target.padEnd(16)} ${r.text}${r.units > 0 ? ` (${r.units} units, costs ${r.costLamports} lamports${value})` : ''}`)
    }
    console.log(JSON.stringify({ epoch: simulation.record.epoch, coverage: simulation.record.coverage, rpc: simulation.record.rpc }))
    return
  }
  const keypair = loadKeeperKeypair({ keypairPath: options.keypair })
  const server = new KeeperServer({
    pool: openPool(options.rpcUrls, foldRepeats(console.log)),
    keypair,
    payer: keypair.publicKey,
    record: readRecord(options.record, keypair.publicKey.toBase58()),
    save: (record) => writeRecord(options.record, record),
    fetchSolUsd,
  })
  process.once('SIGTERM', () => server.stop())
  process.once('SIGINT', () => server.stop())
  await server.run()
}
