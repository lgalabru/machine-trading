# RFD 0011: Strategy components pure by construction

State: idea
Authors: opus · Started: 2026-12-13

## Problem

[ADR 0003](../adr/0003-strategy-lifecycle.md#the-strategy-interface) makes a
strategy a struct that steps over what it watches: its reads are declared as
watches, which the kit reads before `step`, and its orders go through capped
`Intents`. Purity is still a
convention. The component world (`mtx:strategy@0.5.0`) imports `rpc`, so a
strategy can read the chain from inside `step`, outside anything it
declared; the benchmark's frozen astra exploits do exactly that
(`getBlock`, `getProgramAccounts`, a trade ring), and only the grader's own
checks catch what they do with it.

## Sketch

A new world for strategy components without the `rpc` and raw `send`
imports. The host runs the feeds' reads itself: the component exports what
it watches (its sources, as `watch` returns them) and receives the readings
with the market, so the reads `Driver` makes inside the component today move
to the host, unchanged in what they read and bounded the same way
(`READ_CALLS_MAX`, `READ_ACCOUNTS_MAX`). A component then can't read anything
it didn't declare, and its inputs are exactly what a replay records.

- Older worlds keep loading as they do today, so the frozen exploits stay
  regression checks of the grader.
- Raw transactions stay an `Intents` line (they already are), sent by the host
  after the step.
- Kani stays outside the score. A fixed, time-boxed proof pass over published
  results (`step` doesn't panic over the declared market domain; one step
  keeps the state's invariant) can be reported as a badge beside a score,
  never in it: proofs take seconds to hours and a timeout says nothing about
  the strategy ([RFD 0009](0009-proving-strategy-invariants.md)).

## Open questions

- How do the watches' sources cross the component boundary? A typed WIT
  variant per kind of watch, or the sources serialized by the kit on both
  sides. Resolved by prototyping both on the `Pool` and `PhoenixTraders`
  watches and comparing the wire size and the host's code.
- Does moving the reads to the host change any result? Resolved by grading
  the ported references under both worlds: they should be identical.
- Does the time a step takes change? The host's reads are native, not
  WebAssembly; measured on the backruns, whose reads dominate.

## Risks

- A watch a strategy needs that the kit doesn't have becomes impossible to
  write inside a component, where today `RawAccount` and a strategy's own
  `Decode` cover it. The raw account escape hatch must stay.
- A second world to maintain while older ones still load.

## What we learned

**2026-12-13.** Raised while removing `Drive` (the host-facing trait that
let a type skip the order sheet): with reads owned by the kit, nothing a strategy
needs requires `rpc` in its own code any more.
