# ADR 0006: Evaluate saved strategies on private matching draws with one scorer

Status: accepted (2026-12-05)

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

## Consequences

Published trajectories are no longer unseen holdouts for later tuning.
Simulation results do not establish live returns. Release changes can invalidate
score comparisons. Missing billing data is unknown, not free usage. A point
ranking does not establish statistical significance.

## Implementation and verification

Read [methodology](../../specs/reference/methodology.md),
[scoring](../../specs/reference/grading.md),
[`scoring.rs`](../../crates/grader/src/scoring.rs) and
[`rescore.rs`](../../crates/cli/src/rescore.rs).
Task scripts in [`bench/tasks`](../../bench/tasks) define the actual experiment;
run anchor, probe and task gates when changing it.
