"""Verifier-only resources and persistent private checkpoints, before startup."""
import hashlib
import fcntl
from dataclasses import asdict
from pathlib import Path
import re

from harbor.environments.docker.docker import DockerEnvironment
from verifier_cache import configure_slots, permit
from worker_profile import Profile, host_capacity
from evidence_io import read_json, write_json

CHECKPOINT_TARGET = '/mtx-private-checkpoints'
# Admission waits outside grader execution; the runner grants 16 hours to startup.
QUEUE_SECONDS = 12 * 3600


class WorkerEnvironment(DockerEnvironment):
    def __init__(self, *, session_id, trial_paths, workers=8, memory_mb=65536,
                 grading_slots=None, checkpoint_root=None, checkpoint_identity=None, agent_memory_mb=16384, **kwargs):
        self._grading_permit = None
        self._worker_profile = None
        self._private_root = None
        self._checkpoint = None
        profile = Profile(workers, memory_mb, grading_slots, agent_memory_mb)
        if not 6144 <= agent_memory_mb <= 65536:
            raise ValueError('agent memory must be between 6 and 64 GiB')
        if '__verifier__' in session_id:
            slots = profile.capacity(*host_capacity())
            root = Path(checkpoint_root or Path.home() / '.cache/mtx/worker').resolve()
            root.mkdir(parents=True, exist_ok=True, mode=0o700)
            if root.stat().st_mode & 0o077:
                raise ValueError('worker checkpoint root must be private')
            with (root / '.profile-lock').open('a') as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                contract = {**asdict(profile), 'slots': slots}
                saved = root / 'profile.json'
                if saved.exists() and read_json(saved) != contract:
                    raise ValueError('worker profile differs from active pool; use a separate root')
                if not saved.exists():
                    write_json(saved, contract)
            identity = checkpoint_identity or session_id.split('__verifier__', 1)[0]
            if not re.fullmatch(r'[A-Za-z0-9_-]{1,128}', identity):
                raise ValueError('invalid checkpoint attempt identity')
            checkpoint = root / 'sessions' / hashlib.sha256(identity.encode()).hexdigest()
            checkpoint.mkdir(parents=True, exist_ok=True, mode=0o700)
            if checkpoint.stat().st_mode & 0o077:
                raise ValueError('attempt checkpoint directory must be private')
            # An explicit mount: Harbor binds `auto_mounts` to the host only
            # with auto_mounting=True (off by default), so a checkpoint there
            # never reached the grader, which then refused the unmounted,
            # world-readable directory it found instead.
            mounts = list(kwargs.pop('mounts', []) or [])
            taken = mounts + list(kwargs.get('auto_mounts') or [])
            if any(mount['target'] == CHECKPOINT_TARGET for mount in taken):
                raise ValueError('checkpoint mount conflicts with caller mounts')
            mounts.append({'type': 'bind', 'source': str(checkpoint), 'target': CHECKPOINT_TARGET})
            kwargs.update(mounts=mounts, override_cpus=workers, override_memory_mb=memory_mb)
            persistent = dict(kwargs.pop('persistent_env', {}) or {})
            persistent['MTX_SESSION_CHECKPOINT_DIR'] = CHECKPOINT_TARGET
            kwargs['persistent_env'] = persistent
            self._worker_profile, self._private_root = (profile, slots), root
            self._checkpoint = checkpoint
        else:
            kwargs['override_memory_mb'] = agent_memory_mb
        super().__init__(session_id=session_id, trial_paths=trial_paths, **kwargs)

    async def start(self, force_build=False):
        if self._worker_profile is not None:
            profile, slots = self._worker_profile
            await configure_slots(self._private_root, slots)
            held = permit(self._private_root / 'slots', slots, wait_seconds=QUEUE_SECONDS)
            await held.__aenter__()
            self._grading_permit = held
        try:
            started = await super().start(force_build=force_build)
            if self._checkpoint is not None:
                await self.make_checkpoint_private()
            return started
        except BaseException:
            await self.release_permit()
            raise

    async def make_checkpoint_private(self):
        """Close the checkpoint again after Harbor's start opened it.

        Harbor's start runs `chmod 777` on every writable mount (its
        ensure_dirs), and the grader refuses a checkpoint any other user
        can read. The bind mount is the host directory itself, so the
        host's mode says whether the grader will see 0700.
        """
        result = await self.exec(f'chmod 700 {CHECKPOINT_TARGET}', user='root')
        if result.return_code != 0:
            raise ValueError('could not make the checkpoint mount private')
        if self._checkpoint.stat().st_mode & 0o077:
            raise ValueError('checkpoint mount is still readable by other users')

    async def release_permit(self):
        held, self._grading_permit = self._grading_permit, None
        if held is not None:
            await held.__aexit__(None, None, None)
        assert self._grading_permit is None

    async def stop(self, delete=True):
        try:
            return await super().stop(delete=delete)
        finally:
            await self.release_permit()
