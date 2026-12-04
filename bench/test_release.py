"""Release checks reject the mismatches that previously reached publication."""
import importlib.util
import json
from pathlib import Path
import shutil
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("check_release", ROOT / "bench/check_release.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class ReleaseTests(unittest.TestCase):
    def test_registry_readback_rejects_old_revision_and_wrong_task_hashes(self):
        dataset = release.tomllib.loads(release.read(ROOT, "bench/tasks/dataset.toml"))
        tasks = []
        for task in dataset["tasks"]:
            org, name = task["name"].split("/")
            tasks.append({"available": True, "task_version": {
                "package": {"name": name, "org": {"name": org}},
                "content_hash": task["digest"].removeprefix("sha256:"),
            }})
        remote = {"tags": ["17.0.0"], "version": "17.0.0", "tasks": tasks}
        with patch.object(release.subprocess, "run") as run:
            run.return_value = SimpleNamespace(stdout=json.dumps(remote))
            self.assertEqual(release.published(ROOT, "17.0.0"), remote)
            remote["version"] = "16.0.0"
            run.return_value = SimpleNamespace(stdout=json.dumps(remote))
            with self.assertRaisesRegex(ValueError, "revision"):
                release.published(ROOT, "17.0.0")
            remote["version"] = "17.0.0"
            remote["tasks"][0]["task_version"]["content_hash"] = "0" * 64
            run.return_value = SimpleNamespace(stdout=json.dumps(remote))
            with self.assertRaisesRegex(ValueError, "digests"):
                release.published(ROOT, "17.0.0")

    def test_current_release_and_mismatched_metadata(self):
        paths = ["bench/release.toml", "crates/cli/Cargo.toml", "Justfile", "rust-toolchain",
                 "bench/ci/Dockerfile", "bench/image/Dockerfile", ".github/workflows/ci.yml",
                 ".github/workflows/release.yml", "bench/tasks/dataset.toml",
                 "bench/harbor/leaderboard-17.json"]
        for pattern in ["*/task.toml", "*/environment/Dockerfile", "*/tests/Dockerfile"]:
            paths.extend(str(path.relative_to(ROOT)) for path in (ROOT / "bench/tasks").glob(pattern))
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            for path in paths:
                target = root / path
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(ROOT / path, target)
            self.assertEqual(release.check(root), "17.0.0")
            mismatches = [
                ("crates/cli/Cargo.toml", "17.0.0", "0.1.0"),
                ("bench/tasks/dataset.toml", "17.0.0", "0.14.0"),
                ("bench/tasks/backrun-sol-usdc/task.toml", ":17.0.0-", ":0.14.0-"),
                ("bench/image/Dockerfile", "rust:1.97.1", "rust:1.96.0"),
                (".github/workflows/ci.yml", "harbor==0.25.0", "harbor==0.24.0"),
                ("bench/harbor/leaderboard-17.json", "17.0.0", "0.15.0"),
            ]
            for name, before, after in mismatches:
                with self.subTest(name=name):
                    path = root / name
                    original = path.read_text()
                    self.assertIn(before, original)
                    path.write_text(original.replace(before, after))
                    with self.assertRaises(ValueError):
                        release.check(root)
                    path.write_text(original)


if __name__ == "__main__":
    unittest.main()
