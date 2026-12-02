import { describe, expect, test } from 'bun:test'
import { Connection, Keypair, PublicKey } from '@solana/web3.js'
import { TOKEN_2022_PROGRAM_ID, getTransferFeeConfig, unpackMint } from '@solana/spl-token'
import { resolveTransferFeeSchedule, scanMintWithheldAccounts } from '../src/discovery.js'

/**
 * Construct a valid Token-2022 Mint account buffer with a TransferFeeConfig TLV extension:
 *   - 82 bytes standard Mint header
 *   - 83 bytes zero padding up to byte 165 (AccountType::Mint = 1 at offset 165)
 *   - TLV type=1 (TransferFeeConfig), len=108
 */
function buildMockT22MintWithTransferFee(args: {
  decimals?: number
  supply?: bigint
  olderEpoch: bigint
  olderFeeBps: number
  newerEpoch: bigint
  newerFeeBps: number
  withheldAmount?: bigint
}): Buffer {
  const buf = Buffer.alloc(166 + 4 + 108)
  // Standard Mint layout (82 bytes)
  buf.writeUInt32LE(0, 0) // mintAuthorityOption = None
  buf.writeBigUInt64LE(args.supply ?? 1_000_000_000n, 36)
  buf[44] = args.decimals ?? 9
  buf[45] = 1 // isInitialized = true
  buf.writeUInt32LE(0, 46) // freezeAuthorityOption = None
  // AccountType::Mint = 1 at byte 165
  buf[165] = 1
  // Extension TLV header at byte 166: type = 1 (TransferFeeConfig), length = 108
  buf.writeUInt16LE(1, 166)
  buf.writeUInt16LE(108, 168)
  const bodyOff = 170
  // transferFeeConfigAuthority (0..32) + withdrawWithheldAuthority (32..64) = zeroed
  buf.writeBigUInt64LE(args.withheldAmount ?? 500_000n, bodyOff + 64)
  // olderTransferFee: epoch (u64), maximumFee (u64), transferFeeBasisPoints (u16)
  buf.writeBigUInt64LE(args.olderEpoch, bodyOff + 72)
  buf.writeBigUInt64LE(1_000_000_000n, bodyOff + 80)
  buf.writeUInt16LE(args.olderFeeBps, bodyOff + 88)
  // newerTransferFee: epoch (u64), maximumFee (u64), transferFeeBasisPoints (u16)
  buf.writeBigUInt64LE(args.newerEpoch, bodyOff + 90)
  buf.writeBigUInt64LE(1_000_000_000n, bodyOff + 98)
  buf.writeUInt16LE(args.newerFeeBps, bodyOff + 106)
  return buf
}

describe('Epoch 1103/1104 MintWithheldSummary activeFeeBps vs scheduledFeeBps alignment (#975 item #4)', () => {
  test('resolveTransferFeeSchedule switches cleanly at newerEpoch for 200->300bp and 200->150bp', () => {
    const mintPk = Keypair.generate().publicKey
    const dataUp = buildMockT22MintWithTransferFee({
      olderEpoch: 1101n,
      olderFeeBps: 200,
      newerEpoch: 1103n,
      newerFeeBps: 300,
    })
    const unpackedUp = unpackMint(
      mintPk,
      { data: dataUp, executable: false, lamports: 1_000_000, owner: TOKEN_2022_PROGRAM_ID },
      TOKEN_2022_PROGRAM_ID,
    )
    const cfgUp = getTransferFeeConfig(unpackedUp)

    expect(resolveTransferFeeSchedule(cfgUp, 1102)).toEqual({
      activeFeeBps: 200,
      activeMaxFee: 1_000_000_000n,
      scheduledFeeBps: 300,
      newerEpoch: 1103n,
    })
    expect(resolveTransferFeeSchedule(cfgUp, 1103)).toEqual({
      activeFeeBps: 300,
      activeMaxFee: 1_000_000_000n,
      scheduledFeeBps: 300,
      newerEpoch: 1103n,
    })

    // Step-down schedule (toroUSDC / toro2USDC / toroLST-ARpP: 200 -> 150 at Ep 1103)
    const dataDown = buildMockT22MintWithTransferFee({
      olderEpoch: 1101n,
      olderFeeBps: 200,
      newerEpoch: 1103n,
      newerFeeBps: 150,
    })
    const unpackedDown = unpackMint(
      mintPk,
      { data: dataDown, executable: false, lamports: 1_000_000, owner: TOKEN_2022_PROGRAM_ID },
      TOKEN_2022_PROGRAM_ID,
    )
    const cfgDown = getTransferFeeConfig(unpackedDown)
    expect(resolveTransferFeeSchedule(cfgDown, 1102)).toEqual({
      activeFeeBps: 200,
      activeMaxFee: 1_000_000_000n,
      scheduledFeeBps: 150,
      newerEpoch: 1103n,
    })
    expect(resolveTransferFeeSchedule(cfgDown, 1103)).toEqual({
      activeFeeBps: 150,
      activeMaxFee: 1_000_000_000n,
      scheduledFeeBps: 150,
      newerEpoch: 1103n,
    })
    expect(resolveTransferFeeSchedule(null, 1102)).toEqual({
      activeFeeBps: 0,
      activeMaxFee: 0n,
      scheduledFeeBps: 0,
      newerEpoch: 0n,
    })
  })

  test('scanMintWithheldAccounts aligns transferFeeBps === activeFeeBps and exposes scheduledFeeBps & newerEpoch', async () => {
    const mintPk = Keypair.generate().publicKey
    const mintBuf = buildMockT22MintWithTransferFee({
      decimals: 9,
      supply: 5_000_000_000n,
      olderEpoch: 1102n,
      olderFeeBps: 150,
      newerEpoch: 1104n,
      newerFeeBps: 237,
      withheldAmount: 123_456n,
    })

    const mockConn = {
      getAccountInfo: async (_pk: PublicKey) => ({
        data: mintBuf,
        executable: false,
        lamports: 2_000_000,
        owner: TOKEN_2022_PROGRAM_ID,
      }),
      getProgramAccounts: async () => [],
    } as unknown as Connection

    // Before Ep 1104 (Ep 1102): active is 150bp, scheduled is 237bp @ Ep 1104
    const res1102 = await scanMintWithheldAccounts(mockConn, mintPk, 1102)
    expect(res1102).not.toBeNull()
    expect(res1102!.transferFeeBps).toBe(150)
    expect(res1102!.activeFeeBps).toBe(150)
    expect(res1102!.scheduledFeeBps).toBe(237)
    expect(res1102!.newerEpoch).toBe(1104n)
    expect(res1102!.safetySnapshot?.activeFeeBps).toBe(150)
    expect(res1102!.mintWithheld).toBe(123_456n)

    // At Ep 1104: active flips cleanly to 237bp
    const res1104 = await scanMintWithheldAccounts(mockConn, mintPk, 1104)
    expect(res1104!.transferFeeBps).toBe(237)
    expect(res1104!.activeFeeBps).toBe(237)
    expect(res1104!.scheduledFeeBps).toBe(237)
    expect(res1104!.newerEpoch).toBe(1104n)
    expect(res1104!.safetySnapshot?.activeFeeBps).toBe(237)
  })
})
