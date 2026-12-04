import copy
import struct
import unittest
import swaps

POOL = swaps.encode58(bytes([3]) * 32)
SIGNER = swaps.encode58(bytes([4]) * 32)
SIGNATURE = swaps.encode58(bytes([5]) * 64)


def fixture():
    data = bytearray(swaps.EVENT_BYTES)
    data[:8] = swaps.SWAP_EVENT
    data[8:40] = bytes([3]) * 32
    struct.pack_into("<6Q", data, 140, 100, 95, 90, 1000, 500, 600)
    ix = {"programIdIndex": 1, "data": swaps.encode58(swaps.EVENT_CPI + data)}
    return {"version": 0, "transaction": {"signatures": [SIGNATURE], "message": {
        "accountKeys": [SIGNER, swaps.PROGRAM], "header": {"numRequiredSignatures": 1}}},
        "meta": {"err": None, "innerInstructions": [{"index": 0, "instructions": [ix]}]}}


class SwapTests(unittest.TestCase):
    def test_exact_amounts_and_own_trades(self):
        external = swaps.transaction(fixture(), SIGNATURE, POOL, [])
        self.assertEqual(external[0]["input_units"], "100")
        self.assertEqual(external[0]["output_units"], "90")
        self.assertFalse(external[0]["operator_trade"])
        self.assertTrue(swaps.transaction(fixture(), SIGNATURE, POOL, [SIGNER])[0]["operator_trade"])

    def test_failed_foreign_and_missing_evidence(self):
        wire = fixture(); wire["meta"]["err"] = {"InstructionError": [0, "failed"]}
        self.assertEqual(swaps.transaction(wire, SIGNATURE, POOL, []), [])
        wire = fixture(); wire["transaction"]["message"]["accountKeys"][1] = SIGNER
        self.assertEqual(swaps.transaction(wire, SIGNATURE, POOL, []), [])
        wire = fixture(); wire["meta"]["innerInstructions"] = None
        with self.assertRaises(ValueError): swaps.transaction(wire, SIGNATURE, POOL, [])
        with self.assertRaises(ValueError): swaps.transaction(fixture(), swaps.encode58(bytes([7])*64), POOL, [])

    def test_layout_and_instruction_bounds(self):
        wire = fixture(); ix = wire["meta"]["innerInstructions"][0]["instructions"][0]
        ix["data"] = swaps.encode58(swaps.decode58(ix["data"]) + b"\0")
        with self.assertRaises(ValueError): swaps.transaction(wire, SIGNATURE, POOL, [])
        wire = fixture(); wire["meta"]["innerInstructions"][0]["instructions"] *= swaps.INSTRUCTIONS_MAX + 1
        with self.assertRaises(ValueError): swaps.transaction(wire, SIGNATURE, POOL, [])

    def test_v1_requires_resource_config_and_forbids_lookups(self):
        wire = fixture(); wire["version"] = 1
        with self.assertRaises(ValueError): swaps.transaction(wire, SIGNATURE, POOL, [])
        wire["transaction"]["message"]["transactionConfig"] = {"computeUnitLimit": 30000}
        self.assertEqual(len(swaps.transaction(wire, SIGNATURE, POOL, [])), 1)
        wire["transaction"]["message"]["addressTableLookups"] = []
        with self.assertRaises(ValueError): swaps.transaction(wire, SIGNATURE, POOL, [])

    def test_malformed_rpc_shapes_are_rejected(self):
        for version in (True, False, 1.0, None, 2):
            wire = fixture()
            wire["version"] = version
            with self.subTest(version=version), self.assertRaises(ValueError):
                swaps.transaction(wire, SIGNATURE, POOL, [])
        for key in ("message",):
            wire = fixture()
            wire["transaction"][key] = None
            with self.assertRaises(ValueError):
                swaps.transaction(wire, SIGNATURE, POOL, [])
        for groups in ([None], [{"instructions": [None]}]):
            wire = fixture()
            wire["meta"]["innerInstructions"] = groups
            with self.assertRaises(ValueError):
                swaps.transaction(wire, SIGNATURE, POOL, [])

    def test_transfer_fee_cannot_increase_output(self):
        wire = fixture()
        instruction = wire["meta"]["innerInstructions"][0]["instructions"][0]
        data = bytearray(swaps.decode58(instruction["data"]))
        struct.pack_into("<Q", data, 8 + 140 + 16, 96)
        instruction["data"] = swaps.encode58(bytes(data))
        with self.assertRaises(ValueError):
            swaps.transaction(wire, SIGNATURE, POOL, [])

    def test_lookup_program_resolution(self):
        wire = fixture(); wire["transaction"]["message"]["accountKeys"].pop()
        wire["meta"]["loadedAddresses"] = {"writable": [], "readonly": [swaps.PROGRAM]}
        self.assertEqual(len(swaps.transaction(wire, SIGNATURE, POOL, [])), 1)


if __name__ == "__main__": unittest.main()
