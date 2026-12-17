# The transaction layer

A scenario can turn on a transaction layer (`tx_layer`). With it on, nothing
the bot sends runs when it arrives. The grader collects the sends, then
builds each slot's block. Fees, compute budgets, Jito tips and bundles,
congestion, drops and blockhash expiry then decide what lands, when, and at
what cost.

Without `tx_layer`, every session runs exactly as before.

The code is in `crates/grader/src/txlayer/`.

## Collect, then build

1. **Collect.** The bot's sends, and those of the actors that compete
   through the layer (see [Actors' sends](#actors-sends)), go into one
   pool:
   - a process bot's through its guard: `sendTransaction`, the staked route
     at `/staked` where the scenario offers one, and the mock block engine
     under `/api/v1/`;
   - a component's through the grader, with each line's transaction options
     applied. Raw sends take their options too.

   A send returns its signature (or its bundle's id) at once. An entry
   records:
   - its arrival: the step it was sent in and its sequence number in that
     step;
   - the route it took;
   - each transaction's compute-unit limit and price, signatures, written and
     read accounts (lookup tables resolved), blockhash, Jito tips, and any
     `jitodontfront` key.

2. **Build.** Before each slot closes, the builder picks what lands:
   1. The slot's **leader** skips it, or produces it. Leaders come from a
      seeded set of synthetic validators: 4 slots each, chosen by stake, each
      running Jito or not. No real validator is named.
   2. An entry is **eligible** once three things hold:
      - its route's latency (a seeded draw, in slots) has passed;
      - its delivery wasn't lost. A loss is a seeded draw per delivery
        attempt, more likely when the block is full and the send pays less
        than the price that clears it;
      - its blockhash is still valid: 150 blocks.
   3. Every eligible entry is **ranked** the same way, a transaction and a
      bundle alike, whoever sent it (see [Ranking](#ranking)):
      - by the slot it reached the leader in, earliest first: an earlier
        arrival isn't reordered behind a later one, whatever the later one
        pays;
      - then by what it pays the leader per compute unit it requests: its
        priority fees, its tips (on a Jito leader) and the leader's half of
        its base fees, over all its transactions' requested units;
      - then by the step it was sent in;
      - then by a seeded hash of the sender, drawn afresh each slot, never
        by a transaction's bytes, so grinding a memo can't win a tie; then
        by each sender's own order.
   4. The builder **takes** them in that order. One lands if it pays at
      least the price that clears the block and every hot account it
      writes, and if its requested units fit what the background left of
      the block (100M) and of each account it writes (12M). A bundle also
      has to win Jito's auction:
      - only a Jito leader takes one; on any other leader it waits;
      - its tip is at least the least tip (1,000 lamports), and above the
        background's bundles on every contended hot account it writes
        (Jito's tip accounts aside, which every bundle pays); under
        congestion, a bundle with the least tip waits like a transaction
        with no priority fee;
      - no bundle taken before it writes an account it writes;
      - it fits a quarter of the block, with the bundles taken before it;
      - a `jitodontfront` transaction is its first, or it is refused.

      A bundle lands whole, where its rank puts it: not at the top of the
      block. The tip floor the block engine serves is the calibration's,
      whatever the slot. With the calibrated small chance, two adjacent
      conflicting transactions swap places (never a bundle).
   5. A send the chain accepts and never runs (the node takes it without
      preflight and drops it: two compute-budget instructions of a kind, a
      fee its payer can't cover) fails unpaid, "the chain didn't process
      it". A send that failed without running (that, or a bundle the leader
      refused) may be sent again, the same bytes, once the state may let it
      land. One that ran, even failing, never lands again. The same
      transaction sent alone and as a bundle of one are two sends that race.
   6. A **signature lands once.** A transaction sent alone and inside a
      bundle (or in two bundles, or alone twice) lands with whichever the
      builder takes first; the other send then fails, unpaid. Sent again
      after it landed, it is refused as already processed, and a bundle that
      holds the same transaction twice is refused when sent. Signing is
      deterministic, so a send the grader signs again can come out as a
      transaction the bot already sent itself: the two are then one send
      (the first shows as `merged`, and its status follows the other), and
      it runs once.
3. **Commit.** The session sends the picks to the surfnet one at a time, in
   order, each awaited: bundles through `sendBundle`, which is all or
   nothing, and transactions through `sendTransaction`. Then it produces the
   slot. A transaction that lands and fails still pays its fee. A failed
   bundle costs nothing.

A skipped slot is an empty block: block height keeps pace with slots.

## Ranking

One scale, after arrival. A Jito leader doesn't land every bundle above
every transaction, and the builder doesn't either: Jito's validators
schedule bundles beside transactions through the slot, and Agave's
scheduler ranks what it holds by the leader's reward over the cost
(`calculate_priority_and_cost`: the priority fee and the leader's half of
the base fee, over the cost, the requested units most of it). A tip is the
leader's too. So an entry's rank is what it pays the leader per unit it
requests, its kind aside.

What reaches the leader later doesn't jump ahead of what it already holds.
The builder's window is the slot: entries that reached the leader in the
same slot rank by pay, an earlier slot's go first. A step's turns run with
the chain paused, so every send of one step reaches the same slot, the
bot's and the actors' alike, and the order the grader runs the turns in
wins no tie. In a trigger's slot that means the send of the trigger step's
turns that pays the most per unit lands right behind the trigger, and a
searcher whose latency puts it a slot later lands after the bot, whatever
it bids. An actor's latency (a searcher's `latency_slots`, a liquidator's
drawn lag) is how the session models arriving late.

**Checked against mainnet** (2026-11-22,
`ops/research/atomic-arb/ordering/rules.py` on blocks re-fetched for the
research's cases). For 22 of the 26 SOL/USDC
backruns (19 of the explorer's 21 arbs and 7 first responders of the whale
windows) and 30 of 40 contested Kamino liquidations above about $1k, other
transactions writing the same pools, or attempting the same obligation,
landed in the winner's slot. Which rule puts the actual winner first among
them, given their observed priority fees and tips over their requested
units:

| Rule | SOL/USDC (22) | Kamino (30) |
| --- | --- | --- |
| Bundles first (any tip outranks any priority fee), then priority per unit: the builder until 2026-11-22 | 8 | 11 |
| One scale, pay per unit, the whole slot at once | 13 | 11 |
| One scale, among contenders landing within 5 positions of each other | 20 | 28 |
| ... within 20 positions | 17 | 25 |

Winners usually arrived first: a contender that paid more per unit and
still landed after the winner did so a median 155 positions later on
SOL/USDC (347 contenders in 9 slots) and 382 on Kamino (126 in 19): it
arrived later. Among those that arrived together, the one that paid the
most won 20 times in 22 and 28 in 30; tips decided nothing on their own
(Kamino's losers never tipped, and 6 of the 26 SOL/USDC winners did). 11
of 23 same-slot SOL/USDC winners landed right behind the trigger; 4 of 26
paid nothing above the base fee, winning by arrival. The builder's window
is a whole slot, coarser than mainnet's, so it ranks by pay some arrivals
mainnet orders by time; a session's actors' latencies stand in for the
rest. Limits: index stands in for arrival time; failed bundles never land,
so tipped losers are mostly invisible; on SOL/USDC a contender is any
transaction that writes either pool.

## Background demand

Mainnet blocks hold thousands of transactions; a session holds tens. The
background ("ghosts") isn't executed. For each slot and each hot account the
scenario names (and the block as a whole), it sets two things:

- the **clearing price** a transaction must pay to land;
- the **share of the cap** the background takes.

Per slot:

- **Regime.** Calm, busy or spike: pinned by the scenario's windows of
  steps, or drawn from the calibration's per-slot switching
  (`drawn_regimes`), or calm.
- **Contention.** A seeded draw against the regime's `p_contended`. An
  uncontended account clears at 0, so a zero-fee send can land, as on
  mainnet.
- **Price.** Its log follows an AR(1) around the regime's mean.

The path is drawn before the session from the seed alone. A `congestion`
fault in the same scenario becomes a floor on the block's price over its
window.

**Staging a fee spike.** Use the `congestion` fault: its floor holds every
send in the window, bundles included, to at least that price. Pinning the
`spike` regime replays the calibration's spike window, which, with the
shipped calibration, is not a launch-day spike: its block price is close to
the busy regime's (a median near 1,200 micro-lamports per compute unit),
and its pools are contended less often than in busy slots (see
Calibration). A spike local to one pool needs a calibration whose class has
one; the shipped one doesn't.

## Calibration

The numbers come from `calibration/tx_layer/<id>.toml`. Each file is fitted
to sampled public mainnet blocks (keyless, rate-limited), and its
`<id>.inputs.json` cites every download by URL and SHA-256. The grader
carries the shipped files in its binary, and a scenario names one by id.

The file shipped, `mainnet-fees.20261113.43786520`, is the default. It
covers:

- **The samples:** 300 full blocks in calm, busy and spike windows.
- **Regimes:** from the leaders' fee rewards over 39 hours.
- **Network numbers:** a skip rate of 0.00057 and Jito on 98.4% of stake,
  from `getBlockProduction`, `getVoteAccounts` and Jito's validator list.
- **Tips:** from Jito's public tip floor (median 1,333, p95 105,025, p99
  1,402,542 lamports).
- **Classes:** `block`; `amm_pool`, from three SOL/USDC pools; `oracle`,
  from Pyth SOL/USD.

Its limits are in its `[meta] limits`:

- `book` has no sample of its own: no Phoenix market was hot enough, so it
  copies `amm_pool`.
- The spike window's fees were block-wide, not on the pools, and modest:
  pinning `spike` doesn't stage a launch-day spike. A task that wants one
  uses a congestion floor (see Staging a fee spike).
- `oracle` (Pyth SOL/USD) is never contended: its updates are small.
- `inversion_p` is a default, not fitted.
- Slots sampled at about 215 ms; one sample of 300 blocks over two days.
- Sampling today's blocks needs `getBlock` with
  `maxSupportedTransactionVersion: 1`: blocks carry version-1
  transactions.

A test (`the_shipped_calibration_draws_what_it_observed`) draws 20,000
slots per class and regime. It checks the drawn clearing prices against the
observed ones, at the uncontended share and at each observed percentile:
a Kolmogorov-Smirnov distance within what a sample of that size allows.

## The scenario section

```json
"tx_layer": {
  "seed": 17,
  "calibration": "mainnet-fees.20261113.43786520",
  "hot_accounts": [{ "address": "HCPybc8PFzS3gL2AHWXtT7jT1WDYSva7A6qf9aVGiLMf", "class": "book" }],
  "regimes": [{ "from_step": 20, "to_step": 120, "regime": "spike" }],
  "drawn_regimes": false,
  "routes": { "staked": { "latency_slots": [0, 1], "loss": 0.002, "loss_congested": 0.05, "fee_lamports": 10000 } },
  "validators": 24,
  "max_pending": 64,
  "fees_in_pnl": true,
  "native_sol": 1.0,
  "sol_usd": 150.0
}
```

Every field but `seed` has a default; `calibration` defaults to
`mainnet-fees.20261113.43786520`.

That is a v1 file's top-level field. A v2 file (`"schema": 2`, see
`specs/reference/scenario-format.md`) puts the same object in its `tx` section, as
`"tx": { "layer": { ... } }`, beside `raw_sends`.

- **`routes`.** `rpc` and `jito` are always there. `staked` exists only if
  the scenario lists it. A route's `fee_lamports` is its price per send. It
  counts in the fee ledger and in PnL, but is not paid on chain. By
  default `jito` has a latency of 0 to 1 slots and loses nothing, and its
  `sendTransaction` (without `bundleOnly`) is free, like Jito's own: it is
  then at least as good as a paid `staked` route. A scenario that wants the
  routes to trade off gives `jito` a latency and loss of its own.
- **`max_pending`.** Past this many pending sends, a send is refused with
  `-32429`, as a rate-limited node would.
- **`native_sol`.** Replaces the session's usual SOL grant.
- **`fees_in_pnl`.** Values the wallet's SOL at `sol_usd`. Rent moved into
  token accounts the bot can close counts as the bot's, not as a cost.
- **Stop-outs.** When the risk desk takes the account over (`stop_out`,
  see `crate::risk`), every send of the bot's the layer still pools
  (retries, rebroadcasts, bundles) fails unpaid, "the risk desk closed the
  account", and the layer takes and lands nothing more, as the held sends
  of the execution faults are dropped. The close itself goes through the
  grader's own endpoint, past the layer, and lands at once; its fees leave
  the bot's wallet and are booked in the ledger's `forced_close`.
- **Session kinds.** Perp, lending and amm sessions take the layer; an amm
  session needs it. In a lending session the bot's reserve and pool seats
  send through the pool (an atomic group as one transaction), each send
  reported `delayed` until a block says what became of it, and its
  liquidators and Scope keeper bid in the same auction ([Actors'
  sends](#actors-sends)); its borrowers' own actions, the keeper's reserve
  refreshes and the pools' arbitrageur land at once, as in a session
  without the layer. In an amm session the bot's pool seats send through
  the pool, and the calm flow and the searchers bid in the auction; the
  whale's chunks land at once ([Trigger steps](#trigger-steps)). A spot
  session with one is refused: its seats don't send through the pool yet.
- **Actors hooked on the bot's sends.** A front-runner with `on_send` (see
  `specs/reference/actors.md`) acts on each of the bot's sends as it arrives, just
  before it would land. Under the layer a send only enters the pool, and
  lands when a block takes it, so a scenario can't have both: it is
  refused when it loads, naming the actor. An actor competes under the
  layer by sending into its auction instead, as a lending session's do.
  The library's other actors run as usual.

## Actors' sends

An actor that competes with the bot for the same block space sends into the
same pool (`TxEngine::submit` with a `sender`): a lending session's
liquidators (`kamino-liquidator/<n>`) and its Scope keeper (`scope-keeper`),
and an amm session's calm flow (`background`), cycle searchers
(`cycle-searcher/<n>`) and pool searchers (`pool-searcher/<n>`), see
`specs/reference/actors.md`. Each entry carries its sender's name, and the builder
ranks every entry by the same rules, whoever sent it and whatever its
kind ([Ranking](#ranking)): the slot it reached the leader in, then pay
per requested unit, then the step it was sent in, then the seeded hash of
the sender. An actor's tip or priority fee outbids the bot's the way
another of the bot's would. Each sender draws its own route latencies and losses from
the layer's seed, keyed by its name, and its own `max_pending`.

- **Determinism.** An actor decides what to send from the chain as it is
  after the step's blocks and from draws on the scenario's seeds, never wall
  time, and sends before the bot's turn. Its sends and the bot's in one
  step arrive together: neither goes first for having been sent first. A
  session replays its blocks exactly.
- **The ledger** follows the bot's wallet alone: an actor's fees and tips
  are not in `fees`.
- **Ghosts** are unchanged: the background demand prices the block for
  every sender alike.
- **The report** gives each actor's sends in `senders`: how many landed,
  landed and failed (paying their fee), failed without running (a refused
  bundle, say), expired or were still pending, and the fees and tips of
  those that landed. Each landed transaction in `blocks` names its sender.
  A lending session's report also lists each liquidation an actor sent, with
  the slot it landed in, its drawn latency, its bid and whether it pushed
  Scope (`lending.actions`).

## Entrants

A session can host other strategies beside the bot, entrants 1 and on
(`mtx arena`, `crate::entrants`, [RFD 0012](../../docs/rfd/0012-execution-arena.md)).
Each is a strategy component with its own wallet (`keys.keypair("bot", n)`),
funded and granted `native_sol` as the bot is, its own guarded endpoint, its
own desk and its own account. Its sends go into the same pool under its own
sender name, `bot/<n>`; the bot's stay `bot`. The builder ranks entrants'
entries by the same rules as everyone's ([Ranking](#ranking)), so one entrant
outbids another only by what it pays and by the seeded tie-break.

- **Turns.** Each step the bot takes its turn, then entrants 1, 2 and on.
  The order decides nothing: every send is pooled, none runs during the
  turns, so all read the same chain and their sends of one step arrive
  together.
- **Ledgers.** Each entrant has its own fee ledger, checked against its own
  wallet, and the layer signs again an entry with its own entrant's key.
- **The risk desk** retires one entrant at a time: its pooled sends fail and
  it sends nothing more, while the others go on. A scenario's `stop_out` is
  refused with entrants until a close can run for one entrant without
  ending the session.
- **The report** lists each entrant in `entrants` (its wallet, PnL, turns,
  sends and fees), the bot first, and ranks them in `field`: PnL, rank, and
  PnL less the field's median. Reference and no-trade sessions ran in
  worlds without the other entrants, so the field is the yardstick.
- **Scope.** amm scenarios with a transaction layer, strategy components
  only, at most 20 strategies (`ENTRANTS_MAX`).

## Trigger steps

A scenario with triggers (an amm session's whale chunks,
[ADR 0002](../../docs/adr/0002-shared-trading-contracts.md)) ends a step on each
(`crates/grader/src/trigger.rs`):

1. **Where a step ends.** Each step ends when the chain reaches its last
   slot: the layer has committed that slot's block so far, and the slot is
   still open. What the session lands then, and what the turns send with
   no latency, lands in that same slot, behind it, before the next step's
   first block closes it. A step is two slots; a step that reaches a
   trigger's slot ends there instead, so the one before may be shorter.
   The steps are a function of the session's length and the triggers'
   slots, so the hello announces their count and a replay meets the same
   steps.
2. **The trigger lands** through the grader's own endpoint, not the
   auction: it is the whale's ordinary transaction, in the slot the
   scenario names, at the head of what that slot holds from then on.
3. **The turns.** The actors that react look at the state the trigger
   left and send into the pool (the searchers, the calm flow); the account
   is measured; then the bot's turn, whose `Step` names the trigger
   (`trigger`: its signature, slot, pool, side and size; a component's
   `market.trigger`).
4. **The rest of the slot.** The next step's first block is the rest of
   the trigger's slot: the builder ranks what reached it by the usual rules
   ([Ranking](#ranking)): every send of the trigger step's turns reached it
   together, so the one that pays the most per requested unit lands right
   behind the trigger, a bundle or a transaction; the ghosts contend for it
   as for any other.

**Latency in a trigger step.** While the trigger's slot is open
(`TxEngine::set_trigger_open`), a send gets no route latency: it reaches the
trigger's slot, as mainnet's backrunners do, who read shreds and land at
the next position 12 times in 21. What a sender adds itself still applies:
a scenario's latency fault on the bot's sends, and a searcher's own drawn
`latency_slots`, which put its send that many slots later. A route's chance
of losing a delivery still applies too. Sends in any other step take their
route's latency as before.

The layer counts a block one slot past the ledger's: the block it builds
"for slot `s + 1`" is committed while the chain's slot is `s`, and
`getTransaction` puts its transactions in slot `s`, with the trigger. The
report's `blocks[].at` and a send's `slot` in the bot's statuses are the
layer's count; `amm.triggers[].at`, the step's `trigger.slot` and the
transactions' `at` are the ledger's.

## What the bot sees

- **Fees.** `getRecentPrioritizationFees`, with or without an account
  filter, comes from the background demand: for each of the last 150
  slots, the price it took to land.
- **Leaders.** `getSlotLeader`, `getSlotLeaders`, `getLeaderSchedule` and
  `getBlockProduction` are the synthetic validators' answers.
- **The mock block engine** at `/api/v1/bundles` and `/api/v1/transactions`
  (`?bundleOnly=true`):
  - `sendBundle` and `sendTransaction`;
  - `getBundleStatuses` and `getInflightBundleStatuses`;
  - `getTipAccounts`: Jito's eight real tip accounts, which exist in the
    session as on mainnet;
  - `simulateBundle`, answered by the surfnet's sandbox.

  `GET /api/v1/bundles/tip_floor` gives the calibration's tip percentiles.
- **Statuses.** A send's status is null until it lands. Nothing pending is
  visible to anyone.

A component's session says `applies_tx_options: true`, and its market
carries `fees`: recent prices on the hot accounts, the tip floor, and the
next 8 leaders. Each line's options apply:

| Option | Effect |
|---|---|
| `cu_limit` | The transaction's compute-unit limit. None, with other options set, is what its simulation used plus 10% and 1,000. |
| `cu_price` | Its priority fee, in micro-lamports per compute unit. |
| `tip` | Adds a transaction paying one of the tip accounts, asking for 1,000 compute units (a transfer and its limit use 300; the runtime's default 200,000 would dilute the bundle's pay per unit), and makes the line a bundle on the Jito route. The actors' tips are the same transaction. |
| `bundle` | Lines with the same id go as one bundle, in sheet order, at most five transactions, tip included. |
| `route` | `rpc`, `staked`, or `jito { bundle_only, dont_front }`. `dont_front` adds a `jitodontfront` key, read-only, to the bundle's first transaction. |
| `retry_until_slot` | Rebroadcasts the same transaction each slot until then if a delivery is lost. Once its blockhash has expired and it never landed, the grader signs it again on a new one. |

A raw send that sets its own compute budget can't also set `cu_limit` or
`cu_price` in its options; the send is refused.

Each send's status is `delayed` until something becomes of it. A later
step's market then says what: `landed` or `failed`, with its slot, fee and
tip (a bundle's tip shows on its first transaction), or `expired`.

## What the report says

The session report gains a `tx_layer` section:

- **`blocks`:** every slot where something landed or was refused, or the
  leader skipped. Each gives the regime, the clearing price, and what landed
  in order: sender, fee, tip, requested units, whether it succeeded, and its
  bundle.
- **`sends`:** what became of each of the bot's sends: its step and sequence
  number, route, state, slot, fee, tip, delivery attempts, and times signed
  again.
- **`senders`:** what became of each actor's sends (see
  [Actors' sends](#actors-sends)); absent where no actor sends through the
  layer.
- **`fees`:** the ledger. It splits what the bot paid into base, priority,
  tips, failed transactions' fees, and route fees. It is checked against the
  wallet's SOL change, and `unexplained` is 0 when they agree. The risk
  desk's close, which lands past the layer, is in `forced_close`. Fees and
  tips of the bot's transactions that another key pays (a process bot can sign
  with a key of its own) are in `paid_by_others`, outside that check. SOL
  the bot moves out of its wallet itself (a transfer to another key) shows
  in `unexplained`: the ledger explains fees, not trades. A token
  account's lamports count as rent the bot can close, except the SOL a
  wrapped-SOL account wraps, which is a holding the session values with the
  rest of the account.

`--replay` compares the whole report, so ordering is part of the replay
check.

## Raw sends' simulation budget

Each raw send costs the grader a simulation when taken and another when
sent, and one can take a good fraction of a second. A session's raw sends
get at most `MAX_SIMULATED_PER_SESSION` (128) simulations in all, on top of
the 16 per step. The budget is a count, not a clock, so the same session
refuses the same sends however loaded the machine is.
