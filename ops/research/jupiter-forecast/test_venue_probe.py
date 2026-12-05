import base64
import unittest
from unittest.mock import patch

import venue_probe
from probe import ProbeError


class VenueProbeTests(unittest.TestCase):
    def pool(self, mint, version=3):
        data = bytearray(248)
        data[:8] = b"POOLSTAT"
        data[8:16] = version.to_bytes(8, "little")
        data[184:216] = venue_probe.public_key_bytes(mint)
        return {
            "pubkey": "synthetic-pool",
            "account": {
                "owner": venue_probe.BISONFI,
                "data": [base64.b64encode(data).decode(), "base64"],
            },
        }

    def test_matches_mint_bytes_instead_of_names(self):
        mint = "11111111111111111111111111111111"
        result = {"context": {"slot": 42}, "value": [self.pool(mint)]}
        with patch.object(venue_probe, "rpc", return_value=result):
            report = venue_probe.matching_pools("unused", [{"outcomeMint": mint}])
        self.assertEqual(report["matching_pools"], ["synthetic-pool"])
        self.assertEqual(report["recognized_v3_pools"], 1)

    def test_unknown_layout_is_not_a_verified_pool(self):
        mint = "11111111111111111111111111111111"
        result = {"context": {"slot": 42}, "value": [self.pool(mint, version=4)]}
        with patch.object(venue_probe, "rpc", return_value=result):
            report = venue_probe.matching_pools("unused", [{"outcomeMint": mint}])
        self.assertEqual(report["matching_pools"], [])
        self.assertEqual(report["recognized_v3_pools"], 0)

    def test_bad_owner_and_oversized_inventory_fail(self):
        mint = "11111111111111111111111111111111"
        pool = self.pool(mint)
        pool["account"]["owner"] = "wrong"
        for entries in [[pool], [pool] * (venue_probe.POOL_ACCOUNTS_MAX + 1)]:
            with (
                patch.object(venue_probe, "rpc", return_value={"value": entries}),
                self.assertRaises(ProbeError),
            ):
                venue_probe.matching_pools("unused", [{"outcomeMint": mint}])

    def test_malformed_public_keys_fail(self):
        for value in ["0" * 32, "1" * 33, "1", None]:
            with self.assertRaises(ProbeError):
                venue_probe.public_key_bytes(value)


if __name__ == "__main__":
    unittest.main()
