#!/bin/bash
# Grade /app/bot on a hidden set drawn now, from the batch's secret
# (MTX_EVAL_SEED, passed by Harbor from the host; the task never holds it).
# The grader runs the reference and the informed bot on the same sessions
# first, starts an offline surfnet per session, runs the bot as a strategy
# component, and writes the reward: scoring, 0 for doing nothing, 0.5 for
# the reference, 1 for the informed bot.
set -euo pipefail

# Hidden from the bot, readable by the bot's own user.
chmod -R go-rwx /tests
chmod -R a+rX /app/bot

# The bot can reach /logs (host bind mounts may ignore permissions). The
# grader treats a reward file a bot wrote as tampering; never leave one
# behind if the grader itself fails.
trap 'rm -f /logs/verifier/reward.json' ERR

# This script and the image it runs in must be the same task's: a build that
# mixed two tasks' files would grade the bot on the wrong market.
if [ "${MTX_TASK:-}" != "backrun-thin-pools" ]; then
  echo "test.sh: this is backrun-thin-pools's verifier, in an image built for" \
    "'${MTX_TASK:-}': its tests were mixed up at build time. Rebuild it." >&2
  exit 3
fi

if [ -z "${MTX_EVAL_SEED:-}" ]; then
  echo "test.sh: MTX_EVAL_SEED is empty: the batch didn't pass its secret, and" \
    "hidden sets are drawn from it. Export one before harbor run." >&2
  exit 3
fi

# Only a strategy component is graded, and it runs inside the grader with
# no files and no network: it can't reach another session, so the bot's
# sessions run several at a time, each on its own surfnet, and the report
# is the one they'd give one at a time. Up to four, as many as the
# verifier's 4 CPUs keep busy. The anchors are trusted: their sessions run
# four at a time, before the bot's.
# The informed bot, the 1 anchor, runs on the same sessions after the reference,
# told each session's latent state (each searcher's latency, search depth
# and bid rule, the calm flow's rate; never the triggers); the bot is told
# nothing.
# 144 sessions, twice most tasks' 72: the reference's share of
# the informed bot rides on the few quiet sessions a set holds, too few in
# 72 to keep it in the strength band (DESIGN.md, "Statistical power").
mtx grade \
  --informed /opt/mtx/anchors/backrun-thin-pools-informed \
  --draw backrun-thin-pools \
  --count 144 \
  --reference /opt/mtx/anchors/backrun-thin-pools \
  --anchor-jobs 4 \
  --jobs 4 \
  --scoring headline \
  --scoring-sessions \
  --components-only \
  --snapshot "$MTX_SNAPSHOT" \
  --bot /app/bot \
  --logs /logs/verifier/bot \
  --reward /logs/verifier/reward.json \
  --report /logs/verifier/report.json \
  --details /logs/verifier/sessions > /dev/null
