"""Bounded, read-only evidence for Forecast quotes and matching BisonFi pools."""

import argparse
import base64
import datetime
import json
import os
from pathlib import Path

from probe import ProbeError, accounts, discover, quote, rpc

BISONFI = "BiSoNHVpsVZW2F7rx2eQ59yQwKxzU5NvBcmKshCSUypi"
PREDICTION_VENUE = "2DNbzPochEcyCcWMbL4d9S3u9QqQEj5bbe6cSZFvKsbh"
# The dedicated prediction venue has about 2,000 markets, including other issuers.
PREDICTION_ACCOUNTS_MAX = 4096
# Current inventory is below 100 accounts; stop rather than silently truncate growth.
POOL_ACCOUNTS_MAX = 2048
ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"


def public_key_bytes(value):
    if not isinstance(value, str) or not 32 <= len(value) <= 44:
        raise ProbeError("invalid public key length")
    number = 0
    for character in value:
        if character not in ALPHABET:
            raise ProbeError("invalid public key encoding")
        number = number * 58 + ALPHABET.index(character)
    raw = number.to_bytes((number.bit_length() + 7) // 8, "big")
    raw = b"\0" * (len(value) - len(value.lstrip("1"))) + raw
    if len(raw) != 32:
        raise ProbeError("public key must decode to 32 bytes")
    return raw


def matching_pools(upstream, markets):
    selected = {public_key_bytes(market["outcomeMint"]) for market in markets}
    rows = rpc(
        upstream,
        "getProgramAccounts",
        [
            BISONFI,
            {
                "encoding": "base64",
                "withContext": True,
                "dataSlice": {"offset": 0, "length": 248},
            },
        ],
    )
    entries = rows["value"]
    if not isinstance(entries, list) or len(entries) > POOL_ACCOUNTS_MAX:
        raise ProbeError("pool inventory exceeds limit or has invalid schema")
    recognized = 0
    matches = []
    for entry in entries:
        account = entry["account"]
        if account["owner"] != BISONFI:
            raise ProbeError("pool response contains an unexpected owner")
        data = base64.b64decode(account["data"][0], validate=True)
        if len(data) < 248 or data[:8] != b"POOLSTAT":
            continue
        if int.from_bytes(data[8:16], "little") != 3:
            continue
        recognized += 1
        if data[184:216] in selected or data[216:248] in selected:
            matches.append(entry["pubkey"])
    return {
        "program": BISONFI,
        "slot": rows["context"]["slot"],
        "scanned_accounts": len(entries),
        "recognized_v3_pools": recognized,
        "matching_pools": matches,
    }


def matching_prediction_pools(upstream, markets):
    selected = {public_key_bytes(market["marketPda"]) for market in markets}
    rows = rpc(
        upstream,
        "getProgramAccounts",
        [
            PREDICTION_VENUE,
            {
                "encoding": "base64",
                "withContext": True,
                "dataSlice": {"offset": 0, "length": 80},
            },
        ],
    )
    entries = rows["value"]
    if not isinstance(entries, list) or len(entries) > PREDICTION_ACCOUNTS_MAX:
        raise ProbeError("prediction inventory exceeds limit or has invalid schema")
    recognized = 0
    matches = []
    for entry in entries:
        account = entry["account"]
        if account["owner"] != PREDICTION_VENUE:
            raise ProbeError("unexpected prediction account owner")
        data = base64.b64decode(account["data"][0], validate=True)
        if len(data) != 80 or data[:8] != b"PREDMKT\0" or account.get("space") != 2048:
            continue
        recognized += 1
        if data[48:80] in selected:
            matches.append(entry["pubkey"])
    return {
        "program": PREDICTION_VENUE,
        "slot": rows["context"]["slot"],
        "scanned_accounts": len(entries),
        "recognized_prediction_pools": recognized,
        "matching_pools": matches,
    }


def collect(upstream):
    markets = discover()
    state = accounts(upstream, markets)
    for market, mint in zip(markets, state["mints"], strict=True):
        market["supply"] = mint["supply"]
        market["quote"] = quote(market)
    pools = matching_pools(upstream, markets)
    return {
        "observed_at": datetime.datetime.now(datetime.UTC).isoformat(),
        "markets": markets,
        "accounts_slot": state["slot"],
        "pool_inventory": pools,
        "prediction_pool_inventory": matching_prediction_pools(upstream, markets),
        "benchmark_ready": False,
        "scope": "read_only_quotes_and_pool_inventory_not_execution",
        "limitation": "No match excludes only the sampled outcomes and issuer markets in the two scanned programs, not other venues or rounds.",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    upstream = os.environ.get("FORECAST_RPC_URL", "https://api.mainnet-beta.solana.com")
    try:
        report = collect(upstream)
        with args.output.open("x") as output:
            json.dump(report, output, indent=2)
            output.write("\n")
    except (ProbeError, KeyError, TypeError, ValueError, OSError):
        parser.exit(
            1, "Venue probe failed; check connectivity, schema and output path.\n"
        )
    print("Saved read-only quote and pool evidence; this probe does not execute trades.")


if __name__ == "__main__":
    main()
