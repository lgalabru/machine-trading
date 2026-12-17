# RFD 0013: Inclusion policies, a pluggable step between a trade and its signature

State: discussion (the trait, mtx's default, native operator policies and strategies' own submissions live adopted in [ADR 0003](../adr/0003-strategy-lifecycle.md#inclusion-policies))
Authors: opus · Started: 2026-12-16

## Problem

A competitive send goes through the same stages whoever runs it:

1. A trigger: a shred, an account write or a schedule tick.
2. A decision: a strategy component's `step` turns what it watches into
   intents, or the reactive desk searches for a cycle.
3. A plan: the kit turns intents into instructions, within the mandate.
4. **Inclusion**: whether to send, to which auction, with what tip, priority
   fee, compute limit and blockhash lifetime.
5. Risk admission, then signing.
6. Delivery: routes and a sender (`TransactionSender`).
7. The receipt watch, which decides the send's fate.

Operators can already bring their own feed sources (stage 1), their own
decision logic (stage 2, as a component) and their own routes and senders
(stage 6). Stage 4 had no extension point. A sender only sees signed bytes,
so by then the fee, the tip and the compute limit are fixed. Everything that
decides whether a contested send wins was mtx's code, configured from the
strategy spec: `bundle::decide` for the auction, `TipPolicy` for the tip,
learned compute for the limit, `tpu.priority` for the fee.

Live evidence from 2026-12 says stage 4 is where same-slot strategies lose.
Winners pay 70% to 90% of the edge in Jito auctions and price priority by
their rivals on leaders that run no bundle auction, and some backrun several
positions after the trigger. A configured tip policy can't express "bid what
won against this rival last time", and a trader who knows how to bid has
nowhere to put that knowledge without forking mtx.

## Sketch

One trait, between the decision and the signature:

```rust
pub trait InclusionPolicy: Send + Sync + 'static {
    fn label(&self) -> &str;
    fn plan(&self, delivery: &BundleDelivery, candidate: &Candidate, market: &Market) -> Plan;
    fn observe(&self, outcome: &Outcome<'_>) {}
}
```

- **`Candidate`**: what the send is worth (its surplus above fees, the profit
  floor it must keep, the price tips convert at) and which desk sent it.
- **`Market`**: the leaders in reach and their ingress (Jito, BAM, Harmonic,
  native), whether our Jito bundles reach BAM, Jito's tip floor, the strongest
  recent rival bid on the send's pools, its compute limit.
- **`Plan`**: a closed set: skip (with a reason), plain, or a tip of some
  lamports in one auction.
- **`Outcome`**: what became of a send the policy planned: landed or failed
  and in which slot, its position in the block, and the transactions that
  wrote its accounts before it, with what they paid.

The policy only proposes. `mtx_core::inclusion::admit` holds every plan to
the strategy's delivery before anything is signed. The delivery says which
auctions the strategy may enter and each one's bounds (`lamports_min`,
`lamports_max`, `profit_bps_max`); a plan outside them is refused, and so is
a tip that would leave less than the profit floor. Risk admission, the
mandate, signing and the receipt watch stay mtx's. A bad policy loses races,
but it can't spend past what its operator wrote.

mtx's own policy (`inclusion::default_plan`) is the behavior from before this
RFD, rebuilt on the same primitives: the first leader in reach whose auction
the delivery enters, tipped as that auction's `TipPolicy` aims, else what
`otherwise` says. Nothing changes for a strategy that doesn't choose another.

### Where a trader's policy lives

1. **In the strategy, through its sheet's transaction options.** This is
   what lets arena seats compete on submission: each seat's component
   already says, per send, its tip, priority fee and route, and the
   grader's transaction layer orders by them. The kit's `Submission` trait
   (`ShareOfEdge` by default, `OutbidFloor`) makes the approach a
   swappable piece of a strategy. Live, a pool strategy with a bundle
   delivery has the same options admitted against the operator's bounds
   (`inclusion::requested`, `FeeMarket`), so a seat bids as it was graded.
   Adopted for round trips.
2. **Native, in the operator's plugin build.** Registered like a route or a
   sender (`Extensions::inclusion`) and chosen by label
   (`pools.bundle.inclusion`), for desks that aren't components (the
   reactive desk) and for operators who need native speed or state shared
   across strategies. Its code stays in the operator's private repository.
   Adopted. It is per runtime, not per seat, so the arena can't rank it;
   scaffolding one into every workspace was tried and dropped on
   2026-12-16 for that reason.

### Phases

1. **Adopted (2026-12-16).** The trait; mtx's default as the only built-in;
   admission; the native extension point; outcomes from the TPU's fate watch,
   with the rivals it records; the reactive desk and bundled round trips
   wired through it. A synthetic reference policy
   (`crates/geyser/examples/operator.rs`, `Leaning`) scales mtx's tips by what
   it loses and wins.
2. **Richer context.** Landing statistics per route and leader client,
   priority-fee percentiles per writable account, the fee budget left, and
   the candidate's pools, so a policy can learn per pool. Let a plan also set
   the compute limit, the priority fee of a plain send, and the blockhash
   lifetime, each admitted against a bound.
3. **Arena and proofs.** Entrants that share decision logic and differ only
   in their `Submission`, ranked against house adversaries; Kani rules for a
   submission ("never tips the whole edge"); live fates fed back to
   `Submission::observe` (live sends stay `Submitted` in `now.sends` today);
   Harmonic as a route a strategy can name.

## Open questions

- **Every send, or only competitive ones?** Plans apply to sends that carry
  a bundle delivery (reactive cycles and bundled round trips), where
  inclusion decides who wins; a strategy without one still has its options
  refused live. Evidence: whether a strategy without a bundle delivery
  loses races that a policy would have won, from its rivals trace.
- **How should a native policy's latency be bounded?** `plan` is called on
  the desk's hot path and isn't interrupted: a slow policy delays its own
  sends. Wasm gets fuel; native code is trusted like a sender's code is.
  Evidence: the desk's `decided_us` with an operator policy against mtx's.
- **Should a refused plan fall back to mtx's?** Today it skips the send and
  logs why (`bundle delivery decision`, `refusal`). A fallback would hide a
  policy's bugs behind mtx's tips. Evidence: how often operator plans are
  refused in practice.
- **What does a policy need to learn well?** `Outcome` has the fate and the
  rivals the TPU saw. Whether position, the winning rival's payment and our
  own landing rate are enough, or a policy needs the leader's whole block,
  is for phase 2's first users to say.
- **Can a Wasm policy be proved safe enough to skip admission?** No:
  admission is cheap and stays. The question is whether Kani rules add
  enough to be worth requiring for arena entry.

## Risks

- **A policy that learns from outcomes it can't see.** A lost bundle never
  lands, so its outcome is `Unknown` and has no rivals unless the host
  reported the slot's transactions. A policy that reads "no rival" as "no
  competition" will underbid. `Leaning` learns only from losses with a rival
  seen.
- **Shared state across strategies.** One registered policy instance serves
  every strategy that names it. `Outcome::strategy` says which, but a policy
  that keeps a single scale mixes their lessons.
- **Operator code in the plugin.** A native policy that panics takes the
  desk's task with it, as a panicking sender does. That is accepted for
  trusted operator builds; Wasm is the answer for untrusted ones.

## What we learned

- 2026-12-16: both competitive desks already funnelled through one function
  (`bundle::decide`) with a tip closure, so the seam existed; the trait
  replaced it without changing a default decision (the default's plans are
  always admitted, tested over every leader pair and `otherwise` rule in
  `mtx_core::inclusion`).
- The TPU's send task already knew each send's fate and, with the host's
  executed-transaction reports, the rivals that wrote its accounts first. A
  send carries its admitted plan in `SubmissionContext::inclusion`, so
  outcomes reach the planning policy without a registry per strategy.
