"""Exercise Harbor's custom-verifier boundary without model or Docker calls."""
import asyncio
import hashlib
import json
import logging
from pathlib import Path
import sys
import tempfile
import tomllib
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, MagicMock, patch
sys.path.insert(0, str(Path(__file__).resolve().parent))
from mtx_verifier import CachedVerifier, DockerEnvironment, Verifier
from verifier_cache import EVIDENCE
from pinned_grader_verifier import PinnedGraderVerifier, executable_digest


class AdapterTests(unittest.IsolatedAsyncioTestCase):
    async def test_cold_and_warm_trials_keep_evidence_and_native_anchors_bypass(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            seed = "synthetic-adapter-seed"
            seed_digest = hashlib.sha256(seed.encode()).hexdigest()
            cache_root = root / "cache"
            flags = []

            async def execute(command, **kwargs):
                if command == "cat /tests/test.sh":
                    stdout = "mtx grade --reference /opt/mtx/anchors/test --informed /opt/mtx/anchors/test-informed"
                elif command.startswith("sha256sum"):
                    stdout = "synthetic-test-digest /tests/test.sh\n/usr/local/bin/mtx"
                else:
                    stdout = ""
                return SimpleNamespace(return_code=0, stdout=stdout)

            async def upload(source, destination):
                if destination.endswith("/mtx"):
                    flags.append(Path(source).read_text())

            async def download(source, destination):
                Path(destination).write_text(json.dumps({"format": 1, "identity": {"eval_seed_sha256": seed_digest}}))

            async def grade(verifier):
                if "--anchors-out" in flags[-1]:
                    for relative in EVIDENCE:
                        directory = verifier.trial_paths.verifier_dir / relative
                        directory.mkdir(parents=True)
                        (directory / "session").write_text("complete trajectory")
                return SimpleNamespace(rewards={"reward": 0.5})

            task = SimpleNamespace(config=SimpleNamespace(verifier=SimpleNamespace(timeout_sec=14400), model_dump_json=lambda: '{"immutable_image": "synthetic"}'))
            for index in range(2):
                output = root / str(index)
                output.mkdir()
                environment = MagicMock(spec=DockerEnvironment)
                environment.session_id = "task__synthetic__verifier__trial"
                environment.exec = AsyncMock(side_effect=execute)
                environment.upload_file = AsyncMock(side_effect=upload)
                environment.download_file = AsyncMock(side_effect=download)
                verifier = CachedVerifier(task=task, trial_paths=SimpleNamespace(verifier_dir=output),
                    environment=environment, logger=logging.getLogger("test"), cache_root=cache_root)
                with patch.dict("os.environ", {"MTX_EVAL_SEED": seed}), patch("mtx_verifier.resize"), patch.object(Verifier, "verify", grade):
                    result = await verifier.verify()
                self.assertEqual(result.rewards, {"reward": 0.5})
                self.assertEqual(json.loads((output / "cache.json").read_text())["anchor_cache_hit"], index == 1)
                for relative in EVIDENCE:
                    self.assertEqual((output / relative / "session").read_text(), "complete trajectory")
            self.assertIn("--anchors-out", flags[0])
            self.assertIn("--anchors-from", flags[1])

            async def native(command, **kwargs):
                result = await execute(command, **kwargs)
                if command.startswith("test -f"):
                    result.return_code = 1
                return result
            environment.exec.side_effect = native
            environment.upload_file.reset_mock()
            with patch("mtx_verifier.resize"), patch.object(Verifier, "verify", AsyncMock(return_value=result)):
                await verifier.verify()
            environment.upload_file.assert_not_called()
            self.assertIn("native process", json.loads((output / "cache.json").read_text())["reason"])

    async def test_cold_cache_never_holds_a_lock_while_grading(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            environment = MagicMock(spec=DockerEnvironment)
            environment.session_id = "synthetic__verifier__trial"
            async def command(command, **kwargs):
                if command == "cat /tests/test.sh":
                    stdout = "mtx grade --reference /opt/mtx/anchors/a --informed /opt/mtx/anchors/b"
                elif command.startswith("sha256sum"):
                    stdout = "digest /tests/test.sh\n/usr/local/bin/mtx"
                else:
                    stdout = ""
                return SimpleNamespace(return_code=0, stdout=stdout)
            environment.exec = AsyncMock(side_effect=command)
            task = SimpleNamespace(config=SimpleNamespace(verifier=SimpleNamespace(timeout_sec=14400),
                model_dump_json=lambda: '{}'))
            verifier = CachedVerifier(task=task, trial_paths=SimpleNamespace(verifier_dir=root/'logs'), environment=environment, cache_root=root/'cache')
            # No cache publication occurs in this test. A full-grade lock would
            # invoke permit here and fail before the grade starts.
            verifier.grade_with_permit = AsyncMock(return_value='graded')
            with patch.dict('os.environ', {'MTX_EVAL_SEED':'synthetic'}), patch('mtx_verifier.configure_slots', AsyncMock()), patch('mtx_verifier.permit', side_effect=AssertionError('whole-grade cache lock')):
                self.assertEqual(await verifier.verify(), 'graded')

    async def test_every_published_task_retains_its_grading_budget(self):
        task_root = Path(__file__).resolve().parents[1] / "tasks"
        with tempfile.TemporaryDirectory() as temporary:
            for path in task_root.glob("*/task.toml"):
                timeout = tomllib.loads(path.read_text())["verifier"]["timeout_sec"]
                task = SimpleNamespace(config=SimpleNamespace(verifier=SimpleNamespace(timeout_sec=timeout)))
                verifier = CachedVerifier(task=task, trial_paths=None,
                    environment=MagicMock(spec=DockerEnvironment), cache_root=Path(temporary) / "cache")
                self.assertEqual(verifier.execution_timeout_sec, timeout, str(path))

    async def test_agent_environment_is_rejected_before_any_exec(self):
        with tempfile.TemporaryDirectory() as temporary:
            environment = MagicMock(spec=DockerEnvironment)
            environment.session_id = "task__synthetic__env"
            verifier = CachedVerifier(task=SimpleNamespace(config=SimpleNamespace(verifier=SimpleNamespace(timeout_sec=14400))), trial_paths=SimpleNamespace(verifier_dir=Path(temporary)/"logs"), environment=environment,
                                      cache_root=Path(temporary) / "cache")
            with self.assertRaisesRegex(ValueError, "agent environment"):
                await verifier.verify()
            environment.exec.assert_not_called()


class PinnedGraderTests(unittest.IsolatedAsyncioTestCase):
    def test_executable_read_has_an_exact_size_boundary(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'grader'
            with patch('pinned_grader_verifier.GRADER_BYTES_MAX', 4), patch('pinned_grader_verifier.READ_BYTES', 2):
                binary.write_bytes(b'1234')
                self.assertEqual(executable_digest(binary), hashlib.sha256(b'1234').hexdigest())
                binary.write_bytes(b'12345')
                with self.assertRaisesRegex(ValueError, 'size bound'):
                    executable_digest(binary)

    async def test_override_is_verified_and_recorded_without_sharing_caches(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            binary = root / 'grader'
            binary.write_bytes(b'synthetic executable')
            digest = executable_digest(binary)
            environment = MagicMock(spec=DockerEnvironment)
            environment.session_id = 'task__synthetic__verifier__trial'
            responses = ['0' * 64, digest, None, digest]
            environment.exec = AsyncMock(side_effect=[
                SimpleNamespace(return_code=0, stdout=value) for value in responses])
            environment.upload_file = AsyncMock()
            verifier = PinnedGraderVerifier(grader_path=binary, grader_sha256=digest,
                grader_revision='1' * 40, cache_root=root / 'cache',
                task=SimpleNamespace(config=SimpleNamespace(verifier=SimpleNamespace(timeout_sec=14400))),
                environment=environment, trial_paths=SimpleNamespace(verifier_dir=root / 'logs'))
            self.assertEqual(verifier.cache_root.name, digest)
            with patch.object(CachedVerifier, 'verify', AsyncMock(return_value='graded')):
                self.assertEqual(await verifier.verify(), 'graded')
            audit = json.loads((root / 'logs/grader-override.json').read_text())
            self.assertEqual(audit['grader_sha256'], digest)
            self.assertEqual(audit['original_sha256'], '0' * 64)
            environment.upload_file.assert_awaited_once()

    async def test_agent_and_changed_executable_are_rejected_before_grading(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            binary = root / 'grader'
            binary.write_bytes(b'synthetic executable')
            environment = MagicMock(spec=DockerEnvironment)
            environment.session_id = 'task__agent'
            environment.exec = AsyncMock(return_value=SimpleNamespace(return_code=0, stdout='0' * 64))
            environment.upload_file = AsyncMock()
            options = dict(grader_path=binary, grader_sha256=executable_digest(binary),
                grader_revision='1' * 40, cache_root=root / 'cache',
                task=SimpleNamespace(config=SimpleNamespace(verifier=SimpleNamespace(timeout_sec=14400))),
                environment=environment, trial_paths=None)
            verifier = PinnedGraderVerifier(**options)
            with self.assertRaisesRegex(ValueError, 'agent environment'):
                await verifier.verify()
            environment.exec.assert_not_called()
            environment.session_id = 'task__verifier__trial'
            with patch.object(CachedVerifier, 'verify', AsyncMock()) as grade:
                with self.assertRaisesRegex(ValueError, 'uploaded grader digest mismatch'):
                    await verifier.verify()
                grade.assert_not_called()
            binary.write_bytes(b'changed after pinning')
            with self.assertRaisesRegex(ValueError, 'local grader digest mismatch'):
                PinnedGraderVerifier(**options)


if __name__ == "__main__":
    unittest.main()
