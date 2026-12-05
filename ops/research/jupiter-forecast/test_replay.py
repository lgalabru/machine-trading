import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import replay


class ReplayTests(unittest.TestCase):
    def test_workspace_pins_one_exact_revision(self):
        self.assertEqual(
            len(replay.pinned_revision(replay.WORKSPACE / "Cargo.toml")), 40
        )

    def test_wrong_checkout_is_rejected_before_build(self):
        with (
            patch.object(replay.subprocess, "check_output", return_value="a" * 40),
            self.assertRaisesRegex(ValueError, "does not match"),
        ):
            replay.verify_checkout(Path("unused"), "b" * 40)

    def test_dirty_checkout_is_rejected_before_build(self):
        with (
            patch.object(
                replay.subprocess, "check_output", side_effect=["a" * 40, " M file"]
            ),
            self.assertRaisesRegex(ValueError, "modified tracked"),
        ):
            replay.verify_checkout(Path("unused"), "a" * 40)

    def test_branch_or_mixed_pins_are_rejected(self):
        source = (replay.WORKSPACE / "Cargo.toml").read_text()
        revision = replay.pinned_revision(replay.WORKSPACE / "Cargo.toml")
        with tempfile.TemporaryDirectory() as directory:
            manifest = Path(directory) / "Cargo.toml"
            for invalid in [
                source.replace(revision, "b" * 40, 1),
                source.replace('rev = "' + revision + '"', 'branch = "main"'),
            ]:
                manifest.write_text(invalid)
                with self.assertRaisesRegex(ValueError, "same full commit"):
                    replay.pinned_revision(manifest)


if __name__ == "__main__":
    unittest.main()
