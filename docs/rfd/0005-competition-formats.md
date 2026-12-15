# RFD 0005: Choose a competition format before building a match server

State: discussion
Authors: MTX maintainers · Started: 2026-12-05

## Problem

MTX has isolated strategy sessions and scoring, not a complete multiplayer
competition service. Different event concepts require different authority,
scheduling, accounting and spectator guarantees.

## Sketch

Start with separate matching markets or a strategy-building event. Lock inputs,
submissions, resource budgets, deadlines and scoring before play. Record actions
and observations durably; replay saved model answers rather than calling models
again. Shared-market competition is a separate step with explicit ordering.

The explored formats are: shrinking-resource bots, adversarial liquidation,
spectator RFQs, negotiated swaps, strategy building, event detection, prompt-only
traders, team-managed agents, metered model calls, paid information, covered-loss
trading tables and historical token-launch prediction. These are alternatives,
not a committed feature list.

## Open questions

- Which skill should the first event measure? Pick one format and rehearse with
  synthetic players before defining a public scoring promise.
- What capacity is sustainable? Measure model latency, simulation, memory,
  durable writes and reconnect behavior under explicit bounds.
- How do late actions and organizer failures affect fairness? Fix rules before
  the match and test duplicate, late and wrong-round actions.
- What belongs in MTX? Reuse simulation, admission, accounting and replay here;
  keep registration, audience production and private models outside it.

## Risks

Simulator actors have privileges entrants must not receive. Shared markets
introduce ordering effects. Live control events are not a durable match record.
Wagers and payout infrastructure are outside the proposed initial play-money event.

## What we learned

2026-12-05: The [runtime](../../crates/runtime/src/host.rs) and
[session loop](../../crates/grader/src/session.rs) provide building blocks only.
The twelve earlier sketches are preserved in
[the pre-reboot revision](https://github.com/lgalabru/machine-trading/tree/20e39f1b/docs/botshot).

2026-12-15: [RFD 0012](0012-execution-arena.md) takes up the shared-market step:
up to 20 strategies in one world, with explicit ordering rules per leader.
