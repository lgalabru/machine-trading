"""Exercise authored Forecast scenarios and verify expected admission failures."""

import argparse
import copy
import json
import os
import subprocess
import tempfile
from pathlib import Path

# Binaries are built by the caller; each repeated offline execution is under a minute.
TIMEOUT_SECONDS = 180


def run(mtx, root, name, scenario, failure=None):
    source, output = root / f"{name}.input.json", root / f"{name}.json"
    source.write_text(json.dumps(scenario))
    result = subprocess.run(
        [str(mtx), "prediction", "run", str(source), "--out", str(output)],
        check=False,
        timeout=TIMEOUT_SECONDS,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    if failure:
        assert result.returncode != 0 and not output.exists(), name
        with output.with_suffix(".error.log").open() as file:
            diagnostic = file.read(64 * 1024 + 1)
        assert len(diagnostic) <= 64 * 1024 and failure in diagnostic, diagnostic
        return
    assert result.returncode == 0, name
    with output.open("rb") as file:
        data = file.read(4 * 1024 * 1024 + 1)
    assert len(data) <= 4 * 1024 * 1024
    replay = json.loads(data)
    assert replay["mandate"] == scenario["mandate"]
    assert replay["frames"][-1]["phase"] == {
        "state": "resolved",
        "winner": scenario["resolution"],
    }
    assert (
        replay["frames"][-1]["collateral_atoms"]
        == replay["frames"][-1]["venue_cash_atoms"]
        == 0
    )
    print("PASS:", name)


def main():
    if not __debug__:
        raise RuntimeError("verification requires assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mtx", required=True, type=Path)
    parser.add_argument("--surfpool-source", required=True, type=Path)
    parser.add_argument("--surfpool", required=True, type=Path)
    args = parser.parse_args()
    os.environ["MTX_FORECAST_SOURCE"] = str(args.surfpool_source.resolve())
    os.environ["MTX_FORECAST_BINARY"] = str(args.surfpool.resolve())
    workspace = Path(__file__).resolve().parents[3]
    scenario = json.loads(
        (workspace / "crates/core/src/prediction/fixtures/scenario.json").read_text()
    )
    with tempfile.TemporaryDirectory(prefix="forecast-authored-tests-") as directory:
        root = Path(directory)
        run(args.mtx, root, "no_resolution", scenario)
        observed = copy.deepcopy(scenario)
        observed["steps"] = [
            {
                "action": "observe",
                "yes_price_ppm": price,
                "amount_atoms": 0,
                "minimum_output_atoms": 0,
            }
            for price in [800000, 200000, 500000]
        ]
        run(args.mtx, root, "quotes_without_trades", observed)
        yes = copy.deepcopy(scenario)
        yes["resolution"] = "yes"
        yes["steps"] = [
            {
                "action": "buy_yes",
                "yes_price_ppm": 300000,
                "amount_atoms": 2000000,
                "minimum_output_atoms": 1,
            },
            {
                "action": "sell_yes",
                "yes_price_ppm": 800000,
                "amount_atoms": 1000000,
                "minimum_output_atoms": 1,
            },
        ]
        run(args.mtx, root, "yes_resolution_and_sale", yes)
        no_sale = copy.deepcopy(yes)
        no_sale["resolution"] = "no"
        for step in no_sale["steps"]:
            step["action"] = step["action"].replace("yes", "no")
        run(args.mtx, root, "no_sale", no_sale)
        rejected = copy.deepcopy(scenario)
        rejected["mandate"]["universe"][0]["max_position"] = 1
        run(args.mtx, root, "position_rejected", rejected, "MTX audit rejected")
        rejected = copy.deepcopy(scenario)
        rejected["mandate"]["universe"][0]["sides"] = ["sell"]
        run(args.mtx, root, "side_rejected", rejected, "MTX audit rejected")
        rejected = copy.deepcopy(scenario)
        rejected["steps"][0]["minimum_output_atoms"] = 100000000
        run(args.mtx, root, "slippage_rejected", rejected, "custom program error: 0xb")
        print("PASS: both resolutions, all four trade actions and three refusal paths")


if __name__ == "__main__":
    main()
