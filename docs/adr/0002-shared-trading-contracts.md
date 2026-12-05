# ADR 0002: Separate economic positions from venue interactions

Status: accepted (2026-12-05)

## Context

A position is economic exposure. An order book, AMM or lending market is an
interaction mechanism. Conflating these with a venue name makes policy and
reporting depend on protocol-specific implementation details.

## Decision

We define common holdings, market references, orders, fills and mandates in
`mtx-core`. Venue adapters map protocol accounts and instructions to these
contracts. The SDK exposes the capabilities a strategy can compose without
making the strategy own signing or execution authority.

Atomic sheet groups compile into one transaction in sheet order. Host-owned
compute-budget instructions precede the group; flash borrowing and repayment
surround its body. All lines succeed or fail together. A simulation's trigger
can end a turn inside a slot so the bot and competitors act after that trigger.
Unsupported actions or evidence requirements fail explicitly.

## Consequences

Adding a venue requires proving its mapping and supported capabilities.
Listing a market kind does not imply every adapter implements it. Economic
accounting and mandate semantics can be reused across hosts.

## Implementation and verification

Read [`core`](../../crates/core/src/lib.rs),
[`kit`](../../crates/kit/src/lib.rs), [the mandate](../../specs/mandate.md),
[position profiles](../../specs/positions) and [venue profiles](../../specs/venues).
Test atomic failures as well as each adapter's successful path.
