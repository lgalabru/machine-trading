# ADR 0032: Draw hidden scenarios from evaluator-owned seeds

Status: accepted (retroactive, 2026-12-04)

## Context

ADR 0001 proposed maintaining a second private dataset. The implemented runner
instead supplies a private batch seed to isolated verification. Public task
families remain available for practice and strategy research. The old record
no longer described how published evaluations were produced.

## Decision

We draw the hidden task scenarios inside verification from an evaluator-owned
seed. Candidate and anchors use matching draws. Agent inputs and public artifacts
must not expose that seed. Public family sampling is permitted within task limits.
Published session trajectories are evidence of completed work, not reusable unseen
holdouts for future tuning. New experiments draw fresh private seeds.

See [methodology](../reference/methodology.md#what-runs), the verifier scripts in
`bench/tasks/*/tests/test.sh`, and [`grade.rs`](../../crates/grader/src/grade.rs).
This records existing behavior rather than changing the scorer or old results.

## Consequences

One public task registry suffices; no second private Harbor dataset is required.
The operator must retain the private seed for reproducibility and protect it
through recovery. Repeated experiments can overfit a public generator even when
the exact draw is hidden. Calibration, exploit probes and fresh draws remain
necessary, and simulation performance does not establish live returns.
