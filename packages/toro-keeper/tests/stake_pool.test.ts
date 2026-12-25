import { describe, expect, test } from 'bun:test'
import { PublicKey, SYSVAR_CLOCK_PUBKEY, SYSVAR_STAKE_HISTORY_PUBKEY, TransactionInstruction } from '@solana/web3.js'
import { STAKE_PROGRAM_ID, TOKEN_2022_PROGRAM_ID, TOROSOL_MANAGER_FEE_ATA, TOROSOL_MINT, TOROSOL_RESERVE_STAKE } from '../src/constants.js'
import {
  MAX_VALIDATORS_PER_UPDATE,
  ValidatorEntry,
  buildUpdateValidatorListBalanceIx,
  decodeClock,
  decodeEpochRewardsActive,
  decodeStakePool,
  decodeValidatorList,
  planPoolEpochUpdate,
} from '../src/stake_pool.js'
import fixture from './fixtures/torosol_pool.json'

const pool = decodeStakePool(
  new PublicKey(fixture.pool),
  new PublicKey(fixture.program),
  Buffer.from(fixture.poolData, 'base64'),
)
const validators = decodeValidatorList(Buffer.from(fixture.listData, 'base64'))
const at = (epoch: bigint): ValidatorEntry[] => validators.map((v) => ({ ...v, lastUpdateEpoch: epoch }))
const kinds = (plan: TransactionInstruction[][]) => plan.map((tx) => tx.map((ix) => ix.data[0]))

describe('stake pool epoch update (toroSOL accounts read from mainnet)', () => {
  test('decodes the pool and its validators', () => {
    expect(pool.poolMint.equals(TOROSOL_MINT)).toBe(true)
    expect(pool.reserveStake.equals(TOROSOL_RESERVE_STAKE)).toBe(true)
    expect(pool.managerFeeAccount.equals(TOROSOL_MANAGER_FEE_ATA)).toBe(true)
    expect(pool.tokenProgram.equals(TOKEN_2022_PROGRAM_ID)).toBe(true)
    expect(pool.validatorList.toBase58()).toBe(fixture.validatorList)
    expect(pool.lastUpdateEpoch).toBe(1123n)
    expect(pool.poolTokenSupply).toBe(6_087_208_422n)
    expect(validators.length).toBe(2)
    expect(validators.every((v) => v.lastUpdateEpoch === 1123n && v.status === 0)).toBe(true)
  })

  test('stale pool: validators first, then the total, then the clean-up, in one transaction', () => {
    const plan = planPoolEpochUpdate(pool, validators, 1124n)
    expect(kinds(plan)).toEqual([[6, 7, 8]])
    const [list, balance, cleanup] = plan[0]!
    expect([...list!.data]).toEqual([6, 0, 0, 0, 0, 0])
    expect(list!.keys.length).toBe(7 + 2 * validators.length)
    expect(list!.keys.slice(0, 7).map((k) => k.pubkey.toBase58())).toEqual(
      [
        pool.address,
        pool.withdrawAuthority,
        pool.validatorList,
        pool.reserveStake,
        SYSVAR_CLOCK_PUBKEY,
        SYSVAR_STAKE_HISTORY_PUBKEY,
        STAKE_PROGRAM_ID,
      ].map((k) => k.toBase58()),
    )
    expect(balance!.keys.length).toBe(7)
    expect(cleanup!.keys.length).toBe(2)
    // Permissionless: nobody has to sign except whoever pays the fee.
    expect(plan.flat().some((ix) => ix.keys.some((k) => k.isSigner))).toBe(false)
  })

  test('nothing to do once the pool is current', () => {
    expect(planPoolEpochUpdate(pool, validators, 1123n)).toEqual([])
  })

  test('skips the validator step when all entries are current already', () => {
    expect(kinds(planPoolEpochUpdate(pool, at(1124n), 1124n))).toEqual([[7, 8]])
  })

  test('a pool without validators needs only the total', () => {
    expect(kinds(planPoolEpochUpdate(pool, [], 1124n))).toEqual([[7]])
  })

  test("the launch program's own crank can take the place of instruction 7", () => {
    const own = new TransactionInstruction({ programId: pool.program, keys: [], data: Buffer.from([50]) })
    expect(kinds(planPoolEpochUpdate(pool, validators, 1124n, own))).toEqual([[6, 50, 8]])
  })

  test('large lists are split and only stale parts are sent', () => {
    const many = Array.from({ length: MAX_VALIDATORS_PER_UPDATE * 2 + 1 }, (_, i) => ({
      ...validators[0]!,
      lastUpdateEpoch: i >= MAX_VALIDATORS_PER_UPDATE && i < MAX_VALIDATORS_PER_UPDATE * 2 ? 1124n : 1123n,
    }))
    const plan = planPoolEpochUpdate(pool, many, 1124n)
    expect(kinds(plan)).toEqual([[6], [6, 7, 8]])
    expect(plan[0]![0]!.data.readUInt32LE(1)).toBe(0)
    expect(plan[1]![0]!.data.readUInt32LE(1)).toBe(MAX_VALIDATORS_PER_UPDATE * 2)
    expect(buildUpdateValidatorListBalanceIx(pool, many.slice(0, 20), 0).keys.length).toBeLessThanOrEqual(64)
  })

  test('rejects accounts that are something else', () => {
    expect(() => decodeStakePool(pool.address, pool.program, Buffer.alloc(611))).toThrow()
    expect(() => decodeValidatorList(Buffer.from([1, 0, 0, 0, 0, 0, 0, 0, 0]))).toThrow()
    const short = Buffer.from(fixture.listData, 'base64').subarray(0, 100)
    expect(() => decodeValidatorList(short)).toThrow()
  })
})

describe('sysvars', () => {
  test('clock', () => {
    const raw = Buffer.alloc(40)
    raw.writeBigUInt64LE(485_870_041n, 0)
    raw.writeBigUInt64LE(1124n, 16)
    raw.writeBigInt64LE(1_798_217_301n, 32)
    expect(decodeClock(raw)).toEqual({ slot: 485_870_041n, epoch: 1124n, unixTimestamp: 1_798_217_301n })
  })

  test('reward payout flag', () => {
    const raw = Buffer.alloc(81)
    expect(decodeEpochRewardsActive(raw)).toBe(false)
    raw[80] = 1
    expect(decodeEpochRewardsActive(raw)).toBe(true)
    expect(() => decodeEpochRewardsActive(Buffer.alloc(80))).toThrow()
  })
})
