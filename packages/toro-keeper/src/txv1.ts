import crypto from 'crypto'
import bs58 from 'bs58'
import { Keypair, PublicKey, type TransactionInstruction } from '@solana/web3.js'

// =============================================================================
// Solana Transaction v1 (SIMD-0385, 0x81, <= 4,096 B) Bit-Exact Serializer
// Matches torosol/src/lib_v1_atomic_claim.ts & torosol/web/src/lib/txv1.ts
// =============================================================================

export const V1_VERSION_PREFIX = 0x81
export const V1_MAX_TX_BYTES = 4_096
export const V1_CFG_PRIORITY_FEE = 0x03
export const V1_CFG_CU_LIMIT = 0x04
export const V1_CFG_LOADED_ACCOUNTS_DATA_SIZE = 0x08
export const V1_CFG_HEAP_SIZE = 0x10

// PKCS#8 Ed25519 private key prefix for Node crypto.sign(null, ...)
const ED25519_PKCS8_PREFIX = Buffer.from('302e020100300506032b657004220420', 'hex')

export interface V1TxConfig {
  priorityFeeLamports?: number | bigint
  computeUnitLimit?: number
  loadedAccountsDataSizeLimit?: number
  heapSize?: number
}

export interface V1CompiledTransaction {
  version: 1
  messageBytes: Uint8Array
  signedTxBytes: Uint8Array
  signedTxBase64: string
  signatureBase58: string
  totalBytes: number
  numSigners: number
  numReadonlySigners: number
  numReadonlyUnsigned: number
  numAddresses: number
  numInstructions: number
  configMask: number
  fitsV1Limit: boolean
  orderedSigners: PublicKey[]
}

export interface V1WireInspection {
  ok: boolean
  versionByte: number
  isV1: boolean
  totalBytes: number
  fitsV1Limit: boolean
  numSigners: number
  numInstructions: number
  numAddresses: number
  configMask: number
  feePayer: string
  firstSignature: string
}

function writeU16LE(out: number[], v: number): void {
  out.push(v & 0xff, (v >>> 8) & 0xff)
}

function writeU32LE(out: number[], v: number): void {
  out.push(v & 0xff, (v >>> 8) & 0xff, (v >>> 16) & 0xff, (v >>> 24) & 0xff)
}

function writeU64LE(out: number[], v: bigint): void {
  let x = v < 0n ? 0n : v
  for (let i = 0; i < 8; i++) {
    out.push(Number(x & 0xffn))
    x >>= 8n
  }
}

function signEd25519(message: Uint8Array, secretKey64: Uint8Array): Uint8Array {
  const seed32 = Buffer.from(secretKey64.subarray(0, 32))
  const pkcs8 = Buffer.concat([ED25519_PKCS8_PREFIX, seed32])
  const keyObj = crypto.createPrivateKey({ key: pkcs8, format: 'der', type: 'pkcs8' })
  return Uint8Array.from(crypto.sign(null, Buffer.from(message), keyObj))
}

export interface V1CompiledMessage {
  messageBytes: Uint8Array
  orderedSigners: PublicKey[]
  numReadonlySigners: number
  numReadonlyUnsigned: number
  numAddresses: number
  configMask: number
}

/** Compiles the v1 message without any private key. Signatures are appended by the caller. */
export function compileMessageV1(args: {
  feePayer: PublicKey
  recentBlockhash: string
  instructions: TransactionInstruction[]
  config?: V1TxConfig
}): V1CompiledMessage {
  const { feePayer, recentBlockhash, instructions, config } = args
  const feePayerKey = feePayer.toBase58()

  const metaMap = new Map<string, { pubkey: PublicKey; isSigner: boolean; isWritable: boolean }>()
  metaMap.set(feePayerKey, { pubkey: feePayer, isSigner: true, isWritable: true })

  for (const ix of instructions) {
    for (const k of ix.keys) {
      const b58 = k.pubkey.toBase58()
      const existing = metaMap.get(b58)
      if (existing) {
        existing.isSigner = existing.isSigner || k.isSigner
        existing.isWritable = existing.isWritable || k.isWritable
      } else {
        metaMap.set(b58, { pubkey: k.pubkey, isSigner: k.isSigner, isWritable: k.isWritable })
      }
    }
    const progKey = ix.programId.toBase58()
    if (!metaMap.has(progKey)) {
      metaMap.set(progKey, { pubkey: ix.programId, isSigner: false, isWritable: false })
    }
  }

  const writableSigners: PublicKey[] = []
  const readonlySigners: PublicKey[] = []
  const writableNonSigners: PublicKey[] = []
  const readonlyNonSigners: PublicKey[] = []

  for (const [b58, entry] of metaMap.entries()) {
    if (b58 === feePayerKey) continue
    if (entry.isSigner && entry.isWritable) writableSigners.push(entry.pubkey)
    else if (entry.isSigner) readonlySigners.push(entry.pubkey)
    else if (entry.isWritable) writableNonSigners.push(entry.pubkey)
    else readonlyNonSigners.push(entry.pubkey)
  }

  const orderedSigners: PublicKey[] = [feePayer, ...writableSigners, ...readonlySigners]
  const orderedAddresses: PublicKey[] = [...orderedSigners, ...writableNonSigners, ...readonlyNonSigners]
  const indexOf = new Map<string, number>()
  orderedAddresses.forEach((pk, idx) => indexOf.set(pk.toBase58(), idx))

  if (orderedAddresses.length > 255) {
    throw new Error(`TransactionV1 address count exceeds 255: ${orderedAddresses.length}`)
  }
  if (instructions.length > 255) {
    throw new Error(`TransactionV1 instruction count exceeds 255: ${instructions.length}`)
  }

  // Note: Live mainnet SIMD-0385 requires explicit loadedAccountsDataSizeLimit (default 64 MiB)
  // so Agave does not reject with MaxLoadedAccountsDataSizeExceeded!
  const effectiveCfg: V1TxConfig = {
    loadedAccountsDataSizeLimit: 67_108_864,
    ...(config ?? {}),
  }
  let configMask = 0
  const configBytes: number[] = []
  if (effectiveCfg.priorityFeeLamports !== undefined) {
    configMask |= V1_CFG_PRIORITY_FEE
    writeU64LE(configBytes, BigInt(effectiveCfg.priorityFeeLamports))
  }
  if (effectiveCfg.computeUnitLimit !== undefined) {
    configMask |= V1_CFG_CU_LIMIT
    writeU32LE(configBytes, effectiveCfg.computeUnitLimit >>> 0)
  }
  if (effectiveCfg.loadedAccountsDataSizeLimit !== undefined) {
    configMask |= V1_CFG_LOADED_ACCOUNTS_DATA_SIZE
    writeU32LE(configBytes, effectiveCfg.loadedAccountsDataSizeLimit >>> 0)
  }
  if (effectiveCfg.heapSize !== undefined) {
    configMask |= V1_CFG_HEAP_SIZE
    writeU32LE(configBytes, effectiveCfg.heapSize >>> 0)
  }

  const bhBytes = bs58.decode(recentBlockhash)
  if (bhBytes.length !== 32) {
    throw new Error(`Invalid recentBlockhash length: ${bhBytes.length}`)
  }

  const numSigners = orderedSigners.length
  const numReadonlySigners = readonlySigners.length
  const numReadonlyUnsigned = readonlyNonSigners.length

  const msg: number[] = []
  msg.push(V1_VERSION_PREFIX)
  msg.push(numSigners & 0xff)
  msg.push(numReadonlySigners & 0xff)
  msg.push(numReadonlyUnsigned & 0xff)
  writeU32LE(msg, configMask)
  for (let i = 0; i < 32; i++) msg.push(bhBytes[i]!)
  msg.push(instructions.length & 0xff)
  msg.push(orderedAddresses.length & 0xff)

  for (const pk of orderedAddresses) {
    const b = pk.toBytes()
    for (let i = 0; i < 32; i++) msg.push(b[i]!)
  }
  for (const b of configBytes) msg.push(b)

  for (const ix of instructions) {
    const progIdx = indexOf.get(ix.programId.toBase58())
    if (progIdx === undefined) throw new Error('Program address missing from v1 index map')
    msg.push(progIdx & 0xff)
    msg.push(ix.keys.length & 0xff)
    writeU16LE(msg, ix.data.length)
  }

  for (const ix of instructions) {
    for (const k of ix.keys) {
      const idx = indexOf.get(k.pubkey.toBase58())
      if (idx === undefined) throw new Error('Account key missing from v1 index map')
      msg.push(idx & 0xff)
    }
    for (let i = 0; i < ix.data.length; i++) {
      msg.push(ix.data[i]!)
    }
  }

  return {
    messageBytes: Uint8Array.from(msg),
    orderedSigners,
    numReadonlySigners,
    numReadonlyUnsigned,
    numAddresses: orderedAddresses.length,
    configMask,
  }
}

/** Wire bytes with empty signatures: only good for `simulateTransaction` with `sigVerify: false`. */
export function unsignedTransactionV1(message: V1CompiledMessage): Uint8Array {
  const wire = new Uint8Array(message.messageBytes.length + message.orderedSigners.length * 64)
  wire.set(message.messageBytes, 0)
  return wire
}

export function compileAndSignTransactionV1(args: {
  feePayer: Keypair
  recentBlockhash: string
  instructions: TransactionInstruction[]
  extraSigners?: Keypair[]
  config?: V1TxConfig
}): V1CompiledTransaction {
  const { feePayer, recentBlockhash, instructions, extraSigners = [], config } = args
  const compiled = compileMessageV1({ feePayer: feePayer.publicKey, recentBlockhash, instructions, config })
  const { messageBytes, orderedSigners } = compiled
  const numSigners = orderedSigners.length

  // Map signer pubkeys -> Keypairs and append 64-byte signatures directly after message bytes (SIMD-0385)
  const signerByPubkey = new Map<string, Keypair>()
  signerByPubkey.set(feePayer.publicKey.toBase58(), feePayer)
  for (const s of extraSigners) signerByPubkey.set(s.publicKey.toBase58(), s)

  const signedTxBytes = new Uint8Array(messageBytes.length + numSigners * 64)
  signedTxBytes.set(messageBytes, 0)

  let firstSig: Uint8Array = new Uint8Array(64)
  for (let i = 0; i < orderedSigners.length; i++) {
    const pkStr = orderedSigners[i]!.toBase58()
    const kp = signerByPubkey.get(pkStr)
    if (!kp) throw new Error(`Missing signer keypair for ${pkStr}`)
    const sig = signEd25519(messageBytes, kp.secretKey)
    signedTxBytes.set(sig, messageBytes.length + i * 64)
    if (i === 0) firstSig = sig
  }

  const totalBytes = signedTxBytes.length
  return {
    version: 1,
    messageBytes,
    signedTxBytes,
    signedTxBase64: Buffer.from(signedTxBytes).toString('base64'),
    signatureBase58: bs58.encode(firstSig),
    totalBytes,
    numSigners,
    numReadonlySigners: compiled.numReadonlySigners,
    numReadonlyUnsigned: compiled.numReadonlyUnsigned,
    numAddresses: compiled.numAddresses,
    numInstructions: instructions.length,
    configMask: compiled.configMask,
    fitsV1Limit: totalBytes <= V1_MAX_TX_BYTES,
    orderedSigners,
  }
}

export function inspectTransactionV1Wire(rawTx: Uint8Array): V1WireInspection {
  if (rawTx.length < 42 + 32 + 64) {
    return {
      ok: false,
      versionByte: rawTx[0] ?? 0,
      isV1: false,
      totalBytes: rawTx.length,
      fitsV1Limit: false,
      numSigners: 0,
      numInstructions: 0,
      numAddresses: 0,
      configMask: 0,
      feePayer: '',
      firstSignature: '',
    }
  }
  const view = new DataView(rawTx.buffer, rawTx.byteOffset, rawTx.byteLength)
  const versionByte = rawTx[0]!
  const numSigners = rawTx[1]!
  const configMask = view.getUint32(4, true)
  const numInstructions = rawTx[40]!
  const numAddresses = rawTx[41]!
  const feePayer = new PublicKey(rawTx.subarray(42, 74)).toBase58()
  const sigStart = rawTx.length - numSigners * 64
  const firstSignature = sigStart >= 42 ? bs58.encode(rawTx.subarray(sigStart, sigStart + 64)) : ''
  const isV1 = versionByte === V1_VERSION_PREFIX
  const fitsV1Limit = rawTx.length <= V1_MAX_TX_BYTES
  return {
    ok: isV1 && fitsV1Limit && numSigners >= 1 && numAddresses >= 1,
    versionByte,
    isV1,
    totalBytes: rawTx.length,
    fitsV1Limit,
    numSigners,
    numInstructions,
    numAddresses,
    configMask,
    feePayer,
    firstSignature,
  }
}
