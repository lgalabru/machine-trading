"""Raise only explicitly selected Harbor verifier containers to four-worker RAM."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import time

# Four sessions at 2 GiB each plus 1.5 GiB grader overhead and headroom.
MEMORY_BYTES = 12 << 30
# A Docker control operation should not stall a verifier indefinitely.
COMMAND_TIMEOUT_SECONDS = 30
# Bound batch discovery, independent of the number of models an operator uses.
TRIALS_MAX = 10000


def docker(*arguments):
    result = subprocess.run(["docker", *arguments], check=True, capture_output=True,
                            text=True, timeout=COMMAND_TIMEOUT_SECONDS)
    if len(result.stdout) > 16 << 20:
        raise ValueError("Docker response exceeds bound")
    return result.stdout


def resize(container, memory_bytes=MEMORY_BYTES):
    if not MEMORY_BYTES <= memory_bytes <= 256 << 30:
        raise ValueError("verifier memory must be between 12 and 256 GiB")
    before = json.loads(docker("inspect", container))[0]
    if before["Config"]["Labels"].get("com.docker.compose.service") != "main":
        raise ValueError("refusing to resize a sidecar")
    if "__verifier__" not in before["Name"]:
        raise ValueError("refusing to resize an agent")
    memory = before["HostConfig"]["Memory"]
    if memory == 0 or memory >= memory_bytes:
        return None
    docker("update", "--memory", str(memory_bytes), "--memory-swap", str(memory_bytes), container)
    after = json.loads(docker("inspect", container))[0]
    assert after["Id"] == before["Id"]
    assert after["HostConfig"]["Memory"] == memory_bytes
    return {"container": container, "memory_before": memory, "memory_after": memory_bytes}


def batch_containers(batch):
    names = set()
    for index, config in enumerate(batch.glob("*/*/config.json")):
        if index >= TRIALS_MAX:
            raise ValueError("batch exceeds trial bound")
        name = config.parent.name.lower()
        if not re.fullmatch(r"[a-z0-9_-]+", name):
            raise ValueError("invalid Harbor trial name")
        names.add(name + "__verifier__trial-main-1")
    running = set(docker("ps", "--format", "{{.Names}}").splitlines())
    return sorted(names & running)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("batch", type=Path)
    parser.add_argument("--hours", type=int, default=1, choices=range(1, 73))
    args = parser.parse_args()
    batch = args.batch.resolve(strict=True)
    if not (batch / "batch.json").is_file():
        raise ValueError("not a benchmark batch")
    # Thirty-second polling catches subsequent verifier phases without restarting work.
    for _ in range(args.hours * 120):
        for container in batch_containers(batch):
            try:
                change = resize(container)
            except subprocess.CalledProcessError:
                # A verifier may finish between discovery and inspect/update.
                if container in batch_containers(batch):
                    raise
                continue
            if change:
                change["timestamp"] = time.time()
                with (batch / "verifier-resources.jsonl").open("a") as output:
                    output.write(json.dumps(change) + "\n")
                print(json.dumps(change), flush=True)
        time.sleep(30)


if __name__ == "__main__":
    main()
