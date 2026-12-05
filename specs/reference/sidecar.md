# Driving the live runtime from a sidecar

The live runtime (`docs/adr/0003-strategy-lifecycle.md`) runs inside a
validator, as a geyser plugin. Whatever decides *which* strategies it runs
lives beside it, in a process of its own: a person with `mtx live`, or a
sidecar such as the harness that runs it on its own (luthor, a separate,
private repository). This page is what a sidecar can rely on. Everything
here is on the node; a sidecar runs on the same machine.

| | What | Where |
| --- | --- | --- |
| **Commands** | add, upgrade, pause, resume, mandate, remove, kill, status: one JSON line each way, as many commands as a connection likes, refusals with a code | the control socket, `control.socket`; `mtx_core::control` |
| **Events** | everything that happens, pushed as it happens: a hello, then slots, steps, paper fills and markouts, trades, pauses, commands | the event socket, `control.events`; `mtx_core::events` |
| **Journals** | each strategy's steps, shadow sends and paper fills, in full | `<control.logs>/<name>.{steps,shadow,fills}.jsonl`; `crates/runtime/src/live/journal.rs` |
| **Telemetry** | logs, traces and metrics | OTLP to `telemetry.otlp_endpoint`, a JSON log at `telemetry.log`; `ops/grafana` |

A sidecar depends on `mtx-core` (a git dependency on this repository),
which holds both protocols and a blocking client for each:
`mtx_core::control::Client` (one connection kept for every command;
`request` for a one-off) and `mtx_core::events::subscribe`. It holds no
Solana code and no runtime. `crates/core/tests/contract.rs` fixes every
line of both protocols as it goes over the wire.

Both sockets speak one protocol version, `mtx_core::events::PROTOCOL`
(2), told in the event stream's hello.

## Turning it on

In the plugin's configuration, beside `control.socket`:

```json
"control": {
  "socket": "/home/sol/mtx/control.sock",
  "events": "/home/sol/mtx/events.sock",
  "state": "/home/sol/mtx/strategies.json",
  "rpc_url": "http://127.0.0.1:8899",
  "logs": "/home/sol/mtx/logs"
}
```

Without `events`, there is no event socket.

### Transaction delivery trace

`delivery` events correlate by strategy and transaction signature. `trace.stage`
is `prepared`, `attempt_started`, `attempt_finished`, or `observation_summary`.
Preparation includes the exact signed packet as base64, recent blockhash,
explicit compute budget settings, leader fanout and whether an identity was
configured. A configured identity does not prove that it has stake.

Each attempt records its route, local feed slot, result and elapsed time.
Acceptance means the TPU queue or RPC accepted the packet, not that a leader
executed it. Cancellation can leave a started attempt without a finished event.
The summary distinguishes missing receipts from RPC errors and timeouts.
An invalid blockhash does not establish that the transaction never executed.
Existing `fate` and durable execution records remain the outcome authorities.

Emitting a trace adds no RPC calls. Background leader discovery is separate. A packet is bounded to 1,232 bytes and delivery to
sixteen attempts. Initial queue refusal can add one RPC fallback within attempt
one. Poll counters are summarized, not emitted on every poll. Signed packets and
trace data belong in protected operator logs. The runtime also writes the trace
to structured telemetry when no sidecar is connected. Socket delivery remains
bounded and lossy; consumers must display collection gaps rather than claim a
complete audit from an incomplete stream.

Beside them, what the runtime's speed depends on:

- `workers` (4): the threads strategies step on, at once across
  strategies; `cores` (none): cores to pin them to, away from the
  validator's busiest.
- `references` (none): exchanges' public prices, each shown to every
  strategy as a read-only venue in `market.venues` (`live::reference`):
  `[{"source": "coinbase", "pair": "SOL-USD"}]`. Sources: `coinbase`
  (Coinbase Exchange's public ticker) and `binance` (its `bookTicker`;
  its terms restrict some locations, the United States among them). Each
  quote received is journaled to `<logs>/reference-<source>-<pair>.jsonl`.
  No account, nothing sent but the subscription.
- `watch` (none): markets watched without trading them, for a sidecar
  that surveys every market (`live::watching`):
  `{"exchange": "/home/sol/mtx/exchange.json", "symbols": [], "every_slots": 25}`.
  No symbols watches every market that trades now. Each market's accounts
  join the cache; a few are read each slot after the steps, so each is
  read once in `every_slots` (at least 5) and told as a `quote`, with its
  trades as `trade` events. `mtx_kit::venue::PhoenixVenue::markets` lists
  them as `mtx_core::market::MarketInfo` (tick, lot, fees). `touch` (none)
  names up to 8 of the watched markets read every slot as well, say
  `"touch": ["ANT", "NVDA", "SOL", "SPCX"]`: each is told as a `touch` in
  every slot its index or touch changed.
- `pools` (none): pools watched without trading them, for a sidecar that
  looks for arbitrage across them (`live::pools`):
  `{"pools": ["orca:amm:Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE"], "every_slots": 150, "rungs_bps": [2, 5, 10, 20, 40, 80, 160, 320, 640]}`.
  Orca Whirlpools and Raydium CLMM pools, 64 at most. A pool's account
  joins the cache with the accounts a quote needs (tick arrays, oracle,
  config, bitmap extension); the tick arrays a new price needs are read
  once from the node. After the steps, each pool a write changed since
  its last read, and each pool once in `every_slots` (at least 25), is
  quoted with the kit's exact quotes and told as a `pool`. A rung is the
  exact swap that moves the price by that many bps; a side's ladder ends
  where the pool can't fill a rung. The quotes use the host's clock.
- `rpc_scans` (false): whether the node has an account index. Without
  one, a strategy's own read that lists accounts by owner
  (`getProgramAccounts`, `getTokenAccountsByOwner`) makes the node read
  every account, an hour on mtx-alpha: such a read is refused, and the
  strategy is told why. Every other read of a strategy's ends within its
  step's deadline, answered or not.
- `lending` (none): lending obligations watched without touching them,
  for a sidecar that looks for liquidations (`live::lending`):
  `{"market": "7u3HeHxYDLhnCoErrtycNokbQYbWGzLs6JSDqGAv5PfF", "obligations": "/home/sol/mtx/obligations.json", "obligations_max": 2048, "every_slots": 1500}`.
  The file names the obligations; `ops/agave/scan-obligations.py` writes
  it from one scan of the node (minutes on a node with no account index),
  the least healthy first. Each joins the cache with the reserves it
  names. After the steps, a reserve whose price changed is told as a
  `reserve`, and an obligation a write changed, or whose turn it is (all
  of them once in `every_slots`, at least 150), as an `obligation`.
  4,096 obligations and 128 reserves at most.
- `tpu.preflight` (false): a live strategy over the TPU sends without
  waiting for its order to land (its `fate` comes on the event stream),
  and without the node's simulation first unless this is on: a round trip
  on every order, against the fee of a transaction that fails on chain.
- The blockhash every transaction is signed on is the one the plugin last
  saw produced, and a strategy's component is compiled once and kept in
  wasmtime's code cache, so a restart or a new mandate doesn't compile it
  again. Both sockets are files the
validator's user owns: a sidecar runs as that user, or in its group.

## The event stream

Connect to the event socket and read lines. Each is a `Line`: `at_us`
(microseconds, the runtime's clock, as the line was handed to the socket:
on the same host, a sidecar reads its own delay off it) and an `event`.

1. **`hello`** first: the protocol (`mtx_core::events::PROTOCOL`), the feed
   and every strategy's status, as `mtx live status` has them. A sidecar
   starts from it and never needs to poll. It refuses a protocol it
   doesn't know.
2. Then, as they happen:

| Event | When | Carries |
| --- | --- | --- |
| `slot` | the runtime stepped on a bank slot (about 2.5 a second) | slot, slots behind the chain, feed events dropped |
| `step` | a strategy's step ended | strategy, slot, step number, orders sent, position, PnL, drawdown, still running, and its `timings` (below) |
| `step_skipped` | a step came while the strategy's last still ran | strategy, slot |
| `stopped` | a strategy can't step again: it trapped, or ran out of fuel or time | strategy, why |
| `state` | a strategy's state changed, whoever changed it (a command, the kill switch, the enforcer, a trap) | strategy, its state as `status` tells it (below), `since_ms` |
| `fate` | what became of a transaction a live strategy sent without waiting (over the TPU) | strategy, signature, landed, slot, the chain's error, microseconds from the send |
| `paper_fill` | a shadow strategy's order filled on paper | model (`through`, `touch`), side, price, size, maker or taker, edge at the mid, paper position |
| `markout` | a paper fill, 3, 25 and 150 slots on | model, fill slot, horizon, bps (positive: the market went its way) |
| `trade` | a trade on a market a strategy runs on, as the validator ran it | symbol, slot, taker's side, price, size |
| `paused` | the enforcer paused a strategy | strategy, `mandate` or `feed`, why |
| `command` | a command that changes something was done or refused | the command (an enum), and the refusal (`code`, `error`) if it was |
| `lagged` | this connection fell behind and lost events | how many: read `status` again |
| `quote` | a watched market was read (`control.watch`) | symbol, slot, best bid and ask (null on an empty side), mark |
| `touch` | a market read every slot (`control.watch.touch`) changed its index or touch | symbol, slot, index (Hawkeye's, what the perp re-centres on), mark, best bid and ask and the base units at each (null on an empty side) |
| `obligation` | a watched obligation was written, or it is its turn (`control.lending`) | venue, address, market, slot, the slot of the write read, the slot the program last refreshed it in, its debt at the borrow factors and its liquidation limit in dollars, and its deposits and borrows (mint, whole tokens, value at that refresh) |
| `reserve` | a watched obligation's reserve changed price | venue, address, market, mint, slot, the slot of the write read, dollars a whole token, the collateral's least liquidation bonus in bps |
| `pool` | a watched pool was read (`control.pools`): a write changed it, or it is due again | venue, address, slot, the slot of the write read, both mints, mid, fee in bps, liquidity, a ladder of exact swaps each way (bps moved, whole tokens in and out), microseconds the read took |

**It never slows the runtime.** An event is serialized once, only when
someone listens, into a queue of 8192; each connection has its own writer
thread. A reader that falls behind loses the oldest events and gets a
`lagged` line saying how many; one that stops reading for two seconds is
disconnected. At most 16 connections at once.

**Numbers and enums.** The only text is a reason or an error the runtime
wrote itself. Nothing a stranger can put on the chain (a memo, a token's
name) reaches a sidecar through an event.

**A step's timings**, each stage in microseconds on the runtime's
monotonic clock, from the validator's notice that the node has the slot's
bank to the step's last send:

| Stage | From, to |
| --- | --- |
| `feed_us` | the plugin's callback to the runtime's feed applying the slot |
| `wake_us` | the feed to the strategies' loop starting the step |
| `settle_us` | waiting for the feed to apply the writes before the slot |
| `read_us` | reading the strategy's market from the account cache |
| `call_us` | the strategy's `step`, in its wasm sandbox |
| `send_us` | planning, checking against the mandate, signing and sending its orders |
| `total_us` | the plugin's callback to the last send |

Measured on mainnet (mtx-alpha, Phoenix SOL, two shadow strategies), as
`mtx live latency` prints it:

| | p50 | p90 |
| --- | --- | --- |
| total, the slot's bank to the step's last send | 526 µs | 723 µs |
| feed | 5 µs | 7 µs |
| read (the cache's lock: 5 µs) | 292 µs | 340 µs |
| call | 81 µs | 96 µs |
| send (no orders / orders) | 6 µs | 198 µs |
| an event, runtime to sidecar | 23 µs | 61 µs |
| a command round trip, kept connection | 20 µs | 23 µs |
| a command round trip, one connection each | 145 µs | 201 µs |
| a component's load, from the code cache | 1–2 ms | |

`mtx live --socket … watch --events /home/sol/mtx/events.sock` prints the
stream for a person (`--json` for the lines as sent), and `mtx live
--socket … latency --events … --seconds 60` measures it, stage by stage,
with command round trips.

## Acting

A sidecar acts through the control socket, exactly as `mtx live` does,
and keeps its connection: commands on it are answered in order, in tens
of microseconds. Every command it sends shows up on the event stream as a
`command` event, for itself and for anyone else watching, so a person
acting by hand and a sidecar acting on its own see each other.

A refusal is `{"reply":"error","code":…,"error":…}`: a program branches on
the code, a person reads the error. A code a newer runtime adds reads as
`failed`.

| Code | Why |
| --- | --- |
| `not_a_command` | the line isn't a command this runtime reads |
| `unknown_strategy` | no strategy has that name |
| `exists` | a strategy already has that name |
| `too_many` | the runtime runs as many strategies as it may (32) |
| `invalid` | a mandate that doesn't validate or doesn't allow the market, a step of no slots |
| `unreadable` | a file it names (component, keypair, exchange) can't be read |
| `start_failed` | its accounts couldn't be read from the node, or its component didn't start |
| `orders_not_cancelled` | some of its resting orders couldn't be cancelled |
| `held` | a `resume` left it paused: the enforcer still holds it, or it is stopped. What could be lifted was |
| `not_persisted` | done, but the desired state couldn't be written: a restart won't remember it |
| `stopped` | the runtime's strategies stopped (the plugin is unloading) |
| `failed` | anything else; the error says what |

- A command is applied at the strategy's next step boundary.
- A strategy's state (`docs/adr/0004-mandate-and-authority.md`) is one of
  `starting` (kept, waiting for the node after a restart), `running`,
  `paused` and `stopped`, with `since_ms`. A paused one says who holds it:
  `"holds": ["operator", "kill", "feed", "mandate"]`, any of them, and
  `why` is the gravest one's reason. A stopped one says its `cause`:
  `start`, `changed` or `trap`.
- `pause` and an `add` without `run` are the `operator`'s hold; `kill` is
  the `kill` hold, on every strategy, each one held before any order is
  cancelled. The enforcer holds for a stale `feed` and for a broken
  `mandate`. Holds add up, and each is lifted by what cures it: `resume`
  lifts `operator` and `kill`, lifts `feed` if the feed is fresh, and
  lifts `mandate` only if what was observed under the mandate no longer
  breaks it. A drawdown never un-happens, so in practice a breach is
  lifted by `mandate` (a new one audits from there on). A `resume` that
  leaves a strategy held is refused with `held`.
- A command with no `name` (`pause`, `resume`, `kill`) is done to every
  strategy, whatever one of them answers: the refusal names the ones it
  failed on.
- The desired state keeps the holds: after a restart a strategy comes back
  under the same ones, except the stale feed's.
- `add` names a component and a keypair by path on the node: a sidecar
  puts both there first. The runtime refuses a component whose SHA-256
  changed since it was added.
- `add` with `pools` hosts a strategy on pools rather than on a perp: the
  bench's atomic arbitrage bots (`mtx:strategy@0.3.0`), in a shadow run
  only (`live::pooldesk`):
  `"pools": {"venues": ["orca:amm:<address>", "raydium:amm:<address>"], "paper_base": 100.0, "trigger_bps": 10.0}`,
  with `symbol` what it counts in (`SOL`) and no `exchange`. Two to twelve
  pools, one of them SOL against USDC. Each step it is shown a wallet of
  `paper_base` on paper (a shadow key holds nothing, and a strategy sizes
  its routes on what it holds) and each pool's prices, read from the node;
  a pool that moved `trigger_bps` since its last step is the step's
  trigger, with its side and no size. Its atomic groups are built, signed
  and written to `<name>.shadow.jsonl`, and sent nowhere. Without `shadow`
  it is refused (`invalid`): nothing here sends a group to a block builder
  yet.
- `add` may name the `family` the strategy is a variant of (`book-maker`,
  64 bytes of text at most). The runtime only carries it: `status` gives
  it back with each strategy, beside `component`, its component's SHA-256.
  A sidecar groups the runtime's strategies into families by either: the
  name where it was given, the code where it wasn't.
- `upgrade` swaps a strategy's component for a new build, with no restart
  of anything else: it ends, and starts again on the new component under
  the same name, key and mandate, paused or running as it was. If the new
  one doesn't start, the old one starts again and the refusal is
  `start_failed`.
- The runtime itself is swapped without restarting the validator:
  `ops/agave/reload-plugin.sh` builds the plugin and has the validator
  reload it. Every socket connection is closed on the way: a sidecar
  connects again and reads `hello`.
- An answer can be lost (the sidecar dies mid-command). Read `status` and
  decide from what the runtime has; never resend blind. The desired state
  (`control.state`) is what the runtime restores after a restart.

## What a sidecar can't do

A sidecar does not receive the strategy's signing key or bypass transaction
admission. However, access to the control socket is trusted operator access: it
can configure deployments and invoke supported risk and lifecycle commands.
It is not a sandbox for an untrusted model. An untrusted decision worker needs
a separate authenticated broker and the bounded proposal gate. Mandate, fee and
inventory enforcement remain inside the runtime. See the
[supervision boundary](../../docs/adr/0004-mandate-and-authority.md).

## Shared fee admission

Live hosted sends require explicit `control.risk` configuration. The public
`mtx_core::risk::FeeRiskConfig` type lets an operator assemble budgets without
linking the runtime. `risk_status` reports cumulative fee accounting;
`risk_hold` controls a durable operator hold. See [contracts](../contracts/live-risk.md) for
wire shapes, limits and recovery, and [design](../../docs/README.md) for the trust boundary.

`just risk-check` runs deterministic accounting and transport failure tests,
including concurrent strategies, crash recovery, timeouts and receipt replay.
`just risk-validator-check` additionally starts an isolated local validator and
checks a real transfer, finalized fees, replay refusal and restart accounting.
Neither suite certifies pool strategies for live trading.

### Background leader discovery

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
