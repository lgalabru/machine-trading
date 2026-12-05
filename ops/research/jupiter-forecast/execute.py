# /// script
# requires-python = ">=3.11"
# dependencies = ["solders==0.29.0"]
# ///
"""Execute an authored prediction scenario on the pinned, offline Forecast fixture."""

import argparse
import base64
import errno
import json
import os
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

import record
import replay as pin

# The child is bounded by the canonical upstream lifecycle timeout too.
CHECK_TIMEOUT_SECONDS = 30
PLAN_ENV = "MTX_FORECAST_SCENARIO"
MTX_ENV = "MTX_FORECAST_MTX"


def check(mtx, command, path):
    result = subprocess.run(
        [str(mtx), "prediction", command, str(path)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=CHECK_TIMEOUT_SECONDS,
        check=False,
    )
    if result.returncode != 0:
        raise ValueError(f"MTX {command} rejected the scenario or simulated action")


def setup():
    revision = pin.pinned_revision(pin.WORKSPACE / "Cargo.toml")
    source = Path(
        os.environ.get(
            "MTX_FORECAST_SOURCE", pin.WORKSPACE / "target" / f"forecast-{revision}"
        )
    )
    if not source.exists():
        fetch_source(source, revision)
    pin.verify_checkout(source, revision)
    binary = os.environ.get("MTX_FORECAST_BINARY")
    if binary is None:
        target = pin.WORKSPACE / "target" / "forecast"
        subprocess.run(
            [
                "cargo",
                "build",
                "--locked",
                "--manifest-path",
                str(source / "Cargo.toml"),
                "--target-dir",
                str(target),
                "-p",
                "surfpool-cli",
                "--bin",
                "surfpool",
            ],
            cwd=source,
            check=True,
            timeout=pin.BUILD_TIMEOUT_SECONDS,
            stdout=subprocess.DEVNULL,
        )
        binary = str(target / "debug" / "surfpool")
    return (source / pin.REPLAY).resolve().parent, Path(binary).resolve()


def fetch_source(source, revision):
    source.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(
        prefix="forecast-fetch-", dir=source.parent
    ) as temporary:
        checkout = Path(temporary) / "source"
        commands = [
            [
                "git",
                "clone",
                "--depth",
                "1",
                "--no-checkout",
                "--filter=blob:none",
                "https://github.com/solana-foundation/surfpool",
                str(checkout),
            ],
            ["git", "-C", str(checkout), "fetch", "--depth", "1", "origin", revision],
            ["git", "-C", str(checkout), "checkout", "--detach", revision],
        ]
        for command in commands:
            subprocess.run(
                command,
                check=True,
                timeout=120,
                stdout=subprocess.DEVNULL,
            )
        pin.verify_checkout(checkout, revision)
        try:
            checkout.rename(source)
        except OSError as error:
            if error.errno not in {errno.EEXIST, errno.ENOTEMPTY}:
                raise
            # Another process completed the same immutable source cache first.
            pin.verify_checkout(source, revision)


class Admission:
    def __init__(self, url, scenario, mtx, accounts, pool, fixture, addresses, names):
        super().__init__(url)
        self.scenario = scenario
        self.mtx = mtx
        self.accounts = accounts
        self.pool = pool
        self.fixture = fixture
        self.addresses = addresses
        self.names = names
        self.frames = []
        self.action = None
        self.resolved = False
        self.proposed = None
        self.admitted = None

    def frame(self, action, observed=None):
        values = (
            observed
            if observed is not None
            else [self.account(a) for a in self.addresses]
        )
        if len(values) != len(self.addresses) or any(value is None for value in values):
            raise ValueError(
                f"simulation omitted required account evidence: {[self.names[i] for i, value in enumerate(values) if value is None]}"
            )
        amounts = {}
        for name, value in zip(self.names, values, strict=True):
            data = base64.b64decode(value["data"][0], validate=True)
            if len(data) < 165:
                raise ValueError("simulation returned a malformed token account")
            amounts[name] = struct.unpack_from("<Q", data, 64)[0]
        clock = base64.b64decode(
            self.account("SysvarC1ock11111111111111111111111111111111")["data"][0]
        )
        quote = base64.b64decode(self.account(self.pool)["data"][0])
        return {
            "slot": struct.unpack_from("<Q", clock)[0],
            "action": action,
            "phase": {"state": "resolved", "winner": self.scenario["resolution"]}
            if self.resolved
            else {"state": "open"},
            "yes_price_ppm": None
            if self.resolved
            else int.from_bytes(quote[272:288], "little") * 1_000_000 // 2**88,
            "quote_slot": None
            if self.resolved
            else struct.unpack_from("<Q", quote, 264)[0],
            **amounts,
        }

    def document(self, frames):
        result = record.document(self.accounts, self.pool, self.fixture, frames)
        result["mandate"] = self.scenario["mandate"]
        return result

    def audit(self, frames):
        with tempfile.TemporaryDirectory(prefix="mtx-admission-") as temporary:
            candidate = Path(temporary) / "candidate.json"
            candidate.write_text(json.dumps(self.document(frames)))
            check(self.mtx, "audit", candidate)

    def rpc(self, method, params):
        if method == "sendTransaction" and self.action is not None:
            if self.admitted is None or params[0] != self.admitted:
                raise ValueError(
                    "trade submission does not match its mandate admission"
                )
            self.admitted = None
        if method == "simulateTransaction" and self.action is not None:
            self.admitted = None
            # A legacy fixture transaction is under 2 KiB; reject unexpected growth.
            if not isinstance(params[0], str) or len(params[0]) > 16 * 1024:
                raise ValueError("oversized encoded fixture transaction")
            params[1]["accounts"] = {"encoding": "base64", "addresses": self.addresses}
            result = super().rpc(method, params)
            if result["value"]["err"] is None:
                from solders.transaction import Transaction

                transaction = Transaction.from_bytes(
                    base64.b64decode(params[0], validate=True)
                )
                keys = {str(key) for key in transaction.message.account_keys}
                observed = result["value"].get("accounts")
                if observed is None or len(observed) != len(self.addresses):
                    raise ValueError("simulation omitted account observations")
                # Surfpool omits accounts not loaded by this transaction. Only
                # such unreachable accounts may use their pre-transaction state.
                for index, address in enumerate(self.addresses):
                    if observed[index] is None and address not in keys:
                        observed[index] = self.account(address)
                self.proposed = self.frame(self.action, observed)
                self.audit([*self.frames, self.proposed])
                self.admitted = params[0]
            return result
        return super().rpc(method, params)

    def trade(self, label, instruction, action):
        self.action = action
        self.proposed = None
        self.transact(label, instruction)
        actual = self.frame(action)
        if actual != self.proposed:
            raise ValueError("confirmed balances differ from the admitted simulation")
        self.frames.append(actual)
        self.audit(self.frames)
        self.action = None


def execute(url, scenario, mtx):
    import venue
    from harness import Harness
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
    addresses = [
        accounts["caller_settlement_account"],
        accounts["caller_yes_account"],
        accounts["caller_no_account"],
        accounts["collateral_vault"],
        associated(accounts, pool, "settlement"),
        associated(accounts, venue.TREASURY, "settlement"),
    ]
    names = [
        "cash_atoms",
        "yes_atoms",
        "no_atoms",
        "collateral_atoms",
        "venue_cash_atoms",
        "treasury_atoms",
    ]
    fixture = json.loads(venue.FIXTURE_PATH.read_text())

    class AdmittedHarness(Admission, Harness):
        """Compose mandate admission with the pinned protocol transport."""

    harness = AdmittedHarness(
        url, scenario, mtx, accounts, pool, fixture, addresses, names
    )
    run_steps(harness, scenario, accounts, fixture)
    harness.audit(harness.frames)
    return harness.document(harness.frames)


def run_steps(harness, scenario, accounts, fixture):
    import venue
    from lifecycle import (
        Outcome,
        apply_override,
        derive_accounts,
        fixture_instruction,
        prepare,
    )

    market_id, _ = derive_accounts()
    harness.verify_fixture(fixture)
    harness.verify_fixture(
        json.loads(venue.FIXTURE_PATH.with_name("venue.fixture.json").read_text())
    )
    prepare(harness, accounts, fixture, market_id)
    listing = venue.create_venue(harness, accounts)
    venue.create_trader_accounts(harness, accounts)
    harness.rpc(
        "surfnet_setTokenAccount",
        [
            venue.TREASURY,
            accounts["settlement_mint"],
            {"amount": venue.TREASURY_AMOUNT},
            accounts["settlement_token_program"],
        ],
    )
    harness.set_clock(fixture["update"]["timestamp"], fixture["update"]["slot"])
    harness.transact(
        "opening", fixture_instruction(fixture, accounts, market_id, "update")
    )
    for index, step in enumerate(scenario["steps"]):
        slot = fixture["update"]["slot"] + index + 1
        harness.set_clock(fixture["update"]["timestamp"], slot)
        quote = venue.synthetic_quote(harness, listing["pool"], slot)
        quote[272:288] = (step["yes_price_ppm"] * 2**88 // 1_000_000).to_bytes(
            16, "little"
        )
        venue.write_quote(harness, listing["pool"], quote)
        if index == 0:
            harness.frames.append(harness.frame("observe"))
        action = step["action"]
        if action == "observe":
            if index > 0:
                harness.frames.append(harness.frame("observe"))
            harness.audit(harness.frames)
            continue
        side = Outcome.YES if action.endswith("yes") else Outcome.NO
        trade = venue.swap(
            accounts,
            listing,
            side,
            action.startswith("buy"),
            step["amount_atoms"],
            step["minimum_output_atoms"],
        )
        harness.trade(f"step_{index}", trade, action)
        venue.assert_collateral(harness, accounts, listing)
    if scenario["resolution"] == "yes":
        apply_override(
            harness,
            accounts,
            "jupiter-forecast-opening-price",
            {"opening_price": "1000000000000000000"},
            [(70, 16, 10**18)],
        )
    finish(harness, scenario, accounts, listing, fixture, market_id)


def finish(harness, scenario, accounts, listing, fixture, market_id):
    import venue
    from lifecycle import Outcome, fixture_instruction, redeem
    from solders.instruction import Instruction

    harness.set_clock(fixture["resolve"]["timestamp"], fixture["resolve"]["slot"])
    harness.transact(
        "resolve", fixture_instruction(fixture, accounts, market_id, "resolve")
    )
    harness.resolved = True
    harness.frames.append(harness.frame("resolve"))
    winner = scenario["resolution"]
    amount = harness.frames[-1][winner + "_atoms"]
    if amount > 0:
        instruction = redeem(accounts, Outcome.YES if winner == "yes" else Outcome.NO)
        instruction = Instruction(
            instruction.program_id,
            instruction.data[:-8] + struct.pack("<Q", amount),
            instruction.accounts,
        )
        harness.transact("redeem", instruction)
        harness.frames.append(harness.frame("redeem"))
    settlement = venue.settlement(accounts, listing)
    # The venue verifies a u16 YES payout in basis points against the issuer.
    # A winner flag is not this ABI: YES is 10,000 bps, NO is zero.
    payout_bps = 10_000 if winner == "yes" else 0
    issuer = base64.b64decode(harness.account(accounts["market"])["data"][0])
    assert struct.unpack_from("<H", issuer, 592)[0] == payout_bps
    settlement = Instruction(
        settlement.program_id,
        bytes([6]) + struct.pack("<H", payout_bps),
        settlement.accounts,
    )
    harness.transact("settle", settlement)
    harness.frames.append(harness.frame("settle"))
    venue.assert_collateral(harness, accounts, listing)
    assert (
        harness.frames[-1]["collateral_atoms"]
        == harness.frames[-1]["venue_cash_atoms"]
        == 0
    )


def read_plan(path):
    # Shared with the native prediction reader; no arbitrary-sized agent output.
    with path.open("rb") as file:
        data = file.read(4 * 1024 * 1024 + 1)
    if len(data) > 4 * 1024 * 1024:
        raise ValueError("prediction scenario exceeds 4 MiB")
    return json.loads(data)


def validated_plan(path, mtx):
    scenario = read_plan(path)
    # Validate the exact in-memory document, not a path an editor can replace
    # between validation and execution.
    with tempfile.TemporaryDirectory(prefix="forecast-plan-") as temporary:
        frozen = Path(temporary) / "scenario.json"
        frozen.write_text(json.dumps(scenario))
        check(mtx, "check", frozen)
    return scenario


def write_result(output, result):
    data = (json.dumps(result, indent=2) + "\n").encode()
    if len(data) > 4 * 1024 * 1024:
        raise ValueError("prediction result exceeds 4 MiB")
    # Publish complete evidence atomically without replacing a concurrent result.
    with tempfile.TemporaryDirectory(
        prefix=".forecast-result-", dir=output.parent
    ) as temporary:
        staged = Path(temporary) / "result.json"
        with staged.open("xb") as file:
            file.write(data)
            file.flush()
            os.fsync(file.fileno())
        os.link(staged, output)


def main():
    if not __debug__:
        raise RuntimeError("verification requires assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scenario", type=Path)
    parser.add_argument("--mtx", type=Path)
    parser.add_argument("--rpc", help=argparse.SUPPRESS)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.output.exists():
        parser.error("output already exists")
    if args.rpc:
        sys.path.insert(0, os.environ[record.SOURCE_ENV])
        mtx = Path(os.environ[MTX_ENV])
        scenario = validated_plan(Path(os.environ[PLAN_ENV]), mtx)
        result = execute(args.rpc, scenario, mtx)
    else:
        if args.scenario is None or args.mtx is None:
            parser.error("--scenario and --mtx are required")
        check(args.mtx, "check", args.scenario)
        source, binary = setup()
        os.environ[record.SOURCE_ENV] = str(source)
        os.environ[PLAN_ENV] = str(args.scenario.resolve())
        os.environ[MTX_ENV] = str(args.mtx.resolve())
        sys.path.insert(0, str(source))
        # Reuse canonical startup, fixture bounds, cleanup and repeated-run equality.
        result = record.run_replay(source, binary, Path(__file__).resolve())
    write_result(args.output, result)


if __name__ == "__main__":
    main()
