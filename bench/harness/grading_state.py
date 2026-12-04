"""Independent verifier state and a single bounded execution budget."""
import asyncio
from enum import StrEnum
import json
import os
from pathlib import Path
import tempfile
import time

# A grade may be slow, but cannot reserve a machine indefinitely.
EXECUTION_SECONDS_MAX = 24 * 3600
# Covers artifact transfer and cleanup outside the actual simulator.
CLEANUP_SECONDS = 600


class Status(StrEnum):
    RUNNING = 'running'
    COMPLETE = 'complete'
    TIMED_OUT = 'timed_out'
    INTERRUPTED = 'interrupted'
    FAILED = 'failed'


def record(directory, status, budget, error_type=None):
    directory.mkdir(parents=True, exist_ok=True)
    value = {'status': status.value, 'execution_timeout_sec': budget,
             'updated_at': time.time(), 'error_type': error_type}
    destination = directory / 'grading-state.json'
    with tempfile.NamedTemporaryFile(mode='w', dir=directory, delete=False) as output:
        staged = Path(output.name)
        json.dump(value, output)
        output.flush()
        os.fsync(output.fileno())
    try:
        staged.replace(destination)
        assert json.loads(destination.read_text()) == value
    finally:
        staged.unlink(missing_ok=True)


async def track(directory, budget, operation):
    if not 1 <= budget <= EXECUTION_SECONDS_MAX:
        raise ValueError('grading execution budget exceeds bounds')
    record(directory, Status.RUNNING, budget)
    try:
        result = await operation()
    except TimeoutError as error:
        record(directory, Status.TIMED_OUT, budget, type(error).__name__)
        raise
    except asyncio.CancelledError:
        record(directory, Status.INTERRUPTED, budget, 'CancelledError')
        raise
    except Exception as error:
        record(directory, Status.FAILED, budget, type(error).__name__)
        raise
    record(directory, Status.COMPLETE, budget)
    return result


async def execute(directory, budget, operation):
    async def bounded():
        async with asyncio.timeout(budget):
            return await operation()
    return await track(directory, budget, bounded)


def validate_budget(config, task_timeout_sec):
    """Reject a Harbor deadline that expires before execution and cleanup."""
    adapter = config.verifier.import_path
    if adapter not in ('mtx_verifier:CachedVerifier',
                       'pinned_grader_verifier:PinnedGraderVerifier',
                       'recovery_verifier:RecoveryVerifier'):
        return
    execution = config.verifier.kwargs.get('execution_timeout_sec', task_timeout_sec)
    if not task_timeout_sec <= execution <= EXECUTION_SECONDS_MAX:
        raise ValueError('invalid grading execution budget')
    multiplier = config.verifier_timeout_multiplier
    if multiplier is None:
        multiplier = config.timeout_multiplier
    outer = (config.verifier.override_timeout_sec or task_timeout_sec) * multiplier
    if config.verifier.max_timeout_sec is not None:
        outer = min(outer, config.verifier.max_timeout_sec)
    queue = config.verifier.kwargs.get('queue_timeout_sec',
        0 if adapter == 'recovery_verifier:RecoveryVerifier' else 600)
    if not 0 <= queue <= 3600:
        raise ValueError('invalid grading queue budget')
    if outer < execution + queue + CLEANUP_SECONDS:
        raise ValueError('Harbor verifier deadline must cover queue, execution and 600 seconds cleanup')
    assert outer > execution
