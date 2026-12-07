"""Sealed, numbered segments of a transaction archive, and the records that chain them.

A live archive at or past SEGMENT_BYTES_MAX is sealed beside itself as
`<archive>.000001`, `.000002` and so on, read-only. A fresh live archive
starts with the same manifest and a `continuation` record that names the
sealed segment, its size and SHA-256, the receipt cursor it ended on and
the coverage it proved. An address scan still open at the seal is written
again after the continuation, so the fresh segment resumes it exactly.
"""
import hashlib
import json
import os
from pathlib import Path

import accounts
import pagination

# A segment is read whole on every start (receipt cursor, open scan), and a
# consumer that caches sealed segments rereads only the live one on each
# refresh. Measured on a 1,073,732,168-byte archive of receipts: a full
# parse took 21.2 s, about 20 s a GiB, so 64 MiB parses in about 1.3 s. It
# stays well inside ARCHIVE_BYTES_MAX, which still bounds the live file.
SEGMENT_BYTES_MAX = 64 * 1024 * 1024
# 1,024 segments of 64 MiB is 64 GiB of evidence for one archive: about six
# months at the 350 MB a day one busy pool's receipts grew by. Past it the
# chain refuses to grow, as a full archive does: evidence is never dropped.
SEGMENTS_MAX = 1024
# Lines a single file holds at most: a 1 GiB file of 20 KiB receipts and
# their checkpoints is about 110,000 lines.
RECORDS_PER_FILE_MAX = 250_000
LINE_BYTES_MAX = accounts.RESPONSE_BYTES_MAX + accounts.HEADER_BYTES_MAX
# Six digits name every segment SEGMENTS_MAX allows, in sorting order.
SUFFIX_DIGITS = 6


def segment_path(path, number):
    path = Path(path)
    assert 1 <= number <= SEGMENTS_MAX, "segment numbers are bounded"
    return path.with_name(f"{path.name}.{number:0{SUFFIX_DIGITS}d}")


def sealed(path):
    """The sealed segments beside `path`, oldest first; a gap is refused."""
    path = Path(path)
    found = []
    for number in range(1, SEGMENTS_MAX + 2):
        candidate = path.with_name(f"{path.name}.{number:0{SUFFIX_DIGITS}d}")
        if not candidate.exists():
            break
        if number > SEGMENTS_MAX:
            raise ValueError("segment chain exceeds bound")
        found.append(candidate)
    prefix = f"{path.name}."
    numbered = [p for p in path.parent.glob(f"{path.name}.*") if p.name[len(prefix):].isdigit()]
    if len(numbered) != len(found):
        raise ValueError("segment chain has a gap")
    return found


def lines(file):
    """Every record of an open archive file, from its start, bounded."""
    file.seek(0)
    consumed = 0
    for _ in range(RECORDS_PER_FILE_MAX):
        line = file.readline(LINE_BYTES_MAX + 1)
        if not line:
            return
        consumed += len(line)
        if consumed > accounts.ARCHIVE_BYTES_MAX or len(line) > LINE_BYTES_MAX or not line.endswith(b"\n"):
            raise ValueError("invalid archive record")
        record = json.loads(line)
        if not isinstance(record, dict):
            raise ValueError("invalid archive record envelope")
        yield line, record
    raise ValueError("archive record limit reached")


class Summary:
    """What a file proves at its end, as its next segment's continuation says."""

    def __init__(self):
        self.digest = hashlib.sha256()
        self.bytes = 0
        self.through_signature = None
        self.through_slot = None
        self.through_block_ms = None
        self.baseline_ms = None
        self.covered_ms = None
        self.covered_slot = None

    def read(self, line, record):
        self.digest.update(line)
        self.bytes += len(line)
        kind = record.get("kind")
        if kind in ("baseline", "checkpoint", "continuation"):
            self.through_signature = record["through_signature"]
            self.through_slot = record["through_slot"]
        if kind == "baseline":
            self.baseline_ms = record["captured_ms"]
        elif kind == "continuation":
            self.through_block_ms = record["through_block_ms"]
            self.baseline_ms = record["baseline_ms"]
            self.covered_ms, self.covered_slot = record["covered_ms"], record["covered_slot"]
        elif kind == "transaction":
            evidence = record.get("evidence")
            block_time = evidence.get("blockTime") if isinstance(evidence, dict) else None
            if accounts.integer(block_time, 1, 2**53 - 1):
                self.through_block_ms = block_time * 1000
        elif kind == "checkpoint" and self.through_block_ms is not None:
            # A checkpoint makes its receipt's block time covered.
            self.covered_ms = max(self.covered_ms or 0, self.through_block_ms)
            self.covered_slot = max(self.covered_slot or 0, record["through_slot"])
        elif kind == "coverage":
            self.covered_ms = max(self.covered_ms or 0, record["timestamp_ms"])
            self.covered_slot = max(self.covered_slot or 0, record["through_slot"])

    def continuation(self, segment):
        assert self.through_signature is not None, "only a file with a cursor is sealed"
        return {"kind": "continuation", "segment": segment.name, "bytes": self.bytes,
                "sha256": self.digest.hexdigest(), "through_signature": self.through_signature,
                "through_slot": self.through_slot, "through_block_ms": self.through_block_ms,
                "baseline_ms": self.baseline_ms, "covered_ms": self.covered_ms,
                "covered_slot": self.covered_slot}


def due(file, cursor):
    """Whether the open live file should be sealed now."""
    return cursor is not None and os.fstat(file.fileno()).st_size >= SEGMENT_BYTES_MAX


def scan_records(scan):
    """The records that rebuild an open scan in a fresh segment."""
    if scan.cursor is None:
        return []
    begin = {"kind": "scan_begin", "cursor": scan.cursor}
    if scan.coverage is not None:
        begin["coverage"] = scan.coverage
    pages = [{"kind": "scan_page", "items": scan.pending[i:i + 1000]}
             for i in range(0, len(scan.pending), 1000)]
    return [begin, *pages, *([{"kind": "scan_ready"}] if scan.complete else [])]


def seal(path, file, manifest, scan):
    """Seal the open, locked live `file` at `path` and replace it with a fresh
    segment that continues it. Crash-safe: the live path is either the old
    file (sealed or not) or the complete fresh one."""
    path = Path(path)
    summary = Summary()
    for line, record in lines(file):
        summary.read(line, record)
    existing = sealed(path)
    if existing and os.path.samefile(existing[-1], path):
        # A seal was interrupted after the link: finish it.
        target = existing[-1]
    else:
        if len(existing) >= SEGMENTS_MAX:
            raise ValueError("segment chain full; refusing to discard evidence")
        target = segment_path(path, len(existing) + 1)
        os.link(path, target)
    temporary = path.with_name(f".{path.name}.rotating")
    temporary.unlink(missing_ok=True)  # Only an interrupted seal leaves one; it is never live.
    descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(descriptor, "ab") as fresh:
        for record in [manifest, summary.continuation(target), *scan_records(scan)]:
            accounts.write_record(fresh, record)
    os.replace(temporary, path)
    os.chmod(target, 0o400)
    directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)
    return target


def records(path, since_ms=None):
    """Every record across the sealed segments then the live file, in order.

    The manifest is yielded once; each later segment's must equal it. Each
    continuation is checked against the segment it names: its size, SHA-256
    and final receipt cursor. With `since_ms`, reading starts at the newest
    segment whose continuation proves coverage at or before it; that first
    continuation is taken as written, the rest are verified."""
    path = Path(path)
    files = sealed(path) + [path]
    start = 0
    if since_ms is not None:
        for index in range(len(files) - 1, 0, -1):
            head = header(files[index])
            if head["covered_ms"] is not None and head["covered_ms"] <= since_ms:
                start = index
                break
    manifest, previous = None, None
    for index in range(start, len(files)):
        summary = Summary()
        with files[index].open("rb") as file:
            for number, (line, record) in enumerate(lines(file)):
                summary.read(line, record)
                if number == 0:
                    if manifest is None:
                        manifest = record
                        yield record
                    elif record != manifest:
                        raise ValueError("segment manifest differs")
                    continue
                if number == 1 and index > 0:
                    if record.get("kind") != "continuation" or record.get("segment") != files[index - 1].name:
                        raise ValueError("segment does not continue its predecessor")
                    if previous is not None and not matches(record, previous):
                        raise ValueError("segment continuation does not match its predecessor")
                yield record
        previous = summary


def header(path):
    """A segment's continuation, without reading the rest of it."""
    with Path(path).open("rb") as file:
        rows = []
        for _, record in lines(file):
            rows.append(record)
            if len(rows) == 2:
                break
    if len(rows) != 2 or rows[1].get("kind") != "continuation":
        raise ValueError("segment lacks its continuation")
    return rows[1]


def matches(continuation, summary):
    return (continuation.get("bytes") == summary.bytes
            and continuation.get("sha256") == summary.digest.hexdigest()
            and continuation.get("through_signature") == summary.through_signature
            and continuation.get("through_slot") == summary.through_slot)


def restore_scan(file):
    """The open scan of a live file, through the chain's own bounds."""
    return pagination.restore(file, accounts.ARCHIVE_BYTES_MAX, LINE_BYTES_MAX)
