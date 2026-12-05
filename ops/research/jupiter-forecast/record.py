# /// script
# requires-python = ">=3.11"
# dependencies = ["solders==0.29.0"]
# ///
"""Export measured Forecast replay frames for Studio, using the pinned fixture."""

import argparse
import base64
import gzip
import importlib.util
import json
import os
import struct
import sys
import tempfile
from pathlib import Path

DIRECTORY = Path(__file__).resolve().parent
# Two upstream fixture snapshots are individually bounded to 8 MiB.
SNAPSHOT_BYTES_MAX = 8 * 1024 * 1024
SOURCE_ENV = "MTX_FORECAST_FIXTURE_SOURCE"


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


def record(url):
    import venue
    from harness import CLOCK, Harness
    from lifecycle import associated, derive_accounts
    from solders.pubkey import Pubkey

    _, accounts = derive_accounts()
    pool = str(
        Pubkey.find_program_address(
            [
                b"pred_market",
                bytes(Pubkey.from_string(accounts["yes_mint"])),
                bytes(Pubkey.from_string(accounts["no_mint"])),
            ],
            Pubkey.from_string(venue.PROGRAM),
        )[0]
    )
    actions = {
        "buy_yes": "buy_yes",
        "sell_yes_half": "sell_yes",
        "buy_no": "buy_no",
        "resolve": "resolve",
        "redeem_no": "redeem",
        "settle_venue": "settle",
    }

    class RecordingHarness(Harness):
        def __init__(self):
            super().__init__(url)
            self.frames = []
            self.resolved = False

        def capture(self, action):
            assert len(self.frames) < 8
            clock = base64.b64decode(self.account(CLOCK)["data"][0])
            data = base64.b64decode(self.account(pool)["data"][0])
            assert len(data) == venue.POOL_BYTES and data[:8] == b"PREDMKT\0"
            balances = venue.balances(self, accounts)
            price = int.from_bytes(data[272:288], "little") * 1_000_000 // 2**88
            self.frames.append(
                {
                    "slot": struct.unpack_from("<Q", clock)[0],
                    "action": action,
                    "phase": {"state": "resolved", "winner": "no"}
                    if self.resolved
                    else {"state": "open"},
                    "yes_price_ppm": None if self.resolved else price,
                    "quote_slot": None
                    if self.resolved
                    else struct.unpack_from("<Q", data, 264)[0],
                    "cash_atoms": balances["caller_settlement_account"],
                    "yes_atoms": balances["caller_yes_account"],
                    "no_atoms": balances["caller_no_account"],
                    "collateral_atoms": balances["collateral_vault"],
                    "treasury_atoms": venue.token_amount(
                        self, associated(accounts, venue.TREASURY, "settlement")
                    ),
                    "venue_cash_atoms": venue.token_amount(
                        self, associated(accounts, pool, "settlement")
                    ),
                }
            )

        def transact(self, label, instruction, expected_error=None):
            if label == "buy_yes":
                self.capture("observe")
            super().transact(label, instruction, expected_error)
            if label in actions:
                self.resolved = self.resolved or label == "resolve"
                self.capture(actions[label])

    harness = RecordingHarness()
    venue.run(
        harness
    )  # Canonical assertions include authentic oracle resolution to NO.
    assert len(harness.frames) == 7
    fixture = json.loads(venue.FIXTURE_PATH.read_text())
    return document(accounts, pool, fixture, harness.frames)


def document(accounts, pool, fixture, frames):
    references = {
        side: f"forecast-pmm:spot:{accounts[side + '_mint']}" for side in ["yes", "no"]
    }
    return {
        "schema": "mtx-prediction-replay-1",
        "synthetic_quotes": True,
        "contract": {
            "id": accounts["market"],
            "question": "Will the closing observation exceed the opening observation?",
            "issuer": accounts["program"],
            "collateral_mint": accounts["settlement_mint"],
            "yes_mint": accounts["yes_mint"],
            "no_mint": accounts["no_mint"],
            "decimals": 6,
            "opens_at": fixture["update"]["timestamp"],
            "closes_at": fixture["resolve"]["timestamp"],
        },
        "listing": {"venue": "forecast-pmm", "market": pool, **references},
        "mandate": {
            "version": "v0.1.0",
            "universe": [
                {
                    "instrument": references[side],
                    "max_position": 10,
                    "sides": ["buy", "sell"],
                }
                for side in ["yes", "no"]
            ],
            "limits": {},
        },
        "frames": frames,
    }


def run_replay(source, binary, lifecycle=None):
    upstream = module("forecast_upstream_replay", source / "replay.py")
    snapshot = {}
    for name in ["fixture.snapshot.json.gz", "venue.snapshot.json.gz"]:
        with gzip.open(source / name, "rb") as compressed:
            data = compressed.read(SNAPSHOT_BYTES_MAX + 1)
        if len(data) > SNAPSHOT_BYTES_MAX:
            raise ValueError("oversized snapshot")
        extra = json.loads(data)
        assert snapshot.keys().isdisjoint(extra)
        snapshot.update(extra)
    with tempfile.TemporaryDirectory(prefix="mtx-prediction-") as temporary:
        root = Path(temporary)
        path = root / "snapshot.json"
        path.write_text(json.dumps(snapshot))
        results = []
        for index in range(2):
            run = root / str(index)
            run.mkdir()
            results.append(
                upstream.replay(
                    str(binary),
                    run,
                    path,
                    False,
                    str(lifecycle or Path(__file__).resolve()),
                )
            )
        assert results[0] == results[1], "recorded traces differ across fresh runs"
        return results[0]


def main():
    if not __debug__:
        raise RuntimeError("verification requires Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--surfpool-source", type=Path)
    parser.add_argument("--surfpool", type=Path)
    parser.add_argument("--rpc", help=argparse.SUPPRESS)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    if args.output.exists():
        parser.error("output already exists")
    if args.rpc:
        source = Path(os.environ[SOURCE_ENV])
    else:
        if args.surfpool_source is None or args.surfpool is None:
            parser.error("--surfpool-source and --surfpool are required")
        verifier = module("mtx_forecast_pin", DIRECTORY / "replay.py")
        verifier.verify_checkout(
            args.surfpool_source,
            verifier.pinned_revision(verifier.WORKSPACE / "Cargo.toml"),
        )
        source = (args.surfpool_source / verifier.REPLAY).resolve().parent
        os.environ[SOURCE_ENV] = str(source)
    sys.path.insert(0, str(source))
    result = (
        record(args.rpc) if args.rpc else run_replay(source, args.surfpool.resolve())
    )
    with args.output.open("x") as output:
        json.dump(result, output, indent=2)
        output.write("\n")


if __name__ == "__main__":
    main()
