import asyncio
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from unittest.mock import AsyncMock
from grading_state import execute, validate_budget


class GradingStateTests(unittest.IsolatedAsyncioTestCase):
    async def test_timeout_and_cancellation_are_distinct_and_never_scores(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for error, status in ((TimeoutError(), 'timed_out'),
                                  (asyncio.CancelledError(), 'interrupted'),
                                  (RuntimeError(), 'failed')):
                with self.assertRaises(type(error)):
                    await execute(root, 10, AsyncMock(side_effect=error))
                self.assertEqual(json.loads((root / 'grading-state.json').read_text())['status'], status)
            self.assertEqual(await execute(root, 10, AsyncMock(return_value='score')), 'score')
            self.assertEqual(json.loads((root / 'grading-state.json').read_text())['status'], 'complete')

    def test_outer_deadline_cannot_mask_longer_execution_budget(self):
        verifier = SimpleNamespace(import_path='recovery_verifier:RecoveryVerifier',
            kwargs={'execution_timeout_sec': 43200}, override_timeout_sec=None,
            max_timeout_sec=None)
        config = SimpleNamespace(verifier=verifier, verifier_timeout_multiplier=2,
                                 timeout_multiplier=1)
        with self.assertRaisesRegex(ValueError, 'cleanup'):
            validate_budget(config, 21600)
        config.verifier_timeout_multiplier = 3
        validate_budget(config, 21600)
        verifier.max_timeout_sec = 43200
        with self.assertRaisesRegex(ValueError, 'cleanup'):
            validate_budget(config, 21600)

if __name__ == "__main__":
    unittest.main()
