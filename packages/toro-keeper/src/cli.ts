#!/usr/bin/env node
import { PublicKey } from '@solana/web3.js'
import { DEFAULT_SOL_DEPLOY_FLOOR_SOL, TORO_PROTOCOL_PROGRAM_ID } from './constants.js'
import { ToroKeeperRunner, loadKeeperKeypair } from './runner.js'
import { generateLaunchdPlist } from './splice.js'

export interface ParsedCliOptions {
  rpcUrl: string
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
    '  --keypair <path>                 Keeper keypair JSON path (or KEEPER_KEYPAIR_JSON)',
    `  --program-id <pubkey>            Program ID (default ${TORO_PROTOCOL_PROGRAM_ID.toBase58()})`,
    '  --dry-run                        Discover, plan, and simulate only (default)',
    '  --execute                        Sign and broadcast profitable 0x81 TransactionV1 cranks',
    '  --once                           Run one discovery/plan/sim cycle and exit',
    '  --interval-ms <ms>               Loop interval in milliseconds (default 15000, min 2000)',
    '  --min-profit-lamports <n>        Minimum net profit above tx fee (default 10000)',
    `  --floor-sol <sol>                Wallet SOL floor guard (default ${DEFAULT_SOL_DEPLOY_FLOOR_SOL})`,
    '  --compute-units <n>              Compute unit limit per tx (default 400000)',
    '  --priority-microlamports <n>     Optional compute unit price in microLamports (default 0)',
    '  --no-wl-maintenance              Disable explicit-WL maintenance cranks (pure +EV bounties only)',
    '  --no-v21                         Disable v2.1 trailing accounts / disc 31 extensions',
    '  --maintenance-cooldown-ms <ms>   Per-target WL maintenance cooldown in ms (default 120000)',
    '  --print-launchd                  Print macOS launchd sidecar plist template and exit',
    '  -h, --help                       Show this help message',
  ].join('\n')
}

export function parseCliArgs(
  argv: string[],
  env: Record<string, string | undefined> = process.env,
): ParsedCliOptions {
  let rpcUrl = env.SOLANA_RPC_URL?.trim() || 'https://api.mainnet-beta.solana.com'
  let programIdStr = env.TORO_PROTOCOL_PROGRAM_ID?.trim() || TORO_PROTOCOL_PROGRAM_ID.toBase58()
  let keypairPath = env.KEEPER_KEYPAIR_PATH?.trim() || env.TORO_KEEPER_KEYPAIR?.trim()
  let sawDryRun = false
  let sawExecute = false
  let once = false
  let intervalMs = 15_000
  let minProfitLamports = 10_000n
  let floorSol = DEFAULT_SOL_DEPLOY_FLOOR_SOL
  let computeUnitLimit = 400_000
  let priorityMicroLamports = 0
  let allowWlMaintenanceCranks = true
  let enableV21Extensions = true
  let maintenanceCooldownMs = 120_000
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
      case '--no-wl-maintenance':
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

  return {
    rpcUrl,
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
    printLaunchd,
    help,
  }
}

async function main(): Promise<void> {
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
