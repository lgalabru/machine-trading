# ADR 0027: Keep operator context advisory and scoped

Status: accepted (2026-12-04)

## Context

An operator may assemble private policy outside a sandboxed component. Linking
that policy into the public runtime would blur the public execution boundary.
Passing arbitrary RPC calls would expose credentials and permit unbounded work.

## Decision

We expose a local `mtxStrategyContext` read bound to the running inventory
strategy, wallet and inventory sequence. The host reads a bounded regular file
off the admission path. Context expires within one second. Operators publish by
atomic rename. A separate read-only quote example reuses bounded pool snapshots.

The runtime independently validates orders, fees, mandates and finalized
receipts. Context cannot supply authority. See
[operator policy context](../DESIGN.md#operator-policy-context) and its contract.

## Consequences

Private policy can evolve without entering public infrastructure. Operators
must handle stale context, durable policy state and unavailable inputs. File
publication adds an explicit local boundary and is unsuitable for large history
payloads. No model or external HTTP call is required by transaction admission.
