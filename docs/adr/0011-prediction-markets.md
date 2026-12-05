# ADR 0011: Execute prediction plans through venue adapters and measured account frames

Status: accepted (2026-12-05)

## Context

Binary outcome contracts separate issuer, trading venue and discovery route.
An authored quote path cannot prove actual holdings or policy compliance.

## Decision

Common schemas describe the contract, outcome mints, listing, plan and replay.
The Forecast adapter validates its supported fixture and policies, then runs
the real pinned issuer and venue binaries on local Surfpool with synthetic
accounts. Quote-only steps observe without inventing trades. Supported actions
buy or sell either outcome; the binary round resolves and redeems the winner.

Freeze the input, simulate each exact trade, audit observed balances through
MTX's shared mandate checker, and bind one admission to that transaction.
Confirmed balances must match. Repeat on a fresh instance and publish complete
evidence atomically. The shared UI reads normalized frames, not venue-specific
transaction logic.

## Consequences

Another venue needs an adapter and evidence mapping, not a replacement viewer.
This is an offline historical fixture, not arbitrary live Jupiter events,
prediction WASM strategies or a graded prediction benchmark. Unsupported
policies and payout models fail explicitly. First use builds pinned tooling.

## Implementation and verification

Read [`prediction`](../../crates/core/src/prediction/mod.rs),
[`CLI adapter`](../../crates/cli/src/prediction.rs),
[`executor`](../../ops/research/jupiter-forecast/execute.py),
[prediction contracts](../../specs/contracts/prediction.md) and
[Studio testing](../../specs/venues/jupiter-forecast.md#test-the-studio-flow).
The protocol suite covers both winners, buy/sell paths and admission rejection.
