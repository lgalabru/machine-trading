# RFD 0006: Operator-supplied chain intake and transaction routes

State: adopted ([ADR 0003](../adr/0003-strategy-lifecycle.md#operator-extensions-feed-sources-routes-senders-and-inclusion-policies))
Authors: MTX maintainers · Started: 2026-12-06

## Problem

A same-slot strategy is limited by two things the runtime does not
control today: how early chain data reaches it, and how its signed
transactions reach the leader. `SlotArrival` on each step event
(`specs/reference/sidecar.md`) measures the first. Delivery traces
(`mtx_core::delivery::Trace`) measure the second.

Both paths are fixed inside mtx:

- **Intake.** The geyser plugin's callbacks are the only producer of
  `FeedEvent`s (`crates/geyser`, `live::feed::FeedSender`).
- **Delivery.** `live::tpu` hardcodes the routes: the leaders' TPU over
  QUIC, the node's RPC, an independent RPC and Jito, all behind
  `Transport`.

Operators improve these paths with infrastructure they may not want to
publish: earlier shred feeds, private relays, colocated or staked
senders, and the credentials for them. Today they would have to fork
mtx to use any of it.

mtx should keep good public defaults and also let an operator plug in
private implementations at build time, while mtx keeps the invariants
that protect funds: admission, the mandate, identical signed bytes,
bounded deadlines and receipt observation.

## Sketch

Two traits in `mtx-runtime`, each with mtx's existing behavior as the
default implementation. An operator composes them into their own build
of the geyser plugin.

### Intake: `FeedSource`

```rust
/// Something that tells the runtime what the chain did, beside the
/// validator's own geyser callbacks.
pub trait FeedSource: Send + 'static {
    /// For logs and metrics. Operator text, written in the operator's logs only.
    fn label(&self) -> &str;
    /// What it may send. The runtime refuses events outside this set.
    fn provides(&self) -> Provides; // { slots, transactions, accounts }
    /// Run until `stop`, sending into `feed`, which never blocks.
    fn start(self: Box<Self>, feed: FeedSender, stop: CancellationToken)
        -> Result<SourceHandle, String>;
}
```

Several sources feed one `FeedSender`. Merging relies on rules that
already hold:

- **Slot stages:** the first notice of each stage wins (`SlotClocks`).
  A faster source moves the shred tip and the step clock earlier, with
  no other change.
- **Account writes:** ordered by `(slot, write_version)`. Only a source
  whose write versions are comparable with the validator's may send
  accounts. In a first version that is the geyser only; other sources
  send slots and transactions.
- **Drops:** sources share the feed's bound and its drop counter. A
  lossy feed pauses trading, whichever source dropped.

The geyser callbacks become the default `FeedSource`. `FeedEvent` gains
a source index so the runtime can attribute each stage to the source
that won it.

### Delivery: `TransactionRoute`

```rust
/// One path a signed transaction can take to a leader.
#[async_trait]
pub trait TransactionRoute: Send + Sync + 'static {
    fn label(&self) -> &str;
    /// Hand the signed bytes on. A route never sees a key and can't
    /// change the transaction: it gets the wire bytes and signature.
    async fn submit(&self, wire: &SignedWire, context: &RouteContext)
        -> Result<(), RouteRejection>;
}

pub struct RouteContext {
    pub feed_slot: Option<u64>,
    pub shred_tip: Option<u64>,
    pub leaders: Option<LeaderContext>,
    pub attempt: u16,
    pub deadline: Instant, // mtx also wraps the call in a timeout
}
```

The default routes (TPU, RPC, independent RPC, Jito) become
implementations of this trait. The delivery policy stays in mtx and
becomes configurable: one primary route, hedges that start after the
primary admits the transaction, retry cadence and broadcast limits. An
operator route can take any of those roles.

`Transport` gains `Operator(u8)`, an index into the configured routes,
so traces stay typed. The operator's label for each index appears in
the operator's own logs, not in the event protocol.

The invariants stay below every route:

- risk admission and the mandate run before any route is called;
- every route sends the same signed bytes;
- every call is bounded by the delivery deadline;
- receipts are observed independently of whichever route was used.

### Composition: build-time, in the operator's own crate

Rust has no stable ABI for trait objects across separately built
libraries, so extensions are linked at build time. `mtx-geyser` becomes
a library plus a thin `cdylib`, and exposes:

```rust
mtx_geyser::export_plugin!(|extensions: &mut Extensions, config: &serde_json::Value| {
    extensions.source(MyShredFeed::from_config(config)?);
    extensions.route(MyRelay::from_config(config)?);
    Ok(())
});
```

An operator builds this in their own repository, keeping its code,
endpoints and credentials there. The plugin's configuration gains an
opaque `extensions` object that is passed to the factory unread. Secrets
belong in files or the environment, named from that object. mtx's own
build registers only the defaults, with no behavior change.

## Open questions

- **Can a non-geyser source send accounts safely?** Shred-decoded state
  has no validator write version. This needs a proof of ordering against
  replay, or a separate "speculative" cache that strategies opt into.
  Evidence: a replay test comparing the speculative state with the banked
  state over a recorded slot range.
- **Should operators also be able to replace the delivery policy itself,
  not only add routes?** This depends on whether primary/hedge/retry knobs
  cover the routes operators need. Evidence: implement the default routes
  on the trait and try at least one third-party relay against the knobs.
- **How are route results compared?** Through RFD 0002's paired-attempt
  method, with the operator index in traces. Evidence: landing rate and
  slot delay per route under the same transaction identity.
- **Does a second source cost the feed thread anything?** Measure feed
  drops and `feed_us` with two sources on mainnet load.

## Risks

- An operator source that floods the feed causes drops, which pause
  trading. This is safe but disruptive, so drops must be attributed to
  their source.
- A slow operator route can't delay receipt observation or other routes,
  because hedges already run concurrently. A route that blocks a thread
  instead of awaiting would still hurt; document `submit` as non-blocking
  and enforce the timeout.
- Extension crates pin a mtx revision. A trait change breaks them at
  compile time, which is the intended failure.

## Decisions taken in implementation

- 2026-12-06: Operators may replace the delivery policy outright, not only add
  routes. `TransactionSender` owns broadcast, followup and retries; mtx keeps
  admission, signing, call bounds and the receipt watch outside it.
- `RouteContext` carries the leader tracker's slot and leaders, not the shred
  tip: the TPU client tracks the same first-shred notices, and the per-step tip
  is already on `SlotArrival`.
- `FeedEvent` gained no source field. The source index lives on `SourceFeed` and
  in the slot clocks, which attribute each first shred and count wins.
- `Transport::Operator(index)` is a new variant. Only runtimes with operator
  routes write it, and only their readers need it, so the protocol number is
  unchanged.
- The first open question remains open: operator sources may not send account
  writes.

## What we learned

- 2026-12-06: A runtime can react in under a millisecond and still send
  from a slot the cluster has left. The step's own time doesn't show
  this; `SlotArrival` now measures it on every step, which gives intake
  changes a per-step baseline to compare against.
