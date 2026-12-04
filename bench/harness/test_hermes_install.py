"""Pinned source archives preserve identity and reject wrong installer bytes."""
import sys
import subprocess
import tempfile
import unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
import hermes_install as install

class SourceTests(unittest.TestCase):
    def test_archive_restores_exact_clean_commit_without_clone(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            repo = root / 'repo'
            install.git('init', repo)
            (repo / 'payload').write_text('synthetic source\n')
            install.git('-C', repo, 'add', 'payload')
            install.git('-C', repo, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                        '-c', 'commit.gpgsign=false', 'commit', '-m', 'test: source fixture')
            commit = install.git('-C', repo, 'rev-parse', 'HEAD')
            archive = root / 'source.tar.gz'
            install.build_archive(commit, 'v1.2.3', archive, str(repo))
            install.validate_archive(archive, commit)
            with self.assertRaisesRegex(ValueError, 'wrong commit'):
                install.validate_archive(archive, '0' * 40)
            trial = root / 'trial'
            trial.mkdir()
            # Exercise the installer's tar path on this locally built fixture;
            # the CI image's Python predates tarfile's extraction filters.
            subprocess.run(['tar', '-xzf', str(archive), '-C', str(trial)],
                           check=True, timeout=30)
            checkout = root / 'trial/hermes-agent'
            self.assertEqual(install.git('-C', checkout, 'rev-parse', 'HEAD'), commit)
            self.assertEqual(install.git('-C', checkout, 'status', '--porcelain'), '')
            self.assertEqual(install.git('-C', checkout, 'describe', '--tags'), 'v1.2.3')

    def test_wrong_installer_digest_never_publishes_file(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / 'input'; source.write_bytes(b'wrong script')
            destination = root / 'install.sh'
            with self.assertRaisesRegex(ValueError, 'digest mismatch'):
                install.download_installer(source.as_uri(), '0' * 64, destination)
            self.assertFalse(destination.exists())

if __name__ == '__main__':
    unittest.main()
