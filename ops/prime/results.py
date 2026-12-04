"""Convert public trial tables into faithful Prime evaluation samples."""

import collections
import hashlib
import json
import math
import re
from pathlib import Path

from common import download, read, version

# A release currently has hundreds of trials; these caps allow growth without
# accepting an unlimited table, model set or prompt from a remote registry.
TRIALS_MAX = 10000
MODELS_MAX = 100
PROMPT_BYTES_MAX = 128 * 1024


def load_release(path, release):
    data = json.loads(read(path))
    if data["version"] != version(release) or data.get("version_mismatch"):
        raise ValueError("Result release version mismatch")
    store = data["store"]
    if not re.fullmatch(r"[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+", store["repo"]):
        raise ValueError("Invalid public results repository")
    if not re.fullmatch(r"[a-f0-9]{40}", store["revision"]):
        raise ValueError("Results must be pinned to a Git revision")
    url = (
        f"https://huggingface.co/datasets/{store['repo']}/resolve/"
        f"{store['revision']}/{release}/trials.jsonl"
    )
    raw = download(url)
    rows = [json.loads(line) for line in raw.splitlines() if line.strip()]
    validate(rows, data)
    return data, rows, url, hashlib.sha256(raw).hexdigest()


def validate(rows, release):
    if not 0 < len(rows) <= TRIALS_MAX or len(rows) != release["trials"]:
        raise ValueError("Invalid trial count")
    seen = set()
    groups = collections.defaultdict(list)
    for row in rows:
        if row["trial"] in seen:
            raise ValueError("Duplicate trial")
        seen.add(row["trial"])
        if row["version"] != release["version"]:
            raise ValueError("Trial version mismatch")
        if row["task_ref"] != release["tasks"][row["task"]]["ref"]:
            raise ValueError("Trial task digest mismatch")
        reward = row["reward"]
        if not isinstance(reward, (int, float)) or not math.isfinite(reward):
            raise ValueError("Missing or invalid reward; cannot invent a score")
        groups[row["task"], row["model"]].append(reward)
    expected = release["scores"]["tasks"].values()
    for task in expected:
        for model, summary in task["models"].items():
            values = groups.pop((task["short"], model))
            if len(values) != summary["trials"]:
                raise ValueError("Per-task trial count mismatch")
            if not math.isclose(
                sum(values) / len(values), summary["reward"], abs_tol=1e-12
            ):
                raise ValueError("Published mean reward mismatch")
    if groups:
        raise ValueError("Unexpected task/model in trials table")


def samples(rows, task_root):
    names = sorted({row["task"] for row in rows})
    prompts = {}
    for name in names:
        if re.fullmatch(r"[a-z0-9-]+", name) is None:
            raise ValueError("Invalid task directory name")
        prompt = read(Path(task_root) / name / "instruction.md")
        if not prompt.strip() or len(prompt) > PROMPT_BYTES_MAX:
            raise ValueError("Invalid task prompt")
        prompts[name] = prompt.decode()
    groups = collections.defaultdict(list)
    counts = collections.Counter()
    for row in rows:
        model, task = row["model"], row["task"]
        groups[model].append(
            {
                "example_id": names.index(task),
                "rollout_number": counts[model, task],
                "task": task,
                "prompt": [{"role": "user", "content": prompts[task]}],
                "reward": row["reward"],
                "info": row,
            }
        )
        counts[model, task] += 1
    if len(groups) > MODELS_MAX:
        raise ValueError("Too many models")
    return dict(groups)


def payload(model, rows, source, environment, slug, public_version=None, environment_version=None):
    release, url, digest = source
    public_version = version(public_version or release["version"])
    environment_version = version(environment_version or public_version)
    model_name = model.removesuffix(" · " + rows[0]["info"]["agent"])
    counts = collections.Counter(row["task"] for row in rows)
    # Include payload shape in the key so incompatible imports cannot be reused.
    identity = [2, model, digest, rows]
    if public_version != release["version"]:
        identity.append(public_version)
    if environment_version != public_version:
        identity.append(environment_version)
    key = hashlib.sha256(json.dumps(identity, sort_keys=True).encode()).hexdigest()
    note = (
        "Imported Harbor results with original task instructions. Full agent "
        "conversations and artifacts remain at the per-trial review links."
    )
    metrics = {"reward": sum(row["reward"] for row in rows) / len(rows)}
    task_scores = recorded_task_scores(release, model)
    if task_scores:
        metrics["benchmark_score"] = sum(task_scores.values()) / len(task_scores)
        note += (" Prime's average score is the mean trial reward. The separate "
                 "benchmark_score averages recorded task scores after raw-score "
                 "aggregation and clamping, matching the benchmark explorer.")
    metadata = {
        "prime_import_key": key,
        "model": model_name,
        "framework": "harbor",
        "env": f"{slug}@{environment_version}",
        "environment_version": environment_version,
        "benchmark_task_scores": task_scores,
        "benchmark_score": metrics.get("benchmark_score"),
        "benchmark_version": public_version,
        "source_version": release["version"],
        "harness": rows[0]["info"]["agent"],
        "actual_trials": len(rows),
        "num_examples": len(counts),
        "rollouts_per_example": max(counts.values()),
        "trials_per_task": dict(counts),
        "source_sha256": digest,
        "source_url": url,
        "source_revision": release["store"]["revision"],
        "original_ran_at": release["ran_at"],
        "agent_versions": sorted({row["info"]["agent_version"] for row in rows}),
        "import_note": note,
    }
    return {
        "name": f"mtx {public_version} | {model} | imported",
        "environments": [
            {"id": environment["id"], "version_id": environment["version_id"]}
        ],
        "model_name": model_name,
        "dataset": metadata["env"],
        "framework": "harbor",
        "description": note,
        "metadata": metadata,
        "is_public": True,
        "metrics": metrics,
    }


def recorded_task_scores(release, model):
    tasks = release["scores"]["tasks"]
    if not any(task.get("headline") == "headline" for task in tasks.values()):
        return {}
    scores = {}
    for task in tasks.values():
        if task.get("headline") != "headline":
            raise ValueError("Mixed score generations cannot be aggregated")
        score = task["models"][model]["score"]
        if isinstance(score, bool) or not isinstance(score, (int, float)) or not math.isfinite(score):
            raise ValueError("Missing recorded benchmark score")
        if not 0 <= score <= 1:
            raise ValueError("Recorded task score is outside the normalized range")
        scores[task["short"]] = score
    assert scores
    return scores
