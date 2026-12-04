"""Reconcile registries, then accept a release only after public readback."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from plan import ROOT, fingerprint, inventory
from receipt import Receipt
import verify
from common import download
import results

# Enough for all models' imported samples, never an inference execution budget.
COMMAND_SECONDS_MAX = 3600
# Pages can build historical exports; the final acceptance gate waits at most 45m.
PAGES_SECONDS_MAX = 2700


def command(args):
    # Child output can contain credentials. Evidence comes from independent readback.
    status = subprocess.run(args, cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=COMMAND_SECONDS_MAX)
    if status.returncode:
        raise ValueError(f'{Path(args[0]).name} failed with exit {status.returncode}; publication is incomplete')


def card(plan, release, path, binary, repair):
    command([binary, 'bench', 'card', '--output', str(path)])
    url = f"https://huggingface.co/datasets/{release['store']['repo']}/raw/main/README.md"
    if download(url) != path.read_bytes():
        if not repair:
            raise ValueError('Hugging Face card is stale')
        if not os.environ.get('HF_TOKEN'):
            raise ValueError('HF_TOKEN is required to repair the dataset card')
        command([binary, 'bench', 'card', '--output', str(path), '--upload'])
    return verify.hf_card(release, path)


def prime(api, client, plan, release, rows, digest, source_digest, repair):
    if repair:
        # Only import when coverage is missing. Existing mismatched evidence fails
        # in the importer instead of deleting or blindly appending samples.
        entries = verify.evaluations.discover(client, plan.slug, api.config.team_id)
        selected = [r for r in entries if (r.get('metadata') or {}).get('benchmark_version') == plan.benchmark_version
                    and (r.get('metadata') or {}).get('environment_version') == plan.environment_version
                    and r.get('show_on_leaderboard')]
        expected = verify.expected_scores(release)
        names = {(r['metadata']['model'] + ' · ' + r['metadata']['harness']) for r in selected}
        if names != set(expected):
            if not os.environ.get('PRIME_API_KEY') or not os.environ.get('PRIME_TEAM_ID'):
                raise ValueError('Explicit Prime credentials are required for result import')
            command([sys.executable, str(ROOT / 'ops/prime/publish.py'), 'results', plan.benchmark_version,
                     '--source-version', plan.source_version, '--environment-version', plan.environment_version,
                     '--slug', plan.slug, '--team', plan.slug.split('/')[0], '--manifest', str(plan.manifest())])
    environment = verify.prime_package(api, plan, source_digest)
    return verify.prime_results(api, client, plan, release, rows, digest, environment)


def pages(plan, release, rows, wait_seconds):
    deadline = time.monotonic() + wait_seconds
    # Fixed bounds also prevent a broken clock from making this an infinite wait.
    for attempt in range(1 + PAGES_SECONDS_MAX // 15):
        try:
            return verify.pages(plan, release, rows)
        except (ValueError, OSError) as error:
            if time.monotonic() >= deadline:
                raise ValueError('Live explorer has not passed release acceptance') from error
            time.sleep(min(15, max(0, deadline - time.monotonic())))
    raise ValueError('Live explorer verification exceeded its attempt limit')


def reconcile(plan, args, api, client):
    target = args.receipts / f'{plan.benchmark_version}.json'
    receipt = Receipt(target, fingerprint(plan))
    source = {}
    def load_source():
        release, rows, url, digest = results.load_release(plan.manifest(), plan.source_version)
        source.update(release=release, rows=rows, digest=digest)
        return {'trials': len(rows), 'url': url, 'sha256': digest}
    receipt.stage('source', load_source)
    release, rows, digest = source['release'], source['rows'], source['digest']
    receipt.stage('harbor', lambda: verify.harbor(plan, release))
    harbor_digest = receipt.value['stages']['harbor']['evidence']['source_digest']
    with tempfile.TemporaryDirectory(prefix='mtx-publication-card-') as temporary:
        path = Path(temporary) / 'README.md'
        receipt.stage('hugging_face', lambda: card(plan, release, path, args.mtx, args.repair))
    receipt.stage('prime', lambda: prime(api, client, plan, release, rows, digest, harbor_digest, args.repair))
    receipt.stage('pages', lambda: pages(plan, release, rows, args.wait_pages))
    receipt.complete()
    print(f'{plan.benchmark_version}: PUBLICATION VERIFIED ({len(rows)} trials)', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--version', help='Public benchmark version; omit to verify all planned releases')
    parser.add_argument('--repair', action='store_true', help='Refresh the HF card and import missing Prime evaluations')
    parser.add_argument('--mtx', default='mtx')
    parser.add_argument('--receipts', type=Path, required=True)
    parser.add_argument('--wait-pages', type=int, default=0)
    args = parser.parse_args()
    if not 0 <= args.wait_pages <= PAGES_SECONDS_MAX:
        parser.error('Pages wait must be between 0 and 2700 seconds')
    plans = inventory()
    if args.version:
        plans = [p for p in plans if p.benchmark_version == args.version]
        if not plans:
            parser.error('No publication plan for this version')
    from prime_cli.core import APIClient
    from prime_evals import EvalsClient
    api = APIClient()
    if not api.config.team_id:
        parser.error('Prime team must be explicitly configured')
    args.receipts.mkdir(parents=True, exist_ok=True)
    with (args.receipts / '.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        for plan in plans:
            reconcile(plan, args, api, EvalsClient(api))


if __name__ == '__main__':
    main()
