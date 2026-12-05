import json
import tempfile
import threading
import unittest
from unittest.mock import patch
import backfill
import transactions
import swaps
from test_transactions import SETTINGS


def page(indices):
    return [{"signature": swaps.encode58(bytes([i])*64), "slot": i,
             "blockTime": i*60} for i in indices]


class BackfillTests(unittest.TestCase):
    def test_restart_discovery_never_claims_receipt_coverage(self):
        settings = {**SETTINGS, "history_start_ms": 3*60_000}
        requests = []
        def reader(_, method, params):
            self.assertEqual(method, "getSignaturesForAddress")
            options = params[1]
            self.assertEqual(options["commitment"], "finalized")
            requests.append(options)
            return [page([10,9,8]), page([7,6,5]), page([4,3,2])][len(requests)-1]
        with tempfile.TemporaryFile("w+b") as file, patch("backfill.PAGE_SIZE", 3):
            first = transactions.poll(settings, None, file, threading.Event(), reader)
            self.assertIsNone(first)
            file.seek(0)
            records = [json.loads(line) for line in file]
            self.assertEqual([row["kind"] for row in records], ["history_page"]*2)
            self.assertIsNone(transactions.restore(file))
            cursor = transactions.poll(settings, None, file, threading.Event(), reader)
            self.assertEqual(cursor, page([3])[0]["signature"])
            self.assertEqual(requests[-1]["before"], page([5])[0]["signature"])
            self.assertEqual(transactions.restore(file), cursor)
            file.seek(0)
            self.assertFalse(any(json.loads(line)["kind"] == "coverage" for line in file))

    def test_missing_time_pruned_history_and_bad_order_do_not_make_a_baseline(self):
        missing_time = page([4]); missing_time[0]["blockTime"] = None
        cases = [[], page([4,5]), missing_time, page([4,4]), page([4])]
        for values in cases:
            with self.subTest(values=values), tempfile.TemporaryFile("w+b") as file:
                with self.assertRaises(ValueError):
                    backfill.baseline({**SETTINGS,"history_start_ms":60_000}, file,
                                      lambda *_:values, transactions.write)
                self.assertIsNone(transactions.restore(file))

    def test_rpc_failure_preserves_discovery_cursor(self):
        with tempfile.TemporaryFile("w+b") as file, patch("backfill.PAGE_SIZE", 3):
            def reader(_, method, params):
                if "before" in params[1]: raise TimeoutError("synthetic timeout")
                return page([10,9,8])
            settings={**SETTINGS,"history_start_ms":60_000}
            with self.assertRaises(TimeoutError):
                backfill.baseline(settings,file,reader,transactions.write)
            self.assertEqual(backfill.restore(file,60_000), (1,page([8])[0]["signature"],8))
            with self.assertRaises(ValueError): backfill.restore(file,120_000)

    def test_discovery_capacity_is_finite(self):
        with tempfile.TemporaryFile("w+b") as file, patch("backfill.PAGE_SIZE", 3), patch("backfill.PAGES_MAX", 1):
            with self.assertRaises(ValueError):
                backfill.baseline({**SETTINGS,"history_start_ms":60_000},file,
                                  lambda *_:page([10,9,8]), transactions.write)
            self.assertIsNone(transactions.restore(file))

    def test_configuration_refuses_future_and_boolean_starts(self):
        for value in [True,0,2**63]:
            with self.assertRaises(ValueError): transactions.config({**SETTINGS,"history_start_ms":value})

    def test_corrupt_checkpoint_is_an_explicit_error(self):
        with tempfile.TemporaryFile("w+b") as file:
            file.write(b"[]\n")
            with self.assertRaisesRegex(ValueError, "bootstrap record"):
                backfill.restore(file, 60_000)
