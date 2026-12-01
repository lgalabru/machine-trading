# ADR 0012: Preserve economic evidence without inventing costs

Status: accepted (2026-12-01)

## Context

Fee-only settlement loses token movements and native transfers. A receipt's
native debit does not distinguish a margin deposit from rent, tips or a loss.
Separate reads can also describe different banks and double-count shared wallets.

## Decision

We persist finalized economic flows with fee reconciliation in one event. We
track wallet inventory once per owner at one finalized bank. Cash movement remains
unclassified until a trusted adapter identifies its economic purpose. We require
slot-bound finalized venue evidence before declaring a host flatten complete.
See [shared accounting](../DESIGN.md#shared-wallet-accounting-and-recovery-evidence)
and [research](../RESEARCH.md#finalized-economic-and-recovery-evidence-2026-12-01).

## Consequences

Inventory scans stay outside admission. Unknown token layouts and ambiguous
receipt ordering are visible failures, not zero exposure. This provides wallet
coverage and cash-flow evidence, not automatic venue valuation or live pool
permission. Fee migrations preserve historical costs and require a reconciled
hold. Operators retain responsibility for explicit funding values and launch
configuration. Older accounting binaries are not valid rollback targets.
