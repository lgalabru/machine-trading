# RFD 0002: Measure leader-aware delivery without changing execution authority

State: discussion
Authors: MTX maintainers · Started: 2026-12-05

## Problem

A bounded retry path exists, but additional routing or fee choices need
measured landing evidence rather than assumptions about validator behavior.

## Sketch

Compare delivery routes under the same transaction identity, payer policy and
blockhash lifetime. Keep shared admission below every transport. Record route,
slot, fee evidence, final outcome and latency. Keep protocol-specific leader
knowledge outside the generic accounting state machine.

## Open questions

- Does a new route improve finalized landing under realistic contention?
  Compare paired attempts with declared workloads and bounded retry budgets.
- How stale can leader and fee observations be? Inject stale/missing evidence
  and define refusal behavior before enabling the route.
- Which client behavior is pinned? Link exact upstream revisions in the study.

## Risks

Transport acknowledgement is not finality. More retries can increase load
without improving landing; rebuilding signed payloads can duplicate exposure.

## What we learned

2026-12-05: [Durable execution](../adr/0003-strategy-lifecycle.md) already requires identical
transaction retry and conservative unresolved accounting. The dated client
studies remain in [research evidence](../../ops/research/NOTES.md). This proposal
does not authorize a new funded route.
