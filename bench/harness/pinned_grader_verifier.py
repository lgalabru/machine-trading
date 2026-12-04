"""Explicit, audited grader executable overrides for artifact-only recovery."""
import hashlib
import json
from pathlib import Path
import re

from mtx_verifier import CachedVerifier, DockerEnvironment

# Release graders are about 120 MiB. Fourfold headroom bounds local reads.
GRADER_BYTES_MAX = 512 * 1024 * 1024
READ_BYTES = 1024 * 1024


def executable_digest(path):
    digest = hashlib.sha256()
    with Path(path).open('rb') as source:
        for _ in range(GRADER_BYTES_MAX // READ_BYTES):
            block = source.read(READ_BYTES)
            if not block:
                return digest.hexdigest()
            digest.update(block)
        if source.read(1):
            raise ValueError('grader executable exceeds size bound')
    return digest.hexdigest()


class PinnedGraderVerifier(CachedVerifier):
    def __init__(self, *, grader_path, grader_sha256, grader_revision, cache_root=None, **kwargs):
        if not re.fullmatch(r'[0-9a-f]{64}', grader_sha256):
            raise ValueError('grader_sha256 must be a SHA-256 digest')
        if not re.fullmatch(r'[0-9a-f]{40}', grader_revision):
            raise ValueError('grader_revision must be a full git commit')
        self.grader_path = Path(grader_path)
        self.grader_sha256 = grader_sha256
        self.grader_revision = grader_revision
        if executable_digest(self.grader_path) != grader_sha256:
            raise ValueError('local grader digest mismatch')
        # A different executable must never read another executable's baselines.
        root = Path(cache_root or Path.home() / '.cache/mtx/pinned-verifier')
        super().__init__(cache_root=root / grader_sha256, **kwargs)

    async def verify(self):
        if not isinstance(self.environment, DockerEnvironment):
            raise ValueError('pinned grader requires Docker')
        if '__verifier__' not in self.environment.session_id.lower():
            raise ValueError('refusing a grader override in an agent environment')
        destination = '/usr/local/bin/mtx'
        previous = (await self.command(f'sha256sum {destination}')).split()[0]
        staging = '/tmp/mtx-pinned-grader'
        await self.environment.upload_file(self.grader_path, staging)
        actual = (await self.command(f'sha256sum {staging}')).split()[0]
        if actual != self.grader_sha256:
            raise ValueError('uploaded grader digest mismatch')
        await self.command(f'chmod 755 {staging} && mv {staging} {destination}')
        installed = (await self.command(f'sha256sum {destination}')).split()[0]
        if installed != self.grader_sha256:
            raise ValueError('installed grader digest mismatch')
        audit = {'original_sha256': previous, 'grader_sha256': installed,
                 'grader_revision': self.grader_revision,
                 'reason': 'explicit executable override; published image is unchanged'}
        try:
            return await super().verify()
        finally:
            self.trial_paths.verifier_dir.mkdir(parents=True, exist_ok=True)
            (self.trial_paths.verifier_dir / 'grader-override.json').write_text(
                json.dumps(audit, indent=2) + '\n')
