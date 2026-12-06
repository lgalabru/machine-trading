# ADR 0006: Benchmark methodology

Status: accepted · Living design
Updated: 2026-12-05

## Context

We need comparable evidence of strategy behavior, not a ranking driven by
known paths, incompatible scoring fallbacks or different anchor conditions.

## Decision

A coding agent produces an artifact under a fixed task, harness and resource
budget. Separate verification draws scenarios from an evaluator-owned private
seed. Candidate and anchors use matching draws. Public families may be studied;
the evaluator's seed and latent state stay private during evaluation.

We support one scorer. Headline scoring requires reference and informed
anchors; diagnostic ceilings cannot replace them. Average raw attempt scores
within a model/task, then clamp once. Average task headlines equally. Preserve
agent status, grading status, raw evidence and cost coverage independently.
Recovery can grade a saved artifact without repeating paid model calls.

## What the experiment measures

We evaluate the strategy an agent produces under a task and harness, not its
conversation fluency or future live profitability. A trial includes authoring
and a saved artifact's verification. A session is one simulated market path;
several sessions and anchors contribute to a trial. A model/task comparison
aggregates repeated attempts, and the overall leaderboard aggregates tasks.
These units must remain distinct in timing, cost and uncertainty claims.

Task fingerprints, image pins, scorer identity, harness configuration, draw
identity and attempt counts define comparability. Real protocol programs run
against controlled market paths, synthetic actors and modeled delivery.
Calibration constrains those models; it does not eliminate model risk.

## Scenario timing

MTX override offsets count from registration. Surfpool anchors a scenario at
the next producible slot, so the adapter subtracts one from positive offsets.
Offset zero also targets that next slot. Impact scripts explicitly start at
relative slot zero and translate their elapsed time to the same schedule.
The offline `scenario_timing` regression checks the actual account balances
after each produced slot. We do not refresh benchmark digests to conceal a
scheduling change.

## Scoring and uncertainty

No-op, reference and informed strategies define the scale at 0, 0.5 and 1 before
penalties. The informed strategy may know permitted latent state, not future
randomness. Loss weighting, risk charges and breach penalties are part of the
single implemented formula. The [scoring reference](../../specs/reference/grading.md)
owns the exact arithmetic; do not copy a second formula into a viewer or adapter.

Retain raw trial scores, including negative outcomes, before aggregation. Average
raw attempts within a task, then clamp once; average task headlines equally.
A mean of already-clamped attempt rewards is a different statistic. Keep Prime's
native aggregation separate from the imported official benchmark score.
Session-bootstrap intervals describe a trial, not automatically a model ranking.
Use compatible paired evidence for model comparisons and state what uncertainty
has actually been measured.

## Costs, failures and contamination

Record token usage, prices and coverage provenance. A partially priced total is
a lower bound, not a complete invoice; model costs exclude machine infrastructure.
Preserve failed attempts and missing usage. Selecting only successful bots changes
the experiment. Model-generated strategies may learn the public family, but their
hidden evaluation draw must remain private. Publishing completed trajectories
makes them unsuitable as fresh holdouts for subsequent selection or tuning.

## Consequences

Published trajectories are no longer unseen holdouts for later tuning.
Simulation results do not establish live returns. Release changes can invalidate
score comparisons. Missing billing data is unknown, not free usage. A point
ranking does not establish statistical significance.

## Evaluation and automation boundaries

The [evaluation lifecycle](0007-eval-lifecycle.md) owns artifact freezing,
session execution and evidence-preserving recovery. [Automation](0008-benchmark-automation.md)
owns worker admission and publication. Neither cache reuse nor a faster worker
permits fewer required sessions or a different scorer without a new experiment.

## Implementation and verification

Read [methodology](../../specs/reference/methodology.md),
[scoring](../../specs/reference/grading.md),
[`scoring.rs`](../../crates/grader/src/scoring.rs) and
[`rescore.rs`](../../crates/cli/src/rescore.rs).
Task scripts in [`bench/tasks`](../../bench/tasks) define the actual experiment;
run anchor, probe and task gates when changing it.
