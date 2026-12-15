# RFD 0012: An execution arena, where strategies trade against each other

State: idea
Authors: opus · Started: 2026-12-15

## Problem

A session today is one strategy against scripted actors
([`session.rs`](../../crates/grader/src/session.rs)). The actors don't learn,
and they are privileged: they are handed the scripted price. The benchmark
measures how a strategy reads a market, not how it fares against other
traders who know how to land transactions: who choose a priority fee per
requested compute unit, tip a bundle, keep their compute limit tight, and
react faster.

Live trading says that second skill decides outcomes. Over four days of
December 2026, a live reactive desk's 280 cycles lost every contested
opportunity. When it bundled, it lost because it tipped 40% of the edge
against rivals tipping 70% to 90%. When it sent plain transactions, it lost
on arrival: a handful of recurring bots landed 40 to 150 positions after the
trigger, others one position after it, and the desk 230 to 650 positions
after, even when it paid more. None of that can be tested before it spends
real fees.

## Sketch

**One world, up to 20 seats.** A multi-seat session is today's turn loop
with more than one strategy in it, and a sequencer between their turns and
the blocks:

1. Every seat gets the same `Step` ([`mtx_core::turns`]) at the same slot.
2. Each seat answers with its transactions and bundles, sealed: no seat sees
   another's answer for that step.
3. The sequencer orders what was submitted into the next blocks, by the
   rule of each block's leader (below).
4. The blocks execute; every seat observes the result, its rivals' landed
   transactions included, at its next turn.

`SEATS_MAX` is 20. A field that large is a contest, not a duel. The bound
keeps one world's cost known: seats decide in parallel, so a step takes the
slowest seat's turn, bounded by the turn budget. Each seat's Wasm store gets
its own memory bound, well under today's single-strategy 1 GiB
(`host::MEMORY_BYTES`), so twenty fit one machine. Each seat has its own
keypair, identical funding and its own RPC guard. On-chain state is public to
all of them, as on mainnet. Ties in any ordering are broken by the session's
seed per block, never by seat number, so no seat is favoured by where it
sits.

**Every lever behaves as on mainnet.**

| Lever | In the arena |
| --- | --- |
| Priority fee | Orders a leader's plain transactions per requested compute unit; all of it goes to the leader (SIMD-0096) |
| Compute limit | Enforced: running out fails the transaction, which still pays |
| Bundles | One to five transactions, all or nothing, revert-protected, paid only when they land |
| Tips | Transfers to tip accounts, auctioned by the leaders that run an auction |
| Leader schedule | A mix of leader clients per scenario, each with its own rule (below); a plain send can miss its leader and land a slot late |
| Arrival | Each decision's fuel, converted to microseconds, plus a per-seat network distance, so being staked or co-located is a setting |
| Pending visibility | Per leader: none, delayed by k slots, or full (a stream of submitted transactions, as Flowra offers searchers) |
| Failure costs | A failed plain send pays its fee; a losing bundle pays nothing |

Leaders order by one of a closed set of rules: `fair_shuffle` (seeded),
`priority_fee`, `tip_auction`, `latency`, and `latency_then_fee` (arrival
buckets, priority within a bucket), the shape a BAM leader showed in the live
evidence above. Seats act through the same surfaces a live strategy uses, the
tip policies of [`mtx_core::tip`](../../crates/core/src/tip.rs) and the bundle
routes among them, so a strategy that wins here runs unchanged on mainnet.

Arrival from fuel keeps ranked play deterministic: the same seats on the same
seed replay exactly. Process bots, whose timing is wall-clock, can play but
are not ranked.

**Three kinds of opponents.**

1. House adversaries calibrated on mainnet evidence. The rivals a live desk
   records ([`live::rivals`](../../crates/runtime/src/live/rivals.rs)) show
   profiles: backrunners landing one to seven positions behind the trigger,
   reactive bots paying 70,000 to 300,000 micro-lamports per compute unit
   with tight limits and no tip, bundle bidders tipping most of the edge.
   MTX ships each as a parameterized reference opponent (reaction speed,
   share of the edge bid, compute discipline), refit as evidence accrues.
2. Agent-built opponents, including earlier versions of an entrant, so the
   field strengthens with it.
3. Entrants, the strategies under evaluation.

Scripted flow (the existing takers) keeps supplying opportunities, so the
field isn't purely zero-sum.

**Scoring by contest and field.** A contest is one opportunity several seats
chase. Per seat: whether it won, the share of the edge it kept after its
bid, and what it paid when it lost. Across many seeded matches and
seatings, a free-for-all rating (TrueSkill handles fields of 20) with the
house adversaries as fixed anchors, so a score compares across runs. The
grid of leader mixes and visibility settings says where a strategy is
strong: a field of BAM leaders with no auction it can enter, or one where
half the leaders publish pending transactions.

**Replay.** Every seat's answers are recorded each step; a match is verified
by feeding them back rather than running the seats again. Live losses become
cases: a desk's lost cycle, replayed against calibrated adversaries, tests a
bidding or routing change before it spends fees.

**Build order.**

1. The sequencer with `priority_fee`, a multi-seat session, one backrun
   scenario, and one house adversary fitted to the rivals evidence.
2. Bundles and tip auctions, the leader-client mix, arrival from fuel.
3. Pending visibility, more house profiles, agent-built opponents.
4. A match runner, ratings, replay from recorded answers.

What belongs in MTX: the world, the sequencer, the house adversaries,
scoring and replay. Registration, audience surfaces and anything involving
wagers stay outside, as [RFD 0005](0005-competition-formats.md) splits them.

## Open questions

- **Does fuel-based arrival order the field the way mainnet does?** Fit the
  fuel-to-microseconds rate and the network distances so a house reactive
  bot lands at the positions the rivals evidence shows; the calibration is
  adopted when replayed live losses rank the same seats first.
- **How many seats fit a step?** Measure twenty Wasm seats' turn time,
  memory and sequencing per step on the benchmark machine; `SEATS_MAX` stays
  20 only if a step fits the turn budget.
- **Does a score measure skill or a weak field?** Rate the same entrant in
  fields of different strength; adopt a minimum field and anchor count when
  ratings stop moving with field composition.
- **How are house adversaries fitted without copying anyone's strategy?**
  Profiles are fitted to public, landed transactions only; decide what
  parameters may be published with the reference opponents.
- **Are same-owner seats a collusion risk in evaluation?** One owner per seat
  and flagging fills between an owner's seats may be enough; a public event
  needs more.

## Risks

A simulated sequencer that differs from mainnet trains strategies for the
wrong game; calibration and replayed live cases are the guard. Twenty seats
multiply a session's cost. House adversaries fitted to a week of evidence
age as the bots they model change.

## What we learned

2026-12-15: The single-seat turn loop already stops the world while a bot
thinks, so sealed simultaneous turns need no new clock. Wasm fuel is already
metered per call (`host::FUEL_PER_CALL`), which makes deterministic arrival
plausible. botshot's MTX notes list several seats in one world (its U10) as
the change that would bring its multiplayer formats back onto MTX.
