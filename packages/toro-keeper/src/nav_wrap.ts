import { TransactionInstruction, PublicKey, type Connection } from '@solana/web3.js'
import { getAssociatedTokenAddressSync } from '@solana/spl-token'
import { TOKEN_2022_PROGRAM_ID } from './constants.js'
import { buildMintWithheldSummaryFromAccount, scanMintWithheldSourceAccounts, type WithheldSourceAccount } from './discovery.js'

// =============================================================================
// Coins of the second wrap program (tUSDC and later launches with a high burn)
//
// It has one permissionless crank, instruction 3 CrankFees: collect withheld fees from up to eight
// accounts, burn half and move the other half to the coin's fee account. Nothing leaves the coin:
// what is not burned now is burned by the next runs.
// =============================================================================

export const NAV_WRAP_PROGRAM_ID = new PublicKey('Fwd8W2RJ3ptGutucK1aTUYfe8iXj37WtjQBzUx7awF9K')
export const NAV_WRAP_REGISTRY_SIZE = 136
export const NAV_WRAP_MAX_SOURCES = 8

export interface NavWrapRegistryEntry {
  address: PublicKey
  unwrappedMint: PublicKey
  escrow: PublicKey
  authorityBump: number
  decimals: number
}

export interface NavWrapCoin extends NavWrapRegistryEntry {
  wrappedMint: PublicKey
  authority: PublicKey
  feeAccount: PublicKey
}

export interface NavWrapFees {
  coin: NavWrapCoin
  supply: bigint
  escrowAmount: bigint
  /** Fees in holder accounts, in the mint and in the coin's own fee account. */
  pending: bigint
  sources: WithheldSourceAccount[]
}

export function deriveNavWrapAuthority(wrappedMint: PublicKey, programId = NAV_WRAP_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([Buffer.from('mint_authority'), wrappedMint.toBuffer()], programId)
}

export function deriveNavWrapRegistry(wrappedMint: PublicKey, programId = NAV_WRAP_PROGRAM_ID): PublicKey {
  return PublicKey.findProgramAddressSync([Buffer.from('backpointer'), wrappedMint.toBuffer()], programId)[0]
}

export function decodeNavWrapRegistry(address: PublicKey, raw: Uint8Array): NavWrapRegistryEntry {
  const d = Buffer.from(raw)
  if (d.length !== NAV_WRAP_REGISTRY_SIZE) throw new Error(`Not a wrap registry account: ${address.toBase58()}`)
  return {
    address,
    unwrappedMint: new PublicKey(d.subarray(0, 32)),
    escrow: new PublicKey(d.subarray(32, 64)),
    authorityBump: d[128]!,
    decimals: d[129]!,
  }
}

export function buildNavWrapCrankFeesIx(
  coin: Pick<NavWrapCoin, 'wrappedMint' | 'authority' | 'authorityBump' | 'feeAccount'>,
  sources: PublicKey[],
  programId = NAV_WRAP_PROGRAM_ID,
): TransactionInstruction {
  return new TransactionInstruction({
    programId,
    keys: [
      { pubkey: coin.wrappedMint, isSigner: false, isWritable: true },
      { pubkey: coin.feeAccount, isSigner: false, isWritable: true },
      { pubkey: coin.authority, isSigner: false, isWritable: false },
      { pubkey: TOKEN_2022_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: coin.feeAccount, isSigner: false, isWritable: true },
      ...sources.slice(0, NAV_WRAP_MAX_SOURCES).map((pubkey) => ({ pubkey, isSigner: false, isWritable: true })),
    ],
    data: Buffer.from([3, coin.authorityBump]),
  })
}

/**
 * The registry does not store the wrapped mint. Its authority owns the escrow and also the coin's fee
 * account, whose mint is the one we look for; both addresses that follow from that mint must match.
 */
export async function resolveNavWrapCoin(
  connection: Connection,
  entry: NavWrapRegistryEntry,
  programId = NAV_WRAP_PROGRAM_ID,
): Promise<NavWrapCoin | null> {
  const escrow = await connection.getAccountInfo(entry.escrow, 'confirmed')
  if (!escrow || escrow.data.length < 72) return null
  const authority = new PublicKey(escrow.data.subarray(32, 64))
  // Public nodes ration getTokenAccountsByOwner tightly; the same question as a filter gets an answer.
  const owned = await connection.getProgramAccounts(TOKEN_2022_PROGRAM_ID, {
    commitment: 'confirmed',
    dataSlice: { offset: 0, length: 32 },
    filters: [{ memcmp: { offset: 32, bytes: authority.toBase58() } }],
  })
  for (const row of owned) {
    const wrappedMint = new PublicKey(row.account.data)
    if (!deriveNavWrapRegistry(wrappedMint, programId).equals(entry.address)) continue
    if (!deriveNavWrapAuthority(wrappedMint, programId)[0].equals(authority)) continue
    return {
      ...entry,
      wrappedMint,
      authority,
      feeAccount: getAssociatedTokenAddressSync(wrappedMint, authority, true, TOKEN_2022_PROGRAM_ID),
    }
  }
  return null
}

export async function listNavWrapRegistry(
  connection: Connection,
  programId = NAV_WRAP_PROGRAM_ID,
): Promise<NavWrapRegistryEntry[]> {
  const rows = await connection.getProgramAccounts(programId, {
    commitment: 'confirmed',
    filters: [{ dataSize: NAV_WRAP_REGISTRY_SIZE }],
  })
  return rows.map((row) => decodeNavWrapRegistry(row.pubkey, row.account.data))
}

export async function readNavWrapFees(connection: Connection, coin: NavWrapCoin): Promise<NavWrapFees | null> {
  const [mint, feeAccount, escrow] = await connection.getMultipleAccountsInfo(
    [coin.wrappedMint, coin.feeAccount, coin.escrow],
    'confirmed',
  )
  if (!mint || !feeAccount || !escrow) return null
  const sources = (await scanMintWithheldSourceAccounts(connection, coin.wrappedMint)).slice(0, NAV_WRAP_MAX_SOURCES)
  const summary = buildMintWithheldSummaryFromAccount(coin.wrappedMint, mint, sources)
  if (!summary) return null
  return {
    coin,
    supply: summary.supply,
    escrowAmount: escrow.data.readBigUInt64LE(64),
    pending:
      summary.mintWithheld +
      feeAccount.data.readBigUInt64LE(64) +
      sources.reduce((sum, s) => sum + s.withheldAmount, 0n),
    sources,
  }
}

/** Atoms of the coin underneath that one run would leave to the remaining holders. */
export function navWrapBurnValue(fees: Pick<NavWrapFees, 'pending' | 'supply' | 'escrowAmount'>): bigint {
  if (fees.supply <= 0n) return 0n
  return ((fees.pending / 2n) * fees.escrowAmount) / fees.supply
}
