import crypto from 'crypto'
import { PublicKey, StakeProgram } from '@solana/web3.js'

// =============================================================================
// Canonical Mainnet Program & Mint Addresses (Bit-Exact with toro-protocol)
// =============================================================================

export const TORO_PROTOCOL_PROGRAM_ID = new PublicKey('62sN5ruWpmEssLxmfwgvEPpsE9oAcUAhJgtWeDdNahHP')

export const TOROSOL_MINT = new PublicKey('Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt')
export const TOROSOL_STAKE_POOL = new PublicKey('3X1zrKG6mkWPrbKNuBckNEwUKeQkEB3FEcbSAUdzzAfp')
export const TOROSOL_STAKE_POOL_PROGRAM = new PublicKey('SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY')
export const SPL_STAKE_POOL_PROGRAM = new PublicKey('SPoo1Ku8WFXoNDMHPsrGSTSG1Y47rzgn41SLUNakuHy')
export const SANCTUM_MULTI_STAKE_POOL_PROGRAM = new PublicKey('SPMBzsVUuoHA4Jm6KunbsotaahvVikZs1JyTW6iJvbn')
export const TOROSOL_RESERVE_STAKE = new PublicKey('FewUSFpSCUorumAgnUjTTSG1zaQXTnKwNQjFo2fSRhuS')
export const TOROSOL_MANAGER_FEE_ATA = new PublicKey('DruV37zLUcsTdDmPzMWZSw2jXKBrogcTo9BYCc2TQgLj')
export const ORCA_SOL_TOROSOL_POOL = new PublicKey('3m5V1UfeYiFUiMRQxvdZQv6kktUcSCHzbMa4HsVSt2Up')
export const ORCA_NFT_UPDATE_AUTH = new PublicKey('3axbTs2z5GBy6usVbNVoqEgZMng3vZvMnAoX29BFfwhr')
export const MIN_SINK_BURN_LAMPORTS = 10_000n

export const WSOL_MINT = new PublicKey('So11111111111111111111111111111111111111112')
export const USDC_MINT = new PublicKey('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v')
export const USDT_MINT = new PublicKey('Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB')
export const PYUSD_MINT = new PublicKey('2b1kV6DkPAnxd5ixfnxCpjxmKwqjjaYmCZfHsFu24GXo')
export const USDG_MINT = new PublicKey('2u1tszSeqZ3qBWF3uNGPFc8TzMk2tdiwknnRMWGWjGWH')
export const USDS_MINT = new PublicKey('USDSwr9ApdHk5bvJKMjzff41FfuX8bSxdKcR81vTwcA')
export const MAX_WRAP_CHAIN_DEPTH = 8
export const ATA_RENT_LAMPORTS = 2_074_080n
export const ORCA_WHIRLPOOL_PROGRAM_ID = new PublicKey('whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc')
export const MEMO_PROGRAM_ID = new PublicKey('MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr')
export const TOKEN_PROGRAM_ID = new PublicKey('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA')
export const TOKEN_2022_PROGRAM_ID = new PublicKey('TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb')
export const ASSOCIATED_TOKEN_PROGRAM_ID = new PublicKey('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL')
export const STAKE_PROGRAM_ID = StakeProgram.programId

// handle_graph (disc 30) 3-Tier Edge Selection Constants (Board #760/#761/#763)
export const EMPIRE_CONFIG_AUTHORITY_12NQ = new PublicKey('12Nqk2jyA3XNe3rPxAaLFixytmohnMrBfCsdwrCfWNm2')
export const EMPIRE_DEFAULT_ORCA_CONFIG = new PublicKey('2JFwRaPCGHEaMKBqHWzAx4bZS8ZRQ9GohUzG3fKYB52Z')
export const ORCA_MAINNET_WHIRLPOOLS_CONFIG = new PublicKey('2LecshUwdy9xi7meFgHtFJQNSKk4KdTrcpvaB56dP2NQ')
export const PYTH_RECEIVER_PROGRAM_ID = new PublicKey('rec5EKMGg6MxZYaMdyBfgwp4d5rB9T1VQH5pJv5LtFJ')
export const PYTH_PRICE_UPDATE_V2_DISC = Uint8Array.from([34, 241, 35, 99, 157, 126, 244, 205])
export const ORCA_WHIRLPOOLS_CONFIG_DISC = Uint8Array.from([157, 20, 49, 224, 217, 87, 193, 254])
export const ORCA_DYNAMIC_TICK_ARRAY_DISC = Uint8Array.from([17, 216, 246, 142, 225, 199, 218, 56])
export const MAX_PYTH_FUTURE_SKEW_SECS = 15

export const EDGE_TIER_MEMBER = 0 as const
export const EDGE_TIER_EMPIRE_263K = 1 as const
export const EDGE_TIER_PYTH_VERIFIED = 2 as const
export type GraphEdgeTier = typeof EDGE_TIER_MEMBER | typeof EDGE_TIER_EMPIRE_263K | typeof EDGE_TIER_PYTH_VERIFIED

export const GRAPH_MODE_DEPTH = 0 as const
export const GRAPH_MODE_WIDTH_EXPAND = 1 as const
export type GraphLegMode = typeof GRAPH_MODE_DEPTH | typeof GRAPH_MODE_WIDTH_EXPAND

export const MAX_CRANK_TIP_BPS = 250
export const MEMBER_PRIORITY_BOUNTY_BONUS_BPS = 50
export const DEFAULT_SOL_DEPLOY_FLOOR_SOL = 0.25
export const DEFAULT_MAX_ORACLE_AGE_SECS = 120
export const MAX_PYTH_CONF_BPS = 500 // <= 5% confidence band
export const MAX_WITHHELD_ACCOUNTS_PER_TX = 16
export const DEFAULT_SOL_USD = 85
export const PAIR_FLAG_FLOOR_HARD_BOUND = 1 << 0
export const PAIR_FLAG_HAS_FEE_AUTHORITY = 1 << 1
export const PAIR_FLAG_TRANSFER_HOOK_ENABLED = 1 << 2
export const PAIR_FLAG_ENABLE_GRAPH_EXPAND = 1 << 3
export const PAIR_FLAG_DISABLE_GRAPH_EXPAND = 1 << 4
export const POOL_FEE_FLAG_PDA_MANAGER = 0x01
export const POOL_FEE_FLAG_INITIALIZED = 0x02

// =============================================================================
// Anchor v2 Single-Byte Instruction Discriminators (#[discrim = N])
// =============================================================================

export const IX_DISCRIM = {
  // Launchpad (0..=9, 50..=56)
  init_protocol_config: 0,
  register_or_launch_lst: 1,
  crank_harvest_and_burn: 2,
  burn_to_torosol_sink: 3,
  burn_torosol_sink: 4,
  crank_lst_fee_lever: 5,
  // Wrap (10..=19)
  wrap_crank_harvest_and_burn: 13,
  flush_wsol_protocol_fees: 14,
  buy_protocol_fees_with_torosol: 15,
  crank_wrap_fee_levers: 16,
  // Liq Manager & Graph Expansion (20..=31)
  crank_60_40: 21,
  rebalance_range: 22,
  recenter_to_floor: 23,
  crank_adaptive_fee: 24,
  flush_protocol_sink: 28,
  rebalance_inventory: 29,
  handle_graph: 30,
  collect_graph_edge_fees: 31,
  // Router (33..=48)
  crank_router_fee_lever: 43,
  flush_router_fee_vault_to_sink: 47,
  lst_redeem_via_stake: 48,
  // Launchpad Extended Cranks & v2.2 Entrypoints (50..=56)
  crank_epoch_stake_pool: 50,
  crank_protocol_fee_lever: 51,
  withdraw_sol_with_ratchet: 55,
  accept_stake_pool_manager: 56,
} as const

// =============================================================================
// Anchor Account Discriminators (sha256("account:<Name>")[..8])
// =============================================================================

export function anchorAccountDiscriminator(structName: string): Uint8Array {
  return Uint8Array.from(crypto.createHash('sha256').update(`account:${structName}`).digest().subarray(0, 8))
}

export const ACCOUNT_DISCRIM = {
  ProtocolConfig: anchorAccountDiscriminator('ProtocolConfig'),
  RouterConfig: anchorAccountDiscriminator('RouterConfig'),
  LaunchedLst: anchorAccountDiscriminator('LaunchedLst'),
  WrapVault: anchorAccountDiscriminator('WrapVault'),
  ManagedPair: anchorAccountDiscriminator('ManagedPair'),
  PriceUpdateV2: PYTH_PRICE_UPDATE_V2_DISC,
} as const

// =============================================================================
// PDA Seeds & Derivations (Bit-Exact with state.rs, wrap.rs, liq_manager.rs)
// =============================================================================

export const SEEDS = {
  PROTOCOL_CONFIG: Buffer.from('protocol-config'),
  ROUTER_CONFIG: Buffer.from('router-config'),
  ROUTER_FEE_VAULT: Buffer.from('router-fee-vault'),
  TOROSOL_SINK_VAULT: Buffer.from('torosol-sink'),
  LAUNCHED_LST: Buffer.from('launched-lst'),
  WRAP_VAULT: Buffer.from('wrap-vault'),
  WRAP_MINT: Buffer.from('wrapped-mint'),
  WRAP_ESCROW: Buffer.from('wrap-escrow'),
  WRAP_FEE_VAULT: Buffer.from('wrap-fee-vault'),
  WRAP_TREASURY: Buffer.from('wrap-treasury'),
  WRAP_SOL_BRIDGE: Buffer.from('wrap-sol-bridge'),
  WRAP_WSOL_UNWRAP: Buffer.from('wrap-wsol-unwrap'),
  MANAGED_PAIR: Buffer.from('managed-pair'),
  PAIR_SOL_BRIDGE: Buffer.from('pair-sol-bridge'),
  EVENT_AUTHORITY: Buffer.from('__event_authority'),
} as const

export function deriveProtocolConfigPda(programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEEDS.PROTOCOL_CONFIG], programId)
}

export function deriveRouterConfigPda(programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEEDS.ROUTER_CONFIG], programId)
}

export function deriveRouterFeeVaultPda(programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEEDS.ROUTER_FEE_VAULT], programId)
}

export function deriveTorosolSinkPda(programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEEDS.TOROSOL_SINK_VAULT], programId)
}

export function deriveLaunchedLstPda(mint: PublicKey, programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEEDS.LAUNCHED_LST, mint.toBuffer()], programId)
}

export function deriveWrapVaultPda(
  unwrappedMint: PublicKey,
  vaultId: bigint,
  programId = TORO_PROTOCOL_PROGRAM_ID,
): [PublicKey, number] {
  const idBuf = Buffer.alloc(8)
  idBuf.writeBigUInt64LE(vaultId, 0)
  return PublicKey.findProgramAddressSync([SEEDS.WRAP_VAULT, unwrappedMint.toBuffer(), idBuf], programId)
}

export function deriveManagedPairPda(assetMint: PublicKey, programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEEDS.MANAGED_PAIR, assetMint.toBuffer()], programId)
}

export function derivePairSolBridgePda(
  managedPair: PublicKey,
  programId = TORO_PROTOCOL_PROGRAM_ID,
): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEEDS.PAIR_SOL_BRIDGE, managedPair.toBuffer()], programId)
}

export function deriveWrapSolBridgePda(
  wrapVault: PublicKey,
  programId = TORO_PROTOCOL_PROGRAM_ID,
): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEEDS.WRAP_SOL_BRIDGE, wrapVault.toBuffer()], programId)
}

export function deriveWrapWsolUnwrapPda(
  wrapVault: PublicKey,
  programId = TORO_PROTOCOL_PROGRAM_ID,
): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEEDS.WRAP_WSOL_UNWRAP, wrapVault.toBuffer()], programId)
}

export function deriveEventAuthorityPda(programId = TORO_PROTOCOL_PROGRAM_ID): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([SEEDS.EVENT_AUTHORITY], programId)
}

export function deriveStakePoolWithdrawAuthority(
  stakePool: PublicKey,
  stakePoolProgram: PublicKey,
): [PublicKey, number] {
  return PublicKey.findProgramAddressSync([stakePool.toBuffer(), Buffer.from('withdraw')], stakePoolProgram)
}
