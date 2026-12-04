"""Cache identity, evidence integrity, locking and container isolation checks."""
import asyncio
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
sys.path.insert(0, str(Path(__file__).resolve().parent))
import verifier_cache as cache
import verifier_resources as resources


class CacheTests(unittest.TestCase):
    def populate(self, root):
        seed = hashlib.sha256(b"synthetic-seed").hexdigest()
        (root / "anchors.json").write_text(json.dumps({"format": 1, "identity": {"eval_seed_sha256": seed}}))
        for relative in cache.EVIDENCE:
            directory = root / relative
            directory.mkdir(parents=True)
            (directory / "session.json").write_text('{"steps": [1, 2]}')
        (root / "manifest.json").write_text(json.dumps(cache.manifest(root)))
        return seed

    def test_seed_and_evidence_must_match(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            seed = self.populate(root)
            cache.validate(root, seed)
            with self.assertRaisesRegex(ValueError, "identity mismatch"):
                cache.validate(root, "different-seed")
            (root / "sessions/reference/session.json").write_text("corrupted")
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                cache.validate(root, seed)

    def test_trajectories_are_required_and_restored_without_overwrite(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "cache"
            root.mkdir()
            self.populate(root)
            target = Path(temporary) / "trial"
            cache.restore_evidence(root, target)
            for relative in cache.EVIDENCE:
                self.assertEqual((root / relative / "session.json").read_bytes(),
                                 (target / relative / "session.json").read_bytes())
            with self.assertRaisesRegex(ValueError, "overwrite"):
                cache.restore_evidence(root, target)
            (root / "sessions/reference/session.json").unlink()
            with self.assertRaisesRegex(ValueError, "trajectories"):
                cache.manifest(root)

    def test_links_are_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            self.populate(root)
            (root / "sessions/reference/link").symlink_to(root / "anchors.json")
            with self.assertRaisesRegex(ValueError, "links"):
                cache.manifest(root)

    def test_permit_released_on_error(self):
        async def exercise(root):
            with self.assertRaisesRegex(RuntimeError, "failure"):
                async with cache.permit(root):
                    raise RuntimeError("failure")
            async with cache.permit(root):
                pass
        with tempfile.TemporaryDirectory() as temporary:
            asyncio.run(exercise(Path(temporary)))

    def test_worker_jobs_must_share_one_slot_limit(self):
        async def exercise(root):
            await cache.configure_slots(root, 24)
            await cache.configure_slots(root, 24)
            with self.assertRaisesRegex(ValueError, "conflicts"):
                await cache.configure_slots(root, 16)
        with tempfile.TemporaryDirectory() as temporary:
            asyncio.run(exercise(Path(temporary)))

    def test_agents_and_sidecars_cannot_be_resized(self):
        for name, service in [("/task__env-main-1", "main"),
                              ("/task__verifier__trial-sidecar-1", "sidecar")]:
            inspection = [{"Name": name, "Config": {"Labels": {"com.docker.compose.service": service}}}]
            with patch.object(resources, "docker", return_value=json.dumps(inspection)) as docker:
                with self.assertRaises(ValueError):
                    resources.resize(name)
                self.assertEqual(docker.call_count, 1)

    def test_memory_growth_is_verified_and_never_reduces_headroom(self):
        before = {'Id':'synthetic', 'Name':'/task__verifier__trial-main-1',
                  'Config':{'Labels':{'com.docker.compose.service':'main'}},
                  'HostConfig':{'Memory':32 << 30}}
        after = {**before, 'HostConfig':{'Memory':64 << 30}}
        with patch.object(resources, 'docker', side_effect=[json.dumps([before]), '', json.dumps([after])]) as docker:
            change = resources.resize('synthetic', 64 << 30)
            self.assertEqual(change['memory_after'], 64 << 30)
            self.assertEqual(docker.call_count, 3)
        with patch.object(resources, 'docker', return_value=json.dumps([after])) as docker:
            self.assertIsNone(resources.resize('synthetic', 12 << 30))
            self.assertEqual(docker.call_count, 1)

    def test_batch_selection_excludes_other_runs(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            trial = root / "model/task__abc"
            trial.mkdir(parents=True)
            (trial / "config.json").write_text("{}")
            names = "task__abc__verifier__trial-main-1\ntask__abc__env-main-1\ntask__other__verifier__trial-main-1\n"
            with patch.object(resources, "docker", return_value=names):
                self.assertEqual(resources.batch_containers(root), ["task__abc__verifier__trial-main-1"])


if __name__ == "__main__":
    unittest.main()
