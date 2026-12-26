# @staccdot/toro-keeper

> **This version calls the closed address `toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG` and finds nothing to do there.** The keeper that runs on a server since 25 December 2026, for the living program `62sN5ruWpmEssLxmfwgvEPpsE9oAcUAhJgtWeDdNahHP`, is on the branch [`feat/server-keeper`](https://github.com/staccDOTsol/toro-protocol/tree/feat/server-keeper/packages/toro-keeper).

Permissionless, open-source program keeper for **`toro-protocol`**.

Anyone can run `toro-keeper` with their own Solana wallet to discover live `toro-protocol` accounts, evaluate profitable permissionless cranks, simulate atomically, and earn capped on-chain fee-surplus bounties (`<= 250 bp`).

## Key Guarantees

- **100% Permissionless & Standalone**: Zero dependency on legacy wallets or private services. Existing infrastructure (such as `331n` legacy keeper loops) stays completely untouched; operators can optionally run `toro-keeper` as an isolated sidecar with a strict `0.25 SOL` balance floor guard.
- **Bit-Exact Anchor v2 Wire Encoding**: Uses exact single-byte instruction discriminators (`#[discrim = N]`), exact 8-byte Anchor account discriminators (`ProtocolConfig`, `LaunchedLst`, `WrapVault`, `ManagedPair`), and `[__event_authority, program_id]` tails for truncation-proof `emit_cpi!`.
- **Strict `1x <= 4,096 B` `0x81` `TransactionV1`**: Compiles and signs every crank as a single native Solana `TransactionV1` (SIMD-0385 `0x81` header) with mandatory preflight RPC simulation (`skipPreflight: false`).
- **Net-Profit Gate & Safe Default**: Defaults to `--dry-run` (discover + plan + simulate only). Never submits unless `--execute` is explicitly passed AND `expectedBountyLamports > estimatedTxFeeLamports + minProfitLamports`.
- **Conditional `50/50` Width-vs-Depth Graph Engine (`handle_graph`, disc `30`)**:
  - **Tier 0 (`PreferredMember`, `edgeTier=0`)**: Live `toro-protocol` ecosystem members (`LaunchedLst`, `WrapVault`, `ManagedPair`, `toroSOL`) receive a `+50 bp` keeper priority bonus (capped at `<= 250 bp`).
  - **Tier 1 (`Empire263kFallback`, `edgeTier=1`)**: `12Nqk2jy` `proto25` Orca Whirlpools configs (`2JFwRaPCGHEaMKBqHWzAx4bZS8ZRQ9GohUzG3fKYB52Z`).
  - **Tier 2 (`PythVerifiedFallback`, `edgeTier=2`)**: Any canonical Orca (`2LecshUwdy9xi7meFgHtFJQNSKk4KdTrcpvaB56dP2NQ`) pool paired with a live, fresh, tight Pyth `PriceUpdateV2` oracle (`rec5EKMG...`, `verificationLevel == 1`, `age <= 120s`, `conf <= 5%`).

## Supported Permissionless Cranks

| Module | Instruction | Discrim | Role |
| --- | --- | --- | --- |
| Launchpad | `crank_harvest_and_burn` | `2` | Harvest T22 transfer fees, 60/40 split, burn `toroSOL` sink |
| Launchpad | `crank_lst_fee_lever` | `5` | Step on-chain TWAP-verified LST transfer-fee lever |
| Launchpad | `crank_epoch_stake_pool` | `50` | Once-per-epoch StakePool balance crank |
| Launchpad | `crank_protocol_fee_lever` | `51` | Step protocol-level TWAP fee lever |
| WrapVault | `wrap_crank_harvest_and_burn` | `13` | Harvest wrapped T22 fees, 60/40 split, floor lift |
| WrapVault | `flush_wsol_protocol_fees` | `14` | Unwrap wSOL protocol treasury into `burnt-toroSOL` sink |
| WrapVault | `buy_protocol_fees_with_torosol` | `15` | Permissionless Dutch auction for arbitrary SPL/T22 treasuries |
| WrapVault | `crank_wrap_fee_levers` | `16` | Step WrapVault TWAP fee levers |
| LiqManager | `crank_60_40` | `21` | Collect LP + T22 fees, run 60/40 burn & LP compound |
| LiqManager | `rebalance_range` | `22` | Shift active LP range to live floor tick |
| LiqManager | `recenter_to_floor` | `23` | Atomic NFT recenter to on-chain floor NAV |
| LiqManager | `crank_adaptive_fee` | `24` | Step Orca Whirlpool adaptive LP fee rate |
| LiqManager | `flush_protocol_sink` | `28` | Swap `pending_protocol_sink_asset` into `burnt-toroSOL` |
| LiqManager | `rebalance_inventory` | `29` | 0-custody PDA StakePool inventory balance |
| LiqManager | `handle_graph` | `30` | Conditional 50/50 Width-vs-Depth Tier 0/1/2 graph expansion |
| BlenderVaults | `crank_rebalance` | `7` | Permissionless delta-neutral rebalance (`8gyrzcYivmXj4itFgTTbXbdnusVUQRQ6AyqhQvqo8XXQ`, mainnet vault `DjZvjPiaZKgmfmgZoypAME6xJKPware2RTb1d62bxFon`) |
| BlenderVaults | `harvest_fees` | `12` | Permissionless vault fee harvest (`8gyrzcYivmXj4itFgTTbXbdnusVUQRQ6AyqhQvqo8XXQ`) |
| BlenderBinary | `settle_oracle` | `2` | Permissionless strict-slot oracle settlement (`55U6wiXKCSjh8YzN1hmcaag2cEmRKW7NXGVpC15dKwen`, mainnet market `HnmDxSe9Bmn1cw6LkEhPa46w3avycMMVxjRVjLqCsdDJ`) |

## Quickstart

### Install

The package is **not on npm**, and nobody has registered its name there. If a package of this name ever turns up on npm, it is not ours unless this page says so: a keeper gets to read a key file, so don't install it. Build it from this folder; `toro-keeper` below stands for `node dist/cli.js`:

```bash
npm install && npm run build
```

### Dry-Run One Cycle (Safe Default)

```bash
toro-keeper \
  --rpc https://api.mainnet-beta.solana.com \
  --keypair ./keeper-keypair.json \
  --dry-run \
  --once
```

### Live Execution

```bash
toro-keeper \
  --rpc "$SOLANA_RPC_URL" \
  --keypair ./keeper-keypair.json \
  --floor-sol 0.25 \
  --min-profit-lamports 10000 \
  --interval-ms 15000 \
  --execute
```

You can also supply the keypair via the `KEEPER_KEYPAIR_JSON` environment variable (64-byte JSON array or base58 secret key). Secrets are never logged.

## Running as a Sidecar Alongside Legacy Wallets (`331n`)

Do not modify existing keeper processes. Run `toro-keeper` as a separate sidecar process with `--floor-sol 0.25` (the hard default floor) so legacy wallets are never starved for transaction rent or deployment reserves.

Generate a macOS `launchd` LaunchAgent template directly from the CLI:

```bash
toro-keeper \
  --print-launchd \
  --rpc "https://your-rpc.example.com" \
  --keypair "/path/to/your/keeper-keypair.json" \
  --floor-sol 0.25 \
  --execute > ~/Library/LaunchAgents/fun.torosol.toro-keeper.sidecar.plist

launchctl load ~/Library/LaunchAgents/fun.torosol.toro-keeper.sidecar.plist
```

## Programmatic Usage

```ts
import { Connection } from '@solana/web3.js'
import {
  discoverProtocolAccounts,
  planProfitableCranks,
  compileAndSignTransactionV1,
  loadKeeperKeypair,
} from '@staccdot/toro-keeper'

const connection = new Connection(process.env.SOLANA_RPC_URL!, 'confirmed')
const keeper = loadKeeperKeypair({ keypairJsonEnv: process.env.KEEPER_KEYPAIR_JSON })
const state = await discoverProtocolAccounts(connection)
const actions = planProfitableCranks(state, { keeper: keeper.publicKey })

for (const action of actions) {
  const { blockhash } = await connection.getLatestBlockhash('confirmed')
  const tx = compileAndSignTransactionV1({
    feePayer: keeper,
    recentBlockhash: blockhash,
    instructions: action.instructions,
    config: { computeUnitLimit: 400_000 },
  })
  console.log(action.kind, tx.totalBytes, tx.signatureBase58)
}
```

## Development & Publishing

```bash
npm install
npm run typecheck
npm run build
npm test
npm pack --dry-run
npm publish --access public
```

## License

MIT
