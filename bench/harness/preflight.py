"""Fail before paid attempts when a worker cannot run or publish the plan."""
import argparse
import asyncio
from dataclasses import asdict
import importlib.metadata
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_release
import models
from evidence_io import read_json, write_json
from worker_profile import Profile, host_capacity

COMMAND_SECONDS = 120
OUTPUT_BYTES_MAX = 1 << 20
MODELS_MAX = 64
TASKS_MAX = 128


def command(arguments, run=subprocess.run):
    result = run(arguments, check=False, capture_output=True, timeout=COMMAND_SECONDS)
    if result.returncode:
        # Commands may echo credentials. Report the executable and status only.
        raise ValueError(f'{arguments[0]} preflight failed with status {result.returncode}')
    if len(result.stdout) > OUTPUT_BYTES_MAX:
        raise ValueError('preflight command output exceeds bound')
    return result.stdout.decode().strip()


def infrastructure(root, profile, run=command):
    release = tomllib.loads((root / 'bench/release.toml').read_text())
    check_release.check(root)
    if not run(['rustc', '--version']).startswith('rustc ' + release['rust'] + ' '):
        raise ValueError('installed Rust differs from release pin')
    if importlib.metadata.version('harbor') != release['harbor']:
        raise ValueError('installed Harbor differs from release pin')
    for arguments in [['docker', 'info', '--format', '{{json .ServerVersion}}'],
                      ['docker', 'compose', 'version', '--short'], ['docker', 'buildx', 'version']]:
        run(arguments)
    cpus, memory_mb = host_capacity()
    slots = profile.capacity(cpus, memory_mb)
    tasks = sorted((root / 'bench/tasks').glob('*/task.toml'))
    if not 1 <= len(tasks) <= TASKS_MAX:
        raise ValueError('task inventory exceeds bound')
    images = set()
    for path in tasks:
        task = tomllib.loads(path.read_text())
        for environment in [task['environment'], task['verifier']['environment']]:
            image = environment['docker_image']
            if '@sha256:' not in image:
                raise ValueError('production images must be pinned by digest')
            run(['docker', 'image', 'inspect', image, '--format', '{{.Id}}'])
            images.add(image)
    return {'version': release['version'], 'harbor': release['harbor'],
            'profile': {**asdict(profile), 'slots': slots}, 'host_cpus': cpus,
            'host_memory_mb': memory_mb, 'images': sorted(images)}


def publishers(selected):
    verified = []
    if 'harbor' in selected:
        from harbor.auth.flows import verify_credential
        async def verify():
            return await asyncio.wait_for(verify_credential(), timeout=60)
        if not asyncio.run(verify()):
            raise ValueError('Harbor publication credential is unavailable or invalid')
        verified.append('harbor')
    if 'hf' in selected:
        if not os.environ.get('HF_TOKEN'):
            raise ValueError('HF_TOKEN is required for the selected publisher')
        command(['hf', 'auth', 'whoami'])
        verified.append('hf')
    if set(verified) != set(selected):
        raise ValueError('unsupported publisher; validate adapter parity before selecting it')
    return verified


def validate_canary(receipt, path, commit, now):
    canary = read_json(path)
    for key in ('version', 'harbor', 'profile', 'images', 'host_cpus', 'host_memory_mb'):
        if canary.get(key) != receipt[key]:
            raise ValueError(f'worker canary differs from planned {key}')
    if canary.get('commit') != commit:
        raise ValueError('worker canary was not run against this commit')
    # A canary is an admission check, not a renewal requirement for active jobs.
    if not 0 <= now - canary.get('checked_at', 0) <= 7 * 24 * 3600:
        raise ValueError('worker canary receipt expired')
    if canary.get('phases') != ['proxy', 'adapter_install', 'oracle_grade', 'checkpoint_replay']:
        raise ValueError('worker canary has incomplete acceptance phases')
    return canary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--publishers', nargs='+', choices=['harbor', 'hf'], default=['harbor', 'hf'])
    parser.add_argument('--models', nargs='+', required=True)
    parser.add_argument('--agents-per-model', type=int, default=1)
    args = parser.parse_args()
    if not 1 <= len(set(args.models)) == len(args.models) <= MODELS_MAX:
        raise ValueError('model inventory must be unique and bounded')
    receipt = infrastructure(args.root, Profile())
    if not 1 <= args.agents_per_model <= 128:
        raise ValueError('agent concurrency exceeds bounds')
    agents = len(args.models) * args.agents_per_model
    tasks = [tomllib.loads(p.read_text()) for p in (args.root/'bench/tasks').glob('*/task.toml')]
    if agents * max(t['environment']['cpus'] for t in tasks) > receipt['host_cpus'] // 4:
        raise ValueError('agent reservations exceed worker headroom; reduce concurrency or distribute models')
    if agents * max(t['environment']['memory_mb'] for t in tasks) > receipt['host_memory_mb'] // 4:
        raise ValueError('agent memory reservations exceed worker headroom')
    receipt['agents_per_model'] = args.agents_per_model
    commit = command(['git', '-C', str(args.root), 'rev-parse', 'HEAD'])
    canary_path = os.environ.get('MTX_BENCH_CANARY_RECEIPT')
    if not canary_path:
        raise ValueError('run bench/harness/canary.py on this worker before admitting paid attempts')
    validate_canary(receipt, Path(canary_path), commit, time.time())
    receipt['publishers'] = publishers(args.publishers)
    check_release.published(args.root, receipt['version'])
    if models.preflight(args.models):
        raise ValueError('model preflight failed; no benchmark attempt admitted')
    receipt['models'] = [{'alias': name, 'model': models.entry(name)['model'],
                          'route': models.entry(name)['route']} for name in args.models]
    receipt['commit'] = commit
    receipt['checked_at'] = time.time()
    receipt['canary'] = str(Path(canary_path).resolve())
    args.output.parent.mkdir(parents=True, exist_ok=True)
    write_json(args.output, receipt)
    print(json.dumps({'preflight': 'passed', 'receipt': str(args.output), 'version': receipt['version']}))


if __name__ == '__main__':
    main()
