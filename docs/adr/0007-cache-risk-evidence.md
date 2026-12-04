# ADR 0007: Refresh fee and balance evidence outside hosted submission

Status: accepted (2026-11-30)

## Context

Shared admission queried fees, balance and one receipt before every send.
Network latency dominated the policy checks and delayed unrelated strategies.
The transaction builder already supplies explicit compute limits.

## Decision

Hosted transports refresh evidence every 250 ms with one task per strategy and
no queued refresh work. A snapshot expires after one second, measured from the
start of the reads. Missing or failed evidence refuses submission. We quote a
one-signature message for a specific blockhash and derive the supported message's
fee from its signatures, explicit compute limit and compute price. Eight recent
quotes cover refresh boundaries, expiring after two seconds. The builder receives
the quoted blockhash. Precompiles, durable nonces, unresolved programs and unknown
compute instructions are refused. See [contracts](../CONTRACTS.md).

Receipt reconciliation runs outside submission. Costs settled after the balance
observation are subtracted from that balance. Outstanding reservations remain
charged by the shared authority. Every admission still waits for its durable log
append before transport. The explicit uncached transport remains available for
integration clients and testing, with exact message fee RPCs.

## Consequences

Warmed hosted admission performs no risk RPC calls. Initialization and stale
snapshots can refuse an order. This is deliberate: no speculative balance or fee
is substituted. External wallet writes remain outside this single authority's
control. The cache is not an inventory or mark-to-market engine.

The supported fee formula follows [Solana's fee documentation](https://solana.com/docs/core/fees).
Protocol changes require review, fresh quote evidence and compatibility tests.
