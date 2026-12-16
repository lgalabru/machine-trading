# RFD 0012: An execution arena, where strategies trade against each other

State: discussion · step 1 built (`mtx arena`)
Authors: opus · Started: 2026-12-15

## Problem

A session today is one strategy against scripted actors
([`session.rs`](../../crates/grader/src/session.rs)). The actors don't learn,
and they are privileged: they are handed the scripted price. The benchmark
measures how a strategy reads a market. It never measures whether the
strategy gets there first.

On mainnet, a contested opportunity goes to the transaction its leader puts
first, and leaders don't agree on what first means. Some order plain
transactions by priority fee per requested compute unit (SIMD-0096 sends all
of it to them), some run a bundle auction and order by tip, some take what
arrives first. A strategy can read a market perfectly and still lose every
contest it enters, because it:

- bids too little of the edge against bundle bidders who bid most of it;
- requests compute it never uses, so its fee is thin per unit even when the
  total is the largest in the block;
- answers a few hundred microseconds after a rival that read the market
  worse.

None of that can be tested before it spends real fees. In today's sessions no
two traders ever want the same opportunity.

## Sketch

### One world, up to 20 seats

A multi-seat session is today's turn loop with more than one strategy in it,
and a sequencer between their turns and the blocks:

```text
slot S ── Step ──▶ seat 1  ─┐
                   seat 2  ─┤  sealed answers:     ┌───────────┐   block S+1,     every seat
                   …        ├─ transactions and ──▶│ sequencer │──▶ ordered by ──▶ observes it
                   seat 20 ─┘  bundles, plus the   └───────────┘   its leader's    at slot S+1
                               fuel each spent                      rule
```

1. Every seat gets the same `Step` ([`mtx_core::turns`](../../crates/core/src/turns.rs)) at the same slot.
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

### Every lever behaves as on mainnet

| Lever | In the arena |
| --- | --- |
| Priority fee | Orders a leader's plain transactions per requested compute unit; all of it goes to the leader (SIMD-0096) |
| Compute limit | Enforced: running out fails the transaction, which still pays |
| Bundles | One to five transactions, all or nothing, revert-protected, paid only when they land; they reach only leaders that run an auction |
| Tips | Transfers to tip accounts, auctioned by the leaders that run an auction |
| Leader schedule | A mix of leader clients per scenario, each with its own rule (below); a plain send can miss its leader and land a slot late |
| Arrival | Each decision's fuel, converted to microseconds, plus a per-seat network distance, so being staked or co-located is a setting |
| Pending visibility | Per leader: none, delayed by k slots, or full (a stream of submitted transactions, as some relays offer searchers) |
| Failure costs | A failed plain send pays its base and priority fees; a losing bundle pays nothing |

Leaders order by one of a closed set of rules:

| Rule | First in the block |
| --- | --- |
| `fair_shuffle` | A seeded draw among what arrived for the slot |
| `priority_fee` | Highest priority fee per requested compute unit |
| `tip_auction` | Winning bundles by tip, then plain transactions by priority fee |
| `latency` | Earliest arrival |
| `latency_then_fee` | Earliest arrival bucket, then priority fee within it: a scheduler that batches by arrival |

Seats act through the same surfaces a live strategy uses, the tip policies of
[`mtx_core::tip`](../../crates/core/src/tip.rs) and the bundle routes among
them, so a strategy that wins here runs unchanged on mainnet.

Arrival from fuel keeps ranked play deterministic: the same seats on the same
seed replay exactly. Process bots, whose timing is wall-clock, can play but
are not ranked.

### A contest, worked through

One large swap leaves a 0.001 SOL (1,000,000 lamport) backrun at slot S.
Four seats see it in the same `Step`. Every signature also pays the 5,000
lamport base fee. The numbers are illustrative.

| Seat | Sends | Requested CU | Priority fee | Per requested CU | Tip | Arrives |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Sprinter | plain | 200,000 | 2,000 | 10,000 µ-lamports | – | 180 µs |
| Bidder | bundle | 150,000 | – | – | 700,000 | 900 µs |
| Metronome | plain | 60,000 | 3,000 | 50,000 µ-lamports | – | 450 µs |
| Entrant | plain | 400,000 | 8,000 | 20,000 µ-lamports | – | 1,300 µs |

Who takes it depends on whose block it is:

| Leader rule | Winner | Why |
| --- | --- | --- |
| `priority_fee` | Metronome | The highest fee per unit: it requests only the compute it uses |
| `tip_auction` | Bidder | The only bundle; it keeps 295,000 of the 1,000,000 |
| `latency` | Sprinter | First to arrive |
| `latency_then_fee` (500 µs buckets) | Metronome | Sprinter and Metronome share the first bucket; Metronome pays more per unit |
| `fair_shuffle` | Any of the plain three | The seed decides |

The entrant paid the largest total fee and wins only on a lucky draw. Its
400,000 unit request dilutes its 8,000 lamports to 20,000 µ-lamports per
unit, and it decides last. Each time it loses, it still pays 13,000 lamports
for a transaction that fails. The bidder never pays for a loss. That is the
lesson the arena exists to teach, before it costs anything.

### Three kinds of opponents

1. **House adversaries**, calibrated on public mainnet evidence. MTX ships
   each as a parameterized reference opponent (reaction speed, share of the
   edge bid, compute discipline), refit as evidence accrues:

   | House profile | Plays like |
   | --- | --- |
   | Sprinter | Fast and cheap: minimal decision fuel, a modest fee, no tip |
   | Bidder | Bundles everything and tips most of the edge |
   | Metronome | A tight compute limit and a high price per unit, no tip |
   | Tail | Backruns one to a few positions behind the trigger, on arrival-ordered leaders |

2. **Agent-built opponents**, including earlier versions of an entrant, so the
   field strengthens with it.
3. **Entrants**, the strategies under evaluation.

Scripted flow (the existing takers) keeps supplying opportunities, so the
field isn't purely zero-sum.

### Scoring by contest and field

A contest is one opportunity several seats chase. Per seat, each contest
records whether it won, the share of the edge it kept after its bid, and
what it paid when it lost. In the worked contest under a `priority_fee`
leader, Metronome keeps 99.2% of the edge, Sprinter and Entrant pay 7,000
and 13,000 lamports for nothing, and Bidder pays nothing at all.

Across many seeded matches and seatings, seats get a free-for-all rating
(TrueSkill handles fields of 20), with the house adversaries as fixed
anchors, so a score compares across runs. The grid of leader mixes and
visibility settings says where a strategy is strong: a field of
arrival-ordered leaders with no auction it can enter, or one where half the
leaders publish pending transactions.

### Replay

Every seat's answers are recorded each step; a match is verified by feeding
them back rather than running the seats again. A lost live contest becomes a
case: replayed against calibrated adversaries, it tests a bidding or routing
change before that change spends fees.

### Build order

1. The sequencer with `priority_fee`, a multi-seat session, one backrun
   scenario, and one house adversary.
2. Bundles and tip auctions, the leader-client mix, arrival from fuel.
3. Pending visibility, the rest of the house profiles, agent-built
   opponents.
4. A match runner, ratings, replay from recorded answers.

What belongs in MTX: the world, the sequencer, the house adversaries,
scoring and replay. Registration, audience surfaces and anything involving
wagers stay outside, as [RFD 0005](0005-competition-formats.md) splits them.

## Open questions

- **Does fuel-based arrival order the field the way mainnet does?** Fit the
  fuel-to-microseconds rate and the network distances so a house reactive
  bot lands at the block positions public landed transactions show; the
  calibration is adopted when replayed live contests rank the same seats
  first.
- **How many seats fit a step?** Measure twenty Wasm seats' turn time,
  memory and sequencing per step on the benchmark machine; `SEATS_MAX` stays
  20 only if a step fits the turn budget.
- **Does a score measure skill or a weak field?** Rate the same entrant in
  fields of different strength; adopt a minimum field and anchor count when
  ratings stop moving with field composition.
- **How are house adversaries fitted without copying anyone's strategy?**
  Profiles are fitted to public, landed transactions only; decide which
  parameters may be published with the reference opponents.
- **Are same-owner seats a collusion risk in evaluation?** One owner per seat
  and flagging fills between an owner's seats may be enough; a public event
  needs more.

## Risks

A simulated sequencer that differs from mainnet trains strategies for the
wrong game; calibration and replayed live contests are the guard. Twenty
seats multiply a session's cost. House adversaries fitted to a week of
evidence age as the bots they model change.

## What we learned

2026-12-15: The single-seat turn loop already stops the world while a bot
thinks, so sealed simultaneous turns need no new clock. Wasm fuel is already
metered per call (`host::FUEL_PER_CALL`), which makes deterministic arrival
plausible. botshot's MTX notes list several seats in one world (its U10) as
the change that would bring its multiplayer formats back onto MTX.

2026-12-15: The sequencer already existed. The grader's transaction layer
([`txlayer`](../../crates/grader/src/txlayer/mod.rs),
[spec](../../specs/reference/tx-layer.md)) collects every send into a pool and
a seeded builder decides each block: the leader of the slot, route latency
and loss, blockhash expiry, a fee market calibrated on mainnet, priority per
compute unit, and Jito bundles with their tips, ties broken by a seeded hash
of the sender. The backrun tasks' scripted cycle and pool searchers already
compete through it, which makes them the first house adversaries. What was
single was the strategy: one wallet, one guard, one account, one report.

Step 1 is built: [`entrants`](../../crates/grader/src/entrants.rs) and
`mtx arena --snapshot <dir> --bots a,b,c <scenario>`. The code says
*entrant*, since a seat already names a venue in a desk. Entrant 0 is the
bot and keeps its `bot` sender name, so an ordinary session's report is
unchanged; entrants 1 and on send as `bot/<n>` from wallets of their own.
Turn order decides nothing: under the layer every send is pooled, so all
entrants read the same chain. The same field on the same seed replays its
report exactly (wall time aside). On the thin-pools practice scenario 1, a
field of the reference, `min-tip` and `overbidder` check bots gave the
overbidder every contest: it grossed about $64 and tipped 0.876 SOL
(about $61), netting $3.20, while the other two landed nothing. Not yet:
a scenario's `stop_out` (one entrant's close would end the session), kinds
other than amm, process bots, ratings across matches, and house
adversaries fitted to live rival evidence.
