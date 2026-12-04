# Secret Ingredient: build a trading bot during the event

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

The original shows model training live, then runs the finished models. The
pending RFD 0012 proposes tools that help models design trading strategies
through experiments. It separates practice, candidate selection and final tests.
That is proposed work. Bot creation, practice runs, packaging and hidden tests
already provide a starting point.

## A simpler first version

Let teams write code, tune settings or train a small model. Require a final
Wasm bot rather than GPU training. Allow 40 minutes to build and 20 minutes for
the final show, only if a rehearsal confirms grading fits that schedule.

Use practice scenarios for the live leaderboard. Scores shown every minute become
training feedback, even if the cases themselves are hidden. They are not an
untouched final test. Lock each final bot before generating or revealing final
results. An optional separate set may help choose among finished bots, but limit
how often teams can query it and forbid revisions after seeing those results.

## What to add to mtx

Give each experiment a record of the exact bot, scenario set, limits and result,
identified by file hashes. Reuse command-line tools where possible. Show whether
a run is waiting, running, complete, failed or cancelled, and how much computing
it used. Start with two runs at once and 40 completed practice evaluations per
team. An interrupted build cannot become the final submission.

Accept submissions as one complete operation: check the bot, hash it, save its
settings and preserve the last accepted version. At the deadline, lock that
version, not whatever happens to be in the team's build folder. Later uploads
cannot replace it. Record compiler and dependency versions when building source.

Compare candidate bots on the same cases. Final-test settings must exclude
practice-only cases. Keep scenario secrets and scoring internals outside team
workspaces. Training exports contain only permitted practice data. Explain the
limits of reference scores; a reference bot is not necessarily the best possible
strategy.

## What Bot Shot handles

Bot Shot provides isolated workspaces, equal computing allowances, models or
GPUs, clocks, workspace resets and the broadcast. Publishing a hash on chain can
prove which file was locked, but does not store the file itself.

Save mid-match retraining for a later version. Once a model learns from a live
round, later rounds test adaptation, not performance on wholly unseen data.

## Checks and open questions

Test uploads at the deadline, unfinished builds, cancelled runs, duplicate
submissions and a coordinator crash after locking entries. Final scenarios must
not leak through logs, tools or caches. Rerun the locked bot and compare trading
results. Failed experiments still use the published computing allowance.

GPU training might use the entire event without producing a working bot. Start
with existing coding-agent tools and skills. Rehearse with four teams and measure
bots produced, working submissions and final-test duration before building custom
training tools or promising minute-by-minute updates.
