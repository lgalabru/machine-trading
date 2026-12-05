"""Check the maintained documentation graph and decision-record inventory."""
import html
import itertools
from pathlib import Path
import re
import sys
import urllib.parse

ROOT = Path(__file__).resolve().parents[2]
# This repository has hundreds of documents, all comfortably below 4 MiB.
FILES_MAX = 4096
TEXT_BYTES_MAX = 4 * 1024 * 1024
LINKS_MAX = 16384


def read(path):
    with path.open('rb') as stream:
        value = stream.read(TEXT_BYTES_MAX + 1)
    if len(value) > TEXT_BYTES_MAX:
        raise ValueError(f'{path}: document exceeds size bound')
    return value.decode()


def prose(text):
    return re.sub(r'^(```|~~~).*?^\1[^\n]*$', '', text, flags=re.M | re.S)


def anchors(text):
    result, counts = set(), {}
    for title in re.findall(r'^#{1,6}\s+(.+?)\s*#*$', prose(text), re.M):
        title = re.sub(r'<[^>]+>', '', html.unescape(title))
        title = re.sub(r'\[([^]]+)\]\([^)]*\)', r'\1', title)
        slug = re.sub(r'[^\w\- ]', '', title.lower()).replace(' ', '-')
        number = counts.get(slug, 0)
        counts[slug] = number + 1
        result.add(f'{slug}-{number}' if number else slug)
    result.update(re.findall(r'(?:id|name)="([^"]+)"', text))
    return result


def links(root, path):
    errors = []
    targets = re.findall(r'\]\(([^\s)]+)(?:\s+[^)]*)?\)', prose(read(path)))
    if len(targets) > LINKS_MAX:
        raise ValueError(f'{path}: too many links')
    for target in targets:
        if re.match(r'[a-zA-Z][a-zA-Z0-9+.-]*:', target) or target.startswith('//'):
            continue
        local, _, anchor = urllib.parse.unquote(target).partition('#')
        destination = (path.parent / local).resolve() if local else path.resolve()
        if not destination.is_relative_to(root.resolve()):
            errors.append(f'{path.relative_to(root)}: link leaves repository: {target}')
        elif not destination.exists():
            errors.append(f'{path.relative_to(root)}: missing target: {target}')
        elif anchor and destination.suffix == '.md' and anchor not in anchors(read(destination)):
            errors.append(f'{path.relative_to(root)}: missing anchor: {target}')
    return errors


def records(root, kind):
    paths = sorted((root / 'docs' / kind).glob('[0-9][0-9][0-9][0-9]-*.md'))
    if len(paths) > FILES_MAX:
        raise ValueError('Too many decision records')
    errors, seen = [], set()
    index = read(root / 'docs/README.md')
    for path in paths:
        number = path.name[:4]
        if number in seen:
            errors.append(f'{kind}: duplicate identifier {number}')
        seen.add(number)
        if f'({kind}/{path.name})' not in index:
            errors.append(f'{kind}: unindexed record {path.name}')
        title = read(path).splitlines()[0]
        if not re.match(rf'# (?:{kind.upper()} )?{number}(?:[.:])', title):
            errors.append(f'{kind}: title disagrees with filename: {path.name}')
    return errors


def layout(root):
    directory = root / 'docs'
    expected = {'README.md': False, 'adr': True, 'rfd': True}
    entries = list(itertools.islice(directory.iterdir(), FILES_MAX + 1))
    if len(entries) > FILES_MAX:
        raise ValueError('Too many documentation entries')
    errors = []
    for name, is_directory in expected.items():
        path = directory / name
        if not path.exists() or path.is_dir() != is_directory or path.is_symlink():
            errors.append(f'docs: expected {"directory" if is_directory else "file"} {name}')
    for path in entries:
        if path.name not in expected:
            errors.append(f'docs: unexpected entry {path.name}; use ADR, RFD or a specification')
    return errors


def check(root=ROOT):
    errors = layout(root)
    if errors:
        return errors
    candidates = itertools.chain(
        [root / 'README.md'],
        (root / 'docs').rglob('*.md'),
        (root / 'specs').rglob('*.md'),
        [root / 'ops/research/NOTES.md'],
    )
    paths = list(itertools.islice(candidates, FILES_MAX + 1))
    if len(paths) > FILES_MAX:
        raise ValueError('Too many maintained documents')
    for path in paths:
        errors.extend(links(root, path))
    for kind in ('adr', 'rfd'):
        errors.extend(records(root, kind))
    return errors


if __name__ == '__main__':
    failures = check()
    if failures:
        raise SystemExit('\n'.join(failures))
    print('Documentation layout, links, anchors and ADR/RFD inventory agree.')
