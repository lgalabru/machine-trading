# ADR 0026: Admit inventory and fees atomically

Status: accepted (2026-12-03)

## Context

ADR 0025 persisted inventory intent before fee admission in a separate store.
A crash between those writes leaves two authorities with different reservations.
Live inventory routes also need exact-output bridge legs, whose actual source
spend can be smaller than the reserved maximum.

## Decision

Store the bounded inventory checkpoint in the shared risk authority. Admit
inventory, exact signed transaction identity and native fee budgets in one
write-ahead event before transport. Settle both from the same finalized receipt.
Keep an unresolved transaction exclusive to its wallet across restarts.

Host-verified route plans are temporary proofs, not durable permissions. Bind
them to the complete message and a cached recent-blockhash expiry. Reserve the
maximum input, but account for actual finalized spend. Ordinary sends cannot
bypass a registered inventory cycle.

See [the design](../DESIGN.md) and [contracts](../CONTRACTS.md) for the APIs.

## Consequences

One durable write replaces the two-store admission boundary. A transport error
retains both reservations. Missing or ambiguous settlement evidence keeps the
wallet blocked. Older binaries cannot replay these events and must refuse the
journal; deployment rollback requires a compatible binary. The standalone
inventory store remains useful for offline consumers, not live fee admission.

Runtime lifecycle wiring, setup and market-data requirements remain separate
from these admission primitives.
