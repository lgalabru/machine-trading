"""Refuse to publish an export that loses grades from a published release."""
import json
import sys
from pathlib import Path

export = Path(sys.argv[1])
releases = Path(__file__).resolve().parent / "results"
for manifest in sorted(releases.glob("*/release.json")):
    release = json.loads(manifest.read_text())
    tasks = release.get("scores", {}).get("tasks", {})
    expected = sum(model.get("graded", 0) for task in tasks.values()
                   for model in task.get("models", {}).values())
    if not expected:
        continue
    index = json.loads((export / "api/index" / f"{manifest.parent.name}.json").read_text())
    actual = sum(trial.get("graded") is True for trial in index["trials"])
    if actual != expected:
        raise SystemExit(f"{manifest.parent.name}: published {expected} graded trials, export has {actual}")
    print(f"{manifest.parent.name}: preserved {actual} graded trials")
