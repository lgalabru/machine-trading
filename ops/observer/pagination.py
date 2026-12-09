"""Durable bounded address pagination. Discovery never advances receipt coverage."""
import json
import accounts
import swaps

# The signatures one scan may hold, so the oldest can be fetched first.
# A busy pool writes about 1,700 an hour (measured on 2026-12-08), so a
# collector that was down for 35 hours came back to 60,000 and stopped at
# the old bound of 50,000 for good. 150,000 is about 88 hours of that pool,
# 150 pages of 1,000, and about 40 MB held: inside the collector's 256 MiB.
SIGNATURES_MAX = 150_000


class Scan:
    def __init__(self):
        self.cursor = None
        self.pending = []
        self.complete = False
        self.coverage = None

    def apply(self, record):
        kind = record.get("kind")
        if kind == "scan_begin":
            if len(swaps.decode58(record["cursor"], 64)) != 64:
                raise ValueError("invalid scan baseline")
            coverage = record.get("coverage")
            if coverage is not None:
                if not isinstance(coverage, dict) or set(coverage) != {"slot", "timestamp_ms"} or not accounts.integer(coverage["slot"], 1, 2**64-1) or not accounts.integer(coverage["timestamp_ms"], 1, 2**63-1):
                    raise ValueError("invalid scan coverage")
            self.coverage = coverage
            self.cursor = record["cursor"]
            self.pending = []
            self.complete = False
        elif kind == "scan_page":
            if self.cursor is None or self.complete:
                raise ValueError("scan page outside discovery")
            page = record["items"]
            if not isinstance(page, list) or not 1 <= len(page) <= 1000 or len(self.pending) + len(page) > SIGNATURES_MAX:
                raise ValueError("history scan capacity exceeded")
            previous = self.pending[-1]["slot"] if self.pending else 2**64-1
            seen = {item["signature"] for item in self.pending}
            for item in page:
                if not isinstance(item, dict) or not accounts.integer(item.get("slot"), 1, 2**64-1) or len(swaps.decode58(item.get("signature"), 64)) != 64:
                    raise ValueError("invalid scan signature")
                if item["signature"] in seen or item["signature"] == self.cursor or not 0 < item["slot"] <= previous:
                    raise ValueError("invalid scan ordering")
                seen.add(item["signature"])
                previous = item["slot"]
            self.pending.extend(page)
        elif kind == "scan_ready":
            if self.cursor is None:
                raise ValueError("scan completion without baseline")
            self.complete = True
        elif kind == "checkpoint" and self.cursor is not None:
            key = record["through_signature"]
            if not self.complete or not self.pending or self.pending[-1]["signature"] != key:
                raise ValueError("receipt checkpoint skips discovered history")
            self.pending.pop()
            self.cursor = key
        elif kind == "scan_end":
            if not self.complete or self.pending:
                raise ValueError("incomplete scan cannot finish")
            self.cursor = None
            self.complete = False

    def append(self, file, record, write):
        # Validate before making a record durable; stop on I/O failure.
        self.apply(record)
        write(file, record)


def restore(file, bytes_max, line_max):
    state = Scan()
    file.seek(0)
    consumed = 0
    for _ in range(bytes_max):
        line = file.readline(line_max + 1)
        if not line:
            return state
        consumed += len(line)
        if consumed > bytes_max or len(line) > line_max or not line.endswith(b"\n"):
            raise ValueError("invalid pagination archive")
        record = json.loads(line)
        if not isinstance(record, dict):
            raise ValueError("invalid pagination record")
        state.apply(record)
    raise ValueError("pagination archive exceeds record bound")
