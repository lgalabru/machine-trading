"""Recovery preserves the task definition except its declared worker counts."""
import asyncio
import logging
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, MagicMock, patch
sys.path.insert(0, str(Path(__file__).resolve().parent))
from recovery_verifier import RecoveryVerifier, Verifier, DockerEnvironment, parallel_script


class RecoveryTests(unittest.IsolatedAsyncioTestCase):
    def test_published_scripts_change_only_worker_arguments(self):
        root = Path(__file__).resolve().parents[1] / 'tasks'
        scripts = list(root.glob('*/tests/test.sh'))
        self.assertEqual(len(scripts), 7)
        for path in scripts:
            original = path.read_text()
            updated = parallel_script(original, 12)
            self.assertEqual(updated.replace('--anchor-jobs 12', '--anchor-jobs 4')
                .replace('--jobs 12', '--jobs 4'), original)
        for invalid in ('mtx grade --jobs 4', 'mtx grade --jobs 8 --anchor-jobs 4',
                        'mtx grade --jobs 4 --jobs 4 --anchor-jobs 4'):
            with self.assertRaises(ValueError):
                parallel_script(invalid, 12)

    async def test_wrong_environment_and_resource_budget_fail_before_installation(self):
        with tempfile.TemporaryDirectory() as temporary:
            environment = MagicMock(spec=DockerEnvironment)
            environment.exec = AsyncMock()
            task = SimpleNamespace(config=SimpleNamespace(verifier=SimpleNamespace(timeout_sec=14400)))
            with patch('recovery_verifier.executable_digest', return_value='a' * 64):
                verifier = RecoveryVerifier(task=task, trial_paths=None, environment=environment,
                    grader_path=Path(temporary) / 'grader', grader_sha256='a' * 64,
                    grader_revision='b' * 40, workers=12, execution_timeout_sec=43200)
            environment.session_id = 'synthetic__agent__trial'
            with self.assertRaisesRegex(ValueError, 'agent environment'):
                await verifier.prepare()
            environment.exec.assert_not_called()
            environment.session_id = 'synthetic__verifier__trial'
            with patch('recovery_verifier.docker', return_value='[{"HostConfig":{"NanoCpus":4000000000,"Memory":34359738368}}]'):
                with self.assertRaisesRegex(ValueError, 'CPU allocation'):
                    await verifier.prepare()
            environment.exec.assert_not_called()

    async def test_explicit_recovery_budget_is_used_and_audited(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            task = SimpleNamespace(config=SimpleNamespace(verifier=SimpleNamespace(timeout_sec=21600)))
            with patch('recovery_verifier.executable_digest', return_value='a' * 64):
                verifier = RecoveryVerifier(task=task, trial_paths=SimpleNamespace(verifier_dir=root),
                    environment=MagicMock(), logger=logging.getLogger('test'), grader_path=root / 'grader',
                    grader_sha256='a' * 64, grader_revision='b' * 40, workers=12,
                    execution_timeout_sec=43200)
            verifier.prepare = AsyncMock(return_value={'workers': 12, 'execution_timeout_sec': 43200})
            original_timeout = asyncio.timeout
            with patch('recovery_verifier.asyncio.timeout', wraps=original_timeout) as timeout:
                with patch.object(Verifier, 'verify', AsyncMock(return_value='scored')):
                    self.assertEqual(await verifier.verify(), 'scored')
                timeout.assert_called_once_with(43200)
            self.assertTrue((root / 'grader-override.json').exists())
            with patch.object(Verifier, 'verify', AsyncMock(side_effect=RuntimeError('grade failed'))):
                with self.assertRaisesRegex(RuntimeError, 'grade failed'):
                    await verifier.verify()
            self.assertTrue((root / 'grader-override.json').exists())

if __name__ == '__main__':
    unittest.main()
