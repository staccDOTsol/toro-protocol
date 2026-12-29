> **Support independent research (one-time or monthly):** [Sponsor on GitHub Sponsors](https://github.com/sponsors/staccDOTsol)

<a href="https://fullstacc.fun"><img src="https://fullstacc.fun/hero.svg" alt="FullStacc Radio, Night Shift 24/7. Listen live." width="100%"></a>

▶ **[Listen live: FullStacc Radio 24/7](https://fullstacc.fun)** · [Embed the player](https://fullstacc.fun/embed) · [Stream URL](https://fullstacc.fun/stream)

---

# toro-protocol

**Given X, hold yielding-X.** A bot pays a toll to close an edge. Part of the toll is burned. Your claim on X steps up. That step opens the next edge. You are not the liquidity provider, and the climb is not a staking yield.

This repository holds the Solana program that does this for any X, with its keeper and its router adapters: SOL through a stake pool, any token through a vault. The first coin of the family, [toroSOL](https://github.com/staccDOTsol/torosol), is older and does not depend on this program.

That is the design. Below is the program as it stands. The nine coins were read on 2026-12-26 at 02:12 UTC (slot 486,025,955), every other state of the chain on 2026-12-25 between slot 485,886,121 (17:48 UTC) and slot 485,940,045 (21:03 UTC), unless another time stands next to it. One read-only script reads it again (Python only, no key, nothing is sent):

```bash
python3 scripts/check_coins.py
```

Live: [torosol.fun](https://torosol.fun/). Each coin has a page of its own with its line. You can go in with SOL and come out with SOL, whatever the coin is made of. Anybody can make a new one at [torosol.fun/create](https://torosol.fun/create), of SOL, USDC or toroSOL. The same numbers as JSON: [torosol.fun/v1/assets](https://torosol.fun/v1/assets).

## The ratio

`ratio = escrow(X) / supply(yielding token)`

It is 1 at the launch. From then on it is what one token pays out, before the exit toll. Take the wrapped SOL coin `GD3zCihwACgDj8fSJKw5nPgPRhgbbscVNtmaW4BThECT`:

**0.002545000 SOL in the vault / 0.002475000 tokens = 1.028283 SOL per token**

One line, no key, nobody to trust. The first answer is the vault, the second the supply:

```bash
for q in '"getTokenAccountBalance","params":["Gdj1extNe2nypTa7EHh1QJQWbWe6w7ahUU5oZWR5d5vQ"]' '"getTokenSupply","params":["GD3zCihwACgDj8fSJKw5nPgPRhgbbscVNtmaW4BThECT"]'; do curl -s https://api.mainnet-beta.solana.com -H 'content-type: application/json' -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":$q}"; echo; done
```

## The nine coins that run on it

They are small. Together they hold 0.158 SOL, 1.060 USDC and 0.078 toroSOL. Read them as working examples, not as markets. The name leads to the coin's page on the site, the address to the chain.

| Coin | In the vault or pool | Supply | Ratio | Toll on transfers now, from epoch 1127 (bounds) | To clear now / at the ceilings |
|---|---|---|---|---|---|
| [xSOL](https://torosol.fun/a/GD3zCihwACgDj8fSJKw5nPgPRhgbbscVNtmaW4BThECT) [`GD3z…hECT`](https://solscan.io/token/GD3zCihwACgDj8fSJKw5nPgPRhgbbscVNtmaW4BThECT) | 0.002545000 SOL | 0.002475000 | 1.028283 | 2.00%, 1.50% (1.25% to 3.75%) | 0.50% / 2.03% |
| [xSOL](https://torosol.fun/a/BiFTmLPu1jvfv3tJ6QLYBTDCHaDTG42sxZL6FAjgdk7w) [`BiFT…dk7w`](https://solscan.io/token/BiFTmLPu1jvfv3tJ6QLYBTDCHaDTG42sxZL6FAjgdk7w) | 0.001572802 SOL | 0.001508611 | 1.042550 | 2.00%, 1.50% (1.25% to 3.75%) | 0.50% / 2.03% |
| [xSOL](https://torosol.fun/a/ELL76JT5uHFykrg5EDYo6HFqwNGSTvZ2PExrcr7qf7id) [`ELL7…f7id`](https://solscan.io/token/ELL76JT5uHFykrg5EDYo6HFqwNGSTvZ2PExrcr7qf7id) | 0.001908750 SOL | 0.001856250 | 1.028283 | 2.09%, 1.59% (1.25% to 3.75%) | 0.50% / 2.03% |
| [xUSDC](https://torosol.fun/a/6P4sLxA2jAtPpCovk7q24AJ8ETFWwAu1KBWwVBLDqUJJ) [`6P4s…qUJJ`](https://solscan.io/token/6P4sLxA2jAtPpCovk7q24AJ8ETFWwAu1KBWwVBLDqUJJ) | 1.014628 USDC | 0.000258 | 3,932.667 | 9.50%, 9.00% (5% to 10%) | 8.51% / 10.80% |
| [xUSDC](https://torosol.fun/a/9XNZc3f2j4eYSPPF5YYbZ8JuCXBgCpk1giSpAdWK5QB) [`9XNZ…K5QB`](https://solscan.io/token/9XNZc3f2j4eYSPPF5YYbZ8JuCXBgCpk1giSpAdWK5QB) | 0.045451 USDC | 0 | nobody holds any | 9.50%, 9.00% (5% to 10%) | 10.11% / 13.90% |
| [xTORO](https://torosol.fun/a/8sWLmrh7YcN2dQMk9T9zH6HrP6eCdTzEVa9qiTkEvCEd) [`8sWL…vCEd`](https://solscan.io/token/8sWLmrh7YcN2dQMk9T9zH6HrP6eCdTzEVa9qiTkEvCEd) | 0.004831952 toroSOL | 0.004600468 | 1.050317 | 9.00%, 8.50% (5% to 10%) | 6.81% / 8.44% |
| [xTORO](https://torosol.fun/a/2WLijzdi5stcDtPAL1SaCTTTCHFuSsYz1a4NgRb4EYJy) [`2WLi…EYJy`](https://solscan.io/token/2WLijzdi5stcDtPAL1SaCTTTCHFuSsYz1a4NgRb4EYJy) | 0.072821323 toroSOL | 0.001575884 | 46.210 | 3.75%, 3.25% (1.25% to 3.75%) | 6.81% / 8.44% |
| [I057](https://torosol.fun/a/8KEDGpE6hmrZDZE4nfiSnpD6ieC3e3zPAvsFMkSY7zFb) [`8KED…7zFb`](https://solscan.io/token/8KEDGpE6hmrZDZE4nfiSnpD6ieC3e3zPAvsFMkSY7zFb) | 0.099221206 SOL | 0.095939104 | 1.034210 | 1.50%, no change waiting (1.50% to 5.00%) | 1.16% / 4.12% |
| [toroLST-JAhq](https://torosol.fun/a/JAhqoPcqNoqjBR6GTekookTJyLvVduqC6ecqCPoq9fYK) [`JAhq…9fYK`](https://solscan.io/token/JAhqoPcqNoqjBR6GTekookTJyLvVduqC6ecqCPoq9fYK) | 0.052818303 SOL | 0.022501870 | 2.347285 | 2.25%, 1.50% (1.50% to 5.00%) | 0.65% / no ceiling |

- **The names are only those of torosol.fun.** None of these coins carries a name on the chain, and several share one. The address decides; the full one is behind each short form.
- **"To clear"** is how far the ratio has to climb after your entry before you are ahead of plain X, when you go in and out through the vault or the pool. See "The cap".
- **2.35 is the work of tolls that had piled up.** Until 25 December nobody had collected the tolls of toroLST-JAhq, and 99% of its supply lay withheld in accounts. At 19:02 UTC the [keeper](#the-keeper) collected them for the first time: 0.0706 tokens. 0.0303 were burned. For another 0.0176 the pool paid 0.0176 SOL, which bought 0.0053 toroSOL that was burned as well. 0.0202 went to the account for the coin's own pool, 0.0014 to its creator, the operator, and 0.0011 to the keeper as a tip ([transaction](https://solscan.io/tx/zLziN8xyMBLV9SFTJmCgBryM1MMyjGSaF3D7odzhukxZsZ41zTJMFMsmqeQBccPukQR5J3KcJGRDhseWfqfBPED)). Such a pile is there only once. Today nobody but program accounts and the operator's keys holds this coin.
- **46 and 3,933 are mostly not the work of tolls.** On 19 December at 08:11 UTC the operator burned its own tokens of these two coins: [0.069497312 of 0.071073196 xTORO](https://solscan.io/tx/JG8sJLaP5aiMswN5tu7BrV22cEScen8SKSctByBhbYcpJxBJWoksadbcnLTTgsameSRtBnKvPH7LjTseexM58zd) and [10.418569 of 10.424507 xUSDC](https://solscan.io/tx/2L7Bvb7rdW3Y6ejzdFXqyppXsJaNYYgoSNZcxx8AaBEWWkqRU56QVLujxiTvHisRAXBMgAJqRjGEFV2o4g1S2g2). What was in the two vaults then belonged to the few tokens that were left.
- No yearly figures here: the seven wrapped coins were created and the two pool coins registered between 14 and 19 December 2026.

## One day of one coin

xUSDC `6P4s…` on 25 December. Neither `5vmEb…` nor `zYxhh…` is one of the operator's keys named on this page.

| UTC | What happened | In the vault | Supply | Ratio |
|---|---|---|---|---|
| before | | 11.340423 USDC | 0.005503 | 2,060.771 |
| 04:06:33 | `5vmEb…` bought 0.005004 xUSDC from the coin's own Orca pool for 0.0000268 toroSOL, lost 10% of it to the transfer toll and handed 0.004503 back to the vault for 8.945583 USDC. The exit toll of 3.6% stayed in the vault ([transaction](https://solscan.io/tx/4xvSMr87msQ6sYrq9Cu38dCsm1J4GhPmHv4gbTGD5BKSBEAbx4RNH1yyPx1D95K5HUobG6yBoqW4suVoD6JtB9L1)) | 2.394840 USDC | 0.001000 | 2,394.840 |
| 14:33:36 | `zYxhh…` collected 0.000516 xUSDC of withheld tolls. 0.000263 were burned, for 0.000129 the vault paid 0.308934 USDC to the protocol's treasury, 0.000117 went to the account for the coin's own pool and 0.000007 to `zYxhh…` as a tip. In the same transaction the key handed back 0.000311 xUSDC for 1.028557 USDC ([transaction](https://solscan.io/tx/y9bdwAaW947QmjxyocAVnDuEUUJV2LghRaiX5xwxRzzmmA5hiwxGXGUdHC9gPsF67DaQ91EqtU8SLYriEP6NFut)) | 1.057349 USDC | 0.000297 | 3,560.098 |
| 21:31:57 and 21:33:52 | The [keeper](#the-keeper) collected the 0.000050 xUSDC withheld since. 0.000027 were burned, for 0.000012 the vault paid 0.042721 USDC to the protocol's treasury, and 0.000011 went to the account for the coin's own pool ([first](https://solscan.io/tx/2WZx5Ui1bpXbEb7CoTzNPNr1KYvXMFSUFLthdGnQ7p1nqwZC8kQ4rRAHJSBzD8uoPbPWWdBRpEcfKWtPgX2irbLX), [second transaction](https://solscan.io/tx/4UzUg7AU1uR38CwGLauna5WBacTdYVVb3m3kYPcm5PaqP3MpSUFJG4mNEUPs71PnhJjkAkJ4VjCqwhMxpGuGpLdj)) | 1.014628 USDC | 0.000258 | 3,932.667 |

The ratio rose each time, for whoever held. The one who paid the first time was the pool: nobody had moved its price range since 14 December, so the operator's own liquidity was sold at a price from before the burn. That is the difference between a holder and a liquidity provider.

## The levers: tolls that move by themselves

- **Where they live.** Each coin has its own account (`WrapVault` or `LaunchedLst`) with its levers and a ring of 16 price observations, at least 15 seconds apart (`TwapRingBuffer` in [`crates/toro-common/src/fee_lever.rs`](crates/toro-common/src/fee_lever.rs)). Anybody may send the crank: `crank_lst_fee_lever` in [`launchpad.rs`](programs/toro-protocol/src/launchpad.rs), `crank_wrap_fee_levers` in [`wrap.rs`](programs/toro-protocol/src/wrap.rs).
- **Toll on transfers** (`apply_twap_snapshot_with_deadband`). Calm: one step toward the resting rate. Movement: up, in proportion to it. A jump beyond the shock mark: straight to the ceiling. Steps under 0.10 points are skipped unless they reach a bound. Token-2022 applies a new toll two epochs later, and while one is waiting no other is written.
- **Tolls in and out that act at once** (`step_realtime_fee_bps`). Calm, or a market at or below the ratio: one step down toward the minimum. Movement: up. Shock: ceiling.
- **The ceiling can only fall** (`creator_tune_params` refuses a higher one).
- **It looks for an optimum, it is not a wall.** A toll that no bot pays burns nothing. In calm it walks down until a crossing pays for some bot; in movement, when crossings pay anyway, it walks up.

The bounds in the source, lowest to highest:

| Lever | Chill | Balanced | MostAggro |
|---|---|---|---|
| Toll on transfers | 0.25% to 1% | 0.50% to 2.50% | 1.50% to 5% |
| Orca pool against toroSOL (`PairFeeLever`, [`liq_manager.rs`](programs/toro-protocol/src/liq_manager.rs)) | 0.15% to 0.60% | 0.25% to 1.20% | 0.30% to 2.50% |
| The same pool when its price is far from the ratio | 0.02% | 0.02% | 0.02% |
| Router | 0.02% to 0.15% | 0.05% to 0.30% | 0.10% to 0.50% |
| Referral share on a wrap | 0.05% to 0.25% | 0.10% to 0.50% | 0.15% to 1% |
| Stake pool, in and out | 0.10% to 0.50% | 0.25% to 1% | 0.50% to 2% |

**Which coins really run it** (chain, 2026-12-25):

- **All nine coins above.** Since 25 December, 19:02 UTC, the [keeper](#the-keeper) on the server cranks their levers ([the first time](https://solscan.io/tx/2ikq1JzMJxsrPegKJAh9TpM7XD52htZdFkmCqPaKEko1GPScPPcVVEEhSihjsmXUzqfJDz9SQonEztpuRDAxUaV)). Before that the operator's key `12Nqk2jyA3XNe3rPxAaLFixytmohnMrBfCsdwrCfWNm2` did it, 3 to 16 times each. I057 and toroLST-JAhq have the MostAggro bounds; the seven wrapped coins have bounds of their own, chosen at their creation.
- **Not the two Orca pools.** Their levers compute 1.18% (xTORO `8sWL…`) and 0.02% (xUSDC `6P4s…`), but the pools charge a fixed 0.05%, because the pair accounts do not hold the key that sets it.
- **Not the router.** Its lever has been cranked, but no swap has gone through it: its own counter stands at 0.
- **Not toroSOL.** Its transfer toll, 3% today, is set by hand with the operator's key `331n…`. No lever acts on it and it has no ceiling.

## What becomes of a collected toll

Not all of it is burned. First the protocol's part comes off (25% today; a lever of its own moves it, never above 50%), then a tip of at most 2.5% for whoever sent the crank, and at most 20% for the creator if the coin has one. Of what is left, 50% to 90% is burned, fixed when the coin is made, and the rest goes into the account for the coin's own Orca pool. A wrapped coin without a pool burns all that is left. The protocol's part of a launched coin buys toroSOL that is burned, and that of a coin made of toroSOL is burned as toroSOL; for the other wrapped coins the vault pays it out to the protocol's treasury. So far, up to 2026-12-26 02:15 UTC, as the program's own events say:

| Coin | Collected | Burned | Share burned |
|---|---|---|---|
| stacc | 0.132428743 | 0.058827112 | 44.4% |
| toroLST-ARpP | 0.086641877 | 0.038093248 | 44.0% |
| toroLST-JAhq | 0.070932862 | 0.030430204 | 42.9% |
| I057 | 0.006372680 | 0.004367366 | 68.5% |
| xTORO `8sWL…` | 0.000271380 | 0.000183183 | 67.5% |
| xSOL `BiFT…` | 0.000143628 | 0.000127115 | 88.5% |
| xUSDC `6P4s…` | 0.001160 | 0.000629 | 54.2% |
| toroUSDC, closed | 1.762187 | 1.309944 | 74.3% |
| toro2USDC, closed | 0.963275 | 0.651985 | 67.7% |

Nothing has been collected yet on the other four coins. The protocol's parts have burned 0.0282 toroSOL on top. toroSOL's own toll does not follow these rules: the operator's key collects it and its script decides, see [where the tolls went](https://github.com/staccDOTsol/torosol#where-the-tolls-went).

## The cap

The worst a one-shot holder can still be charged for the way in and the way out: the ceilings of the tolls on that way. The line has to climb by that much after the entry. The climb before the entry is not the buyer's.

- In [the table of the nine coins](#the-nine-coins-that-run-on-it) the first figure uses today's tolls, the second the ceilings, both for the way through the vault or the pool. The two xTORO coins include toroSOL's own 3% each way, which has no ceiling. For toroLST-JAhq the stake pool's tolls are in the hand of a plain wallet, `331n…`, so there is no ceiling to state.
- On a DEX the toll on transfers applies instead, on each move.
- An extra toll meets a key from its third trade of a wrapped coin in one slot, or from its seventeenth in about a week (`SlotReferenceFee` in [`slot_reference_fee.rs`](crates/toro-common/src/slot_reference_fee.rs), at most 10%, switched off for xUSDC `6P4s…`). One way in and one way out does not meet it, so it is not part of the cap. So far it has collected nothing.

## The ways out

**At once and in any size, for every coin named here that can be paid out.** The whole backing of a wrapped coin lies in its vault, that of I057, toroLST-JAhq, stacc and toroLST-ARpP in the reserve of their stake pool. None of it is staked, so there is no stake to wait for. One pause applies to the four coins on a stake pool and to the SOL way of the coins made of toroSOL: about every 26 hours, at an epoch change, the network pays out staking rewards for some 110 seconds, and until that is over the pool program takes no entry and pays no exit, on any site. (toroSOL is staked; [its ways out](https://github.com/staccDOTsol/torosol#the-ways-out) are on its own page.)

- **Wrapped coins:** `unwrap` pays the ratio minus the exit toll. The toll stays in the vault, so everybody who stays is paid at a higher ratio, and the last holder to leave pays no exit toll at all. After every wrap and unwrap the program checks that the ratio has not fallen (`assert_floor_monotonic` in `wrap.rs`). Eleven unwraps have gone through, by five keys, the last two on 25 December as shown above.
- **Launched coins:** Sanctum's stake pool program pays from the reserve.

Below, the largest ordinary wallet of each coin leaves with everything it has. The site quoted these exits on 2026-12-25, and a mainnet node ran them without a signature between slots 485,938,781 and 485,939,868 (20:58 to 21:02 UTC). It paid the quoted amount each time, to the last digit. Nothing was sent. xUSDC `9XNZ…` is missing because nobody holds any. The site can turn what is paid out into SOL on the same way, at the price of the swap, which stands next to the button.

| Coin | Handed in | Paid out | Charged |
|---|---|---|---|
| xSOL `ELL7…` | 0.001856250, all there is | 0.001908750 SOL | nothing, it is the last one out |
| xSOL `GD3z…` | 0.002475000, all there is | 0.002545000 SOL | nothing, it is the last one out |
| xSOL `BiFT…` | 0.001399857 | 0.001455771 SOL | 0.25% |
| xTORO `2WLi…` | 0.000949836 | 0.042468563 toroSOL | 3.24%, of it 3% for moving toroSOL |
| xTORO `8sWL…` | 0.002157050 | 0.002192125 toroSOL | 3.24%, of it 3% for moving toroSOL |
| xUSDC `6P4s…` | 0.000007 | 0.023823 USDC | 4.40% |
| I057 | 0.009590692 | 0.009854319 SOL | 0.65% |
| toroLST-JAhq | 0.002471601 | 0.005801552 SOL | nothing: the wallet is the operator's, which gets this toll. Others pay 0.15% |
| [stacc](https://torosol.fun/a/8DBGSYB2GZBHcWVnpUdMqyGhMxRbpo7nMFsaUPt7eLFq) | 0.185520375 | 0.209238925 SOL | 0.22% |
| [toroLST-ARpP](https://torosol.fun/a/ARpP8tFULRYiqoMmdAi4yMycVEuqgBnMkUbj8qBmE1av), which no wallet holds: bought for 0.01 SOL in the same run | 0.008696004 | 0.009813361 SOL | 0.22% |

**All this holds as long as the program exists.** Its upgrade key is one plain wallet, `331nEBz4i3XjyaUHVyHnpw9xBoW7D6P1qMPnUPd76Mth`. That wallet can replace or close the program at any time. What closing means shows in "What can no longer be paid out".

## The keeper

Since 25 December 2026 a keeper runs on a server around the clock. Its key pays the network fees and has no right of its own: everything it calls is open to anybody. All it sends is public: [`9ayqb6XmQtLnSTENjtfgtx3w37ewvuzf3rima6ioLGpK`](https://solscan.io/account/9ayqb6XmQtLnSTENjtfgtx3w37ewvuzf3rima6ioLGpK).

| It covers | It does not cover |
|---|---|
| the epoch update of toroSOL's pool and of the pools of I057, toroLST-JAhq, stacc and toroLST-ARpP. Until somebody has sent it, a pool takes no entry and pays no exit | the tolls collected on toroSOL itself. Only the operator's key `331n…` can take them out and burn them, and that key is not on the server |
| the levers of the nine coins, of the router and of the protocol's share | levers and tolls of the coins whose program is closed. Nothing can run them any more |
| collecting the tolls of the nine coins once enough has come together, and burning them the way the program prescribes | the toll that the two Orca pools charge, for the reason given above |
| the program's own positions in the two Orca pools: collecting their fees and moving the range to the ratio, once that is worth it | crossings. It brings no trade. No crossing, no toll, no step |
| coins launched or wrapped later. It finds them by itself | |

## What can no longer be paid out

The earlier address of this program, `toroWtvp…`, was [closed on 7 December 2026](https://solscan.io/tx/4TdAYpLMa9nQE8xo3kFugVkbJwM7Lw5QywNDLKmifjC8XJogQmescpPBLZ6FoJ9AogXkFK53YUpMJXuZ2z2DryV1) with the operator's key. A closed address [cannot be deployed to again](https://solana.com/docs/programs/deploying). So no living program can open the vaults that answer to it:

| Coin | Left in the vault | Supply | State |
|---|---|---|---|
| toroUSDC `FYyD1er1MQAquZBfncbVbUcoQyrcucyMLrpMTQnUwwG4` | 37.691622 USDC | 16.718758, 7 owners, the largest 97.9% | **cannot be paid out** |
| toro2USDC `3Sa4PBbWekqtzRZ4ks8zXAyjtgR2fANCFY8nFwWkzKde` | 16.302822 toroUSDC | 0.229674, 7 owners, the largest 78.8% | **cannot be paid out** |
| bKSH-PUMP `84ox7hwf6UuVgLCzJY1rN2zDBhLP56xmSfrw4qiETRJf` | 0.084596 each of twelve tokens | 0.000477 | cannot be paid out; its program `62c8…` is closed too |
| toro-kSH `8ahJ2D1VBGACB5y6JTenzDitQqMdGfUfUvZ7m4CV2Cnt` | nothing | 0.007910 | its program `62c8…` is closed too |
| stacc `8DBGSYB2GZBHcWVnpUdMqyGhMxRbpo7nMFsaUPt7eLFq` | 0.255352848 SOL in its stake pool | 0.225908898 | can be paid out, see above. Its transfer toll is frozen at 5%, and nobody can collect it. The tolls of its pool are frozen too, 2% in and 0.22% out |
| toroLST-ARpP `ARpP8tFULRYiqoMmdAi4yMycVEuqgBnMkUbj8qBmE1av` | 0.032037798 SOL in its stake pool | 0.028327488 | can be paid out, see above. No wallet holds any today: 96% lie in an Orca pool, the rest in accounts of the closed program. Its transfer toll is frozen at 4.25% |

**tUSDC is empty too, for another reason.** The coin `4RnKJDZ3EKsWnFqQ5zVgFeZfuf9WPFLfX8ZG7uRzSkHf` ran on a separate test program, and its escrow was emptied on 18 December 2026. 0.000001 USDC is left in `7j5ujZ5i7daRMz1xzEFEUgEmC4xbm5N8Mese1xbH7Fcy` against a supply of 0.019408 (slot 485,892,347). It is no longer a claim on anything and takes no new money.

A ratio can still be computed for toroUSDC (2.254 USDC on paper). Nobody will pay it. Do not buy toroUSDC or toro2USDC as a dollar coin. The site lists neither.

## Programs and keys

| Program | State |
|---|---|
| [`62sN5ruWpmEssLxmfwgvEPpsE9oAcUAhJgtWeDdNahHP`](https://solscan.io/account/62sN5ruWpmEssLxmfwgvEPpsE9oAcUAhJgtWeDdNahHP) | alive. Last deployed 2026-12-13 at 16:52:40 UTC, slot 481,081,632 |
| [`toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG`](https://solscan.io/account/toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG) | closed on 2026-12-07, for good |
| [`62c8kgj1MYxCsXqVkxBuTcdKZaBu5rwvkrH1uRpLAiHm`](https://solscan.io/account/62c8kgj1MYxCsXqVkxBuTcdKZaBu5rwvkrH1uRpLAiHm) | closed on 2026-12-08, for good |
| Sanctum's stake pool program [`SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY`](https://solscan.io/account/SP12tWFxD9oJsVWNavTTBZvMbA6gkAmxtVgxdqvyvhY) | alive, not ours |

The living one in detail: program data [`5BB2Q8MtChtNcJVX89NNoy7nTZtUwi4DtvXUgDKhK3Sb`](https://solscan.io/account/5BB2Q8MtChtNcJVX89NNoy7nTZtUwi4DtvXUgDKhK3Sb), 765,905 bytes, SHA-256 `a7a4bec2ea9c7da69f8c7bafc0c5678a55e2f52d5972d168c4150976cde893a9`, upgrade key `331nEBz4i3XjyaUHVyHnpw9xBoW7D6P1qMPnUPd76Mth`.

**Parts of the code in this repository still name the closed address,** among them `declare_id!` in `programs/toro-protocol/src/lib.rs`, `Anchor.toml` and both router adapters. As they stand, they call an address that no longer runs anything. Nothing published proves that the binary on the chain was built from this source; what is said above about live coins comes from their accounts, what is said about the rules comes from the source.

## What has run on it so far

All 441 transactions of the living address from its deployment on 13 December to 25 December 2026, 14:33 UTC. The operator's keys `12Nqk…` and `331n…` signed 409 of them, eight other keys 32. Who owns those eight is not known. The list: `getSignaturesForAddress` for `62sN5ruWpmEssLxmfwgvEPpsE9oAcUAhJgtWeDdNahHP`. What the server keeper has sent since 19:01 UTC comes on top, 22 transactions up to 2026-12-26 02:15 UTC. Nobody else has sent anything in that time.

| | Transactions | Signed by |
|---|---|---|
| Cranks of the transfer toll levers | 59 | the operator |
| Cranks of the router's lever and of the protocol share | 165 and 164 | the operator |
| Coins created or registered | 9 | the operator 4, other keys 5 |
| Wraps | 14 | the operator 4, other keys 10 |
| Unwraps | 11 | other keys |
| Collect and burn | 10 | the operator 4, other keys 6 |
| Cranks of the two Orca levers | 6 | the operator |
| Sale of the protocol's share for toroSOL that is burned | 1 | another key |
| Router swaps, `crank_60_40`, moving a pool's range, `handle_graph` | 0 | |

One transaction can do several of these. The others are preparations: settings, counters for new keys, the two Orca pools, one pool manager handed over, one epoch update.

## What the program does

1. **Launch a coin on a stake pool** ([`launchpad.rs`](programs/toro-protocol/src/launchpad.rs)). Anybody can launch a Token-2022 coin with a toll on transfers on top of an SPL or Sanctum stake pool. Each coin has its own lever (`AutoTwap`, `Hybrid` or `CreatorSet`), and a part of the tolls buys toroSOL that is burned.
2. **Wrap any token** ([`wrap.rs`](programs/toro-protocol/src/wrap.rs), after PR #694). `escrow / supply` for any SPL or Token-2022 token, also for one that is wrapped already, with a referral share for whoever brings a wrap and a crank that anybody may send to collect and burn. Of the collected tolls a share goes to the protocol's treasury. A falling auction sells that share for toroSOL, which is burned; the price can fall to 0.000001 toroSOL.
3. **Keep a pool near the ratio** ([`liq_manager.rs`](programs/toro-protocol/src/liq_manager.rs)). A coin can get an Orca pool against toroSOL whose position belongs to the program; two of the nine have one. Of the tolls it collects, 60% are burned and 40% go back into its range (`crank_60_40`; between 40% and 90% burned are allowed). The range can be moved to the ratio, and `handle_graph` can open further pools.
4. **Route** ([`router.rs`](programs/toro-protocol/src/router.rs), after OKX PR #4). SOL to any pool coin and back, coin to coin, and through toroSOL into wrapped and launched coins. The received amount is checked after every call, and `SlotReferenceFee` (PR #1508) makes repetition in one slot dearer each time.
5. **One transaction for everything.** Every flow fits into one `TransactionV1` (`0x81`, at most 4,096 bytes) and writes its events through a call to the program itself (`emit_cpi!`), so that no log gets cut. The site of the family is [torosol.fun](https://torosol.fun).

Built with Anchor v2 (`anchor-lang = "=2.0.0-rc.4"`, Pinocchio, `#![no_std]`).

## Disclosures

- **Nobody has audited this program.** It runs on Solana mainnet all the same.
- **Each coin has its own keys.** For wrapped and launched coins the key that sets and collects the toll on transfers is the coin's own program address (`WrapVault` or `LaunchedLst`), not a person's wallet. Eight of the nine have no creator key either, so their tolls move only through the lever and inside the bounds. toroLST-JAhq has one, the operator's: it can set the transfer toll by hand inside the bounds. toroSOL's are in the hand of the operator, `331nEBz4i3XjyaUHVyHnpw9xBoW7D6P1qMPnUPd76Mth`; nobody can freeze it, and only the pool program can make new toroSOL.
- **Tolls change.** Do not rely on a printed one. Read `olderTransferFee`, `newerTransferFee` and the epoch yourself: `spl-token display <mint> --program-2022`.
- **The operator trades in its own coins, on purpose.** The DEX volume of toroSOL and the paired pools contains declared flow of the operator's scripts ([torosol](https://github.com/staccDOTsol/torosol)). The climb of a ratio in the past is not the return of somebody who enters today, and the ratio is not the price in a thin pool.
- **Research forks:** links to `staccDOTsol/agave` or `staccDOTsol/lean-svm-jit` mean personal research forks and local test tools, not changes to Solana's validator or consensus.

This page describes a mechanism. It is not advice.

---

## Archive: the first deployment, 1 to 7 December 2026

Everything in this section belongs to the closed address `toroWtvp…`. The links still show what happened then.

| Item | Value then |
|---|---|
| Program ID | [`toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG`](https://solscan.io/account/toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG) |
| ProgramData | [`4jGmdfREbvB4s4sfF8HD2JMnbbJBQ6TeE73j8YvZoYcw`](https://solscan.io/account/4jGmdfREbvB4s4sfF8HD2JMnbbJBQ6TeE73j8YvZoYcw) (`811,784` bytes allocated) |
| Upgrade Authority | [`331nEBz4i3XjyaUHVyHnpw9xBoW7D6P1qMPnUPd76Mth`](https://solscan.io/account/331nEBz4i3XjyaUHVyHnpw9xBoW7D6P1qMPnUPd76Mth) (until the address was closed) |
| `v2.2`: deploy slot and size | Slot `476107808` · `806,736` bytes (`54` ixs incl. `disc 31`, `disc 55`, `disc 56`) · SHA-256 `f61335638addb2311a9aebd348b8b65f80ffdd6c286012f5f8d6d017acde7f9e` |
| `v2.2`: upgrade and extend transactions | [Upgrade `L75BNoq…`](https://solscan.io/tx/L75BNoqTvudhTAJEQGfJiZJ2KQDhaeznC7F9MEqBqzAe89GfpcHBfMW9y1DxLFNoNJQurHKxs1U26WmsS2ZMnS8) · [Extend `5jWc4HRS…`](https://solscan.io/tx/5jWc4HRSuW9N1uUPnhz5HGNDrZy1TfwW9i4bTYHpGvFqe26GgNQS5A3ivhj9zFSUde3hVij6jYFvY3hUtft3NKra) |
| `disc 56`: pool manager handed to the program (2 of 2) | [`toroLST-ARpP` `4qJ39cD4…`](https://solscan.io/tx/4qJ39cD4bpNwN1zi7pAz7gs1bThi49KbTQdaHSYKRzyd9U6gYUSULiGARG47AgvQAZKTFhXXaGNi8yHrnTxfPivS) · [`stacc` `3Vfvexsi…`](https://solscan.io/tx/3VfvexsiKsErTEYwCqE6dpMtWtrvVjvSuUb37xgukDeBuhcxLSayNqGgPtX5LHKjibBVjt7N78UsCMFEEaHtk8BT) |
| First `v2.0` deploy transaction (slot `476023942`) | [`3Td1CENn4c91EwQNrHBm6dEXYAQ7rpimm6ARU5K6c4ZtfieaPpTutFCDyF1cWwqyQmem5UMHsPdpJPuF7kgsiCNR`](https://solscan.io/tx/3Td1CENn4c91EwQNrHBm6dEXYAQ7rpimm6ARU5K6c4ZtfieaPpTutFCDyF1cWwqyQmem5UMHsPdpJPuF7kgsiCNR) |
| `ProtocolConfig` | [`5kk4kMach5poWsQcs7pqUWgyd5ALW7xAw7sLatyxfSkf`](https://solscan.io/account/5kk4kMach5poWsQcs7pqUWgyd5ALW7xAw7sLatyxfSkf) (`MostAggro`) |
| `RouterConfig` | [`3fQJyGME4AJrfTCYUh1s6zP4mNGmfio7KW5hLM61UoC6`](https://solscan.io/account/3fQJyGME4AJrfTCYUh1s6zP4mNGmfio7KW5hLM61UoC6) |
| toroSOL mint (not part of this program, alive) | [`Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt`](https://solscan.io/account/Gmd2K22WVRjhMH7eFfAWNa2y782zKSgHcgd8Gd457Mzt) |
| BlenderVaults programs (closed as well) | `blender_vaults` [`8gyrzcYivmXj4itFgTTbXbdnusVUQRQ6AyqhQvqo8XXQ`](https://solscan.io/account/8gyrzcYivmXj4itFgTTbXbdnusVUQRQ6AyqhQvqo8XXQ) · `blender_venue` [`9ENg28pf5XrzQb9syLZyb9VWmUT4widnNyR3aaCN43k7`](https://solscan.io/account/9ENg28pf5XrzQb9syLZyb9VWmUT4widnNyR3aaCN43k7) · `blender_binary` [`55U6wiXKCSjh8YzN1hmcaag2cEmRKW7NXGVpC15dKwen`](https://solscan.io/account/55U6wiXKCSjh8YzN1hmcaag2cEmRKW7NXGVpC15dKwen) |
| BlenderVaults `toroSOL/USDC` accounts (leftovers) | Vault [`DjZvjPiaZKgmfmgZoypAME6xJKPware2RTb1d62bxFon`](https://solscan.io/account/DjZvjPiaZKgmfmgZoypAME6xJKPware2RTb1d62bxFon) · ShortPool [`GnsbrqxuWD2bgAow7DYxJAdnbEBFANmt2jjKBK7zWDJP`](https://solscan.io/account/GnsbrqxuWD2bgAow7DYxJAdnbEBFANmt2jjKBK7zWDJP) · VenueMarket [`FwX2X3iFyk41A6PwQAYnBfMCf313j4YbptgWWUbiyERi`](https://solscan.io/account/FwX2X3iFyk41A6PwQAYnBfMCf313j4YbptgWWUbiyERi) · VenueBank [`DeNZ5P3ohEDJ4YjRKEMfTPYtDLVVF2BSyLrAYGQu3xuh`](https://solscan.io/account/DeNZ5P3ohEDJ4YjRKEMfTPYtDLVVF2BSyLrAYGQu3xuh) · BinaryMarket [`HnmDxSe9Bmn1cw6LkEhPa46w3avycMMVxjRVjLqCsdDJ`](https://solscan.io/account/HnmDxSe9Bmn1cw6LkEhPa46w3avycMMVxjRVjLqCsdDJ) |

### The 24 test transactions of 1 December

Every confirmed transaction with the coins, stake pools, vaults, pairs and Orca pools it created, its size, its compute units and its decoded events:

- Markdown report: [docs/MAINNET_E2E_RECEIPTS.md](docs/MAINNET_E2E_RECEIPTS.md)
- Machine-readable JSON: [receipts/mainnet_e2e_catalog.json](receipts/mainnet_e2e_catalog.json)
- Reproducible script: [scripts/mainnet_e2e_litany.ts](scripts/mainnet_e2e_litany.ts)

What they showed on mainnet (all as `0x81` `TransactionV1`, the largest 1,421 bytes):
- **A wrap of a wrap (PR #694)**: `USDC` -> `toroUSDC` (`FYyD1er1MQAquZBfncbVbUcoQyrcucyMLrpMTQnUwwG4`, `1.000000 -> 1.010452 USDC`, `+1.05%`) -> `toro2USDC` (`3Sa4PBbWekqtzRZ4ks8zXAyjtgR2fANCFY8nFwWkzKde`, `1.000000 -> 1.017923 toroUSDC`, `+1.79%`) = **`1.028562x` stacked USDC floor (`+2.86%`)** at the end of the test. Neither coin can be paid out any more.
- **A coin launched on a stake pool**: `ARpP8tFULRYiqoMmdAi4yMycVEuqgBnMkUbj8qBmE1av` on Sanctum `SP12tWFx...` StakePool `75h5aG9VPdsVrE9jjUF79zVJJgvQMdLmyHP76RUFGyrh` (`1.000000 -> 1.015192 SOL`, `+1.52%`) + atomic OKX PR #4 `swap_lst_to_lst` into `toroSOL`.
- **A pool position held by the program, and `handle_graph` (disc `30`)**: `ManagedPair` `DnNSoB1KQrrue2rZdjDgc8eYxBU7KnE1o4AQDZPZ3LNr`, core Whirlpool `AowCFrJnuwXFCqXrukTpnrAwUsN8TjKcLLWdDg5ENrW6`, and Tier-0 `PreferredMember` Width edge `toro2USDC / toroSOL` (`BDVSAJqju1thg2KtCn3ei3QLpjqFoyKeTTo24XzzKwh8`) expanded via [`5Zfsb9qPVK...`](https://solscan.io/tx/5Zfsb9qPVKcRpTnjLjgEjpouagQ7ewySoiGpW8PCp3inkt3YYF5eyxy3rQZs5gMBwFHY6ChaDCF82DAAoH6zNDsB).

## Repository Layout

| Path | Description |
|---|---|
| `programs/toro-protocol/` | Unified Anchor v2 (Pinocchio) on-chain program (`launchpad`, `wrap`, `liq_manager`, `router`, `fee_levers`, `slot_ref_fee`, `cpi`, `state`) + `lean-svm-jit` / `litesvm` adversarial SBF tests |
| `crates/toro-common/` | Shared `#![no_std]` math, StakePool/T22/Orca layouts, PR #694 rate math, `FeeLever` TWAP ring buffer, and PR #1508 `SlotReferenceFee` ratchet |
| `packages/toro-keeper/` | [The keeper](packages/toro-keeper/README.md) in its first version, for the closed address. The one that runs is on the branch [`feat/server-keeper`](https://github.com/staccDOTsol/toro-protocol/tree/feat/server-keeper/packages/toro-keeper). Not on npm |
| `adapters/` | Zero-registry aggregator adapters ([adapters/toro_router.rs](adapters/toro_router.rs), [adapters/toro_router.ts](adapters/toro_router.ts)) matching OKX PR #4 ergonomics |
| `scripts/` | [scripts/check_coins.py](scripts/check_coins.py) reads every coin from the chain, nothing is sent. [scripts/mainnet_e2e_litany.ts](scripts/mainnet_e2e_litany.ts) made the test transactions of 1 December and their catalog |
| `docs/` | Mainnet receipts, Anchor v2 build guide, PR #694 / PR #1508 / PR #4 technical specs, and `lean-svm-jit` Anchor v2 patch |
| `receipts/` | Structured JSON receipt catalog (`mainnet_e2e_catalog.json`) |

## Build & Test

Tests execute against **[`staccDOTsol/lean-svm-jit`](https://github.com/staccDOTsol/lean-svm-jit)** (pinned to [`adb5947`](https://github.com/staccDOTsol/lean-svm-jit/commit/adb594757eb6d47e99a3c277b7dd648458646b91) with Anchor v2 SIMD-0321 `r2`, `sol_curve_validate_point`, `CreateAccountAllowPrefund`, and `sol_log_data` support) and cross-check differentially against Agave `litesvm`.

```bash
# Build the Anchor v2 SBF binary (requires Solana platform-tools v1.57+ for rustc 1.95 MSRV)
cargo build-sbf --tools-version v1.57 --manifest-path programs/toro-protocol/Cargo.toml

# Run all unit + lean-svm-jit / LiteSVM integration & adversarial tests
cargo test --workspace

# Build & test the permissionless keeper CLI/SDK
cd packages/toro-keeper
npm install && npm run typecheck && npm run build && npm test
```

## License

Apache-2.0 (on-chain workspace) / MIT (`packages/toro-keeper`).
