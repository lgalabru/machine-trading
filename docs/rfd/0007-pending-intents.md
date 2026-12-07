# RFD 0007: Pending intents for every strategy family

State: discussion · intents, decoders, the AMM predictor, wake and the 0.5.0 interface adopted in [ADR 0003](../adr/0003-strategy-lifecycle.md#pending-intents); open: oracle decoding, book and lending predictors
Authors: MTX maintainers · Started: 2026-12-06

## Problem

The deshred feed (ADR 0003, *Deshred feed*) hands the runtime each watched
transaction as the validator rebuilds it from shreds, before replay. On
mainnet the first watched transaction of a slot arrives at a median of
55 ms after the slot's first shred, against 93 ms for the bank, and 135 ms
against 217 ms at p90: tens of milliseconds a same-slot strategy can spend
deciding.

Only one consumer uses it today, and it is wired for one family. A pool desk
with `predict_from_deshred` decodes Orca Whirlpool and Raydium CLMM swaps in
`live::predict`, quotes them on its pools, and may turn one into a predicted
trigger. Three things keep the rest of mtx from using the feed:

- **Decoding is private to the desk.** The swap decoder returns a desk type;
  a perp maker that wants to see a large taker on Phoenix, a lending
  liquidator that wants to see an oracle update, or an inventory strategy
  that wants to see a token transfer into a pool have nowhere to plug in.
- **Prediction is private to one venue model.** The AMM quote is the only
  model, and an operator can't bring another one without forking mtx.
- **The desk only reads the feed on its own schedule.** A strategy steps every
  `slots_per_step`; a pending transaction seen mid-slot waits for the next
  banked step, which spends most of the lead the feed bought.

## Sketch

A pipeline in four stages, each a public trait in `mtx-runtime` with mtx's
own implementations as the defaults, and each registrable by an operator
through the RFD 0006 `Extensions`:

```text
deshred feed ──► PendingDecoder ──► Pending intents ──► Predictor ──► predicted view
                                         │                                │
                                         └──────► WakeFilter ──► step now, trigger marked predicted
```

### Typed intents (`mtx_core::pending`)

A closed set of what a transaction *asks* for, each wrapped in `Pending`,
which carries the transaction's slot and signature and says by its type that
nothing has executed:

| Intent | Fields | Default decoders |
| --- | --- | --- |
| `Swap` | venue program, pool, direction, amount, limit, exact in | Orca Whirlpool and Raydium CLMM `swap`, `swap_v2` |
| `BookOrder` | venue program, market, side, price, size, action (place, take, cancel all) | Phoenix v1 swap, place limit order (post-only, limit, immediate-or-cancel), cancel all |
| `LiquidityChange` | venue program, pool, signed liquidity delta | Whirlpool and Raydium CLMM increase and decrease liquidity |
| `TokenTransfer` | token program, mint when named, from, to, amount | SPL Token and Token-2022 `Transfer`, `TransferChecked` |
| `OracleUpdate` | oracle program, feed, price, confidence, exponent | none yet (see open questions) |

Adding a variant is a breaking change to `mtx-core`, on purpose: the WIT
world and every filter match on the set.

### `PendingDecoder`

```rust
pub trait PendingDecoder: Send + Sync + 'static {
    fn label(&self) -> &str;
    /// The programs it decodes: only their instructions reach `decode`.
    fn programs(&self) -> &[Address];
    /// The intent one top-level instruction asks for, if any.
    fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent>;
}
```

One instruction gives at most one intent, so a transaction gives at most
`DESHRED_INSTRUCTIONS_MAX`. The runtime calls decoders on its own thread, on
data it already holds; a decoder never blocks, never allocates beyond its
intent, and never panics on malformed data (it returns `None`).

### `Predictor`

```rust
pub trait Predictor: Send + Sync + 'static {
    fn label(&self) -> &str;
    /// Apply `pending`, in order, to a private copy of what `observed`
    /// holds; the first prediction past the strategy's threshold.
    fn predict(&self, observed: &Observed<'_>, pending: &[Pending]) -> Option<Prediction>;
}
```

`Observed` is a non-exhaustive enum of the banked views the runtime can lend
a predictor. Today it holds `Pools` (each pool, its observed state and mid,
and the trigger threshold); a book or a lending view are later variants. A
predictor gets a shared borrow: it cannot mutate observed state, and its
`Prediction` (the transaction, market, side, size and move) only ever
becomes a `Trigger` with `predicted` set.

### `WakeFilter`

```rust
pub trait WakeFilter: Send + Sync + 'static {
    fn label(&self) -> &str;
    fn wakes(&self, spec: &PendingSpec, pending: &Pending) -> bool;
}
```

A strategy opts in with `pending` in its `add`: the intent kinds that wake
it, the accounts they must touch (which the runtime also watches, so the
plugin keeps those transactions), and optionally an operator filter by
label. mtx's default filter wakes on a declared kind touching a declared
account.

When a deshredded transaction arrives, the strategies loop decodes it once,
asks each opted-in strategy's filter, and steps a matching one immediately,
outside its banked schedule: at most `PENDING_WAKES_PER_SLOT_MAX` times a
slot per strategy, and never queued behind a step still running. The banked
schedule does not move. A woken step carries the intents that woke it and,
on a pool desk, the predicted trigger.

### The invariant

Predicted state never reaches risk admission, settlement, marks or reference
prices. The types carry it: decoders see bytes, predictors borrow observed
state immutably, and the only output that leaves the pipeline is a trigger
marked predicted and the intents themselves. Tests check each predictor
leaves observed state as it was and that a desk's wallet, marks and next
reference prices are the same with prediction on and off.

### Exposure to components

`mtx:strategy@0.5.0` adds the step's pending intents and the trigger's
`predicted` flag to the market a component reads. The host keeps instantiating
0.1.0 through 0.4.0 components unchanged (frozen 0.3.0 and 0.4.0 starters
prove it), and only fills the new fields for a
strategy whose spec opted in.

## Open questions

- **Oracle decoding.** The Pyth receiver posts a Wormhole-verified Merkle
  message; its price is inside the accumulator message, after a variable-length
  proof. Worth decoding once a lending strategy asks for it; evidence: a
  liquidator whose woken steps beat its banked ones on a replayed slot range.
- **Book and lending predictors.** A book predictor needs the book's resting
  orders as observed (`Observed::Book`); a lending one needs reserves and
  obligations. What view do they share with the existing perp and lending
  desks without copying a book per step? Evidence: a step-time budget
  measured on the live node with the view lent.
- **Wake rate.** Is one extra step per slot per strategy enough, or does a
  backrun family need one per intent? Evidence: the share of woken steps
  skipped because the previous one was still running.
- **Aggregator routes.** Swaps routed through an aggregator are inner
  instructions and invisible before replay. Decoding the aggregator's own
  route data is possible per aggregator; is it worth it for the share of
  volume they carry?

## Risks

- A woken step spends a component's time budget on a transaction that may
  fail or never land. The wake rate bounds it.
- An operator decoder or filter that panics or is slow runs on the strategies
  loop. Decoders and filters are bounded in number at start and documented
  as non-blocking; a panicking one takes the plugin down, as any other
  linked code would.
- Transactions of the step's own slot may already be in the observed read
  and count twice in a prediction (unchanged from today).

## What we learned

- 2026-12-06: on a mainnet RPC node with `--geyser-plugin-always-enabled`,
  the first deshredded watched transaction came p50 55 ms, p90 135 ms after
  the slot's first shred; the bank p50 93 ms, p90 217 ms.
