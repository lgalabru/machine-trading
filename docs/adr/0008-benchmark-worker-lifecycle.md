# ADR 0008: Admit benchmark work only after worker validation and preserve paid work

Status: accepted (2026-12-05)

## Context

Provider reachability alone did not catch broken harness installation,
container resource limits or lost verifier progress before paid attempts began.

## Decision

Production workers run revision-bound canaries before admission. The 0.18
profile requests 64 GiB and eight CPUs per verifier, and 16 GiB per agent
sandbox. Readiness binds images, source and effective resources; a changed
profile invalidates it. Cache pinned public Hermes source per worker, verify
its identity inside trials, and never cache credentials or session state.

A drain stops new admissions and lets whole admitted trials finish. Resume
retains the exact plan, private seed and endpoint, checks saved records and
uses job locks. Incomplete records require explicit recovery. GitHub's remote
control uses a restricted SSH dispatcher, not a general-purpose shell.

## Consequences

A cold canary costs time but catches installation and grading failures before
model calls. Drain can take as long as the slowest admitted trial. A forced kill
is not a transparent pause. Changing source does not retrofit active workers.

## Implementation and verification

Read [benchmark operations](../../specs/reference/development.md#run-review-and-publish-a-bench),
[`ops/bench`](../../ops/bench), the [harness](../../bench/harness/README.md) and
[lifecycle contracts](../../specs/contracts/benchmark.md#managed-benchmark-lifecycle).
Validate effective container resources and checkpoint replay on each worker.
