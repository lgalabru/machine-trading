"""Refresh the UI over a verified immutable data export, preserving site metadata."""
import argparse
from pathlib import Path

# The viewer is hundreds of KiB; refuse an unexpected archive or oversized page.
PAGE_BYTES_MAX = 2 * 1024 * 1024


def read(path):
    with Path(path).open('rb') as stream:
        raw = stream.read(PAGE_BYTES_MAX + 1)
    if len(raw) > PAGE_BYTES_MAX:
        raise ValueError('Viewer page exceeds size limit')
    return raw.decode()


def refresh(export, template):
    path = Path(export)/'index.html'
    old, current = read(path), read(template)
    if old.count('<head>') != 1 or current.count('<head>') != 1:
        raise ValueError('Viewer must have exactly one head')
    prefix = old.split('<head>', 1)[1].split('<meta charset', 1)[0]
    if len(prefix) > 16384 or prefix.count('window.MTX_STATIC = true;') != 1:
        raise ValueError('Cached viewer lacks valid static export metadata')
    updated = current.replace('<head>', '<head>' + prefix, 1)
    assert updated.count('window.MTX_STATIC = true;') == 1
    path.write_text(updated)
    assert read(path) == updated


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('export', type=Path)
    args = parser.parse_args()
    refresh(args.export, Path(__file__).resolve().parents[1]/'crates/cli/src/review.html')
