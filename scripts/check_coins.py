#!/usr/bin/env python3
"""Read every coin of the protocol from the chain: escrow, supply, ratio, tolls, last price observation, whether its program still exists,
and what the program's Orca pools and its router have done so far.

    python3 scripts/check_coins.py

Only the Python standard library. No key, no wallet, nothing is sent.
Another endpoint: RPC_URL=https://... python3 scripts/check_coins.py
The account layouts are those of programs/toro-protocol/src/wrap.rs (WrapVault),
programs/toro-protocol/src/state.rs (LaunchedLst), programs/toro-protocol/src/liq_manager.rs (ManagedPair),
programs/toro-protocol/src/router.rs (RouterConfig) and crates/toro-common/src/fee_lever.rs (FeeLever, TwapRingBuffer).
"""
import base64, hashlib, json, os, struct, sys, time, urllib.error, urllib.request

URL = os.environ.get("RPC_URL", "https://api.mainnet-beta.solana.com")
PROGRAMS = ["62sN5ruWpmEssLxmfwgvEPpsE9oAcUAhJgtWeDdNahHP", "toroWtvp7DNVwSBp3RiYf3g8yydrmRUgmmvfHkwBbqG", "62c8kgj1MYxCsXqVkxBuTcdKZaBu5rwvkrH1uRpLAiHm"]
ABC = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
# The names torosol.fun uses. These mints carry no name on the chain, so the address decides.
NAMES = {
    "8KEDGpE6hmrZDZE4nfiSnpD6ieC3e3zPAvsFMkSY7zFb": "I057",
    "84ox7hwf6UuVgLCzJY1rN2zDBhLP56xmSfrw4qiETRJf": "bKSH-PUMP",
    "8DBGSYB2GZBHcWVnpUdMqyGhMxRbpo7nMFsaUPt7eLFq": "stacc",
    "8ahJ2D1VBGACB5y6JTenzDitQqMdGfUfUvZ7m4CV2Cnt": "toro-kSH",
    "3Sa4PBbWekqtzRZ4ks8zXAyjtgR2fANCFY8nFwWkzKde": "toro2USDC",
    "ARpP8tFULRYiqoMmdAi4yMycVEuqgBnMkUbj8qBmE1av": "toroLST-ARpP",
    "JAhqoPcqNoqjBR6GTekookTJyLvVduqC6ecqCPoq9fYK": "toroLST-JAhq",
    "FYyD1er1MQAquZBfncbVbUcoQyrcucyMLrpMTQnUwwG4": "toroUSDC",
    "BiFTmLPu1jvfv3tJ6QLYBTDCHaDTG42sxZL6FAjgdk7w": "xSOL",
    "ELL76JT5uHFykrg5EDYo6HFqwNGSTvZ2PExrcr7qf7id": "xSOL",
    "GD3zCihwACgDj8fSJKw5nPgPRhgbbscVNtmaW4BThECT": "xSOL",
    "2WLijzdi5stcDtPAL1SaCTTTCHFuSsYz1a4NgRb4EYJy": "xTORO",
    "8sWLmrh7YcN2dQMk9T9zH6HrP6eCdTzEVa9qiTkEvCEd": "xTORO",
    "6P4sLxA2jAtPpCovk7q24AJ8ETFWwAu1KBWwVBLDqUJJ": "xUSDC",
    "9XNZc3f2j4eYSPPF5YYbZ8JuCXBgCpk1giSpAdWK5QB": "xUSDC",
    "So11111111111111111111111111111111111111112": "SOL",
    "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v": "USDC",
}
PRESETS = {0: "Chill", 1: "Balanced", 2: "MostAggro", 255: "own bounds"}


def rpc(method, *params):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    for wait in (2, 5, 11, 11, 11, 0):
        try:
            req = urllib.request.Request(URL, body, {"Content-Type": "application/json", "User-Agent": "check-coins"})
            answer = json.load(urllib.request.urlopen(req, timeout=40))
            if "result" in answer:
                return answer["result"]
            error = answer.get("error")
        except (urllib.error.URLError, OSError, ValueError) as e:
            error = e
        time.sleep(wait)
    sys.exit(f"{method}: {error}")


def enc(raw):
    n, s = int.from_bytes(raw, "big"), ""
    while n:
        n, r = divmod(n, 58)
        s = ABC[r] + s
    return "1" * (len(raw) - len(raw.lstrip(b"\0"))) + s


def parsed(address):
    value = rpc("getAccountInfo", address, {"encoding": "jsonParsed", "commitment": "finalized"})["value"]
    return value["data"]["parsed"]["info"] if value and isinstance(value["data"], dict) else None


def raw(address):
    r = rpc("getAccountInfo", address, {"encoding": "base64", "commitment": "finalized"})
    return r["context"]["slot"], base64.b64decode(r["value"]["data"][0]) if r["value"] else None


def alive(program):
    data = raw(program)[1]
    return bool(data) and len(data) == 36 and raw(enc(data[4:36]))[1] is not None


def accounts(program, kind):
    tag = hashlib.sha256(f"account:{kind}".encode()).digest()[:8]
    found = rpc("getProgramAccounts", program, {"encoding": "base64", "commitment": "finalized", "filters": [{"memcmp": {"offset": 0, "bytes": enc(tag)}}]})
    return [(x["pubkey"], base64.b64decode(x["account"]["data"][0])[8:]) for x in found]


def mint(address):
    """symbol, supply, decimals, transfer toll now, next toll and its epoch"""
    m = parsed(address)
    ext = {e["extension"]: e["state"] for e in m.get("extensions", [])}
    now = after = None
    if "transferFeeConfig" in ext:
        old, new = ext["transferFeeConfig"]["olderTransferFee"], ext["transferFeeConfig"]["newerTransferFee"]
        live = new if EPOCH >= new["epoch"] else old
        now, after = live["transferFeeBasisPoints"], None if live is new else (new["transferFeeBasisPoints"], new["epoch"])
    return ext.get("tokenMetadata", {}).get("symbol") or NAMES.get(address, address[:4]), int(m["supply"]), m["decimals"], now or 0, after


def lever(data, at):
    """rate now, lowest, highest, in hundredths of a percent"""
    return struct.unpack_from("<3H", data, at + 32)


def observed(data, at):
    when = struct.unpack_from("<q", data, at + 16)[0]
    return time.strftime("%Y-%m-%d %H:%M:%S UTC", time.gmtime(when)) if when else "never"


pct = lambda bps: f"{bps / 100:.2f}%"
EPOCH = rpc("getEpochInfo", {"commitment": "finalized"})["epoch"]


def climb(*tolls):
    keep = 1.0
    for bps in tolls:
        keep *= 1 - bps / 10_000
    return f"{100 * (1 / keep - 1):.2f}%"


def main():
    slot = rpc("getSlot", {"commitment": "finalized"})
    print(f"slot {slot:,}, {time.strftime('%Y-%m-%d %H:%M:%S', time.gmtime(rpc('getBlockTime', slot)))} UTC, epoch {EPOCH}")
    for program in PROGRAMS:
        lives = alive(program)
        if not accounts(program, "WrapVault") and not accounts(program, "LaunchedLst"):
            print(f"\n== program {program}: {'exists' if lives else 'CLOSED'}; its accounts have an older layout that this script does not read")
            continue
        print(f"\n== program {program}: {'exists' if lives else 'CLOSED: nothing can be wrapped, unwrapped, cranked or burned by it any more'}")
        for vault, v in accounts(program, "WrapVault"):
            of, coin, escrow = enc(v[0:32]), enc(v[64:96]), enc(v[96:128])
            unit, _, places, unit_toll, _ = mint(of)
            symbol, supply, decimals, now, after = mint(coin)
            held = int(parsed(escrow)["tokenAmount"]["amount"])
            _, low, high = lever(v, 416)
            out, _, out_max = lever(v, 472)
            flags, enter, _, enter_max = v[1729], *struct.unpack_from("<3H", v, 1730)
            if not flags & 1:
                enter = enter_max = 0
            ratio = f"{held / 10**places / (supply / 10**decimals):,.6f} {unit} each" if supply else "nobody holds any"
            print(f"\n{symbol} {coin}, wraps {unit}")
            print(f"  {held / 10**places:.{places}f} {unit} in escrow / {supply / 10**decimals:.{decimals}f} {symbol} = {ratio}")
            print(f"  toll on transfers {pct(now)} now" + (f", {pct(after[0])} from epoch {after[1]}" if after else "") + f"; lever {pct(low)} to {pct(high)} ({PRESETS.get(v[1720])}); last price observation {observed(v, 640)}")
            if lives:
                print(f"  toll in {pct(enter)}, out {pct(out)}" + (f", plus {pct(unit_toll)} each way for moving {unit} itself" if unit_toll else "") + f"; climb needed after the entry {climb(unit_toll, enter, out, unit_toll)}, at the ceilings {climb(unit_toll, enter_max, out_max, unit_toll)}")
            else:
                print(f"  CANNOT BE PAID OUT: the escrow {escrow} answers only to {vault}, an address of the closed program")
        for launch, v in accounts(program, "LaunchedLst"):
            coin, pool = enc(v[0:32]), enc(v[32:64])
            symbol, supply, decimals, now, after = mint(coin)
            data = raw(pool)[1]
            sol, tokens = struct.unpack_from("<QQ", data, 258)
            _, low, high = lever(v, 424)
            print(f"\n{symbol} {coin}, launched on stake pool {pool}")
            print(f"  {sol / 1e9:.9f} SOL in the pool / {tokens / 1e9:.9f} {symbol} = {sol / tokens:.6f} SOL each" if tokens else "  empty pool")
            print(f"  toll on transfers {pct(now)} now" + (f", {pct(after[0])} from epoch {after[1]}" if after else "") + f"; lever {pct(low)} to {pct(high)} ({PRESETS.get(v[414])}); last price observation {observed(v, 536)}")
            print("  the way out is Sanctum's stake pool program, which is alive" + ("" if lives else "; the lever is frozen, nobody can change or collect the toll on transfers"))
        if not lives:
            continue
        for pair, v in accounts(program, "ManagedPair"):
            pool, moved, cranked_pool, flags = enc(v[1584:1616]), *struct.unpack_from("<QQ", v, 1208), struct.unpack_from("<I", v, 1436)[0]
            charges = struct.unpack_from("<H", raw(pool)[1], 45)[0] / 100
            print(f"\nOrca pool {pool} of {mint(enc(v[1456:1488]))[0]} and toroSOL")
            print(f"  charges {pct(charges)}; its lever computed {pct(struct.unpack_from('<H', v, 1072)[0])} and {'sets' if flags & 2 else 'has no key to set'} the pool's toll; 60/40 crank ran {cranked_pool} times, range moved {moved} times")
        for router, v in accounts(program, "RouterConfig"):
            print(f"\nrouter {router}: {struct.unpack_from('<Q', v, 96)[0]} swaps so far; toll {pct(lever(v, 144)[0])}, bounds {pct(lever(v, 144)[1])} to {pct(lever(v, 144)[2])}")


main()
