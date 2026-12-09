import json
import os
import stat
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

import accounts
import segments
import swaps
import transactions
from test_swaps import fixture, POOL, SIGNATURE

OLDER = swaps.encode58(bytes([6]) * 64)
NEWER = swaps.encode58(bytes([7]) * 64)
MANIFEST = accounts.manifest({"kind": "transaction_manifest", "version": 1, "commitment": "finalized",
                              "pool": POOL, "excluded_signers": [], "program": swaps.PROGRAM, "interval_seconds": 60})
SETTINGS = {"rpc_url": "http://localhost:8899", "pool": POOL, "excluded_signers": [], "interval_seconds": 60, "samples_max": 1}


class Stop(threading.Event):
    def wait(self, timeout=None):  # Polls back to back: no sleeping in tests.
        return False


def write(path, rows):
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    with os.fdopen(descriptor, "ab") as file:
        for row in rows:
            accounts.write_record(file, row)


def history(path, open_scan):
    """A baseline, one checkpointed receipt and, if asked, a scan still open."""
    rows = [MANIFEST,
            {"kind": "baseline", "through_signature": OLDER, "through_slot": 9, "captured_ms": 1_000},
            {"kind": "scan_begin", "cursor": OLDER, "coverage": {"slot": 20, "timestamp_ms": 60_000}},
            {"kind": "scan_page", "items": [{"signature": NEWER, "slot": 11}, {"signature": SIGNATURE, "slot": 10}]},
            {"kind": "scan_ready"},
            {"kind": "transaction", "signature": SIGNATURE, "slot": 10, "events": [], "evidence": {**fixture(), "slot": 10}},
            {"kind": "checkpoint", "through_signature": SIGNATURE, "through_slot": 10, "captured_ms": 2_000}]
    if not open_scan:
        rows += [{"kind": "transaction", "signature": NEWER, "slot": 11, "events": [], "evidence": {**fixture(), "slot": 11}},
                 {"kind": "checkpoint", "through_signature": NEWER, "through_slot": 11, "captured_ms": 3_000},
                 {"kind": "scan_end"},
                 {"kind": "coverage", "through_signature": NEWER, "through_slot": 20, "timestamp_ms": 60_000}]
    write(path, rows)


def seal(path):
    with open(path, "a+b") as file:
        scan = segments.restore_scan(file)
        return segments.seal(path, file, MANIFEST, scan), scan


class SegmentTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.path = Path(self.directory.name) / "transactions.jsonl"

    def tearDown(self):
        self.directory.cleanup()

    def rows(self, path=None):
        return [json.loads(line) for line in (path or self.path).read_bytes().splitlines()]

    def test_a_sealed_segment_is_read_only_and_its_continuation_resumes_the_cursor(self):
        history(self.path, open_scan=False)
        before = self.path.read_bytes()
        target, _ = seal(self.path)
        self.assertEqual(target.name, "transactions.jsonl.000001")
        self.assertEqual(target.read_bytes(), before)
        self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o400)
        manifest, continuation, *rest = self.rows()
        self.assertEqual(manifest, MANIFEST)
        self.assertEqual(rest, [], "a closed scan carries nothing over")
        self.assertEqual(continuation["segment"], target.name)
        self.assertEqual((continuation["through_signature"], continuation["through_slot"]), (NEWER, 11))
        self.assertEqual((continuation["baseline_ms"], continuation["covered_ms"], continuation["covered_slot"]), (1_000, 60_000, 20))
        with self.path.open("rb") as file:
            self.assertEqual(transactions.restore(file), NEWER)
            self.assertIsNone(segments.restore_scan(file).cursor)

    def test_an_open_scan_is_rebuilt_exactly_in_the_fresh_segment(self):
        history(self.path, open_scan=True)
        _, scan = seal(self.path)
        with self.path.open("rb") as file:
            rebuilt = segments.restore_scan(file)
            self.assertEqual(transactions.restore(file), SIGNATURE)
        self.assertEqual((rebuilt.cursor, rebuilt.pending, rebuilt.complete, rebuilt.coverage),
                         (scan.cursor, scan.pending, scan.complete, scan.coverage))
        self.assertEqual(rebuilt.pending, [{"signature": NEWER, "slot": 11}])

    def test_the_chain_reads_in_order_once_manifested_and_verified(self):
        history(self.path, open_scan=False)
        original = self.rows()
        seal(self.path)
        write(self.path, [{"kind": "poll", "through_signature": NEWER, "captured_ms": 4_000}])
        seal(self.path)
        read = list(segments.records(self.path))
        self.assertEqual(read[0], MANIFEST)
        self.assertEqual([r for r in read if r["kind"] == "manifest" or r.get("kind") == "transaction_manifest"], [MANIFEST])
        self.assertEqual(read[1:len(original)], original[1:])
        self.assertEqual([r["kind"] for r in read[len(original):]], ["continuation", "poll", "continuation"])
        # Starting late: the newest segment whose coverage is at or before it.
        late = list(segments.records(self.path, since_ms=60_000))
        self.assertEqual([r["kind"] for r in late], ["transaction_manifest", "continuation"])

    def test_a_tampered_or_missing_segment_is_refused(self):
        history(self.path, open_scan=False)
        first, _ = seal(self.path)
        write(self.path, [{"kind": "poll", "through_signature": NEWER, "captured_ms": 4_000}])
        second, _ = seal(self.path)
        os.chmod(first, 0o600)
        first.write_bytes(first.read_bytes().replace(b'"captured_ms":2000', b'"captured_ms":2001'))
        with self.assertRaisesRegex(ValueError, "does not match"):
            list(segments.records(self.path))
        first.unlink()
        with self.assertRaisesRegex(ValueError, "gap"):
            list(segments.records(self.path))
        self.assertTrue(second.exists())

    def test_an_interrupted_seal_finishes_without_a_second_number(self):
        history(self.path, open_scan=False)
        os.link(self.path, segments.segment_path(self.path, 1))
        target, _ = seal(self.path)
        self.assertEqual(target, segments.segment_path(self.path, 1))
        self.assertEqual(segments.sealed(self.path), [target])
        self.assertEqual(self.rows()[1]["segment"], target.name)

    def test_the_chain_is_bounded(self):
        history(self.path, open_scan=False)
        with patch.object(segments, "SEGMENTS_MAX", 1):
            seal(self.path)
            with self.assertRaisesRegex(ValueError, "chain full"):
                seal(self.path)

    def test_collect_rotates_at_the_cap_and_resumes_after_it(self):
        # The first poll takes the baseline; the next ones find nothing newer.
        def reader(settings, method, params):
            if method == "getSlot": return 20
            if method == "getBlockTime": return 60
            return [{"signature": SIGNATURE, "slot": 10}]
        settings = {**SETTINGS, "samples_max": 3}
        with patch.object(segments, "SEGMENT_BYTES_MAX", 1):
            transactions.collect(settings, self.path, Stop(), reader)
        sealed = segments.sealed(self.path)
        self.assertGreaterEqual(len(sealed), 1, "a segment past the cap was sealed")
        with self.path.open("rb") as file:
            self.assertEqual(transactions.restore(file), SIGNATURE)
        kinds = [r["kind"] for r in segments.records(self.path)]
        self.assertEqual(kinds.count("baseline"), 1, "rotation never resets the baseline")
        self.assertEqual(kinds.count("continuation"), len(sealed))


if __name__ == "__main__": unittest.main()
