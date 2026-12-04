import io
import json
import signal
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import accounts


def settings():
    return accounts.config({"rpc_url": "http://localhost:8899/private-secret",
                            "accounts": ["11111111111111111111111111111111"],
                            "interval_seconds": 60, "samples_max": 2})


class Stop:
    def is_set(self):
        return False

    def wait(self, _seconds):
        return False


class ObserverTests(unittest.TestCase):
    def test_deadline_interrupts_response_and_restores_alarm(self):
        previous = signal.getsignal(signal.SIGALRM)
        class Slow(io.BytesIO):
            def read(self, _limit):
                signal.raise_signal(signal.SIGALRM)
        with self.assertRaises(TimeoutError):
            accounts.sample(settings(), 1, lambda *_, **__: Slow())
        self.assertEqual(signal.getsignal(signal.SIGALRM), previous)
        self.assertEqual(signal.getitimer(signal.ITIMER_REAL), (0.0, 0.0))

    def test_configuration_bounds_and_address_lengths(self):
        good = settings()
        for changes in [{"accounts": []}, {"accounts": good["accounts"] * 2},
                        {"accounts": ["1" * 33]}, {"interval_seconds": True},
                        {"interval_seconds": 29}, {"samples_max": accounts.SAMPLES_MAX + 1}]:
            with self.assertRaises(ValueError):
                accounts.config(good | changes)

    def test_only_finalized_batched_read_is_requested(self):
        def opener(request, timeout):
            body = json.loads(request.data)
            self.assertEqual(body["method"], "getMultipleAccounts")
            self.assertEqual(body["params"][1]["commitment"], "finalized")
            self.assertEqual(timeout, 10)
            return io.BytesIO(json.dumps({"id": 1, "result": {"context": {"slot": 10}, "value": [None]}}).encode())
        result = accounts.sample(settings(), 1, opener)
        self.assertEqual(result, {"kind": "snapshot", "slot": 10, "accounts": [None]})

    def test_bad_responses_and_account_data_are_rejected(self):
        for response in [{"id": 2}, {"id": 1, "error": {"message": "secret"}},
                         {"id": True, "result": {"context": {"slot": 10}, "value": [None]}},
                         {"id": 1, "result": {"context": {"slot": 0}, "value": [None]}},
                         {"id": 1, "result": {"context": {"slot": 1}, "value": []}}]:
            with self.assertRaises(ValueError):
                accounts.sample(settings(), 1, lambda *_, **__: io.BytesIO(json.dumps(response).encode()))
        with patch.object(accounts, "RESPONSE_BYTES_MAX", 10):
            with self.assertRaises(ValueError):
                accounts.sample(settings(), 1, lambda *_, **__: io.BytesIO(b"x" * 11))
        good = {"owner": settings()["accounts"][0], "lamports": 0, "executable": False, "data": ["", "base64"]}
        accounts.validate_account(good)
        for change in [{"data": ["!!!!", "base64"]}, {"data": ["", "jsonParsed"]},
                       {"owner": "bad"}, {"lamports": -1}, {"executable": 0}, {"space": float("inf")}]:
            with self.assertRaises(ValueError):
                accounts.validate_account(good | change)

    def test_archive_lock_resume_binding_truncation_and_quota(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory, "observations.jsonl")
            with accounts.archive(path, settings()) as file:
                accounts.write_record(file, {"kind": "snapshot", "slot": 1})
                with self.assertRaises(BlockingIOError):
                    with accounts.archive(path, settings()):
                        self.fail("second writer acquired lock")
                with patch.object(accounts, "ARCHIVE_BYTES_MAX", path.stat().st_size):
                    with self.assertRaises(ValueError):
                        accounts.write_record(file, {"kind": "snapshot", "slot": 2})
            with accounts.archive(path, settings()):
                pass
            with self.assertRaises(ValueError):
                with accounts.archive(path, settings() | {"interval_seconds": 120}):
                    self.fail("changed configuration accepted")
            with path.open("ab") as file:
                file.write(b"{")
            with self.assertRaises(ValueError):
                with accounts.archive(path, settings()):
                    self.fail("truncated archive accepted")

    def test_failures_are_gaps_and_do_not_leak_endpoint_credentials(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory, "observations.jsonl")
            def reader(_settings, index):
                if index == 1:
                    raise OSError("private-secret")
                return {"kind": "snapshot", "slot": 20, "accounts": [None]}
            counts = accounts.collect(settings(), path, Stop(), reader)
            self.assertEqual(counts, {"snapshots": 1, "unavailable": 1})
            text = path.read_text()
            self.assertNotIn("private-secret", text)
            records = [json.loads(line) for line in text.splitlines()]
            self.assertEqual([record["kind"] for record in records], ["manifest", "unavailable", "snapshot"])
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)


if __name__ == "__main__":
    unittest.main()
