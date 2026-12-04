# ADR 0016: Separate positions from interaction endpoints

Status: accepted (2026-12-01)

## Context

The site groups perpetuals, spot, money markets, AMM pools and stake pools as
instruments. The same vocabulary describes both permitted endpoints and the
account's economic state. The AMM profile consequently describes LP accounting
alongside implemented swaps, even though the runtime cannot manage LP positions.

## Decision

We distinguish positions, market mechanisms, venues and strategies in the
[design](../DESIGN.md#positions-and-interaction-mechanisms). Position profiles
define assets, claims and obligations. Market profiles define interactions.
Market-making is a strategy. Proposed LP and staking support stays explicit.

We rename mandate references to `MarketRef` and distinguish order-book products
from AMM and lending mechanisms in `MarketKind`. `Holding` represents economic
state. The component profile vocabulary is `InterfaceKind`, with exhaustive
conversion at the wire boundary. The [contract](../CONTRACTS.md#positions-and-interaction-endpoints)
lists the API changes. Existing mandate JSON and WIT representations stay stable.

## Consequences

Rust consumers migrate once in the experimental release. Published page URLs
redirect to canonical position and market pages. Task and guide authoring must
identify the position, interaction mechanism and strategy separately. An adapter
for a new venue does not imply support for a new claim, valuation or action.

This change adds no LP or staking execution and does not alter position limits,
valuation or benchmark scoring. Their implementation needs separate evidence.
