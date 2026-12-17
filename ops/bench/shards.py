"""Split a release's lineup across bench machines, and gather it back.

A release bench runs one model first, the guinea pig, on the first
machine. Once its owner has read the result, the rest of the lineup runs
split across every machine, each share graded on the guinea pig's hidden
set (its seed). The shares are then gathered into one batch on the first
machine and published once. The dispatcher (ops/bench/bench-dispatch)
calls this script for the parts it can test:

    shards.py split <machines> <guinea-pig>          the shares, one a line
    shards.py receive <dir> <seed-sha256>  < tar     a peer's share, checked
    shards.py merge <batch> <part>...                one plan for the batch

Standard library only: it runs with the machine's Python 3, `-I`.
"""
import hashlib
import json
from pathlib import Path
import re
import shutil
import sys
import tarfile
import tomllib

# A release names at most 16 models (bench/check_release.py) and runs on a
# handful of machines; 8 leaves room for more without a code change.
MACHINES_MAX = 8
LINEUP_MODELS_MAX = 16
# What a share's archive may hold: GitHub's runner pipes it from one
# machine to the other, never storing it. A 0.17.0 share was ~2 GiB; the
# limits refuse a runaway export, not a large release.
ARCHIVE_BYTES_MAX = 256 * 1024**3
ARCHIVE_MEMBERS_MAX = 2_000_000
# A share's own files beside its jobs. Its seed never leaves its machine;
# its SHA-256 says which hidden set it was graded on.
PART_FILES = ("batch.json", "preflight.json", "usage.jsonl", "seed.sha256")
JOB_RE = re.compile(r"model-[a-z0-9][a-z0-9.-]{0,95}")
# The plan fields every share of one release must agree on: the same
# commit, dataset, attempts, time and harnesses grade on one scale.
SHARED_FIELDS = ("commit", "version", "attempts", "timeout_multiplier", "effort", "web",
                 "metric", "graceful", "anchor_cache")
# What may differ between parts: how each machine scheduled its share.
PART_FIELDS = ("models", "concurrent", "agent_concurrent", "grading_slots", "worker_profile")


def main(argv):
    if len(argv) >= 3 and argv[0] == "split":
        lineup = read_lineup(Path(__file__).resolve().parents[2])
        for share in split(lineup, argv[2], int(argv[1])):
            print(" ".join(share))
    elif len(argv) == 3 and argv[0] == "receive":
        receive(sys.stdin.buffer, Path(argv[1]), argv[2])
    elif len(argv) >= 3 and argv[0] == "merge":
        merge(Path(argv[1]), [Path(part) for part in argv[2:]])
    else:
        raise ValueError(__doc__)


def split(lineup, guinea_pig, machines):
    """The lineup but the guinea pig, in consecutive runs, one a machine.

    The first machine ran the guinea pig, so the remainder goes to the
    last ones: fourteen models on three machines are 4, 5 and 5. The end
    of the lineup lands together on the last machine, so models that may
    not run yet (a provider's access pending) go last: if that machine
    refuses, the others still run.
    """
    if not 1 <= machines <= MACHINES_MAX:
        raise ValueError(f"machines: 1 to {MACHINES_MAX}")
    if guinea_pig not in lineup:
        raise ValueError(f"{guinea_pig} isn't in the release's lineup")
    rest = [model for model in lineup if model != guinea_pig]
    if len(rest) < machines:
        raise ValueError("fewer models than machines: run on fewer machines")
    base, extra = divmod(len(rest), machines)
    shares = []
    start = 0
    for machine in range(machines):
        size = base + (1 if machine >= machines - extra else 0)
        shares.append(rest[start:start + size])
        start += size
    assert sum(shares, []) == rest
    assert all(shares)
    return shares


def read_lineup(root):
    lineup = tomllib.loads((root / "bench/release.toml").read_text())["models"]
    if not 1 <= len(lineup) <= LINEUP_MODELS_MAX or len(set(lineup)) != len(lineup):
        raise ValueError("bench/release.toml: models must be unique, 1 to 16")
    return lineup


def job_name(model):
    """The job a model's trials are in, as `just bench` names it."""
    name = "model-" + re.sub(r"[:/]", "-", model)
    if not JOB_RE.fullmatch(name):
        raise ValueError(f"no job name for model {model!r}")
    return name


def receive(stream, destination, seed_sha256):
    """Unpack a peer's share into `destination`, refusing anything else.

    Only the share's jobs and files are let through, as regular files and
    folders below `destination`; then its seed must be the batch's.
    """
    if not re.fullmatch(r"[0-9a-f]{64}", seed_sha256):
        raise ValueError("seed-sha256: 64 hex digits")
    destination.mkdir(parents=True, exist_ok=False)
    total_bytes = 0
    count = 0
    with tarfile.open(fileobj=stream, mode="r|gz") as archive:
        for member in archive:
            count += 1
            total_bytes += member.size
            if count > ARCHIVE_MEMBERS_MAX or total_bytes > ARCHIVE_BYTES_MAX:
                raise ValueError("the share's archive exceeds its bounds")
            check_member(member)
            archive.extract(member, destination, filter="data")
    seed_file = destination / "seed.sha256"
    if not seed_file.is_file() or seed_file.read_text().strip() != seed_sha256:
        raise ValueError("the share wasn't graded on this batch's hidden set")
    if not (destination / "batch.json").is_file():
        raise ValueError("the share has no batch.json")


def check_member(member):
    # GNU tar writes `./`-prefixed names when archiving `.`; the root itself
    # is the share's folder, already made.
    path = Path(member.name)
    if path.is_absolute() or ".." in path.parts:
        raise ValueError(f"refused path in the share: {member.name!r}")
    if not path.parts:
        if not member.isdir():
            raise ValueError(f"refused member in the share: {member.name!r}")
        return
    if not (member.isfile() or member.isdir()):
        raise ValueError(f"refused member in the share, not a file: {member.name!r}")
    top = path.parts[0]
    if len(path.parts) == 1 and member.isfile():
        if top not in PART_FILES:
            raise ValueError(f"refused file in the share: {member.name!r}")
    elif not JOB_RE.fullmatch(top):
        raise ValueError(f"refused folder in the share: {member.name!r}")


def merge(batch, parts):
    """Gather the parts' jobs into `batch` and write its one plan.

    Each part is a share's folder: its jobs (`model-*`) and its own
    batch.json. The jobs move into `batch`; each part's files stay in
    `batch/parts/<n>/`; `batch/batch.json` lists every model, in the order
    the parts ran them, once all agree on what they shared.
    """
    if not 2 <= len(parts) <= MACHINES_MAX + 1:
        raise ValueError(f"parts: 2 to {MACHINES_MAX + 1}")
    seed = hashlib.sha256((batch / ".seed").read_bytes()).hexdigest()
    plans = [json.loads((part / "batch.json").read_text()) for part in parts]
    plan = merged_plan(plans)
    for part in parts:
        if (part / "seed.sha256").read_text().strip() != seed:
            raise ValueError(f"{part} wasn't graded on {batch.name}'s hidden set")
    jobs = {job_name(model) for model in plan["models"]}
    for index, part in enumerate(parts):
        kept = batch / "parts" / str(index)
        kept.mkdir(parents=True)
        for name in PART_FILES:
            if (part / name).is_file():
                shutil.copyfile(part / name, kept / name)
        for job in sorted(part.iterdir()):
            if not job.is_dir():
                continue
            if job.name not in jobs or (batch / job.name).exists():
                raise ValueError(f"{part}: job {job.name} isn't in the plan, or is twice")
            job.rename(batch / job.name)
    found = {job.name for job in batch.iterdir() if job.is_dir() and JOB_RE.fullmatch(job.name)}
    if found != jobs:
        raise ValueError(f"jobs missing from the gathered batch: {sorted(jobs - found)}")
    (batch / "batch.json").write_text(json.dumps(plan, indent=2))
    assert json.loads((batch / "batch.json").read_text())["models"] == plan["models"]


def merged_plan(plans):
    first = plans[0]
    for plan in plans[1:]:
        for field in SHARED_FIELDS:
            if plan.get(field) != first.get(field):
                raise ValueError(f"the parts disagree on {field}: "
                                 f"{first.get(field)!r} and {plan.get(field)!r}")
    models = [model for plan in plans for model in plan["models"]]
    if len(set(models)) != len(models):
        raise ValueError("a model ran in two parts")
    harness = {}
    for plan in plans:
        harness.update(plan.get("harness", {}))
    # The top-level scheduling fields stay the first part's, as readers
    # expect one number; each part's own are listed in `parts`.
    merged = {**first, "models": models, "harness": harness,
              "parts": [{field: plan.get(field) for field in PART_FIELDS} for plan in plans]}
    assert set(merged["harness"]) == set(models)
    return merged


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (OSError, ValueError, KeyError, tarfile.TarError, json.JSONDecodeError) as error:
        sys.exit(f"shards: {error}")
