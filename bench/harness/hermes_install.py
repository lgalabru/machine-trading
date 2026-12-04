"""Cache pinned public Hermes sources once per worker, never trial state."""

import fcntl
import hashlib
from pathlib import Path
import re
import subprocess
import tempfile
import tarfile
import time
import urllib.request

REPOSITORY = "https://github.com/NousResearch/hermes-agent.git"
# A cold fetch may take minutes. Concurrent trial setup waits for one writer.
LOCK_ATTEMPTS = 600
COMMAND_TIMEOUT_SECONDS = 300
# Bound source distribution separately from the small bootstrap script.
ARCHIVE_BYTES_MAX = 512 * 1024 * 1024
INSTALLER_BYTES_MAX = 1024 * 1024


def git(*args):
    return subprocess.run(
        ["git", *map(str, args)], check=True, capture_output=True,
        text=True, timeout=COMMAND_TIMEOUT_SECONDS,
    ).stdout.strip()


def build_archive(commit, version, destination, repository=REPOSITORY):
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("Hermes requires a full commit hash")
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Hermes requires a release tag")
    with tempfile.TemporaryDirectory(dir=destination.parent) as directory:
        source = Path(directory) / "hermes-agent"
        git("init", source)
        git("-C", source, "remote", "add", "origin", repository)
        git("-C", source, "fetch", "--depth=1", "origin", commit)
        git("-C", source, "checkout", "--detach", commit)
        assert git("-C", source, "rev-parse", "HEAD") == commit
        git("-C", source, "tag", version, commit)
        assert not git("-C", source, "status", "--porcelain")
        staged = Path(directory) / "source.tar.gz"
        with tarfile.open(staged, "w:gz") as archive:
            archive.add(source, arcname="hermes-agent")
        validate_archive(staged, commit)
        staged.replace(destination)


def validate_archive(archive, commit):
    if not 0 < archive.stat().st_size <= ARCHIVE_BYTES_MAX:
        raise ValueError("Hermes source archive exceeds size bounds")
    with tarfile.open(archive) as source:
        head = source.extractfile("hermes-agent/.git/HEAD")
        if head is None or head.read(42).decode().strip() != commit:
            raise ValueError("Hermes source archive has the wrong commit")


def download_installer(url, digest, destination):
    with urllib.request.urlopen(url, timeout=60) as response:
        data = response.read(INSTALLER_BYTES_MAX + 1)
    if len(data) > INSTALLER_BYTES_MAX:
        raise ValueError("Hermes installer exceeds size bound")
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError("Hermes installer digest mismatch")
    destination.write_bytes(data)


def prepare(commit, version, installer_url, installer_digest):
    root = Path.home() / ".cache/mtx/hermes" / commit
    root.mkdir(parents=True, exist_ok=True, mode=0o700)
    archive = root / "source.tar.gz"
    installer = root / "install.sh"
    with (root / "lock").open("w") as lock:
        for attempt in range(LOCK_ATTEMPTS):
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if attempt + 1 == LOCK_ATTEMPTS:
                    raise TimeoutError("Hermes source cache writer did not finish")
                time.sleep(1)
        if not archive.exists():
            build_archive(commit, version, archive)
        validate_archive(archive, commit)
        if not installer.exists():
            download_installer(installer_url, installer_digest, installer)
        with installer.open("rb") as source:
            data = source.read(INSTALLER_BYTES_MAX + 1)
        if len(data) > INSTALLER_BYTES_MAX or hashlib.sha256(data).hexdigest() != installer_digest:
            raise ValueError("Cached Hermes installer digest mismatch")
    return archive, installer


def digest(path):
    # The caller validates the archive's size before streaming it.
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()
