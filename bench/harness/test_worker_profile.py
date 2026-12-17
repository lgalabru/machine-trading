"""Reject oversubscription before any Docker container or paid call starts."""
import sys
from types import SimpleNamespace
import unittest
from pathlib import Path
from unittest.mock import patch
sys.path.insert(0, str(Path(__file__).resolve().parent))
from worker_profile import Profile
from release_version import requires_worker_canary


class ProfileTests(unittest.TestCase):
    def test_canary_version_policy(self):
        for version in ['0.14.0', '0.17.0', '0.17.1']:
            self.assertFalse(requires_worker_canary(version))
        for version in ['0.18.0', '0.19.0', '1.0.0']:
            self.assertTrue(requires_worker_canary(version))
        with self.assertRaises(ValueError):
            requires_worker_canary('latest')

    def test_large_host_reserves_headroom_and_64_gib_per_grade(self):
        profile = Profile()
        self.assertEqual(profile.capacity(128, 1128 * 1024), 12)

    def test_memory_not_cpu_limits_small_host(self):
        self.assertEqual(Profile(memory_mb=65536).capacity(128, 128 * 1024), 1)
        with self.assertRaisesRegex(ValueError, 'capacity'):
            Profile(slots=2).capacity(128, 128 * 1024)

    def test_invalid_worker_and_memory_budgets(self):
        for profile in [Profile(workers=0), Profile(workers=17), Profile(memory_mb=1), Profile(slots=0),
                        Profile(agent_memory_mb=6143), Profile(agent_memory_mb=65537)]:
            with self.assertRaises(ValueError):
                profile.capacity(128, 1128 * 1024)



# Run this section with Harbor's interpreter, as CI does.
import tempfile
from unittest.mock import AsyncMock
from worker_environment import WorkerEnvironment, DockerEnvironment, CHECKPOINT_TARGET


class EnvironmentTests(unittest.IsolatedAsyncioTestCase):
    def environment(self, root, verifier=True, **extra):
        session = 'task__abcdefg__verifier__trial' if verifier else 'task__abcdefg'
        with patch('worker_environment.host_capacity', return_value=(128, 1128 * 1024)), \
             patch.object(DockerEnvironment, '__init__', return_value=None) as initialize:
            environment = WorkerEnvironment(session_id=session, trial_paths=object(),
                checkpoint_root=root, **extra)
        return environment, initialize.call_args.kwargs

    async def test_only_verifier_gets_private_checkpoint_mount_and_resource_overrides(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'private'
            verifier, config = self.environment(root)
            self.assertEqual(config['override_cpus'], 8)
            self.assertEqual(config['override_memory_mb'], 65536)
            self.assertEqual(config['mounts'][0]['target'], CHECKPOINT_TARGET)
            # Not in auto_mounts: Harbor binds those only with auto_mounting=True.
            self.assertNotIn('auto_mounts', config)
            self.assertEqual(config['persistent_env']['MTX_SESSION_CHECKPOINT_DIR'], CHECKPOINT_TARGET)
            agent, config = self.environment(root, verifier=False)
            self.assertNotIn('mounts', config)
            self.assertEqual(config['override_memory_mb'], 16384)
            self.assertNotIn('override_cpus', config)
            self.assertIsNone(agent._worker_profile)
            with patch.object(DockerEnvironment, 'start', AsyncMock(side_effect=OSError('synthetic startup failure'))):
                with self.assertRaises(OSError):
                    await verifier.start()
            self.assertIsNone(verifier._grading_permit)

    async def test_checkpoint_closed_again_after_harbor_opens_it(self):
        # Harbor's start runs `chmod 777` on every writable mount.
        with tempfile.TemporaryDirectory() as temporary:
            verifier, config = self.environment(Path(temporary) / 'private')
            checkpoint = Path(config['mounts'][0]['source'])
            opened = AsyncMock(side_effect=lambda **_: checkpoint.chmod(0o777))
            def chmod_inside(command, user=None):
                self.assertEqual((command, user), (f'chmod 700 {CHECKPOINT_TARGET}', 'root'))
                checkpoint.chmod(0o700)
                return SimpleNamespace(return_code=0)
            with patch.object(DockerEnvironment, 'start', opened), \
                 patch.object(WorkerEnvironment, 'exec', AsyncMock(side_effect=chmod_inside)):
                await verifier.start()
            self.assertEqual(checkpoint.stat().st_mode & 0o777, 0o700)
            await verifier.release_permit()
            # A chmod that leaves it open refuses the grade and frees the slot.
            with patch.object(DockerEnvironment, 'start', opened), \
                 patch.object(WorkerEnvironment, 'exec', AsyncMock(return_value=SimpleNamespace(return_code=0))):
                with self.assertRaisesRegex(ValueError, 'still readable'):
                    await verifier.start()
            self.assertIsNone(verifier._grading_permit)

    async def test_profile_change_and_public_checkpoint_root_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'private'
            self.environment(root)
            with self.assertRaisesRegex(ValueError, 'profile differs'):
                self.environment(root, workers=4)
            root.chmod(0o755)
            with self.assertRaisesRegex(ValueError, 'private'):
                self.environment(root)

if __name__ == '__main__':
    unittest.main()
