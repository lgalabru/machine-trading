# ADR 0021: Reuse component baselines with their evidence

Status: accepted (2026-12-02)

## Context

Harbor holds a trial slot through both model execution and grading. Each model
job originally had three slots. Verifiers requested four session workers but
6 GiB admitted only two under the grader's memory accounting. Identical hidden
sets also repeated their reference, informed and no-op evaluations per attempt.

The existing saved-anchor format validates component execution identity. It
does not support native-process anchors and omits their full trajectory files.
Using it alone would remove evidence from the benchmark viewer.

## Decision

We expose Harbor's separate agent concurrency limit and a worker-wide grading
limit. The release 0.17 recovery profile uses 12 GiB per verifier;
[ADR 0029](0029-gate-production-benchmarks-on-worker-canaries.md) defines the
larger production profile for 0.18.0 onward. We reuse only component baselines,
with their complete trajectory and log evidence, in a private worker cache.
The grader verifies identity before reuse; the adapter verifies evidence hashes.
Native-process anchors continue to run fresh. We retain the original grading
execution deadline separately from bounded queue waits.

See [Benchmark scheduling and baseline reuse](../DESIGN.md#benchmark-scheduling-and-baseline-reuse).

## Consequences

Repeated component baselines consume less compute without removing attempts or
hidden sessions. Warm readers grade concurrently. The first grade still computes
the baselines. The cache consumes disk space and must remain inaccessible to
agents. Three release 17 tasks cannot use this optimization. Existing Harbor
jobs need a new process to adopt scheduling changes; RAM can be raised live.
