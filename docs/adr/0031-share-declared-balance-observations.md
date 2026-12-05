# ADR 0031: Share declared balance observations

Status: accepted (2026-12-02)

## Context

Wallet-wide token scans duplicate RPC work and require an indexed endpoint.
Strategies need the same finalized account evidence during setup and execution.
The operator also needs inventory observations when no strategy is active.

## Decision

One dedicated thread batches declared accounts through `getMultipleAccounts`.
Strategies subscribe through a bounded channel. Change notifications coalesce;
freshness advances even when balances do not change. The worker uses a slower,
configurable idle interval after all subscribers leave. Setup consumes the same
cache. Transaction history has a separate optional endpoint because low-latency
submission nodes do not necessarily retain it.

See [DESIGN](../DESIGN.md) and the inventory section of
[CONTRACTS](../CONTRACTS.md) for limits and wire fields.

## Consequences

RPC work scales with unique declared accounts, not strategy count. We retain
known declarations for idle Portfolio reads. This view is not a discovery scan
of every wallet account. Missing, unsupported or stale evidence never admits
spending or clears a risk hold. Operators configure history for the same cluster.
