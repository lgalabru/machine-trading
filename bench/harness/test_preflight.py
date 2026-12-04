"""Readiness receipts must match exact worker inputs and complete canary phases."""
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
sys.path.insert(0, str(Path(__file__).resolve().parent))
from evidence_io import write_json
from preflight import command, validate_canary
from canary import configuration
from harbor.models.job.config import JobConfig


class PreflightTests(unittest.TestCase):
    def test_command_failure_does_not_expose_provider_output(self):
        def fail(*args, **kwargs):
            return SimpleNamespace(returncode=1, stdout=b'private-token', stderr=b'private-token')
        with self.assertRaisesRegex(ValueError, '^docker preflight failed with status 1$'):
            command(['docker', 'buildx', 'version'], run=fail)

    def test_expired_different_or_partial_canary_cannot_admit_work(self):
        expected = {'version': '18.0.0', 'harbor': '0.25.0', 'profile': {'workers': 8},
                    'images': ['synthetic@sha256:123'], 'host_cpus': 128, 'host_memory_mb': 1048576}
        good = {**expected, 'commit': 'a'*40, 'checked_at': 1000,
                'phases': ['proxy', 'adapter_install', 'oracle_grade', 'checkpoint_replay']}
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary)/'canary.json'
            write_json(path, good)
            self.assertEqual(validate_canary(expected, path, 'a'*40, 1001), good)
            for changed in [{'commit':'b'*40}, {'phases':['oracle_grade']}, {'checked_at':-604800},
                            {'profile':{'workers':4}}, {'images':['other']}]:
                write_json(path, {**good, **changed})
                with self.assertRaises(ValueError):
                    validate_canary(expected, path, 'a'*40, 1001)

    def test_canary_uses_real_harbor_configuration_without_paid_agent(self):
        root = Path(__file__).resolve().parents[2]
        config = configuration(root, Path('/synthetic/canary'), {'profile': {'slots':12}}, 'reference')
        parsed = JobConfig.model_validate(config)
        self.assertEqual(parsed.agents[0].name, 'oracle')
        self.assertEqual(parsed.n_attempts, 1)
        self.assertEqual(len(parsed.tasks), 7)
        self.assertEqual(parsed.verifier.kwargs['memory_mb'], 65536)
        self.assertEqual(parsed.environment.import_path, 'worker_environment:WorkerEnvironment')
        self.assertEqual(parsed.retry.max_retries, 0)


if __name__ == '__main__':
    unittest.main()
