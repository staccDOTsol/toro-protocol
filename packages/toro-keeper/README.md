# @staccdot/toro-keeper

Permissionless upkeep for **toroSOL** and for everything launched on **toro-protocol** (`62sN5ruWpmEssLxmfwgvEPpsE9oAcUAhJgtWeDdNahHP`).

Two keepers in one package:

| | Command | For whom |
| --- | --- | --- |
| **Server keeper** | `toro-keeper serve` | Runs all upkeep that nobody is paid for: epoch updates, fee levers, harvests and burns. Pays the network fees itself and passes the tips on. |
| **Bounty keeper** | `toro-keeper --execute` | Anyone who wants to earn the tips that the program pays (2.5% at most). Only sends what brings more than it costs. |

Both simulate every transaction before they sign it and send native version 1 transactions (`0x81`, up to 4,096 bytes).

The package is **not on npm**. Build it from this folder; `toro-keeper` below stands for `node dist/cli.js`:

```bash
npm install && npm run build
```

## Server keeper

```bash
toro-keeper simulate --payer <any funded public address>   # one full round against mainnet, signs and sends nothing
toro-keeper serve                                          # the service
toro-keeper status                                         # balance, last epoch update per pool, last crank per kind, what waits, errors
```

- **Epoch first.** One small read a minute shows epoch, balance and all stake pools. Pools are updated as soon as the rewards of the old epoch are paid out.
- **New launches need no restart.** The whole protocol is read every five minutes.
- **Nothing is signed blind.** A crank that the network would refuse is not sent. It is tried again after 10 minutes, then after 20, up to 6 hours.
- **Tips.** Where the program pays one, the keeper names an account of the coin, of its creator or of toroSOL as the receiver. Only if there is none does it open an account of its own.
- **No dust.** Epoch updates aside, a transaction has to move at least 0.00005 SOL (ten network fees) and at least twice what it costs, rent of new accounts included. A recentre may cost a twentieth of the position. Whatever is too little stays where it is and adds up; `toro-keeper status` lists it.
- **Values come from the chain.** A wrapped coin is worth its reserve divided by its supply, toroSOL and launched LSTs their share of their stake pool. Dollars become SOL at the price of Orca's SOL/USDC pool `Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE`. What cannot be valued waits. Amounts are read again right before a harvest, and only from nodes that know the keeper's last transaction.
- **Limits.** Works above 0.02 SOL and only watches below that. At most 0.005 SOL a day; epoch updates are exempt.
- **Cost.** About 0.00002 SOL a day: two or three epoch updates, now and then a harvest or a change of fees. 0.1 SOL lasts for years.

### What it cranks

Everything in this table may be called by **anyone**. "Checked" is the answer of mainnet to a simulation on 2026-12-25 (epoch 1124).

| Crank | What it does | When it is sent | Checked |
| --- | --- | --- | --- |
| Epoch update of a stake pool (stake pool program `6`, `7`, `8`) | Takes stake, supply and price into the new epoch. Without it nobody can stake or unstake, and burns are refused. | toroSOL, every launched LST and two pools of closed programs: once per epoch, right after the rewards are paid out | accepted, 46,529 units for toroSOL, 8,321 for a pool without validators |
| `crank_epoch_stake_pool` (`50`) | The same for a launched LST, and notes the epoch in its launch record. | Instead of the direct update as soon as the LST has a fee account | accepted, 16,416 |
| Supply sync (stake pool `7`, or `50`) | After a burn the pool takes over the smaller supply, which lifts the price. | Once an hour at most, when 0.00005 SOL is at stake. toroSOL: also for tiny differences, every 6 hours, while collected fees wait to be burned | accepted for all three pools |
| toroSOL fee harvest (Token-2022) | Collects withheld transfer fees from holder accounts into the mint. | Looked at every hour | accepted, 4,411 |
| `crank_harvest_and_burn` (`2`) | Harvests an LST's transfer fees: burns, liquidity share, creator share, toroSOL burn. Creates missing accounts of the LST once. | When worth it | accepted, 193,584 to 220,618 |
| `wrap_crank_harvest_and_burn` (`13`) | The same for a wrapped coin, lifts its floor. | When worth it | accepted, 45,247 |
| `flush_wsol_protocol_fees` (`14`) | Burns toroSOL with the wSOL from a coin's fee treasury. | When worth it | accepted with a filled treasury, 123,540; all are empty today |
| `flush_router_fee_vault_to_sink` (`47`) | The same with the router's fees. | When worth it | accepted with a filled vault, 114,703; empty today |
| `crank_60_40` (`21`) | Collects a pair's trading fees: 60% burn, 40% liquidity. | When worth it | accepted on both pairs, 90,324 and 168,394 |
| `flush_protocol_sink` (`28`) | Swaps a pair's protocol share into toroSOL and burns it. | After `21`, when worth it and the pool pays what the coins are worth | accepted after a simulated trade, 105,215 |
| `recenter_to_floor` (`23`) | Moves a pair's position to its floor, creates missing tick arrays. | Out of range, once a day per pair at most | accepted on both pairs, about 380,000 and 460,000. For the second one it costs more than the position is worth today, so it is left alone |
| `rebalance_range` (`22`) | Moves the range without a new position. | When the program allows it | refused today; the recentre does the job |
| `rebalance_inventory` (`29`) | Turns a pair's surplus of its coin into toroSOL. | When worth it, and the swap can pass | not sent today. The program accepts a swap that loses 10% at most, but the transfer tolls of the coin (9.5% and 10%) and of toroSOL (3%) alone take more. It starts by itself once the coin's toll is down to about 7% |
| `collect_graph_edge_fees` (`31`) | Collects fees of bridge positions. | When there are any | no bridge position exists yet |
| `crank_lst_fee_lever` (`5`), `crank_wrap_fee_levers` (`16`), `crank_adaptive_fee` (`24`), `crank_router_fee_lever` (`43`), `crank_protocol_fee_lever` (`51`) | Move the fees of LSTs, wrapped coins, pairs, router and protocol by their price averages. | Looked at every 30 minutes, sent in one transaction when the change is worth it: the step of a fee or of a noted price, times the coin's reserve | accepted, 139,230 for all of them |
| `CrankFees` (`3`) of `Fwd8W2RJ3ptGutucK1aTUYfe8iXj37WtjQBzUx7awF9K` (tUSDC and later coins there) | Collects withheld fees, burns half. | Looked at every hour, when worth it | accepted, 12,130 |

### What it leaves alone

| | Why |
| --- | --- |
| Burning toroSOL's collected fees | Only the key that may withdraw them can do it. That key is not on the server. The harvest and the supply sync above prepare the burn. |
| `buy_protocol_fees_with_torosol` (`15`), `handle_graph` (`30`) | Open to anyone, but they spend the caller's own tokens or open positions with them. |
| `burn_to_torosol_sink` (`3`), `burn_torosol_sink` (`4`) | Burn the caller's own tokens. |
| `accept_stake_pool_manager` (`56`) | Needs the signature of the pool's current manager. |
| `6`, `7`, `17`, `18`, `25`, `26` | Only a coin's creator. |
| `44`, `45`, `52`, `53` | Only the authority of router or protocol. |
| `0`, `1`, `8`, `9`, `10`, `11`, `12`, `19`, `20`, `27`, `33` to `42`, `46`, `54`, `55` | Set-up and trades of users, no upkeep. |
| Coins of closed programs | Their programs are gone, so nobody can crank their levers, harvests, wraps and pairs any more. `toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG`: toroLST-ARpP, stacc, toroUSDC, toro2USDC and four pairs. `62c8kgj1MYxCsXqVkxBuTcdKZaBu5rwvkrH1uRpLAiHm`: bKSH-PUMP, toro-kSH. The stake pools of toroLST-ARpP and stacc still take the epoch update, and they get it, so that holders can unstake. |

### Installing it on a Linux server

Needs systemd 254 or newer and node 20 or newer in `/usr/local/bin`.

```bash
npm install && npm run bundle                # needs bun, puts everything into dist/server
scp -r dist/server root@host:/root/toro-keeper-install
ssh root@host sh /root/toro-keeper-install/install.sh
```

`install.sh` creates the user `toro-keeper` and has it make a **new key on that machine**. The key file can only be read by that user and is never shown; the script prints the address to top up. Then:

```bash
systemctl enable --now toro-keeper
toro-keeper-status
journalctl -u toro-keeper -f
```

RPC nodes go into `/etc/toro-keeper.env` as `TORO_KEEPER_RPC_URLS`, separated by commas, first choice first. Their addresses can hold a key, so they belong there and not on a command line; logs show host names only. Without the file two public nodes are used. A node that refuses, lags or times out rests for a while and the next one takes over.

The key pays fees and nothing else. Keep only fee money on it: there is no copy.

## Bounty keeper

```bash
# One round, nothing is sent (the default)
toro-keeper --rpc https://api.mainnet-beta.solana.com --keypair ./keeper-keypair.json --dry-run --once

# Live
toro-keeper --rpc "$SOLANA_RPC_URL" --keypair ./keeper-keypair.json \
  --floor-sol 0.25 --min-profit-lamports 10000 --interval-ms 15000 --execute
```

- Sends only with `--execute`, and only when the tip is worth more than the fee plus `--min-profit-lamports`.
- `--operator-maintenance` adds cranks that pay no tip.
- `--fallback-rpc` names a second node for the case that the first one returns an empty protocol.
- The key can also come from `KEEPER_KEYPAIR_JSON` (64-byte JSON array or base58). It is never logged.
- `handle_graph` (`30`) opens bridge positions in three tiers: members of the protocol first, then pools of the configs of `12Nqk2jyA3XNe3rPxAaLFixytmohnMrBfCsdwrCfWNm2`, then Orca pools with a fresh and tight Pyth price.
- `toro-keeper --help` lists all options, `--print-launchd` prints a LaunchAgent for macOS.

Run it with a wallet of its own when other keepers share the machine; the floor of 0.25 SOL keeps rent and fees in reserve.

## As a library

```ts
import { Connection } from '@solana/web3.js'
import { compileAndSignTransactionV1, discoverProtocolAccounts, loadKeeperKeypair, planProfitableCranks } from '@staccdot/toro-keeper'

const connection = new Connection(process.env.SOLANA_RPC_URL!, 'confirmed')
const keeper = loadKeeperKeypair({ keypairJsonEnv: process.env.KEEPER_KEYPAIR_JSON })
const state = await discoverProtocolAccounts(connection)

for (const action of planProfitableCranks(state, { keeper: keeper.publicKey })) {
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

`stake_pool.ts` builds the epoch update of any SPL stake pool, `rpc_pool.ts` puts several RPC nodes behind one `fetch`, `blender_adapter.ts` builds instructions for BlenderVaults and BlenderBinary (neither keeper sends those).

## Development

```bash
npm install
npm run typecheck
npm test            # needs bun, but no network
npm run build
npm run bundle      # one file for a server, needs bun
```

## License

MIT
