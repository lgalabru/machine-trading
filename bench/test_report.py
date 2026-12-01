"""Boundary tests for the batch report: python3 -I bench/test_report.py."""
import importlib.util
import pathlib
import unittest

spec = importlib.util.spec_from_file_location("report", pathlib.Path(__file__).with_name("report.py"))
report = importlib.util.module_from_spec(spec)
spec.loader.exec_module(report)


class HeadlineScores(unittest.TestCase):
    def test_clamps_only_after_averaging_runs(self):
        self.assertAlmostEqual(report.score_of([{"raw": -1.0}, {"raw": 0.6}]), 0.0)
        self.assertAlmostEqual(report.raw_of([{"raw": -1.0}, {"raw": 0.6}]), -0.2)

    def test_rejects_legacy_and_diagnostic_reports(self):
        for value in ({"headline": "v2", "v2": {"raw": 0.5}},
                      {"headline": "diagnostic", "scoring": {"raw": 0.5}}):
            with self.assertRaisesRegex(ValueError, "unsupported scoring"):
                report.current_run(value)

    def test_requires_finite_raw_and_preserves_identity(self):
        value = {"headline": "headline", "scoring": {"raw": 0.7}, "scenarios": [{}],
                 "versions": {"task_fingerprint": "task", "scoring_hash": "scorer"}}
        self.assertEqual(report.current_run(value)["identity"], ("task", "scorer"))
        for raw in (None, True, float("nan"), float("inf")):
            value["scoring"]["raw"] = raw
            with self.assertRaisesRegex(ValueError, "finite raw"):
                report.current_run(value)


if __name__ == "__main__":
    unittest.main()
