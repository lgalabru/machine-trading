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
            self.assertEqual([row["kind"] for row in rows], ["transaction", "checkpoint"])
            self.assertEqual(rows[0]["events"][0]["input_units"], "100")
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
            row = json.loads(file.readline())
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
