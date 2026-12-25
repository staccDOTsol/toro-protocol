import { describe, expect, test } from 'bun:test'
import { PublicKey } from '@solana/web3.js'
import { TOKEN_2022_PROGRAM_ID } from '../src/constants.js'
import {
  NAV_WRAP_MAX_SOURCES,
  NAV_WRAP_PROGRAM_ID,
  NAV_WRAP_REGISTRY_SIZE,
  buildNavWrapCrankFeesIx,
  decodeNavWrapRegistry,
  deriveNavWrapAuthority,
  deriveNavWrapRegistry,
  navWrapBurnValue,
  resolveNavWrapCoin,
} from '../src/nav_wrap.js'

// tUSDC as it stands on mainnet.
const mint = new PublicKey('4RnKJDZ3EKsWnFqQ5zVgFeZfuf9WPFLfX8ZG7uRzSkHf')
const authority = new PublicKey('DFTin2LRMUeUhR5Ze2YptKf2pkr627RS27aUenRotZig')
const feeAccount = new PublicKey('D7pP8gKDSY5XwSPHd9i1eLurqmxe9drymWoK3Dq76ZF4')
const registry = new PublicKey('6ij2CkmVqEas5q8fvoKaZycibDfw3rRnmgozJf9UravA')
const escrow = new PublicKey('7j5ujZ5i7daRMz1xzEFEUgEmC4xbm5N8Mese1xbH7Fcy')
const usdc = new PublicKey('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v')

const [, bump] = deriveNavWrapAuthority(mint)
const raw = Buffer.alloc(NAV_WRAP_REGISTRY_SIZE)
usdc.toBuffer().copy(raw, 0)
escrow.toBuffer().copy(raw, 32)
raw[128] = bump
raw[129] = 6

describe('coins of the second wrap program', () => {
  test('addresses follow from the mint', () => {
    expect(deriveNavWrapAuthority(mint)[0].equals(authority)).toBe(true)
    expect(deriveNavWrapRegistry(mint).equals(registry)).toBe(true)
  })

  test('registry account', () => {
    const entry = decodeNavWrapRegistry(registry, raw)
    expect(entry).toMatchObject({ authorityBump: bump, decimals: 6 })
    expect([entry.unwrappedMint, entry.escrow].map(String)).toEqual([usdc, escrow].map(String))
    expect(() => decodeNavWrapRegistry(registry, raw.subarray(1))).toThrow('Not a wrap registry account')
  })

  test('the coin is found through its escrow, and a coin that does not fit its registry is refused', async () => {
    const tokenAccount = Buffer.alloc(165)
    usdc.toBuffer().copy(tokenAccount, 0)
    authority.toBuffer().copy(tokenAccount, 32)
    const connection = (mints: PublicKey[]) =>
      ({
        getAccountInfo: async () => ({ data: tokenAccount }),
        getProgramAccounts: async () => mints.map((m) => ({ pubkey: feeAccount, account: { data: m.toBuffer() } })),
      }) as any
    const coin = await resolveNavWrapCoin(connection([usdc, mint]), decodeNavWrapRegistry(registry, raw))
    expect([coin!.wrappedMint, coin!.authority, coin!.feeAccount].map(String)).toEqual([mint, authority, feeAccount].map(String))
    expect(await resolveNavWrapCoin(connection([usdc]), decodeNavWrapRegistry(registry, raw))).toBeNull()
  })

  test('the crank names the coin itself as receiver, so nothing leaves it', () => {
    const sources = Array.from({ length: 12 }, (_, i) => new PublicKey(Buffer.alloc(32, i + 1)))
    const ix = buildNavWrapCrankFeesIx({ wrappedMint: mint, authority, authorityBump: bump, feeAccount }, sources)
    expect(ix.programId.equals(NAV_WRAP_PROGRAM_ID)).toBe(true)
    expect([...ix.data]).toEqual([3, bump])
    expect(ix.keys.slice(0, 5).map((k) => k.pubkey.toBase58())).toEqual([mint, feeAccount, authority, TOKEN_2022_PROGRAM_ID, feeAccount].map(String))
    expect(ix.keys.length).toBe(5 + NAV_WRAP_MAX_SOURCES)
    expect(ix.keys.some((k) => k.isSigner)).toBe(false)
  })

  test('what a run is worth to the remaining holders', () => {
    expect(navWrapBurnValue({ pending: 2_000n, supply: 100_000n, escrowAmount: 50_000n })).toBe(500n)
    expect(navWrapBurnValue({ pending: 19_408n, supply: 100_000n, escrowAmount: 1n })).toBe(0n)
    expect(navWrapBurnValue({ pending: 1n, supply: 0n, escrowAmount: 1n })).toBe(0n)
  })
})
