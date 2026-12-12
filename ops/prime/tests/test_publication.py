import copy
import io
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import dataset
import evaluations
import results
from common import version


def fixture():
    row = {
        "trial": "trial-1",
        "task": "synthetic-task",
        "model": "synthetic-model · hermes",
        "agent": "hermes",
        "agent_version": "1",
        "task_ref": "sha256:" + "a" * 64,
        "version": "1.2.3",
        "reward": 0.5,
    }
    release = {
        "version": "1.2.3",
        "trials": 1,
        "ran_at": "2026-12-03",
        "store": {"revision": "b" * 40},
        "tasks": {"synthetic-task": {"ref": row["task_ref"]}},
        "scores": {
            "tasks": {
                "synthetic-task": {
                    "short": "synthetic-task",
                    "models": {row["model"]: {"trials": 1, "reward": 0.5}},
                }
            }
        },
    }
    return row, release


class ConversionTests(unittest.TestCase):
    def test_version_rejects_shell_and_path_input(self):
        for value in ("../1.2.3", "1.2.3;true", "latest"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                version(value)

    def test_rejects_duplicate_trial(self):
        row, release = fixture()
        release["trials"] = 2
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            results.validate([row, row], release)

    def test_rejects_missing_reward_and_digest_drift(self):
        row, release = fixture()
        for field, value in (
            ("reward", None),
            ("reward", float("nan")),
            ("task_ref", "sha256:" + "b" * 64),
            ("version", "2.0.0"),
        ):
            with self.subTest(field=field), self.assertRaises(ValueError):
                results.validate([dict(row, **{field: value})], release)

    def test_rejects_aggregate_drift(self):
        row, release = fixture()
        with self.assertRaisesRegex(ValueError, "mean reward"):
            results.validate([dict(row, reward=0.7)], release)

    def test_rollouts_share_prompt_and_example(self):
        row, release = fixture()
        with tempfile.TemporaryDirectory() as directory:
            task = Path(directory) / row["task"]
            task.mkdir()
            (task / "instruction.md").write_text("Synthetic task instruction")
            groups = results.samples([row, dict(row, trial="trial-2")], directory)
        samples = groups[row["model"]]
        self.assertEqual([sample["example_id"] for sample in samples], [0, 0])
        self.assertEqual([sample["rollout_number"] for sample in samples], [0, 1])
        payload = results.payload(
            row["model"],
            samples,
            (release, "https://example.org", "c" * 64),
            {"id": "env", "version_id": "version"},
            "example/machine-trading",
        )
        self.assertEqual(payload["metadata"]["model"], "synthetic-model")
        self.assertEqual(payload["metadata"]["rollouts_per_example"], 2)
        actual = copy.deepcopy(samples)
        actual[0]["prompt"][0]["tool_calls"] = None
        evaluations.verify_samples(actual, samples)
        actual[0]["prompt"][0]["content"] = "Changed prompt"
        with self.assertRaises(ValueError):
            evaluations.verify_samples(actual, samples)

    def test_public_version_keeps_source_provenance(self):
        row, release = fixture()
        sample = {"info": row, "task": row["task"], "reward": 0.5}
        payload = results.payload(row["model"], [sample],
            (release, "https://example.org", "c" * 64),
            {"id": "env", "version_id": "version"}, "example/machine-trading", "0.17.0")
        self.assertEqual(payload["metadata"]["benchmark_version"], "0.17.0")
        self.assertEqual(payload["metadata"]["source_version"], "1.2.3")
        self.assertEqual(payload["dataset"], "example/machine-trading@0.17.0")
        self.assertEqual(release["version"], "1.2.3")

    def test_source_version_resolves_digest_but_public_version_selects_package(self):
        existing = {"wheel_url": "https://example.org/wheel"}
        with patch.object(dataset, "harbor", return_value={"content_hash": "digest"}) as upstream, \
             patch.object(dataset, "lookup", return_value=existing) as lookup, \
             patch.object(dataset, "download", return_value=b"wheel"), \
             patch.object(dataset, "check_wheel") as verify:
            api = Mock()
            actual = dataset.publish(api, "example/machine-trading", "0.17.1", "example", "0.17.0")
        self.assertEqual(actual, existing)
        upstream.assert_called_once_with("example/machine-trading", "0.17.0")
        lookup.assert_called_once_with(api, "example/machine-trading", "0.17.1")
        verify.assert_called_once_with(b"wheel", "digest")

    def test_package_patch_and_benchmark_score_remain_distinct(self):
        row, release = fixture()
        task = release["scores"]["tasks"]["synthetic-task"]
        task["headline"] = "headline"
        task["models"][row["model"]]["score"] = 0.8
        sample = {"info": row, "task": row["task"], "reward": 0.5}
        payload = results.payload(row["model"], [sample],
            (release, "https://example.org", "c" * 64),
            {"id": "env", "version_id": "version"}, "example/machine-trading",
            "0.17.0", "0.17.1")
        self.assertEqual(payload["metadata"]["benchmark_version"], "0.17.0")
        self.assertEqual(payload["dataset"], "example/machine-trading@0.17.1")
        self.assertEqual(payload["metrics"], {"reward": 0.5, "benchmark_score": 0.8})
        self.assertEqual(sample["reward"], 0.5)
        task["models"][row["model"]]["score"] = float("nan")
        with self.assertRaisesRegex(ValueError, "recorded benchmark score"):
            results.recorded_task_scores(release, row["model"])

    def test_existing_package_must_match_digest(self):
        archive = io.BytesIO()
        with zipfile.ZipFile(archive, "w") as wheel:
            wheel.writestr("machine_trading/__init__.py", "sha256:" + "a" * 64)
        dataset.check_wheel(archive.getvalue(), "sha256:" + "a" * 64)
        with self.assertRaises(ValueError):
            dataset.check_wheel(archive.getvalue(), "sha256:" + "b" * 64)


class ResumeTests(unittest.TestCase):
    def setUp(self):
        self.client = Mock()
        self.client.get_evaluation.return_value = {
            "team_id": "team",
            "version_id": "version",
        }
        self.payload = {
            "metadata": {"prime_import_key": "key"},
            "environments": [{"version_id": "version"}],
        }
        self.entry = {
            "evaluation_id": "existing",
            "metadata": {"prime_import_key": "key"},
        }

    def test_rerun_reuses_existing_evaluation(self):
        result = evaluations.select(self.client, [self.entry], self.payload, "team")
        self.assertEqual(result, "existing")
        self.client.create_evaluation.assert_not_called()

    def test_duplicate_import_is_refused(self):
        with self.assertRaises(ValueError):
            evaluations.select(
                self.client, [self.entry, self.entry], self.payload, "team"
            )
        self.client.create_evaluation.assert_not_called()

    def test_wrong_team_is_refused(self):
        with self.assertRaises(ValueError):
            evaluations.select(self.client, [self.entry], self.payload, "another-team")

    def test_partial_samples_are_not_appended(self):
        with self.assertRaisesRegex(ValueError, "Partial upload"):
            evaluations.verify_samples([], [{"example_id": 0}])

    def test_discovery_stops_at_bound(self):
        self.client.list_evaluations.return_value = {"evaluations": [self.entry] * 100}
        with self.assertRaisesRegex(ValueError, "limit"):
            evaluations.discover(self.client, "example/task", "team")
        self.assertEqual(self.client.list_evaluations.call_count, 100)


class PublishTests(unittest.TestCase):
    def setUp(self):
        self.sample = {
            "example_id": 0,
            "rollout_number": 0,
            "reward": 0.5,
            "prompt": [{"role": "user", "content": "Synthetic prompt"}],
            "info": {"trial": "synthetic-trial"},
        }
        self.payload = {
            "metadata": {"prime_import_key": "key"},
            "environments": [{"version_id": "version"}],
            "metrics": {"reward": 0.5},
        }
        self.data = {
            "team_id": "team",
            "version_id": "version",
            "status": "COMPLETED",
            "avg_score": 0.5,
            "total_samples": 1,
            "is_public": True,
            "show_on_leaderboard": True,
        }
        self.client, self.api = Mock(), Mock()
        self.client.get_evaluation.return_value = self.data
        self.client.create_evaluation.return_value = {"evaluation_id": "created"}
        self.client.push_samples.return_value = {
            "samples_pushed": 1,
            "samples_skipped": 0,
        }

    def test_new_upload_then_retry_does_not_append(self):
        self.client.get_samples.side_effect = [
            {"samples": [], "total": 0},
            {"samples": [self.sample], "total": 1},
            {"samples": [self.sample], "total": 1},
        ]
        evaluations.publish(
            self.api, self.client, [], self.payload, [self.sample], "team"
        )
        entries = [
            {"evaluation_id": "created", "metadata": {"prime_import_key": "key"}}
        ]
        evaluations.publish(
            self.api, self.client, entries, self.payload, [self.sample], "team"
        )
        self.assertEqual(self.client.create_evaluation.call_count, 1)
        self.assertEqual(self.client.push_samples.call_count, 1)

    def test_partial_upload_does_not_write_or_publish(self):
        self.client.get_samples.return_value = {"samples": [self.sample], "total": 1}
        entries = [
            {"evaluation_id": "created", "metadata": {"prime_import_key": "key"}}
        ]
        with self.assertRaisesRegex(ValueError, "Partial upload"):
            evaluations.publish(
                self.api,
                self.client,
                entries,
                self.payload,
                [self.sample, dict(self.sample, rollout_number=1)],
                "team",
            )
        self.client.push_samples.assert_not_called()
        self.client.finalize_evaluation.assert_not_called()
        self.api.request.assert_not_called()

    def test_score_drift_does_not_enable_leaderboard(self):
        self.client.get_samples.return_value = {"samples": [self.sample], "total": 1}
        self.data["avg_score"] = 0.8
        entries = [
            {"evaluation_id": "created", "metadata": {"prime_import_key": "key"}}
        ]
        with self.assertRaisesRegex(ValueError, "Aggregate"):
            evaluations.publish(
                self.api, self.client, entries, self.payload, [self.sample], "team"
            )
        self.api.request.assert_not_called()


if __name__ == "__main__":
    unittest.main()
