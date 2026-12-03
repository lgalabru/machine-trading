"""Resume publication without appending duplicate traces or hiding valid results."""

import math
import time

# Cap discovery at 10,000 evaluations and readback at 10,000 samples.
PAGE_SIZE = 100
PAGES_MAX = 100
# Trace aggregates are eventually consistent after finalization.
VERIFY_ATTEMPTS = 5
VERIFY_DELAY_SEC = 2


def discover(client, slug, team_id):
    found = []
    for page in range(PAGES_MAX):
        response = client.list_evaluations(
            env_name=slug.split("/")[-1],
            team_id=team_id,
            skip=page * PAGE_SIZE,
            limit=PAGE_SIZE,
        )
        entries = response["evaluations"]
        found.extend(entries)
        if len(entries) < PAGE_SIZE:
            return found
    raise ValueError("Evaluation discovery limit exceeded")


def read_samples(client, evaluation_id):
    rows = []
    for page in range(1, PAGES_MAX + 1):
        response = client.get_samples(evaluation_id, page=page, limit=PAGE_SIZE)
        rows.extend(response["samples"])
        if len(rows) == response["total"]:
            return rows
        if not response["samples"]:
            raise ValueError("Incomplete sample pagination")
    raise ValueError("Sample readback limit exceeded")


def verify_samples(actual, expected):
    if len(actual) != len(expected):
        raise ValueError(
            "Partial upload: inspect the evaluation before retrying; no samples appended"
        )
    wanted = {(row["example_id"], row["rollout_number"]): row for row in expected}
    assert len(wanted) == len(expected)
    seen = set()
    for row in actual:
        key = row["example_id"], row["rollout_number"]
        if key in seen or key not in wanted:
            raise ValueError("Duplicate or unexpected rollout")
        seen.add(key)
        source = wanted[key]
        prompt = [
            {"role": message["role"], "content": message["content"]}
            for message in row["prompt"]
        ]
        if prompt != source["prompt"] or row["reward"] != source["reward"]:
            raise ValueError("Prime sample differs from source")
        if row["info"]["trial"] != source["info"]["trial"]:
            raise ValueError("Trial identity differs from source")


def select(client, entries, payload, team_id):
    matches = []
    for entry in entries:
        metadata = entry.get("metadata") or {}
        if metadata.get("prime_import_key") == payload["metadata"]["prime_import_key"]:
            matches.append(entry["evaluation_id"])
    if not matches:
        wanted = payload["metadata"]
        # Adopt the verified manual imports without creating duplicate leaderboard rows.
        matches = [
            entry["evaluation_id"]
            for entry in entries
            if entry.get("show_on_leaderboard")
            and all(
                (entry.get("metadata") or {}).get(key) == wanted[key]
                for key in ("source_sha256", "benchmark_version", "model", "harness")
            )
        ]
    if len(matches) > 1:
        raise ValueError("Duplicate import keys; reconcile evaluations before retrying")
    if matches:
        evaluation_id = matches[0]
    else:
        evaluation_id = client.create_evaluation(**payload)["evaluation_id"]
    data = client.get_evaluation(evaluation_id)
    if (
        data["team_id"] != team_id
        or data["version_id"] != payload["environments"][0]["version_id"]
    ):
        raise ValueError("Evaluation ownership or version mismatch")
    return evaluation_id


def publish(api, client, entries, payload, samples, team_id):
    evaluation_id = select(client, entries, payload, team_id)
    actual = read_samples(client, evaluation_id)
    if not actual:
        pushed = client.push_samples(evaluation_id, samples, max_workers=1)
        if pushed["samples_pushed"] != len(samples) or pushed["samples_skipped"]:
            raise ValueError("Sample upload was incomplete")
        actual = read_samples(client, evaluation_id)
    verify_samples(actual, samples)
    client.finalize_evaluation(evaluation_id, metrics=payload["metrics"])
    for attempt in range(VERIFY_ATTEMPTS):
        data = client.get_evaluation(evaluation_id)
        if data["avg_score"] is not None:
            break
        time.sleep(VERIFY_DELAY_SEC)
    mean = data["avg_score"]
    if mean is None or not math.isclose(
        mean, payload["metrics"]["reward"], abs_tol=1e-12
    ):
        raise ValueError("Aggregate reward differs from source")
    if data["status"] != "COMPLETED" or data["total_samples"] != len(samples):
        raise ValueError("Evaluation did not finalize correctly")
    api.request(
        "PUT",
        f"/evaluations/{evaluation_id}",
        json={
            "is_public": True,
            "show_on_leaderboard": True,
            "metadata": payload["metadata"],
        },
    )
    verified = client.get_evaluation(evaluation_id)
    assert verified["is_public"] and verified["show_on_leaderboard"]
    return evaluation_id
