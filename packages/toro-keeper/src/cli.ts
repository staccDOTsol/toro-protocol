#!/usr/bin/env node
import { PublicKey } from '@solana/web3.js'
import { DEFAULT_SOL_DEPLOY_FLOOR_SOL, TORO_PROTOCOL_PROGRAM_ID } from './constants.js'
import {
  DEFAULT_PROCEEDS_SPLIT_BPS,
  DEFAULT_PROCEEDS_SPLIT_MIN_USD,
  MAX_PROCEEDS_SPLIT_BPS,
  MAX_PROCEEDS_SPLIT_USD,
  MIN_PROCEEDS_SPLIT_USD,
} from './proceeds_split.js'
import { ToroKeeperRunner, loadKeeperKeypair } from './runner.js'
import { SERVER_COMMANDS, runServerCommand, type ServerCommand } from './server_cli.js'
import { generateLaunchdPlist } from './splice.js'

export interface ParsedCliOptions {
  rpcUrl: string
  fallbackRpcUrl?: string
  programId: PublicKey
  keypairPath?: string
  execute: boolean
  once: boolean
  intervalMs: number
  minProfitLamports: bigint
  floorSol: number
  computeUnitLimit: number
  priorityMicroLamports: number
  allowWlMaintenanceCranks: boolean
  enableV21Extensions: boolean
  maintenanceCooldownMs: number
  proceedsSplitRecipient?: PublicKey
  proceedsSplitBps: number
  proceedsSplitMinUsd: number
  proceedsSplitStatePath?: string
  heliusRebateAddress?: PublicKey
  printLaunchd: boolean
  help: boolean
}

export function formatCliHelp(): string {
  return [
    '@staccdot/toro-keeper - Permissionless Open-Source Keeper for toro-protocol',
    '',
    'Usage:',
    '  toro-keeper [options]',
    '',
    'Options:',
    '  --rpc <url>                      Solana RPC URL (or SOLANA_RPC_URL)',
    '  --fallback-rpc <url>             Optional secondary RPC for empty program topology gPA (or TORO_KEEPER_FALLBACK_RPC_URL)',
    '  --keypair <path>                 Keeper keypair JSON path (or KEEPER_KEYPAIR_JSON)',
    `  --program-id <pubkey>            Program ID (default ${TORO_PROTOCOL_PROGRAM_ID.toBase58()})`,
    '  --dry-run                        Discover, plan, and simulate only (default)',
    '  --execute                        Sign and broadcast profitable 0x81 TransactionV1 cranks',
    '  --once                           Run one discovery/plan/sim cycle and exit',
    '  --interval-ms <ms>               Loop interval in milliseconds (default 15000, min 2000)',
    '  --min-profit-lamports <n>        Minimum net profit above tx fee (default 10000)',
    `  --floor-sol <sol>                Wallet SOL floor guard (default ${DEFAULT_SOL_DEPLOY_FLOOR_SOL})`,
    '  --compute-units <n>              Compute unit limit per tx (default 800000)',
    '  --priority-microlamports <n>     Optional compute unit price in microLamports (default 0)',
    '  --operator-maintenance           Enable zero-bounty operator maintenance cranks (default false: +EV bounties only)',
    '  --no-wl-maintenance              Explicitly disable maintenance cranks (default; kept for compatibility)',
    '  --no-v21                         Disable v2.1 trailing accounts / disc 31 extensions',
    '  --maintenance-cooldown-ms <ms>   Per-target WL maintenance cooldown in ms (default 120000)',
    '  --proceeds-split-recipient <pk>  Optional SOL proceeds-split recipient pubkey (disabled if omitted)',
    `  --proceeds-split-bps <n>         Optional proceeds-split rate in bps (default ${DEFAULT_PROCEEDS_SPLIT_BPS})`,
    `  --proceeds-split-min-usd <n>     Minimum USD batch size before SOL flush (default ${DEFAULT_PROCEEDS_SPLIT_MIN_USD.toFixed(2)})`,
    '  --proceeds-split-state <path>    Optional JSON ledger path for proceeds-split accruals',
    '  --helius-rebate-address <pk>     Optional Helius backrun rebate address (opt-in; only on *.helius-rpc.com)',
    '  --print-launchd                  Print macOS launchd sidecar plist template and exit',
    '  -h, --help                       Show this help message',
    '',
    'Server keeper (all permissionless upkeep for toroSOL and what was launched on it):',
    '  toro-keeper serve                Run as a service; waits below its floor of 0.02 SOL',
    '  toro-keeper simulate --payer <pubkey>  One full round against mainnet; signs and sends nothing',
    '  toro-keeper status               Balance, last epoch update per pool, last crank per kind, errors',
    '  toro-keeper keygen               Make a new key file and print its address',
    '  Files: --keypair <path>, --record <path>; RPC nodes: TORO_KEEPER_RPC_URLS, separated by commas',
  ].join('\n')
}

export function parseCliArgs(
  argv: string[],
  env: Record<string, string | undefined> = process.env,
): ParsedCliOptions {
  let rpcUrl = env.SOLANA_RPC_URL?.trim() || 'https://api.mainnet-beta.solana.com'
  let fallbackRpcUrl = env.TORO_KEEPER_FALLBACK_RPC_URL?.trim() || undefined
  let programIdStr = env.TORO_PROTOCOL_PROGRAM_ID?.trim() || TORO_PROTOCOL_PROGRAM_ID.toBase58()
  let keypairPath = env.KEEPER_KEYPAIR_PATH?.trim() || env.TORO_KEEPER_KEYPAIR?.trim()
  let sawDryRun = false
  let sawExecute = false
  let sawOperatorMaintenance = false
  let sawNoWlMaintenance = false
  let once = false
  let intervalMs = 15_000
  let minProfitLamports = 10_000n
  let floorSol = DEFAULT_SOL_DEPLOY_FLOOR_SOL
  let computeUnitLimit = 800_000
  let priorityMicroLamports = 0
  // Safe external default: pure +EV bounties only unless --operator-maintenance or TORO_OPERATOR_MAINTENANCE=1
  let allowWlMaintenanceCranks =
    env.TORO_OPERATOR_MAINTENANCE === '1' || env.TORO_OPERATOR_MAINTENANCE === 'true'
  let enableV21Extensions = true
  let maintenanceCooldownMs = 120_000
  let proceedsSplitRecipientStr = env.TORO_PROCEEDS_SPLIT_RECIPIENT?.trim() || undefined
  let proceedsSplitBps = env.TORO_PROCEEDS_SPLIT_BPS?.trim()
    ? Number(env.TORO_PROCEEDS_SPLIT_BPS.trim())
    : DEFAULT_PROCEEDS_SPLIT_BPS
  let proceedsSplitMinUsd = env.TORO_PROCEEDS_SPLIT_MIN_USD?.trim()
    ? Number(env.TORO_PROCEEDS_SPLIT_MIN_USD.trim())
    : DEFAULT_PROCEEDS_SPLIT_MIN_USD
  let proceedsSplitStatePath = env.TORO_PROCEEDS_SPLIT_STATE?.trim() || undefined
  let heliusRebateAddressStr =
    env.TORO_HELIUS_REBATE_ADDRESS?.trim() || env.HELIUS_REBATE_ADDRESS?.trim() || undefined
  let printLaunchd = false
  let help = false

  const nextValue = (idx: number, flag: string): string => {
    const val = argv[idx + 1]
    if (!val || val.startsWith('-')) {
      throw new Error(`Missing value for flag ${flag}`)
    }
    return val
  }

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    switch (arg) {
      case '-h':
      case '--help':
        help = true
        break
      case '--rpc':
        rpcUrl = nextValue(i, arg)
        i += 1
        break
      case '--fallback-rpc':
        fallbackRpcUrl = nextValue(i, arg)
        i += 1
        break
      case '--keypair':
        keypairPath = nextValue(i, arg)
        i += 1
        break
      case '--program-id':
        programIdStr = nextValue(i, arg)
        i += 1
        break
      case '--dry-run':
        sawDryRun = true
        break
      case '--execute':
        sawExecute = true
        break
      case '--once':
        once = true
        break
      case '--interval-ms': {
        const parsed = Number(nextValue(i, arg))
        if (!Number.isFinite(parsed) || parsed < 2_000) {
          throw new Error(`Invalid --interval-ms value (must be >= 2000): ${argv[i + 1]}`)
        }
        intervalMs = Math.floor(parsed)
        i += 1
        break
      }
      case '--min-profit-lamports': {
        const parsed = BigInt(nextValue(i, arg))
        if (parsed < 0n) throw new Error('--min-profit-lamports must be >= 0')
        minProfitLamports = parsed
        i += 1
        break
      }
      case '--floor-sol': {
        const parsed = Number(nextValue(i, arg))
        if (!Number.isFinite(parsed) || parsed < 0) {
          throw new Error(`Invalid --floor-sol value: ${argv[i + 1]}`)
        }
        floorSol = parsed
        i += 1
        break
      }
      case '--compute-units': {
        const parsed = Number(nextValue(i, arg))
        if (!Number.isInteger(parsed) || parsed < 10_000 || parsed > 1_400_000) {
          throw new Error(`Invalid --compute-units value: ${argv[i + 1]}`)
        }
        computeUnitLimit = parsed
        i += 1
        break
      }
      case '--priority-microlamports': {
        const parsed = Number(nextValue(i, arg))
        if (!Number.isInteger(parsed) || parsed < 0) {
          throw new Error(`Invalid --priority-microlamports value: ${argv[i + 1]}`)
        }
        priorityMicroLamports = parsed
        i += 1
        break
      }
      case '--operator-maintenance':
        sawOperatorMaintenance = true
        allowWlMaintenanceCranks = true
        break
      case '--no-wl-maintenance':
        sawNoWlMaintenance = true
        allowWlMaintenanceCranks = false
        break
      case '--no-v21':
        enableV21Extensions = false
        break
      case '--maintenance-cooldown-ms': {
        const parsed = Number(nextValue(i, arg))
        if (!Number.isFinite(parsed) || parsed < 1_000) {
          throw new Error(`Invalid --maintenance-cooldown-ms value: ${argv[i + 1]}`)
        }
        maintenanceCooldownMs = Math.floor(parsed)
        i += 1
        break
      }
      case '--proceeds-split-recipient':
        proceedsSplitRecipientStr = nextValue(i, arg)
        i += 1
        break
      case '--proceeds-split-bps': {
        const parsed = Number(nextValue(i, arg))
        if (!Number.isInteger(parsed) || parsed < 0 || parsed > MAX_PROCEEDS_SPLIT_BPS) {
          throw new Error(
            `Invalid --proceeds-split-bps value (must be integer 0..${MAX_PROCEEDS_SPLIT_BPS}): ${argv[i + 1]}`,
          )
        }
        proceedsSplitBps = parsed
        i += 1
        break
      }
      case '--proceeds-split-min-usd': {
        const parsed = Number(nextValue(i, arg))
        if (!Number.isFinite(parsed) || parsed < MIN_PROCEEDS_SPLIT_USD || parsed > MAX_PROCEEDS_SPLIT_USD) {
          throw new Error(
            `Invalid --proceeds-split-min-usd value (must be ${MIN_PROCEEDS_SPLIT_USD}..${MAX_PROCEEDS_SPLIT_USD}): ${argv[i + 1]}`,
          )
        }
        proceedsSplitMinUsd = parsed
        i += 1
        break
      }
      case '--proceeds-split-state':
        proceedsSplitStatePath = nextValue(i, arg)
        i += 1
        break
      case '--helius-rebate-address':
        heliusRebateAddressStr = nextValue(i, arg)
        i += 1
        break
      case '--print-launchd':
        printLaunchd = true
        break
      default:
        throw new Error(`Unknown CLI argument: ${arg}`)
    }
  }

  if (sawDryRun && sawExecute) {
    throw new Error('Cannot pass both --dry-run and --execute')
  }
  if (sawOperatorMaintenance && sawNoWlMaintenance) {
    throw new Error('Cannot pass both --operator-maintenance and --no-wl-maintenance')
  }

  if (!Number.isInteger(proceedsSplitBps) || proceedsSplitBps < 0 || proceedsSplitBps > MAX_PROCEEDS_SPLIT_BPS) {
    throw new Error(`Invalid proceeds split bps (must be integer 0..${MAX_PROCEEDS_SPLIT_BPS}): ${proceedsSplitBps}`)
  }
  if (
    !Number.isFinite(proceedsSplitMinUsd) ||
    proceedsSplitMinUsd < MIN_PROCEEDS_SPLIT_USD ||
    proceedsSplitMinUsd > MAX_PROCEEDS_SPLIT_USD
  ) {
    throw new Error(
      `Invalid proceeds split minUsd (must be ${MIN_PROCEEDS_SPLIT_USD}..${MAX_PROCEEDS_SPLIT_USD}): ${proceedsSplitMinUsd}`,
    )
  }

  let proceedsSplitRecipient: PublicKey | undefined
  if (proceedsSplitRecipientStr) {
    proceedsSplitRecipient = new PublicKey(proceedsSplitRecipientStr)
    if (proceedsSplitRecipient.equals(PublicKey.default)) {
      throw new Error('Invalid --proceeds-split-recipient: cannot be default/zero PublicKey')
    }
  }

  let heliusRebateAddress: PublicKey | undefined
  if (heliusRebateAddressStr) {
    try {
      heliusRebateAddress = new PublicKey(heliusRebateAddressStr)
    } catch {
      throw new Error(`Invalid --helius-rebate-address: ${heliusRebateAddressStr}`)
    }
    if (heliusRebateAddress.equals(PublicKey.default)) {
      throw new Error('Invalid --helius-rebate-address: cannot be default/zero PublicKey')
    }
  }

  return {
    rpcUrl,
    fallbackRpcUrl,
    programId: new PublicKey(programIdStr),
    keypairPath,
    execute: sawExecute,
    once,
    intervalMs,
    minProfitLamports,
    floorSol,
    computeUnitLimit,
    priorityMicroLamports,
    allowWlMaintenanceCranks,
    enableV21Extensions,
    maintenanceCooldownMs,
    proceedsSplitRecipient,
    proceedsSplitBps,
    proceedsSplitMinUsd,
    proceedsSplitStatePath,
    heliusRebateAddress,
    printLaunchd,
    help,
  }
}

async function main(): Promise<void> {
  const [command, ...rest] = process.argv.slice(2)
  if (SERVER_COMMANDS.includes(command as ServerCommand)) {
    await runServerCommand(command as ServerCommand, rest, process.env)
    return
  }
  const opts = parseCliArgs(process.argv.slice(2), process.env)

  if (opts.help) {
    console.log(formatCliHelp())
    return
  }

  if (opts.printLaunchd) {
    console.log(
      generateLaunchdPlist({
        rpcUrl: opts.rpcUrl,
        keypairPath: opts.keypairPath,
        floorSol: opts.floorSol,
        intervalMs: opts.intervalMs,
        minProfitLamports: opts.minProfitLamports,
        heliusRebateAddress: opts.heliusRebateAddress?.toBase58(),
        execute: opts.execute,
      }),
    )
    return
  }

  const keypair = loadKeeperKeypair({
    keypairPath: opts.keypairPath,
    keypairJsonEnv: process.env.KEEPER_KEYPAIR_JSON,
  })

  const runner = new ToroKeeperRunner({
    rpcUrl: opts.rpcUrl,
    fallbackRpcUrl: opts.fallbackRpcUrl,
    programId: opts.programId,
    keypair,
    execute: opts.execute,
    floorSol: opts.floorSol,
    minProfitLamports: opts.minProfitLamports,
    computeUnitLimit: opts.computeUnitLimit,
    priorityMicroLamports: opts.priorityMicroLamports,
    intervalMs: opts.intervalMs,
    allowWlMaintenanceCranks: opts.allowWlMaintenanceCranks,
    enableV21Extensions: opts.enableV21Extensions,
    maintenanceCooldownMs: opts.maintenanceCooldownMs,
    proceedsSplit: opts.proceedsSplitRecipient
      ? {
          recipient: opts.proceedsSplitRecipient,
          bps: opts.proceedsSplitBps,
          minUsd: opts.proceedsSplitMinUsd,
          statePath: opts.proceedsSplitStatePath,
          priorityMicroLamports: opts.priorityMicroLamports > 0 ? opts.priorityMicroLamports : undefined,
        }
      : undefined,
    heliusRebateAddress: opts.heliusRebateAddress,
  })

  process.on('SIGINT', () => runner.stop())
  process.on('SIGTERM', () => runner.stop())

  if (opts.once) {
    await runner.runOnce()
  } else {
    await runner.runLoop()
  }
}

const isMainModule =
  typeof process !== 'undefined' &&
  Array.isArray(process.argv) &&
  process.argv[1] &&
  (process.argv[1].endsWith('/cli.js') ||
    process.argv[1].endsWith('/cli.ts') ||
    process.argv[1].endsWith('/toro-keeper'))

if (isMainModule) {
  main().catch((err) => {
    console.error(`[toro-keeper] fatal: ${err instanceof Error ? err.message : String(err)}`)
    process.exit(1)
  })
}
