import { PublicKey, SYSVAR_CLOCK_PUBKEY, SYSVAR_STAKE_HISTORY_PUBKEY, TransactionInstruction } from '@solana/web3.js'
import { STAKE_PROGRAM_ID, deriveStakePoolWithdrawAuthority } from './constants.js'

// =============================================================================
// Epoch updates for SPL stake pools (toroSOL and every launched LST)
//
// A stake pool refuses deposits, withdrawals and a correct price until somebody has
// updated it in the current epoch. Three permissionless instructions do that:
//   6 UpdateValidatorListBalance      reads every validator stake account
//   7 UpdateStakePoolBalance          totals them and copies the mint's supply
//   8 CleanupRemovedValidatorEntries  drops validators that were removed
// 7 fails while any validator entry is older than the current epoch, so 6 goes first.
// =============================================================================

export const STAKE_POOL_ACCOUNT_TYPE = 1
export const VALIDATOR_LIST_ACCOUNT_TYPE = 2
export const VALIDATOR_ENTRY_SIZE = 73
const VALIDATOR_LIST_HEADER_SIZE = 9
const STAKE_POOL_DECODE_MIN_SIZE = 282

/** Two accounts per validator: 20 keeps one transaction well below the 64 account limit. */
export const MAX_VALIDATORS_PER_UPDATE = 20

export interface StakePoolView {
  address: PublicKey
  program: PublicKey
  manager: PublicKey
  withdrawAuthority: PublicKey
  validatorList: PublicKey
  reserveStake: PublicKey
  poolMint: PublicKey
  managerFeeAccount: PublicKey
  tokenProgram: PublicKey
  totalLamports: bigint
  poolTokenSupply: bigint
  lastUpdateEpoch: bigint
}

export interface ValidatorEntry {
  voteAccount: PublicKey
  activeStakeLamports: bigint
  transientStakeLamports: bigint
  lastUpdateEpoch: bigint
  transientSeed: bigint
  validatorSeed: number
  /** 0 is active. Anything else is on its way out of the pool. */
  status: number
}

function asBuffer(data: Uint8Array): Buffer {
  return Buffer.isBuffer(data) ? data : Buffer.from(data.buffer, data.byteOffset, data.byteLength)
}

function u64le(value: bigint): Buffer {
  const out = Buffer.alloc(8)
  out.writeBigUInt64LE(value)
  return out
}

export function decodeStakePool(address: PublicKey, program: PublicKey, raw: Uint8Array): StakePoolView {
  const d = asBuffer(raw)
  if (d.length < STAKE_POOL_DECODE_MIN_SIZE || d[0] !== STAKE_POOL_ACCOUNT_TYPE) {
    throw new Error(`Not an initialized stake pool: ${address.toBase58()}`)
  }
  const key = (offset: number) => new PublicKey(d.subarray(offset, offset + 32))
  return {
    address,
    program,
    manager: key(1),
    withdrawAuthority: deriveStakePoolWithdrawAuthority(address, program)[0],
    validatorList: key(98),
    reserveStake: key(130),
    poolMint: key(162),
    managerFeeAccount: key(194),
    tokenProgram: key(226),
    totalLamports: d.readBigUInt64LE(258),
    poolTokenSupply: d.readBigUInt64LE(266),
    lastUpdateEpoch: d.readBigUInt64LE(274),
  }
}

export function decodeValidatorList(raw: Uint8Array): ValidatorEntry[] {
  const d = asBuffer(raw)
  if (d.length < VALIDATOR_LIST_HEADER_SIZE || d[0] !== VALIDATOR_LIST_ACCOUNT_TYPE) {
    throw new Error('Not an initialized validator list')
  }
  const count = d.readUInt32LE(5)
  if (d.length < VALIDATOR_LIST_HEADER_SIZE + count * VALIDATOR_ENTRY_SIZE) {
    throw new Error(`Validator list is shorter than its ${count} entries`)
  }
  const entries: ValidatorEntry[] = []
  for (let i = 0; i < count; i += 1) {
    const at = VALIDATOR_LIST_HEADER_SIZE + i * VALIDATOR_ENTRY_SIZE
    entries.push({
      activeStakeLamports: d.readBigUInt64LE(at),
      transientStakeLamports: d.readBigUInt64LE(at + 8),
      lastUpdateEpoch: d.readBigUInt64LE(at + 16),
      transientSeed: d.readBigUInt64LE(at + 24),
      validatorSeed: d.readUInt32LE(at + 36),
      status: d[at + 40]!,
      voteAccount: new PublicKey(d.subarray(at + 41, at + 73)),
    })
  }
  return entries
}

export function deriveValidatorStakeAddress(pool: StakePoolView, entry: ValidatorEntry): PublicKey {
  const seeds = [entry.voteAccount.toBuffer(), pool.address.toBuffer()]
  if (entry.validatorSeed !== 0) {
    const seed = Buffer.alloc(4)
    seed.writeUInt32LE(entry.validatorSeed)
    seeds.push(seed)
  }
  return PublicKey.findProgramAddressSync(seeds, pool.program)[0]
}

export function deriveTransientStakeAddress(pool: StakePoolView, entry: ValidatorEntry): PublicKey {
  return PublicKey.findProgramAddressSync(
    [Buffer.from('transient'), entry.voteAccount.toBuffer(), pool.address.toBuffer(), u64le(entry.transientSeed)],
    pool.program,
  )[0]
}

const ro = (pubkey: PublicKey) => ({ pubkey, isSigner: false, isWritable: false })
const rw = (pubkey: PublicKey) => ({ pubkey, isSigner: false, isWritable: true })

/** `entries` must be consecutive entries of the list, beginning at `startIndex`. */
export function buildUpdateValidatorListBalanceIx(
  pool: StakePoolView,
  entries: ValidatorEntry[],
  startIndex: number,
): TransactionInstruction {
  const data = Buffer.alloc(6)
  data[0] = 6
  data.writeUInt32LE(startIndex, 1)
  data[5] = 0 // no_merge = false: finished transient stake may merge back
  return new TransactionInstruction({
    programId: pool.program,
    keys: [
      ro(pool.address),
      ro(pool.withdrawAuthority),
      rw(pool.validatorList),
      rw(pool.reserveStake),
      ro(SYSVAR_CLOCK_PUBKEY),
      ro(SYSVAR_STAKE_HISTORY_PUBKEY),
      ro(STAKE_PROGRAM_ID),
      ...entries.flatMap((e) => [rw(deriveValidatorStakeAddress(pool, e)), rw(deriveTransientStakeAddress(pool, e))]),
    ],
    data,
  })
}

export function buildUpdateStakePoolBalanceIx(pool: StakePoolView): TransactionInstruction {
  return new TransactionInstruction({
    programId: pool.program,
    keys: [
      rw(pool.address),
      ro(pool.withdrawAuthority),
      rw(pool.validatorList),
      ro(pool.reserveStake),
      rw(pool.managerFeeAccount),
      rw(pool.poolMint),
      ro(pool.tokenProgram),
    ],
    data: Buffer.from([7]),
  })
}

export function buildCleanupRemovedValidatorEntriesIx(pool: StakePoolView): TransactionInstruction {
  return new TransactionInstruction({
    programId: pool.program,
    keys: [ro(pool.address), rw(pool.validatorList)],
    data: Buffer.from([8]),
  })
}

/**
 * Transactions (as instruction lists, in order) that bring a pool to `epoch`.
 * Empty when the pool is current. `balanceIx` replaces the plain UpdateStakePoolBalance,
 * e.g. with the launch program's own epoch crank.
 */
export function planPoolEpochUpdate(
  pool: StakePoolView,
  validators: ValidatorEntry[],
  epoch: bigint,
  balanceIx: TransactionInstruction = buildUpdateStakePoolBalanceIx(pool),
): TransactionInstruction[][] {
  if (pool.lastUpdateEpoch >= epoch) return []
  const updates: TransactionInstruction[] = []
  for (let start = 0; start < validators.length; start += MAX_VALIDATORS_PER_UPDATE) {
    const chunk = validators.slice(start, start + MAX_VALIDATORS_PER_UPDATE)
    if (chunk.some((e) => e.lastUpdateEpoch < epoch)) {
      updates.push(buildUpdateValidatorListBalanceIx(pool, chunk, start))
    }
  }
  const last = updates.pop()
  const finish = [
    ...(last ? [last] : []),
    balanceIx,
    ...(validators.length > 0 ? [buildCleanupRemovedValidatorEntriesIx(pool)] : []),
  ]
  return [...updates.map((ix) => [ix]), finish]
}

// =============================================================================
// Sysvars: one getMultipleAccounts call tells epoch, time and reward payout state
// =============================================================================

export const SYSVAR_EPOCH_REWARDS_PUBKEY = new PublicKey('SysvarEpochRewards1111111111111111111111111')

export interface ClockView {
  slot: bigint
  epoch: bigint
  unixTimestamp: bigint
}

export function decodeClock(raw: Uint8Array): ClockView {
  const d = asBuffer(raw)
  if (d.length < 40) throw new Error('Clock sysvar is too short')
  return { slot: d.readBigUInt64LE(0), epoch: d.readBigUInt64LE(16), unixTimestamp: d.readBigInt64LE(32) }
}

/**
 * True while the network still pays out the last epoch's staking rewards. An update in that
 * window would record stake balances without them, so the keeper waits the few minutes.
 */
export function decodeEpochRewardsActive(raw: Uint8Array): boolean {
  const d = asBuffer(raw)
  if (d.length < 81) throw new Error('EpochRewards sysvar is too short')
  return d[80] === 1
}
