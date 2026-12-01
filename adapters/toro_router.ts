/**
 * Off-chain TypeScript Quote Engine & Instruction Builder for `toro-protocol`
 * Permissionless Router (`toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG`).
 *
 * Wire-compatible with PR #4 (`okxlabs/Web3-DEX-Router-Solana-V1#4`):
 *   - tag 33: `router_init_referral` (`["fee", lst_mint]`)
 *   - tag 34: `lst_mint_from_wsol`   (`[34, amount_in: u64 LE, min_out: u64 LE]`)
 *   - tag 35: `lst_redeem_to_wsol`   (`[35, amount_in: u64 LE, min_out: u64 LE]`)
 *   - tag 36: `swap_lst_to_lst`      (atomic `LST_A <-> LST_B` via SOL bridge)
 *   - tag 37: `wrap_route`           (PR #694 `escrow / wrapped_supply` wrap)
 *   - tag 38: `unwrap_route`         (PR #694 `escrow / wrapped_supply` unwrap)
 *   - tag 39: `wsol_to_wrapped_lst`  (atomic `wSOL -> LST -> wrapped LST`)
 *   - tag 40: `wrapped_lst_to_wsol`  (atomic `wrapped LST -> LST -> wSOL`)
 *   - tag 41: `route_via_torosol_pool` (atomic `wSOL <-> toroSOL <-> Asset`)
 */

export const TORO_PROTOCOL_PROGRAM_ID =
  'toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG';

export const PINNED_STAKE_POOL_PROGRAMS = new Set([
  'SPoo1Ku8WFXoNDMHPsrGSTSG1Y47rzgn41SLUNakuHy', // SPL Stake Pool
  'SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY', // Sanctum SPL
  'SPMBzsVUuoHA4Jm6KunbsotaahvVikZs1JyTW6iJvbn', // Sanctum SPL Multi
]);

export const TOROSOL_MINT = 'Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt';
export const TOROSOL_STAKE_POOL = '3X1zrKG6mkWPrbKNuBckNEwUKeQkEB3FEcbSAUdzzAfp';
export const WSOL_MINT = 'So11111111111111111111111111111111111111112';

export const ROUTER_TAGS = {
  INIT_REFERRAL: 33,
  LST_MINT_FROM_WSOL: 34,
  LST_REDEEM_TO_WSOL: 35,
  SWAP_LST_TO_LST: 36,
  WRAP_ROUTE: 37,
  UNWRAP_ROUTE: 38,
  WSOL_TO_WRAPPED_LST: 39,
  WRAPPED_LST_TO_WSOL: 40,
  ROUTE_VIA_TOROSOL_POOL: 41,
  INIT_ROUTER_CONFIG: 42,
  CRANK_ROUTER_FEE_LEVER: 43,
  UPDATE_ROUTER_FEE_LEVER: 44,
  RENOUNCE_ROUTER_CREATOR: 45,
  QUOTE_VIEW: 46,
  FLUSH_ROUTER_FEE_VAULT: 47,
} as const;

/** Canonical Solana TransactionV1 (SIMD-0385 `0x81`, max 4,096 bytes) wire cap (#728/#744). */
export const TX_V1_VERSION_BYTE = 0x81;
export const TX_V1_MAX_BYTES = 4_096;
export const TX_V1_CFG_PRIORITY_FEE = 0x03;
export const TX_V1_CFG_CU_LIMIT = 0x04;
export const TX_V1_CFG_LOADED_ACCOUNTS_DATA_SIZE = 0x08;
export const TX_V1_CFG_HEAP_SIZE = 0x10;

export interface TxV1AccountMeta {
  pubkeyBytes: Uint8Array;
  isSigner: boolean;
  isWritable: boolean;
}

export interface TxV1Instruction {
  programIdBytes: Uint8Array;
  keys: TxV1AccountMeta[];
  data: Uint8Array;
}

export interface TxV1Config {
  priorityFeeLamports?: number | bigint;
  computeUnitLimit?: number;
  loadedAccountsDataSizeLimit?: number;
  heapSize?: number;
}

/**
 * Compiles 1+ router instructions into ONE atomic `<= 4,096 B` unsigned Solana
 * `TransactionV1` (SIMD-0385 `0x81`) wire packet, bit-exact with
 * `torosol/src/lib_v1_atomic_claim.ts` (`inspectV1TransactionWire` verified):
 *   [0]        u8      0x81
 *   [1]        u8      numRequiredSignatures
 *   [2]        u8      numReadonlySignedAccounts
 *   [3]        u8      numReadonlyUnsignedAccounts
 *   [4..8]     u32le   configMask
 *   [8..40]    [u8;32] recentBlockhash
 *   [40]       u8      numInstructions
 *   [41]       u8      numAddresses
 *   [42..+32N] staticAddresses (writableSigners[payer first], readonlySigners, writableNonSigners, readonlyNonSigners)
 *   [..+4P]    configValues (priorityFee u64le, cuLimit u32le, loadedDataSize u32le, heapSize u32le)
 *   [..+4M]    ALL instruction headers `[programIdIdx:u8, numAccounts:u8, dataLen:u16le] * M`
 *   [..+sum]   ALL instruction payloads `[accountIndices:u8[], data:u8[]] * M`
 *   [end-64S..end] `[64B]*S` signature slots (zero-filled for unsigned tx)
 */
export function compileUnsignedRouterTxV1(
  feePayerBytes: Uint8Array,
  recentBlockhashBytes: Uint8Array,
  instructions: TxV1Instruction[],
  config?: TxV1Config,
): Uint8Array {
  if (feePayerBytes.length !== 32) {
    throw new Error(`Invalid feePayer length: ${feePayerBytes.length}`);
  }
  if (recentBlockhashBytes.length !== 32) {
    throw new Error(`Invalid recentBlockhash length: ${recentBlockhashBytes.length}`);
  }
  if (instructions.length === 0 || instructions.length > 255) {
    throw new Error(`Invalid TxV1 instruction count: ${instructions.length}`);
  }

  const keyMap = new Map<
    string,
    { bytes: Uint8Array; isSigner: boolean; isWritable: boolean }
  >();
  const hexKey = (b: Uint8Array) =>
    Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
  const addKey = (bytes: Uint8Array, isSigner: boolean, isWritable: boolean) => {
    const k = hexKey(bytes);
    const cur = keyMap.get(k);
    if (!cur) {
      keyMap.set(k, { bytes, isSigner, isWritable });
    } else {
      cur.isSigner = cur.isSigner || isSigner;
      cur.isWritable = cur.isWritable || isWritable;
    }
  };
  addKey(feePayerBytes, true, true);
  for (const ix of instructions) {
    addKey(ix.programIdBytes, false, false);
    for (const k of ix.keys) addKey(k.pubkeyBytes, k.isSigner, k.isWritable);
  }
  const fpHex = hexKey(feePayerBytes);
  const all = Array.from(keyMap.values());
  const wSigners = all.filter((k) => k.isSigner && k.isWritable && hexKey(k.bytes) !== fpHex);
  const rSigners = all.filter((k) => k.isSigner && !k.isWritable && hexKey(k.bytes) !== fpHex);
  const wNon = all.filter((k) => !k.isSigner && k.isWritable);
  const rNon = all.filter((k) => !k.isSigner && !k.isWritable);
  const ordered = [keyMap.get(fpHex)!, ...wSigners, ...rSigners, ...wNon, ...rNon];
  if (ordered.length > 255) {
    throw new Error(`TxV1 static address overflow: ${ordered.length} > 255`);
  }
  const idxMap = new Map<string, number>();
  ordered.forEach((k, i) => idxMap.set(hexKey(k.bytes), i));

  const numReqSigs = 1 + wSigners.length + rSigners.length;
  const numRoSigs = rSigners.length;
  const numRoUnsigned = rNon.length;

  const pushU16 = (arr: number[], v: number) => {
    arr.push(v & 0xff, (v >>> 8) & 0xff);
  };
  const pushU32 = (arr: number[], v: number) => {
    arr.push(v & 0xff, (v >>> 8) & 0xff, (v >>> 16) & 0xff, (v >>> 24) & 0xff);
  };
  const pushU64 = (arr: number[], v: number | bigint) => {
    let x = BigInt(v);
    for (let i = 0; i < 8; i++) {
      arr.push(Number(x & 0xffn));
      x >>= 8n;
    }
  };

  const cfg: TxV1Config = {
    loadedAccountsDataSizeLimit: 67_108_864,
    ...(config ?? {}),
  };
  let configMask = 0;
  const configBytes: number[] = [];
  if (cfg.priorityFeeLamports !== undefined) {
    configMask |= TX_V1_CFG_PRIORITY_FEE;
    pushU64(configBytes, cfg.priorityFeeLamports);
  }
  if (cfg.computeUnitLimit !== undefined) {
    configMask |= TX_V1_CFG_CU_LIMIT;
    pushU32(configBytes, cfg.computeUnitLimit);
  }
  if (cfg.loadedAccountsDataSizeLimit !== undefined) {
    configMask |= TX_V1_CFG_LOADED_ACCOUNTS_DATA_SIZE;
    pushU32(configBytes, cfg.loadedAccountsDataSizeLimit);
  }
  if (cfg.heapSize !== undefined) {
    configMask |= TX_V1_CFG_HEAP_SIZE;
    pushU32(configBytes, cfg.heapSize);
  }

  const out: number[] = [];
  out.push(TX_V1_VERSION_BYTE, numReqSigs, numRoSigs, numRoUnsigned);
  pushU32(out, configMask);
  for (const b of recentBlockhashBytes) out.push(b);
  out.push(instructions.length & 0xff, ordered.length & 0xff);
  for (const k of ordered) for (const b of k.bytes) out.push(b);
  for (const b of configBytes) out.push(b);

  // Pack ALL instruction headers first, then ALL instruction payloads (SIMD-0385 exact layout)
  for (const ix of instructions) {
    out.push(idxMap.get(hexKey(ix.programIdBytes))! & 0xff);
    out.push(ix.keys.length & 0xff);
    pushU16(out, ix.data.length);
  }
  for (const ix of instructions) {
    for (const k of ix.keys) out.push(idxMap.get(hexKey(k.pubkeyBytes))! & 0xff);
    for (const b of ix.data) out.push(b);
  }
  // Trailing unsigned signature slots ([64B] * numReqSigs)
  for (let i = 0; i < numReqSigs * 64; i++) out.push(0);

  const packet = new Uint8Array(out);
  if (packet.length > TX_V1_MAX_BYTES) {
    throw new Error(`TxV1 overflow: ${packet.length} > ${TX_V1_MAX_BYTES} bytes`);
  }
  return packet;
}

export interface StakePoolSnapshot {
  totalLamports: bigint;
  poolTokenSupply: bigint;
  solDepositFeeNum: bigint;
  solDepositFeeDen: bigint;
  solReferralFeePct: number;
  solWithdrawalFeeNum: bigint;
  solWithdrawalFeeDen: bigint;
  t22TransferFeeBps: number;
  t22MaxFee: bigint;
}

export interface WrapVaultSnapshot {
  escrowBalance: bigint;
  wrappedSupply: bigint;
  minInitialWrap: bigint;
  wrapReferralBps: number;
  unwrapFeeBps: number;
  underlyingT22FeeBps: number;
  underlyingT22MaxFee: bigint;
}

export interface RouteQuote {
  amountIn: bigint;
  amountOut: bigint;
  routerFeeLamports: bigint;
  referralFeeTokens: bigint;
  t22TransferFeeWithheld: bigint;
  intermediateSolLamports: bigint;
}

export function isPinnedStakePoolProgram(programId: string): boolean {
  return PINNED_STAKE_POOL_PROGRAMS.has(programId);
}

/** Packs exact PR #4 17-byte payload `[tag, amount_in: u64 LE, min_out: u64 LE]`. */
export function encodeRouterTwoU64(
  tag: number,
  amountIn: bigint,
  minOut: bigint,
): Uint8Array {
  const buf = new Uint8Array(17);
  const view = new DataView(buf.buffer);
  buf[0] = tag & 0xff;
  view.setBigUint64(1, amountIn, true);
  view.setBigUint64(9, minOut, true);
  return buf;
}

/** Packs `route_via_torosol_pool` (tag 41) 34-byte payload. */
export function encodeRouteViaToroSolPool(
  amountIn: bigint,
  minOut: bigint,
  direction: 0 | 1,
  sqrtPriceLimit: bigint,
): Uint8Array {
  const buf = new Uint8Array(34);
  const view = new DataView(buf.buffer);
  buf[0] = ROUTER_TAGS.ROUTE_VIA_TOROSOL_POOL;
  view.setBigUint64(1, amountIn, true);
  view.setBigUint64(9, minOut, true);
  buf[17] = direction;
  view.setBigUint64(18, sqrtPriceLimit & 0xffff_ffff_ffff_ffffn, true);
  view.setBigUint64(26, sqrtPriceLimit >> 64n, true);
  return buf;
}

export const MAX_ROUTER_FEE_BPS = 500;
export const MAX_COMBINED_ROUTER_FEE_BPS = 5_000;

/**
 * Universal PR #1508 additive router fee composition (`#999`):
 * `min(min(baseBps, 500) + slotRefBps, 5_000)`.
 * Casual humans (`slotRefBps === 0`) pay exact realtime `router_fee_lever.current_bps`;
 * repeat bots pay `baseBps + slotRefBps` burned 100% into the `burnt-toroSOL` sink.
 */
export function composeRouterEffectiveBps(
  baseBps: number,
  slotRefBps: number,
): number {
  const base = Math.max(0, Math.min(Math.trunc(baseBps), MAX_ROUTER_FEE_BPS));
  const srf = Math.max(0, Math.trunc(slotRefBps));
  return Math.min(base + srf, MAX_COMBINED_ROUTER_FEE_BPS);
}

export function calcT22TransferFee(
  amount: bigint,
  feeBps: number,
  maxFee: bigint,
): bigint {
  if (amount <= 0n || feeBps <= 0) return 0n;
  if (feeBps >= 10_000) return amount < maxFee ? amount : maxFee;
  const raw = (amount * BigInt(feeBps) + 9_999n) / 10_000n;
  const capped = raw < maxFee ? raw : maxFee;
  return capped < amount ? capped : amount;
}

function splFeeFloor(amount: bigint, num: bigint, den: bigint): bigint {
  if (amount <= 0n || num <= 0n || den <= 0n) return 0n;
  const v = (amount * num) / den;
  return v < amount ? v : amount;
}

function splFeeCeil(amount: bigint, num: bigint, den: bigint): bigint {
  if (amount <= 0n || num <= 0n || den <= 0n) return 0n;
  const v = (amount * num + den - 1n) / den;
  return v < amount ? v : amount;
}

/** Decodes live SPL / Sanctum StakePool bytes into a `StakePoolSnapshot`. */
export function decodeStakePoolSnapshot(
  data: Uint8Array,
  t22TransferFeeBps = 0,
  t22MaxFee = 0n,
): StakePoolSnapshot {
  if (data.length < 331 || data[0] !== 1) {
    throw new Error('Invalid SPL StakePool header');
  }
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
  const totalLamports = view.getBigUint64(258, true);
  const poolTokenSupply = view.getBigUint64(266, true);

  let o = 330;
  const readFee = (): [bigint, bigint] => {
    const den = view.getBigUint64(o, true);
    const num = view.getBigUint64(o + 8, true);
    o += 16;
    return [num, den];
  };
  const skipFuture = () => {
    const t = data[o++];
    if (t === 1 || t === 2) readFee();
  };
  const skipOptKey = () => {
    const t = data[o++];
    if (t === 1) o += 32;
  };

  readFee(); // epoch_fee
  skipFuture(); // next_epoch_fee
  skipOptKey(); // preferred_deposit_validator
  skipOptKey(); // preferred_withdraw_validator
  readFee(); // stake_deposit_fee
  readFee(); // stake_withdrawal_fee
  skipFuture(); // next_stake_withdrawal_fee
  o += 1; // stake_referral_fee
  skipOptKey(); // sol_deposit_authority
  const [solDepositFeeNum, solDepositFeeDen] = readFee();
  const solReferralFeePct = data[o++];
  skipOptKey(); // sol_withdraw_authority
  const [solWithdrawalFeeNum, solWithdrawalFeeDen] = readFee();

  return {
    totalLamports,
    poolTokenSupply,
    solDepositFeeNum,
    solDepositFeeDen,
    solReferralFeePct,
    solWithdrawalFeeNum,
    solWithdrawalFeeDen,
    t22TransferFeeBps,
    t22MaxFee,
  };
}

export function quoteLstMintFromWsol(
  amountInLamports: bigint,
  pool: StakePoolSnapshot,
  routerFeeBps = 0,
): RouteQuote | null {
  if (amountInLamports <= 0n || routerFeeBps < 0 || routerFeeBps > 10_000) {
    return null;
  }
  const routerFeeLamports = (amountInLamports * BigInt(routerFeeBps)) / 10_000n;
  const netSol = amountInLamports - routerFeeLamports;
  if (netSol <= 0n) return null;

  const grossLst =
    pool.totalLamports === 0n || pool.poolTokenSupply === 0n
      ? netSol
      : (netSol * pool.poolTokenSupply) / pool.totalLamports;
  const depositFee = splFeeFloor(
    grossLst,
    pool.solDepositFeeNum,
    pool.solDepositFeeDen,
  );
  const referralFeeTokens =
    (depositFee * BigInt(pool.solReferralFeePct)) / 100n;
  const amountOut = grossLst - depositFee;
  if (amountOut <= 0n) return null;

  return {
    amountIn: amountInLamports,
    amountOut,
    routerFeeLamports,
    referralFeeTokens,
    t22TransferFeeWithheld: 0n,
    intermediateSolLamports: netSol,
  };
}

export function quoteLstRedeemToWsol(
  amountInLst: bigint,
  pool: StakePoolSnapshot,
  routerFeeBps = 0,
): RouteQuote | null {
  if (amountInLst <= 0n || pool.poolTokenSupply <= 0n) return null;
  const withdrawFeeTokens = splFeeCeil(
    amountInLst,
    pool.solWithdrawalFeeNum,
    pool.solWithdrawalFeeDen,
  );
  const burnedLst = amountInLst - withdrawFeeTokens;
  if (burnedLst <= 0n) return null;

  const grossSol = (burnedLst * pool.totalLamports) / pool.poolTokenSupply;
  const routerFeeLamports = (grossSol * BigInt(routerFeeBps)) / 10_000n;
  const amountOut = grossSol - routerFeeLamports;
  if (amountOut <= 0n) return null;

  return {
    amountIn: amountInLst,
    amountOut,
    routerFeeLamports,
    referralFeeTokens: 0n,
    t22TransferFeeWithheld: 0n,
    intermediateSolLamports: grossSol,
  };
}

export function quoteSwapLstToLst(
  amountInLstA: bigint,
  poolA: StakePoolSnapshot,
  poolB: StakePoolSnapshot,
  routerFeeBps = 0,
): RouteQuote | null {
  const redeem = quoteLstRedeemToWsol(amountInLstA, poolA, routerFeeBps);
  if (!redeem) return null;
  const mint = quoteLstMintFromWsol(redeem.amountOut, poolB, 0);
  if (!mint) return null;
  return {
    amountIn: amountInLstA,
    amountOut: mint.amountOut,
    routerFeeLamports: redeem.routerFeeLamports,
    referralFeeTokens: mint.referralFeeTokens,
    t22TransferFeeWithheld: 0n,
    intermediateSolLamports: redeem.intermediateSolLamports,
  };
}

export function quoteWrapRoute(
  amountIn: bigint,
  vault: WrapVaultSnapshot,
): RouteQuote | null {
  if (amountIn <= 0n || vault.wrapReferralBps > 100) return null;
  const t22Fee = calcT22TransferFee(
    amountIn,
    vault.underlyingT22FeeBps,
    vault.underlyingT22MaxFee,
  );
  const actualIn = amountIn - t22Fee;
  if (actualIn <= 0n) return null;

  let totalMinted: bigint;
  if (vault.wrappedSupply === 0n) {
    if (actualIn < vault.minInitialWrap) return null;
    totalMinted = actualIn;
  } else {
    if (vault.escrowBalance <= 0n) return null;
    totalMinted = (actualIn * vault.wrappedSupply) / vault.escrowBalance;
  }
  if (totalMinted <= 0n) return null;
  const referralFeeTokens =
    (totalMinted * BigInt(vault.wrapReferralBps)) / 10_000n;
  const amountOut = totalMinted - referralFeeTokens;
  if (amountOut <= 0n) return null;

  return {
    amountIn,
    amountOut,
    routerFeeLamports: 0n,
    referralFeeTokens,
    t22TransferFeeWithheld: t22Fee,
    intermediateSolLamports: 0n,
  };
}

export function quoteUnwrapRoute(
  amountIn: bigint,
  vault: WrapVaultSnapshot,
): RouteQuote | null {
  if (amountIn <= 0n || vault.wrappedSupply <= 0n || vault.escrowBalance <= 0n) {
    return null;
  }
  const gross = (amountIn * vault.escrowBalance) / vault.wrappedSupply;
  const retainedFee = (gross * BigInt(vault.unwrapFeeBps)) / 10_000n;
  const sentFromEscrow = gross - retainedFee;
  const t22Fee = calcT22TransferFee(
    sentFromEscrow,
    vault.underlyingT22FeeBps,
    vault.underlyingT22MaxFee,
  );
  const amountOut = sentFromEscrow - t22Fee;
  if (amountOut <= 0n) return null;
  return {
    amountIn,
    amountOut,
    routerFeeLamports: 0n,
    referralFeeTokens: 0n,
    t22TransferFeeWithheld: t22Fee,
    intermediateSolLamports: 0n,
  };
}

export function quoteWsolToWrappedLst(
  amountInLamports: bigint,
  pool: StakePoolSnapshot,
  vault: WrapVaultSnapshot,
  routerFeeBps = 0,
): RouteQuote | null {
  const mint = quoteLstMintFromWsol(amountInLamports, pool, routerFeeBps);
  if (!mint) return null;
  const wrap = quoteWrapRoute(mint.amountOut, vault);
  if (!wrap) return null;
  return {
    amountIn: amountInLamports,
    amountOut: wrap.amountOut,
    routerFeeLamports: mint.routerFeeLamports,
    referralFeeTokens: wrap.referralFeeTokens,
    t22TransferFeeWithheld: wrap.t22TransferFeeWithheld,
    intermediateSolLamports: mint.intermediateSolLamports,
  };
}

export function quoteWrappedLstToWsol(
  amountInWrapped: bigint,
  vault: WrapVaultSnapshot,
  pool: StakePoolSnapshot,
  routerFeeBps = 0,
): RouteQuote | null {
  const unwrap = quoteUnwrapRoute(amountInWrapped, vault);
  if (!unwrap) return null;
  const redeem = quoteLstRedeemToWsol(unwrap.amountOut, pool, routerFeeBps);
  if (!redeem) return null;
  return {
    amountIn: amountInWrapped,
    amountOut: redeem.amountOut,
    routerFeeLamports: redeem.routerFeeLamports,
    referralFeeTokens: 0n,
    t22TransferFeeWithheld: unwrap.t22TransferFeeWithheld,
    intermediateSolLamports: redeem.intermediateSolLamports,
  };
}
