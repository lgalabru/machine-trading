#!/usr/bin/env python3
"""Bounded, read-only finalized account snapshots. Never signs or sends transactions."""
import argparse
import base64
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import signal
import stat
import threading
import time
import urllib.error
import urllib.request

# RPC permits 100 accounts; pool observations need only a small fraction of this.
ACCOUNTS_MAX = 100
# Bound configuration, responses, per-account data, archive growth and execution.
CONFIG_BYTES_MAX = 16 * 1024
RESPONSE_BYTES_MAX = 4 * 1024 * 1024
ACCOUNT_BYTES_MAX = 64 * 1024
# A 50,000-receipt catch-up at about 20 KiB per receipt fits this disk ceiling.
# Reads remain streaming and every response keeps its separate 4 MiB bound.
ARCHIVE_BYTES_MAX = 1024 * 1024 * 1024
HEADER_BYTES_MAX = 8192
SAMPLES_MAX = 7 * 24 * 60
# Entire request deadline, not just the socket's per-read timeout.
REQUEST_SECONDS_MAX = 10
BASE58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"


def integer(value, minimum, maximum):
    return type(value) is int and minimum <= value <= maximum


def address(value):
    if not isinstance(value, str) or not 32 <= len(value) <= 44:
        return False
    result = 0
    for character in value:
        if character not in BASE58:
            return False
        result = result * 58 + BASE58.index(character)
    leading = len(value) - len(value.lstrip("1"))
    return leading + (result.bit_length() + 7) // 8 == 32


def config(raw):
    if set(raw) != {"rpc_url", "accounts", "interval_seconds", "samples_max"}:
        raise ValueError("invalid observer configuration fields")
    url, keys = raw["rpc_url"], raw["accounts"]
    if not isinstance(url, str) or len(url) > 2048 or not url.startswith(("http://", "https://")):
        raise ValueError("invalid RPC endpoint")
    if not isinstance(keys, list) or not 1 <= len(keys) <= ACCOUNTS_MAX:
        raise ValueError("invalid account count")
    if not all(address(key) for key in keys) or len(set(keys)) != len(keys):
        raise ValueError("invalid or duplicate account address")
    if not integer(raw["interval_seconds"], 30, 3600) or not integer(raw["samples_max"], 1, SAMPLES_MAX):
        raise ValueError("invalid sampling bounds")
    return raw


def sample(settings, request_id, opener=urllib.request.urlopen):
    request = urllib.request.Request(settings["rpc_url"], data=json.dumps({
        "jsonrpc": "2.0", "id": request_id, "method": "getMultipleAccounts",
        "params": [settings["accounts"], {"encoding": "base64", "commitment": "finalized"}],
    }).encode(), headers={"Content-Type": "application/json"})
    # One request, no application retry; an outage is an explicit gap in the archive.
    with request_deadline(), opener(request, timeout=REQUEST_SECONDS_MAX) as response:
        payload = response.read(RESPONSE_BYTES_MAX + 1)
    if len(payload) > RESPONSE_BYTES_MAX:
        raise ValueError("RPC response exceeds bound")
    wire = json.loads(payload)
    if (not isinstance(wire, dict) or type(wire.get("id")) is not int
            or wire["id"] != request_id or "error" in wire):
        raise ValueError("RPC response identity or result error")
    result = wire.get("result")
    if not isinstance(result, dict) or not isinstance(result.get("context"), dict):
        raise ValueError("missing bank context")
    slot = result["context"].get("slot")
    accounts = result.get("value")
    if not integer(slot, 1, 2**64 - 1) or not isinstance(accounts, list) or len(accounts) != len(settings["accounts"]):
        raise ValueError("invalid bank snapshot")
    for account in accounts:
        validate_account(account)
    assert len(accounts) <= ACCOUNTS_MAX
    return {"kind": "snapshot", "slot": slot, "accounts": accounts}


def request_expired(_signal, _frame):
    raise TimeoutError("observer request deadline exceeded")


@contextlib.contextmanager
def request_deadline():
    # This standalone Unix worker runs requests on its main thread. An alarm
    # bounds slow streaming responses that repeatedly satisfy socket timeouts.
    if signal.getitimer(signal.ITIMER_REAL) != (0.0, 0.0):
        raise RuntimeError("observer cannot share an existing alarm")
    previous = signal.signal(signal.SIGALRM, request_expired)
    signal.setitimer(signal.ITIMER_REAL, REQUEST_SECONDS_MAX)
    try:
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


def validate_account(account):
    if account is None:  # Missing is distinct from a zero balance.
        return
    if not isinstance(account, dict) or not address(account.get("owner")):
        raise ValueError("invalid account owner")
    if set(account) - {"owner", "lamports", "executable", "data", "rentEpoch", "space"}:
        raise ValueError("unknown account envelope field")
    for name in ("rentEpoch", "space"):
        if name in account and not integer(account[name], 0, 2**64 - 1):
            raise ValueError("invalid account envelope quantity")
    if not integer(account.get("lamports"), 0, 2**64 - 1) or type(account.get("executable")) is not bool:
        raise ValueError("invalid account envelope")
    data = account.get("data")
    if not isinstance(data, list) or len(data) != 2 or data[1] != "base64" or not isinstance(data[0], str):
        raise ValueError("invalid account encoding")
    if len(data[0]) > ((ACCOUNT_BYTES_MAX + 2) // 3) * 4:
        raise ValueError("account data exceeds bound")
    if len(base64.b64decode(data[0], validate=True)) > ACCOUNT_BYTES_MAX:
        raise ValueError("decoded account exceeds bound")


def write_record(file, record):
    payload = json.dumps(record, separators=(",", ":"), allow_nan=False).encode() + b"\n"
    if len(payload) > RESPONSE_BYTES_MAX + HEADER_BYTES_MAX:
        raise ValueError("archive record exceeds bound")
    if os.fstat(file.fileno()).st_size + len(payload) > ARCHIVE_BYTES_MAX:
        raise ValueError("archive full; refusing to discard evidence")
    written = file.write(payload)
    if written != len(payload):
        raise OSError("short archive write")
    file.flush()
    os.fsync(file.fileno())
    assert os.fstat(file.fileno()).st_size <= ARCHIVE_BYTES_MAX


def manifest(metadata):
    """An archive's first record: its metadata and that metadata's digest."""
    metadata = dict(metadata)
    # Endpoint credentials never enter the archive or logs.
    metadata["source_digest"] = hashlib.sha256(json.dumps(metadata, sort_keys=True).encode()).hexdigest()
    return metadata


@contextlib.contextmanager
def archive(path, settings, metadata=None):
    metadata = manifest(metadata if metadata is not None else {"kind": "manifest", "version": 1, "commitment": "finalized",
                "accounts": settings["accounts"], "interval_seconds": settings["interval_seconds"]})
    descriptor = os.open(path, os.O_RDWR | os.O_CREAT | os.O_APPEND | os.O_NOFOLLOW, 0o600)
    with os.fdopen(descriptor, "a+b") as file:
        fcntl.flock(file.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        status = os.fstat(file.fileno())
        if not stat.S_ISREG(status.st_mode) or status.st_size > ARCHIVE_BYTES_MAX:
            raise ValueError("invalid archive file")
        if status.st_mode & 0o077:
            raise ValueError("archive permissions must be private")
        if status.st_size:
            file.seek(0)
            first = file.readline(HEADER_BYTES_MAX + 1)
            if len(first) > HEADER_BYTES_MAX or json.loads(first) != metadata:
                raise ValueError("archive configuration mismatch")
            file.seek(-1, os.SEEK_END)
            if file.read(1) != b"\n":
                raise ValueError("archive has an incomplete trailing record")
        else:
            write_record(file, metadata)
            # Persist initial directory entry as well as the first record.
            directory = os.open(Path(path).parent, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
        yield file


def collect(settings, output, stop, reader=sample):
    counts = {"snapshots": 0, "unavailable": 0}
    with archive(output, settings) as file:
        for index in range(settings["samples_max"]):
            if stop.is_set():
                break
            started = time.monotonic()
            captured_ms = time.time_ns() // 1_000_000
            try:
                record = reader(settings, index + 1)
                counts["snapshots"] += 1
            except (OSError, ValueError, TypeError, KeyError, RecursionError) as error:
                # Never log exception text: it may contain endpoint credentials.
                record = {"kind": "unavailable", "error_type": type(error).__name__}
                counts["unavailable"] += 1
            record["captured_ms"] = captured_ms
            write_record(file, record)
            if index + 1 < settings["samples_max"]:
                stop.wait(max(0, settings["interval_seconds"] - (time.monotonic() - started)))
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    with args.config.open("rb") as file:
        raw = file.read(CONFIG_BYTES_MAX + 1)
    if len(raw) > CONFIG_BYTES_MAX:
        raise ValueError("configuration exceeds bound")
    settings = config(json.loads(raw))
    stop = threading.Event()
    signal.signal(signal.SIGTERM, lambda *_: stop.set())
    signal.signal(signal.SIGINT, lambda *_: stop.set())
    print(json.dumps(collect(settings, args.output, stop)))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, TypeError, RecursionError) as error:
        # Structural/storage failures stop collection; do not silently reset it.
        print(json.dumps({"status": "failed", "error_type": type(error).__name__}))
        raise SystemExit(1) from None
