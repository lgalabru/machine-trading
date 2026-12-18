"""Drainable Harbor jobs. Run with Harbor's Python interpreter."""
import asyncio
from collections import Counter
from enum import StrEnum
import fcntl
import importlib.metadata
from itertools import islice
import json
import os
from pathlib import Path
import signal
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))

from harbor.job import Job
from harbor.models.task.task import Task
from grading_state import validate_budget
from harbor.models.job.config import JobConfig
from harbor.models.trial.config import TrialConfig
from harbor.models.trial.result import TrialResult

# Covers the supported benchmark fleet without accepting unbounded plans.
TRIALS_MAX = 10000
JOBS_MAX = 128
JSON_BYTES_MAX = 64 << 20
# After three days stop admitting work. Active trials retain Harbor's own deadlines.
POLL_COUNT_MAX = 72 * 3600
POLL_SECONDS = 1
DRAIN_EXIT = 75


class State(StrEnum):
    RUNNING = 'running'
    DRAINING = 'draining'
    DRAINED = 'drained'
    COMPLETE = 'complete'
    FAILED = 'failed'


class Drained(Exception):
    pass


def read_json(path):
    with Path(path).open('rb') as source:
        data = source.read(JSON_BYTES_MAX + 1)
    if len(data) > JSON_BYTES_MAX:
        raise ValueError('control record exceeds size bound')
    return json.loads(data)


def write_json(path, value):
    data = json.dumps(value, indent=2) + '\n'
    if len(data.encode()) > JSON_BYTES_MAX:
        raise ValueError('control record exceeds size bound')
    staged = None
    try:
        with tempfile.NamedTemporaryFile(mode='w', dir=path.parent, delete=False) as output:
            staged = Path(output.name)
            output.write(data)
            output.flush()
            os.fsync(output.fileno())
        staged.replace(path)
        directory = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        assert read_json(path) == value
    finally:
        if staged is not None:
            staged.unlink(missing_ok=True)


def acquire(path):
    handle = path.open('a')
    try:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BaseException:
        handle.close()
        raise
    return handle


def check_existing(directory):
    """Harbor otherwise deletes directories without results during resume."""
    children = list(islice(directory.iterdir(), TRIALS_MAX + 129))
    if len(children) > TRIALS_MAX + 128:
        raise ValueError('job directory exceeds entry bound')
    for child in children:
        if not child.is_dir():
            continue
        result = child / 'result.json'
        config = child / 'config.json'
        if not result.is_file() or not config.is_file():
            raise ValueError(f'incomplete trial {child.name}; preserve and repair it before resume')
        record = TrialResult.model_validate(read_json(result))
        if record.finished_at is None:
            raise ValueError(f'unfinished trial {child.name}; it may still be running')
        TrialConfig.model_validate(read_json(config))


def behavior(config):
    return json.dumps(config.model_dump(mode='json', exclude={'trial_name', 'job_id'}), sort_keys=True)


class ManagedJob(Job):
    def __init__(self, config, **kwargs):
        if importlib.metadata.version('harbor') != '0.25.0':
            raise ValueError('managed jobs require Harbor 0.25.0')
        config.jobs_dir = config.jobs_dir.resolve()
        directory = config.jobs_dir / config.job_name
        directory.mkdir(parents=True, exist_ok=True)
        self._control_lock = acquire(directory / '.mtx-lock')
        try:
            if (directory / 'config.json').exists() and not (directory / '.mtx-plan.json').exists():
                raise ValueError('existing job has no managed plan; refusing unsafe adoption')
            check_existing(directory)
            super().__init__(config, **kwargs)
            self._restore_plan()
        except BaseException:
            if hasattr(self, '_log_file_handler'):
                self._close_logger_handlers()
            self._control_lock.close()
            raise

    def _local_task_dir(self, task):
        """The task's directory on this machine: its own path, or the copy
        Harbor downloaded before the job was built (a dataset's or the
        registry's task has no path of its own)."""
        if task.path is not None:
            return task.path
        downloads = getattr(self, '_task_download_results', None) or {}
        download = downloads.get(task.get_task_id())
        return download.path if download is not None else None

    def _restore_plan(self):
        path = self.job_dir / '.mtx-plan.json'
        for config in self._trial_configs:
            if config.environment.import_path == 'worker_environment:WorkerEnvironment' and config.is_regrade:
                source = config.source_trial.path
                if source is None:
                    raise ValueError('checkpoint replay requires a validated local source artifact')
                # A copy per trial: the job's trials share one environment
                # config, and writing into its kwargs gave every replay the
                # last source's checkpoints (canary, 2026-12-17).
                config.environment = config.environment.model_copy(update={
                    'kwargs': {**config.environment.kwargs, 'checkpoint_identity': source.name}})
            if config.verifier.import_path in ('mtx_verifier:CachedVerifier',
                    'pinned_grader_verifier:PinnedGraderVerifier', 'recovery_verifier:RecoveryVerifier'):
                task_dir = self._local_task_dir(config.task)
                if task_dir is None:
                    raise ValueError('managed custom verifiers require a resolved local task')
                validate_budget(config, Task(task_dir).config.verifier.timeout_sec)
        if not 1 <= len(self._trial_configs) <= TRIALS_MAX:
            raise ValueError('trial plan exceeds supported bounds')
        replays = [config.environment.kwargs.get('checkpoint_identity')
                   for config in self._trial_configs if config.is_regrade]
        assert len(set(replays)) == len(replays), 'two replays share one checkpoint identity'
        if path.exists():
            saved = read_json(path)
            if saved['format'] != 1 or not 1 <= len(saved['trials']) <= TRIALS_MAX:
                raise ValueError('unsupported managed plan format')
            plan = [TrialConfig.model_validate(value) for value in saved['trials']]
            if Counter(map(behavior, plan)) != Counter(map(behavior, self._trial_configs)):
                raise ValueError('resume plan differs from the original trial behavior')
            names = {trial.trial_name for trial in plan}
            assert len(names) == len(plan)
            finished = {trial.trial_name for trial in self._existing_trial_configs}
            if not finished <= names:
                raise ValueError('completed trial is absent from the saved plan')
            self._trial_configs = plan
            self._remaining_trial_configs = [trial for trial in plan if trial.trial_name not in finished]
        else:
            write_json(path, {'format': 1, 'trials': [trial.model_dump(mode='json') for trial in self._trial_configs]})

    async def run(self):
        loop = asyncio.get_running_loop()
        previous = {number: signal.getsignal(number) for number in (signal.SIGINT, signal.SIGTERM)}
        for number in previous:
            loop.add_signal_handler(number, self.request_drain)
        try:
            return await super().run()
        finally:
            for number, handler in previous.items():
                loop.remove_signal_handler(number)
                signal.signal(number, handler)
            self._control_lock.close()

    def request_drain(self):
        write_json(self.job_dir / '.mtx-drain', {'requested_at': time.time()})

    def is_draining(self):
        return (self.job_dir / '.mtx-drain').exists() or (self.job_dir.parent / '.mtx-drain').exists()

    def record(self, state, active, pending, completed):
        write_json(self.job_dir / '.mtx-state.json', {
            'state': state.value, 'pid': os.getpid(), 'updated_at': time.time(),
            'active': sorted(active), 'pending': pending, 'completed': completed,
            'total': len(self._trial_configs),
        })

    async def finalize_attempt(self, result):
        if result.config.install_only or result.config.agent.import_path != 'mtx_hermes:Hermes':
            return
        from finish_trials import finish_trial
        directory = self.job_dir / result.trial_name
        usage = os.environ.get('MTX_PROXY_USAGE')
        done = await asyncio.to_thread(finish_trial, directory, Path(usage) if usage else None)
        write_json(directory / 'finalization.json', done)
        # A setup failure has no model trajectory. Preserve its failure evidence
        # for explicit setup retry, rather than claiming a completed model run.
        if result.agent_result is not None and done['trajectory'] == 'MISSING':
            raise ValueError('completed model attempt has no recoverable trajectory')
        updated = TrialResult.model_validate(read_json(directory / 'result.json'))
        async with self._trial_completion_lock:
            previous = self._previous_trial_results.get(result.trial_name)
            self._job_result.stats.update_trial(new_result=updated, previous_result=previous)
            self._previous_trial_results[result.trial_name] = updated
            result.agent_result = updated.agent_result
            await self._write_job_result_async(exclude_trial_results=True)
        assert (directory / 'finalization.json').is_file()

    async def _run_trials_with_queue(self, *args, **kwargs):
        return await dispatch(self)


async def dispatch(job):
    pending = iter(job._remaining_trial_configs)
    pending_count = len(job._remaining_trial_configs)
    limit = job.config.n_concurrent_trials
    assert 1 <= limit <= 128
    active = {}
    results = []
    completed = len(job._existing_trial_configs)
    failure = None
    try:
        for poll in range(POLL_COUNT_MAX):
            draining = job.is_draining() or failure is not None
            if not draining:
                for _ in range(limit - len(active)):
                    if job.is_draining():
                        break
                    config = next(pending, None)
                    if config is None:
                        break
                    task = asyncio.create_task(job._trial_queue.submit(config))
                    active[task] = config.trial_name
                    pending_count -= 1
            state = State.DRAINING if draining else State.RUNNING
            job.record(state, active.values(), pending_count, completed)
            if not active:
                break
            done, _ = await asyncio.wait(active, timeout=POLL_SECONDS, return_when=asyncio.FIRST_COMPLETED)
            for task in done:
                del active[task]
                try:
                    result = task.result()
                    await job.finalize_attempt(result)
                    results.append(result)
                    completed += 1
                except Exception as error:
                    failure = error
            assert len(active) <= limit and pending_count >= 0
        else:
            job.request_drain()
        # Neither drain nor a sibling failure cancels work already admitted.
        if active:
            outcomes = await asyncio.gather(*active, return_exceptions=True)
            failure = next((value for value in outcomes if isinstance(value, BaseException)), failure)
            for value in outcomes:
                if not isinstance(value, BaseException):
                    await job.finalize_attempt(value)
                    results.append(value)
            completed += sum(not isinstance(value, BaseException) for value in outcomes)
        if failure is not None:
            job.record(State.FAILED, [], pending_count, completed)
            raise RuntimeError('an admitted trial failed outside Harbor result handling; inspect its logs') from failure
        if pending_count:
            job.record(State.DRAINED, [], pending_count, completed)
            raise Drained('active trials finished; pending trials are saved')
        job.record(State.COMPLETE, [], 0, completed)
        return results
    except BaseException:
        # Unexpected runner cancellation still joins admitted work before closing.
        if active:
            await asyncio.gather(*active, return_exceptions=True)
        raise


def request(directory):
    directory = Path(directory).resolve(strict=True)
    if (directory / 'batch.json').exists():
        if not read_json(directory / 'batch.json').get('graceful'):
            raise ValueError('this batch was not launched with graceful controls')
    elif not (directory / '.mtx-plan.json').exists():
        raise ValueError('this job was not launched with graceful controls')
    write_json(directory / '.mtx-drain', {'requested_at': time.time()})


async def resume(directory):
    directory = Path(directory).resolve(strict=True)
    config = JobConfig.model_validate(read_json(directory / 'config.json'))
    config.jobs_dir, config.job_name = directory.parent, directory.name
    job = await ManagedJob.create(config)
    (directory / '.mtx-drain').unlink(missing_ok=True)
    return await job.run()


def status(directory):
    directory = Path(directory).resolve(strict=True)
    if (directory / 'batch.json').exists():
        paths = list(islice(directory.glob('*/.mtx-state.json'), JOBS_MAX + 1))
        if len(paths) > JOBS_MAX:
            raise ValueError('batch exceeds job bound')
        return {'drain_requested': (directory / '.mtx-drain').exists(),
                'jobs': {path.parent.name: job_status(path.parent) for path in paths}}
    return job_status(directory)


def job_status(directory):
    value = read_json(directory / '.mtx-state.json')
    try:
        with acquire(directory / '.mtx-lock'):
            value['runner_alive'] = False
    except BlockingIOError:
        value['runner_alive'] = True
    return value


def main():
    if len(sys.argv) < 2:
        raise SystemExit('usage: managed_job.py run|drain|resume|status ...')
    command, *arguments = sys.argv[1:]
    try:
        if command == 'run':
            import harbor.job
            from harbor.cli.main import app
            harbor.job.Job = ManagedJob
            app(['run', *arguments])
        elif command == 'drain':
            if len(arguments) != 1:
                raise ValueError('drain requires a job or managed batch directory')
            request(arguments[0])
            print('Drain requested. Active trials will finish; no new trials will start.')
        elif command == 'resume':
            if len(arguments) != 1:
                raise ValueError('resume requires a job directory')
            asyncio.run(resume(arguments[0]))
        elif command == 'status':
            if len(arguments) != 1:
                raise ValueError('status requires a job directory')
            print(json.dumps(status(arguments[0]), indent=2))
        else:
            raise ValueError('expected run, drain, resume or status')
    except Drained:
        print('Drained safely. Resume this job to run the saved pending trials.')
        raise SystemExit(DRAIN_EXIT) from None


if __name__ == '__main__':
    main()
