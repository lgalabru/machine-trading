"""Publish data only: this entrypoint never starts inference, sandboxes or training."""

import argparse
import json
import os
import tempfile
from enum import Enum
from pathlib import Path

import dataset
import evaluations
import results
from common import command, harbor, version


class Mode(Enum):
    DATASET = "dataset"
    RESULTS = "results"


def publish_results(api, client, args, environment):
    release, rows, url, digest = results.load_release(args.manifest, args.source_version)
    upstream = harbor(args.slug, args.source_version)
    reference = f"{args.slug}@{upstream['content_hash']}"
    details = json.loads(
        command("harbor", "version", "show", reference, "--tasks", "--json")
    )
    pins = {
        item["task_version"]["package"]["name"]: "sha256:"
        + item["task_version"]["content_hash"].removeprefix("sha256:")
        for item in details["tasks"]
        if item["available"]
    }
    if pins != {name: task["ref"] for name, task in release["tasks"].items()}:
        raise ValueError("Published result tasks differ from the Harbor dataset")
    with tempfile.TemporaryDirectory(prefix="mtx-prime-tasks-") as directory:
        command("harbor", "dataset", "download", reference, "-o", directory)
        groups = results.samples(rows, Path(directory) / args.slug.split("/")[-1])
    if args.check:
        print(f"Validated {len(rows)} trials across {len(groups)} models; no writes")
        return
    entries = evaluations.discover(client, args.slug, api.config.team_id)
    for model, samples in sorted(groups.items()):
        payload = results.payload(
            model, samples, (release, url, digest), environment, args.slug, args.version, args.environment_version
        )
        evaluation_id = evaluations.publish(
            api, client, entries, payload, samples, api.config.team_id
        )
        print(
            f"{model}: https://app.primeintellect.ai/dashboard/evaluations/{evaluation_id}",
            flush=True,
        )


def main():
    from prime_cli.core import APIClient
    from prime_evals import EvalsClient

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", type=Mode, choices=list(Mode))
    parser.add_argument("version", type=version)
    parser.add_argument("--environment-version", type=version, help="Prime package version, if different from the benchmark version")
    parser.add_argument("--source-version", type=version, help="Immutable Harbor/source version, if different from the public package version")
    parser.add_argument("--slug", default="solana-foundation/machine-trading")
    parser.add_argument("--team", default="solana-foundation")
    parser.add_argument("--manifest", type=Path)
    parser.add_argument(
        "--check", action="store_true", help="Validate published data without writes"
    )
    args = parser.parse_args()
    args.source_version = args.source_version or args.version
    args.environment_version = args.environment_version or args.version
    if args.slug != f"{args.team}/machine-trading":
        parser.error("The package owner must match --team")
    if args.mode is Mode.RESULTS and args.manifest is None:
        parser.error("results requires --manifest")
    if not os.environ.get("PRIME_API_KEY") or not os.environ.get("PRIME_TEAM_ID"):
        parser.error("PRIME_API_KEY and PRIME_TEAM_ID must be explicitly configured")
    api = APIClient()
    assert api.config.team_id == os.environ["PRIME_TEAM_ID"]
    teams = json.loads(command("prime", "teams", "list", "--output", "json"))["teams"]
    if not any(
        team["slug"] == args.team and team["teamId"] == api.config.team_id
        for team in teams
    ):
        parser.error("PRIME_TEAM_ID does not identify --team")
    if args.check:
        upstream = harbor(args.slug, args.source_version)
        environment = dataset.lookup(api, args.slug, args.environment_version)
        if environment is None:
            parser.error("No published Prime version to validate")
        dataset.check_wheel(
            dataset.download(environment["wheel_url"]), upstream["content_hash"]
        )
    else:
        environment = dataset.publish(api, args.slug, args.environment_version, args.team, args.source_version)
    print(f"Verified package {args.slug}@{args.environment_version} for benchmark {args.version}", flush=True)
    if args.mode is Mode.RESULTS:
        publish_results(api, EvalsClient(api), args, environment)


if __name__ == "__main__":
    main()
