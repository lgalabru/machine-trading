# ADR 0007: Parallelize isolated sessions while preserving complete evidence

Status: accepted (2026-12-05)

## Context

Polling several futures in one task does not parallelize their CPU work.
Restarting expensive grading also wastes completed sessions unless their exact
inputs and complete evidence can be validated.

## Decision

Admitted sessions run on bounded CPU workers using Tokio's blocking pool.
Memory, user and job limits constrain admission. Session identity and seeds do
not depend on completion order. Cancellation joins owned work with a deadline.

Reuse component anchors only with compatible execution identity and complete
trajectory/log evidence. Persist completed isolated component sessions atomically
in private caller-owned storage. Reject corruption and concurrent writers.
Native process sessions remain fresh; observer and external turn-host effects
cannot be skipped by restoring a cached result.

## Consequences

Caches cost disk and must never expose hidden inputs to agents. They do not
checkpoint an active simulation or model call. Speed claims require before/after
measurements plus score and trajectory equivalence, excluding only elapsed time.

## Implementation and verification

Read [`grade.rs`](../../crates/grader/src/grade.rs),
[`session_checkpoint.rs`](../../crates/grader/src/session_checkpoint.rs),
[recovery contracts](../../specs/contracts/benchmark.md#artifact-recovery-verifier)
and the [harness](../../bench/harness/README.md).
Test changed identity, missing evidence, interrupted writes and cold/warm runs.
