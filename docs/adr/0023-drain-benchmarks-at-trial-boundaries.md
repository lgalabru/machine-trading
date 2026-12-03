# ADR 0023: Drain benchmarks at trial boundaries

Status: accepted (2026-12-03)

## Context

Benchmark agents produce paid artifacts that can take hours to grade. Cancelling
an active Harbor task can discard useful progress. Harbor can reconcile saved
trial results on resume, but its normal interruption and resume paths can cancel
work or delete incomplete trial directories.

## Decision

We place a bounded admission controller around pinned Harbor 0.25.0. A drain
request stops admission and lets entire admitted trials finish, including
verification and artifact collection. We save the exact trial plan, retain
Harbor's result and configuration checks, and reject incomplete records before
Harbor can remove them. Job locks prevent duplicate execution. Batch resume
restores the original seed and proxy endpoint.

See [Benchmark drain and resume](../DESIGN.md#benchmark-drain-and-resume) and
[Managed benchmark lifecycle](../CONTRACTS.md#managed-benchmark-lifecycle).

## Consequences

A graceful stop may take as long as the slowest admitted trial. Completed model
work, trajectories and costs survive resume. We do not checkpoint within a
model call or simulation session. Forced kills still require explicit recovery
when records are incomplete. Legacy live processes require a separately
validated migration; adding these commands does not pause or retrofit them.
