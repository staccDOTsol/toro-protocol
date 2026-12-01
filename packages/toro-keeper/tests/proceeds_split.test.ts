import fs from 'fs'
import os from 'os'
import path from 'path'
import { describe, expect, test } from 'bun:test'
import { Connection, Keypair, LAMPORTS_PER_SOL, PublicKey, VersionedTransaction } from '@solana/web3.js'
import { parseCliArgs } from '../src/cli.js'
import {
  DEFAULT_PROCEEDS_SPLIT_BPS,
  DEFAULT_PROCEEDS_SPLIT_MIN_USD,
  ProceedsSplitTracker,
  computeCrankGrossSolLamports,
  computeProceedsSplitLamports,
  computeProceedsSplitMinSendLamports,
} from '../src/proceeds_split.js'

const FAKE_BLOCKHASH = Keypair.generate().publicKey.toBase58()

function makeMockConnection(params: {
  payerLamports: number
  recipientLamports: number
  simErr?: unknown
  confirmErr?: unknown
  overrideRecipientDelta?: bigint
  onSend?: (rawTx: Uint8Array) => string
}): {
  connection: Connection
  calls: { getBalance: number; simulate: number; send: number; sigVerify?: boolean; replaceRecentBlockhash?: boolean }
} {
  const calls = {
    getBalance: 0,
    simulate: 0,
    send: 0,
    sigVerify: undefined as boolean | undefined,
    replaceRecentBlockhash: undefined as boolean | undefined,
  }
  const fake = {
    async getBalance(pubkey: PublicKey) {
      calls.getBalance += 1
      // First call in Promise.all is signer, second is recipient
      return calls.getBalance % 2 === 1 ? params.payerLamports : params.recipientLamports
    },
    async getLatestBlockhash() {
      return { blockhash: FAKE_BLOCKHASH, lastValidBlockHeight: 500_000_000 }
    },
    async simulateTransaction(
      vtx: VersionedTransaction,
      cfg?: { sigVerify?: boolean; replaceRecentBlockhash?: boolean },
    ) {
      calls.simulate += 1
      calls.sigVerify = cfg?.sigVerify
      calls.replaceRecentBlockhash = cfg?.replaceRecentBlockhash
      if (params.simErr) {
        return { value: { err: params.simErr, unitsConsumed: 4_000, accounts: null } }
      }
      // Decode transfer amount from last instruction (SystemProgram.transfer: 4B type + 8B u64 LE)
      const ixs = vtx.message.compiledInstructions
      const transferIx = ixs[ixs.length - 1]!
      const dataBuf = Buffer.from(transferIx.data)
      const transferLam = dataBuf.readBigUInt64LE(4)
      const delta = params.overrideRecipientDelta ?? transferLam
      const feeLam = 5_060n
      return {
        value: {
          err: null,
          unitsConsumed: 3_450,
          accounts: [
            { lamports: Number(BigInt(params.payerLamports) - transferLam - feeLam), data: ['', 'base64'] },
            { lamports: Number(BigInt(params.recipientLamports) + delta), data: ['', 'base64'] },
          ],
        },
      }
    },
    async sendRawTransaction(rawTx: Uint8Array) {
      calls.send += 1
      return params.onSend ? params.onSend(rawTx) : '5FlushSigMock111111111111111111111111111111111111111111'
    },
    async confirmTransaction() {
      return { value: { err: params.confirmErr ?? null } }
    },
  }
  return { connection: fake as unknown as Connection, calls }
}

describe('Optional 1% SOL Proceeds Split (#1062 Bug #4)', () => {
  test('computeProceedsSplitLamports & computeCrankGrossSolLamports accrue exact 1% without double-taxing or principal-LP taxing', () => {
    expect(computeProceedsSplitLamports(1_000_000_000n, 100)).toBe(10_000_000n)
    expect(computeProceedsSplitLamports(12_345n, 100)).toBe(123n) // exact floor
    expect(computeProceedsSplitLamports(99n, 100)).toBe(0n)
    expect(computeProceedsSplitLamports(0n, 100)).toBe(0n)
    expect(computeProceedsSplitLamports(1_000_000n, 0)).toBe(0n)

    const profZero = { profitable: false, expectedBountyLamports: 0n, estimatedTxFeeLamports: 5_000n, netProfitLamports: -5_000n }
    const profBounty = { profitable: true, expectedBountyLamports: 2_000_000n, estimatedTxFeeLamports: 5_000n, netProfitLamports: 1_995_000n }

    // Primary fee-realizing cranks capture 100% of harvested fee value ONCE
    expect(
      computeCrankGrossSolLamports({ kind: 'crank_60_40', harvestableValueLamports: 50_000_000n, profitability: profZero }),
    ).toBe(50_000_000n)
    expect(
      computeCrankGrossSolLamports({ kind: 'crank_harvest_and_burn', harvestableValueLamports: 80_000_000n, profitability: profBounty }),
    ).toBe(80_000_000n)
    expect(
      computeCrankGrossSolLamports({ kind: 'collect_graph_edge_fees', harvestableValueLamports: 10_000_000n, profitability: profZero }),
    ).toBe(10_000_000n)

    // Secondary re-routing cranks (handle_graph, rebalance_inventory, flush_protocol_sink) do NOT re-tax already-harvested fees!
    expect(
      computeCrankGrossSolLamports({ kind: 'handle_graph', harvestableValueLamports: 20_000_000n, profitability: profZero }),
    ).toBe(0n)
    expect(
      computeCrankGrossSolLamports({ kind: 'rebalance_inventory', harvestableValueLamports: 20_000_000n, profitability: profZero }),
    ).toBe(0n)
    expect(
      computeCrankGrossSolLamports({ kind: 'flush_protocol_sink', harvestableValueLamports: 20_000_000n, profitability: profZero }),
    ).toBe(0n)

    // When handle_graph / recenter_to_floor DOES earn an explicit keeper bounty, 1% accrues on the realized bounty!
    expect(
      computeCrankGrossSolLamports({ kind: 'handle_graph', harvestableValueLamports: 20_000_000n, profitability: profBounty }),
    ).toBe(2_000_000n)
    expect(
      computeCrankGrossSolLamports({ kind: 'recenter_to_floor', profitability: profZero }),
    ).toBe(0n)
    expect(
      computeCrankGrossSolLamports({ kind: 'crank_adaptive_fee', profitability: profZero }),
    ).toBe(0n)
  })

  test('idempotent signature accrual, dry-run zero-write guarantee, and atomic persistence across restarts', () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'toro-keeper-split-'))
    try {
      const statePath = path.join(tmpDir, 'program_keeper_split.json')
      const recipient = Keypair.generate().publicKey
      const tracker = new ProceedsSplitTracker({ recipient, bps: 100, minUsd: 1.1, statePath })

      // Dry-run accrual MUST NOT write or create state file on disk
      const dryRes = tracker.accrueCrankSplit({
        signature: 'sig-dry-1',
        kind: 'crank_60_40',
        targetAccount: Keypair.generate().publicKey.toBase58(),
        grossLamports: 100_000_000n,
        dryRun: true,
      })
      expect(dryRes.accrued).toBe(true)
      expect(dryRes.splitLamports).toBe(1_000_000n)
      expect(fs.existsSync(statePath)).toBe(false)
      expect(tracker.getPendingLamports()).toBe(0n)

      // Live accrual persists atomically with zero leftover .tmp files
      const live1 = tracker.accrueCrankSplit({
        signature: 'sig-live-1',
        kind: 'crank_harvest_and_burn',
        targetAccount: Keypair.generate().publicKey.toBase58(),
        grossLamports: 500_000_000n,
        dryRun: false,
      })
      expect(live1.accrued).toBe(true)
      expect(live1.duplicate).toBe(false)
      expect(live1.splitLamports).toBe(5_000_000n)
      expect(tracker.getPendingLamports()).toBe(5_000_000n)
      expect(fs.existsSync(statePath)).toBe(true)
      expect(fs.readdirSync(tmpDir).filter((f) => f.includes('.tmp.'))).toHaveLength(0)

      // Exact state filename is distinct from torosol combined-flusher glob `proceeds_split_*.json` (zero double-pay!)
      expect(path.basename(statePath).startsWith('proceeds_split_')).toBe(false)

      // Replaying the same tx signature is a strict no-op (in-memory AND after reload from disk!)
      const dup1 = tracker.accrueCrankSplit({
        signature: 'sig-live-1',
        kind: 'crank_harvest_and_burn',
        targetAccount: Keypair.generate().publicKey.toBase58(),
        grossLamports: 500_000_000n,
        dryRun: false,
      })
      expect(dup1.accrued).toBe(false)
      expect(dup1.duplicate).toBe(true)
      expect(tracker.getPendingLamports()).toBe(5_000_000n)

      const reloaded = new ProceedsSplitTracker({ recipient, bps: 100, minUsd: 1.1, statePath })
      expect(reloaded.getPendingLamports()).toBe(5_000_000n)
      const dupAfterRestart = reloaded.accrueCrankSplit({
        signature: 'sig-live-1',
        kind: 'crank_harvest_and_burn',
        targetAccount: Keypair.generate().publicKey.toBase58(),
        grossLamports: 500_000_000n,
        dryRun: false,
      })
      expect(dupAfterRestart.duplicate).toBe(true)
      expect(reloaded.getPendingLamports()).toBe(5_000_000n)
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true })
    }
  })

  test('>= $1.10 SOL batch flush enforces zero-dust threshold, 0.25 SOL floor guard, sigVerify: true, and exact recipient delta', async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'toro-keeper-flush-'))
    try {
      const statePath = path.join(tmpDir, 'program_keeper_split.json')
      const signer = Keypair.generate()
      const recipient = Keypair.generate().publicKey
      const tracker = new ProceedsSplitTracker({ recipient, bps: 100, minUsd: 1.1, statePath })

      // At $80/SOL: $1.10 = 13,750,000 lamports (ceil with IEEE-754 safety >= 13,750,000, within [12M, 25M])
      const minLamAt80 = computeProceedsSplitMinSendLamports(80, 1.1)
      expect(minLamAt80).toBeGreaterThanOrEqual(13_750_000n)
      expect(minLamAt80).toBeLessThanOrEqual(13_750_005n)

      // Accrue 0.005 SOL (< $1.10) -> below_min_threshold with ZERO RPC calls!
      tracker.accrueCrankSplit({
        signature: 'sig-batch-1',
        kind: 'crank_60_40',
        targetAccount: Keypair.generate().publicKey.toBase58(),
        grossLamports: 500_000_000n,
      })
      const mockIdle = makeMockConnection({ payerLamports: 400_000_000, recipientLamports: 1_000_000 })
      const belowRes = await tracker.maybeFlush({
        connection: mockIdle.connection,
        signer,
        floorSol: 0.25,
        solUsd: 80,
        execute: true,
      })
      expect(belowRes.action).toBe('below_min_threshold')
      expect(mockIdle.calls.getBalance).toBe(0)
      expect(mockIdle.calls.simulate).toBe(0)

      // Accrue another 0.010 SOL -> total pending = 0.015 SOL (>= $1.10 @ $80/SOL)
      tracker.accrueCrankSplit({
        signature: 'sig-batch-2',
        kind: 'crank_harvest_and_burn',
        targetAccount: Keypair.generate().publicKey.toBase58(),
        grossLamports: 1_000_000_000n,
      })
      expect(tracker.getPendingLamports()).toBe(15_000_000n)

      // 1. Floor guard: signer at 0.255 SOL with floor 0.25 SOL -> insufficient_headroom (NEVER dips below 0.25 SOL!)
      const mockLow = makeMockConnection({ payerLamports: 255_000_000, recipientLamports: 1_000_000 })
      const lowRes = await tracker.maybeFlush({
        connection: mockLow.connection,
        signer,
        floorSol: 0.25,
        solUsd: 80,
        execute: true,
      })
      expect(lowRes.action).toBe('insufficient_headroom')
      expect(mockLow.calls.send).toBe(0)
      expect(tracker.getPendingLamports()).toBe(15_000_000n)

      // 2. Recipient delta mismatch in sim -> fails closed, ZERO broadcast!
      const mockBadDelta = makeMockConnection({
        payerLamports: 400_000_000,
        recipientLamports: 1_000_000,
        overrideRecipientDelta: 1_000n,
      })
      const badRes = await tracker.maybeFlush({
        connection: mockBadDelta.connection,
        signer,
        floorSol: 0.25,
        solUsd: 80,
        execute: true,
      })
      expect(badRes.action).toBe('sim_failed')
      expect(mockBadDelta.calls.send).toBe(0)
      expect(tracker.getPendingLamports()).toBe(15_000_000n)

      // 3. Dry-run (execute=false) -> simulates with sigVerify:true, ZERO broadcast, ZERO pending debit!
      const mockDry = makeMockConnection({ payerLamports: 400_000_000, recipientLamports: 1_000_000 })
      const dryFlush = await tracker.maybeFlush({
        connection: mockDry.connection,
        signer,
        floorSol: 0.25,
        solUsd: 80,
        execute: false,
      })
      expect(dryFlush.action).toBe('simulated_dry_run')
      expect(dryFlush.simOk).toBe(true)
      expect(dryFlush.broadcast).toBe(false)
      expect(dryFlush.sendLamports).toBe(15_000_000n)
      expect(mockDry.calls.sigVerify).toBe(true)
      expect(mockDry.calls.replaceRecentBlockhash).toBe(false)
      expect(mockDry.calls.send).toBe(0)
      expect(tracker.getPendingLamports()).toBe(15_000_000n)

      // 3b. On-chain confirmTransaction error ({ value: { err } }) MUST fail closed with send_failed & ZERO pending debit (#1067)!
      const mockConfErr = makeMockConnection({
        payerLamports: 400_000_000,
        recipientLamports: 1_000_000,
        confirmErr: { InstructionError: [2, 'InsufficientFunds'] },
      })
      const confErrFlush = await tracker.maybeFlush({
        connection: mockConfErr.connection,
        signer,
        floorSol: 0.25,
        solUsd: 80,
        execute: true,
      })
      expect(confErrFlush.action).toBe('send_failed')
      expect(confErrFlush.broadcast).toBe(false)
      expect(confErrFlush.pendingAfterLamports).toBe(15_000_000n)
      expect(confErrFlush.error).toContain('InsufficientFunds')
      expect(tracker.getPendingLamports()).toBe(15_000_000n)
      expect(tracker.getState().totalSentLamports).toBe('0')

      // 4. Live flush (execute=true) -> broadcasts exact 0.015 SOL, debits pending to 0, records totalSentLamports!
      const mockLive = makeMockConnection({ payerLamports: 400_000_000, recipientLamports: 1_000_000 })
      const liveFlush = await tracker.maybeFlush({
        connection: mockLive.connection,
        signer,
        floorSol: 0.25,
        solUsd: 80,
        execute: true,
      })
      expect(liveFlush.action).toBe('flushed_live')
      expect(liveFlush.simOk).toBe(true)
      expect(liveFlush.broadcast).toBe(true)
      expect(liveFlush.sendLamports).toBe(15_000_000n)
      expect(liveFlush.pendingAfterLamports).toBe(0n)
      expect(liveFlush.payerAfterLamports).toBeGreaterThanOrEqual(BigInt(0.25 * LAMPORTS_PER_SOL))
      expect(liveFlush.recipientDeltaLamports).toBe(15_000_000n)
      expect(mockLive.calls.sigVerify).toBe(true)
      expect(mockLive.calls.send).toBe(1)
      expect(tracker.getPendingLamports()).toBe(0n)
      expect(tracker.getState().totalSentLamports).toBe('15000000')
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true })
    }
  })

  test('CLI flags are optional (disabled by default), fail-closed, and toro-keeper source contains zero hardcoded personal pubkeys or local paths', () => {
    const defaultOpts = parseCliArgs([], {})
    expect(defaultOpts.proceedsSplitRecipient).toBeUndefined()
    expect(defaultOpts.proceedsSplitBps).toBe(DEFAULT_PROCEEDS_SPLIT_BPS)
    expect(defaultOpts.proceedsSplitMinUsd).toBe(DEFAULT_PROCEEDS_SPLIT_MIN_USD)
    expect(defaultOpts.proceedsSplitStatePath).toBeUndefined()

    const recipient = Keypair.generate().publicKey
    const parsed = parseCliArgs(
      [
        '--proceeds-split-recipient',
        recipient.toBase58(),
        '--proceeds-split-bps',
        '100',
        '--proceeds-split-min-usd',
        '1.10',
        '--proceeds-split-state',
        '/tmp/custom_split.json',
      ],
      {},
    )
    expect(parsed.proceedsSplitRecipient?.equals(recipient)).toBe(true)
    expect(parsed.proceedsSplitBps).toBe(100)
    expect(parsed.proceedsSplitMinUsd).toBe(1.1)
    expect(parsed.proceedsSplitStatePath).toBe('/tmp/custom_split.json')

    // Fail-closed validation
    expect(() => parseCliArgs(['--proceeds-split-recipient', PublicKey.default.toBase58()], {})).toThrow()
    expect(() => parseCliArgs(['--proceeds-split-recipient', 'not-base58'], {})).toThrow()
    expect(() => parseCliArgs(['--proceeds-split-bps', '-1'], {})).toThrow()
    expect(() => parseCliArgs(['--proceeds-split-bps', '5001'], {})).toThrow()
    expect(() => parseCliArgs(['--proceeds-split-bps', '12.5'], {})).toThrow()
    expect(() => parseCliArgs(['--proceeds-split-min-usd', '0.50'], {})).toThrow()

    // Public repo hygiene across ALL src/*.ts files in packages/toro-keeper (zero personal paths, keys, or hardcoded split recipients)
    const srcDir = path.resolve(path.dirname(new URL(import.meta.url).pathname), '../src')
    const forbiddenHomePrefix = ['', 'Users', ''].join('/')
    const forbiddenQueryKey = ['api', 'key='].join('-')
    for (const file of fs.readdirSync(srcDir).filter((f) => f.endsWith('.ts'))) {
      const content = fs.readFileSync(path.join(srcDir, file), 'utf8')
      expect(content).not.toContain(forbiddenHomePrefix)
      expect(content).not.toContain(forbiddenQueryKey)
    }
    const splitSrc = fs.readFileSync(path.join(srcDir, 'proceeds_split.ts'), 'utf8')
    expect(splitSrc).not.toMatch(/new PublicKey\(['"][1-9A-HJ-NP-Za-km-z]{32,44}['"]\)/)
  })
})
