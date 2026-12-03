"""Bounded I/O for publication of already-public benchmark releases."""

import json
import re
import subprocess
import tempfile
import urllib.request
from pathlib import Path

# Public metadata and trial tables fit comfortably below 32 MiB.
READ_BYTES_MAX = 32 * 1024 * 1024
# Registry operations should finish within five minutes, including downloads.
COMMAND_TIMEOUT_SEC = 300


def read(path):
    with Path(path).open("rb") as stream:
        data = stream.read(READ_BYTES_MAX + 1)
    if len(data) > READ_BYTES_MAX:
        raise ValueError("Publication input exceeds 32 MiB")
    return data


def download(url):
    with urllib.request.urlopen(url, timeout=60) as response:
        data = response.read(READ_BYTES_MAX + 1)
    if len(data) > READ_BYTES_MAX:
        raise ValueError("Registry response exceeds 32 MiB")
    return data


def command(*args):
    # Keep registry CLI output off the Python heap until its bounded read.
    with tempfile.TemporaryFile() as output:
        subprocess.run(args, check=True, stdout=output, timeout=COMMAND_TIMEOUT_SEC)
        output.seek(0)
        data = output.read(READ_BYTES_MAX + 1)
    if len(data) > READ_BYTES_MAX:
        raise ValueError("Command output exceeds 32 MiB")
    return data


def version(value):
    if re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", value) is None:
        raise ValueError("Version must be X.Y.Z")
    return value


def harbor(slug, release):
    data = json.loads(
        command("harbor", "version", "show", f"{slug}@{version(release)}", "--json")
    )
    if data["visibility"] != "public" or data["yanked_at"] is not None:
        raise ValueError("Only active public Harbor releases can be mirrored")
    if not re.fullmatch(r"sha256:[a-f0-9]{64}", data["content_hash"]):
        raise ValueError("Invalid Harbor digest")
    return data
