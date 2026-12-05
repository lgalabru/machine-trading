"""Admission must bind the exact simulation to one send, including failure paths."""

import base64
import copy
import tempfile
import unittest
from pathlib import Path

from execute import Admission, read_plan, write_result


class Transport:
    def __init__(self, url):
        self.sent = []
        self.response = {"value": {"err": None, "accounts": [{"balance": 5}, None]}}
        self.reads = []

    def rpc(self, method, params):
        if method == "simulateTransaction":
            return copy.deepcopy(self.response)
        if method == "sendTransaction":
            self.sent.append(params[0])
            return "signature"
        raise AssertionError("unexpected transport call")

    def account(self, address):
        self.reads.append(address)
        return {"balance": 0}


class Harness(Admission, Transport):
    def frame(self, action, observed=None):
        if any(value is None for value in observed):
            raise ValueError("missing transaction account")
        return {"action": action, "observed": observed}

    def audit(self, frames):
        if self.reject:
            raise ValueError("mandate violated")
        self.audit_count += 1


class AdmissionTests(unittest.TestCase):
    def setUp(self):
        try:
            from solders.hash import Hash
            from solders.instruction import Instruction
            from solders.keypair import Keypair
            from solders.message import Message
            from solders.transaction import Transaction
        except ImportError:
            self.skipTest("run with uv --with solders==0.29.0")
        key = Keypair.from_seed(bytes(32))
        other = Keypair.from_seed(bytes([1]) * 32)
        transaction = Transaction(
            [key],
            Message([Instruction(key.pubkey(), b"", [])], key.pubkey()),
            Hash.default(),
        )
        self.encoded = base64.b64encode(bytes(transaction)).decode()
        self.harness = Harness(
            "unused",
            {},
            "unused",
            {},
            "pool",
            {},
            [str(key.pubkey()), str(other.pubkey())],
            ["cash", "no"],
        )
        self.harness.action = "buy_yes"
        self.harness.reject = False
        self.harness.audit_count = 0

    def simulate(self):
        return self.harness.rpc("simulateTransaction", [self.encoded, {}])

    def test_admission_is_single_use_and_bound_to_exact_transaction(self):
        self.simulate()
        self.assertEqual(self.harness.audit_count, 1)
        with self.assertRaises(ValueError):
            self.harness.rpc("sendTransaction", ["different transaction"])
        self.assertEqual(self.harness.sent, [])
        self.harness.rpc("sendTransaction", [self.encoded])
        with self.assertRaises(ValueError):
            self.harness.rpc("sendTransaction", [self.encoded])
        self.assertEqual(self.harness.sent, [self.encoded])

    def test_rejection_never_reaches_send(self):
        self.harness.reject = True
        with self.assertRaisesRegex(ValueError, "mandate violated"):
            self.simulate()
        with self.assertRaises(ValueError):
            self.harness.rpc("sendTransaction", [self.encoded])
        self.assertEqual(self.harness.sent, [])

    def test_only_accounts_absent_from_transaction_can_use_prior_state(self):
        self.simulate()
        self.assertEqual(self.harness.reads, [self.harness.addresses[1]])
        self.harness.response["value"]["accounts"][0] = None
        with self.assertRaisesRegex(ValueError, "missing transaction account"):
            self.simulate()
        with self.assertRaises(ValueError):
            self.harness.rpc("sendTransaction", [self.encoded])
        self.assertEqual(self.harness.sent, [])

    def test_failed_simulation_revokes_previous_admission(self):
        self.simulate()
        self.harness.response["value"]["err"] = "minimum output"
        self.simulate()
        with self.assertRaises(ValueError):
            self.harness.rpc("sendTransaction", [self.encoded])
        self.assertEqual(self.harness.sent, [])


class PlanReadTests(unittest.TestCase):
    def test_large_plan_is_refused_before_parsing(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "plan.json"
            with path.open("wb") as file:
                file.truncate(4 * 1024 * 1024 + 1)
            with self.assertRaisesRegex(ValueError, "exceeds"):
                read_plan(path)


class PublicationTests(unittest.TestCase):
    def test_atomic_publication_never_replaces_an_existing_result(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "result.json"
            write_result(path, {"complete": True})
            original = path.read_bytes()
            with self.assertRaises(FileExistsError):
                write_result(path, {"complete": False})
            self.assertEqual(path.read_bytes(), original)
            self.assertEqual(list(Path(directory).iterdir()), [path])


if __name__ == "__main__":
    unittest.main()
