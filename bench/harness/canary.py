"""No-inference acceptance run through the installed adapter and real grader."""
import argparse
import asyncio
import os
from pathlib import Path
import secrets
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from evidence_io import read_json, write_json
from managed_job import ManagedJob
from preflight import infrastructure, publishers, command
from worker_profile import Profile
from release_version import requires_worker_canary
from harbor.models.job.config import JobConfig

# One complete reference attempt per task and one artifact-only replay, bounded.
CANARY_SECONDS_MAX = 48 * 3600
RECORDS_MAX = 10000


def configuration(root, output, receipt, name):
    return {'job_name': name, 'jobs_dir': str(output), 'n_attempts': 1,
            'n_concurrent_trials': min(4, receipt['profile']['slots']), 'quiet': True,
            'verifier_timeout_multiplier': 8, 'environment_build_timeout_multiplier': 32,
            'tasks': [{'path': str(p.parent)} for p in sorted((root/'bench/tasks').glob('*/task.toml'))],
            'agents': [{'name': 'oracle'}],
            'environment': {'import_path': 'worker_environment:WorkerEnvironment',
                'kwargs': {'checkpoint_root': str(output/'.private'),
                           'grading_slots': receipt['profile']['slots']}},
            'verifier': {'import_path': 'mtx_verifier:CachedVerifier', 'kwargs': {
                'workers': 8, 'memory_mb': 65536, 'execution_timeout_sec': 86400,
                'grading_slots': receipt['profile']['slots'], 'cache_root': str(output/'.anchors')}}}


async def run(config):
    job = await ManagedJob.create(JobConfig.model_validate(config))
    async with asyncio.timeout(CANARY_SECONDS_MAX):
        await job.run()
    return job.job_dir


def rewards(directory, expected):
    result = {}
    paths = list(directory.glob('*/result.json'))
    if len(paths) != expected:
        raise ValueError('canary attempt coverage differs from task inventory')
    for path in paths:
        record = read_json(path)
        if record.get('exception_info') or not record.get('finished_at'):
            raise ValueError(f'canary failed: inspect {path.parent.name}')
        reward = read_json(path.parent/'verifier/reward.json')
        task = record['task_name']
        if task in result or not reward:
            raise ValueError('duplicate or empty canary score')
        result[task] = reward
    assert len(result) == expected
    return result


def checkpoints(directory):
    records = list((directory/'.private/sessions').rglob('*.json'))
    if not 1 <= len(records) <= RECORDS_MAX:
        raise ValueError('no persistent component checkpoints or inventory exceeds bound')
    return {str(p.relative_to(directory)): (p.stat().st_size, p.stat().st_mtime_ns) for p in records}


async def verify(root, output, receipt):
    for test in ('test_usage_log.py', 'test_hermes_lifecycle.py'):
        command([sys.executable, '-I', str(root/'bench/harness'/test)])
    config = configuration(root, output, receipt, 'reference')
    installation = configuration(root, output, receipt, 'adapter-install')
    installation['install_only'] = True
    installation['tasks'] = installation['tasks'][:1]
    installation['agents'] = [{'import_path': 'mtx_hermes:Hermes', 'model_name': 'custom/synthetic',
        'base_url': 'http://127.0.0.1:1/synthetic', 'model_api_key_name': 'MTX_PROXY_TOKEN',
        'kwargs': {'version': __import__('tomllib').loads((root/'bench/release.toml').read_text())['hermes']}}]
    os.environ['MTX_PROXY_TOKEN'] = 'synthetic-canary-token-no-provider-access'
    installed = await run(installation)
    install_results = list(installed.glob('*/result.json'))
    if len(install_results) != 1 or read_json(install_results[0]).get('exception_info'):
        raise ValueError('actual Hermes installation canary failed')
    first = await run(config)
    expected = rewards(first, len(config['tasks']))
    before = checkpoints(output)
    config['job_name'] = 'replay'
    config['source_jobs'] = [{'action': 'regrade', 'type': 'local', 'path': str(first)}]
    replay = await run(config)
    if rewards(replay, len(config['tasks'])) != expected:
        raise ValueError('checkpoint replay changed scores')
    if checkpoints(output) != before:
        raise ValueError('replay rewrote checkpoints instead of reusing completed work')
    return ['proxy', 'adapter_install', 'oracle_grade', 'checkpoint_replay']


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    receipt = infrastructure(args.root, Profile())
    if not requires_worker_canary(receipt['version']):
        raise ValueError('production checkpoint canary requires released 0.18.0 or newer images')
    receipt['publishers'] = publishers(['harbor', 'hf'])
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False, mode=0o700)
    os.environ['MTX_EVAL_SEED'] = secrets.token_hex(32)
    # Keep interrupted canaries recoverable without exposing their hidden draw.
    seed = output/'.seed'; seed.write_text(os.environ['MTX_EVAL_SEED']); seed.chmod(0o600)
    write_json(output/'batch.json', {'guarded': False, 'canary': True, 'graceful': True})
    receipt['phases'] = asyncio.run(verify(args.root, output, receipt))
    receipt['commit'] = command(['git', '-C', str(args.root), 'rev-parse', 'HEAD'])
    receipt['checked_at'] = time.time()
    write_json(output/'canary.json', receipt)
    print(f'Canary passed: export MTX_BENCH_CANARY_RECEIPT={output / "canary.json"}')


if __name__ == '__main__':
    main()
