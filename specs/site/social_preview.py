"""Give every Pages preview the current image under a content-addressed URL."""
import hashlib
import itertools
from pathlib import Path
import re
import sys

# The site has hundreds of documents, each smaller than the benchmark viewer.
PAGES_MAX = 4096
PAGE_BYTES_MAX = 2 * 1024 * 1024
IMAGE_BYTES_MAX = 8 * 1024 * 1024


def bounded_read(path, limit):
    with path.open('rb') as stream:
        value = stream.read(limit + 1)
    if len(value) > limit:
        raise ValueError(f'{path.name} exceeds the preview size limit')
    return value


def refresh(root):
    image = bounded_read(Path(__file__).with_name('social.png'), IMAGE_BYTES_MAX)
    assert image.startswith(b'\x89PNG\r\n\x1a\n')
    name = f'social-{hashlib.sha256(image).hexdigest()[:16]}.png'
    target = root / name
    target.write_bytes(image)
    assert bounded_read(target, IMAGE_BYTES_MAX) == image
    paths = list(itertools.islice(root.rglob('*.html'), PAGES_MAX + 1))
    if not paths or len(paths) > PAGES_MAX:
        raise ValueError('Unexpected site document count')
    count = 0
    for path in paths:
        html = bounded_read(path, PAGE_BYTES_MAX).decode()
        # Cached benchmark HTML may still name the old JPEG or a previous hash.
        updated, matches = re.subn(
            r'(?<=/)(social(?:-[a-f0-9]{16})?\.(?:jpg|png))(?=")', name, html)
        if matches:
            assert matches == 2, f'{path}: expected Open Graph and Twitter images'
            path.write_text(updated)
            assert bounded_read(path, PAGE_BYTES_MAX).decode() == updated
            count += 1
    if count == 0:
        raise ValueError('No social preview metadata found')
    print(f'{count} pages use {name}')


if __name__ == '__main__':
    if len(sys.argv) != 2:
        raise SystemExit('usage: social_preview.py SITE_OUTPUT')
    refresh(Path(sys.argv[1]))
