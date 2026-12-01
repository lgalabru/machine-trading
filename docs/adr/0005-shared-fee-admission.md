# ADR 0005: Enforce shared live fee budgets below every hosted transport

Status: accepted (2026-11-30)

## Context

Per-strategy mandates do not reserve shared native fees across concurrent sends.
A policy callback inside a strategy cannot prevent another strategy spending the
same budget. The sidecar boundary permits private operators to link `mtx-core`,
not the runtime or kit. [Research](../RESEARCH.md#automated-trading-risk-controls-2026-11-30)
supports independent controls and layered holds.

## Decision

We put policy contracts in `mtx-core` and a shared durable fee authority below
hosted RPC and TPU sends. Operators supply explicit limits. Admission persists
all scope reservations before transport. Only finalized receipts settle costs.
We use bounded atomic snapshots with a separate lifetime process lock.
See [DESIGN](../DESIGN.md#risk-policy-and-enforcement) and the
[contracts](../CONTRACTS.md) for the implementation and precise scope.

## Consequences

Live configurations must explicitly supply fee budgets. Restart preserves
spending and unknown outcomes. Operator resume cannot clear accounting faults.
Disk sync and RPC quotes add latency. A full bounded epoch stops admission;
there is no automatic accounting reset or evidence eviction.

Fee enforcement does not establish token inventory or portfolio valuation.
Pool hosting stays shadow-only. Risk holds also block cancellation transactions;
operators must distinguish a fee hold from the existing cancellation command.

## Possible future improvements

A proven journal compaction protocol can remove finalized, expired signatures
while retaining cumulative totals. Full portfolio valuation and dedicated
risk-reduction budgets remain in RFD 0009.
