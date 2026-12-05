# ADR 0034: Separate prediction contracts from trading venues

Status: accepted (2026-12-04)

## Context

The Forecast protocol replay proved issuer and venue behavior, while
Studio and scenario play assumed Phoenix markets. Treating Jupiter as the
contract, venue and router would prevent reuse for another listing.
The existing replay did not provide live mandate admission.

## Decision

We normalize binary contracts, issuer identity, venue listings and recorded
account frames in `mtx_core::prediction`. Venue exporters own protocol
knowledge. The UI consumes shared evidence without venue branches. We use
explicit spot outcome-mint references for recorded holdings and fill-side
audits, with no new mandate version. Missing evidence refuses compliance.

## Consequences

Another venue can export the same contract without changing the viewer.
Recorded inspection cannot authorize live trading. The first schema is
limited to binary, equal-scale, winner-takes-collateral settlement. A live
adapter requires admission and transaction accounting separately.

See [design](../DESIGN.md#prediction-market-inspection),
[contract](../CONTRACTS.md#prediction-replay-evidence) and
[Forecast research](../RESEARCH.md).
