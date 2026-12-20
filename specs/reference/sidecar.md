# Driving the live runtime from a sidecar

The live runtime (`docs/adr/0003-strategy-lifecycle.md`) runs inside a
validator, as a geyser plugin. Whatever decides *which* strategies it runs
lives beside it, in a process of its own: a person with `mtx live`, or a
sidecar such as the harness that runs it on its own (luthor, a separate,
private repository). This page is what a sidecar can rely on. Everything
here is on the node; a sidecar runs on the same machine.

| | What | Where |
| --- | --- | --- |
| **Commands** | add, upgrade, pause, resume, mandate, remove, kill, status, spec: one JSON line each way, as many commands as a connection likes, refusals with a code | the control socket, `control.socket`; `mtx_core::control` |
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
  "socket": "/var/lib/mtx/control.sock",
  "events": "/var/lib/mtx/events.sock",
  "state": "/var/lib/mtx/strategies.json",
  "rpc_url": "http://127.0.0.1:8899",
  "logs": "/var/lib/mtx/logs"
}
```

Without `events`, there is no event socket.

### Transaction delivery trace

`delivery` events correlate by strategy and transaction signature. `trace.stage`
is `prepared`, `attempt_started`, `attempt_finished`, `observation_summary`, or
`rivals`.
Preparation includes the exact signed packet as base64, recent blockhash,
explicit compute budget settings (a v1 send's limit and `priority_fee_lamports`
from its config; a legacy or v0 send's limit and
`compute_unit_price_micro_lamports` from its ComputeBudget instructions),
leader fanout and whether an identity was configured. A configured identity does not prove that it has stake.

Each attempt records its route, local feed slot, result and elapsed time.
Acceptance means the TPU queue or RPC accepted the packet, not that a leader
executed it. Cancellation can leave a started attempt without a finished event.
The summary distinguishes missing receipts from RPC errors and timeouts.
An invalid blockhash does not establish that the transaction never executed.
Existing `fate` and durable execution records remain the outcome authorities.

A send's `rivals` stage, once its fate is known, lists the successful
transactions that wrote any of its writable accounts (static writable keys
past the payer, and writable keys loaded from its lookup tables) from its
decision slot until it ran: each with slot, index in block, signature,
signer, fee, Jito tip, compute units, priority per consumed unit in
micro-lamports, the signer's lamport change with fees and tips added back,
and how many accounts it shared. `ours` is the send's own slot and index when
the host ran it. The host records at most 64 rivals per send (more are only
counted) and watches at most 32 sends. It's evidence, not a trading input:
a rival executed before the send was registered, a few milliseconds after its
broadcast, is missed, and a contended lock drops one.

Emitting a trace adds no RPC calls. Background leader discovery is separate. A packet is bounded to 4,096 bytes (v1; legacy and v0 to 1,232) and delivery to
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
- `desk_cores` (none): cores to run reactive desks on, each desk's
  trigger loop on a thread of its own pinned to one, round the list by
  strategy name; without it a desk runs on the strategies' threads. A
  strategy's status then reports its triggers' `trigger_timing`, each
  stage's p50/p90/p99 by source, and `hot_reads`: decisions whose pools
  and wallet accounts the cache answered at once, and the others by
  `reason` (`feed_behind`, `slot_moved`, `keys_over_limit`,
  `unassemblable`, `unwatched`, `not_held`, `written_past_processed`) and
  `role` (`pool`, `vault`, `oracle`, `tick_array`, `bin_array`, `clock`,
  `settlement_balance`, `token_account`, …).
- `references` (none): exchanges' public prices, each shown to every
  strategy as a read-only venue in `market.venues` (`live::reference`):
  `[{"source": "coinbase", "pair": "SOL-USD"}]`. Sources: `coinbase`
  (Coinbase Exchange's public ticker) and `binance` (its `bookTicker`;
  its terms restrict some locations, the United States among them). Each
  quote received is journaled to `<logs>/reference-<source>-<pair>.jsonl`.
  No account, nothing sent but the subscription.
- `watch` (none): markets watched without trading them, for a sidecar
  that surveys every market (`live::watching`):
  `{"exchange": "/var/lib/mtx/exchange.json", "symbols": [], "every_slots": 25}`.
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
  `{"market": "7u3HeHxYDLhnCoErrtycNokbQYbWGzLs6JSDqGAv5PfF", "obligations": "/var/lib/mtx/obligations.json", "obligations_max": 2048, "every_slots": 1500}`.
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
- `deshred` (none): `{"lookup_tables": false}` asks the validator for
  transactions as it rebuilds them from shreds, before replay. Those that
  touch a watched account go to a bounded ring strategies and desks read
  (`live::deshred`), with drops of their own: a flood never makes the
  account feed lossy. `lookup_tables` resolves v0 lookup tables (an
  accounts read on the host's shred path) so a pool reached through one is
  seen. The validator decides at its start whether any plugin wants these
  notifications: turning this on takes a validator restart, or
  `--geyser-plugin-always-enabled`, not only a plugin reload. Agave 4.1 and
  later; surfpool and older hosts never call it.
- `tpu.harmonic_bundle_url` (none): a Harmonic block engine's bundle
  endpoint (`https://<region>.be.harmonic.gg/api/v1/bundles`), the
  `harmonic_bundle` route. Each send goes as a one-transaction
  `sendBundle`; the builder drops it if it reverts, so a stale send costs
  nothing. Harmonic's bid is the transaction's priority fee: no transfer is
  added. HTTPS only. Harmonic forwards a bundle to all its regions, so name
  the closest one. The public tier is rate-limited per IP and never probed
  to keep warm. A plan that names the route gives it a `fallback`
  (Harmonic's Remote TPU is the leader's advertised TPU) so a refused
  bundle still goes out; `pools.bundle.harmonic` uses it alone.
- `tpu.jito_bundle_url` (none): a Jito block engine's bundle endpoint
  (`https://<region>.mainnet.block-engine.jito.wtf/api/v1/bundles`), the
  `jito_bundle` route. Only a pool desk's tipped round trips
  (`pools.bundle`) take it, and every attempt of theirs takes it alone; it
  can't be named in `tpu.routes`, since an untipped bundle loses every
  auction. HTTPS only. Never probed to keep warm.
- `tpu.jito_auth_uuid` (none): a whitelisted Jito block-engine access key (a
  UUID), sent with each `jito_bundle` request as `x-jito-auth`. Needs
  `tpu.jito_bundle_url`. With it, a BAM leader counts as taking Jito
  bundles: the block engine forwards bundles to BAM nodes only from a
  whitelisted key. Never logged.
- `tpu.priority.compute_unit_price_floor_micro_lamports` (0): the least
  the priority fee may be, per compute unit, still capped by
  `priority_fee_lamports_max`. The cap is applied against the compute
  limit simulation sets, not the plan's placeholder, so the floor is the
  bid a typical transaction pays. The sampled percentile alone underbids:
  each `getRecentPrioritizationFees` sample is a slot's lowest landed fee
  on the accounts, not what contested transactions pay.
- `tpu.routes` (none): the default delivery policy's roles, by route
  name (`tpu`, `rpc`, `independent_rpc`, `jito`, `harmonic_bundle`, or
  `operator:<label>` for a route an operator's build registered; not
  `jito_bundle`, which `pools.bundle` owns):
  `{"primary": "operator:relay", "fallback": "rpc", "hedges": ["tpu", "jito"], "retries": ["tpu"]}`.
  The fallback is tried once if the primary refuses; hedges race once the
  primary accepts (or at once if it refuses); each retry from attempt 2
  takes the next `retries` route, the last repeating. Without it, the
  `delivery` flags choose the roles as before. At most 4 hedges, and the
  first broadcast's routes fit in `delivery.attempts_max`.
  `by_ingress` gives other roles to leaders of one ingress kind (`native`,
  `jito`, `bam`, `harmonic`, from the leader's gossip client), chosen by
  the leader producing the newest slot as each attempt starts:
  `{"primary": "tpu", "retries": ["rpc"], "by_ingress": {"harmonic": {"primary": "harmonic_bundle"}}}`.
  A leader of another kind, an unknown client, or a slot the schedule
  doesn't place gets the top-level roles.
- `tpu.sender` (none): the label of an operator's delivery policy, in
  place of mtx's; the runtime refuses to start if no registered sender
  has it (`docs/adr/0003-strategy-lifecycle.md`, operator extensions).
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
| `step` | a strategy's step ended | strategy, slot, step number, orders sent, position, PnL, drawdown, still running, its `timings` and its `arrival` (below), and `woken` when a pending intent stepped it (absent otherwise) |
| `step_skipped` | a step came while the strategy's last still ran | strategy, slot |
| `stopped` | a strategy can't step again: it trapped, or ran out of fuel or time | strategy, why |
| `state` | a strategy's state changed, whoever changed it (a command, the kill switch, the enforcer, a trap) | strategy, its state as `status` tells it (below), `since_ms` |
| `fate` | what became of a transaction a live strategy sent without waiting (over the TPU) | strategy, signature, landed, slot, the chain's error, microseconds from the send |
| `delivery` | one stage of a live send's delivery: prepared, an attempt started or finished, first observed, the observation summary | strategy, signature, and the stage's `trace`; an attempt's `transport` is `tpu`, `rpc`, `independent_rpc`, `jito`, or `{"operator": n}` for the operator's route at index `n` (`docs/rfd/0006`) |
| `paper_fill` | a shadow strategy's order filled on paper | model (`through`, `touch`), side, price, size, maker or taker, edge at the mid, paper position |
| `markout` | a paper fill, 5, 48 and 285 slots on (about 1, 10 and 60 s) | model, fill slot, horizon, bps (positive: the market went its way) |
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

**A step's arrival** places its slot against the cluster. The timings
start at the node's bank; a same-slot strategy can be late before then,
while its leader's shreds arrive and the node replays them, or because
the cluster is already slots ahead. Times are microseconds on the same
clock. A stage the validator didn't report (an older validator without
shred notices, a recorded feed) is 0, as is the whole object from a
runtime that predates it.

| Field | Meaning |
| --- | --- |
| `shreds_us` | the slot's first shred to its last |
| `bank_us` | the slot's first shred to the node's first banked status of it |
| `reaction_us` | the slot's first shred to the step's last send |
| `deshred_us` | the slot's first shred to the first watched transaction rebuilt from its shreds (the deshred feed), before replay; 0 when the feed is off |
| `tip_slot` | the newest slot whose first shred had arrived as the step ended: the cluster's slot as this node sees it |
| `tip_lead_slots` | how many slots `tip_slot` is past the step's slot |
| `tip_age_us` | how long the tip slot's first shred had been in as the step ended |

A step with `tip_lead_slots` 0 acted while its slot's leader was still
producing. With a lead of 2 and a `tip_age_us` of 200 ms, its sends left
about two and a half slots behind the cluster. The runtime's log carries
the same numbers on each `a strategy stepped` line.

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

`mtx live --socket … watch --events /var/lib/mtx/events.sock` prints the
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
  trigger, with its side and no size. With `"predict_from_deshred": true`
  (default false) and the plugin's `deshred` feed on, a step with no such
  move may still have one: a direct `swap` or `swap_v2` on one of its
  Orca Whirlpool or Raydium CLMM pools, seen before replay, whose quote on
  the pool's observed state (and after the swaps before it, in order)
  moves the price `trigger_bps`, by mtx's predictor or an operator's
  ([pending intents](pending-intents.md)). That trigger carries the swap's signature
  and size and is marked predicted on the host; the wallet, the marks and
  admission stay on observed state. Swaps routed through another program
  are not seen. Every pool read in its steps (the desk's, the component's own
  `processed` account reads, and each seat's check and build of a swap) is
  at `processed` and never older than the newest slot one of them answered
  from (`minContextSlot`), so a route is checked on the bank it was chosen
  on or a newer one ([ADR 0003](../../docs/adr/0003-strategy-lifecycle.md#pool-reads-one-bank-per-step)).
  Its atomic groups are built, signed
  and written to `<name>.shadow.jsonl`, and sent nowhere. Without `shadow`
  it is refused (`invalid`): nothing here sends a group to a block builder
  yet.
- `pools.roundtrip.settlement_mint` and `intermediate_mint` (none): a
  round trip through another pair than USDC through WSOL. Both or neither;
  settlement is WSOL or USDC. The guard trades the pools that pair the two
  tokens, in either canonical order; one WSOL/USDC pool may ride along as
  the desk's SOL price reference and is never a leg. With WSOL settlement
  the fee converts exactly (lamports are its atoms), and the component's
  sizing is in lamports.
  Round-trip legs may run on Orca Whirlpool, Raydium CLMM, PumpSwap,
  Meteora DAMM v2 and Meteora DLMM pools of classic SPL tokens; the exit leg
  must enforce its full input (Raydium CLMM, PumpSwap's sell, DAMM v2
  exact-input mode, DLMM's exact-input `swap2`), so an Orca pool can only be
  an entry, and DLMM, which swaps exact input only, only an exit. A DAMM v2
  partial-fill swap and PumpSwap's exact-quote-in buy as an exit are refused.
- `pools.roundtrip.blockhash` and `pools.reactive.blockhash` (`latest`):
  which recent blockhash a round trip or a reactive cycle is signed on, and
  so how long it may land
  ([ADR 0003](../../docs/adr/0003-strategy-lifecycle.md#blockhash-lifetimes)):
  `{"kind": "latest"}`, about 150 blocks; `{"kind": "expires_within",
  "blocks": 2}`, landable only in the next 2 to 150 blocks after the newest
  the runtime has seen; or `{"kind": "expires_by", "block_height": N}`. A
  lifetime other than `latest` picks a rooted block from the runtime's
  ring of produced blocks (the plugin's block notifications), refuses the
  send when none fits rather than signing on the newest, and records the
  transaction's `last_valid_block_height`; the TPU sender stops broadcasting
  past it.
- `pools.reactive` (none), with a `roundtrip` profile settling in WSOL:
  discover pools pairing WSOL with long-tail tokens and send same-slot round
  trips through them (`docs/adr/0003-strategy-lifecycle.md`, *Same-slot
  reactive round trips*):
  `"reactive": {"venues": [], "tokens_max": 16, "pools_per_token_max": 4, "depth_probe_lamports": 100000000, "round_trip_loss_bps_max": 300, "idle_seconds_max": 3600, "bid_bps_of_surplus": 500, "bid_lamports_max": 200000, "sends_per_minute_max": 6, "candidates_per_slot_max": 32}`.
  `venues` names `pump`, `meteora` (DAMM v2), `meteora-dlmm`, `orca`,
  `raydium`, all five when empty. Bounds: `tokens_max` 1–256,
  `pools_per_token_max` 2–6, `depth_probe_lamports` at least 1,000,000,
  `round_trip_loss_bps_max` 1–10,000, `idle_seconds_max` up to a day,
  `bid_bps_of_surplus` up to 10,000, `sends_per_minute_max` 1–60,
  `bid_curve` (none) `{"threshold_lamports": 10000000, "bps_above": 3000}`:
  the surplus above the threshold is bid at `bps_above` (the base share to
  5,000) instead of the base share; threshold 1 to 1,000,000,000,
  `compute_budget_bps` (none: 10,000) 2,000–10,000: the share of each
  venue's round-trip compute budget a cycle requests, overhead aside, so its
  bid buys priority per unit it uses rather than per unit of the worst case,
  until a venue has learned what its swaps use (eight swaps that
  succeeded, in any cycle: then the most of the last 32 plus a quarter,
  within that budget), `estimate_compute` (false): also simulate each
  sent cycle again after its send, in process, so its swaps teach their
  venues even when it loses on chain (a runtime built with the
  `estimator` feature; refused otherwise),
  `bundle` (none, the `pools.bundle` shape below): send each cycle as a
  tipped, revert-protected bundle to the first leader in reach whose
  auction the delivery enters (`jito`: Jito, and BAM with a whitelisted
  block-engine key; `harmonic`: Harmonic), each auction tipping by its own
  policy, paid only if it lands; `otherwise` says what a cycle does when no
  such leader is in reach (`skip`, `plain`, `{"priority": <policy>}`). A
  cycle's `rivals` tip aims at the strongest bid of the transactions that
  wrote its pools ahead of the desk's recent sends (within two slots of
  each send's decision, over the last 9,000 slots); a priority tip buys
  that bid's price per compute unit at the cycle's own compute limit.
  WSOL settlement only,
  `candidates_per_slot_max` 1–256. `unmodelled_triggers`
  (`ignore_disjoint`): what to do with a trigger whose transaction also
  calls a program no decoder models. `ignore_disjoint` acts on it, applying
  only its decoded swaps, when those other instructions can't change a
  watched pool (they name none of its state accounts, the pool and its
  vaults, or name them without the program owning that pool, so they only
  read them) and all their accounts are resolved; `refuse` refuses every such trigger; `ignore_all`
  ignores them even when they name a watched pool (unsafe, for
  experiments; `accept` is read as `ignore_all`). Turn on
  `deshred.lookup_tables` so instructions that use address lookup tables
  can be judged; without it they are refused. `trigger_reliability`
  (`{"success_bps_min": 5000, "prior_success_bps": 5000}`, each 1–10,000):
  triggers of a kind (their transaction's set of programs) whose landing
  rate, learned from the outcomes the host reports, is under
  `success_bps_min` are refused, and a cycle is sent only while its
  expected value at that rate is positive. Needs the plugin's `deshred`
  feed. Discovery watches SPL Token mints and Token-2022 mints carrying
  only metadata-type extensions or a transfer fee, with no freeze
  authority; a transfer-fee mint only on Meteora DAMM v2 and DLMM pools,
  which quote the fee. A cycle may open on any venue: with an exact output
  where the venue buys one, otherwise (DLMM, or DAMM v2 on a transfer-fee
  mint) with an exact WSOL input. `evidence_only` (false): decide and log every candidate and send none;
  the desk then also evaluates while its strategy is paused, and the whole
  strategy sends nothing: its component's orders are refused before
  signing ("evidence only: the strategy sends nothing"), so it can run to
  collect evidence with no risk admission at all. `bridges` (none, at most 2): pools
  pairing WSOL with a bridge token, such as `"orca:amm:<SOL/USDC pool>"`;
  a watched token's pools paired with a bridge token then join three-pool
  cycles, WSOL → token → bridge → WSOL and the reverse, every hop an exact
  input with a minimum output per hop. The desk sends v1 transactions (up
  to 4,096 bytes and 64 accounts); one v1 can't hold is compiled as v0
  against `pools.roundtrip.lookup_tables`, and refused if it still doesn't
  fit. Its
  sends skip simulation. For an exact-output entry the maximum input is its
  quote plus half the margin over fee, bid and floor, and the exit's
  minimum return keeps the floor above that, so the chain refuses a cycle
  that would lose; an exact-input entry pays exactly its input and the
  exit's minimum return is that input plus fee, bid and floor. Every hop
  before the last accepts up to 5% under its quote, as much as leaves the
  last hop half the margin over the floor, and the next hop sells that
  minimum, so a small trade ahead of the cycle doesn't fail it. The token account a cycle opens is closed
  in the same transaction only after an exact-output entry of a fee-free
  mint. Each
  decision logs a `reactive cycle` event, with `entry_mode`, `landing_bps`,
  `legs_applied`, `ignored_programs`, `input_max` and
  `ahead_applied` (earlier swaps in the trigger's slot applied first).
  `scan` (none): `{"evidence_only": true, "pending": true, "tokens_per_slot_max": 16}`
  also re-prices a watched token's cycles each time the bank writes one of
  its pools, on the bank's state, and logs a `scan opportunity` event per
  profitable cycle with `age_slots` (how long cycles through that token
  have kept paying) and a `scan desk minute` tally: writes scanned, cycles
  found and persistent, pairs `priced` when none paid, and the best
  margin a 0.01 SOL round trip reached then (`best_margin_bps`, with its
  token), so a quiet scan still shows how close it came. `evidence_only` never
  sends; `pending` (true) keeps the pending-swap reaction running beside
  it. `tokens_per_slot_max` 1–32. `send_after_slots` (0, at most 30) sends
  a cycle only once it has paid for that many slots in a row; a refused
  one logs `not sent: paid N slots, sends after M`.
  `prop_probe` (none), evidence only: `{"router_url": "https://…/swap/v1",
  "prop_venues": ["HumidiFi", "SolFi V2", "Tessera V", "ZeroFi"],
  "curve_venues": ["Whirlpool", "Raydium CLMM", "Meteora DLMM"], "tokens":
  ["<mint>"], "watched_tokens_max": 2, "input_lamports": 50000000,
  "every_ms": 60000}`. Each pass, for each probed token, a direct prop-AMM
  leg and a direct curve-AMM leg (the router's `dexes` labels) are compiled
  into one transaction and simulated at the node's bank, both ways; the
  settlement account's change is logged as a `prop probe` event
  (`profit_lamports`, `profit_bps`, the venues, `context_slot`) and a
  `prop probe pass` tally with refusal reasons. Never signed or sent.
  `router_url` https only; 1–12 venues each; up to 4 pinned and 4 watched
  tokens; `input_lamports` up to 1 SOL; `every_ms` at least 10,000.
- `pools.bundle` (none), with a `roundtrip` profile: send each round trip
  as a tipped, revert-protected bundle, where a leader takes one, each
  auction it enters with its own tip policy:
  `"bundle": {"jito": <policy>, "harmonic": <policy>, "otherwise": "skip"}`,
  a policy being
  `{"strategy": <strategy>, "lamports_min": 1000, "lamports_max": 200000, "profit_bps_max": 9000, "past_cap": "skip"}`.
  `jito` and `harmonic` are each optional: an auction without a policy is
  not entered. A policy's `strategy` (`mtx_core::tip`) is one of
  `{"kind": "static", "lamports": n}`;
  `{"kind": "share_of_profit", "bps": n}`;
  `{"kind": "tip_floor", "percentile": "p25"|"p50"|"p75"|"p95"|"p99"|"ema50", "outbid_bps": n}`
  (Jito only: the percentile of Jito's landed tips, read every 15 s from
  `tpu.jito_tip_floor_url`, such as
  `https://bundles.jito.wtf/api/v1/bundles/tip_floor`, and refused while
  none was read in the last minute); or
  `{"kind": "rivals", "outbid_bps": n, "unseen_bps": n}` (the strongest
  recent rival on the same pools, outbid; `unseen_bps` of the profit
  where none was seen; a round trip records no rivals, so it always tips
  its unseen share). Whatever the aim, a tip is at most `profit_bps_max`
  of the profit above the floor and `lamports_max`: an aim past that is
  paid at the cap with `"past_cap": "cap"`, and skips the candidate with
  `"skip"` (the default). `lamports_min` is at least 1,000 for Jito;
  `outbid_bps` at most 10,000. Needs `tpu.jito_bundle_url` and
  `tpu.priority`, and `tpu.harmonic_bundle_url` with a `harmonic` policy;
  the strategy is refused without them. `inclusion` (none: mtx's own,
  `default`) names the inclusion policy that plans each send, by the label
  an operator's plugin registered it under
  ([ADR 0003](../../docs/adr/0003-strategy-lifecycle.md#inclusion-policies));
  an unknown label refuses the strategy. Whatever it plans is held to this
  delivery: only auctions with a policy here (and `otherwise` for plain and
  priority sends), only a tip within that policy's `lamports_min`,
  `lamports_max` and `profit_bps_max`, and never one that breaks the profit
  floor; a plan outside them skips the send. mtx's own policy reads the
  leaders the tracker expects for the newest slot and then the next, before
  signing; the first whose engine takes a bundle decides it:
  - a `jito` leader: a system transfer to one of Jito's eight tip accounts
    is the transaction's last instruction, and it goes over `jito_bundle`
    alone;
  - a `harmonic` leader, with a `harmonic` policy: no transfer; the tip is
    paid as priority fee (the price is raised over the simulated compute
    limit to pay it), and it goes over `harmonic_bundle` alone.

  A `bam` leader takes a Jito bundle only with `tpu.jito_auth_uuid` set:
  the block engine forwards bundles to BAM nodes only from a whitelisted
  key. Without it, it takes none. Either way the bundle lands whole or not at all, so a lost race
  costs nothing, and only a bundle that lands pays its tip. The profit a
  tip is sized against is what the quoted return clears above the input
  ceiling, the fee cost and `profit_atoms_min`, converted at
  `priority.native_price_settlement_units_max`; tips are at most
  10,000,000 lamports.
  `blockhash` (none: the strategy's own) is the blockhash lifetime a
  bundled cycle is signed on, in the strategy `blockhash` shape, e.g.
  `{"kind": "expires_within", "blocks": 20}`. A block engine refuses a
  bundle whose blockhash expires before the next leader that takes it,
  often several slots away, and a late bundle that reverts costs nothing,
  so a bundle can live longer than a plain send; plain and priority sends
  keep the strategy's.
  The exit swap's minimum return is raised by the tip's cost before
  signing, so the bundle lands only if the trade clears its floor and the
  tip; a candidate whose quote can't cover that is refused. A bundle is
  sent at most three times, the same swaps at most once in two seconds,
  and at most six bundles a minute per strategy; a refusal there reserves
  nothing. With no leader whose engine takes a bundle (a native or unknown
  client, BAM without a block-engine key, Harmonic without a `harmonic`
  policy, or a slot the schedule doesn't place), no bundle is built:
  `"otherwise": "skip"` (the default) doesn't send, `"plain"` sends it
  untipped over the usual routes, and `{"priority": <policy>}` sends it
  over the usual routes with a tip by that policy paid as priority fee and
  the exit's minimum return raised by it, so a lost race reverts and still
  pays the tip (decision `priority`). Risk admission reserves a Jito tip with the fee, against the
  same budgets and `transaction_fee_lamports_max`, and settlement consumes
  it only when the transaction succeeded; a Harmonic tip is part of the
  fee, reserved and settled as one. Each decision is logged (`bundle
  delivery decision`: `bundle`, `harmonic_bundle`, `plain`, `priority` or
  `refused` with its `refusal`, the planning `policy`, both leaders'
  ingress, the tip, and the `quoted_surplus_units` and
  `guaranteed_surplus_units`), each
  tipped send's tip over its simulated compute limit (`bundle tip per
  compute unit`: `tip_lamports`, `compute_unit_limit`,
  `tip_lamports_per_cu`), and
  each landed send's lateness (`a send's landing`: `decided_slot`,
  `landed_slot`, `slots_late`, `landing_ingress`).
- `add` may name the `family` the strategy is a variant of (`book-maker`,
  64 bytes of text at most). The runtime only carries it: `status` gives
  it back with each strategy, beside `component`, its component's SHA-256.
  A sidecar groups the runtime's strategies into families by either: the
  name where it was given, the code where it wasn't.
- `add` may declare the `pending` intents that step it at once, outside
  its schedule (`docs/rfd/0007`, [pending intents](pending-intents.md)):
  `"pending": {"wake_on": ["swap", "book_order"], "accounts": ["<address>"]}`,
  with kinds from `swap`, `book_order`, `oracle_update`, `liquidity_change`
  and `token_transfer`, each named once, and 1 to 16 accounts in base58,
  which the runtime watches. With the plugin's `deshred` feed on, an intent
  of a declared kind that touches a declared account, in a transaction
  seen before replay of the step's slot or later, steps the strategy at
  once: at most twice a slot, never while a step of it still runs, and on
  a feed that is current. Its banked schedule doesn't move. `filter`
  (optional) names an operator's wake filter by its label in place of
  mtx's. The step event says `"woken": true`. A woken step on a pool desk
  that predicts (`predict_from_deshred`) carries the predicted trigger;
  on any other strategy it carries no trigger. A component built on
  `mtx:strategy@0.5.0` gets the intents as `market.pending` and the
  trigger's `predicted` flag; an older one gets neither. Off
  when absent; an unknown kind, an address that isn't one or a filter no
  one registered is refused (`invalid`).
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
- `{"command":"spec","name":…}` answers `{"reply":"spec","strategy":…,
  "component_sha256":…}`: the `add` the strategy runs under, as the
  desired state keeps it (`run` false while its operator holds it, a
  replaced mandate in place), and the SHA-256 of its component. It changes
  nothing.

### Committed definitions

An operator who keeps strategies under version control writes one
definition per strategy, `<name>.strategy.json`:

```json
{
  "strategy": { "name": "…", "component": "/var/lib/mtx/components/<sha256>.wasm", "mandate": {…}, "keypair": "…", "symbol": "SOL", "slots_per_step": 1, "run": true, "pools": {…} },
  "component_sha256": "<sha256 of the component>",
  "fee_budget_lamports": 20000000
}
```

`strategy` is exactly an `add`. `mtx live apply <files or directories>`
(`mtx_core::reconcile`, `crates/cli/src/apply.rs`) checks each component
against its hash, asks the runtime for every strategy's `spec`, and sends
the least disruptive commands that bring it to the definitions:

| The runtime has | Apply sends |
| --- | --- |
| no strategy of that name | `add` |
| the same spec, another build | `upgrade` |
| the same spec and build but its mandate | `mandate` |
| a spec that differs otherwise (pools, key, market, shadow…) | `remove` then `add`, only with `--replace`: it ends the strategy and forgets its state |
| a strategy with no definition | nothing: removing it is the operator's act |

`run` is compared nowhere: a strategy its operator or the enforcer paused
stays paused, and a definition's `run` applies when it is added.
`fee_budget_lamports` is compared with the runtime's fee budget and a
difference reported, never written: a budget changes through
`risk_configure`, a capital decision of its own. `--dry-run` prints the
plan and sends nothing. A sidecar links the same planner
(`mtx_core::reconcile::plan`) and applies it on its own, for instance when
it starts.

### What a strategy made

`status` gives each strategy its desk's marks, `position`, `pnl` and
`drawdown`, in USD: they value the whole wallet, so funding and the
settlement asset's price move them. A strategy that settles in one asset (a
round trip's `settlement_mint`, else its mandate's inventory numeraire) also
gets `results`, from the risk authority's exact execution flows, in that
asset's smallest units (decimal strings for the signed amounts):

```json
"results": {"mint": "So11111111111111111111111111111111111111112", "decimals": 9, "usd_per_unit": 60.3,
  "capital": "399985000", "trading": "0", "failure_cost_lamports": 0,
  "trade_fee_lamports": 0, "net": "0", "peak_net": "0", "drawdown": "0",
  "landed": 0, "failed": 0, "lost": 0, "pending": 0, "funding": 1,
  "holding": 425280627, "leftover": [{"mint": "EPjF…Dt1v", "atoms": 1321301}],
  "incomplete": false}
```

`capital` is what funding moved in; `trading` is what its own landed
executions made (fees and tips inside it for SOL); `net` subtracts failure
costs; `leftover` lists every other asset held, never added to trading;
`usd_per_unit` prices a whole unit in USD as a courtesy (SOL at the last
mark, stablecoins at par). A
pool strategy with SOL or stablecoin settlement is held to its drawdown limit
on `results.drawdown`, not on the marks. The full definition is in the
[strategy lifecycle](../../docs/adr/0003-strategy-lifecycle.md#results-in-the-settlement-asset).

## Router swaps

`control.router` lets named strategies swap through an external router
([strategy lifecycle](../../docs/adr/0003-strategy-lifecycle.md#external-router-swaps)):

```json
"router": {
  "url": "https://lite-api.jup.ag/swap/v1",
  "strategies": {
    "<strategy>": {
      "mints": ["<USDC mint>", "<token mint>"],
      "input_atoms_max": { "<USDC mint>": 300000000, "<token mint>": 5000000 },
      "slippage_bps_max": 50,
      "accept_mint_extensions": { "<token mint>": ["permanent_delegate", "confidential_transfers"] }
    }
  }
}
```

A sidecar asks for one swap with `{"command": "router_swap", "strategy":
"<strategy>", "keypair": "<path>", "input_mint": "…", "output_mint": "…",
"amount_in": <atoms>, "slippage_bps": <bps>, "min_out": <atoms, optional>}`.
The keypair's key must be a wallet in `control.risk`, scoped to the strategy.
The reply is `{"reply": "router_sent", "sent": {"signature", "quoted_out",
"min_out", "venues"}}` once sent; read the outcome from `executions`. A swap
outside the policy, a mint behaviour it doesn't accept, a quote that isn't
for what was asked or whose minimum is under `min_out`, or a route running
any program but the router's and the token programs is refused before
anything is signed.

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
`risk_hold` controls a durable operator hold. A transaction that never lands,
such as a bundle that lost its auction, is proven expired and released by the
runtime itself about four minutes after it was signed, through the receipt
endpoint (`receipt_rpc_url`, else `rpc_url`), which must serve finalized
`getBlock`; `risk_reconcile_expired` remains for what that watch can't prove
([nonlanding recovery](../contracts/live-execution.md#automatic-nonlanding-recovery)).
See [contracts](../contracts/live-risk.md) for
wire shapes, limits and recovery, and [design](../../docs/README.md) for the trust boundary.

`just risk-check` runs deterministic accounting and transport failure tests,
including concurrent strategies, crash recovery, timeouts and receipt replay.
`just risk-validator-check` additionally starts an isolated local validator and
checks a real transfer, finalized fees, replay refusal and restart accounting.
Neither suite certifies pool strategies for live trading.

### Background leader discovery

See [ADR 0003: leader observations and client behavior](../../docs/adr/0003-strategy-lifecycle.md#leader-observations-and-client-behavior)
for discovery configuration, evidence semantics, client adapters and verification.
