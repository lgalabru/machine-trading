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
            verifier = CachedVerifier(task=SimpleNamespace(config=SimpleNamespace(verifier=SimpleNamespace(timeout_sec=14400))), trial_paths=None, environment=environment,
                                      cache_root=Path(temporary) / "cache")
            with self.assertRaisesRegex(ValueError, "agent environment"):
                await verifier.verify()
            environment.exec.assert_not_called()


if __name__ == "__main__":
    unittest.main()
