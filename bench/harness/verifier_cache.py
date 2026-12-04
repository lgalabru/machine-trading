"""Private, bounded anchor caches. Never mount these in an agent environment."""
import asyncio
from contextlib import asynccontextmanager
import fcntl
import hashlib
import json
from pathlib import Path
import shutil

# Match the grader's SavedAnchors limit; include full trajectory evidence too.
ANCHORS_BYTES_MAX = 1 << 30
EVIDENCE_BYTES_MAX = 4 << 30
FILES_MAX = 10000
# Funding carry allows six hours. Reserve one more hour for setup and evidence.
LOCK_SECONDS_MAX = 7 * 3600
EVIDENCE = ("sessions/reference", "sessions/informed", "bot/reference", "bot/informed")


@asynccontextmanager
async def permit(directory, slots=1, wait_seconds=LOCK_SECONDS_MAX):
    if not 1 <= slots <= 128:
        raise ValueError("slot count must be between 1 and 128")
    if not 1 <= wait_seconds <= 2 * LOCK_SECONDS_MAX:
        raise ValueError("permit wait must fit within fourteen hours")
    directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    handles = [(directory / str(slot)).open("a") for slot in range(slots)]
    try:
        for _ in range(wait_seconds):
            for handle in handles:
                try:
                    fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    continue
                yield
                return
            await asyncio.sleep(1)
        raise TimeoutError("verifier permit wait exceeded its bound")
    finally:
        for handle in handles:
            handle.close()


def bounded_digest(path, limit):
    if path.is_symlink() or not path.is_file():
        raise ValueError("cache entries must be regular files")
    if not 0 < path.stat().st_size <= limit:
        raise ValueError("cache entry exceeds size bounds")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def manifest(directory):
    entries = {}
    total = 0
    for index, path in enumerate(directory.rglob("*")):
        if index >= FILES_MAX:
            raise ValueError("cache has too many entries")
        if path.is_symlink():
            raise ValueError("cache must not contain links")
        if path.is_dir():
            continue
        relative = path.relative_to(directory).as_posix()
        if relative == "manifest.json":
            continue
        allowed = relative == "anchors.json" or any(
            relative.startswith(prefix + "/") for prefix in EVIDENCE
        )
        if not allowed:
            raise ValueError("unexpected cache entry")
        total += path.stat().st_size
        if total > EVIDENCE_BYTES_MAX:
            raise ValueError("cache evidence exceeds size bound")
        # Empty logs are valid evidence.
        if path.stat().st_size == 0:
            entries[relative] = hashlib.sha256(b"").hexdigest()
        else:
            entries[relative] = bounded_digest(path, EVIDENCE_BYTES_MAX)
    if "anchors.json" not in entries:
        raise ValueError("cache lacks anchors")
    for prefix in EVIDENCE[:2]:
        if not any(name.startswith(prefix + "/") for name in entries):
            raise ValueError("cache lacks anchor trajectories")
    return entries


def validate(directory, seed_digest):
    anchors = directory / "anchors.json"
    bounded_digest(anchors, ANCHORS_BYTES_MAX)
    with anchors.open("rb") as stream:
        data = json.load(stream)
    if data.get("format") != 1 or data.get("identity", {}).get("eval_seed_sha256") != seed_digest:
        raise ValueError("cache format or seed identity mismatch")
    recorded = directory / "manifest.json"
    bounded_digest(recorded, 4 << 20)
    if json.loads(recorded.read_text()) != manifest(directory):
        raise ValueError("cache evidence digest mismatch")
    # The grader independently checks the complete identity before reuse.
    assert data["identity"]["eval_seed_sha256"] == seed_digest


def restore_evidence(directory, verifier_directory):
    assert directory != verifier_directory
    for relative in EVIDENCE:
        source = directory / relative
        if source.exists():
            destination = verifier_directory / relative
            if destination.exists():
                raise ValueError("cached evidence would overwrite new evidence")
            shutil.copytree(source, destination)


async def configure_slots(directory, slots):
    # All jobs on a worker must agree on the one shared resource budget.
    async with permit(directory / "configuration", wait_seconds=60):
        path = directory / "grading-slots"
        if path.exists():
            with path.open() as stream:
                recorded = stream.read(16)
            if recorded != str(slots):
                raise ValueError("worker grading slot limit conflicts with its existing configuration")
        else:
            path.write_text(str(slots))
        assert path.read_text() == str(slots)
