#!/usr/bin/env bash
# Wait for batches on the bench machines to end, from a GitHub workflow,
# then write each one's report to the run's summary.
#
#   ops/bench/wait.sh <minutes> <machine>=<batch>...
#
# <machine> is a place in BENCH_HOSTS (see ops/bench/ssh.sh). It asks each
# machine's dispatcher for `status` every few minutes, until every batch is
# done, one fails, or <minutes> pass. Exit 0 when all are done, 1 when one
# failed, was stopped or quarantined, 3 when time ran out: re-run the job,
# and it waits again from where the batches are.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"

# GitHub-hosted jobs end at six hours; the caller's timeout sits above this.
MINUTES_MAX=345
POLL_SECONDS=300
BATCHES_MAX=9

minutes="$1"
shift
[[ "$minutes" =~ ^[0-9]+$ ]] && [ "$minutes" -ge 1 ] && [ "$minutes" -le "$MINUTES_MAX" ] \
  || { echo "::error::minutes: 1 to $MINUTES_MAX"; exit 2; }
[ "$#" -ge 1 ] && [ "$#" -le "$BATCHES_MAX" ] || { echo "::error::1 to $BATCHES_MAX batches"; exit 2; }
for pair in "$@"; do
  [[ "$pair" =~ ^[0-9]=[0-9]{8}-[0-9]{6}-x[0-9]+$ ]] || { echo "::error::bad <machine>=<batch>: $pair"; exit 2; }
done

status() { BENCH_MACHINE="${1%%=*}" bash "$here/ssh.sh" status "${1#*=}"; }

deadline=$(( $(date +%s) + minutes * 60 ))
while :; do
  pending=0
  failed=0
  for pair in "$@"; do
    state="$(status "$pair" | sed -n 's/^state=//p')"
    echo "$(date -u +%H:%M) machine ${pair%%=*} ${pair#*=}: ${state:-unknown}"
    case "$state" in
      done) ;;
      canary|running) pending=$((pending + 1)) ;;
      *) failed=$((failed + 1)) ;;
    esac
  done
  if [ "$failed" -gt 0 ] || [ "$pending" -eq 0 ]; then break; fi
  if [ "$(date +%s)" -ge "$deadline" ]; then break; fi
  sleep "$POLL_SECONDS"
done

for pair in "$@"; do
  {
    echo "### Machine ${pair%%=*}: \`${pair#*=}\`"
    echo
    echo '```'
    status "$pair"
    echo '```'
  } >> "${GITHUB_STEP_SUMMARY:-/dev/stdout}"
done
if [ "$failed" -gt 0 ]; then echo "::error::a batch failed, was stopped or quarantined"; exit 1; fi
if [ "$pending" -gt 0 ]; then
  echo "::error::still running after $minutes minutes: re-run this job to wait again"
  exit 3
fi
