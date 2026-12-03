"""Resume a drained managed batch with its original seed, proxy URL and job plans."""
import os
from itertools import islice
from pathlib import Path
import secrets
import signal
import subprocess
import sys
import time
from urllib.parse import urlsplit
sys.path.insert(0, str(Path(__file__).resolve().parent))
import models
from managed_job import JOBS_MAX, State, acquire, check_existing, read_json, request, write_json

# Matches the managed scheduler's admission window. A timeout never kills trials.
SUPERVISE_SECONDS_MAX = 72 * 3600
PROXY_START_POLLS_MAX = 50
PROXY_STOP_SECONDS = 30


def private_text(path, maximum):
    with path.open() as source:
        value = source.read(maximum + 1)
    if len(value) > maximum:
        raise ValueError(f'{path.name} exceeds size bound')
    return value.strip()


def validate_batch(batch):
    metadata = read_json(batch / 'batch.json')
    if (batch / '.stopped').exists() or (batch / '.quarantined').exists():
        raise ValueError('batch has a quota or quarantine stop; resolve it before resuming')
    if not metadata.get('graceful') or not (batch / '.mtx-stopped').exists():
        raise ValueError('batch has not finished a managed shutdown')
    jobs = sorted(islice(batch.glob('*/config.json'), JOBS_MAX + 1))
    if not 1 <= len(jobs) <= JOBS_MAX or len(jobs) != len(metadata['models']):
        raise ValueError('batch job inventory does not match its model plan')
    for path in jobs:
        directory = path.parent
        with acquire(directory / '.mtx-lock'):
            if not (directory / '.mtx-plan.json').exists():
                raise ValueError('job has no saved managed plan')
            state = read_json(directory / '.mtx-state.json')['state']
            if state not in (State.DRAINED, State.COMPLETE):
                raise ValueError('job is not drained or complete')
            check_existing(directory)
    return metadata, jobs


def start_proxy(batch, names, environment):
    url = private_text(batch / '.proxy', 1024)
    parsed = urlsplit(url)
    if parsed.scheme != 'http' or parsed.path or not parsed.hostname or not parsed.port:
        raise ValueError('invalid original proxy address')
    ready = batch / '.proxy-resume'
    with ready.open('w') as output, (batch / 'proxy.log').open('a') as log:
        process = subprocess.Popen([sys.executable, str(Path(__file__).with_name('key_proxy.py')),
            '--host', parsed.hostname, '--port', str(parsed.port), *names],
            env=environment, stdout=output, stderr=log)
    try:
        for _ in range(PROXY_START_POLLS_MAX):
            if process.poll() is not None:
                raise RuntimeError('proxy startup failed; see proxy.log')
            if private_text(ready, 1024) == url:
                return process
            time.sleep(0.2)
        raise TimeoutError('proxy did not become ready')
    except BaseException:
        if process.poll() is None:
            process.terminate()
        process.wait(timeout=PROXY_STOP_SECONDS)
        raise


def child_environment(config, environment, routes):
    agents = config.get('agents', [])
    if len(agents) != 1:
        raise ValueError('batch resume requires one agent per model job')
    child = environment.copy()
    agent = agents[0]
    if agent.get('model_api_key_name') == 'MTX_PROXY_TOKEN':
        route = urlsplit(agent['base_url']).path.strip('/')
        if route not in routes:
            raise ValueError('saved model route differs from the batch model plan')
        import hashlib
        import hmac
        child['MTX_PROXY_TOKEN'] = hmac.new(environment['MTX_PROXY_SECRET'].encode(), route.encode(), hashlib.sha256).hexdigest()
        for key in models.key_names():
            child.pop(key, None)
    child.pop('MTX_PROXY_SECRET', None)
    return child


def supervise(batch, configurations):
    children = []
    try:
        launch_failed = False
        for path, child in configurations:
            log = path.parent / 'managed-resume.log'
            with log.open('a') as output:
                try:
                    children.append(subprocess.Popen([sys.executable,
                        str(Path(__file__).with_name('managed_job.py')), 'resume', str(path.parent)],
                        env=child, stdout=output, stderr=subprocess.STDOUT))
                except OSError as error:
                    print(f'Job launch failed: {error}', file=sys.stderr)
                    launch_failed = True
                    request(batch)
                    break
        for _ in range(SUPERVISE_SECONDS_MAX):
            if all(child.poll() is not None for child in children):
                return [child.returncode for child in children] + ([1] if launch_failed else [])
            time.sleep(1)
        request(batch)
        raise TimeoutError('supervisor deadline reached; draining workers remain alive')
    except BaseException:
        request(batch)
        # Leave the proxy available while any admitted work is still alive.
        raise


def main():
    if len(sys.argv) != 2:
        raise SystemExit('usage: resume_batch.py BATCH')
    batch = Path(sys.argv[1]).resolve(strict=True)
    with acquire(batch / '.mtx-batch-lock'):
        metadata, jobs = validate_batch(batch)
        environment = os.environ.copy()
        seed = private_text(batch / '.seed', 4096)
        if len(seed) < 32:
            raise ValueError('missing original evaluation seed')
        environment.update(MTX_EVAL_SEED=seed, MTX_PROXY_USAGE=str(batch / 'usage.jsonl'),
                           MTX_AGENT_TIMEOUT_MULTIPLIER=str(metadata['timeout_multiplier']))
        names = [name.removeprefix('hermes:') for name in metadata['models'] if not name.startswith('native:')]
        routes = {models.entry(name)['route'] for name in names}
        environment['MTX_PROXY_SECRET'] = secrets.token_hex(32)
        configurations = [(path, child_environment(read_json(path), environment, routes)) for path in jobs]
        (batch / '.mtx-drain').unlink(missing_ok=True)
        for number in (signal.SIGINT, signal.SIGTERM):
            signal.signal(number, lambda *_: request(batch))
        proxy = start_proxy(batch, names, environment) if names else None
        (batch / '.mtx-stopped').unlink()
        codes = supervise(batch, configurations)
        if proxy is not None:
            proxy.terminate()
            proxy.wait(timeout=PROXY_STOP_SECONDS)
        write_json(batch / '.mtx-stopped', {'stopped_at': time.time(), 'job_exit_codes': codes})
        if any(code not in (0, 75) for code in codes):
            raise SystemExit('a resumed job failed; inspect managed-resume.log')
        print('Batch drained safely.' if 75 in codes else 'All saved jobs completed.')


if __name__ == '__main__':
    main()
