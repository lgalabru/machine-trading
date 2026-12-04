"""Harbor verifier with private baseline reuse and a worker-wide grading cap."""
import asyncio
import hashlib
import json
import os
import re
from pathlib import Path
import shlex
import shutil
import tempfile

from harbor.environments.docker.docker import DockerEnvironment
from harbor.verifier.verifier import Verifier
from verifier_cache import LOCK_SECONDS_MAX, EVIDENCE, configure_slots, manifest, permit, restore_evidence, validate
from verifier_resources import resize
from grading_state import execute, track


class CachedVerifier(Verifier):
    def __init__(self, *, grading_slots=24, cache_root=None, execution_timeout_sec=None, memory_mb=12288, queue_timeout_sec=600, workers=None, **kwargs):
        # Published mtx images contain their immutable test script.
        super().__init__(skip_tests_upload=True, **kwargs)
        self.execution_timeout_sec = execution_timeout_sec or self.task.config.verifier.timeout_sec
        if not self.task.config.verifier.timeout_sec <= self.execution_timeout_sec <= 24 * 3600:
            raise ValueError("execution budget must cover the task and remain within 24 hours")
        if not 12288 <= memory_mb <= 262144:
            raise ValueError("verifier memory must be between 12 and 256 GiB")
        self.memory_mb = memory_mb
        if workers is not None and not 1 <= workers <= 16:
            raise ValueError('grader workers must be between 1 and 16')
        self.workers = workers
        if not 1 <= queue_timeout_sec <= 3600:
            raise ValueError("grading queue wait must be between 1 and 3600 seconds")
        self.queue_timeout_sec = queue_timeout_sec
        self.grading_slots = int(grading_slots)
        if not 1 <= self.grading_slots <= 128:
            raise ValueError("grading_slots must be between 1 and 128")
        self.cache_root = Path(cache_root or Path.home() / ".cache/mtx/verifier")
        self.cache_root.mkdir(parents=True, exist_ok=True, mode=0o700)
        if self.cache_root.stat().st_mode & 0o077:
            raise ValueError("verifier cache must be private to the worker user")

    async def command(self, command):
        result = await self.environment.exec(command=command, user="root", timeout_sec=60)
        if result.return_code != 0:
            raise RuntimeError("verifier cache preparation failed")
        # Harbor represents successful commands with no output as None.
        return result.stdout.strip() if result.stdout is not None else ""

    async def verify(self):
        return await track(self.trial_paths.verifier_dir, self.execution_timeout_sec, self.verify_cached)

    async def verify_cached(self):
        if not isinstance(self.environment, DockerEnvironment):
            raise ValueError("cached verifier requires a separate Docker environment")
        session = self.environment.session_id.lower()
        if "__verifier__" not in session:
            raise ValueError("refusing to expose anchors in an agent environment")
        await configure_slots(self.cache_root, self.grading_slots)
        script = await self.command("cat /tests/test.sh")
        if self.workers is not None:
            script = await self.prepare_workers(script)
        if len(script) > 65536:
            raise ValueError("verifier script exceeds bound")
        anchors = re.findall(r"--(?:reference|informed)\s+(/opt/mtx/anchors/[a-z0-9-]+)", script)
        if len(anchors) != 2:
            raise ValueError("expected exactly two published anchors")
        check = await self.environment.exec(
            command=" && ".join("test -f " + shlex.quote(path + "/bot.wasm") for path in anchors),
            user="root", timeout_sec=60,
        )
        if check.return_code == 1:
            async with permit(self.cache_root / "slots", self.grading_slots, wait_seconds=self.queue_timeout_sec):
                await asyncio.to_thread(resize, session + "-main-1", self.memory_mb << 20)
                result = await self.execute_grade()
            self.audit(None, False, "native process anchors require fresh grading")
            return result
        if check.return_code != 0:
            raise RuntimeError("could not inspect anchor components")
        seed = os.environ.get("MTX_EVAL_SEED", "")
        if not seed:
            raise ValueError("MTX_EVAL_SEED is required")
        seed_digest = hashlib.sha256(seed.encode()).hexdigest()
        identity = await self.command("sha256sum /tests/test.sh; command -v mtx")
        key = hashlib.sha256((self.task.config.model_dump_json() + identity + seed_digest).encode()).hexdigest()
        executable = identity.splitlines()[-1]
        # Cold readers compute independently. Only atomic publication holds a
        # cache lock, so a slow grade cannot block unrelated work for hours.
        return await self.grade_with_permit(key, seed_digest, executable, session)

    async def prepare_workers(self, script):
        from worker_profile import parallel_script
        from verifier_resources import docker
        container = self.environment.session_id.lower() + '-main-1'
        limits = json.loads(await asyncio.to_thread(docker, 'inspect', container))[0]['HostConfig']
        if limits['NanoCpus'] != self.workers * 1_000_000_000:
            raise ValueError('verifier CPU allocation differs from worker profile')
        if limits['Memory'] < self.memory_mb << 20:
            raise ValueError('verifier memory differs from worker profile')
        updated = parallel_script(script, self.workers)
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'test.sh'
            path.write_text(updated + '\n')
            await self.environment.upload_file(path, '/tests/test.sh')
        assert await self.command('cat /tests/test.sh') == updated
        return updated

    async def execute_grade(self):
        # Queue waits do not consume the published task's grading budget.
        return await execute(self.trial_paths.verifier_dir, self.execution_timeout_sec, super().verify)

    async def grade_with_permit(self, key, seed_digest, executable, session):
        async with permit(self.cache_root / "slots", self.grading_slots, wait_seconds=self.queue_timeout_sec):
            await asyncio.to_thread(resize, session + "-main-1", self.memory_mb << 20)
            return await self.cached_grade(key, seed_digest, executable)

    async def cached_grade(self, key, seed_digest, executable):
        destination = self.cache_root / key
        hit = destination.exists()
        if hit:
            await asyncio.to_thread(validate, destination, seed_digest)
            await self.environment.upload_file(destination / "anchors.json", "/tests/.mtx-anchors.json")
        flag = "--anchors-from" if hit else "--anchors-out"
        with tempfile.TemporaryDirectory(dir=self.cache_root) as temporary:
            staging = Path(temporary)
            wrapper = staging / "mtx"
            wrapper.write_text(
                "#!/bin/sh\nset -eu\n[ \"$1\" = grade ] || exit 64\n"
                f"exec {shlex.quote(executable)} \"$@\" {flag} /tests/.mtx-anchors.json\n"
            )
            await self.command("mkdir -m 700 /tmp/mtx-verifier-bin")
            await self.environment.upload_file(wrapper, "/tmp/mtx-verifier-bin/mtx")
            await self.command("chmod 700 /tmp/mtx-verifier-bin/mtx")
            self.override_env["PATH"] = "/tmp/mtx-verifier-bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
            result = await self.execute_grade()
            wrapper.unlink()
            if hit:
                await asyncio.to_thread(restore_evidence, destination, self.trial_paths.verifier_dir)
            else:
                async with permit(self.cache_root / "locks" / key, wait_seconds=60):
                    if destination.exists():
                        await asyncio.to_thread(validate, destination, seed_digest)
                    else:
                        await self.save_cache(staging, destination, seed_digest)
        self.audit(key, hit, "component anchors")
        return result

    def audit(self, key, hit, reason):
        audit = {"anchor_cache_hit": hit, "anchor_cache_key": key, "grading_slots": self.grading_slots,
                 "verifier_memory_mb": self.memory_mb, "workers": self.workers, "reason": reason}
        (self.trial_paths.verifier_dir / "cache.json").write_text(json.dumps(audit, indent=2) + "\n")

    async def save_cache(self, staging, destination, seed_digest):
        await self.environment.download_file("/tests/.mtx-anchors.json", staging / "anchors.json")
        for relative in EVIDENCE:
            source = self.trial_paths.verifier_dir / relative
            if source.is_dir():
                await asyncio.to_thread(shutil.copytree, source, staging / relative)
        entries = await asyncio.to_thread(manifest, staging)
        (staging / "manifest.json").write_text(json.dumps(entries, sort_keys=True))
        await asyncio.to_thread(validate, staging, seed_digest)
        staging.rename(destination)
        assert destination.is_dir()
