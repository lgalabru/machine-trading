# ADR 0022: Renew time windows without resetting execution budgets

Status: accepted (2026-12-03)

## Context

A funded run can expire without exhausting its fee or submission budgets.
Reinstalling its strategy cannot legitimately reset the durable run. Moving
funds to another wallet would create a separate allocation rather than explain
what happened to the existing one. The profile in ADR 0015 remains applicable.

## Decision

We allow an explicit time-only renewal of an expired admitted run. The held
authority verifies its exact journal sequence, settled receipts, unambiguous
accounting and a positive window of at most one day. The distinct renewal event
preserves original policy, start time, paid costs and cumulative submissions.
The [design](../DESIGN.md#explicit-run-renewal) and
[contract](../CONTRACTS.md#round-trip-run-renewal) define admission and replay.

## Consequences

A renewal cannot release a hold, reset an exhausted count or erase a receipt.
It is not automatically repeated by the runtime or model. Readers that do not
understand renewal events refuse recovery; rollback must retain a compatible
ledger reader. Window state is exposed separately from strategy stepping.
