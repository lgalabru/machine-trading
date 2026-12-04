import tempfile
import threading
import unittest
from unittest.mock import patch
import pagination
import transactions
import swaps
from test_transactions import SETTINGS, OLDER
from test_swaps import fixture


def item(number):
    return {"signature": swaps.encode58(bytes([number]) * 64), "slot": number}


class PaginationTests(unittest.TestCase):
    def test_discovery_survives_restart_and_receipts_resume_oldest_first(self):
        pages = [[item(13), item(12)], [item(11), item(10)],
                 [item(9), {"signature": OLDER, "slot": 6}]]
        seen = []
        def reader(settings, method, params):
            if method == "getSignaturesForAddress":
                if len(pages) == 2:
                    self.assertEqual(params[1]["before"], item(12)["signature"])
                return pages.pop(0)
            seen.append(params[0])
            wire = fixture()
            wire["transaction"]["signatures"][0] = params[0]
            wire["slot"] = swaps.decode58(params[0], 64)[0]
            return wire
        with tempfile.TemporaryFile("w+b") as file, patch.object(transactions, "PAGE_SIZE", 2):
            self.assertEqual(transactions.poll(SETTINGS, OLDER, file, threading.Event(), reader), OLDER)
            self.assertEqual(seen, [])
            # No receipt coverage exists yet, even though discovery is durable.
            self.assertIsNone(transactions.restore(file))
            restored = pagination.restore(file, 1_000_000, 100_000)
            self.assertEqual(len(restored.pending), 4)
            self.assertFalse(restored.complete)
            cursor = transactions.poll(SETTINGS, OLDER, file, threading.Event(), reader, restored)
            self.assertEqual(cursor, item(13)["signature"])
            self.assertEqual(seen, [item(n)["signature"] for n in range(9, 14)])
            recovered = pagination.restore(file, 1_000_000, 100_000)
            self.assertIsNone(recovered.cursor)
            self.assertEqual(recovered.pending, [])

    def test_unverified_checkpoint_duplicate_and_capacity_are_rejected(self):
        state = pagination.Scan()
        state.apply({"kind": "scan_begin", "cursor": OLDER})
        state.apply({"kind": "scan_page", "items": [item(10)]})
        with self.assertRaises(ValueError):
            state.apply({"kind": "checkpoint", "through_signature": item(10)["signature"]})
        with self.assertRaises(ValueError):
            state.apply({"kind": "scan_page", "items": [item(10)]})
        with patch.object(pagination, "SIGNATURES_MAX", 1), self.assertRaises(ValueError):
            state.apply({"kind": "scan_page", "items": [item(9)]})
        self.assertEqual(state.pending, [item(10)])
        state.apply({"kind": "scan_ready"})
        with self.assertRaises(ValueError):
            state.apply({"kind": "scan_end"})

    def test_receipt_failure_does_not_repeat_discovery_after_restart(self):
        with tempfile.TemporaryFile("w+b") as file:
            def unavailable(settings, method, params):
                if method == "getSignaturesForAddress":
                    return [item(10), {"signature": OLDER, "slot": 6}]
                raise TimeoutError("offline")
            with self.assertRaises(transactions.ProgressError):
                transactions.poll(SETTINGS, OLDER, file, threading.Event(), unavailable)
            scan = pagination.restore(file, 1_000_000, 100_000)
            self.assertTrue(scan.complete)
            def receipt(settings, method, params):
                self.assertEqual(method, "getTransaction")
                wire = fixture()
                wire["transaction"]["signatures"][0] = params[0]
                return {**wire, "slot": 10}
            self.assertEqual(transactions.poll(SETTINGS, OLDER, file, threading.Event(), receipt, scan), item(10)["signature"])
