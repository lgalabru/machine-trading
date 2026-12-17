#!/usr/bin/env bash
# The dispatcher's release path on fake batches, as GitHub drives it:
# a guinea pig and a share on the first machine, a share on another, each
# graded on the guinea pig's secret; the other's exported, then all three
# gathered into one batch. Linux (GNU tar, find, cp -l), as the machines.
#
#   bash ops/bench/test_dispatch.sh
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

seed="$(printf '%064x' 42)"
other_seed="$(printf '%064x' 43)"

# A machine: its own HOME and checkout, with the scripts the dispatcher runs.
machine() {
  local home="$work/$1"
  mkdir -p "$home/logs" "$home/repo/jobs/bench" "$home/repo/ops" "$home/repo/bench/harness"
  cp -R "$root/ops/bench" "$home/repo/ops/bench"
  cp "$root/bench/harness/models.py" "$root/bench/harness/models.toml" "$home/repo/bench/harness/"
  cp "$root/bench/report.py" "$home/repo/bench/"
  # A key for the gathered batch's scan to look for; none of the files hold it.
  echo "HERMES_API_KEY=test-key-not-in-any-file" > "$home/.machine-trading.env"
}

# A finished batch of <models> on <machine>, graded on <seed>.
batch() {
  local home="$work/$1" name="$2" secret="$3"
  shift 3
  local dir="$home/repo/jobs/bench/$name"
  mkdir -p "$dir"
  printf '%s' "$secret" > "$dir/.seed"
  python3 -I - "$dir/batch.json" "$@" <<'PY'
import json, sys
models = sys.argv[2:]
json.dump({"models": models, "attempts": 1, "concurrent": 4, "version": "0.18.0",
           "timeout_multiplier": 1.0, "effort": None, "web": False, "metric": "m",
           "commit": "c" * 40, "graceful": True, "anchor_cache": True,
           "harness": {m: {"agent": "hermes", "version": "v1"} for m in models}},
          open(sys.argv[1], "w"))
PY
  for model in "$@"; do
    mkdir -p "$dir/model-$model/task__1"
    echo "{\"trial_name\": \"task__1-$model\"}" > "$dir/model-$model/task__1/result.json"
  done
  touch "$dir/.scan-passed"
  echo 0 > "$home/logs/$name.exit"
}

dispatch() {
  local home="$work/$1"
  shift
  HOME="$home" MTX_BENCH_REPO="$home/repo" SSH_ORIGINAL_COMMAND="$*" \
    bash "$here/bench-dispatch"
}

expect_fail() {
  if "$@" > /dev/null 2>&1; then echo "FAIL: expected a refusal: $*"; exit 1; fi
}

machine one
machine two
batch one 20261217-100000-x1 "$seed" guinea
batch one 20261217-110000-x1 "$seed" alpha beta
batch two 20261217-110001-x1 "$seed" gamma
batch two 20261217-110002-x1 "$other_seed" delta

[ "$(dispatch one seed 20261217-100000-x1)" = "$seed" ]
dispatch one status 20261217-100000-x1 | grep -x 'state=done' > /dev/null

release="$(dispatch one gather 20261217-100000-x1 20261217-110000-x1 | sed -n 's/^release=//p')"
[ -n "$release" ]
dispatch two export 20261217-110001-x1 | dispatch one import "$release" 2 > /dev/null
# A share graded on another secret is refused at the door.
expect_fail bash -c "$(declare -f dispatch); work='$work' here='$here'; \
  dispatch two export 20261217-110002-x1 | dispatch one import '$release' 3"
rm -rf "$work/one/repo/jobs/bench/$release/.parts/3"
dispatch one merge "$release" > /dev/null

dir="$work/one/repo/jobs/bench/$release"
python3 -I - "$dir/batch.json" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1]))
assert plan["models"] == ["guinea", "alpha", "beta", "gamma"], plan["models"]
assert len(plan["parts"]) == 3
PY
for model in guinea alpha beta gamma; do [ -f "$dir/model-$model/task__1/result.json" ]; done
[ ! -e "$dir/.parts" ] && [ -e "$dir/.scan-passed" ]
dispatch one status "$release" | grep -x 'state=done' > /dev/null
# The guinea pig's batch is untouched by the gathering.
[ -f "$work/one/repo/jobs/bench/20261217-100000-x1/model-guinea/task__1/result.json" ]

# A machine that already has a share of this release names it rather
# than starting another, so the full step can be re-run.
echo 20261217-100000-x1 > "$work/one/logs/20261217-110000-x1.origin"
[ "$(dispatch one shard 20261217-100000-x1 "$(printf 'c%.0s' {1..40})" 0.18.0 1 4 1 alpha beta \
  | sed -n 's/^batch=//p')" = 20261217-110000-x1 ]

# `agents=N` before the models is accepted up to the trials at a time.
[ "$(dispatch one shard 20261217-100000-x1 "$(printf 'c%.0s' {1..40})" 0.18.0 1 4 1 agents=4 alpha beta \
  | sed -n 's/^batch=//p')" = 20261217-110000-x1 ]
expect_fail dispatch one shard 20261217-100000-x1 "$(printf 'c%.0s' {1..40})" 0.18.0 1 4 1 agents=5 alpha
expect_fail dispatch one shard 20261217-100000-x1 "$(printf 'c%.0s' {1..40})" 0.18.0 1 4 1 agents=2

# What a read-only key and bad arguments get.
expect_fail env HOME="$work/one" SSH_ORIGINAL_COMMAND="seed 20261217-100000-x1" \
  bash "$here/bench-dispatch" --read-only
expect_fail dispatch one seed ../../etc
expect_fail dispatch one export 20261217-999999-x1
echo "dispatch: release path ok"
