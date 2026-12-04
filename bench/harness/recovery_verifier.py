"""Explicit resource and wall-time budgets for artifact-only verifier recovery."""
import asyncio
import hashlib
import json
import os
from pathlib import Path
import re
import tempfile
from verifier_cache import validate, restore_evidence
from grading_state import execute, track

from harbor.verifier.verifier import Verifier
from mtx_verifier import DockerEnvironment
from pinned_grader_verifier import executable_digest
from verifier_resources import docker

# Recovery may finish a slow strategy, but cannot run without an upper bound.
TIMEOUT_SECONDS_MAX = 24 * 3600
WORKERS_MAX = 16
SCRIPT_BYTES_MAX = 65536


def parallel_script(script, workers):
    assert 1 <= workers <= WORKERS_MAX
    if len(script.encode()) > SCRIPT_BYTES_MAX:
        raise ValueError('verifier script exceeds size bound')
    for flag in ('--anchor-jobs', '--jobs'):
        pattern = rf'(?<!\S){flag}\s+4(?=\s|$)'
        script, count = re.subn(pattern, f'{flag} {workers}', script)
        if count != 1:
            raise ValueError(f'expected exactly one published {flag} 4')
    return script


class RecoveryVerifier(Verifier):
    def __init__(self, *, grader_path, grader_sha256, grader_revision,
                 workers, execution_timeout_sec, anchors_directory=None, **kwargs):
        super().__init__(skip_tests_upload=True, **kwargs)
        if not re.fullmatch(r'[0-9a-f]{64}', grader_sha256):
            raise ValueError('invalid grader digest')
        if not re.fullmatch(r'[0-9a-f]{40}', grader_revision):
            raise ValueError('invalid grader revision')
        if not 1 <= workers <= WORKERS_MAX:
            raise ValueError('unsupported worker count')
        if not self.task.config.verifier.timeout_sec <= execution_timeout_sec <= TIMEOUT_SECONDS_MAX:
            raise ValueError('recovery budget must cover the task and remain bounded')
        self.grader_path = Path(grader_path)
        if executable_digest(self.grader_path) != grader_sha256:
            raise ValueError('local grader digest mismatch')
        self.grader_sha256 = grader_sha256
        self.grader_revision = grader_revision
        self.workers = workers
        self.execution_timeout_sec = execution_timeout_sec
        self.anchors_directory = Path(anchors_directory) if anchors_directory else None

    async def command(self, command):
        result = await self.environment.exec(command=command, user='root', timeout_sec=60)
        if result.return_code != 0:
            raise RuntimeError('recovery preparation command failed')
        return (result.stdout or '').strip()

    async def prepare(self):
        if not isinstance(self.environment, DockerEnvironment):
            raise ValueError('recovery requires a separate Docker verifier')
        session = self.environment.session_id.lower()
        if '__verifier__' not in session:
            raise ValueError('refusing to modify an agent environment')
        limits = json.loads(await asyncio.to_thread(docker, 'inspect', session + '-main-1'))[0]['HostConfig']
        if limits['NanoCpus'] != self.workers * 1_000_000_000:
            raise ValueError('container CPU allocation differs from worker budget')
        # Each concurrent session allows 2 GiB, plus 4 GiB for grader overhead.
        if limits['Memory'] < (2 * self.workers + 4) << 30:
            raise ValueError('insufficient verifier memory for worker budget')
        previous = (await self.command('sha256sum /usr/local/bin/mtx')).split()[0]
        await self.environment.upload_file(self.grader_path, '/tmp/mtx-recovery-grader')
        actual = (await self.command('sha256sum /tmp/mtx-recovery-grader')).split()[0]
        if actual != self.grader_sha256:
            raise ValueError('uploaded grader digest mismatch')
        await self.command('chmod 755 /tmp/mtx-recovery-grader && mv /tmp/mtx-recovery-grader /usr/local/bin/mtx')
        assert (await self.command('sha256sum /usr/local/bin/mtx')).split()[0] == self.grader_sha256
        original = await self.command('cat /tests/test.sh')
        updated = parallel_script(original, self.workers)
        if self.anchors_directory is not None:
            seed = os.environ.get('MTX_EVAL_SEED', '')
            if not seed:
                raise ValueError('anchor reuse requires the evaluation seed')
            await asyncio.to_thread(validate, self.anchors_directory, hashlib.sha256(seed.encode()).hexdigest())
            await self.environment.upload_file(self.anchors_directory / 'anchors.json', '/tests/.mtx-anchors.json')
            # The grader checks executable, snapshot, scenarios, rules and anchor hashes.
            updated = updated.replace('mtx grade ', 'mtx grade --anchors-from /tests/.mtx-anchors.json ', 1)
            if '--anchors-from /tests/.mtx-anchors.json' not in updated:
                raise ValueError('expected published grade command')
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'test.sh'
            path.write_text(updated + '\n')
            await self.environment.upload_file(path, '/tests/test.sh')
        assert await self.command('cat /tests/test.sh') == updated
        return {'original_sha256': previous, 'grader_sha256': actual,
                'grader_revision': self.grader_revision, 'workers': self.workers,
                'execution_timeout_sec': self.execution_timeout_sec,
                'anchor_cache_used': self.anchors_directory is not None,
                'original_script_sha256': hashlib.sha256(original.encode()).hexdigest(),
                'recovery_script_sha256': hashlib.sha256(updated.encode()).hexdigest(),
                'reason': 'artifact-only recovery; only concurrency and execution budget change'}

    async def verify(self):
        return await track(self.trial_paths.verifier_dir, self.execution_timeout_sec, self.verify_recovery)

    async def verify_recovery(self):
        audit = await self.prepare()
        self.trial_paths.verifier_dir.mkdir(parents=True, exist_ok=True)
        record = self.trial_paths.verifier_dir / 'grader-override.json'
        record.write_text(json.dumps(audit, indent=2) + '\n')
        try:
            result = await execute(self.trial_paths.verifier_dir, self.execution_timeout_sec, super().verify)
            if self.anchors_directory is not None:
                await asyncio.to_thread(restore_evidence, self.anchors_directory, self.trial_paths.verifier_dir)
            return result
        finally:
            (self.trial_paths.verifier_dir / 'grader-override.json').write_text(
                json.dumps(audit, indent=2) + '\n')
