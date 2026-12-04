"""Summarize current headline scores and model costs from a benchmark batch.

Scores clamp the mean raw score once across runs. Intervals resample runs
only; use `mtx bench rescore` for paired session-and-run comparisons.
Legacy and diagnostic reports are refused. Trials without scores are void.
Usage: python3 report.py <batch dir> [--json out.json]
"""

import argparse
import glob
import json
import math
import os
import random
from collections import defaultdict

DRAWS = 2000
LEVEL = 0.90


def trials(batch):
    for path in glob.glob(os.path.join(batch, "**", "result.json"), recursive=True):
        with open(path) as f:
            result = json.load(f)
        if "trial_name" not in result:
            continue
        agent = (result.get("config") or {}).get("agent") or {}
        info = result.get("agent_info") or {}
        # The model without its route (`custom/openai/gpt-6.1-sol` through a
        # router), as the review page and the published tables name it.
        model = (agent.get("model_name") or info.get("name") or "").split("/")[-1]
        # A model run outside its provider's own harness is its own row, by
        # the name the harness gives itself (`hermes`, not the import path
        # `mtx_hermes:Hermes` the config holds).
        harness = info.get("name") or agent.get("name")
        if harness:
            harness = harness.split(":")[-1].lower()
        if harness not in (None, "claude-code", "codex"):
            model = f"{model} · {harness}"
        task = (result.get("task_name") or "").split("/")[-1]
        report_path = os.path.join(os.path.dirname(path), "verifier", "report.json")
        report = None
        if os.path.exists(report_path):
            with open(report_path) as f:
                report = json.load(f)
        # A trial is traced when it has its trajectory, or (before the batch
        # is finished: bench/harness/finish_trials.py) the session it's built from.
        agent_dir = os.path.join(os.path.dirname(path), "agent")
        session = os.path.join(agent_dir, "hermes-session.jsonl")
        traced = os.path.exists(os.path.join(agent_dir, "trajectory.json")) or (
            os.path.exists(session) and os.path.getsize(session) > 0)
        yield task, model, result, report, traced


def interval(values):
    values = sorted(values)
    lo = values[int((1 - LEVEL) / 2 * len(values))]
    hi = values[int((1 + LEVEL) / 2 * len(values)) - 1]
    return lo, hi


def cost_of(result):
    """A trial's model calls' cost in USD, or None when it reported none."""
    cost = (result.get("agent_result") or {}).get("cost_usd")
    return float(cost) if isinstance(cost, (int, float)) and not isinstance(cost, bool) else None


def mean_cost(costs):
    """Mean over runs, only if every run reported a cost."""
    if not costs or any(c is None for c in costs):
        return None
    return sum(costs) / len(costs)


def usd(value):
    return "-" if value is None else f"${value:,.2f}"


def raw_of(runs):
    """Average recorded raw scores without recomputing the scoring formula."""
    assert runs
    return sum(run["raw"] for run in runs) / len(runs)


def score_of(runs):
    return min(max(raw_of(runs), 0.0), 1.0)


def current_run(report):
    """Refuse unsupported scores rather than inventing a fallback reward."""
    scoring = report.get("scoring")
    if report.get("headline") != "headline" or not isinstance(scoring, dict):
        raise ValueError("unsupported scoring report; rerun with current headline scoring")
    raw = scoring.get("raw")
    if isinstance(raw, bool) or not isinstance(raw, (int, float)) or not math.isfinite(raw):
        raise ValueError("headline report has no finite raw score")
    versions = report.get("versions") or {}
    return {"raw": raw, "set": report.get("eval_seed_sha256"),
            "sessions": len(report["scenarios"]),
            "identity": (versions.get("task_fingerprint"), versions.get("scoring_hash"))}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("batch")
    parser.add_argument("--json")
    args = parser.parse_args()
    try:
        with open(os.path.join(args.batch, "batch.json")) as f:
            unguarded = json.load(f).get("guarded") is False
    except (OSError, ValueError):
        unguarded = False
    if unguarded:
        print("\nNOT GUARDED: native harnesses ran on guarded tasks (guarded: false); a screen, not for publication")

    runs = defaultdict(lambda: defaultdict(list))
    costs = defaultdict(lambda: defaultdict(list))
    void = []
    untraced = []
    for task, model, result, report, traced in trials(args.batch):
        if not traced:
            untraced.append(f"{task} {model} {result['trial_name']}")
        costs[task][model].append(cost_of(result))
        rewards = (result.get("verifier_result") or {}).get("rewards")
        if not rewards or not report:
            void.append(f"{task} {model} {result['trial_name']}")
            continue
        try:
            runs[task][model].append(current_run(report))
        except ValueError as error:
            raise SystemExit(f"{task} {model} {result['trial_name']}: {error}") from error

    summary = {}
    rng = random.Random(0)
    for task in sorted(runs):
        models = runs[task]
        sets = {run["set"] for m in models.values() for run in m}
        identities = {run["identity"] for group in models.values() for run in group}
        if len(identities) != 1 or any(None in identity for identity in identities):
            raise SystemExit(f"{task}: missing or mismatched task/scoring hashes; rerun together")
        if len(sets) != 1 or None in sets:
            raise SystemExit(f"{task}: missing or mismatched hidden sets; rerun together")
        sizes = {run["sessions"] for group in models.values() for run in group}
        if len(sizes) != 1:
            raise SystemExit(f"{task}: incomplete session sets; use mtx bench rescore")
        print(f"\n{task}: {next(iter(sizes))} hidden sessions (intervals resample runs only)")
        draws = defaultdict(list)
        for _ in range(DRAWS):
            for model, model_runs in models.items():
                resampled = [rng.choice(model_runs) for _ in model_runs]
                draws[model].append(score_of(resampled))
        summary[task] = {}
        print(f"  {'model':28} {'runs':>4}  {'raw':>6} {'score':>6} {'90% run interval':>18}"
              f"  {'cost/run':>9}")
        for model in sorted(models, key=lambda m: -raw_of(models[m])):
            raw = raw_of(models[model])
            score = score_of(models[model])
            lo, hi = interval(draws[model])
            cost = mean_cost(costs[task][model])
            summary[task][model] = {
                "runs": len(models[model]), "raw": raw, "score": score,
                "score_interval": [lo, hi], "ci_scope": "runs", "ci_use": "not for ranking",
                "cost_usd_per_run": cost,
            }
            print(f"  {model:28} {len(models[model]):>4}  {raw:6.2f} {score:6.2f}"
                  f" ({lo:6.2f}, {hi:6.2f})  {usd(cost):>9}")
    by_model = cost_by_model(costs)
    if by_model:
        print(f"\ncost by model (every trial, void ones too)\n  {'model':28} {'trials':>6} {'total':>10} {'per trial':>10}")
        for model, row in sorted(by_model.items(), key=lambda kv: -(kv[1]["total_usd"] or 0)):
            print(f"  {model:28} {row['trials']:>6} {usd(row['total_usd']):>10} {usd(row['per_trial_usd']):>10}")
    if void:
        print("\nvoid (no reward; re-run, don't score): " + ", ".join(void))
    if untraced:
        # Every Hermes run keeps a trajectory (bench/harness/hermes_sessions.py):
        # one missing means that broke again, so say it while the batch runs.
        print(f"\nWARNING: {len(untraced)} trial(s) have no agent trajectory (agent/trajectory.json): "
              + ", ".join(untraced[:10]) + (" ..." if len(untraced) > 10 else ""))
    if args.json:
        with open(args.json, "w") as f:
            json.dump({"tasks": summary, "cost_by_model": by_model, "void": void, "untraced": untraced,
                       **({"guarded": False} if unguarded else {})}, f, indent=2)


def cost_by_model(costs):
    """Each model's trials, total cost and mean per trial over the batch;
    total and mean are None unless every trial reported a cost."""
    out = {}
    for per_model in costs.values():
        for model, values in per_model.items():
            out.setdefault(model, []).extend(values)
    return {
        model: {
            "trials": len(values),
            "total_usd": None if any(v is None for v in values) else sum(values),
            "per_trial_usd": mean_cost(values),
        }
        for model, values in out.items()
    }


if __name__ == "__main__":
    main()
