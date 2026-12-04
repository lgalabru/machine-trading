# ADR 0020: Cache pinned Hermes source per benchmark worker

Status: accepted (2026-12-02)

## Context

Parallel 17.0.0 trials repeatedly failed during the Hermes installer's GitHub
clone step. API preflight passed, but no useful model evaluation followed.
Per-trial clone retries did not prevent the failure under concurrent startup.

## Decision

We fetch the pinned commit once per worker, under a bounded exclusive lock.
We archive its clean checkout and Git identity, then copy that public source
into each fresh trial. We verify the archive digest and commit in the trial.
The pinned installer runs its remaining stages against this source.

See [Benchmark harness installation](../DESIGN.md#benchmark-harness-installation).

## Consequences

Trials no longer depend on concurrent GitHub clones. Source transfer costs
local disk and container I/O instead. Dependency installation still needs
network access. The cache never contains credentials, sessions or trial state.
The first install remains bounded and fails if the pin cannot be fetched or
verified. No fallback to another Hermes revision is allowed.
