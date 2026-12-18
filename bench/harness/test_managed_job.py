"""Drain retains active work and resumes exact unfinished attempts without inference."""
import asyncio
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, patch
sys.path.insert(0, str(Path(__file__).resolve().parent))
os.environ['HARBOR_TELEMETRY'] = '0'
from managed_job import ManagedJob, Drained, State, acquire, read_json, request
from harbor.models.job.config import JobConfig
from harbor.models.task.id import LocalTaskId
from harbor.models.trial.config import AgentConfig, EnvironmentConfig, TaskConfig
from harbor.models.trial.result import AgentInfo, TrialResult
from harbor.models.verifier.result import VerifierResult

# Deadlocks fail the test instead of hanging CI.
TEST_SECONDS = 10


class DrainTests(unittest.IsolatedAsyncioTestCase):
    async def make_job(self, root, attempts=4):
        task = root / 'task'
        task.mkdir(exist_ok=True)
        (task / 'tests').mkdir(exist_ok=True)
        (task / 'tests/test.sh').write_text('#!/bin/sh\nexit 1\n')
        (task / 'instruction.md').write_text('Synthetic drain fixture. No agent calls.\n')
        (task / 'task.toml').write_text('schema_version = "1.4"\n[task]\nname="synthetic/drain"\nversion="1.0.0"\n[environment]\ndocker_image="unused-synthetic-image"\n')
        config = JobConfig(job_name='job', jobs_dir=root / 'jobs', n_attempts=attempts,
            n_concurrent_trials=2, quiet=True, agents=[AgentConfig(name='nop')],
            tasks=[TaskConfig(path=task)])
        return await ManagedJob.create(config)

    def executor(self, job, started, release):
        async def execute(config):
            started.append(config.trial_name)
            await release.wait()
            directory = config.trials_dir / config.trial_name
            directory.mkdir()
            (directory / 'config.json').write_text(config.model_dump_json())
            result = TrialResult(task_name='synthetic/drain', trial_name=config.trial_name,
                trial_uri=directory.as_uri(), task_id=LocalTaskId(path=config.task.path),
                task_checksum='synthetic', config=config, agent_info=AgentInfo(name='nop', version='test'),
                verifier_result=VerifierResult(rewards={'reward': 1}), finished_at=datetime.now(timezone.utc))
            (directory / 'result.json').write_text(result.model_dump_json())
            (directory / 'trajectory.txt').write_text('original trajectory and cost evidence')
            await job._on_trial_completed(SimpleNamespace(result=result, timestamp=datetime.now(timezone.utc)))
            return result
        return execute

    def test_a_registry_task_is_graded_from_its_downloaded_copy(self):
        # A dataset's task has a name, no path: Harbor downloads it before
        # the job is built, and the managed plan reads its budget there.
        task = TaskConfig(name='solana-foundation/backrun-sol-usdc', ref='0.18.2')
        local = TaskConfig(path=Path('/tasks/backrun-sol-usdc'))
        download = SimpleNamespace(path=Path('/cache/backrun-sol-usdc'))
        job = SimpleNamespace(_task_download_results={task.get_task_id(): download})
        self.assertEqual(ManagedJob._local_task_dir(job, task), download.path)
        self.assertEqual(ManagedJob._local_task_dir(job, local), local.path)
        self.assertIsNone(ManagedJob._local_task_dir(SimpleNamespace(), task))

    def test_each_replay_gets_its_own_source_checkpoint_identity(self):
        # A job's trials share one environment config: an identity written
        # into it would give every replay the last source's checkpoints.
        shared = EnvironmentConfig(import_path='worker_environment:WorkerEnvironment', kwargs={'workers': 8})
        sources = ['backrun-sol-usdc__aaaaaaa', 'weekend-gap-spcx__bbbbbbb']
        configs = [SimpleNamespace(environment=shared, is_regrade=True, trial_name=f'replay-{index}',
                                   source_trial=SimpleNamespace(path=Path('/jobs/reference') / name),
                                   verifier=SimpleNamespace(import_path=None),
                                   model_dump=lambda mode=None: {})
                   for index, name in enumerate(sources)]
        with tempfile.TemporaryDirectory() as folder:
            job = SimpleNamespace(_trial_configs=configs, job_dir=Path(folder))
            with patch('managed_job.write_json'):
                ManagedJob._restore_plan(job)
        self.assertEqual([c.environment.kwargs['checkpoint_identity'] for c in configs], sources)
        self.assertEqual([c.environment.kwargs['workers'] for c in configs], [8, 8])
        self.assertNotIn('checkpoint_identity', shared.kwargs)

    async def test_drain_finishes_active_and_resume_runs_only_original_pending_names(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            job = await self.make_job(root)
            planned = {c.trial_name for c in job._trial_configs}
            started = []; release = asyncio.Event()
            job._trial_queue._execute_trial_with_retries = self.executor(job, started, release)
            task = asyncio.create_task(job.run())
            for _ in range(100):
                if len(started) == 2:break
                await asyncio.sleep(0)
            self.assertEqual(len(started), 2)
            request(job.job_dir)
            request(job.job_dir)
            self.assertFalse(task.done())
            release.set()
            with self.assertRaises(Drained):
                await asyncio.wait_for(task, TEST_SECONDS)
            self.assertEqual(len(started), 2)
            self.assertEqual(read_json(job.job_dir / '.mtx-state.json')['state'], State.DRAINED)
            self.assertIsNone(read_json(job.job_dir / 'result.json')['finished_at'])
            snapshots = {p: p.read_bytes() for name in started for p in (job.job_dir/name).iterdir()}
            resumed = await self.make_job(root)
            self.assertEqual({c.trial_name for c in resumed._remaining_trial_configs}, planned-set(started))
            (resumed.job_dir / '.mtx-drain').unlink()
            resumed._trial_queue._execute_trial_with_retries = self.executor(resumed, started, release)
            await asyncio.wait_for(resumed.run(), TEST_SECONDS)
            self.assertEqual(set(started), planned)
            self.assertEqual(len(started), 4)
            self.assertTrue(all(p.read_bytes() == content for p, content in snapshots.items()))
            self.assertEqual(read_json(resumed.job_dir / '.mtx-state.json')['state'], State.COMPLETE)

    async def test_each_completed_attempt_is_finalized_before_next_admission(self):
        with tempfile.TemporaryDirectory() as temporary:
            job = await self.make_job(Path(temporary))
            started = []; release = asyncio.Event(); release.set()
            job._trial_queue._execute_trial_with_retries = self.executor(job, started, release)
            job.finalize_attempt = AsyncMock(side_effect=ValueError('synthetic missing evidence'))
            with self.assertRaisesRegex(RuntimeError, 'admitted trial failed'):
                await asyncio.wait_for(job.run(), TEST_SECONDS)
            self.assertEqual(len(started), 2)
            self.assertEqual(job.finalize_attempt.await_count, 2)
            self.assertEqual(read_json(job.job_dir / '.mtx-state.json')['state'], State.FAILED)

    async def test_cli_uses_managed_scheduler_before_any_trial_starts(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            fixture = await self.make_job(root)
            fixture._control_lock.close()
            fixture._close_logger_handlers()
            batch = root / 'cli'
            batch.mkdir()
            (batch / 'batch.json').write_text('{"graceful":true}')
            request(batch)
            result = subprocess.run([sys.executable, '-I',
                str(Path(__file__).with_name('managed_job.py')), 'run', '-y',
                '-p', str(root / 'task'), '-a', 'nop', '-k', '4', '-n', '2',
                '-o', str(batch), '--job-name', 'job'],
                capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 75, result.stdout + result.stderr)
            state = read_json(batch / 'job/.mtx-state.json')
            self.assertEqual(state['state'], State.DRAINED)
            self.assertEqual(state['pending'], 4)
            self.assertEqual(state['completed'], 0)

    async def test_duplicate_runner_and_incomplete_record_are_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary);job = await self.make_job(root)
            with self.assertRaises(BlockingIOError):
                await self.make_job(root)
            job._control_lock.close();job._close_logger_handlers()
            incomplete = job.job_dir / 'unfinished';incomplete.mkdir()
            evidence = incomplete / 'bot.wasm';evidence.write_bytes(b'saved bot')
            with self.assertRaisesRegex(ValueError, 'incomplete trial'):
                await self.make_job(root)
            self.assertEqual(evidence.read_bytes(), b'saved bot')

    async def test_request_before_start_admits_nothing(self):
        with tempfile.TemporaryDirectory() as temporary:
            job = await self.make_job(Path(temporary))
            request(job.job_dir)
            started=[];release=asyncio.Event();release.set()
            job._trial_queue._execute_trial_with_retries=self.executor(job,started,release)
            with self.assertRaises(Drained):
                await asyncio.wait_for(job.run(), TEST_SECONDS)
            self.assertEqual(started, [])

    async def test_repeated_sigterm_drains_without_cancelling_active_trials(self):
        with tempfile.TemporaryDirectory() as temporary:
            job = await self.make_job(Path(temporary))
            started=[];release=asyncio.Event()
            job._trial_queue._execute_trial_with_retries=self.executor(job,started,release)
            running=asyncio.create_task(job.run())
            for _ in range(100):
                if len(started)==2:break
                await asyncio.sleep(0)
            self.assertEqual(len(started),2)
            self.assertNotEqual(signal.getsignal(signal.SIGTERM),signal.SIG_DFL)
            os.kill(os.getpid(),signal.SIGTERM)
            os.kill(os.getpid(),signal.SIGTERM)
            for _ in range(100):
                if (job.job_dir/'.mtx-drain').exists():break
                await asyncio.sleep(0)
            self.assertTrue((job.job_dir/'.mtx-drain').exists())
            self.assertFalse(running.done())
            release.set()
            with self.assertRaises(Drained):
                await asyncio.wait_for(running,TEST_SECONDS)
            self.assertEqual(len(started),2)

    async def test_batch_drain_blocks_every_job_and_plan_changes_are_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);job=await self.make_job(root)
            (job.job_dir.parent/'batch.json').write_text(json.dumps({'graceful':True}))
            request(job.job_dir.parent)
            with self.assertRaises(Drained):
                await asyncio.wait_for(job.run(),TEST_SECONDS)
            plan=read_json(job.job_dir/'.mtx-plan.json')
            plan['trials'][0]['timeout_multiplier']=2
            (job.job_dir/'.mtx-plan.json').write_text(json.dumps(plan))
            with self.assertRaisesRegex(ValueError,'original trial behavior'):
                await self.make_job(root)

    def test_proxy_credentials_are_reissued_without_provider_keys_in_children(self):
        from resume_batch import child_environment
        environment={'MTX_PROXY_SECRET':'x'*64,'SYNTHETIC_PROVIDER_KEY':'secret','MTX_EVAL_SEED':'same-seed'}
        config={'agents':[{'model_api_key_name':'MTX_PROXY_TOKEN','base_url':'http://127.0.0.1:1234/route'}]}
        with patch('resume_batch.models.key_names',return_value=['SYNTHETIC_PROVIDER_KEY']):
            child=child_environment(config,environment,{'route'})
        self.assertNotIn('MTX_PROXY_SECRET',child)
        self.assertNotIn('SYNTHETIC_PROVIDER_KEY',child)
        self.assertEqual(child['MTX_EVAL_SEED'],'same-seed')
        self.assertEqual(len(child['MTX_PROXY_TOKEN']),64)
        with self.assertRaisesRegex(ValueError,'saved model route'):
            child_environment(config,environment,{'different-route'})

    def test_resume_proxy_rebinds_original_endpoint_without_model_calls(self):
        from resume_batch import start_proxy
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with socket.socket() as reservation:
                reservation.bind(('127.0.0.1', 0))
                port = reservation.getsockname()[1]
            address = f'http://127.0.0.1:{port}'
            (root / '.proxy').write_text(address)
            environment = os.environ.copy()
            environment.update(MTX_PROXY_SECRET='synthetic-secret-' * 4,
                HERMES_API_KEY='synthetic-provider-key', MTX_PROXY_USAGE=str(root / 'usage.jsonl'))
            process = start_proxy(root, ['claude-sonnet-5-5'], environment)
            try:
                self.assertIsNone(process.poll())
                self.assertEqual((root / '.proxy-resume').read_text().strip(), address)
            finally:
                process.terminate()
                process.wait(timeout=TEST_SECONDS)

    async def test_batch_shell_wait_does_not_exit_while_paid_work_is_active(self):
        justfile=(Path(__file__).resolve().parents[2]/'Justfile').read_text()
        function=justfile.split('    wait_model() {',1)[1].split('    if [ "{{graceful}}"',1)[0]
        script='wait_model() {'+function+"""
root="$1"
trap 'touch "$root/requested"' TERM INT
(
 for i in $(seq 1000); do
  if [ -f "$1/release" ]; then echo preserved > "$1/artifact"; exit 0; fi
  sleep 0.01
 done
 exit 1
) &
pid=$!
touch "$1/ready"
wait_model "$pid"
"""
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            process=subprocess.Popen(['bash','-c',script,'drain-test',str(root)])
            try:
                for _ in range(1000):
                    if (root/'ready').exists():break
                    await asyncio.sleep(0.01)
                self.assertTrue((root/'ready').exists())
                process.terminate()
                for _ in range(1000):
                    if (root/'requested').exists():break
                    await asyncio.sleep(0.01)
                self.assertTrue((root/'requested').exists())
                self.assertIsNone(process.poll())
                (root/'release').touch()
                code=await asyncio.wait_for(asyncio.to_thread(process.wait),TEST_SECONDS)
                self.assertEqual(code,0)
                self.assertEqual((root/'artifact').read_text(),'preserved\n')
            finally:
                (root/'release').touch()
                await asyncio.wait_for(asyncio.to_thread(process.wait),TEST_SECONDS)


if __name__ == '__main__':
    unittest.main()
