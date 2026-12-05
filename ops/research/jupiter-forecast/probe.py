"""Read-only Forecast feasibility probe. Never signs or submits transactions."""

import argparse
import datetime
import enum
import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

API = "https://api.jup.ag"
ISSUER = "2sVcg2dBSUzXkmdZ8M5cp1LbnzDrWJmr6hktkHwB8nY3"
CONFIG = "8LczfBkVZJhGnTYH8nQke2YC3b83GFZ8qZtfuMRe6AN6"
USDC = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"
TOKEN_2022 = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb"
# Two rounds, two outcomes each, keep a probe small and independently inspectable.
EVENTS_MAX = 2
MARKETS_MAX = 4
# Six recent issuer transactions usually cover one short round's lifecycle.
TRANSACTIONS_MAX = 6
# Account and parsed transaction responses fit comfortably below this bound.
RESPONSE_BYTES_MAX = 2 * 1024 * 1024
TIMEOUT_SECONDS = 20
# Keyless Jupiter access permits 0.5 requests per second.
REQUEST_INTERVAL_SECONDS = 2.1


class ProbeError(Exception):
    pass


class QuoteStatus(str, enum.Enum):
    AVAILABLE = "available"
    HTTP_ERROR = "http_error"
    NO_QUOTE = "no_quote"


def read_json(response):
    raw = response.read(RESPONSE_BYTES_MAX + 1)
    if len(raw) > RESPONSE_BYTES_MAX:
        raise ProbeError("response exceeds size limit")
    try:
        return json.loads(raw)
    except (ValueError, UnicodeError) as error:
        raise ProbeError("invalid JSON response") from error


def request(url, payload=None):
    data = None if payload is None else json.dumps(payload).encode()
    req = urllib.request.Request(
        url, data=data, headers={"Content-Type": "application/json"}
    )
    try:
        with urllib.request.urlopen(req, timeout=TIMEOUT_SECONDS) as response:
            return response.status, read_json(response)
    except urllib.error.HTTPError as error:
        with error:
            return error.code, read_json(error)
    except (urllib.error.URLError, TimeoutError, OSError) as error:
        # Do not expose a caller-supplied RPC URL or its credentials in errors.
        raise ProbeError("network request failed") from error


def rpc(url, method, params):
    assert method in {
        "getMultipleAccounts",
        "getSignaturesForAddress",
        "getTransaction",
        "getProgramAccounts",
    }
    status, result = request(
        url, {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    )
    if status != 200 or not isinstance(result, dict) or "result" not in result:
        raise ProbeError("RPC read failed: " + method)
    return result["result"]


def discover():
    query = urllib.parse.urlencode(
        {
            "provider": "bisonfi",
            "filter": "live",
            "includeMarkets": "true",
            "start": 0,
            "end": EVENTS_MAX,
        }
    )
    status, body = request(API + "/prediction/v1/events?" + query)
    if (
        status != 200
        or not isinstance(body, dict)
        or not isinstance(body.get("data"), list)
    ):
        raise ProbeError("Forecast discovery failed")
    markets = []
    for event in body["data"][:EVENTS_MAX]:
        for market in event.get("markets", [])[:2]:
            if market.get("provider") != "bisonfi" or not market.get("tradable"):
                continue
            required = (
                "marketId",
                "marketPda",
                "outcomeMint",
                "outcomeSide",
                "openTime",
                "closeTime",
            )
            if any(key not in market for key in required):
                raise ProbeError("Forecast market schema changed")
            markets.append({key: market[key] for key in required})
    assert len(markets) <= MARKETS_MAX
    return markets


def quote(market):
    assert market["outcomeMint"] != USDC
    query = urllib.parse.urlencode(
        {
            "inputMint": USDC,
            "outputMint": market["outcomeMint"],
            "amount": "5000000",
            "slippageBps": 100,
        }
    )
    time.sleep(REQUEST_INTERVAL_SECONDS)
    status, body = request(API + "/swap/v2/order?" + query)
    if status != 200:
        return {"status": QuoteStatus.HTTP_ERROR, "http_status": status}
    # Discovery and HTTP success alone do not prove executable liquidity.
    amount = body.get("outAmount") if isinstance(body, dict) else None
    available = (
        isinstance(amount, str)
        and amount.isascii()
        and amount.isdecimal()
        and int(amount) > 0
    )
    routes = body.get("routePlan", []) if isinstance(body, dict) else []
    return {
        "status": QuoteStatus.AVAILABLE if available else QuoteStatus.NO_QUOTE,
        "output_amount": amount,
        "route_labels": [
            route.get("swapInfo", {}).get("label") for route in routes[:8]
        ],
    }


def accounts(url, markets):
    keys = [ISSUER, CONFIG] + [market["outcomeMint"] for market in markets]
    result = rpc(url, "getMultipleAccounts", [keys, {"encoding": "jsonParsed"}])
    values = result["value"]
    if len(values) != len(keys):
        raise ProbeError("account response length mismatch")
    issuer, config = values[:2]
    valid = (
        issuer is not None
        and issuer["executable"]
        and config is not None
        and config["owner"] == ISSUER
    )
    mints = []
    for value in values[2:]:
        if value is None or value["owner"] != TOKEN_2022:
            raise ProbeError("outcome mint missing or owned by unexpected program")
        info = value["data"]["parsed"]["info"]
        mints.append(
            {
                "decimals": info["decimals"],
                "supply": info["supply"],
                "extensions": [
                    entry["extension"] for entry in info.get("extensions", [])
                ],
            }
        )
    return {
        "slot": result["context"]["slot"],
        "issuer_and_config_present": valid,
        "mints": mints,
    }


def issuer_activity(url):
    rows = rpc(url, "getSignaturesForAddress", [ISSUER, {"limit": TRANSACTIONS_MAX}])
    samples = []
    for row in rows[:TRANSACTIONS_MAX]:
        transaction = rpc(
            url,
            "getTransaction",
            [
                row["signature"],
                {"encoding": "jsonParsed", "maxSupportedTransactionVersion": 0},
            ],
        )
        if transaction is None:
            samples.append({"signature": row["signature"], "available": False})
            continue
        logs = transaction["meta"].get("logMessages") or []
        samples.append(
            {
                "signature": row["signature"],
                "available": True,
                "succeeded": transaction["meta"]["err"] is None,
                "instructions": [
                    line.removeprefix("Program log: Instruction: ")
                    for line in logs
                    if line.startswith("Program log: Instruction: ")
                ],
            }
        )
    assert len(samples) <= TRANSACTIONS_MAX
    return samples


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--local-rpc", help="Optional local Surfpool RPC for account hydration only"
    )
    args = parser.parse_args()
    if args.local_rpc:
        local = urllib.parse.urlsplit(args.local_rpc)
        if local.scheme != "http" or local.hostname not in {
            "127.0.0.1",
            "localhost",
            "::1",
        }:
            parser.error("--local-rpc must be a loopback HTTP endpoint")
    upstream = os.environ.get("FORECAST_RPC_URL", "https://api.mainnet-beta.solana.com")
    try:
        markets = discover()
        report = {
            "observed_at": datetime.datetime.now(datetime.UTC).isoformat(),
            "markets": markets,
            "benchmark_ready": False,
            "unproven": [
                "local_acquisition",
                "controlled_resolution",
                "redemption",
                "deterministic_replay",
            ],
        }
        for market in markets:
            market["quote"] = quote(market)
        report["upstream_accounts"] = accounts(upstream, markets)
        report["issuer_activity"] = issuer_activity(upstream)
        if args.local_rpc:
            report["local_accounts"] = accounts(args.local_rpc, markets)
        # Exclusive creation prevents overwriting earlier evidence.
        with args.output.open("x") as output:
            json.dump(report, output, indent=2)
            output.write("\n")
        print("Read-only evidence saved; full lifecycle remains unproven.")
    except (ProbeError, KeyError, TypeError, ValueError, OSError):
        parser.exit(
            1,
            "Probe failed; no readiness claim. Check connectivity, schema and output path.\n",
        )


if __name__ == "__main__":
    main()
