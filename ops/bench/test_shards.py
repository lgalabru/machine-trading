"""Splitting a release across machines and gathering it back."""
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("shards", HERE / "shards.py")
shards = importlib.util.module_from_spec(spec)
spec.loader.exec_module(shards)

LINEUP = [f"m{index}" for index in range(15)]
SEED = b"0123456789abcdef" * 4


def plan(models, **changes):
    return {"models": models, "attempts": 5, "concurrent": 10, "version": "0.18.0",
            "timeout_multiplier": 1.0, "effort": None, "web": False, "metric": "m",
            "commit": "c" * 40, "graceful": True, "anchor_cache": True,
            "harness": {model: {"agent": "hermes", "version": "v1"} for model in models},
            **changes}


def archive(files):
    """A gzipped tar of {name: bytes}, or {name: None} for a folder."""
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as out:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            if data is None:
                info.type = tarfile.DIRTYPE
                out.addfile(info)
            else:
                info.size = len(data)
                out.addfile(info, io.BytesIO(data))
    buffer.seek(0)
    return buffer


class SplitTests(unittest.TestCase):
    def test_every_model_but_the_guinea_pig_once_the_first_machine_lightest(self):
        shares = shards.split(LINEUP, "m3", 3)
        self.assertEqual(sorted(sum(shares, [])), sorted(set(LINEUP) - {"m3"}))
        self.assertEqual([len(share) for share in shares], [4, 5, 5])
        # In lineup order: the lineup's end is the last machine's share.
        self.assertEqual(shares[2], LINEUP[-5:])
        self.assertEqual(shares[0], ["m0", "m1", "m2", "m4"])

    def test_refuses_an_unknown_guinea_pig_and_too_many_machines(self):
        with self.assertRaisesRegex(ValueError, "lineup"):
            shards.split(LINEUP, "gemini-4-carbon", 3)
        with self.assertRaisesRegex(ValueError, "machines"):
            shards.split(LINEUP, "m0", shards.MACHINES_MAX + 1)
        with self.assertRaisesRegex(ValueError, "fewer models"):
            shards.split(["a", "b", "c"], "a", 3)

    def test_the_release_lineup_splits_on_three_machines(self):
        lineup = shards.read_lineup(HERE.parents[1])
        self.assertEqual(len(sum(shards.split(lineup, lineup[0], 3), [])), len(lineup) - 1)

    def test_job_names_follow_just_bench(self):
        self.assertEqual(shards.job_name("gemini-neon"), "model-gemini-neon")
        self.assertEqual(shards.job_name("native:anthropic/claude-opus-5-5"),
                         "model-native-anthropic-claude-opus-5-5")


class ReceiveTests(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.root = Path(self.folder.name)
        self.seed = hashlib.sha256(SEED).hexdigest()

    def tearDown(self):
        self.folder.cleanup()

    def share(self, **extra):
        return {"./": None, "batch.json": json.dumps(plan(["m1"])).encode(),
                "seed.sha256": self.seed.encode(), "model-m1/": None,
                "model-m1/t__1/result.json": b"{}", **extra}

    def test_unpacks_a_share_graded_on_the_batch_seed(self):
        shards.receive(archive(self.share()), self.root / "in", self.seed)
        self.assertTrue((self.root / "in/model-m1/t__1/result.json").is_file())

    def test_refuses_another_seed(self):
        with self.assertRaisesRegex(ValueError, "hidden set"):
            shards.receive(archive(self.share()), self.root / "in", "0" * 64)

    def test_refuses_paths_and_files_outside_a_share(self):
        for name in ["../escape", "/etc/passwd", ".seed", "notes.txt", "other/x.json"]:
            with self.subTest(name=name):
                target = self.root / name.strip("/.").replace("/", "_")
                with self.assertRaises(ValueError):
                    shards.receive(archive(self.share(**{name: b"x"})), target, self.seed)

    def test_refuses_links(self):
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode="w:gz") as out:
            link = tarfile.TarInfo("model-m1/link")
            link.type = tarfile.SYMTYPE
            link.linkname = "/home/ubuntu/.machine-trading.env"
            out.addfile(link)
        buffer.seek(0)
        with self.assertRaisesRegex(ValueError, "not a file"):
            shards.receive(buffer, self.root / "in", self.seed)


class MergeTests(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.root = Path(self.folder.name)
        self.batch = self.root / "batch"
        self.batch.mkdir()
        (self.batch / ".seed").write_bytes(SEED)
        self.seed = hashlib.sha256(SEED).hexdigest()

    def tearDown(self):
        self.folder.cleanup()

    def part(self, name, models, seed=None, **changes):
        folder = self.root / name
        folder.mkdir()
        (folder / "batch.json").write_text(json.dumps(plan(models, **changes)))
        (folder / "seed.sha256").write_text(seed or self.seed)
        for model in models:
            (folder / shards.job_name(model) / "t__1").mkdir(parents=True)
        return folder

    def test_gathers_every_part_into_one_plan(self):
        parts = [self.part("a", ["m0"]), self.part("b", ["m1", "m2"], concurrent=4)]
        shards.merge(self.batch, parts)
        merged = json.loads((self.batch / "batch.json").read_text())
        self.assertEqual(merged["models"], ["m0", "m1", "m2"])
        self.assertEqual([part["concurrent"] for part in merged["parts"]], [10, 4])
        self.assertTrue((self.batch / "model-m2/t__1").is_dir())
        self.assertTrue((self.batch / "parts/1/batch.json").is_file())

    def test_refuses_parts_that_disagree_or_another_seed(self):
        cases = [
            ("commit", {"commit": "d" * 40}, None),
            ("attempts", {"attempts": 3}, None),
            ("hidden set", {}, "0" * 64),
        ]
        for index, (message, changes, seed) in enumerate(cases):
            with self.subTest(message=message):
                first = self.part(f"a{index}", ["m0"])
                second = self.part(f"b{index}", ["m1"], seed=seed, **changes)
                with self.assertRaisesRegex(ValueError, message):
                    shards.merge(self.batch, [first, second])

    def test_refuses_a_model_in_two_parts(self):
        first = self.part("a", ["m0"])
        second = self.root / "b"
        second.mkdir()
        (second / "batch.json").write_text(json.dumps(plan(["m0"])))
        (second / "seed.sha256").write_text(self.seed)
        with self.assertRaisesRegex(ValueError, "two parts"):
            shards.merge(self.batch, [first, second])

    def test_refuses_a_part_missing_its_jobs(self):
        first = self.part("a", ["m0"])
        second = self.part("b", ["m1"])
        (second / "model-m1/t__1").rmdir()
        (second / "model-m1").rmdir()
        with self.assertRaisesRegex(ValueError, "missing"):
            shards.merge(self.batch, [first, second])


if __name__ == "__main__":
    unittest.main()
