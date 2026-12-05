# Benchmark methodology

Machine Trading evaluates the trading strategy an agent produces under a fixed
task and harness. It measures behavior in simulated markets. It does not measure
live returns or certify that a model can safely manage a funded wallet.

## What runs

A task supplies instructions, a mandate, practice scenarios, a snapshot and
pinned agent/verifier images. The coding agent builds and tests a strategy, then
submits its component. The separate verifier evaluates that saved artifact on
hidden scenarios. A failed agent can still leave a gradable artifact, so agent
status and grading status are distinct evidence.

The runner creates one private evaluation seed per batch. Only verification
receives it. Each task draws its family from that seed and runs the candidate
and its anchors on matching sessions. Public generators may be studied and
sampled; the evaluator's draw and latent values remain private during evaluation.
Published trajectories reveal completed sessions, so these must not be treated
as an unseen test set for a later tuned strategy. New evaluations need fresh
private draws. The design is recorded in [ADR 0032](../adr/0032-draw-hidden-scenarios-from-private-seeds.md).

The current source release `17.0.0`, publicly labeled `0.17.0`, has seven tasks.
Five draw 72 sessions per candidate. `backrun-thin-pools` and `liquidation-flash`
draw 144. Anchor sessions add verification work; a trial is not one simulation.
The checked-in `bench/tasks/*/tests/test.sh` scripts define these counts.
The published run has five attempts per model/task, 15 models and 525 attempts.
Those are release facts, not universal defaults for future evaluations.

## What is held constant

Interpret results with their task fingerprint, scoring-spec hash, dataset digest,
image pins, harness/model configuration, attempt count and hidden draw identity.
Changing those can change the experiment. A model label alone is insufficient.
Task revisions can change markets, mandates, reference strength and scale, so
scores across releases are not automatically comparable.

Strategies share the declared resource and mandate constraints. The simulation
uses real protocol programs in an offline chain snapshot, together with generated
market paths, synthetic actors and a modeled transaction-delivery layer. Mainnet
calibration informs distributions; it does not turn a generated session into an
observed future market. See [market calibration](market-calibration.md) and
[transaction modeling](tx-layer.md).

## Scores, uncertainty and costs

The [grading reference](grading.md) defines the three anchors, loss weighting,
risk charge, breach penalties and fatal outcomes. A candidate's sessions produce
one raw trial score. For the official model/task headline, average raw trial
scores and then clamp once to `[0, 1]`. The cross-task headline averages the task
scores equally. Averaging already-clamped trial rewards is a different statistic.
Prime's native mean reward and the imported official `benchmark_score` are
therefore kept separately.

A trial's session-bootstrap interval is not a confidence interval for a model
ranking. `mtx bench rescore` can compute paired model comparisons when evidence
is compatible. The ordinary leaderboard's point ordering does not establish a
statistically significant difference. Cross-task confidence intervals and an
interquartile-mean summary are not currently publication guarantees.

Reported API costs retain unknown coverage. A partially priced total is a lower
bound, not zero cost and not a complete bill. Agent token/cost accounting excludes
benchmark-machine infrastructure. Provider failures, missing usage and saved
artifacts remain visible in evidence. See the [harness](../../bench/harness/README.md).

## Recovery and publication

Recovery grades saved artifacts without new model calls. Component baselines and
completed component sessions can be reused only with matching execution identity
and full required evidence. Native process anchors run fresh. Resource changes
and replacement graders need provenance; a matching file hash alone does not
prove semantic equivalence. Forced interruption of a model call is not transparent
resume. [Design](../DESIGN.md#benchmark-drain-and-resume) explains the boundaries.

A release is accepted only after source integrity, Harbor, Hugging Face, Prime
and live Pages checks pass. Package installation is not evaluation publication;
Prime imports do not prove hosted execution parity. Existing approval policies
still apply. See [publication operations](development.md#accept-a-benchmark-publication).

Implementation: [`grade.rs`](../../crates/grader/src/grade.rs),
[`scoring.rs`](../../crates/grader/src/scoring.rs),
[`rescore.rs`](../../crates/cli/src/rescore.rs),
[`publication checks`](../../ops/publication/verify.py).
