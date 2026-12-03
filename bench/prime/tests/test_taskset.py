"""Validate the actual published task boundary without provisioning compute."""

import unittest

from machine_trading import MachineTradingConfig, MachineTradingTaskset
from pydantic import ValidationError


class TasksetTests(unittest.TestCase):
    def test_cannot_disable_verification_boundaries(self) -> None:
        for field in (
            "ignore_timeouts",
            "ignore_separate_verifier",
            "ignore_dockerfile",
        ):
            with self.subTest(field=field), self.assertRaises(ValidationError):
                MachineTradingConfig.model_validate({field: True})
        with self.assertRaises(ValidationError):
            MachineTradingConfig(dataset="solana-foundation/machine-trading@latest")

    def test_published_pilot_keeps_verifier_separate(self) -> None:
        config = MachineTradingConfig(tasks=["flash-crash-spcx"])
        tasks = list(MachineTradingTaskset(config).load())
        self.assertEqual(len(tasks), 1)
        data = tasks[0].data
        self.assertEqual(data.name, "solana-foundation/flash-crash-spcx")
        self.assertEqual(data.scoring.mode, "isolated")
        self.assertIsNotNone(data.verifier)
        self.assertEqual(data.verifier.network.allow, [])
        self.assertIn("@sha256:", data.image)
        self.assertIn("@sha256:", data.verifier_image)
        self.assertNotEqual(data.image, data.verifier_image)
        self.assertEqual(data.agent_user, "agent")
        self.assertEqual(data.timeout.agent, 3600)
        self.assertEqual(data.timeout.scoring, 14400)
        self.assertEqual(data.verifier_env, {"MTX_EVAL_SEED": "${MTX_EVAL_SEED:-}"})
        self.assertNotIn("MTX_EVAL_SEED", data.env)
        self.assertEqual([artifact.source for artifact in data.artifacts], ["/app/bot"])
        self.assertEqual(data.artifacts[0].exclude, ["target"])


if __name__ == "__main__":
    unittest.main()
