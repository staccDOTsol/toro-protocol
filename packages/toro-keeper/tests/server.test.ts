import { afterAll, describe, expect, test } from 'bun:test'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { Keypair, PublicKey, TransactionInstruction } from '@solana/web3.js'
import { ORCA_WHIRLPOOL_PROGRAM_ID, TORO_PROTOCOL_PROGRAM_ID, USDC_MINT, WSOL_MINT } from '../src/constants.js'
import { KeeperServer, KeeperSimulation, SCHEDULE, createKeyFile, readRecord, writeRecord } from '../src/server.js'
import { parseServerArgs } from '../src/server_cli.js'
import { LIMITS, emptyRecord, noteCrank } from '../src/server_rules.js'
import { SOL_USDC_POOL } from '../src/worth.js'
import { FakeChain } from './fake_chain.js'
import launch from './fixtures/launched_lst.json'

const MINUTE = 60_000
const HOUR = 60 * MINUTE

function setup(balance = 100_000_000) {
  const keypair = Keypair.generate()
  const chain = new FakeChain(keypair.publicKey, balance)
  const server = new KeeperServer({ pool: chain as any, keypair, payer: keypair.publicKey, now: chain.now, sleep: chain.sleep, log: chain.log })
  /** Rounds as the service runs them: one a minute. */
  const rounds = async (count: number) => {
    for (let i = 0; i < count; i += 1) {
      await server.round()
      chain.time += MINUTE
    }
  }
  return { chain, server, keypair, rounds }
}

describe('below the floor', () => {
  test('only watches: nothing is simulated, signed or sent, and the journal stays quiet', async () => {
    const { chain, server, rounds } = setup(Number(LIMITS.floorLamports) - 1)
    await rounds(59)
    expect(chain.simulated).toEqual([])
    expect(chain.sent).toEqual([])
    expect(server.record.state).toBe('waiting for funds')
    expect(server.record.pools[0]).toMatchObject({ name: 'toroSOL', epoch: 1123 })
    expect(chain.lines.length).toBe(1)
    expect(chain.lines[0]).toContain('low balance')
    await rounds(2)
    expect(chain.lines.length).toBe(2)
  })

  test('begins by itself once the address is topped up', async () => {
    const { chain, server, rounds } = setup(0)
    await rounds(3)
    chain.balance = 100_000_000
    await rounds(1)
    expect(server.record.state).toBe('running')
    expect(chain.sent.map((t) => t.kinds)).toEqual([[6, 7, 8]])
  })
})

describe('epoch updates', () => {
  test('sent once per epoch, simulated first, signed by the keeper alone', async () => {
    const { chain, server, keypair, rounds } = setup()
    await rounds(1)
    expect(chain.simulated[0]).toMatchObject({ kinds: [6, 7, 8], signed: false })
    expect(chain.sent.length).toBe(1)
    expect(chain.sent[0]).toMatchObject({ kinds: [6, 7, 8], signed: true, payer: keypair.publicKey.toBase58() })
    expect(server.record.pools[0]).toMatchObject({ epoch: 1124, signature: chain.sent[0]!.signature })
    expect(server.record.daySpentLamports).toBe(5_000)
    await rounds(5)
    expect(chain.sent.length).toBe(1)
    chain.epoch = 1125n
    await rounds(1)
    expect(chain.sent.length).toBe(2)
    expect(chain.poolEpoch).toBe(1125n)
  })

  test('wait while the rewards of the last epoch are still being paid out', async () => {
    const { chain, rounds } = setup()
    chain.rewardsActive = true
    await rounds(3)
    expect(chain.sent).toEqual([])
    expect(chain.simulated).toEqual([])
    chain.rewardsActive = false
    await rounds(1)
    expect(chain.sent.length).toBe(1)
  })

  test('a refused one is not sent and is tried again after ten minutes', async () => {
    const { chain, server, rounds } = setup()
    chain.refuse = () => ({ err: { InstructionError: [1, { Custom: 17 }] } })
    await rounds(10)
    expect(chain.sent).toEqual([])
    expect(chain.simulated.length).toBe(1)
    expect(server.record.errors.at(-1)).toMatchObject({ kind: 'epoch_update', target: 'toroSOL' })
    chain.refuse = () => null
    await rounds(1)
    expect(chain.sent.length).toBe(1)
  })

  test('go through even when the daily limit is used up', async () => {
    const { chain, server, rounds } = setup()
    noteCrank(server.record, { kind: 'x', target: 'x', signature: 's', costLamports: LIMITS.dailyLamports }, chain.time)
    await rounds(1)
    expect(chain.sent.length).toBe(1)
  })
})

describe('new launches', () => {
  test('are found while running: their pool gets its epoch update without a restart', async () => {
    const { chain, server, rounds } = setup()
    chain.poolEpoch = 1124n
    await rounds(6)
    expect(chain.sent).toEqual([])
    const pool = chain.launch().toBase58()
    // The protocol is read every five minutes, the new pool is part of the next minute's look.
    await rounds(7)
    const update = chain.sent.find((t) => t.kinds.includes(50))
    expect(update).toMatchObject({ signed: true })
    expect(server.record.coverage.launchedLsts).toBe(1)
    expect(server.record.pools.find((p) => p.pool === pool)).toMatchObject({ epoch: 1124, signature: update!.signature })
    expect(chain.sent.filter((t) => t.kinds.includes(50)).length).toBe(1)
  })

  test('are also found while waiting for funds', async () => {
    const { chain, server, rounds } = setup(0)
    await rounds(2)
    const pool = chain.launch().toBase58()
    await rounds(31)
    expect(server.record.pools.some((p) => p.pool === pool)).toBe(true)
    expect(chain.sent).toEqual([])
  })
})

/** A launched LST whose pool is up to date: 0.0992 SOL in it, 1.034 SOL each. */
function launched() {
  const all = setup()
  all.chain.poolEpoch = 1124n
  all.chain.launch()
  all.chain.data(launch.pool).writeBigUInt64LE(1124n, 274)
  const mint = new PublicKey(launch.mint)
  return { ...all, mint, harvests: () => all.chain.sent.filter((t) => t.kinds.includes(2)) }
}

describe('harvests', () => {
  const waits = (server: KeeperServer) => server.record.waiting.filter((w) => w.kind === 'crank_harvest_and_burn')

  test('one that was just collected is not collected again, however old the list of holders is', async () => {
    const { chain, server, rounds, mint, harvests } = launched()
    const holder = chain.holder(mint, 75_635n)
    await rounds(3)
    expect(harvests().length).toBe(1)
    // From then on nodes that do not know the harvest yet are not asked.
    expect(chain.notBeforeSlot).toBe(chain.slot)
    chain.withhold(holder, 4n)
    await rounds(30)
    expect(harvests().length).toBe(1)
    expect(waits(server)).toEqual([{ kind: 'crank_harvest_and_burn', target: '8KEDGp', text: '4 lamports so far' }])
  })

  test('a list from a node that lags behind does not bring it back either', async () => {
    const { chain, server, rounds, mint, harvests } = launched()
    chain.holder(mint, 75_635n)
    chain.freezeLists()
    await rounds(30)
    expect(harvests().length).toBe(1)
    expect(waits(server)[0]!.text).toBe('0 lamports so far')
  })

  test('small amounts are not even simulated; they add up until they are worth ten network fees', async () => {
    const { chain, server, rounds, mint, harvests } = launched()
    const holder = chain.holder(mint, 30_000n)
    await rounds(60)
    expect(chain.simulated.filter((t) => t.kinds.includes(2))).toEqual([])
    expect(waits(server)[0]!.text).toBe('31026 lamports so far')
    chain.withhold(holder, 10_000n)
    await rounds(20)
    expect(harvests()).toEqual([])
    chain.withhold(holder, 10_000n)
    await rounds(20)
    expect(harvests().length).toBe(1)
    expect(server.record.daySpentLamports).toBe(5_000)
    expect(waits(server)).toEqual([])
  })

  test('the rent of accounts a harvest has to open counts as well', async () => {
    const { chain, server, rounds, mint, harvests } = launched()
    chain.cost = (tx) => (tx.kinds.includes(2) ? 803_250 : 5_000)
    const holder = chain.holder(mint, 500_000n)
    await rounds(50)
    expect(harvests()).toEqual([])
    expect(waits(server)[0]!.text).toBe('costs 803250 lamports for 517105 lamports of value')
    chain.withhold(holder, 1_100_000n)
    await rounds(80)
    expect(harvests().length).toBe(1)
  })
})

describe('coins of the second wrap program', () => {
  const coin = new PublicKey('4RnKJDZ3EKsWnFqQ5zVgFeZfuf9WPFLfX8ZG7uRzSkHf')

  test('are known right after a start, also while waiting for funds and with the record of the last run', async () => {
    const { chain, server, keypair, rounds } = setup(0)
    chain.wrapCoin(coin)
    await rounds(1)
    expect(server.record.coverage.navWrapCoins).toBe(1)
    const again = new KeeperServer({ pool: chain as any, keypair, payer: keypair.publicKey, now: chain.now, sleep: chain.sleep, log: chain.log, record: { ...server.record, coverage: {} } })
    await again.round()
    expect(again.record.coverage.navWrapCoins).toBe(1)
  })

  test('new ones are found without a restart, and a failed look is repeated after five minutes', async () => {
    const { chain, server, rounds } = setup(0)
    await rounds(1)
    expect(server.record.coverage.navWrapCoins).toBe(0)
    chain.wrapCoin(coin)
    await rounds(29)
    chain.offline.add('getProgramAccounts')
    await rounds(1)
    expect(server.record.coverage.navWrapCoins).toBe(0)
    chain.offline.clear()
    await rounds(5)
    expect(server.record.coverage.navWrapCoins).toBe(1)
    expect(chain.lines.filter((l) => l.startsWith('watching')).length).toBe(1)
  })
})

describe('supply sync', () => {
  test('after a burn the pool follows the mint, at most once an hour', async () => {
    const { chain, rounds } = setup()
    chain.poolEpoch = 1124n
    await rounds(1)
    expect(chain.sent).toEqual([])
    chain.mintSupply -= 1_000_000n
    await rounds(1)
    expect(chain.sent.map((t) => t.kinds)).toEqual([[7]])
    expect(chain.poolSupply).toBe(chain.mintSupply)
    chain.mintSupply -= 1_000_000n
    await rounds(30)
    expect(chain.sent.length).toBe(1)
    await rounds(31)
    expect(chain.sent.length).toBe(2)
  })

  test('a tiny difference is only cleared when a toroSOL burn is waiting for it', async () => {
    const { chain, server, rounds } = setup()
    chain.poolEpoch = 1124n
    chain.mintSupply -= 7n
    await rounds(2)
    expect(chain.sent).toEqual([])
    server.record.coverage.torosolWithheldAtoms = 260_000
    server.record.timers.torosol_scan = chain.time
    await rounds(1)
    expect(chain.sent.map((t) => t.kinds)).toEqual([[7]])
  })
})

describe('sending', () => {
  test('a transaction that never lands costs nothing, and the next try pays a little more', async () => {
    const { chain, server, rounds } = setup()
    chain.lands = false
    await rounds(1)
    expect(chain.sent.length).toBe(1)
    expect(chain.sent[0]!.hasPriorityFee).toBe(false)
    expect([server.record.totalTransactions, server.record.daySpentLamports]).toEqual([0, 0])
    expect(chain.lines.some((l) => l.includes('did not land in time'))).toBe(true)
    chain.lands = true
    await rounds(1)
    expect(chain.sent.length).toBe(2)
    expect(chain.sent[1]!.hasPriorityFee).toBe(true)
    expect(server.record.totalTransactions).toBe(1)
  })

  test('money that arrives meanwhile is not booked as a negative cost', async () => {
    const { chain, server, rounds } = setup()
    chain.onLanding = () => void (chain.balance += 50_000_000)
    await rounds(1)
    expect(server.record.daySpentLamports).toBe(5_000)
    expect(server.record.balanceLamports).toBe(chain.balance)
  })

  test('something that costs far more than it should is left alone', async () => {
    const { chain, rounds } = setup()
    chain.cost = () => 6_000_000
    await rounds(3)
    expect(chain.sent).toEqual([])
    expect(chain.lines.some((l) => l.includes('left alone'))).toBe(true)
  })
})

describe('nodes', () => {
  test('a node whose clock stands still is put to rest', async () => {
    const { chain, server, rounds } = setup()
    chain.clockLagSeconds = 3_600
    await rounds(1)
    expect(chain.sent).toEqual([])
    expect(chain.rested.length).toBe(1)
    expect(server.record.errors.length).toBe(1)
  })

  test('scans that fail do not stop the epoch update', async () => {
    const { chain, server, rounds } = setup()
    await rounds(1)
    chain.offline.add('getProgramAccounts')
    chain.epoch = 1125n
    chain.time += 10 * MINUTE
    await rounds(2)
    expect(chain.poolEpoch).toBe(1125n)
    expect(server.record.errors.some((e) => e.target === 'rpc')).toBe(true)
  })

  test('the price of SOL comes with every look at the chain, and an old one is not kept', async () => {
    const { chain, server, rounds } = setup()
    const pool = Buffer.alloc(653)
    WSOL_MINT.toBuffer().copy(pool, 101)
    USDC_MINT.toBuffer().copy(pool, 181)
    pool.writeBigUInt64LE(1n, 49)
    pool.writeBigUInt64LE(4_549_677_000_000_000_000n, 65)
    chain.put(SOL_USDC_POOL, ORCA_WHIRLPOOL_PROGRAM_ID.toBase58(), pool)
    await rounds(1)
    expect((server as any).solUsdc).toBe(4_549_677_000_000_000_000n)
    chain.put(SOL_USDC_POOL, ORCA_WHIRLPOOL_PROGRAM_ID.toBase58(), Buffer.alloc(0))
    await rounds(1)
    expect((server as any).solUsdc).toBeNull()
  })

  test('not even the first scan has to work', async () => {
    const { chain, rounds } = setup()
    chain.offline.add('getProgramAccounts')
    await rounds(1)
    expect(chain.sent.map((t) => t.kinds)).toEqual([[6, 7, 8]])
  })
})

describe('levers', () => {
  const lever = (n: number, targetAccount = Keypair.generate().publicKey, kind = 'crank_wrap_fee_levers') => ({
    kind,
    targetAccount,
    instructions: [new TransactionInstruction({ programId: TORO_PROTOCOL_PROGRAM_ID, keys: [{ pubkey: targetAccount, isSigner: false, isWritable: true }], data: Buffer.from([n]) })],
  })
  /** Three due levers, the first one of a launched LST. A run of it moves the LST's own toll by `stepBps`. */
  const due = async (stepBps: number) => {
    const all = launched()
    all.chain.after = (tx) => {
      const data = Buffer.from(all.chain.data(launch.launch))
      if (tx.kinds.includes(101)) data.writeUInt16LE(data.readUInt16LE(412) + stepBps, 412)
      return { [launch.launch]: data }
    }
    const state = await (all.server as any).discover()
    await all.rounds(1)
    all.chain.sent.length = 0
    const levers = [lever(101, new PublicKey(launch.launch), 'crank_lst_fee_lever'), lever(102), lever(103)]
    const run = () => (all.server as any).levers(levers, state, (all.server as any).plannerOptions(state))
    return { ...all, run }
  }

  test('are not sent when they change nothing, or next to nothing', async () => {
    for (const [stepBps, lamports] of [[0, 0], [5, 49_610]] as const) {
      const { chain, server, run } = await due(stepBps)
      await run()
      await run()
      expect(chain.sent).toEqual([])
      expect((server as any).waiting.get('fee_levers:all').text).toBe(`3 levers, ${lamports} lamports so far`)
    }
  })

  test('are sent when a fee moves on a reserve that makes it worth it', async () => {
    const { chain, server, run } = await due(25)
    await run()
    expect(chain.sent.map((t) => t.kinds)).toEqual([[101, 102, 103]])
    expect((server as any).waiting.has('fee_levers:all')).toBe(false)
  })

  test('share one transaction; one that fails is left out and rests, the others still run', async () => {
    const { chain, server, run } = await due(25)
    chain.refuse = (tx) => {
      const at = tx.kinds.indexOf(102)
      return at < 0 ? null : { err: { InstructionError: [at, { Custom: 6019 }] }, logs: [`Program ${TORO_PROTOCOL_PROGRAM_ID.toBase58()} failed: custom program error: 0x1783`] }
    }
    await run()
    expect(chain.sent.map((t) => t.kinds)).toEqual([[101, 103]])
    expect(server.record.errors.at(-1)!.text).toBe('toro 6019 FeeLeverLocked')
    await run()
    expect(chain.sent.map((t) => t.kinds)).toEqual([[101, 103], [101, 103]])
  })
})

describe('simulation mode', () => {
  test('goes through the same steps without a key and sends nothing', async () => {
    const payer = Keypair.generate().publicKey
    const chain = new FakeChain(payer, 0)
    const simulation = new KeeperSimulation({ pool: chain as any, payer, now: chain.now, sleep: chain.sleep, log: chain.log })
    await simulation.round()
    expect(chain.sent).toEqual([])
    expect(simulation.results[0]).toMatchObject({ kind: 'epoch_update', target: 'toroSOL', text: 'would be sent' })
  })
})

describe('files', () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'toro-keeper-test-'))
  afterAll(() => fs.rmSync(directory, { recursive: true, force: true }))

  test('a new key can only be read by its owner, is never overwritten, and only its address is returned', () => {
    const file = path.join(directory, 'keeper.json')
    const address = createKeyFile(file)
    expect(new PublicKey(address).toBase58()).toBe(address)
    expect(fs.statSync(file).mode & 0o777).toBe(0o600)
    expect(Keypair.fromSecretKey(Uint8Array.from(JSON.parse(fs.readFileSync(file, 'utf8')))).publicKey.toBase58()).toBe(address)
    const before = fs.readFileSync(file, 'utf8')
    expect(() => createKeyFile(file)).toThrow()
    expect(fs.readFileSync(file, 'utf8')).toBe(before)
  })

  test('the record survives a restart; a damaged one or that of another key is not taken over', () => {
    const file = path.join(directory, 'status.json')
    expect(readRecord(file, 'A')).toEqual(emptyRecord('A'))
    const record = emptyRecord('A')
    noteCrank(record, { kind: 'epoch_update', target: 'toroSOL', signature: 's', costLamports: 5_000n }, 1)
    writeRecord(file, record)
    expect(readRecord(file, 'A')).toEqual(record)
    expect(readRecord(file, '').keeper).toBe('A')
    expect(readRecord(file, 'B')).toEqual(emptyRecord('B'))
    fs.writeFileSync(file, '{"version":1,')
    expect(readRecord(file, 'A')).toEqual(emptyRecord('A'))
  })

  test('command line: files from the state directory, nodes only from the environment', () => {
    expect(parseServerArgs([], {})).toMatchObject({ keypair: '/var/lib/toro-keeper/keeper.json', record: '/var/lib/toro-keeper/status.json' })
    const set = parseServerArgs(['--payer', 'P'], { STATE_DIRECTORY: '/s', TORO_KEEPER_RPC_URLS: ' http://a , http://b,' })
    expect(set).toEqual({ keypair: '/s/keeper.json', record: '/s/status.json', payer: 'P', rpcUrls: ['http://a', 'http://b'] })
    expect(() => parseServerArgs(['--rpc', 'http://a'], {})).toThrow('unknown option')
    expect(() => parseServerArgs(['--payer'], {})).toThrow('needs a value')
  })
})

test('the schedule keeps a day of levers and epoch updates far below the daily limit', () => {
  const levers = (24 * HOUR) / SCHEDULE.leversMs
  expect(levers * 5_000).toBeLessThan(Number(LIMITS.dailyLamports) / 10)
})
