"""One explicit resource contract for original grading and artifact recovery."""
from dataclasses import dataclass
import os
import re
from pathlib import Path

# Leave one quarter of CPU and RAM for agents, Docker and the host.
HEADROOM_DENOMINATOR = 4
WORKERS_MAX = 16
SLOTS_MAX = 128
MEMORY_MB_MIN = 12288
MEMORY_MB_MAX = 262144


@dataclass(frozen=True)
class Profile:
    workers: int = 8
    memory_mb: int = 65536
    slots: int | None = None
    agent_memory_mb: int = 16384

    def capacity(self, cpus, memory_mb):
        if not 1 <= self.workers <= WORKERS_MAX:
            raise ValueError('grader workers must be between 1 and 16')
        if not MEMORY_MB_MIN <= self.memory_mb <= MEMORY_MB_MAX:
            raise ValueError('grader memory must be between 12 and 256 GiB')
        if not 6144 <= self.agent_memory_mb <= 65536:
            raise ValueError('agent memory must be between 6 and 64 GiB')
        if cpus < 1 or memory_mb < 1:
            raise ValueError('worker capacity unavailable')
        cpu_budget = cpus - max(1, cpus // HEADROOM_DENOMINATOR)
        memory_budget = memory_mb - memory_mb // HEADROOM_DENOMINATOR
        maximum = min(cpu_budget // self.workers, memory_budget // self.memory_mb, SLOTS_MAX)
        slots = maximum if self.slots is None else self.slots
        if not 1 <= slots <= maximum:
            raise ValueError(f'grading slots exceed host capacity: requested {slots}, maximum {maximum}')
        assert slots * self.workers <= cpu_budget
        assert slots * self.memory_mb <= memory_budget
        return slots


def host_capacity():
    cpus = len(os.sched_getaffinity(0)) if hasattr(os, 'sched_getaffinity') else os.cpu_count()
    path = Path('/proc/meminfo')
    if not path.is_file():
        raise ValueError('benchmark workers require Linux memory accounting')
    lines = path.read_text().splitlines()
    total = next(int(line.split()[1]) // 1024 for line in lines if line.startswith('MemTotal:'))
    # A worker itself may be containerized; host RAM is not its cgroup limit.
    memory_limit = Path('/sys/fs/cgroup/memory.max')
    if memory_limit.is_file():
        value = memory_limit.read_text().strip()
        if value != 'max':
            total = min(total, int(value) // (1024 * 1024))
    cpu_limit = Path('/sys/fs/cgroup/cpu.max')
    if cpu_limit.is_file():
        quota, period = cpu_limit.read_text().split()
        if quota != 'max':
            cpus = min(cpus, int(quota) // int(period))
    return cpus, total


def parallel_script(script, workers):
    assert 1 <= workers <= WORKERS_MAX
    if len(script.encode()) > 65536:
        raise ValueError('verifier script exceeds size bound')
    for flag in ('--anchor-jobs', '--jobs'):
        pattern = rf'(?<!\S){flag}\s+([0-9]+)(?=\s|$)'
        matches = re.findall(pattern, script)
        if len(matches) != 1 or not 1 <= int(matches[0]) <= WORKERS_MAX:
            raise ValueError(f'expected exactly one bounded published {flag}')
        script = re.sub(pattern, f'{flag} {workers}', script)
    return script
