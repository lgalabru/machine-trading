# ADR 0018: Quote host exits on the control path

Status: accepted (2026-12-02)

## Context

Host exits shared the trading fee cache. The shared balance worker introduced
by [ADR 0031](0031-share-declared-balance-observations.md) can lag a finalized
receipt. That correctly invalidates trading evidence and starts refresh backoff.
The live-control integration test reproduced cancellation failures after plugin
restart. Retrying the whole kill command did not reliably recover: one strategy's
successful cancellation could invalidate evidence needed by another.

## Decision

Host exits use uncached fee admission on the control path. They quote the exact
transaction and wait at most ten seconds for the existing balance worker to
provide fresh evidence covering settlement. They add no balance RPC scan.
Ordinary orders keep their refreshed cache and immediate refusal on stale data.

The shared authority still applies native balance, fee ceilings, total budgets,
reserved exit capacity, durable reservation and signature deduplication. See
[Host exits and risk holds](../DESIGN.md#host-exits-and-risk-holds).

## Consequences

Cancellation can wait for a shared poll and makes its own fee and blockhash
requests. It no longer depends on the trading refresher's backoff schedule.
Unavailable evidence still refuses admission at the deadline. A failed exit
retains the kill hold and reports unfinished cancellation.
