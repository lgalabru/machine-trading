# ADR 0006: Append durable risk events instead of rewriting the ledger

Status: accepted (2026-11-30)

## Context

The initial fee authority rewrote its whole snapshot for each admission. A local
debug measurement reached 29.97 ms p99 in the last 128 of 1024 admissions.
Cost grew with retained history. The owner requires low latency.

## Decision

We preserve the policy and enforcement boundary of ADR 0005. We replace its
snapshot-per-event storage with an initial version 2 snapshot and an append-only
log. Each bounded frame carries a length, sequence and checksum. We sync each
append before transport. Recovery replays every frame and validates ledger totals.
See [DESIGN](../DESIGN.md#risk-policy-and-enforcement).

## Consequences

Admission writes scale with event size. Budget checks use maintained totals,
validated independently against reservations during recovery. A storage error
holds admission until recovery. A missing log, corrupt frame or torn tail refuses
startup. Version 1 snapshots require an explicit migration; none is automatic.

The log holds at most 16384 events and the ledger retains at most 4096 transaction
identities. Capacity exhaustion stops admission. We do not evict evidence or
reset budgets. RPC calls and a durable sync remain on the admission path.
This decision does not establish a production latency guarantee or add portfolio
valuation. Those requirements remain in RFD 0009.
