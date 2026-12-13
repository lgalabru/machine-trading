# Pending intents: write a decoder, a predictor or a wake filter

A validator rebuilds each transaction from its slot's shreds before it runs
it. With the plugin's `deshred` feed on, the runtime sees the transactions
that touch a watched account tens of milliseconds before the bank does
(`SlotArrival.deshred_us` in [the sidecar protocol](sidecar.md)). This guide
shows how to turn those transactions into something a strategy can act on,
with mtx's built-ins or with your own code. The design record is
[RFD 0007](../../docs/rfd/0007-pending-intents.md); the runtime's side is in
[ADR 0003](../../docs/adr/0003-strategy-lifecycle.md#pending-intents).

## The pipeline

```text
deshred feed ──► PendingDecoder ──► Pending intents ──► Predictor ──► Trigger { predicted }
                                         │
                                         └──► WakeFilter ──► the strategy steps now
```

| Stage | Trait or type | mtx's built-ins |
| --- | --- | --- |
| What a transaction asks for | `mtx_core::pending::Intent`, wrapped in `Pending` (slot, signature, instruction index) | `Swap`, `BookOrder`, `OracleUpdate`, `LiquidityChange`, `TokenTransfer` |
| Bytes to intents | `live::pending::PendingDecoder` | `ClmmPools`: Orca Whirlpool and Raydium CLMM swaps and liquidity changes; `TokenTransfers`: SPL Token and Token-2022 transfers; `PhoenixOrders`: Phoenix v1 orders and cancel-all |
| Intents to a predicted move | `live::pending::Predictor` | `AmmPredictor`: quotes swaps in order on a pool desk's observed states |
| Intents to a wake | `live::pending::WakeFilter` | `DeclaredIntents`: a declared kind touching a declared account |

The module documentation of `mtx_runtime::live::pending` holds each trait's
full contract and a compiling example of a decoder and a predictor
(`cargo test -p mtx-runtime --features live --doc pending`).

## Use it from a strategy

Two opt-ins, both off by default:

- **Wake on pending.** Declare the intents in the strategy's `add`:

  ```json
  "pending": {"wake_on": ["swap"], "accounts": ["<pool address>"]}
  ```

  A matching intent steps the strategy at once, at most
  `PENDING_WAKES_PER_SLOT_MAX` (2) times a slot, never while a step of it
  still runs. The banked schedule doesn't move. The step event says
  `"woken": true`.
- **Predicted trigger** (pool desks). `"predict_from_deshred": true` in
  `pools` asks the predictors, on every step, whether a pending swap moves a
  pool `trigger_bps`. The answer becomes the step's trigger with
  `predicted` set. Combine both to step on the swap and see its predicted
  move in that step.

What each family can use today:

| Family | Wake on | Predicted view |
| --- | --- | --- |
| Pool desks (backrun, inventory) | `swap`, `liquidity_change` on their pools | the AMM predictor's trigger |
| Order-book makers and takers | `book_order` on a Phoenix market | none yet: a woken step carries its intents |
| Inventory and treasury | `token_transfer` touching a token account | none yet |
| Lending and liquidation | nothing yet: no oracle decoder | none yet |

A component built on `mtx:strategy@0.5.0` reads the intents that woke its
step as `market.pending` (`now.pending` for a `mtx_kit::Strategy`) and
whether the trigger was predicted as `trigger.predicted`. Components built on 0.4.0
and earlier keep loading and get neither.

## Write a decoder

A decoder claims programs and turns one top-level instruction of theirs
into at most one intent:

```rust
impl PendingDecoder for MySwaps {
    fn label(&self) -> &str { "my-swaps" }
    fn programs(&self) -> &[Address] { &[MY_PROGRAM] }
    fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent> {
        // Read the discriminator and fields; `None` for anything else.
    }
}
```

Rules:

- **Never panic on malformed data.** Return `None` when the data is short,
  a flag isn't 0 or 1, or an account index is out of range.
- **No I/O, no blocking, no large allocations.** Decoders run on the
  strategies' loop for every watched transaction.
- **One intent per instruction.** Inner instructions don't exist before
  replay: a swap routed through an aggregator is invisible to every decoder.
- **An intent is a request, not a result.** The transaction may fail, and
  its slot may be skipped.

An operator's decoder is asked before mtx's for the programs it claims, so
it can replace a built-in. The first decoder to claim a program owns it.

## Write a predictor

A predictor applies intents, in order, to a private copy of what the runtime
observed, and names the first one that moves a market past the view's
threshold:

```rust
impl Predictor for MyModel {
    fn label(&self) -> &str { "my-model" }
    fn predict(&self, observed: &Observed<'_>, pending: &[Pending]) -> Option<Prediction> {
        let Observed::Pools(view) = observed else { return None };
        // Clone the states you advance; `view` is only lent.
    }
}
```

Rules:

- **Never mutate or keep what `observed` lends.** Predicted state must never
  reach risk admission, settlement, marks or reference prices. A
  `Prediction` becomes only a trigger with `predicted` set.
- **Name a transaction you were given.** The runtime drops a prediction
  whose slot and signature aren't among `pending`, or whose size isn't a
  finite number of base units at or above zero.
- **Stay inside a step's budget.** Quote at most `PREDICTED_SWAPS_MAX`
  intents; no I/O.
- **Views you don't model are `None`.** `Observed` gains variants (books,
  lending) as families get predicted views.

## Write a wake filter

```rust
impl WakeFilter for LargeSwapsOnly {
    fn label(&self) -> &str { "large-swaps" }
    fn wakes(&self, spec: &WakeSpec, pending: &Pending) -> bool {
        matches!(&pending.intent, Intent::Swap(swap) if swap.amount >= 1_000_000_000)
            && spec.accounts.iter().any(|account| pending.intent.touches(account))
    }
}
```

A strategy chooses it with `"filter": "large-swaps"` in its `pending`. The
label is unique among the operator's filters and can't be mtx's own
(`declared`). Answer in microseconds: a filter runs for every intent and
every opted-in strategy.

## Register them

Extensions are linked into the operator's own build of the plugin through
`mtx-geyser`'s `export_plugin!` (ADR 0003, *Operator extensions*):

```rust
fn extend(extensions: &mut Extensions, _config: &serde_json::Value) -> Result<(), String> {
    extensions
        .decoder(MySwaps)
        .predictor(MyModel)
        .wake_filter(LargeSwapsOnly);
    Ok(())
}
```

The runtime refuses to start with more than `OPERATOR_DECODERS_MAX` (8)
decoders, `OPERATOR_PREDICTORS_MAX` (4) predictors or
`OPERATOR_WAKE_FILTERS_MAX` (4) filters, a decoder claiming no program or
more than `DECODER_PROGRAMS_MAX` (8), an empty or overlong label, or two
filters with the same label.

## Verify

- `cargo test -p mtx-core pending`: the intent set and the `pending` spec.
- `cargo test -p mtx-runtime --features live --lib pending`: decoding,
  registry bounds and precedence, contract enforcement, the AMM predictor
  leaving observed state as it was.
- `cargo test -p mtx-runtime --features live --lib pooldesk`: a predicting
  desk's wallet and marks match a desk that doesn't predict.
- `cargo test -p mtx-runtime --features live --lib strategies::tests::a_pending`:
  wakes reach only declared, running strategies, at most twice a slot, and
  leave the banked schedule alone.
