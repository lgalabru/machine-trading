# ADR 0036: Route Studio prediction plans to measured replays

Status: accepted (retroactive, 2026-12-04)

## Context

Studio's editor and composer originally assumed a Phoenix perpetual market.
A prediction market has outcome tokens, a resolution and redemption instead
of perpetual exposure. Reusing the perp chart would hide those distinctions.
Displaying an agent-written trace would also confuse intended actions with
measured execution. We need the same workflow for manual and agent authoring.

## Decision

We route prediction requests through a typed plan, a venue executor and a
shared replay viewer. The composer receives explicit market context and the
prediction authoring contract. Manual editing uses the same validator and
Run prediction action. The plan describes quotes, optional trades, resolution
and a mandate; it does not supply execution balances.

The first executor uses the pinned Forecast issuer and venue binaries in
local Surfpool with synthetic accounts. It produces observed account frames
through simulation, mandate admission, submission, confirmation and a second
fresh execution. The UI displays those frames as outcome holdings, cash,
resolution, redemption and mandate findings. Selecting Perpetuals restores
the Phoenix flow. Venue-specific transaction knowledge stays in the adapter;
contract identity, policy auditing and display stay shared.

## Consequences

A scenario description becomes a reproducible offline experiment with frozen
input and measured output. Quote-only plans need no invented trades. Existing
replays remain inspectable without execution. A new venue needs an adapter,
not a replacement widget. The initial fixture cannot create arbitrary live
Jupiter events or execute prediction WASM strategies. Studio still opens a
bot workspace even when only prediction plans are used.

## References

- [Implementation flow](../DESIGN.md#authored-prediction-execution).
- [Studio test walkthrough](../../specs/venues/jupiter-forecast.md#test-the-studio-flow).
- [Plan and evidence contracts](../CONTRACTS.md#authored-prediction-scenarios).
- [Venue separation](0034-separate-prediction-contracts-from-venues.md) and
  [trade admission](0035-admit-offline-prediction-trades-from-simulation.md).
- [Protocol research](../RESEARCH.md).
