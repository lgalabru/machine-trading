# RFD 0001: Require execution parity before expanding funded venues

State: discussion
Authors: MTX maintainers · Started: 2026-12-05

## Problem

A protocol profile or shadow quote is easy to mistake for a funded execution
adapter. PumpSwap and future prediction venues need evidence of supported
transaction construction, settlement and recovery before live exposure.

## Sketch

Start with one bounded action or atomic round trip using synthetic accounts.
Freeze program bytes and initial accounts. Compare quote, built transaction,
simulation, confirmation and normalized accounting. Exercise unavailable exits,
partial or rejected execution, changed accounts and restart recovery. Expose a
capability only for the cases whose evidence passes.

## Open questions

- Which PumpSwap settlement and token variants are supported? Answer with the
  [failure matrix](../../specs/reference/pumpswap-validation.md).
- What makes reviewed fixture evidence reusable after a revision? Bind program,
  account and adapter identities, then test deliberate mismatches.
- What additional observations would admit live prediction trades? Define and
  validate an adapter contract before adding routing to the offline fixture.

## Risks

A successful fork replay does not prove mainnet deployment readiness.
Private operator identities and capital allocations must not enter fixtures.

## What we learned

2026-12-05: The [live scope](../../specs/reference/live.md) separates implemented profiles
from proposals. [Forecast](../adr/0011-prediction-market-support.md) proves a local
historical binary round only. Preserve this distinction in UI and docs.
