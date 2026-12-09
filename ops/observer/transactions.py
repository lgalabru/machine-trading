#!/usr/bin/env python3
"""Bounded finalized pool transaction archive with durable pagination checkpoints."""
import argparse
import json
import signal
import threading
import time
import urllib.request
import urllib.error
from pathlib import Path

import accounts
import swaps
import pagination
import backfill
import segments

# Solana permits 1,000 signatures per page. Two pages bound outage recovery
# at 2,000 signatures while retaining the 4 MiB per-response and poll deadlines.
PAGE_SIZE = 1000
PAGES_MAX = 2
# Bound operator exclusions independently from the transaction account-key bound.
EXCLUSIONS_MAX = 32
# Each RPC has a ten-second deadline; admit no new RPC after 45 seconds.
POLL_SECONDS_MAX = 45
# Bound throttling recovery without retry storms or indefinite sleeps.
BACKOFF_SECONDS_MAX = 300
_rpc_started = 0.0


class ArchiveError(RuntimeError):
    pass


class ProgressError(ValueError):
    """A failed suffix does not erase an already durable contiguous prefix."""
    def __init__(self, cursor, error):
        super().__init__("transaction suffix unavailable")
        self.cursor = cursor
        self.error = error


def write(file, record):
    try:
        accounts.write_record(file, record)
    except (OSError, ValueError) as error:
        raise ArchiveError("archive write failed") from error


def config(raw):
    if set(raw) - {"rpc_interval_ms", "history_start_ms"} != {"rpc_url", "pool", "excluded_signers", "interval_seconds", "samples_max"}:
        raise ValueError("invalid transaction observer configuration")
    if not accounts.integer(raw.get("rpc_interval_ms", 1000), 200, 10_000):
        raise ValueError("invalid RPC pacing bound")
    if "history_start_ms" in raw and not accounts.integer(raw["history_start_ms"], 1, time.time_ns() // 1_000_000):
        raise ValueError("invalid historical start")
    excluded = raw["excluded_signers"]
    if not isinstance(excluded, list) or len(excluded) > EXCLUSIONS_MAX:
        raise ValueError("invalid operator exclusions")
    accounts.config({"rpc_url": raw["rpc_url"], "accounts": [raw["pool"], *excluded],
                     "interval_seconds": raw["interval_seconds"], "samples_max": raw["samples_max"]})
    return raw


def rpc(settings, method, params):
    global _rpc_started
    interval = settings.get("rpc_interval_ms", 1000) / 1000
    wait = max(0.0, interval - (time.monotonic() - _rpc_started))
    if wait:
        time.sleep(min(wait, interval))
    _rpc_started = time.monotonic()
    request = urllib.request.Request(settings["rpc_url"], data=json.dumps({
        "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
    }).encode(), headers={"Content-Type": "application/json"})
    with accounts.request_deadline(), urllib.request.urlopen(request, timeout=accounts.REQUEST_SECONDS_MAX) as response:
        data = response.read(accounts.RESPONSE_BYTES_MAX + 1)
    if len(data) > accounts.RESPONSE_BYTES_MAX:
        raise ValueError("RPC response too large")
    wire = json.loads(data)
    if not isinstance(wire, dict) or type(wire.get("id")) is not int or wire["id"] != 1 or "error" in wire or "result" not in wire:
        raise ValueError("invalid RPC reply")
    return wire["result"]


def signature(value):
    return isinstance(value, str) and len(swaps.decode58(value, 64)) == 64


def signatures(settings, cursor, reader):
    result, before, seen = [], None, set()
    previous_slot = 2**64 - 1
    for _ in range(PAGES_MAX):
        options = {"commitment": "finalized", "limit": PAGE_SIZE}
        if before is not None:
            options["before"] = before
        page = reader(settings, "getSignaturesForAddress", [settings["pool"], options])
        if not isinstance(page, list) or len(page) > PAGE_SIZE:
            raise ValueError("invalid signature page")
        for item in page:
            if not isinstance(item, dict) or not signature(item.get("signature")) or not accounts.integer(item.get("slot"), 1, 2**64-1):
                raise ValueError("invalid signature observation")
            if item["slot"] > previous_slot:
                raise ValueError("signature page is not newest first")
            previous_slot = item["slot"]
            key = item["signature"]
            if key == cursor:
                return result
            if key in seen:
                raise ValueError("repeated signature page")
            seen.add(key)
            result.append(item)
        if cursor is None or len(page) < PAGE_SIZE:
            if cursor is not None:
                raise ValueError("previous cursor missing from finalized history")
            return result
        before = page[-1]["signature"]
    raise ValueError("signature backlog exceeds poll bound")


def discover(settings, cursor, scan, file, reader, coverage=None):
    if scan.cursor is None:
        scan.append(file, {"kind": "scan_begin", "cursor": cursor, **({"coverage": coverage} if coverage else {})}, write)
    if scan.cursor != cursor:
        raise ValueError("scan and receipt cursor differ")
    for _ in range(PAGES_MAX):
        if scan.complete:
            return
        options = {"commitment": "finalized", "limit": PAGE_SIZE}
        if scan.pending:
            options["before"] = scan.pending[-1]["signature"]
        page = reader(settings, "getSignaturesForAddress", [settings["pool"], options])
        if not isinstance(page, list) or len(page) > PAGE_SIZE:
            raise ValueError("invalid signature page")
        items, found = [], False
        for item in page:
            if not isinstance(item, dict) or not signature(item.get("signature")) or not accounts.integer(item.get("slot"), 1, 2**64-1):
                raise ValueError("invalid signature observation")
            if item["signature"] == cursor:
                found = True
                break
            items.append({"signature": item["signature"], "slot": item["slot"]})
        if not found and len(page) < PAGE_SIZE:
            raise ValueError("previous cursor missing from finalized history")
        if items:
            scan.append(file, {"kind": "scan_page", "items": items}, write)
        if found:
            scan.append(file, {"kind": "scan_ready"}, write)
            return


def poll(settings, cursor, file, stop, reader=rpc, scan=None, coverage=None):
    deadline = time.monotonic() + POLL_SECONDS_MAX
    def bounded_reader(configured, method, params):
        if time.monotonic() >= deadline:
            raise TimeoutError("poll deadline exceeded")
        return reader(configured, method, params)
    if cursor is None and "history_start_ms" in settings:
        return backfill.baseline(settings, file, bounded_reader, write)
    if cursor is None:
        newest = signatures(settings, None, bounded_reader)
        if not newest:
            return None
        head = newest[0]
        write(file, {"kind": "baseline", "through_signature": head["signature"],
                     "through_slot": head["slot"], "captured_ms": time.time_ns() // 1_000_000})
        return head["signature"]
    if scan is None:
        scan = pagination.restore(file, accounts.ARCHIVE_BYTES_MAX,
                                  accounts.RESPONSE_BYTES_MAX + accounts.HEADER_BYTES_MAX)
    discover(settings, cursor, scan, file, bounded_reader, coverage)
    if not scan.complete:
        return cursor
    # Oldest first. Each receipt completes a contiguous prefix of the frozen scan.
    for _ in range(pagination.SIGNATURES_MAX):
        if not scan.pending or stop.is_set() or time.monotonic() >= deadline:
            break
        item = scan.pending[-1]
        key = item["signature"]
        try:
            wire = bounded_reader(settings, "getTransaction", [key, {"commitment": "finalized", "encoding": "json", "maxSupportedTransactionVersion": 1}])
            if not isinstance(wire, dict) or wire.get("slot") != item["slot"]:
                raise ValueError("missing transaction or slot mismatch")
            events = swaps.transaction(wire, key, settings["pool"], settings["excluded_signers"])
        except (OSError, ValueError, TypeError, KeyError, RecursionError) as error:
            raise ProgressError(cursor, error) from error
        write(file, {"kind": "transaction", "signature": key, "slot": item["slot"],
                     "events": events, "evidence": wire})
        scan.append(file, {"kind": "checkpoint", "through_signature": key,
                          "through_slot": item["slot"], "captured_ms": time.time_ns() // 1_000_000}, write)
        cursor = key
    if not scan.pending:
        coverage = scan.coverage
        scan.append(file, {"kind": "scan_end"}, write)
        if coverage is not None:
            write(file, {"kind": "coverage", "through_signature": cursor,
                         "through_slot": coverage["slot"], "timestamp_ms": coverage["timestamp_ms"]})
        write(file, {"kind": "poll", "through_signature": cursor,
                     "captured_ms": time.time_ns() // 1_000_000})
    return cursor


def restore(file):
    file.seek(0)
    cursor = None
    # Archive size is checked before entry; bound every individual read as well.
    for _ in range(accounts.ARCHIVE_BYTES_MAX):
        line = file.readline(accounts.RESPONSE_BYTES_MAX + accounts.HEADER_BYTES_MAX + 1)
        if not line:
            return cursor
        if not line.endswith(b"\n") or len(line) > accounts.RESPONSE_BYTES_MAX + accounts.HEADER_BYTES_MAX:
            raise ValueError("invalid archive record")
        record = json.loads(line)
        if not isinstance(record, dict):
            raise ValueError("invalid archive record envelope")
        # A fresh segment's continuation carries the sealed one's cursor.
        if record.get("kind") in ("checkpoint", "baseline", "continuation"):
            if not signature(record.get("through_signature")):
                raise ValueError("invalid saved cursor")
            cursor = record["through_signature"]
    raise ValueError("archive record limit reached")


def collect(settings, output, stop, reader=rpc):
    metadata = {"kind": "transaction_manifest", "version": 1, "commitment": "finalized",
                "pool": settings["pool"], "excluded_signers": settings["excluded_signers"],
                "program": swaps.PROGRAM, "interval_seconds": settings["interval_seconds"]}
    if "history_start_ms" in settings:
        metadata["history_start_ms"] = settings["history_start_ms"]
    counts = {"polls": 0, "unavailable": 0}
    progress = {"polls_left": settings["samples_max"], "failures": 0}
    # Each pass runs one live segment until it is due to be sealed; the
    # chain's own bound limits the passes.
    just_sealed = False
    for _ in range(segments.SEGMENTS_MAX + 1):
        with accounts.archive(output, settings, metadata) as file:
            manifest = accounts.manifest(metadata)
            cursor = restore(file)
            scan = segments.restore_scan(file)
            if not run(settings, file, stop, reader, cursor, scan, counts, progress, just_sealed):
                return counts
            segments.seal(output, file, manifest, scan)
            just_sealed = True
    raise ArchiveError("segment chain full")


def run(settings, file, stop, reader, cursor, scan, counts, progress, just_sealed):
    """Poll into one live segment. True when it is due to be sealed first."""
    # A segment just sealed into is checked again only once a poll wrote to
    # it: its header alone never makes it due.
    may_seal = not just_sealed
    while progress["polls_left"] > 0 and not stop.is_set():
        # Seal between polls, where every record is whole. An open scan is
        # rebuilt in the fresh segment, so a long catch-up can still rotate.
        if may_seal and segments.due(file, cursor):
            return True
        may_seal = True
        started = time.monotonic()
        try:
            coverage = finalized_watermark(settings, reader) if cursor is not None and scan.cursor is None else None
            cursor = poll(settings, cursor, file, stop, reader, scan, coverage)
            counts["polls"] += 1
            progress["failures"] = 0
        except (OSError, ValueError, TypeError, KeyError, RecursionError) as error:
            if isinstance(error, ProgressError):
                cursor, error = error.cursor, error.error
            # Record a status code, never a provider URL, header or response body.
            record = {"kind": "unavailable", "error_type": type(error).__name__,
                      "captured_ms": time.time_ns() // 1_000_000}
            if isinstance(error, urllib.error.HTTPError):
                record["http_status"] = error.code
            write(file, record)
            counts["unavailable"] += 1
            progress["failures"] = min(progress["failures"] + 1, 4)
        progress["polls_left"] -= 1
        if progress["polls_left"] > 0:
            interval = retry_interval(settings["interval_seconds"], progress["failures"])
            stop.wait(max(0, interval - (time.monotonic() - started)))
    return False


def finalized_watermark(settings, reader):
    # Capture the finalized head BEFORE address discovery. A completed scan then
    # proves no relevant transaction was omitted through this bank, even if idle.
    slot = reader(settings, "getSlot", [{"commitment": "finalized"}])
    if not accounts.integer(slot, 1, 2**64-1): raise ValueError("invalid finalized slot")
    timestamp = reader(settings, "getBlockTime", [slot])
    if not accounts.integer(timestamp, 1, 2**53-1): raise ValueError("finalized block time unavailable")
    return {"slot": slot, "timestamp_ms": timestamp * 1000}


def retry_interval(interval, failures):
    if not 0 <= failures <= 4:
        raise ValueError("invalid failure counter")
    if failures == 0:
        return interval
    return max(interval, min(BACKOFF_SECONDS_MAX, 60 * 2 ** (failures - 1)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    with args.config.open("rb") as file:
        data = file.read(accounts.CONFIG_BYTES_MAX + 1)
    if len(data) > accounts.CONFIG_BYTES_MAX:
        raise ValueError("configuration exceeds bound")
    settings = config(json.loads(data))
    stop = threading.Event()
    signal.signal(signal.SIGTERM, lambda *_: stop.set())
    signal.signal(signal.SIGINT, lambda *_: stop.set())
    print(json.dumps(collect(settings, args.output, stop)))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, TypeError, KeyError, RecursionError, ArchiveError) as error:
        print(json.dumps({"status": "failed", "error_type": type(error).__name__}))
        raise SystemExit(1) from None
