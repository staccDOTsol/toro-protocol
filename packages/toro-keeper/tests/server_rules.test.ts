import { describe, expect, test } from 'bun:test'
import { Keypair, PublicKey, TransactionInstruction } from '@solana/web3.js'
import { ORCA_WHIRLPOOL_PROGRAM_ID, TOROSOL_MANAGER_FEE_ATA, TOROSOL_MINT, TOROSOL_STAKE_POOL_PROGRAM, TORO_PROTOCOL_PROGRAM_ID } from '../src/constants.js'
import {
  Backoff,
  LEVER_KINDS,
  LIMITS,
  SERVER_KINDS,
  TORO_ERROR_NAMES,
  costVerdict,
  emptyRecord,
  explainFailure,
  failedInstructionIndex,
  fitsOneTransaction,
  formatStatus,
  noteCrank,
  noteError,
  packBatches,
  replaceAccount,
  rollDay,
  tipCandidates,
} from '../src/server_rules.js'

const key = () => Keypair.generate().publicKey
const HOUR = 3_600_000

describe('what the server may send', () => {
  test('nothing that spends its own tokens, opens positions or belongs to another step', () => {
    for (const kind of ['buy_protocol_fees_with_torosol', 'handle_graph', 'crank_epoch_stake_pool'] as const) {
      expect(SERVER_KINDS.has(kind)).toBe(false)
    }
    for (const kind of LEVER_KINDS) expect(SERVER_KINDS.has(kind)).toBe(true)
  })
})

describe('costVerdict', () => {
  test('only epoch updates go without a value, and they have to be cheap', () => {
    expect(costVerdict('epoch_update', 5_000n, 0n, 0n)).toBeNull()
    expect(costVerdict('epoch_update', 800_000n, 0n, 0n)).toContain('too much')
    for (const kind of ['fee_levers', 'supply_sync', 'crank_harvest_and_burn', 'crank_60_40']) {
      expect(costVerdict(kind, 5_000n, 0n, 0n)).toBe('only moves 0 lamports so far')
    }
  })
  test('the dust of the first evening stays where it is (coins and lamports as seen on mainnet)', () => {
    for (const lamports of [21_802n, 1_776n, 9n, 13n, 2n, 1n, 760n]) expect(costVerdict('crank_harvest_and_burn', 5_000n, lamports, 0n)).toContain('so far')
    expect(costVerdict('crank_harvest_and_burn', 5_000n, 176_512n, 0n)).toBeNull()
  })
  test('cranks that move value must move ten network fees and at least twice what they cost', () => {
    expect(costVerdict('crank_harvest_and_burn', 5_000n, LIMITS.worthwhileLamports, 0n)).toBeNull()
    expect(costVerdict('crank_60_40', 5_000n, LIMITS.worthwhileLamports - 1n, 0n)).toContain('so far')
    expect(costVerdict('crank_harvest_and_burn', 1_601_500n, 3_000_000n, 0n)).toContain('for 3000000')
  })
  test('a recentre may cost a twentieth of the position (both pairs as seen on mainnet)', () => {
    expect(costVerdict('recenter_to_floor', 651_175n, 16_183_315n, 0n)).toBeNull()
    expect(costVerdict('recenter_to_floor', 4_488_095n, 187_085n, 0n)).not.toBeNull()
  })
  test('the daily limit stops everything but epoch updates', () => {
    expect(costVerdict('crank_60_40', 5_000n, 1_000_000n, LIMITS.dailyLamports)).toBe('daily limit reached')
    expect(costVerdict('epoch_update', 5_000n, 0n, LIMITS.dailyLamports)).toBeNull()
    expect(costVerdict('epoch_update', LIMITS.anyCostLamports + 1n, 0n, 0n)).toContain('more than the limit')
  })
})

describe('tips stay with the coin or the protocol', () => {
  const mint = key()
  const lst = { address: key(), mint, creator: key(), managedPairPda: key() }
  const wrapped = key()
  const vault = { wrappedMint: wrapped, feeVault: key() }
  const state = { wrapVaults: [vault], launchedLsts: [lst], stakePoolStates: new Map() } as any

  test('candidates', () => {
    expect(tipCandidates('crank_60_40', TOROSOL_MINT, state)).toEqual([TOROSOL_MANAGER_FEE_ATA])
    expect(tipCandidates('wrap_crank_harvest_and_burn', wrapped, state)).toEqual([vault.feeVault])
    // Disc 2 empties the LST's own fee account, so it cannot receive the tip there.
    expect(tipCandidates('crank_60_40', mint, state).length).toBe(2)
    expect(tipCandidates('crank_harvest_and_burn', mint, state).length).toBe(1)
    expect(tipCandidates('crank_60_40', key(), state)).toEqual([])
  })

  test('replaceAccount swaps every mention and leaves the original alone', () => {
    const [from, to, other] = [key(), key(), key()]
    const ix = new TransactionInstruction({
      programId: other,
      keys: [from, other, from].map((pubkey) => ({ pubkey, isSigner: false, isWritable: true })),
      data: Buffer.from([9]),
    })
    const [out] = replaceAccount([ix], from, to)
    expect(out!.keys.map((k) => k.pubkey.toBase58())).toEqual([to, other, to].map((k) => k.toBase58()))
    expect(ix.keys[0]!.pubkey.equals(from)).toBe(true)
  })
})

describe('batches', () => {
  const payer = key()
  const lever = (accounts: number) =>
    new TransactionInstruction({
      programId: TORO_PROTOCOL_PROGRAM_ID,
      keys: Array.from({ length: accounts }, () => ({ pubkey: key(), isSigner: false, isWritable: true })),
      data: Buffer.from([16]),
    })

  test('fills transactions up to the account limit and keeps the order', () => {
    const items = Array.from({ length: 10 }, (_, i) => ({ i, ix: lever(12) }))
    const batches = packBatches(payer, items, (item) => [item.ix])
    expect(batches.flat().map((item) => item.i)).toEqual(items.map((item) => item.i))
    expect(batches.length).toBe(3)
    for (const batch of batches) expect(fitsOneTransaction(payer, batch.map((item) => item.ix))).toBe(true)
  })

  test('finds the instruction a simulation stopped at', () => {
    expect(failedInstructionIndex({ InstructionError: [3, { Custom: 6033 }] })).toBe(3)
    expect(failedInstructionIndex('BlockhashNotFound')).toBeNull()
    expect(failedInstructionIndex(null)).toBeNull()
  })
})

describe('explainFailure', () => {
  const say = (program: PublicKey, code: number) =>
    explainFailure({ InstructionError: [0, { Custom: code }] }, [`Program ${program.toBase58()} failed: custom program error: 0x${code.toString(16)}`], TORO_PROTOCOL_PROGRAM_ID, [TOROSOL_STAKE_POOL_PROGRAM])

  test('names the program that said no, since codes repeat between programs', () => {
    expect(TORO_ERROR_NAMES.length).toBe(37)
    expect(say(TORO_PROTOCOL_PROGRAM_ID, 6033)).toBe('toro 6033 BelowMinHarvestThreshold')
    expect(say(TORO_PROTOCOL_PROGRAM_ID, 6036)).toBe('toro 6036 InvalidAccountOwner')
    expect(say(ORCA_WHIRLPOOL_PROGRAM_ID, 6036)).toBe('orca 6036 AmountOutBelowMinimum')
    expect(say(TOROSOL_STAKE_POOL_PROGRAM, 17)).toBe('stake pool 17 StakeListAndPoolOutOfDate')
    expect(say(TOROSOL_STAKE_POOL_PROGRAM, 28)).toBe('stake pool 28 WithdrawalTooSmall')
  })
  test('falls back to the plain error', () => {
    expect(explainFailure('AccountNotFound', [], TORO_PROTOCOL_PROGRAM_ID, [])).toBe('AccountNotFound')
    expect(explainFailure({ InsufficientFundsForRent: { account_index: 1 } }, [], TORO_PROTOCOL_PROGRAM_ID, [])).toContain('InsufficientFundsForRent')
  })
})

describe('Backoff', () => {
  test('ten minutes, doubling, six hours at most; a success clears it', () => {
    const b = new Backoff()
    expect(b.isWaiting('x', 0)).toBe(false)
    expect(b.failed('x', 0)).toBe(600_000)
    expect(b.isWaiting('x', 599_999)).toBe(true)
    expect(b.isWaiting('x', 600_000)).toBe(false)
    expect(b.failed('x', 600_000)).toBe(1_200_000)
    let last = 0
    for (let i = 0; i < 10; i += 1) last = b.failed('x', 0)
    expect(last).toBe(6 * HOUR)
    b.clear('x')
    expect(b.failed('x', 0)).toBe(600_000)
  })
})

describe('record and status', () => {
  const now = Date.parse('2026-12-25T18:00:00Z')

  test('adds up costs per day and in all', () => {
    const r = emptyRecord('Keeper1')
    noteCrank(r, { kind: 'epoch_update', target: 'toroSOL', signature: 'sig1', costLamports: 5_000n }, now)
    noteCrank(r, { kind: 'epoch_update', target: 'stacc', signature: 'sig2', costLamports: 5_000n }, now + 1)
    expect([r.daySpentLamports, r.dayTransactions, r.lastByKind.epoch_update!.count]).toEqual([10_000, 2, 2])
    rollDay(r, now + 24 * HOUR)
    expect([r.daySpentLamports, r.dayTransactions, r.totalSpentLamports]).toEqual([0, 0, 10_000])
  })

  test('status shows balance, due pools, last cranks and fresh errors only', () => {
    const r = emptyRecord('Keeper1')
    Object.assign(r, { state: 'running', updatedAt: now, epoch: 1124, balanceLamports: 98_000_000 })
    r.pools = [
      { name: 'toroSOL', pool: 'p1', epoch: 1123 },
      { name: '8KEDGp', pool: 'p2', epoch: 1124, at: now - 2 * HOUR, signature: 's' },
    ]
    noteCrank(r, { kind: 'fee_levers', target: '11 levers', signature: 'abcdefghijklmnopqrstuvwxyz', costLamports: 5_000n }, now - 60_000)
    noteError(r, { kind: 'crank_60_40', target: 'old', text: 'old' }, now - 2 * HOUR)
    noteError(r, { kind: 'crank_60_40', target: '8sWLmr', text: 'toro 6006 Unauthorized' }, now - 60_000)
    r.waiting = [{ kind: 'crank_harvest_and_burn', target: 'JAhqoP', text: '401 lamports so far' }]
    const text = formatStatus(r, now)
    expect(text).toMatch(/waiting: 1\n +crank_harvest_and_burn +JAhqoP +401 lamports so far/)
    expect(text).toContain('0.098000 SOL (works above 0.020000)')
    expect(text).toMatch(/toroSOL +updated in epoch 1123 {2}<- DUE/)
    expect(text).toContain('by this keeper 2 h ago')
    expect(text).toContain('errors in the last hour: 1')
    expect(text).not.toContain(' old')
    expect(formatStatus(r, now + HOUR)).toContain('NO SIGN OF LIFE, last seen 60 min ago')
  })

  test('text from a node cannot steer a terminal', () => {
    const r = emptyRecord('Keeper1')
    noteError(r, { kind: 'probe', target: 'rpc', text: 'bad\u001b[2Janswer\r\nnext' }, now)
    expect(r.errors[0]!.text).toBe('bad [2Janswer next')
  })
})
