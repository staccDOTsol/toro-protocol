import { LAMPORTS_PER_SOL } from '@solana/web3.js'
import { DEFAULT_SOL_DEPLOY_FLOOR_SOL, TORO_PROTOCOL_PROGRAM_ID } from './constants.js'

// =============================================================================
// Ancient 331n Sidecar Splice Adapter (Zero Edits to Legacy Keeper Loops)
// =============================================================================

export interface SidecarFloorCheck {
  allowed: boolean
  balanceLamports: bigint
  floorLamports: bigint
  balanceSol: number
  floorSol: number
  headroomLamports: bigint
}

/**
 * Enforces `SOL_DEPLOY_FLOOR = 0.25 SOL` (or a stricter caller-configured floor) so running
 * `toro-keeper` as a sidecar alongside an existing wallet never drains SOL needed for legacy ops.
 */
export function checkSidecarBalanceFloor(
  balanceLamports: bigint,
  floorSol = DEFAULT_SOL_DEPLOY_FLOOR_SOL,
): SidecarFloorCheck {
  if (!Number.isFinite(floorSol) || floorSol < 0) {
    throw new Error(`Invalid floorSol: ${floorSol}`)
  }
  const floorLamports = BigInt(Math.ceil(floorSol * LAMPORTS_PER_SOL))
  const allowed = balanceLamports >= floorLamports
  const headroomLamports = allowed ? balanceLamports - floorLamports : 0n
  return {
    allowed,
    balanceLamports,
    floorLamports,
    balanceSol: Number(balanceLamports) / LAMPORTS_PER_SOL,
    floorSol,
    headroomLamports,
  }
}

export interface SidecarEnvConfig {
  rpcUrl: string
  programId: string
  keypairPath?: string
  floorSol: number
  intervalMs: number
  minProfitLamports: bigint
  execute: boolean
}

export function resolveSidecarConfig(
  env: Record<string, string | undefined>,
  enforceMinimumFloor = true,
): SidecarEnvConfig {
  const rpcUrl = env.SOLANA_RPC_URL?.trim() || 'https://api.mainnet-beta.solana.com'
  const programId = env.TORO_PROTOCOL_PROGRAM_ID?.trim() || TORO_PROTOCOL_PROGRAM_ID.toBase58()
  const keypairPath = env.TORO_KEEPER_KEYPAIR?.trim() || env.KEEPER_KEYPAIR_PATH?.trim()

  const parsedFloor = env.TORO_KEEPER_FLOOR_SOL ? Number(env.TORO_KEEPER_FLOOR_SOL) : DEFAULT_SOL_DEPLOY_FLOOR_SOL
  const safeFloor = Number.isFinite(parsedFloor) && parsedFloor >= 0 ? parsedFloor : DEFAULT_SOL_DEPLOY_FLOOR_SOL
  const floorSol = enforceMinimumFloor ? Math.max(safeFloor, DEFAULT_SOL_DEPLOY_FLOOR_SOL) : safeFloor

  const parsedInterval = env.TORO_KEEPER_INTERVAL_MS ? Number(env.TORO_KEEPER_INTERVAL_MS) : 15_000
  const intervalMs = Number.isFinite(parsedInterval) && parsedInterval >= 2_000 ? Math.floor(parsedInterval) : 15_000

  const parsedMinProfit = env.TORO_KEEPER_MIN_PROFIT_LAMPORTS
    ? BigInt(env.TORO_KEEPER_MIN_PROFIT_LAMPORTS)
    : 10_000n
  const minProfitLamports = parsedMinProfit >= 0n ? parsedMinProfit : 10_000n

  const execute = env.TORO_KEEPER_EXECUTE === '1' || env.TORO_KEEPER_EXECUTE === 'true'

  return {
    rpcUrl,
    programId,
    keypairPath,
    floorSol,
    intervalMs,
    minProfitLamports,
    execute,
  }
}

export interface LaunchdPlistOptions {
  label?: string
  binaryPath?: string
  rpcUrl?: string
  keypairPath?: string
  floorSol?: number
  intervalMs?: number
  minProfitLamports?: bigint
  execute?: boolean
  heliusRebateAddress?: string
  stdoutLogPath?: string
  stderrLogPath?: string
}

function escapeXml(value: string): string {
  return value
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&apos;')
}

/**
 * Generates a standalone macOS launchd LaunchAgent plist so operators can run `toro-keeper`
 * as a clean, isolated sidecar alongside any existing wallet without touching legacy scripts.
 */
export function generateLaunchdPlist(options: LaunchdPlistOptions = {}): string {
  const label = options.label ?? 'fun.torosol.toro-keeper.sidecar'
  const binaryPath = options.binaryPath ?? '/usr/local/bin/toro-keeper'
  const rpcUrl = options.rpcUrl ?? 'https://api.mainnet-beta.solana.com'
  const keypairPath = options.keypairPath ?? '/path/to/your/keeper-keypair.json'
  const floorSol = Math.max(options.floorSol ?? DEFAULT_SOL_DEPLOY_FLOOR_SOL, DEFAULT_SOL_DEPLOY_FLOOR_SOL)
  const intervalMs = Math.max(options.intervalMs ?? 15_000, 2_000)
  const minProfitLamports = options.minProfitLamports ?? 10_000n
  const stdoutLogPath = options.stdoutLogPath ?? '/tmp/toro-keeper.out.log'
  const stderrLogPath = options.stderrLogPath ?? '/tmp/toro-keeper.err.log'

  const args = [
    binaryPath,
    '--rpc',
    rpcUrl,
    '--keypair',
    keypairPath,
    '--floor-sol',
    floorSol.toFixed(2),
    '--interval-ms',
    String(intervalMs),
    '--min-profit-lamports',
    minProfitLamports.toString(),
    ...(options.heliusRebateAddress ? ['--helius-rebate-address', options.heliusRebateAddress] : []),
    options.execute ? '--execute' : '--dry-run',
  ]

  const argsXml = args.map((arg) => `      <string>${escapeXml(arg)}</string>`).join('\n')

  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>Label</key>
    <string>${escapeXml(label)}</string>
    <key>ProgramArguments</key>
    <array>
${argsXml}
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>${escapeXml(stdoutLogPath)}</string>
    <key>StandardErrorPath</key>
    <string>${escapeXml(stderrLogPath)}</string>
  </dict>
</plist>
`
}
