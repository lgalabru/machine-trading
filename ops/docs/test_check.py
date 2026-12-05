import importlib.util
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('docs_check', Path(__file__).with_name('check.py'))
docs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(docs)


class DocumentationChecks(unittest.TestCase):
    def test_anchors_ignore_fenced_examples_and_number_duplicates(self):
        self.assertEqual(docs.anchors('# A `name`\n## A name\n```md\n# Fake\n```\n'),
                         {'a-name', 'a-name-1'})

    def test_local_link_errors_and_external_links(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            page = root / 'README.md'
            page.write_text('# Page\n[ok](#page) [bad](#absent) [missing](missing.md) '
                            '[external](https://example.com/page#other)\n')
            errors = docs.links(root, page)
            self.assertEqual(len(errors), 2)
            self.assertIn('missing anchor', errors[0])
            self.assertIn('missing target', errors[1])

    def test_duplicate_and_unindexed_records(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            folder = root / 'docs/adr'
            folder.mkdir(parents=True)
            (root / 'docs/README.md').write_text('[one](adr/0001-one.md)')
            (folder / '0001-one.md').write_text('# ADR 0001: One')
            (folder / '0001-two.md').write_text('# ADR 0001: Two')
            errors = docs.records(root, 'adr')
            self.assertEqual(len(errors), 2)
            self.assertTrue(any('duplicate' in error for error in errors))
            self.assertTrue(any('unindexed' in error for error in errors))


if __name__ == '__main__':
    unittest.main()
