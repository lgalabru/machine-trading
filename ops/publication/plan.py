"""A single explicit version map for every publication destination."""
import hashlib
import json
import math
import re
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
# Release plans are small; limit discovery and metadata before any network call.
PLANS_MAX = 64
JSON_BYTES_MAX = 32 * 1024 * 1024
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+")
SLUG = re.compile(r"[a-z0-9-]+/[a-z0-9-]+")


def read_json(path):
    with Path(path).open('rb') as stream:
        raw = stream.read(JSON_BYTES_MAX + 1)
    if len(raw) > JSON_BYTES_MAX:
        raise ValueError('Publication JSON exceeds size limit')
    return json.loads(raw)


@dataclass(frozen=True)
class Plan:
    benchmark_version: str
    source_version: str
    environment_version: str
    harbor_documentation_version: str
    slug: str
    leaderboard: str

    @classmethod
    def load(cls, path):
        value = read_json(path)
        if value.pop('schema', None) != 1:
            raise ValueError('Unsupported publication plan schema')
        plan = cls(**value)
        for field in ('benchmark_version', 'source_version', 'environment_version', 'harbor_documentation_version'):
            if VERSION.fullmatch(getattr(plan, field)) is None:
                raise ValueError(f'Invalid {field}')
        if plan.benchmark_version != plan.source_version:
            if (plan.benchmark_version, plan.source_version) != ('0.17.0', '17.0.0'):
                raise ValueError('New releases must use the same benchmark and source version')
        if SLUG.fullmatch(plan.slug) is None:
            raise ValueError('Invalid package slug')
        if not re.fullmatch(re.escape(plan.slug) + r'/[a-z0-9-]+', plan.leaderboard):
            raise ValueError('Leaderboard must belong to the planned dataset')
        return plan

    def manifest(self, root=ROOT):
        return root / 'bench/results' / self.source_version / 'release.json'


def expected_scores(release):
    expected = {}
    for task in release['scores']['tasks'].values():
        if task.get('headline') != 'headline':
            raise ValueError('Publication acceptance requires recorded current scores')
        for model, summary in task['models'].items():
            if summary['graded'] != summary['trials'] or summary['trials'] < 1:
                raise ValueError('Unfinished attempts cannot pass publication acceptance')
            score = summary['score']
            if isinstance(score, bool) or not isinstance(score, (int, float)) or not math.isfinite(score) or not 0 <= score <= 1:
                raise ValueError('Manifest has an invalid recorded score')
            record = expected.setdefault(model, {'tasks': {}, 'trials': 0})
            record['tasks'][task['short']] = summary['score']
            record['trials'] += summary['trials']
    task_count = len(release['tasks'])
    if not expected or any(len(r['tasks']) != task_count for r in expected.values()):
        raise ValueError('Every model must cover every task')
    if sum(r['trials'] for r in expected.values()) != release['trials']:
        raise ValueError('Manifest trial coverage disagrees')
    return expected


def inventory(root=ROOT):
    paths = sorted((root / 'bench/publications').glob('*.json'))
    if not 1 <= len(paths) <= PLANS_MAX:
        raise ValueError('Publication plan inventory exceeds bounds')
    plans = [Plan.load(p) for p in paths]
    sources = [p.source_version for p in plans]
    if len(set(sources)) != len(sources):
        raise ValueError('Duplicate source release plans')
    for manifest in (root / 'bench/results').glob('*/release.json'):
        version = manifest.parent.name
        if VERSION.fullmatch(version) and tuple(map(int, version.split('.'))) >= (0, 17, 0):
            if version not in sources:
                raise ValueError(f'{version}: missing publication plan; package upload is not release completion')
    for plan in plans:
        release = read_json(plan.manifest(root))
        if release['version'] != plan.source_version:
            raise ValueError('Source manifest version differs from publication plan')
        expected_scores(release)
    return plans


def fingerprint(plan, root=ROOT):
    inputs = [plan.__dict__, read_json(plan.manifest(root))]
    return hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest()


if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source-version', required=True)
    args = parser.parse_args()
    paths = sorted((ROOT/'bench/publications').glob('*.json'))
    if len(paths) > PLANS_MAX:
        parser.error('Too many publication plans')
    plans = [Plan.load(path) for path in paths]
    matches = [p for p in plans if p.source_version == args.source_version]
    if len(matches) != 1:
        parser.error('A unique publication plan is required before uploading a release')
    print(matches[0].benchmark_version)
