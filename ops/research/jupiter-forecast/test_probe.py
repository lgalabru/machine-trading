import io
import unittest
from unittest.mock import patch

import probe


class ProbeTests(unittest.TestCase):
    def test_rejects_oversized_response(self):
        with self.assertRaises(probe.ProbeError):
            probe.read_json(io.BytesIO(b" " * (probe.RESPONSE_BYTES_MAX + 1)))

    def test_rejects_transaction_submission(self):
        with self.assertRaises(AssertionError):
            probe.rpc("http://localhost", "sendTransaction", [])

    def test_discovery_does_not_trust_tradable_flag_alone(self):
        body = {"data": [{"markets": [{"provider": "bisonfi", "tradable": True}]}]}
        with (
            patch.object(probe, "request", return_value=(200, body)),
            self.assertRaises(probe.ProbeError),
        ):
            probe.discover()

    def test_rejects_wrong_token_program(self):
        values = [
            {"executable": True},
            {"owner": probe.ISSUER},
            {"owner": "unexpected"},
        ]
        with (
            patch.object(probe, "rpc", return_value={"value": values}),
            self.assertRaises(probe.ProbeError),
        ):
            probe.accounts("http://localhost", [{"outcomeMint": "synthetic"}])

    def test_quote_requires_positive_exact_output(self):
        for amount in [None, "0", "-1", "1.5", 10]:
            with (
                self.subTest(amount=amount),
                patch.object(probe.time, "sleep"),
                patch.object(
                    probe, "request", return_value=(200, {"outAmount": amount})
                ),
            ):
                self.assertEqual(
                    probe.quote({"outcomeMint": "synthetic"})["status"],
                    probe.QuoteStatus.NO_QUOTE,
                )

    def test_quote_failure_is_not_liquidity(self):
        with (
            patch.object(probe.time, "sleep"),
            patch.object(
                probe, "request", return_value=(400, {"error": "Failed to get quotes"})
            ),
        ):
            self.assertEqual(
                probe.quote({"outcomeMint": "synthetic"})["status"],
                probe.QuoteStatus.HTTP_ERROR,
            )


if __name__ == "__main__":
    unittest.main()
