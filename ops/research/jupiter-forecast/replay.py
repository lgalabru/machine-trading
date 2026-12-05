# /// script
# requires-python = ">=3.11"
# ///
"""Build MTX's pinned Surfpool checkout and run its canonical Forecast replay."""

import argparse
import re
import shutil
import subprocess
import tomllib
from pathlib import Path

WORKSPACE = Path(__file__).resolve().parents[3]
REPLAY = Path("crates/core/src/scenarios/protocols/jupiter/forecast/tests/replay.py")
# A clean Rust build can take minutes; subprocesses must still finish or fail.
BUILD_TIMEOUT_SECONDS = 1200
REPLAY_TIMEOUT_SECONDS = 300


def pinned_revision(manifest):
    dependencies = tomllib.loads(manifest.read_text())["workspace"]["dependencies"]
    entries = [
        dependencies[name]
        for name in ["surfpool-core", "surfpool-sdk", "surfpool-types"]
    ]
    revisions = {entry.get("rev", "") for entry in entries}
    if len(revisions) != 1 or not re.fullmatch(
        r"[a-f0-9]{40}", entries[0].get("rev", "")
    ):
        raise ValueError("all Surfpool crates must pin the same full commit")
    if any(
        entry["git"] != "https://github.com/solana-foundation/surfpool"
        for entry in entries
    ):
        raise ValueError("unexpected Surfpool source")
    return entries[0]["rev"]


def verify_checkout(source, revision):
    head = subprocess.check_output(
        ["git", "-C", str(source), "rev-parse", "HEAD"], text=True, timeout=10
    ).strip()
    if head != revision:
        raise ValueError("Surfpool checkout does not match MTX's pinned revision")
    dirty = subprocess.check_output(
        ["git", "-C", str(source), "status", "--porcelain", "--untracked-files=no"],
        text=True,
        timeout=10,
    )
    if dirty:
        raise ValueError("Surfpool checkout has modified tracked files")
    if not (source / REPLAY).is_file():
        raise ValueError("pinned checkout has no canonical Forecast replay")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--surfpool-source", required=True, type=Path)
    parser.add_argument("--target-dir", type=Path, default=WORKSPACE / "target")
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    if args.output.exists():
        parser.error("output already exists")
    revision = pinned_revision(WORKSPACE / "Cargo.toml")
    source = args.surfpool_source.resolve()
    verify_checkout(source, revision)
    uv = shutil.which("uv")
    if uv is None:
        parser.error("uv is required for the pinned upstream replay dependencies")
    target = args.target_dir.resolve()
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
        timeout=BUILD_TIMEOUT_SECONDS,
    )
    subprocess.run(
        [
            uv,
            "run",
            str(source / REPLAY),
            "--surfpool",
            str(target / "debug/surfpool"),
            "--output",
            str(args.output.resolve()),
        ],
        cwd=source,
        check=True,
        timeout=REPLAY_TIMEOUT_SECONDS,
    )
    print("PASS: canonical Forecast replay at MTX pin " + revision)


if __name__ == "__main__":
    main()
