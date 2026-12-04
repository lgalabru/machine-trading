import io
import json
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch
import swaps
import transactions
from test_swaps import fixture, POOL, SIGNATURE

OLDER = swaps.encode58(bytes([6]) * 64)
SETTINGS = {"rpc_url": "http://localhost:8899", "pool": POOL, "excluded_signers": [], "interval_seconds": 60, "samples_max": 1}


class TransactionTests(unittest.TestCase):
    def test_rpc_pacing_is_bounded(self):
        for value in [200, 1000, 10_000]:
            self.assertEqual(transactions.config({**SETTINGS, "rpc_interval_ms": value})["rpc_interval_ms"], value)
        for value in [True, 0, 199, 10_001]:
            with self.assertRaises(ValueError): transactions.config({**SETTINGS, "rpc_interval_ms": value})

    def test_idle_coverage_requires_a_finished_scan(self):
        import pagination
        scan = pagination.Scan()
        with tempfile.TemporaryFile("w+b") as file:
            marker = {"slot": 20, "timestamp_ms": 60_000}
            transactions.poll(SETTINGS, OLDER, file, threading.Event(), lambda *args: [{"signature": OLDER, "slot":9}], scan, marker)
            file.seek(0)
            rows = [json.loads(line) for line in file]
            self.assertEqual(rows[-2], {"kind":"coverage", "through_signature":OLDER, "through_slot":20, "timestamp_ms":60_000})
            self.assertEqual(rows[-3]["kind"], "scan_end")

    def test_baseline_does_not_claim_backfill(self):
        with tempfile.TemporaryFile("w+b") as file:
            cursor = transactions.poll(SETTINGS, None, file, threading.Event(), lambda *args: [{"signature": SIGNATURE, "slot": 10}])
            self.assertEqual(cursor, SIGNATURE)
            self.assertEqual(transactions.restore(file), SIGNATURE)
            file.seek(0); self.assertEqual(json.loads(file.readline())["kind"], "baseline")

    def test_exact_finalized_receipt_and_checkpoint(self):
        calls = []
        def reader(settings, method, params):
            calls.append((method, params))
            if method == "getSignaturesForAddress": return [{"signature": SIGNATURE, "slot": 10}, {"signature": OLDER, "slot": 9}]
            return {**fixture(), "slot": 10}
        with tempfile.TemporaryFile("w+b") as file:
            self.assertEqual(transactions.poll(SETTINGS, OLDER, file, threading.Event(), reader), SIGNATURE)
            file.seek(0); rows = [json.loads(line) for line in file]
            self.assertEqual([row["kind"] for row in rows], ["scan_begin", "scan_page", "scan_ready", "transaction", "checkpoint", "scan_end", "poll"])
            self.assertEqual(rows[3]["events"][0]["input_units"], "100")
            self.assertEqual(transactions.restore(file), SIGNATURE)
        self.assertTrue(all(params[1]["commitment"] == "finalized" for _, params in calls))

    def test_missing_history_does_not_advance(self):
        with self.assertRaises(ValueError):
            transactions.signatures(SETTINGS, OLDER, lambda *args: [{"signature": SIGNATURE, "slot": 10}])
        with tempfile.TemporaryFile("w+b") as file:
            def reader(settings, method, params):
                if method == "getSignaturesForAddress": return [{"signature": SIGNATURE, "slot": 10}, {"signature": OLDER, "slot": 9}]
                return None
            with self.assertRaises(ValueError): transactions.poll(SETTINGS, OLDER, file, threading.Event(), reader)
            self.assertIsNone(transactions.restore(file))

    def test_idle_poll_is_visible_without_advancing_cursor(self):
        with tempfile.TemporaryFile("w+b") as file:
            reader = lambda *args: [{"signature": OLDER, "slot": 9}]
            self.assertEqual(transactions.poll(SETTINGS, OLDER, file, threading.Event(), reader), OLDER)
            file.seek(0)
            row = [json.loads(line) for line in file.readlines()][-1]
            self.assertEqual(row["kind"], "poll")
            self.assertEqual(row["through_signature"], OLDER)
            self.assertIsNone(transactions.restore(file))

    def test_unordered_history_and_malformed_archive_are_rejected(self):
        reader = lambda *args: [{"signature": SIGNATURE, "slot": 9}, {"signature": OLDER, "slot": 10}]
        with self.assertRaises(ValueError):
            transactions.signatures(SETTINGS, OLDER, reader)
        with tempfile.TemporaryFile("w+b") as file:
            file.write(b"null\n")
            with self.assertRaises(ValueError):
                transactions.restore(file)

    def test_partial_failure_resumes_after_durable_prefix(self):
        newest = swaps.encode58(bytes([7]) * 64)
        def reader(settings, method, params):
            if method == "getSignaturesForAddress":
                return [{"signature": newest, "slot": 11}, {"signature": SIGNATURE, "slot": 10}, {"signature": OLDER, "slot": 9}]
            if params[0] == newest: raise TimeoutError("provider unavailable")
            return {**fixture(), "slot": 10}
        with tempfile.TemporaryFile("w+b") as file:
            with self.assertRaises(transactions.ProgressError) as raised:
                transactions.poll(SETTINGS, OLDER, file, threading.Event(), reader)
            self.assertEqual(raised.exception.cursor, SIGNATURE)
            self.assertEqual(transactions.restore(file), SIGNATURE)
            self.assertIsInstance(raised.exception.error, TimeoutError)

    def test_rpc_pacing_is_bounded(self):
        with patch.object(transactions, "_rpc_started", 10.0), \
             patch("transactions.time.monotonic", return_value=10.25), \
             patch("transactions.time.sleep") as sleep, \
             patch("transactions.urllib.request.urlopen", side_effect=OSError("offline")):
            with self.assertRaises(OSError): transactions.rpc(SETTINGS, "getSlot", [])
            sleep.assert_called_once_with(0.75)

    def test_failures_back_off_with_a_fixed_ceiling(self):
        self.assertEqual([transactions.retry_interval(60, n) for n in range(5)], [60, 60, 120, 240, 300])
        self.assertEqual(transactions.retry_interval(600, 4), 600)
        with self.assertRaises(ValueError): transactions.retry_interval(60, 5)

    def test_outage_backlog_is_batched_without_skipping_the_saved_cursor(self):
        page = [{"signature": swaps.encode58(n.to_bytes(8, "big") * 8), "slot": 3000 - n}
                for n in range(1, transactions.PAGE_SIZE + 1)]
        calls = []
        def reader(settings, method, params):
            calls.append(params[1])
            if len(calls) == 1: return page
            return [{"signature": OLDER, "slot": 1999}]
        pending = transactions.signatures(SETTINGS, OLDER, reader)
        self.assertEqual(len(pending), 1000)
        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[1]["before"], page[-1]["signature"])
        self.assertEqual(calls[0]["limit"], 1000)

    def test_backlog_bound_and_missing_cursor_never_skip_history(self):
        calls = []
        def reader(settings, method, params):
            start = len(calls) * transactions.PAGE_SIZE + 1
            calls.append(params)
            return [{"signature": swaps.encode58(n.to_bytes(8, "big") * 8), "slot": 3000 - n}
                    for n in range(start, start + transactions.PAGE_SIZE)]
        with self.assertRaisesRegex(ValueError, "backlog exceeds"):
            transactions.signatures(SETTINGS, OLDER, reader)
        self.assertEqual(len(calls), transactions.PAGES_MAX)

    def test_archive_failures_are_fatal_and_manifest_bound(self):
        with patch("accounts.write_record", side_effect=OSError("disk full")):
            with self.assertRaises(transactions.ArchiveError): transactions.write(None, {})
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "transactions.jsonl"
            reader = lambda *args: [{"signature": SIGNATURE, "slot": 10}]
            transactions.collect(SETTINGS, path, threading.Event(), reader)
            settings = {**SETTINGS, "pool": swaps.encode58(bytes([9])*32)}
            with self.assertRaises(ValueError): transactions.collect(settings, path, threading.Event(), reader)


if __name__ == "__main__": unittest.main()
