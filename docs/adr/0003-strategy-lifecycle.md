# ADR 0003: Strategy lifecycle

Status: accepted · Living design
Updated: 2026-12-20

## Scope and decision

A strategy is code plus declared trading permissions, not a state machine that
can grant itself authority. We use one component host across simulation and
live execution, with separate evidence and admission at each boundary.
The operational lifecycle below describes the flow; it is not a new wire enum.

## From source to executable artifact

An author creates a bot crate, implements the SDK strategy interface and builds
its WebAssembly component. `mtx bot new` makes the crate inside a workspace:
`mtx.yaml` at the root marks it, and each strategy is a crate under
`strategies/`. The file carries no settings yet, so the strategies on disk are
the only list of them. Run inside a workspace (`mtx.yaml` in the current
directory or an ancestor), `mtx bot new <name>` adds `strategies/<name>` beside
the others instead of making a workspace. Commands that take a strategy's directory also take the
workspace and use its one strategy; with several they refuse rather than guess
(`crates/cli/src/workspace.rs`). Every file it writes is embedded in the
binary: the workspace's own from `crates/cli/templates/workspace`, and the
strategy source, Justfile and AGENTS.md from `bots/`, which the task images
share. The crate depends on the SDK by git, pinned to the newest commit of
`mtx`'s build history on `origin/main` (`crates/cli/build.rs`); a local or
branch commit could vanish once squash-merged. So `mtx bot new` reads no
checkout, and its strategy builds wherever it is copied.
Practice, playback and Studio still read tasks and snapshots from a checkout. The component receives permitted observations and
returns proposed orders. The host owns signing, transport and enforcement.
Fitted models and hand-written strategies face the same declared resource and
mandate constraints. Native process bots have different isolation and identity
properties; support for them must be checked per execution mode.

Studio edits and replays this workspace. Its local coding agent uses the user's
configured environment; it is not the isolated agent used in official evaluation.
A successful build proves interface compatibility. Practice playback supplies
research evidence. Neither authorizes live funds or proves a held-out score.

## The strategy interface

A strategy is a struct that is its own state. It names the markets it
trades, watches them, and states the step's intents, which keep the
mandate as each line is added (`mtx_kit::Strategy`,
[`decide`](../../crates/addons/kit/src/decide/mod.rs)):

```rust
#[derive(Clone, Copy, Default)]
struct BuyTheDip { start: Price }

impl Strategy for BuyTheDip {
    type Watch = Perp;
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        let sol = session.perp("phoenix:perp:SOL")?;   // named in the mandate's universe
        self.start = sol.mark_at_start()?;
        Ok(sol.id)                                      // where the watch is
    }
    fn step(&mut self, now: &Now, perp: &Perp, intents: &mut Intents) {
        if perp.flat() && perp.mark.below(self.start, pct(1)) {
            intents.on(perp).target(perp.cap.half());
        } else if perp.long() && perp.mark >= self.start {
            intents.on(perp).target(Position::FLAT);
        }
    }
}
mtx_kit::export!(BuyTheDip);
```

- **The struct is the state.** The host keeps it between steps, copies it in,
  and keeps what `step` leaves; `holds` says what must hold of it and is
  checked after every step. It is a plain `Copy` value, so a session replays
  exactly and a proof of one step ranges over every value of it.
- **A strategy names its markets.** The mandate's universe says what may
  be traded; the strategy says what it trades. `start` finds each market by
  its id there with `session.perp`, `book`, `pool` or `reserve`, which
  check its kind and give a typed id (`PerpId`, `BookId`, `PoolId`,
  `ReserveId`), keeps what it needs of the market's `VenueInfo` (symbol,
  units, cap, starting mark and oracle), and returns where its watch is. A
  market the session doesn't have, or has as another kind, is an
  `Unresolved` error: the host ends the session before its first step, with
  that reason. Nothing about a market is implied by the task, so a strategy
  on several markets reads like one on one; `session.task_perp()` and
  `task_market()` are there for strategies meant to run on any task (the
  starter, the probes).
- **Everything about a market is watched.** `type Watch` names what the
  strategy reads: a `Perp` (mark, oracle and index, also finer than a tick,
  the book, the account's position, resting orders and cap there), any
  `Venue`, a pool, a lending reserve, a market's traders, or several in a
  `watches!` struct. Each takes the typed id of its kind, so a pool can't
  be watched as a perp; a pool session's reference price, which is no
  pool's, is the `Reference` watch. How a kind is read belongs to the kit, not the strategy: a
  `Feed` reads through a `Reader`, as many reads as it needs, one depending
  on the last (a pool reads its state, then the tick arrays around its
  price), bounded per step (`READ_CALLS_MAX`, `READ_ACCOUNTS_MAX`), cached,
  with the accounts known up front fetched in one batch; `Perp` and `Venue`
  read what the host already has and cost no call. A `watches!` struct hands
  each field a `Reading` with its slot, or why there is none; a single watch
  that can't be read skips the step. The general watches live in the core's
  `decide::watch` and each protocol's in its crate (`mtx-addon-pools`,
  `mtx-addon-kamino`, `mtx-addon-phoenix`), re-exported under
  `mtx_kit::decide::watch`, each written once and tested against
  `FakeHost`; an operator adds a kind by implementing `Feed`.
- **`Now` is only the step:** where the session is (step, steps left, slot,
  time), the account's P&L and drawdown, what became of the last orders
  (sends with their reasons, fills), and the step's events (the trigger,
  pending intents, requests for quotes). Nothing venue-specific.
- **Exact units with human names.** `Size` and `Position` count the venue's
  lots, `Price` its ticks (`FinePrice` finer, for signals), `Money` the
  quote asset's smallest unit, `Bps` a share (`pct`, `bps`), `Fraction` a
  ratio in Q32.32. Each is bounded, so no sum of a step's lines overflows an
  `i128`, and mixing them is a compile error; they print in the venue's own
  units (`perp.show_price`). A Phoenix perp's lots and ticks come from the
  venue's metadata, read by the `VenueUnits` the `Driver` is given
  (`mtx_kit`'s passes `PhoenixUnits`); pools and lending reserves use `Scale::POOL`: a
  billionth of a token per lot and atom (exact for every SPL token) and a
  billionth of the quote asset per tick.
- **Intents fit their market.** `intents.on(market)` offers what that kind
  of market takes: a perp or book id (or the `Perp` read this step) gives
  `OnBook`'s orders and targets, a pool `OnPool`'s swaps, liquidity and
  cycles, a reserve `OnReserve`'s lending, flash loans and liquidations, a
  request for a quote `OnRfq`'s answer. A swap on a perp doesn't compile.
  Each kind is a set of methods, not a type a venue declares: what crosses
  to the host stays one closed enum (`Intent`), which the host, the
  mandate's audit and the proofs reason over, so `Place` is sealed. A
  value a watch read (a `Pool`, a `Reserve`) takes intents as its market's id
  does because it is `Watched`: open, so a protocol's crate can watch its
  own markets, while what can be placed stays the core's. A new venue of
  an existing kind plugs in at the host, as an adapter that sends that
  kind's intents to its program.
- **Intents keep the mandate.** Every line is cut to its venue's cap (and a
  reduce-only one to flat) as it is added, and what a method returns
  (`Placed`) is what will be sent. A refused line adds nothing and is logged,
  so a strategy can ignore the outcome or `checked()` it. An atomic group
  lands whole or leaves the intents as they were: a refused line refuses it.
  Raw transactions are bounded values.

The hosts don't change: `Driver` converts the host's floats at the edge,
rounding toward the mandate (caps down, what rests or was lost up) and
refusing a value that isn't a finite number in range, reads the watch,
steps a copy of the strategy, and converts its intents to the host's.
The host's planner stays behind it as a second check; it has nothing to cut.
`export!(MyStrategy)` builds the component, `run(MyStrategy)` the process.
`Strategy` is the only way the kit offers to trade: the probes that test the
host itself (the benchmark's checks, one of which pushes past the cap to
see the audit catch it, and the infrastructure probes that send their own
transactions) implement `probe::HostProbe` behind the opt-in `host-probe`
feature, which a component can't export.

This replaced, on 2026-12-13, a float interface: `step(&mut self, &Market,
&mut Orders)` over base units in `f64`, with the planner cutting the orders
after the call. Kani found that design's one bug (a target's slice could
round past the cap) and could not prove its cap at all, because a bound on
accumulated float rounding is what a SAT solver handles worst; in lots the
same proofs finish in seconds ([RFD 0009](../rfd/0009-proving-strategy-invariants.md)).
`mtx bot verify` proves a strategy's own step (`prove_step!`) and reports
each harness as proved, a counterexample, no answer or vacuous.
Two intermediate shapes were tried and dropped the same day. A pure
`decide(&State, &Market, &Feeds, &mut Sheet) -> State` with separate
`State` and `Feeds` types and the main market's prices in `Market` was
correct but hard to read; and strategies computing their own follow-up reads
(`resubscribe`, `follow`) put each venue's reading in every strategy that
used it. The struct-as-state step and kit-owned watches keep the same
guarantees with less to learn. Its first version still took its market from
the task: `Session` carried one symbol, starting mark, cap and scale, a
watch defaulted to the task's market, and `orders.buy` went there. That
left a strategy unable to say what it traded and a second market nowhere to
keep its facts, so markets became named and per-market facts moved onto
each market's `VenueInfo`. Its `Orders` then offered every action on every
market, refusing a mismatch only when it ran; intents became typed by
market kind, and `Orders` became `Intents`, since a deposit or a flash loan
is not an order.

Known gaps: the host reports a mark, oracle and index for the task's own
perp only; another perp's `Perp` gives its book's mid for all three, and
funding is read from venue-specific watches. `VenueInfo` carries no mints:
a pool strategy reads them from the session's metadata. A venue whose perp is not
Phoenix's needs a host adapter that fills the same `Perp`.

## The kit's crates

The SDK is one dependency line for a strategy, `mtx-kit`, and a set of
crates under it (2026-12-14). `mtx-kit` is a facade: it holds no code of its
own, re-exports the crates below behind the features that always named
them, and keeps every path strategies use (`mtx_kit::prelude::*`,
`mtx_kit::decide::watch::pools::Pools`, `mtx_kit::protocols::orca::whirlpool`,
`mtx_kit::chain::ChainClient`, `mtx_kit::export!`).

| Crate | Holds | Depends on |
| --- | --- | --- |
| `mtx-addon-kit` (`crates/addons/kit`) | the strategy interface and the general watches, the trading model, models, proofs, the component; with `solana`, token decoding and the decoders' shared pieces; with `chain`, the RPC and transaction layer and lending | `mtx-core` |
| `mtx-addon-pyth` | price feeds, spot holdings valued at them | kit (`solana`) |
| `mtx-addon-orca`, `-raydium`, `-meteora`, `-pumpswap`, `-propamm` | one protocol each: decoding, exact quotes, instructions | kit (`solana`) |
| `mtx-addon-openbook` | OpenBook v2; with `chain`, its trader, driver and meter | kit (`solana`), pyth |
| `mtx-addon-phoenix` | Phoenix Eternal and v1, the Phoenix watches, a perp's units from the metadata, the process runner | kit, pyth, openbook (each optional) |
| `mtx-addon-kamino` | the reserve, market, obligation and Scope watches | core |
| `mtx-addon-pools` | the pool watch, over the AMM crates behind their features | kit (`solana`), the AMM crates |
| `mtx-kit` | the facade | all of them |

Why the split:

- **Protocol code is contained.** Each external protocol's decoding,
  quotes, instructions and watches live in its crate, so a change to one
  program's layout touches one crate, and a crate states exactly what it
  needs of the chain.
- **A minimal core.** What every strategy needs builds for
  `wasm32-wasip2` without the chain stack: `mtx-addon-kit` depends on no
  protocol crate, no `phoenix-rise`, no RPC client and no async runtime.
  Where the core needs a venue it names a trait instead: `VenueUnits` for a
  perp's units from the session's metadata (`PoolUnits` by default, Phoenix's
  in `mtx-addon-phoenix`), `Watched` for a watched market's id, and the
  process runner's `rpc` transport, which the runner sets as it starts.
- **One dependency line.** A strategy names `mtx-kit` and its features, as
  before; the facade's `Driver` and `export!` pass `PhoenixUnits`, so a
  strategy's units are what they were. The task image ships the crates at
  `/opt/mtx/sdk/crates/addons`, beside `crates/kit` and `crates/core`.

## Component interface compatibility

The current world is `mtx:strategy@0.6.0`. It adds one import, `accounts`:
up to 100 accounts from one bank at `processed`, as bytes (owner and data)
rather than `getMultipleAccounts` JSON with base64, each with the bank the
component last read it at, so a host that knows an account wasn't written
since may answer it `unchanged` (see *Pool reads*). Each call counts against
the step's `rpc` calls. The kit's watches read through it, and keep the
accounts they read (at most 1,024, 64 MiB) to resolve `unchanged`; strategy
code doesn't change. A host whose source is JSON (the grader's surfnet)
answers every account whole through the same `getMultipleAccounts`.

0.5.0 added pending intents to the market (`market.pending`, the intents
that woke a live step, see *Pending intents*) and `trigger.predicted`, so a
component can tell a trigger quoted
from a transaction not yet executed from an observed one. A host fills both
only for a strategy that opted in (`pending` in its `add`, or
`predict_from_deshred` on a pool desk); every other step has none. 0.4.0's
cycle intent names a bounded, immutable host quote digest; it cannot carry
arbitrary instructions or override transaction options. Hosts retain the
`0.5.0`, `0.4.0`, `0.3.0`, `0.2.0` and `0.1.0` worlds and select the newest
matching interface before running component code. 0.6.0 adds an import and
no type, so a 0.5.0 component also fits its world: one that doesn't import
`accounts` is hosted as 0.5.0. A world before 0.5.0 gets neither pending
field. Older worlds never receive a cycle as a different order kind.
Unsupported seats refuse the action. The public WIT probe exercises the cycle
through the actual component boundary, and frozen 0.3.0, 0.4.0 and 0.5.0
starters (`crates/runtime/tests/fixtures`) play a woken, predicted step through the
current host.

## Evaluation and promotion

[Evaluation](0007-eval-lifecycle.md) freezes the submitted artifact and measures
it separately from its author. The artifact identity, mandate, task, images,
scorer and scenario identity determine what the result supports. Changing code
or constraints invalidates an assumption that the old result covers the new run.
There is no automatic promotion from a good benchmark score to funded execution.

A live operator supplies the supported venue configuration, artifact, mandate,
wallet and explicit budgets. Setup checks caller-supplied funding requirements
and prepares supported accounts. A shadow run observes and reports paper actions;
it is not proof that funded orders can land or be unwound.

## Running, holding and stopping

The runtime tracks independent reasons that prevent a strategy from running.
Operator, kill, feed and mandate holds compose. Resuming is an attempt to lift
eligible holds, not an assignment that overrides all other causes. A stopped
or trapped strategy cannot be made healthy by relabeling it. The
[control contract](../../specs/reference/sidecar.md#acting) defines exact replies.

A strategy with a deployment setup policy starts under a setup hold, which
only verified inventory lifts. After a restart (a plugin reload included), a
strategy that was restored with its setup already done is re-verified by the
runtime itself: every few slots it reads the setup status on fresh finalized
inventory, and when the policy is still satisfied it lifts only the setup
hold, so an operator pause it had before the restart still holds it. Inventory
that no longer satisfies the policy (funding required), or that can't be shown
fresh within `RESTORE_SETUP_SLOTS_MAX` (750 slots, about five minutes), leaves
it held with the reason, for an operator's `setup`. A strategy restored in the
middle of setup is never resumed this way.

Each permitted action passes host admission. For funded execution, intent and
shared budget reservations are durable before transmission. Supported exits
remain subject to their explicitly reserved capabilities, balances and faults.
Pause or kill cannot recall an already-submitted transaction. Cancellation,
flattening and removal must not be treated as interchangeable outcomes.

### Committed definitions and apply

The runtime's desired state (`control.state`) is what it restores after a
restart, but it is the runtime's record, written by whoever sent commands
last: a strategy edited by hand on one node and never written down
anywhere else is one disk away from lost, and two operators' intents can
silently drift. A **definition** (`mtx_core::reconcile::Definition`) is the
operator's record instead: the `add`, the component's SHA-256, and the fee
budget its operator approved, in a file they keep under version control.

**Apply** (`mtx_core::reconcile::plan`, `mtx live apply`) is a pure
comparison of definitions with what the runtime answers to `spec`, which
picks per strategy the least disruptive command: `add`, `upgrade` (same
spec, new build, state kept), `mandate` (only the mandate changed), or a
`remove` and `add` that ends the strategy, sent only when its operator
allows it. The rules that keep apply safe to run at any time, at every
sidecar start:

- **It never decides whether a strategy runs.** `run` is excluded from the
  comparison. The holds of [Running, holding and stopping](#running-holding-and-stopping)
  are the operator's and the enforcer's, and an apply that resumed what a
  breach paused would undo the mandate.
- **It never writes a fee budget.** Budgets are a capital decision
  (`docs/adr/0004-mandate-and-authority.md`): a definition's budget is
  checked against the runtime's and a difference reported.
- **It leaves undefined strategies alone.** One added by hand keeps running.
- **It runs only the bytes it names.** The component at the definition's
  path must hash to its `component_sha256` before anything is sent, and the
  runtime reports the hash of what it loaded (`status.component`, `spec`).

Building components belongs to the operator's CI: a definition names a
build by its hash, so the same file reviews the same code on every host.
The control contract is in the [sidecar reference](../../specs/reference/sidecar.md#committed-definitions).

## Confirmation, accounting and recovery

A transport acknowledgement is not finality; a timeout is not nonlanding.
Bounded retries reuse the identical signed transaction. Finalized receipts
reconcile reservations. Unknown outcomes retain them until supported evidence
establishes a terminal outcome. Duplicate receipts are idempotent; conflicting
or corrupted evidence stops recovery rather than silently resetting accounting.

### Blockhash lifetimes

The recent blockhash a transaction is signed on decides, to the block, how
long it may land. Agave accepts a transaction while its blockhash is at most
150 entries behind the processing bank's newest, and a bank registers its own
blockhash after its transactions, so a transaction signed on the blockhash of
the block at height `h` can land in blocks `h + 1` through `h + 151`
(`mtx_core::blockhash::last_valid_block_height`). RPC's
`lastValidBlockHeight` reports `h + 150`, one short; mtx uses the processing
rule because it is the bound past which a transaction provably can't land.

A strategy chooses a lifetime (`BlockhashLifetime`): the newest blockhash
(`latest`, about a minute), one that leaves exactly `blocks` blocks after the
newest the runtime has seen (`expires_within`, 2 to 150), or a fixed last
height (`expires_by`). A time-sensitive send, such as a reactive cycle, uses
`expires_within` so a send that missed its slot expires instead of landing
late on a moved pool. The runtime keeps the validator's recent blockhashes
with their exact heights from the plugin's block notifications
(`live::blockhash`), picking only rooted blocks for an older lifetime, and
falls back to RPC when its newest is stale. The recorded last valid height is
what the expiry watch and `risk_reconcile_expired` prove nonlanding against.

Checkpoints preserve cumulative budgets. Renewing a time window does not renew
money authority. Supported inventory profiles persist lot transitions and
recovery intent. An explicit atomic pool round trip is not generic permission
to route arbitrary swaps. Economic receipts retain unknown classification
instead of inventing profit, rent or costs.

## Results in the settlement asset

A strategy that settles in one asset is measured in that asset, not in its
wallet's USD marks. The asset is its round trip's `settlement_mint` (USDC for
the first profile, which names none), or else its mandate's inventory
`numeraire`. A strategy with neither keeps the USD view only.

A shadow strategy has no `results`: it sends nothing through the risk
authority, so its paper figures stay in its marks. A live strategy's
`status` reports `results` (`mtx_core::results::Results`) beside the old
`position`, `pnl` and `drawdown`, which stay for compatibility as **marks**.
They come from the desk and value the whole wallet in USD, so a funding swap,
or a move in the settlement asset's own price, shows in them. `results` comes
from the risk authority's exact per-execution flows (`execution::Record`):

| Field | What it counts |
| --- | --- |
| `capital` | the settlement-asset change of **funding** executions, their fees included: never profit |
| `trading` | the settlement-asset change of landed **trade** executions; with SOL settlement it already carries their fees and tips |
| `failure_cost_lamports` | network fees of trades that failed on chain, or expired after paying |
| `net`, `peak_net`, `drawdown` | `trading − failure costs` (SOL settlement), its running peak in execution order, and how far below it `net` stands |
| `landed`, `failed`, `lost`, `pending`, `funding` | counts; `lost` is sent but never landed (a lost bundle auction), at no cost |
| `funding_slot` | the slot setup last finalized in, so a client listing executions can mark an unlabeled record that finalized there as funding |
| `holding`, `leftover` | the settlement asset held now (native and wrapped SOL together for SOL) and, apart, every other asset held, never added to trading |
| `usd_per_unit` | a whole unit's USD price as a courtesy: SOL at the strategy's last mark, a stablecoin at par; never what results are measured in |
| `incomplete` | a record's flows were truncated, an outcome predates classification, or the leftover list was cut: the figures are a lower bound |

With SOL settlement, native lamports count as the settlement asset, so fees
and tips are inside `trading` and `net`. With token settlement (USDC), fees
are lamports and stay beside the token figures; `net` is then `trading`
alone.

**Funding.** Every reservation carries a role: `trade` or `funding`. Setup's
guarded transport (`GuardedChain::for_funding`) marks what it sends as
funding; the role is journaled with the reservation and copied to the
execution record. Records written before roles existed carry no role: one
that finalized in the slot the setup ledger last finalized in counts as
funding, so a deployment's last conversion never reads as profit. Older
funding conversions of the same wallet can't be told apart and would count
as trading; `incomplete` does not flag them.

**Drawdown limit.** A strategy on pools that settles in one asset is held to
its mandate's `max_drawdown_usd` on `results.drawdown`, valued in USD at the
step's mark for SOL and at par for USDC and USDT. Its wallet's USD marks no
longer feed the enforcer: a funding swap or a fall in SOL is not a loss of
the strategy's. Any other settlement asset has no price the runtime trusts,
so the limit doesn't apply to it from results; a perp strategy keeps the
desk's marked drawdown ([ADR 0004](0004-mandate-and-authority.md)).

## Leader observations and client behavior

The shared TPU transport owns a background discovery task independent of
blockhash refresh. It captures bounded schedule windows and RPC-reported
client identities, exact versions and feature-set IDs. A send reads an
immutable snapshot; network requests, parsing, comparison, logging and retired
snapshot reclamation remain in the background task. Slow readers cannot grow
the retirement queue indefinitely. Publication pauses at its bound and stale
observations expire normally.

Capture time and freshness belong to the evidence. A reported client family
is not proof of its binary revision or scheduler configuration. Generic
`ClientBehavior` returns unknown. Source-pinned models are explicit adapters;
the runtime does not apply a client's model based only on its name, modify
fees, or widen authority. Unknown clients retain their original reported name.
Harmonic variants remain separate identities rather than inheriting Agave or
Firedancer ordering by ancestry.

### Capture flow and resource bounds

With the shared TPU transport, `control.tpu.leader_discovery` configures
`schedule_refresh_ms` (default 30000), `clients_refresh_ms` (60000), and
`stale_after_ms` (180000). Each refresh interval must be 1000..300000 ms;
staleness must cover both intervals and be at most 900000 ms.

One background task captures 512 slots through `getSlotLeaders` and up to
16384 contacts through `getClusterNodes`. Requests have a five-second deadline
and an 8 MiB response limit. Slot notifications only update the existing
atomic feed slot. Discovery is independent of the blockhash cache and never
runs an RPC from a transaction preparation or retry.

`prepared` and `attempt_started` may carry `leader_context`: schedule capture
time, the sampled feed slot, and bounded contiguous leader windows. Each
window has an identity and optionally a `ClientObservation` containing the
registered client enum, original `clientId`, exact version string, feature-set
ID and capture time. These are RPC-reported observations, not verified binaries
or active scheduler configurations. Missing fields, future clients and stale
metadata remain unknown. A stale or uncovered schedule produces no context.
The schedule describes observed leaders, not actual QUIC peer acknowledgments.

Structured telemetry retains complete bounded schedule observations, changed
client/version records and the membership of each successful client refresh.
Operators must retain these logs to reconstruct historical attribution; this
is not a new lossless WAL. Preparation and retry traces remain subject to the
existing collection-gap rules. Discovery adds background RPC traffic, normally
three calls per minute, independently of strategy and transaction counts.

`mtx_core::leader::ClientBehavior` is the policy extension point. Its default
`GenericClientBehavior` returns unknown ordering and no priority estimate.
Source-pinned Agave central-queue, Firedancer normal-pack and Salsa models require an
explicit source revision and scheduler, which discovery never infers from a
version string. They model queue comparisons, not final block order, bundle
auctions, admission, lock conflicts or transaction inclusion. Source evidence
is recorded in [the validator study](../../ops/research/NOTES.md#validator-identity-and-queue-ordering-2026-12-05).

`SalsaBehavior` recognizes only the reviewed HarmonicAgave source revision
and an explicit `Scheduler::HarmonicSalsa` configuration with `Fifo`, `Fba`
or `Mrev`. It exposes block-wait and vote-stage thresholds through
`ClientBehavior::slot_stages`. Its ordering is `ExternalBlockEngine`, with no
local priority score. The remote builder's auction implementation is not in
the Salsa checkout. Gossip alone never activates this model.

`JitoBehavior` requires the reviewed Jito revision and explicit `JitoCentral`
or `JitoBundle` scheduler evidence. The central path models bank reward/cost
priority. The bundle path reports local received-deque order and no priority
score; it does not model the external auction or predict final block order.
Discovery recognizes `JitoLabs` but never infers either path from that label.

### Why this stays separate from blockhash refresh

Blockhash validity and validator metadata have different deadlines and failure
modes. Sharing the transport's lifetime and feed-slot observation avoids a
second per-strategy service, while an independent task prevents a slow contact
refresh from delaying blockhash maintenance. The default three requests per
minute do not increase with the number of strategies or submissions.

The client models describe reviewed source behavior, not live configuration
attestation. Keeping `Unknown` as the default avoids applying a parent's
scheduler to a fork or confusing an external auction with a local queue.
Private operators supply any additional evidence and bidding policy. This
infrastructure does not change fees, select routes or authorize trades.

### Implementation and verification

[`leader.rs`](../../crates/core/src/leader.rs) owns client identities, scheduler
enums and behavior adapters. The
[`discovery service`](../../crates/runtime/src/live/leaders/mod.rs) owns snapshot
publication and freshness, with bounded RPC decoding in
[`rpc.rs`](../../crates/runtime/src/live/leaders/rpc.rs).

Run `cargo test -p mtx-core leader::tests` for source-model selection,
unknown evidence, bundle separation and integer arithmetic boundaries.
Run `cargo test -p mtx-runtime --features live --lib live::leaders` for fake-clock
cadence, cancellation, stale evidence, malformed responses and bounded retirement.
The cadence test makes 120,000 cached lookups over two simulated minutes and
expects five schedule requests and three contact requests, including startup.
These tests establish bounded observation behavior, not better landing rates.

## Opportunity-aware delivery

A quote deadline and a receipt deadline serve different purposes. The host
carries monotonic quote context through simulation, signing, durable risk
admission and transport. An expired quote refuses a new send. Expiry stops
rebroadcasts but does not prove nonlanding, release a reservation or permit a
replacement signature. The original signed message remains under receipt
monitoring until the existing terminal-evidence rules establish its outcome.
Transports that cannot honor quote context reject it explicitly.

The shared TPU client already warms current and upcoming leader connections.
`control.tpu.delivery.immediate_rpc` optionally races the same signed packet
through TPU and RPC. `submission_rpc_url` selects an independent submission
endpoint without changing the receipt reader. Configured independent HTTP/TLS
pools receive bounded connectivity probes every 30 seconds in the background.
A successful probe does not prove route eligibility. An optional `jito_submission_url`
adds Jito's single-transaction proxy to that initial race. Every route consumes
one attempt, with unique attempt numbers and unchanged signed bytes. Responses
are bounded, redirects refused and returned signatures checked. This is not a
bundle auction implementation: no tip is inserted, and a Jito rejection remains
a rejection; the ordinary proxy makes no auction promise.

A pool desk may instead send its round trips as tipped, revert-protected
bundles (`pools.bundle`, `live::bundle`). The reason is revert protection: a
round trip that loses the race to another searcher lands and fails for its fee
over the TPU, while a one-transaction bundle lands whole or not at all. The
strategy's inclusion policy plans each candidate before signing
([Inclusion policies](#inclusion-policies)). mtx's own reads the leaders the
tracker expects for the newest slot and then the next, and the first one whose
block engine takes a bundle decides it:

- A **Jito** leader (`Ingress::takes_jito_bundles`) gets a system transfer to a
  Jito tip account as the last instruction, so only a bundle whose swaps both
  ran pays it, and `SubmissionContext::only_route` is `jito_bundle`.
- A **Harmonic** leader, when the delivery has a Harmonic policy (`pools.bundle.harmonic`,
  `Ingress::takes_harmonic_bundles`), gets no transfer: Harmonic's auction
  values what goes to the validator, so its tip is the priority fee
  ([Harmonic's searcher docs](https://docs.harmonic.gg/searchers/harmonic-bundles)).
  The guard sets `SubmissionContext::priority_tip_lamports`, grows the priority
  and fee bounds by the tip, and pins `harmonic_bundle`. Once simulation sets
  the compute limit, the send raises the price so the priority fee pays at
  least the tip (`tx::price_for_priority_fee`), within the grown cap.
- A **BAM** leader takes a Jito bundle only from a whitelisted block-engine
  access key (`tpu.jito_auth_uuid`, sent as `x-jito-auth`): BAM nodes sequence
  Jito bundles, but the block engine forwards them to BAM only from a
  whitelisted key, and BAM's Direct Bundle Ingest is allowlisted too. Without
  a key, the default, a BAM leader gets no bundle. The first version counted
  BAM with Jito unconditionally, and none of the unauthenticated bundles sent
  for BAM leaders landed (RFD 0002).

Every attempt of a tipped send takes its engine's route alone, past the
delivery policy, and at most `sender::BUNDLE_ATTEMPTS_MAX` (3) times: a plain
copy would land and fail, or pay the tip outside an auction. Once an engine
accepts the bundle, the retries send no copy to the same leader: the engine
takes a resent bundle as the same one, and an unauthenticated copy only
spends its rate limit and comes back refused (HTTP 429). A leader holds four
consecutive slots, so retries a tick apart usually reach the leader that
already has it. A retry goes out after an acceptance only when the leader
producing the newest slot has changed, by identity, while the blockhash and
the broadcast window still hold (`sender::resends_bundle`). With no leader
placed by the schedule, no change can be shown and nothing more is sent. A
refused or unanswered first attempt doesn't end the send either: the
retries carry it, within the same cap and window, where it used to fail at
once. The send still counts once against a round trip run's
`submissions_max`: risk admits and records it before any route answers,
and a refused first attempt can still be accepted by a retry. A desk sends one bundle per
opportunity: the same swaps within `BUNDLE_REPEAT_WITHIN` (2 s) are refused,
as is a seventh bundle within a minute (`BUNDLES_PER_MINUTE_MAX`), before risk
admission, so a refusal reserves nothing. Engines police revert rates and
rate-limit unauthenticated senders, and one opportunity used to send two.
Every bundle's exact message is simulated before it's signed, so one that
would revert isn't sent, and its tip per compute unit over the simulated limit
is logged (`bundle tip per compute unit`), the quantity BAM ranks by. For any other leader no tip is built: the candidate is
skipped (the default) or sent untipped over
the usual plan, or sent with a tip paid as priority fee. Each auction a
delivery enters has its own tip policy (`mtx_core::tip::TipPolicy`): a
strategy (a static amount, a share of the profit, a percentile of Jito's
landed tips read from its `tip_floor` feed (`live::tipfloor`), or the
strongest recent bid of the rivals that took the same pools'
opportunities, outbid) capped at a share of the profit above the floor; an
aim past the cap is paid at the cap or skipped, as the policy says. The
rivals strategy reads `live::rivals::Rivals::strongest`: after each send,
the strongest priority and payment among the transactions that wrote its
accounts within two slots of its decision are kept per account. Before
2026-12-15 a delivery had one share of profit for every auction and could
only send untipped where no leader bundled; a desk that lost Jito auctions
at 40% of the profit to rivals tipping 70% to 90% had no other lever. The
profit a tip is sized against is what the quoted return clears above the
input ceiling, the fee cost and the profit floor, converted at the priority
configuration's native price ceiling. It is sized on the quote, not on the exit swap's minimum return: a strategy sets
that minimum at its floor, so the guaranteed surplus is the floor and leaves
nothing to tip (the first version sized it there and refused every
candidate). To keep the tip paid out of real profit, the guard raises the
exit swap's `other_amount_threshold` by the tip's settlement cost, rounded
up, before signing: the transaction, and so its bundle, then fails unless the
return clears input, fees, floor and tip. The raise is written only over the
threshold the guard matched, never lowers it, and must stay at or under the
quoted return, else the candidate is refused.
Risk admission reads a Jito tip back from the signed message
(`bundle::declared_tip`: one transfer from the payer to a tip account, none
through a lookup table) and reserves it with the fee against the same budgets.
Settlement consumes it only if the transaction succeeded and the payer's
native movement equals fee plus tip; expiry releases both. A Harmonic tip is
part of the fee itself: reserved, capped by `transaction_fee_lamports_max` and
settled as fee, so the payer's native movement is the network fee alone. A bundle that
loses its auction never lands, so it has no receipt: the transport's expiry
watch (`risk::expiry_watch`) proves it expired from finalized ancestry once
its blockhash is past validity ([Blockhash lifetimes](#blockhash-lifetimes)),
and releases the reservation and the wallet lease without an operator. A failed proof is retried from the same end slot,
backing off in time only: a later end would move the scan away from the
blockhash, past its 512-block reach, which is how the first version left a
lost bundle to an operator after one transient RPC error. Without the watch, a
lost bundle would lease its wallet until an operator proved it expired. A bundle
an engine refuses (a 429 or another 4xx) is released the same way, minutes
later, not at once: the engine received its bytes, and the authority releases
a reservation only on proof that it can't land. That recovery now runs on its own task
too: run inline on the strategies loop, its scan stalled every strategy ([contract](../../specs/contracts/live-execution.md#automatic-nonlanding-recovery)). Routed (propAMM)
and inventory sends refuse tips: their receipt contracts allow the payer the
network fee only. Each decision is logged with both leaders' ingress, and each
landed send with its slots late and the landing leader's ingress, so
candidates lost to leaders without bundles can be counted.

### Inclusion policies

Which auction a competitive send enters and what it offers there is the
lever that decides contested opportunities, so it is a pluggable step
(`live::inclusion`, `mtx_core::inclusion`, [RFD 0013](../rfd/0013-inclusion-policies.md)).
Live sends in 2026-12 lost to rivals paying 70% to 90% of the edge and to
backrunners several positions after the trigger; a configured tip policy
can't express how a trader bids against a known rival, and a sender, which
only sees signed bytes, comes too late to change it.

Every send with a bundle delivery (a reactive cycle, a bundled round trip)
is planned by an `InclusionPolicy` before it is signed. The policy reads a
`Candidate` (the surplus above fees, the profit floor, the native price
ceiling tips convert at, and which desk sent it) and a `Market` (the newest
slot, the ingress of its leader and the next, whether our Jito bundles reach
BAM, Jito's tip floor, the strongest recent rival bid on the send's pools and
its compute limit), and returns a `Plan`: skip with a reason, plain, or a tip
of some lamports in one auction. `bundle::plan` admits the plan against the
delivery (`inclusion::admit`): the auction must be one the delivery enters
and a leader in reach runs (a priority tip reaches any leader), the tip within
that auction's `lamports_min..=lamports_max` and its `profit_bps_max` share,
and its settlement cost must leave the profit floor; plain needs an
`otherwise` other than `skip`. A refused plan skips the send and logs the
reason (`bundle delivery decision`, `refusal`, `policy`). mtx picks the Jito
tip account, raises the exit's minimum by the tip, and runs risk admission
and signing as before, so a policy can lose races but can't spend past the
delivery's bounds or the mandate.

mtx's own policy (`DefaultPolicy`, `inclusion::default_plan`) is always
registered first, under `default`, and is what a delivery without
`inclusion` gets: the first leader in reach whose auction the delivery
enters, tipped by that auction's `TipPolicy`, else `otherwise`. It is the
decision `bundle::decide` made before 2026-12-16, rebuilt on the same
primitives; its plans are always admitted (`mtx_core::inclusion` tests every
leader pair and `otherwise` rule). An operator registers up to seven more
(`Extensions::inclusion`, `POLICIES_MAX`, unique labels of 1 to 64 bytes),
and a delivery names one in `inclusion`; an unknown label refuses the
strategy at start.

**A strategy's own submission.** The policy that matters most is the
strategy's: the execution arena ranks seats that differ only in how they
bid ([RFD 0012](../rfd/0012-execution-arena.md)), and a seat bids through
its sheet's transaction options (a tip in a Jito bundle, a priority fee),
which the grader's transaction layer orders by. The kit's `Submission`
trait (`mtx_kit::submission`: `ShareOfEdge`, the default, and
`OutbidFloor`) turns what a send stands to make into those options. Live,
the same options are honoured for a pool strategy whose round trips have a
bundle delivery: the desk's `FeeMarket` (the TPU's sampled priority fee,
Jito's median landed tip and the next leaders) makes the session apply
transaction options and shows the step the fee market; an atomic group
carries what its options ask for in `TransactionPlan::inclusion`
(`inclusion::requested`: a tip is a Jito bundle's, else the priority fee
over the group's compute limit); the seat accepts a tip, a priority fee, a
compute limit and a Jito route (`live_options`; bundle ids, retries and
other routes are refused, not dropped); and the round-trip guard admits
the request with `inclusion::admit` in place of the delivery's policy. A
strategy therefore bids on mainnet as it was graded, inside the operator's
bounds. Before 2026-12-16 a live round trip refused every option but the
atomic id, so a seat's bidding was thrown away live.

A send carries its admitted plan in `SubmissionContext::inclusion`
(`inclusion::Sent`: the policy's index, `None` for a strategy's own
request, the desk, the plan and the slot). When
the TPU's watch decides the send's fate, it hands the policy an `Outcome`:
landed or failed and in which slot, or unknown; and, when the host reports
executed transactions, the send's position in its block and the rivals that
wrote its accounts before it (`live::rivals`), with what they paid. `plan` is
called on the desk's hot path and `observe` from the delivery task, so a
policy that learns keeps its state behind a lock and never fetches in `plan`.
`crates/geyser/examples/operator.rs` registers a synthetic one (`Leaning`)
that scales mtx's tips up after losses to a seen rival and down after wins,
within half to double.

`delivery.broadcast_ms_max` bounds active retries independently of
`delivery.deadline_ms`. A host quote deadline can shorten broadcasting further.
Requests are bounded by both the transport timeout and remaining quote life.
A stalled endpoint cannot prevent another initial route from starting. Racing
routes reduces serial waiting, but an accepted packet does not identify which
route caused inclusion. First processed and confirmed observations are recorded
separately with elapsed time and inclusion slot.

Optional `control.tpu.priority` declares writable accounts, a fee percentile,
an optional per-unit floor (the percentile is of each slot's lowest landed fee,
so it underbids contested accounts; the floor is the operator's bid),
a priority-fee ceiling, a base-fee allowance and a conservative settlement-token
price ceiling for the native token. One background task samples bounded recent
priority fees once per second. Missing or stale evidence refuses pricing; it
never becomes a zero bid. The host caps the bid using integer arithmetic and
checks its worst-case conversion against the round-trip cost allowance. The
quote's native price must fit the conversion ceiling. Durable risk admission
still independently reserves the actual network fee under existing budgets.
A scoped `mtxRoundtripCost` read exposes the cached conservative estimate to the
guest. Authorization recomputes it for the plan and requires its settlement cost
plus minimum profit in the encoded return floor. The final signed fee cannot
exceed that quote, even when the broader monetary budget has room. Neither this
read nor the route universe changes the wallet's durable policy or run counters.
The round-trip universe accepts up to twelve distinct supported pools; each send
still contains two swaps and requires Raydium full-input closure.
No client label automatically changes bidding or transport.

For host-authorized round trips, simulation consumption selects a compute cap
with 20 percent headroom plus 1,000 units, never above the original cap. If the
cap changes, the exact final message is simulated again before signing.
The extra local simulation costs latency; source and final-message correctness
take precedence until measured evidence supports a reusable execution profile.

The kit's `rpc_account_snapshot` exposes one bounded `getMultipleAccounts`
bank observation, preserving its slot and account owners. Callers discover
dynamic dependencies first, then quote only from the final complete observation.
RPC does not provide account write versions; consumers must not invent them.
Exact price curves, sizing objectives, route selection and deployment evidence
remain operator-private.

Verification covers immediate concurrent starts, unique attempt capacity,
quote expiry during validity checks, continued confirmation after expiry,
HTTP byte preservation, redirect and oversized-response rejection, fee rounding,
conversion bounds, stale observations and compute-margin limits. These are
correctness tests, not evidence of profitable mainnet execution.

## Round trips through a chosen pair

A round-trip policy may name its settlement and intermediate mints; the guard
then trades the pools pairing the two in either canonical order, the entry
buying an exact intermediate amount with bounded settlement tokens and the
exit selling exactly that amount for a settlement floor on Raydium CLMM.
Settlement is WSOL or USDC, the two tokens the risk authority's pool inventory
reads; WSOL settlement prices fees exactly in lamports. One WSOL/USDC pool may
ride along a desk of another pair as its SOL price reference and is never a
leg. `pools.bundle.otherwise: "priority"` sends where no leader takes bundles
over the usual routes with the tip paid as priority fee and the exit's minimum
return raised by it. `risk_end_run` ends a wallet's run, so a
wallet can take a strategy with other limits; its records and costs stay.
Until a strategy starts again on the wallet (registering its limits), every
send from it is refused, the reactive desk's and the scan's included, so no
send goes out without a run bounding its window and submissions.

## Same-slot reactive round trips

`pools.reactive` (WSOL settlement only) adds a host desk beside a pool
strategy's component ([RFD 0008](../rfd/0008-same-slot-reactive-execution.md)):

1. **Discovery.** The plugin offers every account write to
   `live::reactive::sightings`, which on the validator's thread only compares
   the owner against the watched venues (PumpSwap, Meteora DAMM v2 and DLMM,
   Orca Whirlpool, Raydium CLMM) and the length against their pool size, and
   keeps a pool at most once every 25 slots in a bounded ring. Off that
   thread, `live::reactive::discovery` decodes each pool's mints, follows the
   tokens paired with WSOL, and judges a token with two pools of which one
   can close a cycle (every venue can open one): its mint must be SPL Token
   or Token-2022 with only metadata-type extensions or a transfer fee, and
   no freeze authority; a transfer-fee mint is traded only on the venues
   that quote the fee (Meteora DAMM v2 and DLMM). Each pool must read and
   quote through its venue adapter (whose refusals apply: hooks, permanent
   delegates, frozen-by-default, paused, confidential and non-transferable
   mints), and buying the depth probe and selling it straight back must lose
   at most `round_trip_loss_bps_max`. Passing tokens join a bounded watch
   list (`tokens_max`, least recently seen evicted, idle ones dropped after
   `idle_seconds_max`) and their pools the plugin's watch set, so the deshred
   feed carries their swaps, with no strategy restart. The list is saved
   each minute to `<logs>/<name>.watchlist.json` (each token's pools by
   instrument and its sightings, busiest first). A desk that starts again
   (a reload, an upgrade, the strategy added again) takes it back as
   candidates, judged again before any is watched. A restart therefore costs
   seconds of discovery, not the hours a list takes to grow from sightings.
2. **Reaction.** On each deshred arrival, `live::reactive::desk` decodes the
   pending swaps through watched pools and decides once per *transaction*:
   it reads the token's pools at the newest bank and, when that bank hasn't
   run the trigger's slot, applies first the swaps it already saw earlier in
   the slot on those pools, then every swap leg of the trigger transaction,
   in order. Each concentrated-pool swap is predicted with its own price
   limit, so a leg naming a huge amount and a limit moves its pool only to
   that limit, as the program executes it. A trigger whose transaction also
   calls a program no decoder models (an arbitrage's other leg on a venue
   mtx can't quote, a wallet guard) is judged by `unmodelled_triggers`.
   By default (`ignore_disjoint`) such a leg is ignored when it can't
   change a watched pool: a program, and every program it calls, sees only
   the accounts its instruction names, and a pool changes only through its
   own program, which alone writes the pool account and signs for its
   vaults. So a leg naming none of a watched pool's state accounts (the
   pool and its two vaults) is ignored, and so is one naming a state
   account but not the program owning that pool: it only reads it, like
   the guards many traders put before an Orca swap to assert the pool's
   price and the clock. A guard can make its transaction revert, which the
   kind's landing rate below prices. A leg naming a state account together
   with that pool's program, or indexing keys the host didn't resolve (an
   address lookup table with `deshred.lookup_tables` off, on the
   validator's path; the shred reader resolves its own), refuses the
   trigger, and the desk's minute line counts it by program and
   instruction discriminator. An instruction known not to move what a quote
   reads is ignored like a harmless program
   (`pending::amm::is_price_neutral`): a Whirlpool's fee and reward
   collections, their growth's settlement, and resetting an empty
   position's range, and PumpSwap's `sweep_creator_fee`, which raises the
   pool's virtual quote reserves by the creator fees it takes from the vault
   (pools captured around eight sweeps on 2026-12-21 kept virtual reserves
   plus waiting fees constant to the atom). A trigger's Whirlpool position
   changes (increases, decreases and `reposition_liquidity_v2`) are applied
   to its pools' states in the transaction's order with its swaps
   (`State::modify_liquidity`, `pending::amm::apply_liquidity`), each
   position's range and liquidity read from the cache; a change the program
   would refuse, or a position that can't be read, refuses the trigger.
   Raydium's position changes are decoded and not yet applied.
   `refuse` refuses every unmodelled leg; `ignore_all`, for experiments,
   ignores them all.

   Each trigger also has a **kind**: the set of programs its transaction
   calls, harmless ones aside. The host reports, as it replays, whether each
   trigger the desk saw on a watched pool landed (`live::reactive::outcomes`,
   one atomic load per executed transaction unless asked), and
   `live::reactive::reliability` keeps each kind's decayed landing rate,
   starting from `trigger_reliability.prior_success_bps`. A trigger whose
   kind lands under `success_bps_min` is refused; otherwise a cycle is sent
   only if its expected value stays positive, `p * (gross - cost) - (1 - p)
   * cost` for a landing rate `p`, a reverted cycle paying its fee and bid.
   Refused triggers, and those of kinds under the threshold, aren't
   remembered as having moved their pools for later triggers. It then sizes every ordered
   pool pair with `live::reactive::cycle` (exact quotes, golden-section
   sizing under the policy's input ceiling and the wallet's WSOL). A route
   is first quoted once at a probe, 1/1024 of its budget
   (`EDGE_PROBE_SHIFT`, at least `EDGE_PROBE_ATOMS_MIN`): a round trip's
   cost is convex in its size, so one that returns no more than it paid at
   the probe loses at every larger size and isn't sized. Sizing stops once
   its range is within 1/100,000 of the budget (`SIZING_RESOLUTION`, 0.1 bp),
   not at the atom; the chosen size is quoted exactly again, and its
   minimum-out comes from that quote. The entry
   buys either an exact amount, or with an exact WSOL input where its venue
   quotes no exact output (DLMM) or refuses one (DAMM v2 on a transfer-fee
   mint). The exact-input sizing runs only where the exact output can't
   stand alone: none quoted, a DLMM entry, or a Token-2022 mint on either
   pool; where both run, the better wins, the exact output on a tie. An exact-input entry's quote is what arrives, net of
   the mint's transfer fee. The exit sells exactly what the entry bought
   (so Orca never exits). Only pairs through the trigger's pool are sized:
   the others were judged when their own pools last moved.

   With `bridges` (pools pairing WSOL with a bridge token such as USDC),
   discovery also follows a token's pools paired with a bridge token, and
   a token with one WSOL pool and one bridged pool is watched. The desk
   then sizes three-pool cycles through the trigger's pool, WSOL → token →
   bridge → WSOL and the reverse (`live::reactive::cycle::best_chain`), at
   most `CHAINS_PER_TRIGGER_MAX` (16) a trigger. Every hop pays an exact
   input; each hop after the first must fill its whole input
   (`fills_exact_in`), because the next hop's amount is fixed when the
   transaction is built. Each hop but the last carries a minimum output
   and the next sells exactly that minimum, so a hop that falls short
   refuses there; the last keeps the floor above the input (see Send for
   how far under its quote a minimum sits). Measured on fixtures in a
   release build, a decision over one WSOL pool and one bridged pool
   searches in 0.84 ms, and over six of each in 4.8 ms. The bridge pools
   join the watch set for as long as the desk runs; a bridge token is never
   a token of its own. The best cycle must
   clear the base fee and `profit_atoms_min`; its bid is
   `bid_bps_of_surplus` of the rest, capped at `bid_lamports_max` and the
   policy's `cost_atoms_max`. An optional `bid_curve` makes the share
   progressive: `bps_above` (at least the base share, at most half) of the
   surplus above `threshold_lamports`, so a small trade's bid is unchanged
   and a large opportunity, which draws competing bids many times larger,
   is bid for in proportion. The bid never exceeds the surplus, so a send
   that lands keeps at least the floor.
3. **Send.** One transaction: the entry's token accounts created
   idempotently, the two swaps, and the token's account closed again when
   this transaction created it, the entry bought an exact amount and the
   mint withholds no transfer fee, so its rent returns in the same
   transaction. (An exact-input entry filled better than quoted leaves
   atoms behind, and a fee mint's account keeps withheld fees; closing
   either would revert, so the account stays open and its rent and any
   leftover stay in the wallet.) For an exact-output entry, half the
   margin over fee, bid and floor is slack: the entry's maximum input is
   its quote plus the slack, and the exit's minimum return is that maximum
   + fee + bid + floor, so a pool moved a little since the quote still
   lands at the floor and the chain refuses anything worse. An exact-input
   entry pays exactly its quote's input and the exit's minimum return is
   that input + fee + bid + floor; every intermediate hop (the entry of an
   exact-input pair, the first two of a three-pool cycle) accepts a share
   below its quote, the same for each, and the next hop sells that
   minimum. The share is the largest, at most 5%
   (`cycle::TOLERANCE_PPM_MAX`), that still leaves the last hop half the
   margin over the floor at quoted prices (`cycle::tolerant`). Until
   2026-12-14 an intermediate hop's minimum was its whole quote: any trade
   ahead of the cycle on an entry or middle pool, even a small user swap,
   failed it for its fee. At quoted prices the share stays behind in the
   token's account, so the expected return (`return_atoms` in the
   evidence) is the last hop's quote on the reduced amount. A three-pool
   cycle's swaps follow their hops, with no close.
   The desk sends v1 transactions (SIMD-0385: up to 4,096 bytes and 64
   accounts, the compute budget in the config); one v1 can't hold is
   compiled as v0 against the round-trip policy's `lookup_tables`, and
   refused before it is sent if it still doesn't fit; `mtx
   lookup-table create|extend` makes one owned by the wallet, in batches
   of at most 30 addresses, bounded by `--cost-lamports-max` (an operator
   action outside risk admission, like setup's own transactions). A
   PumpSwap → DAMM v2 → PumpSwap cycle is 1,178 bytes without one.
   A Raydium CLMM leg carries one tick array past those its
   quote walked. It isn't simulated
   (`Simulation::SkippedForPredictedState`: the bank hasn't run the
   trigger) and keeps its planned compute limit. That limit is each leg's
   round-trip budget (`Program::round_trip_compute_unit_limit`: Orca
   200k, Raydium CLMM 250k, PumpSwap 100k, DLMM 150k, DAMM v2 100k, the
   99th percentile of mainnet arbitrage transactions through each venue)
   plus the overhead, not each kit's worst case: leaders and BAM nodes
   rank by priority per requested unit, and an Orca leg asking for the
   whole 1.4M ceiling divided the bid by several times what it used.
   Each swap is then priced by what that venue's swaps used: the host
   reports how each of the desk's cycles ran, asked under an asker of
   their own apart from its triggers', with its log, and every top-level
   swap that succeeded, even in a cycle that failed at a later swap, is a
   sample of its venue (`outcomes::succeeded_instructions`). Once a venue
   has eight, a swap there asks for the most of its last 32 plus a
   quarter; the overhead stays fixed; the total never exceeds the budget
   above nor falls below 40,000 (`reactive::compute`). A failed swap
   teaches nothing, having stopped early. Until 2026-12-14 the desk
   learned per route and only from cycles that succeeded whole, so a desk
   whose cycles all lost learned nothing. With `estimate_compute` (a
   runtime built with the `estimator` feature), each sent cycle is also
   simulated again after its send, on a task of its own
   (`reactive::estimate`): a probe of the same swaps with every minimum
   relaxed to one atom, the accounts it writes refreshed from the desk's
   reads, the tokens each hop sells topped up, run in surfpool's
   in-process `Simulator` (no RPC, no preflight). The first estimate
   naming an account the simulator lacks (a program and its data, a lookup
   table, a mint) fetches it from the node's RPC; what it holds is written
   to `<logs>/<strategy>.simulator.json` at most every ten minutes and
   loaded at the next start. Every swap that succeeds in the probe teaches
   its venue, so the venue learns within its first few sends. The probe
   runs on the bank before the trigger, so its path is close to, not the
   same as, the sent cycle's: the window's maximum and margin absorb that.
   Measured on 2026-12-14 against mainnet, in a release build: a
   PumpSwap round trip (two swaps, 127,890 units) simulates in 0.6–0.8 ms
   warm, with no fetch (7 µs to check) and 20 µs to write its accounts;
   the first, cold, fetched for 0.23 s. Under a millisecond would fit on
   the send path, but the estimate stays off it until a desk's own
   `reactive estimate` timings say so. A
   DLMM-then-Raydium cycle asked for 200,000 units on 2026-12-14 and lost
   to a rival bidding four times as much per unit with fewer lamports; the risk authority admits
   its fee as for any round trip, and the leader-aware sender takes it to
   the leaders now producing. Bounds: `candidates_per_slot_max`,
   `sends_per_minute_max`, and the wallet lease, one unresolved transaction
   at a time. The trigger loop's slot history (`writes`) is shared with
   the scan, which applies the swaps seen in slots after its bank's. An
   instruction no decoder models that names a watched pool with its
   program (a router's CPI, whose amounts its own data doesn't show)
   taints the pool for its slot, trigger or not, and a decision whose
   route crosses a pool tainted after its bank's slot is refused: two
   sends on 2026-12-21 lost 5.28 bp on their first leg to exactly such a
   bundle earlier in the slot. A route sent is remembered for two slots
   across both paths (`RecentRoutes`): a repeat is suppressed and counted.
   Each pool's recent per-slot drift (`Drift`, the 90th percentile of up
   to 64 moves between reads) must be cleared by the edge after fees by
   1 bp, and sizes the entry leg's room when it exceeds half the margin,
   never past the margin. Every other decision bids twice the spec's bid
   within its cap and the policy's cost bound (`BidArm`), logged per send,
   to compare landing. A read's triggers are gathered in arrival order (each still
   feeding its slot's history and the landing rates), only the newest on
   each token is decided (`Newest`; the rest are counted `superseded`), and
   those newest first: the earlier ones' swaps are already in its `ahead`,
   and its state is the one a send would meet. A trigger from a slot before the newest the desk took one
   from is turned away apart from the cap (`Candidacy::Passed`, counted by
   source in the minute line and the status's `candidates`). That includes
   one from the slot just before in the same leader's window, whose pools
   might still be as it left them: measured on a mainnet node on
   2026-12-20, none of 900 such triggers decided (of 2,055 in 15 minutes,
   87% of all passed triggers from the shred reader) had a cycle that paid,
   so the desk keeps turning them away, and no longer decides any of them.
4. **Evidence.** Each cycle sent or refused by the bounds logs a
   `reactive cycle` event: trigger signature and slot, token, both pools,
   amounts, bid, how it was delivered (`delivery`: bundle, Harmonic bundle,
   plain or priority, with its `tip_lamports`), the leaders' ingress, the
   time from the deshred read to the
   decision and to the send, and the send's outcome. Whether it landed, in
   which slot, and who took the cycle are read afterwards from the execution
   records and the blocks.

5. **Scanning** (`reactive.scan`, off by default). Pending swaps miss the
   mispricings no single trigger opened: a pool left behind by a market
   that moved elsewhere, a stale bin, a thin pool repriced by one large
   trade minutes ago. With `scan` the plugin also offers every account
   write to `live::reactive::touches`, which keeps, for the watched tokens'
   pools only (at most 512), each pool's newest written slot; the lookup is
   one hash probe under a `try_read`, and a busy lock drops the write and
   counts it rather than block replay. The scan wakes on a write, groups
   the writes by token (each token's newest written pool, oldest first, at
   most `tokens_per_slot_max` a pass, a write the bank read hasn't reached
   deferred up to 4 slots), and prices every cycle through the written
   pool on the bank's own state with the same route search, sizing, bounds
   and send as a reaction, nothing predicted. Each profitable cycle logs a
   `scan opportunity` event with its shape, amounts, bid, the bank slot and
   `age_slots`, how many slots a cycle through that token has kept paying,
   the scan's evidence that a mispricing persists long enough to take
   without seeing its cause. `send_after_slots` sends only a cycle that has
   paid that long: a cycle seen once in a slot is mostly that block's
   intermediate state, which a later transaction in the same block closes.
   The scanned pool set is rewritten only when the watch list changes, so
   the validator thread's `try_read` isn't contended on every pass.
   `evidence_only` decides and logs without sending; `pending: false`
   turns the pending-swap reaction off. A pending swap on a token's
   bridged pool is one of its legs, like a swap on a settlement pool.

Not yet: bundles on this path, scanning on bridge-pool writes (a bridge
pool's write doesn't re-price the tokens bridged through it), cycles of
four or more pools, and prop AMMs as venues.


### Probing prop AMMs for lag

Prop AMMs (HumidiFi, SolFi, Tessera, ZeroFi, GoonFi, BisonFi …) price from
maker-controlled state with no public curve, so only their programs'
execution quotes them exactly. A reactive desk's `prop_probe` (evidence
only) builds each probed token's two-leg cycle, a prop-AMM leg and a
curve-AMM leg, from a router's swap instructions as one transaction, and
simulates it at the node's bank, both ways; the settlement account's change
is the cycle's exact result there (`live::reactive::propprobe`). It is never
signed or sent: trading such a leg would also need each venue's account
template verified ([prop-AMM venue profile](../../specs/venues/propamm.md)).

### Who wrote a send's accounts before it

Every send through the TPU client registers its writable accounts with
`live::rivals` after its broadcast. The plugin reports each executed
transaction (`notify_transaction`, which carries the transaction's index in
its block) while any send is watched, and the successful ones writing a
watched account before the send ran are kept, bounded per send. When the
send's fate is known, the runtime logs `who wrote a send's accounts before
it` and adds a `rivals` stage to its delivery evidence. This answers who beat
a reverted or expired send, at what position and bid, without reading blocks
afterwards. See the [sidecar reference](../../specs/reference/sidecar.md#transaction-delivery-trace).

## External router swaps

Some venues have no exact quote in mtx: oracle-priced prop AMMs, and the
routes a router stitches across them. A strategy that trades through them
asks the runtime for a router swap (`router_swap`, `live::router`) instead of
building the swap itself.

- **Policy, not the caller, decides.** `control.router` names the router's
  endpoint and, per strategy, the mints it may pay or receive, the most it may
  pay of each, the most slippage it may ask for, and any Token-2022
  behaviours it accepts per mint (`mtx_core::router::RouterPolicy`). A
  command can only ask for what its strategy's policy allows.
- **Risky mints are an explicit opt-in.** A permanent delegate or
  confidential transfers make a mint risky to hold but leave its transfers
  working, so an operator may accept them per mint and per strategy
  (`accept_mint_extensions`). A hook program, a non-transferable, paused or
  frozen-by-default mint stops transfers and is refused whatever the policy
  says.
- **The router is trusted for the route only.** The runtime checks that the
  quote is for the asked mints, amount and slippage, that its minimum is
  within its quote and at least the caller's `min_out`, and that the
  returned instructions run only the router's program (the swap) and the
  token, associated-token and system programs (setup and cleanup), with no
  signer but the wallet. The router's compute-budget instructions are
  dropped; the plan sets its own. Its lookup tables are read from the node.
- **Same admission and accounting as every send.** The transaction goes
  through the strategy's guarded chain (`GuardedChain`), so the shared risk
  authority reserves its fee and records its execution and flows; the
  wallet must be configured and scoped to the strategy. It is simulated
  before it is signed. The router's program enforces the minimum on chain:
  a route that would pay less reverts.
- **Off the strategies' loop.** The router's requests (bounded by a 5 s
  timeout, three 429 retries a second apart and a 256 KiB response), the
  simulation and the send run on their own task, so a slow router never
  stalls a step. The command answers once the transaction is sent, not
  landed; its outcome is in `executions`.

Verification: `cargo test -p mtx-core router` (policy bounds, the command's
wire form) and `cargo test -p mtx-runtime --features live --lib router`
(quote checks, instruction allowlist and signer refusal, mint opt-ins that
never excuse a behaviour that stops transfers).

## Operator extensions: feed sources, routes, senders and inclusion policies

How early chain data arrives and how signed transactions reach a leader decide
whether a same-slot strategy is on time, and operators improve both with
infrastructure they may not publish, and win contests with bidding they may not
publish either. The runtime therefore takes four kinds of extension, linked
into an operator's own build of the plugin: mtx's behavior is the default of
each, and an operator may add to it or replace it.

- **`FeedSource`** (`live::sources`) hands chain events to the same bounded feed
  as the geyser callbacks, through a `SourceFeed` that sends as the source's
  index and only what its `Provides` declares (slots and blocks, transactions
  for the tape). Account writes stay geyser-only: another source's writes carry
  no validator write version to order them against replay, and a source that
  declares them is refused at start. Slot clocks keep the first notice of each
  stage and the source that won it, and count first-shred wins per source, so
  a faster source moves `SlotArrival` and the shred tip and nothing else. A
  source shares the feed's bound and drop counter: its drops pause trading like
  any other. At most four.
- **`TransactionRoute`** (`live::routes`) is one path to a leader. The TPU, the
  node's RPC, an independent RPC and Jito are mtx's; an operator registers up to
  eight more, traced as `Transport::Operator(index)` with their labels kept out
  of the event protocol. A route receives `SignedWire`, the signed transaction
  and its bytes, and a `RouteContext`; it never sees a key.
- **`TransactionSender`** (`live::sender`) is the whole policy: the first
  broadcast, a followup it leaves beside the receipt watch, and each retry on
  mtx's cadence. mtx's `RoutePolicy` takes a primary, a fallback on refusal,
  hedges raced after admission and a route per retry, from `control.tpu.routes`
  or, without it, from the `delivery` flags exactly as before. `routes.by_ingress`
  gives other roles to leaders of one ingress kind (`mtx_core::leader::Ingress`,
  from the gossip client: native, Jito, BAM, Harmonic), chosen by the leader
  producing the newest slot as each attempt starts. Validator clients take in
  transactions differently (RFD 0002): a Harmonic leader executes its builder's
  blocks, so the `harmonic_bundle` route (`tpu.harmonic_bundle_url`) reaches it
  where a plain TPU packet only lands in a fallback block. `control.tpu.sender`
  replaces the policy with an operator's.
- **`InclusionPolicy`** (`live::inclusion`) plans how each competitive send
  tries to land, before it is signed: skip, plain, or a tip in one auction,
  admitted against the strategy's bundle delivery, and told each send's
  outcome ([Inclusion policies](#inclusion-policies)). A strategy chooses one
  by label in `pools.bundle.inclusion` or `reactive.bundle.inclusion`.

**Deshred feed.** With `deshred` configured, the plugin asks the validator
(Agave 4.1 and later) for each transaction as it is rebuilt from shreds,
before replay. Those touching a watched account go to `live::deshred`, a
bounded ring with its own drop count, apart from the account feed: they are
inputs to a prediction, never observed state, and admission and settlement
keep reading banked accounts and real quotes. The slot clock records the
first one per slot, and each step's `SlotArrival.deshred_us` says how much
sooner than the bank it came. The host only creates this notifier at its
start, so enabling it needs a validator restart.

The validator rebuilds a transaction only once its whole data set has
arrived. **`mtx-shredtap`** (`crates/shredtap`), a process beside it with
`CAP_NET_RAW`, reads data shreds off the TVU port and finds each
transaction calling a configured program as soon as the shreds holding it
are in, often from a single shred. It sends each one to
the runtime's Unix socket (`shredtap.socket`, `live::shredtap`) as one
`mtx_core::feed::datagram`. The ring keeps the first copy of a signature,
so whichever reader is first wins and the validator's later copy is
dropped.

**The tap sends before it checks a signature, and nothing is signed until
the check passes.** Checking the fee payer's signature was the largest part
of the tap's work for a found transaction (42 µs at the median, about
300 µs at p90 on a mainnet node, 2026-12-20). The tap now sends each
transaction at once as a candidate (`datagram::Kind::Candidate`) and hands
the check to a thread of its own (`mtx_shredtap::verify`); the verdict
follows as the candidate's own bytes with the kind rewritten
(`datagram::set_kind`), verified or forged. A full check queue
(`verify::QUEUE_MAX`) checks inline, counted. The ring keeps each recent
signature's `deshred::Verdict`: a candidate is `Pending`, the validator's
copies are verified, and a verdict never changes once given. A verified
copy following a candidate is kept again as a transaction of its own, so
the readers that act only on verified transactions (pool desks'
predictions, pending-intent wakes, which filter on `is_verified`) see it;
a forged verdict only marks the signature and wakes every reader. The
reactive desk decides on the candidate at once, skips its verified copy
(a bounded set of handled signatures), and before it signs waits for the
verdict, at most `VERDICT_WAIT` (3 ms): a forged, late or forgotten one
drops the decision, counted (`mtx_reactive_verdicts_forged`,
`mtx_reactive_verdicts_late`). The signature of a forged candidate goes
back to the tap's capture loop, so a genuine later copy can still be sent.

Three in four transactions the tap sends on a mainnet node are found in
shreds rebuilt from their batch's parity. The tap keeps a rebuilt batch's
shreds first (`Assembler::insert`), searches them in one window over each
run they make (`Assembler::span_into`), sends what it finds, and only then
decodes the data sets they completed (`Assembler::completed`); an arrival
checks only the sets it can complete, the one holding it and the next when
it ends a set, not the slot's. Rebuilding stays on every batch: it is where
most sends come from, so it can't be skipped for batches without a watched
key, which only the rebuilt bytes would show. The tap logs each sent
transaction's receipt-to-send time by how it was found, live and in
`replay`.

A batch's missing data shreds are rebuilt one at a time, in index order
(`recover::Rebuild`): each is a combination of the batch's first source
shards whose coefficients the codec itself computes, by rebuilding
unit-vector "shards" (recovery is linear), so every shred is the codec's
own, byte for byte; property tests over random shard counts and erasure
patterns, and a capture test, check it. Each rebuilt shred is kept and
searched as it comes. Watched keys are found once per kept shred, in its
bytes and its neighbours' key-length edges (`Hits`), and each key near a
new shred is read in its own window until its transaction reads whole.

The tap's capture loop reuses one window buffer and doesn't copy packets.
`serve --core N` pins it to a core, where it spins up to 50 µs for the next
packet before it blocks; `--verify-core M` pins the checks. A process with
`CAP_NET_RAW` can't be re-pinned from outside by its own user, so the
cores are the service's arguments. A v0 transaction's address table lookups are resolved before it
is sent, so pools reached through a table are matched and every
instruction index is in range. The tap keeps a bounded cache of table
contents (`lookup::TABLES_MAX`), filled by a fetcher thread from the node
at `--rpc` (default: the local validator). A table it doesn't hold yet
holds that one transaction back, counted, and the capture loop never waits
on the network. `--rpc none` sends no lookup transactions. The runtime
counts what it takes and refuses by reason, and logs one line a minute.
`deshred.lookup_tables` asks the validator to resolve tables on its own
notifications; it doesn't affect the shred reader.

Each `reactive timeline` names its trigger's `source`: `shred_reader`,
`validator`, or `replay` for the scan's pool writes. Its `received_us`
counts from the slot's first shred. A trigger is produced partway through
its leader's slot, so that figure includes where the trigger sits in the
block, not only the feed's delay.

**Each trigger is timed stage by stage.** The tap stamps every transaction
it sends with three points on the wall clock the kernel and the runtime
share (`mtx_core::feed::ShredStamps`): the kernel's arrival of the shred
that made it readable, the tap's receipt of that shred, and its send. The
datagram carries them (version 3, with the kind; another version is
refused whole and counted by reason, so a tap and a runtime built apart
never misread each other). The runtime's listener adds its receipt and
decode, and the desk its own points: in the ring, woken, pools read,
searched, built, the trigger's verdict known (at once unless a candidate's
was out), signed (`venue::send_plan_stamped`) and handed to its transport. The desk converts
the stamps to its monotonic clock with one paired sample of both clocks.
Every trigger the desk decides on, sent or refused, puts its stages into bounded reservoirs
(`reactive::timing`, the latest `SAMPLES_MAX` per stage and source), and a
strategy's status reports their p50, p90 and p99 as `trigger_timing`
(`mtx_core::control::{TriggerSource, TriggerStage, StageTiming}`); the
table, with the quotes each route search took (p50, p90, p99), is logged
once a minute while triggers come. A trigger the validator
or the replay scan delivered has no tap stamps: its stages start at the
ring.

**A trigger's pools are assembled from the cache, at once.** Reading pools
through `CachedReads` meant rounds of async reads per pool (the pool, then
its tick arrays or bins, oracle and clock), joined, each locking the cache.
`CachedReads::assemble_now` assembles every pool of the decision in one
pass at one processed slot, under the same rules as a cached read (the feed
caught up, watched accounts only, nothing written past the processed slot),
and raises the freshness floor as a read does. The wallet's settlement
and token accounts come from the cache at once too
(`CachedReads::account_now`). What the cache can't answer (an account
nobody read yet, a feed behind, the processed slot moving between rounds)
falls back to the usual reads. A Meteora DAMM v2 pool, which assembles
only from an owner-validated snapshot, assembles from the cache as the
pool desk's does (`amm::assemble_meteora`): its accounts' owners checked
and none written past the clock's slot. The assembly says why
(`cached_reads::Miss`: a `ReadMiss` reason and the `AccountRole` of the
account that missed, each venue's needed accounts tagged with theirs,
`amm::Needed`); the timeline says which served the trigger (`hot_read`,
`read_miss`), the strategy's status counts them (`hot_reads`), and the
desk logs the counts once a minute ("reactive reads").

**An account written in the replaying slot is served as it stood at the
processed slot.** Counted on a mainnet node on 2026-12-20, 48% of 40,751
decisions read through, 92% of those because the trigger's pool or the
clock (written every slot) had a write in the slot replaying now, past the
processed state the cache serves. The cache now keeps, besides each
account's latest write, its last write of an earlier slot
(`AccountCache::account_at`), and a cached read serves that one when the
latest is past the processed slot. It is what the node's processed bank
answers for the account, so the read it replaces would have returned the
same bytes: never staler, and consistent with the other accounts at that
slot. The desk then applies the trigger's swap (and those ahead of it) to
that state as before, since the bank hasn't run them, and an exact quote
and minimum-out guard the send against any move since. Only an account
written in two slots past the processed one is still read through.

**Arrays a price would move into are read ahead.** Each venue names
the tick or bin arrays one past each edge of those its state reads
(`amm::prefetch_keys`), and the desk's discovery pass reads those the cache
doesn't hold through it (`CachedReads::warm`, at most 64 a pass), keeping
them watched. The cached reads keep up to three quarters of the watch set
adopted (`ADOPTED_MAX`): a desk's pools need about a dozen accounts each,
and evicting the oldest had sent reads for accounts read minutes before to
the node.

**An account stays watched while anyone holds it** (`feed::Holder`: the
configured markets, strategies, discovery, the cached reads). One shared
set let the cached reads' oldest adoption, or a token's eviction, unwatch
an account another still needed, and the cache then refused it. The feed cache keeps a closed
account, or one the node answered absent, as a write with no lamports;
every reader reports such an entry as absent, as the node does
(`feed::AccountCache::data`, `Snapshot::account`).

**A desk can have a core of its own.** With `control.desk_cores`, each
desk's trigger loop runs on a thread pinned to one of them (round the list
by strategy name), on a runtime of its own, so a trigger never waits behind
the strategies' tasks; discovery and probing stay on the strategies'
runtime. Between triggers it spins up to `SPIN` (100 µs) before parking, so
a burst's next trigger is taken at once and an idle desk costs a core
little. Its thread stops when the task that started it ends, so a desk
started again never runs twice. Pick cores the validator's busiest threads
don't use; without the setting a desk runs on the strategies' runtime.

Strategies use the feed through pending intents (below).

What protects funds stays outside every extension. Risk admission and the
mandate run before any sender is called. Signing stays in mtx: senders and
routes handle `Outgoing` and `SignedWire`, never a keypair, and can't change
the bytes. Every call into a sender is bounded (`SENDER_CALL_WITHIN`), every
route call by the request timeout and the broadcast window, and attempt numbers
by `delivery.attempts_max`. The receipt watch reads the chain on its own and
decides the fate, and risk reconciliation reads receipts independently of
whichever sender or route was used.

Extensions are linked at build time, because Rust trait objects have no stable
ABI across separately built libraries. `mtx-geyser` exposes `export_plugin!`,
which exports `_create_plugin` around a factory
`fn(&mut Extensions, &serde_json::Value) -> Result<(), String>`. An operator's
`cdylib` crate depends on `mtx-geyser` with default features off (so mtx's own
export is left out) and keeps its code, endpoints and credentials in its own
repository. The plugin file's top-level `extensions` object is handed to the
factory unread; secrets belong in files or the environment it names. mtx's own
build exports the same macro with an empty factory, so nothing changes for a
plain deployment. `crates/geyser/examples/operator.rs` is a synthetic operator
build with a route, a sender, a source and an inclusion policy.

## Pool reads: one bank per step

A strategy on pools quotes three times in a step: its desk reads every pool
for the trigger and the paper wallet, its component reads the pools and their
tick arrays to choose a route (the kit's `Pool` watch, through the feeds'
reader, before `step`), and each seat re-reads the pool to check the
component's limit and build the swap. These reads must see the same chain
state, or a move the desk saw becomes a spread the seat refuses, or worse,
signs.

They used to see different states. The desk and the seats read through the
kit's `RpcChainClient` at `confirmed`, while a component that asks for
`processed` gets the node's newest bank. Measured on a mainnet node against
the runtime's feed slot, `processed` trailed by one slot (289 of 300 samples)
and `confirmed` by one to three (mostly two). A component would find a route
on the newest bank, and the seat would re-quote it on a bank two slots older
and refuse it ("the pool fills it at …, past the limit …"), or build its swap
on tick arrays the pool had already left (Raydium's `InvalidFirstTickArrayAccount`).

Now every read in a pool strategy's steps is at `processed` and behind one
floor, `mtx_kit::chain::FreshReads`: each read asks the node for at least the
newest slot any of them has answered from (`minContextSlot`) and raises the
floor to the slot it got. The desk's chain and the seats' state chain are
`RpcChainClient::with_fresh_reads` clients sharing the strategy's floor
(`PoolReads::reading_fresh`, `PoolSeat::reading`); the component's own
`processed` account reads (`getMultipleAccounts`, `getAccountInfo`) pass
through `pooldesk::FreshComponentReads`, which adds the floor and records the
answer's slot. So the component never quotes on a bank older than the one its
trigger came from, and a seat never checks or builds on a bank older than the
one the component decided on. When a seat still refuses, the pool moved
between the two reads. Reads at another commitment pass as the component
asked. A read the node can't answer at the floor is retried
`FRESH_READ_RETRIES_MAX` (3) times, 2 ms apart, then fails the step; an answer
from a bank below the floor is refused. Sends, simulation, receipts and
settlement keep `confirmed`. The desk's read log carries `read_slot`, the
floor after its read.

Where a component's account reads are answered is the host's concern, not
the strategy's. Its snapshots (`getMultipleAccounts`, base64, `processed`: what
the kit's watches ask) go through `live::chain_reads::ChainReads` to the
runtime's chain client, `cached_reads::CachedReads`, the one the reactive desk
reads through. When the plugin's account cache holds every account asked
(written up to the newest processed slot, or known absent and watched), the
answer is that bank's state with no network call. When it holds only some,
the node's snapshot is taken whole, so an answer never mixes two banks, and
what it returned is kept and watched for the next step. The answer has the
node's shape and slot, behind the same floor, so a strategy can't tell the
two apart. Other reads pass to the node as before.

That JSON costs more than the read: 28 cached pool accounts (about 330 KiB as
JSON) took 0.28 ms a step to encode, parse and decode back to bytes. A 0.6.0
component's watches read through `accounts` instead (`Reads::accounts`,
which `ChainReads` answers from `CachedReads::written_snapshot`): the bytes
cross as they are, 12 µs a step for the same 28 accounts on a first read. The
cache knows the slot of each account's latest write, so an account the
component last read at a bank no older than that write, and no newer than
the answer's, is answered `unchanged` and not copied: 1.2 µs a step when none
moved. Only the cache's answer says `unchanged`; the node's snapshot doesn't
say when an account was written, so every account it answers is whole.
`FreshComponentReads` puts the same floor on `accounts` as on the JSON reads.

A strategy sees the slot each feed was read at in its `Reading` (the oldest
bank any of the feed's reads answered from) and can refuse to decide on a bank
older than its step. The floor covers the account reads; a feed's program
scans and transaction reads pass at the commitment the reader asks. The floor makes the reads
monotonic, not one snapshot: the desk, the component and a seat can each see a
newer bank than the read before.

## Pending intents

The deshred feed is only useful if every strategy family can read it, so
the runtime turns it into a closed set of typed intents and lets each stage
be replaced (`live::pending`, [RFD 0007](../rfd/0007-pending-intents.md),
[the guide](../../specs/reference/pending-intents.md)):

1. **Decoders** (`PendingDecoder`) turn each top-level instruction of a
   program they claim into at most one `mtx_core::pending::Intent`: a
   `Swap`, `BookOrder`, `OracleUpdate`, `LiquidityChange` or
   `TokenTransfer`, wrapped in `Pending` with the transaction's slot,
   signature and instruction index. mtx's decoders: `ClmmPools` (Orca
   Whirlpool and Raydium CLMM `swap` and `swap_v2` into swaps, and their
   increase and decrease liquidity, v1 and v2, into liquidity changes),
   `PumpSwapPools` (PumpSwap `sell`, `buy`, `buy_exact_quote_in` and
   their v2 forms into swaps), `DammV2Pools` (Meteora DAMM v2 `swap` and
   `swap2` from the payer's associated token accounts), `DlmmPairs`
   (Meteora DLMM `swap`, `swap2` and their exact-out forms, likewise),
   `TokenTransfers` (SPL Token and Token-2022 `Transfer` and
   `TransferChecked`) and `PhoenixOrders` (Phoenix v1 swaps, limit and
   post-only orders, and cancel-all, from the order packet's leading
   fields). A read decodes at most `PENDING_INTENTS_PER_READ_MAX` intents.
2. **Predictors** (`Predictor`) borrow a banked view (`Observed::Pools`
   today: a desk's pools, their observed states and mids, and its
   `trigger_bps`) and name the first intent that would move a market past
   the threshold. mtx's `AmmPredictor` quotes swaps in order with the
   venue's own quote math (`amm::State::advance` carries each swap's end
   price, tick and liquidity to the next) on copies of the states it
   touches, and leaves out a swap whose own slippage bound the quote
   breaks. The runtime drops a prediction that names a transaction it
   wasn't given or a size that isn't one.
3. **Wake filters** (`WakeFilter`) decide which intents step a strategy at
   once. A strategy opts in with `pending` in its `add`: the kinds that wake
   it and 1 to 16 accounts, which the runtime watches so the plugin keeps
   the transactions naming them. mtx's `DeclaredIntents` wakes on a declared
   kind touching a declared account; `pending.filter` chooses an operator's
   filter by label.

The strategies' loop waits on the ring's arrival notice beside its slot
updates. On a push it reads from its own cursor, keeps transactions of the
banked slot or later, decodes them once, and asks each opted-in, running
strategy's filter. A match steps the strategy immediately, at most
`PENDING_WAKES_PER_SLOT_MAX` (2) times a slot, never while its previous
step still runs, and never on a stale feed. The woken step's `Step.pending`
holds the intents that woke it (host-side only, never in the turn
protocol), and its event carries `woken`. Its banked schedule doesn't move,
though a banked step that lands while a woken one runs is skipped as any
overlapping step is.

A pool desk with `predict_from_deshred` asks the predictors on every step,
banked or woken, with what the feed brought since its previous step. The
first prediction becomes the step's trigger, with its signature and size
and `Trigger::predicted` set. An observed move wins over a predicted one.

**Predicted state never reaches risk admission, settlement, marks or
reference prices.** Decoders see bytes; predictors get a shared borrow of
observed state and advance private copies dropped when they return; the
only output is a trigger marked predicted and the intents themselves. The
wallet, the marks, the next step's reference prices and risk admission read
observed state only. A strategy sees the trigger's signature, side and size,
`predicted` from 0.5.0 on, and the intents themselves.

Operators register decoders, predictors and filters through `Extensions`
(`decoder`, `predictor`, `wake_filter`), at most 8, 4 and 4. An operator's
decoder or predictor is asked before mtx's, so it can replace a built-in;
the first decoder to claim a program owns it.

Families today: a pool desk can wake on `swap` or `liquidity_change` on its
pools and get the AMM predictor's trigger; an order-book maker or taker can
wake on `book_order` on a Phoenix market; an inventory or treasury strategy
can wake on `token_transfer` into or out of a token account it names. Their
woken steps carry the intents (`mtx:strategy@0.5.0`'s `market.pending`); only
a pool desk also gets a predicted trigger. Known gaps: swaps through an
aggregator, and transfers a program makes, are inner instructions, invisible
before replay; a transaction may still fail or its slot be skipped;
transactions of the step's own slot may already be in the observed read and
so count twice; the Raydium liquidity account positions come from the
program's published sources and are covered by synthetic tests, not yet by a
mainnet capture; there is no book or lending predictor, no oracle decoder,
and no decoder for Phoenix's multiple-order or reduce instructions (RFD
0007's open questions).

## Ownership and limitations

The [risk design](0004-mandate-and-authority.md) owns admission semantics.
[Shared contracts](0002-shared-trading-contracts.md) own venue-independent types.
Private operators own strategy selection, signals, allocations and deployment
evidence. MTX provides reusable setup, execution, controls and recovery.
Independent ledger files do not coordinate a shared payer across machines.

## Implementation map

| Stage | Source |
| --- | --- |
| SDK and component host | [`kit`](../../crates/kit/src/lib.rs) (the facade), [`kit-core`](../../crates/addons/kit/src/lib.rs), [`component`](../../crates/addons/kit/src/component.rs), [`host`](../../crates/runtime/src/host.rs) |
| SDK crates | [`phoenix`](../../crates/addons/phoenix/src/lib.rs), [`kamino`](../../crates/addons/kamino/src/lib.rs), [`pools`](../../crates/addons/pools/src/lib.rs), [`orca`](../../crates/addons/orca/src/lib.rs), [`raydium`](../../crates/addons/raydium/src/lib.rs), [`meteora`](../../crates/addons/meteora/src/lib.rs), [`pumpswap`](../../crates/addons/pumpswap/src/lib.rs), [`openbook`](../../crates/addons/openbook/src/lib.rs), [`pyth`](../../crates/addons/pyth/src/lib.rs), [`propamm`](../../crates/addons/propamm/src/lib.rs) |
| Strategy interface | [`decide`](../../crates/addons/kit/src/decide/mod.rs) (trait, `Driver`, `VenueUnits`), [`units`](../../crates/addons/kit/src/decide/units.rs), [`market`](../../crates/addons/kit/src/decide/market.rs), [`sheet`](../../crates/addons/kit/src/decide/sheet.rs) (`Place`, `Watched`), [`feeds`](../../crates/addons/kit/src/decide/feeds/mod.rs) and [`watch`](../../crates/addons/kit/src/decide/watch/mod.rs), [`edge`](../../crates/addons/kit/src/decide/edge.rs) and [`host`](../../crates/addons/kit/src/decide/host.rs) (conversion), [`proofs`](../../crates/addons/kit/src/decide/proofs.rs), [`PhoenixUnits`](../../crates/addons/phoenix/src/metadata.rs) |
| Live control and strategy hosting | [`control`](../../crates/core/src/control.rs), [`strategies`](../../crates/runtime/src/live/strategies.rs) |
| Committed definitions and apply | [`reconcile`](../../crates/core/src/reconcile.rs) (plan), [`apply`](../../crates/cli/src/apply.rs) (`mtx live apply`), `spec` in [`strategies`](../../crates/runtime/src/live/strategies.rs) |
| Blockhash lifetimes | [`blockhash`](../../crates/core/src/blockhash.rs) (rule, lifetime), [`live::blockhash`](../../crates/runtime/src/live/blockhash.rs) (ring), [`ChainClient::blockhash_for`](../../crates/addons/kit/src/solana/chain/client.rs), [`GuardedChain`](../../crates/runtime/src/live/risk/transport.rs), [`expiry`](../../crates/addons/kit/src/solana/chain/expiry.rs), [`expiry_watch`](../../crates/runtime/src/live/risk/expiry_watch.rs) |
| Pool reads on one bank | [`FreshReads`](../../crates/addons/kit/src/solana/chain/client.rs), [`pooldesk`](../../crates/runtime/src/live/pooldesk.rs) (`FreshComponentReads`), [`chain_reads`](../../crates/runtime/src/live/chain_reads.rs), [`cached_reads`](../../crates/runtime/src/live/cached_reads.rs), [`PoolSeat::reading`](../../crates/runtime/src/venue/amm.rs) |
| Same-slot reactive round trips | [`reactive`](../../crates/core/src/reactive.rs) (spec), [`live::reactive`](../../crates/runtime/src/live/reactive/mod.rs) (`sightings`, `discovery`, `cycle`, `desk`, `outcomes`, `reliability`) |
| Pending intents | [`pending`](../../crates/core/src/pending.rs) (types), [`live::pending`](../../crates/runtime/src/live/pending/mod.rs), [`amm`](../../crates/runtime/src/live/pending/amm.rs), [`deshred`](../../crates/runtime/src/live/deshred.rs), [guide](../../specs/reference/pending-intents.md) |
| Inclusion policies | [`inclusion`](../../crates/core/src/inclusion.rs) (candidate, market, plan, admission, default), [`live::inclusion`](../../crates/runtime/src/live/inclusion.rs) (trait, registry), [`bundle::plan`](../../crates/runtime/src/live/bundle.rs), outcomes in [`tpu`](../../crates/runtime/src/live/tpu.rs) |
| Operator extensions | [`extensions`](../../crates/runtime/src/live/extensions.rs), [`sources`](../../crates/runtime/src/live/sources.rs), [`routes`](../../crates/runtime/src/live/routes.rs), [`sender`](../../crates/runtime/src/live/sender.rs), [`export_plugin!`](../../crates/geyser/src/lib.rs), [example](../../crates/geyser/examples/operator.rs) |
| Durable risk and receipt storage | [`risk`](../../crates/runtime/src/live/risk/mod.rs), [`store`](../../crates/runtime/src/live/risk/store.rs) |
| Inventory transitions | [`inventory_cycle`](../../crates/core/src/inventory_cycle/mod.rs) |
| Exact setup/recovery interfaces | [Execution contracts](../../specs/contracts/live-execution.md) |
- Results in the settlement asset: [`results.rs`](../../crates/core/src/results.rs) computes them, the risk authority's [`execution.rs`](../../crates/runtime/src/live/risk/execution.rs) serves them from its records (`Authority::results`), and [`strategies.rs`](../../crates/runtime/src/live/strategies.rs) puts them in `status` and holds a pool strategy to its drawdown limit on them.

## Verification

Strategy interface: `cargo test -p mtx-addon-kit --lib decide` covers a
struct-as-state strategy run through the driver (the tutorial's dip buyer,
the state kept between steps, a watch that can't be read skipping the step),
each line cut to its venue's cap and reduce-only lines to flat, a refused
line leaving the intents as they were and logged, targets paced, sliced, banded and held to their tape
share, atomic groups landing whole or not at all, bounded raw transactions,
the host's market and orders crossing the edge (venues, requests for quotes,
caps from the mandate), conversions rounding toward the mandate, feeds
read through a bounded, cached reader with each failure named, and each
protocol watch (`cargo test -p mtx-addon-pools`, `-p mtx-addon-kamino`,
`-p mtx-addon-phoenix --all-features`) against `FakeHost` with the kit's
mainnet fixtures, matching each program's own quote or decoder. `cargo kani -p mtx-addon-kit
--no-default-features` states the `Intents` cap, reduce-only and target
promises over every market and any three lines, and the fractions'
rounding; RFD 0009 records which finish and in how long.

Test component traps and resource limits; composed holds and refused resumes;
setup rejection; timeout followed by finalized success; duplicate/conflicting
receipts; and restart with interrupted or corrupted state. Run `just risk-check`
for shared policy and runtime checks. `just risk-validator-check` requires the
local validator setup. `just geyser-parity` compares the plugin and grader on
local snapshots; it does not establish a private operator's deployment readiness.
Extension tests cover the flags' plan reproducing the old roles, plan bounds and
unknown routes, hedges claiming attempts, fallback and refusal, an operator
sender replacing the default only when chosen, undeclared and account-bearing
sources, first-shred attribution, a runtime stopping with a source still
running, and the example plugin's export and load
(`cargo test -p mtx-geyser --features operator-example --example operator`).
Pending-intent tests cover decoding as the kit encodes each swap, registry
bounds and decoder precedence, dropped predictions that break the contract,
the AMM predictor leaving observed state as it was, a predicting desk's
wallet and marks matching a desk that doesn't predict, and wakes reaching
only declared, running strategies, at most twice a slot, with the banked
schedule unchanged ([guide](../../specs/reference/pending-intents.md#verify)).
Pool-read tests (`cargo test -p mtx-kit --all-features --lib fresh_read`,
`cargo test -p mtx-runtime --all-features --lib -- pooldesk a_reading_seat`)
check that fresh reads ask for `processed` at the floor and raise it, retry a
node behind the floor a bounded number of times and then fail, refuse an
answer from an older bank, leave other commitments alone, and that a reading
seat quotes on its reads rather than on the chain its sends go through.
Bundle tests (`cargo test -p mtx-runtime --features live --lib -- bundle tip
forced_route jito_bundle harmonic priority`) derive the tip accounts from the
tip-payment program, give a Jito leader a tipped bundle only, a BAM leader one
only with a block-engine key, an opted-in
Harmonic leader a priority-fee bundle with no transfer and a raised exit
threshold, BAM and every other or unknown leader no tip (skip or plain), prefer
the newest slot's leader, price a priority tip over the simulated limit within
its cap, reserve and settle it as fee on success and failure, cap a bundle's
attempts and refuse a repeat or a desk's seventh bundle in a minute, refuse a tip that breaks the profit floor, size it on
the quoted surplus above the floor, raise the exit's threshold by its cost on
both swap programs (never lower it, never past the quote, never tip without
the raise), keep every
attempt of a forced route off hedges and retries, refuse `jito_bundle` in a
plan, and reserve a tip with its fee, consume it only on success, refuse a
receipt whose native movement disagrees, and release it on expiry. They don't
show that a bundle lands on mainnet or pays for itself. The expiry watch's
tests (`cargo test -p mtx-runtime --features live --lib risk::tests`) release a
never-landed reservation only after its blockhash expired and the proof's age
is reached, never hold the authority, leave a landed or out-of-reach
transaction pending, retry a failed proof from the same end while finalized
slots race ahead, end a late watch's proof near the expiry, leave five
failed tries to an operator, and release a reservation with a recorded last
valid height as soon as the history endpoint finalizes that height.
Blockhash lifetime tests: `cargo test -p mtx-core --lib blockhash` (the
processing rule and each lifetime's target height for 2, 5 and 150 blocks),
`cargo test -p mtx-kit --all-features expiry` (a proof ending exactly at the
last valid height proves absence, one block short doesn't), `cargo test -p
mtx-runtime --all-features --lib -- live::blockhash a_lifetime_signs
a_send_is_not_broadcast` (ring selection, rooted only, younger never older on a
gap, admission of a ring blockhash with its recorded expiry, the sender
stopping past it), and `cargo test -p mtx-grader --test blockhash_lifetime` (on
a surfnet, a near-expiry blockhash lands in time and is refused as
`BlockhashNotFound` after; a surfnet keeps 150 blockhashes, one fewer than
Agave accepts, so this checks expiry, not Agave's exact boundary).
- `cargo test -p mtx-core results`: a setup swap counts as capital, a round trip's fee and tip in SOL, a reverted send as a failure cost, a lost bundle at no cost, leftover apart from trading, and drawdown on `net`.
- `cargo test -p mtx-runtime --features live --lib a_funding_reservation`: a funding reservation keeps its role across a reopened journal; `-- settlement`: a pool strategy's drawdown in USD, and where its settlement asset comes from.

## Trade-offs and evolution

Conservative unresolved accounting can reduce throughput. We accept that cost
to avoid authorizing duplicate exposure. Extend the existing lifecycle and
capability evidence when adding a venue or recovery mode; do not add a second
state or accounting engine in an application. Update this document when the
flow changes, and keep exact wire fields in the linked contracts.
