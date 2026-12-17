"""Refuse a release whose CLI, dataset, images or tool pins disagree."""
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib

# Release metadata files are small; refuse accidental build artifacts as input.
FILE_BYTES_MAX = 1024 * 1024
TASKS_MAX = 128
# One batch runs the whole lineup but the guinea pig at once; the bench
# machine's dispatcher (ops/bench/bench-dispatch) starts 16 models at most.
LINEUP_MODELS_MAX = 16


def read(root, name):
    with (root / name).open("rb") as source:
        value = source.read(FILE_BYTES_MAX + 1)
    if len(value) > FILE_BYTES_MAX:
        raise ValueError(f"{name}: metadata exceeds {FILE_BYTES_MAX} bytes")
    return value.decode()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def check(root):
    release = tomllib.loads(read(root, "bench/release.toml"))
    version = release["version"]
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version), "invalid release version")
    cli = tomllib.loads(read(root, "crates/cli/Cargo.toml"))
    require(cli["package"]["version"] == version, "mtx CLI version differs from release")
    just = read(root, "Justfile")
    for name, value in [("tag", version), ("hermes", release["hermes"])]:
        require(f'{name} := "{value}"' in just, f"Justfile {name} differs from release")
    rust = tomllib.loads(read(root, "rust-toolchain"))["toolchain"]["channel"]
    require(rust == release["rust"], "Rust toolchain differs from release pins")
    for path in ["bench/ci/Dockerfile", "bench/image/Dockerfile"]:
        require(f"rust:{rust}-bookworm" in read(root, path), f"{path}: Rust image mismatch")
    for path in [".github/workflows/ci.yml", ".github/workflows/release.yml"]:
        pins = re.findall(r"harbor==([0-9.]+)", read(root, path))
        require(pins and set(pins) == {release["harbor"]}, f"{path}: Harbor pin mismatch")
    check_tasks(root, version)
    check_lineup(root, release["models"])
    board_path = release["leaderboard_file"]
    require(re.fullmatch(r"bench/harbor/[a-z0-9.-]+\.json", board_path), "invalid leaderboard file")
    board = json.loads(read(root, board_path))
    require(board["name"] == release["leaderboard"], "leaderboard name mismatch")
    require(board["metadata_schema"]["properties"]["version"]["enum"] == [version],
            "leaderboard accepts a different release")
    return version


def check_tasks(root, version):
    dataset = tomllib.loads(read(root, "bench/tasks/dataset.toml"))
    require(dataset["dataset"]["version"] == version, "dataset version differs from CLI")
    tasks = list((root / "bench/tasks").glob("*/task.toml"))
    require(0 < len(tasks) <= TASKS_MAX, "task count outside bounds")
    names = set()
    for path in tasks:
        task = tomllib.loads(read(root, path.relative_to(root)))
        require(task["task"]["version"] == version, f"{path}: task version mismatch")
        names.add(task["task"]["name"])
        folder = path.parent.relative_to(root)
        prefix = f"ghcr.io/solana-foundation/machine-trading:{version}"
        for part in ["environment", "verifier"]:
            config = task[part] if part == "environment" else task[part]["environment"]
            image = config["docker_image"].split("@", 1)[0]
            suffix = "-verifier" if part == "verifier" else ""
            require(image == f"{prefix}-{path.parent.name}{suffix}", f"{path}: image mismatch")
        for part in ["environment", "tests"]:
            dockerfile = read(root, folder / part / "Dockerfile")
            bases = re.findall(r"^FROM (\S+)", dockerfile, re.MULTILINE)
            require(len(bases) == 1, f"{folder}/{part}: expected one base image")
            require(bases[0].split("@", 1)[0] in [prefix, prefix + "-agent", prefix + "-runtime"],
                    f"{folder}/{part}: base image version mismatch")
    require(names == {task["name"] for task in dataset["tasks"]}, "dataset task list differs")


def check_lineup(root, lineup):
    require(isinstance(lineup, list), "release models must be a list")
    require(1 <= len(lineup) <= LINEUP_MODELS_MAX, "release model count outside bounds")
    require(len(set(lineup)) == len(lineup), "release lists a model twice")
    registered = tomllib.loads(read(root, "bench/harness/models.toml"))
    for name in lineup:
        require(name in registered, f"release model {name} isn't in bench/harness/models.toml")


def published(root, version):
    dataset = tomllib.loads(read(root, "bench/tasks/dataset.toml"))
    package = dataset["dataset"]["name"]
    result = subprocess.run(
        ["harbor", "version", "show", f"{package}@{version}", "--tasks", "--json"],
        check=True, capture_output=True, text=True, timeout=60,
    )
    require(len(result.stdout) <= FILE_BYTES_MAX, "registry metadata exceeds size bound")
    remote = json.loads(result.stdout)
    require(version in remote["tags"], "registry version tag missing")
    # Harbor revisions are registry counters. The explicit tag and task hashes
    # identify our release even when its semantic version differs from that counter.
    actual = {}
    for item in remote["tasks"]:
        require(item["available"], "registry task unavailable")
        task = item["task_version"]
        name = f'{task["package"]["org"]["name"]}/{task["package"]["name"]}'
        require(name not in actual, "duplicate registry task")
        actual[name] = "sha256:" + task["content_hash"].removeprefix("sha256:")
    require(actual == {task["name"]: task["digest"] for task in dataset["tasks"]},
            "published task digests differ from the release manifest")
    return remote


if __name__ == "__main__":
    try:
        root = Path(__file__).resolve().parents[1]
        version = check(root)
        if sys.argv[1:] == ["--published"]:
            remote = published(root, version)
            print(f'Harbor revision {remote["revision"]}: {remote["content_hash"]}')
        else:
            require(not sys.argv[1:], "usage: check_release.py [--published]")
        print(f"Release {version}: CLI, tasks, images, leaderboard and tool pins agree")
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
