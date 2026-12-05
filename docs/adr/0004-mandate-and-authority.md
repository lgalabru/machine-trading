# ADR 0004: Keep execution authority below strategies and advisory agents

Status: accepted (2026-12-05)

## Context

A model proposal, UI button or transport fallback must not become a second
route around mandate checks and shared wallet budgets.

## Decision

The host admits actions under explicit caller-supplied policy. All hosted
transports share fee admission. Admission reserves portfolio, wallet and
strategy budgets durably before transmission. Missing, stale or inconsistent
evidence refuses admission. Unknown transaction outcomes retain reservations.

Control holds compose; clearing an operator hold cannot clear an accounting
fault. Host exits use explicitly reserved capability and still obey budgets,
balances and faults. Human inbox responses and operator context are advisory.
Neither can rewrite the mandate or grant signing authority.

## Consequences

Strategies sharing a payer must share one authority and ledger. Independent
state files or external wallet users are not coordinated by a process lock.
Fee accounting is not complete portfolio valuation. Unsupported policy evidence
must remain visible as incomplete or refused, never silently compliant.

## Implementation and verification

Read [`mandate.rs`](../../crates/core/src/mandate.rs),
[`risk`](../../crates/core/src/risk.rs),
[`hosted risk`](../../crates/runtime/src/live/risk/mod.rs),
[wire contracts](../../specs/contracts/live-risk.md) and
[sidecar commands](../../specs/reference/sidecar.md).
Run `just risk-check`; validator integration is a separate check.
