#!/usr/bin/env bash
# Ask the bench machine's dispatcher (ops/bench/bench-dispatch) for one
# command, from a GitHub workflow: `ops/bench/ssh.sh status`.
#
# Reads BENCH_KEY (the workflow's private key), BENCH_KNOWN_HOSTS (each
# machine's host key line, so a machine that isn't one is refused),
# BENCH_HOSTS (the machines' addresses, space-separated, the first one
# first; BENCH_HOST, a single address, if it is unset) and BENCH_USER, all
# environment secrets. BENCH_MACHINE picks a machine by its place in
# BENCH_HOSTS, from 0 (the default). The key's authorized_keys entry pins
# it to the dispatcher: the arguments reach it as SSH_ORIGINAL_COMMAND and
# nothing else runs. Standard input goes through: a secret piped from one
# machine's `seed` reaches the other's `shard` without being printed.
set -euo pipefail
: "${BENCH_KEY:?}" "${BENCH_KNOWN_HOSTS:?}" "${BENCH_USER:?}"
read -r -a hosts <<< "${BENCH_HOSTS:-${BENCH_HOST:?}}"
machine="${BENCH_MACHINE:-0}"
[[ "$machine" =~ ^[0-9]$ ]] && [ "$machine" -lt "${#hosts[@]}" ] \
  || { echo "ssh.sh: no machine $machine among ${#hosts[@]}" >&2; exit 2; }
host="${hosts[$machine]}"
dir="$(mktemp -d "${RUNNER_TEMP:-/tmp}/bench.XXXXXX")"
trap 'rm -rf "$dir"' EXIT
(umask 077 && printf '%s\n' "$BENCH_KEY" > "$dir/key" && printf '%s\n' "$BENCH_KNOWN_HOSTS" > "$dir/known_hosts")
ssh -i "$dir/key" -F /dev/null \
  -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=yes \
  -o UserKnownHostsFile="$dir/known_hosts" -o ConnectTimeout=20 \
  "$BENCH_USER@$host" "$*"
