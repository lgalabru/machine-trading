# ADR 0005: Recover execution from durable intent and finalized evidence

Status: accepted (2026-12-05)

## Context

A transport timeout does not prove nonlanding. Rebuilding a transaction or
resetting a ledger can double-spend exposure or erase already-consumed budget.

## Decision

We journal intent and reservations before transport, and reconcile against
finalized receipts. Bounded retries reuse the identical signed transaction.
Explicit proven nonlanding is distinct from an elapsed timeout. Checkpoints
preserve cumulative accounting and do not renew authority.

Setup validates caller-supplied funding and prepares supported accounts.
Funded AMM execution uses an explicit supported round-trip or inventory profile;
it is not generic permission to route arbitrary swaps. Inventory transitions
persist intent before sending and bind recovery to observed evidence. Renewing
a time window does not reset money limits. Economic receipts preserve unknown
classification rather than inventing rent, tips, profit or costs.

## Consequences

Unresolved evidence can stop throughput. Corrupt or missing authoritative
state needs investigation, not automatic deletion. Public infrastructure
provides mechanisms; operators retain private sizing and deployment policy.

## Implementation and verification

Read [`risk storage`](../../crates/runtime/src/live/risk/store.rs),
[`inventory transitions`](../../crates/core/src/inventory_cycle/mod.rs),
[execution contracts](../../specs/contracts/live-execution.md) and
[live scope](../../specs/reference/live.md).
Exercise replay, duplicate/conflicting receipts, torn state and restart cases.
Use `just risk-validator-check` with its required local validator setup.
