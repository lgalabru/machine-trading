import sys
import tempfile
import unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[3]/'bench'))
from refresh_viewer import refresh


class RefreshTests(unittest.TestCase):
    def test_refresh_preserves_static_metadata_and_replaces_old_ui(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            old = '<head>\n<script>window.MTX_STATIC = true;</script>\n<meta name="description" content="benchmark">\n<meta charset="utf-8">old banner'
            (root/'index.html').write_text(old)
            (root/'api.json').write_text('immutable data')
            template = root/'new.html'
            template.write_text('<head>\n<meta charset="utf-8">new concise notice')
            refresh(root, template)
            page = (root/'index.html').read_text()
            self.assertIn('new concise notice', page)
            self.assertNotIn('old banner', page)
            self.assertIn('content="benchmark"', page)
            self.assertEqual(page.count('window.MTX_STATIC = true;'), 1)
            self.assertEqual((root/'api.json').read_text(), 'immutable data')

    def test_wrong_cache_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root/'index.html').write_text('<head><meta charset="utf-8">')
            template = root/'new.html'
            template.write_text('<head><meta charset="utf-8">')
            with self.assertRaisesRegex(ValueError, 'static export metadata'):
                refresh(root, template)
