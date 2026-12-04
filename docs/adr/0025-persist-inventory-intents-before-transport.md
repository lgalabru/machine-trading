# ADR 0025: Persist inventory intents before transport

Status: superseded by [0028](0028-admit-inventory-and-fees-atomically.md)

## Context

Atomic round trips do not hold inventory between transactions. An inventory
strategy needs a recoverable relationship between its reserved order, exact
transaction and finalized token deltas. A transport timeout cannot distinguish
an unsent transaction from a transaction that landed without an observed receipt.

## Decision

Keep a bounded, policy-bound transition kernel in `mtx-core`. Keep storage in
`mtx-runtime`, reusing the process lock and atomic snapshot writer. Permit one
pending intent per cycle. Persist it before fee admission and transmission.
Only an exact finalized receipt or independently verified blockhash expiry can
resolve it. Failures retain buy quota. Exits remain possible after buy exhaustion.

Apply proportional integer cost basis to finalized sales and retain rounding
residue until the final exit. Keep native fees in the existing shared authority.
Reject nonzero intermediate-token residuals instead of calling them settlement.
See [the design](../DESIGN.md#inventory-cycle-recovery) and
[contract](../CONTRACTS.md#inventory-cycle-transition-kernel).

## Consequences

A crash before transmission may leave an intent pending until verified expiry.
This costs availability but avoids duplicate exposure. File and directory
synchronization occurs on order transitions, not market updates. The new store
is not a live execution profile: route verification, shared wallet exclusivity
and fee admission must still be connected before enabling an inventory strategy.
