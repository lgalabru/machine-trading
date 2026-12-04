# ADR 0010: Checkpoint fee ledgers without resetting budgets

Status: accepted (2026-12-01)

## Context

The bounded WAL and retained signatures previously stopped long-lived operation.
Deleting old state would erase paid fees or unresolved reservations. A timer does
not prove a transaction can no longer execute.

## Decision

We publish snapshots with absolute WAL sequences before replacing the log.
We retire only finalized transactions whose recorded recent blockhash has expired
in the finalized bank. We retain cumulative paid fees in each scope and preserve
unresolved reservations, holds and faults. See [maintenance design](../DESIGN.md#fee-ledger-maintenance).

## Consequences

Storage remains bounded without granting new capital. Legacy records without
expiry provenance stay retained. Unsupported readers refuse retirement. The
warm admission path gains no network round trip. A periodic checkpoint adds
snapshot serialization and durable writes. Older binaries refuse the extended
ledger, so rollback cannot discard newer accounting state.
