import { describe, expect, test } from 'bun:test'
import { Connection } from '@solana/web3.js'
import { RpcError, RpcPool, RpcUnavailableError, endpointLabel } from '../src/rpc_pool.js'

type Answer = { status?: number; body?: unknown; throws?: Error }

function setup(answers: Record<string, (method: string) => Answer>, options: { patienceMs?: number } = {}) {
  let clock = 1_000_000
  const asked: string[] = []
  const lines: string[] = []
  const pool = new RpcPool({
    endpoints: Object.keys(answers).map((host) => ({ url: `https://${host}/secret-path?api-key=SECRET`, minSpacingMs: 0 })),
    now: () => clock,
    sleep: async (ms) => void (clock += ms),
    log: (line) => lines.push(line),
    patienceMs: options.patienceMs ?? 0,
    fetchImpl: async (url, init) => {
      const host = new URL(url).host
      const method = JSON.parse(init.body).method as string
      asked.push(`${host} ${method}`)
      const answer = answers[host]!(method)
      if (answer.throws) throw answer.throws
      return new Response(typeof answer.body === 'string' ? answer.body : JSON.stringify(answer.body), { status: answer.status ?? 200 })
    },
  })
  return { pool, asked, lines, time: () => clock, wait: (ms: number) => void (clock += ms) }
}

const good = (value: unknown, slot = 1_000): Answer => ({ body: { jsonrpc: '2.0', id: 1, result: { context: { slot }, value } } })
const error = (code: number, message: string, status = 200): Answer => ({ status, body: { jsonrpc: '2.0', id: 1, error: { code, message } } })

describe('RpcPool', () => {
  test('uses the first node while it is fine', async () => {
    const { pool, asked } = setup({ 'a.test': () => good(1), 'b.test': () => good(2) })
    expect((await pool.call('getBalance')).value).toBe(1)
    expect((await pool.call('getBalance')).value).toBe(1)
    expect(asked).toEqual(['a.test getBalance', 'a.test getBalance'])
  })

  test.each([
    ['429', { status: 429, body: 'slow down' }],
    ['402', { status: 402, body: '{}' }],
    ['403', { status: 403, body: 'no' }],
    ['500 page', { status: 502, body: '<html>' }],
    ['node behind', error(-32005, 'Abort-on-lag: all upstreams stale', 502)],
    ['no index', error(-32010, 'excluded from account secondary indexes')],
    ['unknown method', error(-32601, 'Method not found')],
    ['old software', error(-32602, 'failed to deserialize solana_transaction::versioned::VersionedTransaction')],
    ['not reachable', { throws: new Error('ECONNREFUSED') }],
  ] as Array<[string, Answer]>)('moves on to the next node: %s', async (_name, answer) => {
    const { pool, asked } = setup({ 'a.test': () => answer, 'b.test': () => good(2) })
    expect((await pool.call('simulateTransaction')).value).toBe(2)
    expect((await pool.call('simulateTransaction')).value).toBe(2)
    // The first node rests, so it is not asked a second time.
    expect(asked.filter((a) => a.startsWith('a.test')).length).toBe(1)
  })

  test('a refused method does not take the node away for other methods, and it returns after its rest', async () => {
    let limited = true
    const { pool, asked, wait } = setup({
      'a.test': (method) => (method === 'getProgramAccounts' && limited ? { status: 429, body: '' } : good(1)),
      'b.test': () => good(2),
    })
    expect((await pool.call('getProgramAccounts')).value).toBe(2)
    expect((await pool.call('getBalance')).value).toBe(1)
    limited = false
    wait(10_001)
    expect((await pool.call('getProgramAccounts')).value).toBe(1)
    expect(asked.length).toBe(4)
  })

  test('an error about the request itself is not retried elsewhere', async () => {
    const { pool, asked } = setup({ 'a.test': () => error(-32002, 'Transaction simulation failed'), 'b.test': () => good(2) })
    const failure = await pool.call('sendTransaction').catch((e) => e)
    expect(failure).toBeInstanceOf(RpcError)
    expect(failure.code).toBe(-32002)
    expect(asked).toEqual(['a.test sendTransaction'])
  })

  test('says so when no node is left', async () => {
    const { pool } = setup({ 'a.test': () => ({ status: 429, body: '' }) })
    expect(await pool.call('getSlot').catch((e) => e)).toBeInstanceOf(RpcUnavailableError)
    expect(await pool.call('getSlot').catch((e) => e.message)).toContain('resting')
  })

  test('waits for the only node that can serve a request instead of giving up', async () => {
    let refusals = 2
    const { pool, asked, time } = setup(
      { 'a.test': () => (refusals-- > 0 ? { status: 429, body: '' } : good(1)), 'b.test': () => ({ status: 403, body: '' }) },
      { patienceMs: 45_000 },
    )
    const startedAt = time()
    expect((await pool.call('getProgramAccounts')).value).toBe(1)
    // 10 s after the first refusal, 20 s after the second one; the node without this method is asked once.
    expect(time() - startedAt).toBe(30_000)
    expect(asked.map((a) => a.slice(0, 1)).join('')).toBe('abaa')
  })

  test('patience has an end', async () => {
    const { pool, time } = setup({ 'a.test': () => ({ status: 429, body: '' }) }, { patienceMs: 45_000 })
    const startedAt = time()
    expect(await pool.call('getSlot').catch((e) => e)).toBeInstanceOf(RpcUnavailableError)
    expect(time() - startedAt).toBeLessThanOrEqual(45_000)
  })

  test('requests that were under way together count as one failure', async () => {
    const { pool, lines } = setup({ 'a.test': () => ({ status: 429, body: '' }), 'b.test': () => good(2) })
    await Promise.all([pool.call('getSlot'), pool.call('getSlot')])
    expect(lines).toEqual(['rpc a.test getSlot: too many requests, rests 10 s'])
  })

  test('a node far behind the others is not believed', async () => {
    let slotA = 5_000
    const { pool } = setup({ 'a.test': () => good('a', slotA), 'b.test': () => good('b', 5_010) })
    expect((await pool.call('getBalance')).value).toBe('a')
    slotA = 4_000
    expect((await pool.call('getBalance')).value).toBe('b')
  })

  test('after a transaction only nodes that know it count, and one that catches up is asked again', async () => {
    let slotA = 5_000
    const { pool, wait } = setup({ 'a.test': () => good('a', slotA), 'b.test': () => good('b', 5_008) })
    pool.restFirst('test', 1_000)
    expect((await pool.call('getBalance')).value).toBe('b')
    pool.notBefore(5_005)
    wait(1_001)
    expect((await pool.call('getBalance')).value).toBe('b')
    slotA = 5_006
    wait(2_001)
    expect((await pool.call('getBalance')).value).toBe('a')
  })

  test('a slot nobody has seen yet does not shut out every node', async () => {
    const { pool } = setup({ 'a.test': () => good('a', 5_000) })
    await pool.call('getBalance')
    pool.notBefore(9_000)
    expect((await pool.call('getBalance')).value).toBe('a')
  })

  test('broadcast asks every node and is happy with one', async () => {
    const { pool, asked } = setup({
      'a.test': () => error(-32602, 'cannot deserialize transaction'),
      'b.test': () => ({ body: { jsonrpc: '2.0', id: 1, result: 'signature' } }),
    })
    expect(await pool.broadcast('sendTransaction', [])).toEqual({ accepted: 1, error: null })
    expect(asked.length).toBe(2)
    const none = setup({ 'a.test': () => error(-32002, 'Blockhash not found') })
    expect((await none.pool.broadcast('sendTransaction', [])).error?.message).toBe('Blockhash not found')
  })

  test('never runs more requests at once than allowed', async () => {
    let running = 0
    let most = 0
    const pool = new RpcPool({
      endpoints: [{ url: 'https://a.test', minSpacingMs: 0 }],
      maxConcurrent: 2,
      fetchImpl: async () => {
        most = Math.max(most, (running += 1))
        await new Promise((resolve) => setTimeout(resolve, 2))
        running -= 1
        return new Response(JSON.stringify({ result: 1 }))
      },
    })
    await Promise.all(Array.from({ length: 9 }, () => pool.call('getSlot')))
    expect(most).toBe(2)
    expect(running).toBe(0)
  })

  test('works as fetch of a web3.js connection', async () => {
    const { pool } = setup({ 'a.test': () => ({ status: 503, body: '' }), 'b.test': () => ({ body: { jsonrpc: '2.0', id: 1, result: 77 } }) })
    const connection = new Connection('http://rpc-pool.invalid', { fetch: pool.fetch as any, disableRetryOnRateLimit: true })
    expect(await connection.getSlot()).toBe(77)
  })

  test('logs and health show the host only, never a path or a key', async () => {
    const { pool, lines } = setup({ 'a.test': () => ({ status: 401, body: '' }), 'b.test': () => good(1) })
    await pool.call('getBalance')
    expect(lines).toEqual(['rpc a.test getBalance: HTTP 401, rests 3600 s'])
    expect(JSON.stringify([lines, pool.health()])).not.toMatch(/SECRET|secret/)
    expect(endpointLabel('not a url')).toBe('invalid-url')
  })
})
