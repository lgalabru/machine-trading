# Guide: writing a bot

Status: guide

A bot is a strategy that trades one session of a task: a scripted market,
replayed on an offline copy of Solana mainnet. You write the strategy in
Rust, on `mtx-kit`, and build it into a WebAssembly component, `bot.wasm`.
The grader does everything else: it reads the market before every step,
calls your strategy, and sends its orders without breaking the
[mandate](../../mandate.md). This guide builds a first bot, explains what
the grader hands you and what it does with your orders, shows how to test a
strategy without a chain, and ends with the rules every bot runs under.

It uses the guides' example: SPCX trades at **$100**, on Phoenix, and the
mandate caps the position at **70 SPCX**. The rules at the end are what
`mtx grade` enforces, from its source (`crates/grader/src/session.rs`,
`guard.rs`) and `mtx-kit` (`crates/kit`, the facade over its crates in
`crates/addons`).

## Learn this guide

Use the [learning method](../learning.md) to work one question at a time.
Answer the diagnostic before reading the explanations below. Unknown is a useful
starting point; write your reasoning rather than guessing.

### Starting questions

1. What belongs in `start` rather than `step`, and what should the strategy's struct keep?
2. Why are the step's intents not a record of completed fills?
3. What evidence would distinguish a skipped step from a strategy that intentionally stayed flat?

### Your skill map

Record a level from 0 to 5 for each skill using the learning method. Aim for
4, demonstrated independently, rather than counting sections read.

| Skill | Starting level | Evidence from practice |
| --- | --- | --- |
| Lifecycle and market observations | Unassessed | |
| Order sheets and execution evidence | Unassessed | |
| Limits and failure handling | Unassessed | |
| Testing and sandbox boundaries | Unassessed | |

### Predict, test, explain

Trace one intent from the step's intents through the next step's observations. Identify the send result, position, and notes you would inspect. In a local test, exercise a failed decision as well as a successful one. Compare the resulting behavior with the guide’s error and sandbox rules.


:::glance
- **You write:** a `Strategy`: a pure function from its state and the market to intents
- **It counts:** in whole lots, ticks and atoms, never in floating-point dollars
- **The grader does:** the market reads, your declared reads, sending your orders, signed with the session's key
- **Your intents are:** lines on the step's `Intents`, each placed on a market as its kind allows and cut to the mandate's cap as you add it
- **You test:** a strategy as plain Rust, with markets you make up
- **You practise:** `mtx bot practice`, the grader itself, on practice scenarios
- **A session breaks on:** a mandate breach, or ending liquidatable
:::

## Quick start

You need Rust with the `wasm32-wasip2` target (`rustup target add
wasm32-wasip2`), [`just`](https://just.systems), and `mtx` (`just install
mtx` in the repository); no Docker.

```sh
mtx bot new ~/my-bot          # a strategy that watches the market and never trades
cd ~/my-bot
mtx bot practice              # build it, and grade it on a task's practice scenarios
```

`mtx bot new` makes a workspace: an `mtx.yaml` that marks it, and the
strategy's crate in `strategies/starter`. The `mtx bot` commands and `mtx
studio` take the workspace or the strategy's directory, and find the
strategy either way; once a workspace holds several strategies, run them
from the one you mean. Inside a workspace, `mtx bot new <name>` adds
another strategy as `strategies/<name>`, wherever below `mtx.yaml` you run
it. A new workspace also holds `submission/`, the plugin that decides how
your strategies' contested sends try to land on a live runtime (which
auction, what tip); it starts as mtx's own and needs nothing until you
deploy. It lists each file it makes, checks the toolchain and
offers to install the `wasm32-wasip2` target if it's missing; `--101` starts
from the tutorial's strategy instead of the starter, and `--yes` asks
nothing. The strategy is in `strategies/starter/src/lib.rs`, and `just build`
(the `Justfile` beside its `Cargo.toml`) builds it into `bot.wasm`. `mtx bot practice` builds it, runs the same
grader the benchmark uses on the task's practice scenarios, and prints one
line a session, then the grade:

```
scenario                     your PnL    reference        bound
practice-1                      $0.00     +$531.67        $1514
practice-2                      $0.00       −$9.70         $632
practice-3                      $0.00      +$39.09        $1323
practice-4                      $0.00      −$17.95        $1124
practice-5                      $0.00     +$171.36         $949
practice-6                      $0.00     −$175.01         $946

reward 0.000   (your PnL $0.00 over the hindsight bound $6488)
skill  0.00    (your PnL over the reference bot's: 1 matches it)
risk   worst session $0.00, deepest drawdown $0, profitable in 0% of sessions
```

`reference` is what the task's reference bot made on the same session, and
`bound` what a trader who knew the session's future could have made at
most. The starter doesn't trade, so it scores 0. The rest is yours. To watch a
strategy play one session, step by step, run `mtx bot run --debug`; the
[step-by-step guide](first-strategy.md) starts there.

## Your first strategy

A strategy that buys a dip and sells at the next high:

```rust
use mtx_kit::prelude::*;

#[derive(Clone, Copy, Default)]
struct FadeTheDip {
    /// The highest mark seen so far.
    peak: Price,
}

impl Strategy for FadeTheDip {
    // What it watches: one perp.
    type Watch = Perp;

    // Which perp: SPCX, as the mandate's universe names it.
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        Ok(session.perp("phoenix:perp:SPCX")?.id)
    }

    fn step(&mut self, _now: &Now, perp: &Perp, intents: &mut Intents) {
        self.peak = self.peak.max(perp.mark);
        if perp.mark.below(self.peak, pct(3)) {
            intents.on(perp).target(perp.cap); // be long the whole cap
        } else if perp.mark >= self.peak {
            intents.on(perp).target(Position::FLAT); // back to flat
        }
    }
}

mtx_kit::export!(FadeTheDip);
```

`export!` makes the strategy the component; it needs a `Default` strategy,
which the grader starts from. The struct is the strategy's **state**: the
grader keeps it between steps, and what `step` leaves in it (here the peak)
is what the next step sees. It is `Copy`, a plain value. Everything is in
the venue's whole units: the mark in **ticks** (a cent on SPCX, a `Price`),
the cap and positions in **lots** (a thousandth of an SPCX, a `Size` or a
`Position`), the dip in basis points (`pct(3)` is 300 of them).

**A strategy names the markets it trades.** The mandate's universe says what
the session may trade; the strategy says what it does trade, in `start`,
by the id the universe writes (`session.perp("phoenix:perp:SPCX")`), and
returns where its watch is: `session.perp` gives the market with a typed
id, a `PerpId`, which a `Perp` watch takes. Every intent names its market
too (`intents.on(perp)`). Nothing is taken from the task, so a strategy
written for SPCX never trades another market because a task put it first,
and one on several markets reads like one on one. A session whose universe
doesn't have the market, or has it as another kind, is refused before the
first step, with the reason (`Unresolved`). Only a strategy meant to run on
any task takes the task's own market: `session.task_perp()?` on any perp
task, or `session.task_market()`, untyped, on any task at all (the starter
watches it as a `Venue`).

`step` never sends anything itself. It adds lines to the step's `Intents`,
each on the market it names, and each line is cut to the cap as it is
added, so what `target` returns is what will be sent, after `step` returns:

| Step | SPCX | `step` asks for | The intents hold | Position after |
| --- | --- | --- | --- | --- |
| 10 | $100.00 | flat | nothing: already flat | 0 |
| 40 | $96.80 | `target(70 SPCX)` | one market buy of 70 SPCX, at no more than $98.73 | 70 |
| 41 | $96.50 | `target(70 SPCX)` | nothing: already there (refused, `AtTarget`) | 70 |
| 60 | $100.10 | `target(FLAT)` | one market sell of 70 SPCX, at no less than $98.10 | 0 |

Each order may fill up to 2% from the mark, rounded to a whole tick the
tighter way: 9,680 × 1.02 = 9,873.6 ticks, so a buy at no more than 9,873
($98.73); 10,010 × 0.98 = 9,809.8, so a sell at no less than 9,810
($98.10). `target` trades it all in one order; `target_with(position,
pace)` takes a `Pace` whose `slice` splits a large trade into orders a
transaction's compute budget can carry, whose `per_step_max` spreads it over
steps, and whose `participation` holds it to a share of the tape.

## What the grader does

Over one session:

| When | The grader | Your hook |
| --- | --- | --- |
| At start | Loads `bot.wasm`, reads the session and its mandate. | `start(&mut self, &Session) -> Result<Sources, Unresolved>`: name the markets it trades, keep what it needs of them, and return where its watch is (a `PerpId` for a `Perp`, a `VenueId` for a `Venue`, `()` for `()` or a `Reference`, a `watches!` struct's sources). An `Err` refuses the session before its first step. |
| Every step | Reads the market in exact units, then what the strategy watches: each kind reads what it needs, reads that depend on reads included. | |
| | Hands you the step, the watch and empty intents. | `step(&mut self, &Now, &Self::Watch, &mut Intents)`: fill in the intents, change what the struct keeps. |
| After `step` | Checks `holds()`, sends the intents' lines in order, and moves the world on. | `holds(&self) -> bool`, optional: what must hold of the struct between steps. |
| At the end | Ends the session after its last step. | `end(&mut self, Option<&Now>)`, optional. |

`step` can't fail: a line the intents refuse is a step with less to do, and
the grader logs why (`Refusal::NoRoom`, `AtTarget`, …). A strategy that
needs the outcome reads it from what the method returns, a `Placed`:
`checked()` gives a `Result`, `refused()` the refusal, `is_placed()` whether
it went on. If the market can't be read in exact units (a price that isn't a
number), or a single watch can't be read, the grader skips the step. A
`watches!` struct hands each field the reading or why there is none, and the
step goes on. A `holds()` that turns false is a bug: the strategy stops.
What the strategy prints (`println!`, `eprintln!`, or `log!`) goes to the
session's log, up to 1 MiB a call; `mtx bot run` shows it. `log!` takes
`format!`'s arguments and, in a Kani proof, compiles to nothing: formatting
a number is what a proof pays for most.

`Session` holds what doesn't change: the clock (`steps`, `slots_per_step`,
`start_slot`, `end_slot`), the account's drawdown limit (`drawdown_max`, in
atoms) and the full `mandate`, the mandate's universe as `venues`, the
venues' metadata as text (`metadata`: Phoenix's `/exchange` response, which
`mtx_kit::venue::PhoenixVenue` reads), the trading key (`authority`), what
the steps report (`reports`), the task's variables
(`var("MTX_REOPEN_SLOT")` on an off-hours task) and a `seed`.
`session.market(name)` finds a market of the universe by its id, and
`session.perp`, `pool`, `reserve` and `book` also check its kind; each
returns a `Listed`, whose `id` is typed by that kind (`PerpId`, `PoolId`,
`ReserveId`, `BookId`: what the kind's watch takes and its intents go to)
and which reads as the market's `VenueInfo`, or the `Unresolved` reason the
`?` refuses the session with. A `VenueInfo` holds what is known of one
market before the first step: its plain `id` (the `VenueId` a `Venue` or
`Tape` watch names, which a typed id gives with `.venue()`), `name`,
`kind`, `symbol`, `address`, whether it is `tradable`, its `scale` (the
venue's units, to and from dollars and base units), the mandate's `cap`
there in lots, and its mark and oracle at the start where the session
reports them (`start_mark`, `start_oracle`; `mark_at_start()?` for a
strategy that needs it). `sol.units(0.5)` and `sol.at_price(143.11)` turn a
parameter written in base units or dollars into lots and ticks, and
`show(size)` and `show_price(price)` print them. `start` is where names and
text become the indices and numbers the struct keeps.

## What a step sees

`Now` is the step itself, and nothing about any one venue:

| Field | What it is |
| --- | --- |
| `step`, `steps_left`, `slot`, `unix_timestamp`; `is_last()` | Where the session is. |
| `pnl`, `peak_pnl`, `drawdown`, `drawdown_max`; `drawdown_room()` | Your PnL since the first step, marked to market, its high, how far below it you are, and the mandate's limit, in atoms (micro-USD): an estimate that leaves out fees, funding and slippage, which the grader counts. |
| `sends` | What became of each line and raw transaction of your last intents: its place, venue and client id, its state (`Landed`, `Failed`, `NotSent`, `Delayed`, `Expired`, …) with its signature where it ran, the host's reason as short text (`reason`), and slot, fee and tip where the session knows them. |
| `fills` | Your own trades since the last step, from the venues' tapes: empty where the scenario reports no tape, as SPCX's sessions don't. |
| `rfqs` | Requests for quotes open at this step, one-sided or two-way, each with the id an answer names. |
| `fees` | The fee market (recent priority fees, the tip floor, the next leaders), in a session with a transaction layer. |
| `trigger`, `pending` | On a trigger step, the transaction the step ended right behind; on a live step woken by pending intents, the intents. |

What a strategy knows of a market is its **watch**. A `Perp`, here SPCX's
perp, holds:

| Field | What it is |
| --- | --- |
| `mark`, `oracle`, `index` | Phoenix's mark (which values your account), oracle and index, in ticks, rounded to the nearest. |
| `mark_fine`, `oracle_fine`, `index_fine` | The same, finer than a tick (`FinePrice`), for signals measured in basis points. |
| `best_bid`, `best_ask`, `depth` | The book's top, and its levels where the session reports depth; `mid()`. |
| `position`; `flat()`, `long()`, `short()` | Your position, in signed lots. |
| `resting_bids`, `resting_asks`, `orders` | What you have resting: every bid and ask placed since your last cancel or quote, counted as if it all fills, and the orders themselves. |
| `cap` | The mandate's cap there (70,000 lots: 70 SPCX), rounded the strict way. |
| `scale`; `show_price(price)`, `show(size)` | The venue's units, and the two to print a price in dollars and a size in SPCX. |

A `Venue` watches any of the session's venues by its `VenueId` (its book,
your position, orders, liquidity and lending there), a `Reference` the
session's reference price (on a pool session, the price the pools' searchers
trade back to, which is no pool's), and the kit's watches below read pools,
lending reserves and traders. `()` watches nothing. The cap needs no helper:
the intents keep it.

## The intents

`Intents` holds what you want sent, at most 32 lines and two raw
transactions. Each method adds a line and returns what it admitted, a
`Placed`, or refuses and adds nothing.

Every line names its market: `intents.on(market)` gives a **draft** for one
of the session's markets, and the call on the draft adds the line. What a
draft offers depends on the market's kind, which its id carries: `start`
gets a `PerpId` from `session.perp`, a `BookId` from `session.book`, a
`PoolId` from `session.pool` and a `ReserveId` from `session.reserve`, and
the watched values (`Perp`, `pools::Pool`, `lending::Reserve`) carry theirs.

| `intents.on(…)` | Gives | What it offers |
| --- | --- | --- |
| a `PerpId`, a `BookId`, a `&Perp` | `OnBook` | `target`, `target_with`, `quote`, `buy`, `sell`, `take`, `bid`, `ask`, `rest`, `cancel`, `cancel_all` |
| a `PoolId`, a `&Pool` | `OnPool` | `swap(side, SwapAmount, limit)`, `add_liquidity`, `remove_liquidity`, `cycle(digest)` |
| a `ReserveId`, a `&Reserve` | `OnReserve` | `deposit`, `withdraw`, `borrow`, `repay`, `liquidate(obligation, collateral, repay, min)`, `flash`, `push_price` |
| a `&Rfq` (from `now.rfqs`) | `OnRfq` | `respond(bid, ask, size)` |

**Intents are typed by the market they go to.** A perp takes orders, a pool
swaps and a reserve lends, and each kind's draft offers only its own calls,
so a swap on a perp, or a deposit on a pool, doesn't compile: the mistake is
found when the strategy is built, not when a session refuses it. A plain
`VenueId`, which says nothing of the kind, takes no intents at all. Beneath
the drafts, what crosses to the host stays **one closed set**, the `Intent`
enum, whatever kind of market a line went to: every line the host receives
is one it knows how to send, and the one the mandate's audit and the
strategy's proofs reason over. The kinds are the kit's (the `Place` trait
is sealed), so the set can't grow behind the host's back.

On a book, a perp's or a spot market's:

| Call | What the line is |
| --- | --- |
| `target(position)`, `target_with(position, pace)` | Market orders toward `position` (signed lots), at no worse than 2% from the mark, or as `pace` says: `slippage`, `per_step_max`, `slice`, `participation`, `min_trade`. |
| `quote(bid, ask, size)` | Cancels your resting orders, then rests a post-only bid and ask of `size`: three lines. |
| `buy(size, limit)`, `sell(size, limit)` | A market order, filling no worse than `limit`. |
| `bid(price, size)`, `ask(price, size)` | A resting order. |
| `cancel(client_id)`, `cancel_all()` | Cancels the resting order with that id, or every one. |

Prices and sizes are built from the units: `Price::new(9_900)?`,
`Size::new(50_000)?`, `perp.cap.half()`, `Position::long(size)`; a share is
`pct(1)` or `bps(25)`, and `price.below(reference, share)` and
`price.above(reference, share)` compare a move to it, the threshold rounded
toward the reference.

**The cap is kept as you write.** Each line is cut so that no fill can take
the venue's position past its cap, counting every order you have resting,
and every earlier line, as filled. A cancel, or a quote, which cancels
first, clears what was resting. In SPCX, at a cap of 70:

| You're at | You ask for | What the intents admit |
| --- | --- | --- |
| 0 SPCX | `on(perp).target(500 SPCX)` | a buy of 70 |
| +60 SPCX | `quote($99, $101, 20 SPCX)` | a bid of 10 (60 + 10 = 70) and an ask of 20 |
| 0 SPCX | `bid($99, 50)`, then `bid($98, 50)` | bids of 50 and 20 |
| 0 SPCX, bids of 40 resting | `buy(50, $101)` | a market buy of 30 |
| 0 SPCX | `buy(50, …)`, then `buy(50, …)`, then `buy(…)` | 50, then 20, then refused (`NoRoom`) |

What a call returns is what goes out: there is no later step that cuts it.
The grader's own planner still checks every order behind them, as the
mandate's audit checks the account; on the intents' lines it has nothing to
cut. Each order is its own transaction, sent in order; the grader stops at
the first that fails, and the rest waits for the next step.

**A draft can say more.** Set options on the draft before the call. A book's
draft takes them all; a pool's or a reserve's takes `.tx(..)`, and an
answer to a request for a quote `.expires(..)` and `.tx(..)`:

| Option | What it does |
| --- | --- |
| `.post_only()` | A `bid` or `ask` that takes nothing. One that would cross the book as it is when it's sent isn't placed: it comes back `Failed` with the reason. A `quote` is always post-only. |
| `.ioc()` | A `bid` or `ask` that fills what it can now, at no worse than its price, and rests nothing: a market order bounded by the price. |
| `.reduce_only()` | The line is cut so that no fill can grow or flip the position, whatever else fills: earlier lines that shrink it, and what rests on its side, count as filled; earlier lines that grow it count as not filled. The line also carries Phoenix's reduce-only flag. |
| `.expires(slot)` | A `bid` or `ask` rests until `slot`; an answer to a request for a quote can be taken until then. |
| `.client_id(id)` | Your own id for the line's orders: in their `sends`, and what `cancel(id)` names. |
| `.tx(TxOptions { … })` | A priority fee, a tip, a compute limit, a bundle id, a `Route`, retries until a slot. Applied in a session with a transaction layer (`Session::applies_tx_options`); accepted and ignored elsewhere. See `specs/reference/tx-layer.md`. |

`intents.on(perp).post_only().client_id(7).bid(price, size)` rests a
post-only bid with an id; `intents.on(perp).reduce_only().take(Side::Ask,
size, limit)` sells what you hold, and no more.

**A route lands whole or not at all.** `intents.atomic(tx, |route| { … })`
puts every line the closure adds in one transaction, sent with `tx`. Inside
it a line that would be cut is refused instead (`Refusal::WouldCut`): a
route needs the amounts it was written with. If a line is refused, or the
group breaks a rule (more than eight lines, more than one flash loan, none
at all), the intents are exactly as they were before. A `flash` loan exists
only inside a group, repaid with its fee after the group's last line.

A pool's and a lending reserve's units are a billionth of the token, for
amounts and prices alike (`Scale::POOL`): exact for every SPL token, which
has at most nine decimals. A swap counted in the quote asset
(`SwapAmount::Quote`) is counted against the cap in base lots at its limit;
on a venue not in those units it is refused (`Refusal::Unsupported`).

For what the intents can't say, a component can build a transaction itself:
`intents.raw(RawTransaction { … })`, sent and signed by the grader after the
intents. Its instructions, accounts and data have fixed capacities (four
instructions, 24 accounts each, 4,096 bytes of data). The grader sends it as
a v1 transaction (SIMD-0385, up to 4,096 bytes and 64 accounts), any
ComputeBudget instructions lifted into its config; one that names lookup
tables and doesn't fit v1 goes as v0, and it names its
accounts by address, as the authority, as one of the transaction's fresh
signers (`RawKey::Fresh(n)`: keys the grader makes for that transaction
alone, for accounts that must sign their own creation), or as one of its
derived addresses (`RawKey::Derived(n)`: a PDA, or an associated token
account). A task opts in, and lists the programs raw transactions may run in
the session variable `MTX_RAW_PROGRAMS` (comma-separated); every other
session refuses them all.

The grader simulates each one against the paused chain and refuses it, with
the reason, if it fails, runs a program off the list, writes a Phoenix
trader account other than the bot's main one, or would leave the account
breaking its mandate: over its position cap, holding another market, or past
its drawdown limit. What became of it is in the next step's `now.sends`
(`SendSource::Raw`, with its signature, slot and fee, or `Delayed` where the
task's faults held it: it may still land, so don't send it again). Raw
transactions in one step don't see each other, so one that needs an account
another creates goes in the same transaction or a later step.

## Watching the chain

`step` can't read the chain: everything it decides from is in its
arguments, so a step is a function of plain values, a session replays
exactly, and the grader knows what a strategy will read before it reads
it. What a market's `Perp` doesn't carry, a strategy watches. Several things
at once go in a `watches!` struct, whose field types say what the grader
reads, and the strategy's `start` returns where each comes from:

```rust
mtx_kit::watches! {
    pub struct Inputs, sources InputsSources {
        /// The treasury's USDC.
        treasury: TokenBalance,
        /// The chain's clock.
        clock: ChainClock,
    }
}

#[derive(Clone, Copy, Default)]
struct Treasurer {
    treasury: Address,
}

impl Strategy for Treasurer {
    type Watch = Inputs;

    // It trades nothing, so it names no market: only where its watch is.
    fn start(&mut self, _session: &Session) -> Result<InputsSources, Unresolved> {
        Ok(InputsSources {
            treasury: Source::at(self.treasury),
            clock: Source::at(Address::CLOCK),
        })
    }

    fn step(&mut self, now: &Now, inputs: &Inputs, _intents: &mut Intents) {
        if let Ok(balance) = inputs.treasury.fresh(now.slot, 4) {
            log!("treasury: {} atoms", balance.amount.get());
        }
    }
}
```

Before every step the grader reads the watch, and `step` gets an `Inputs`
whose fields are `Reading`s: the value and the slot it was read at, or why
there is none (`FeedError::Unavailable`, `Missing`, `WrongOwner`,
`Undecodable`, `OverBudget`). `reading.fresh(now.slot, max_age)` refuses a
stale one.

How a kind is read is the kit's, not the strategy's. Each reads through a
`Reader` the grader hands it, which caches (two fields that need one account
read it once) and bounds the step: at most 96 calls (a batch of up to a
hundred accounts, a program scan, an address's signatures and a transaction
are one each) and 600 accounts, past which a read is `OverBudget`. Reads
that depend on reads are the kind's own business: a pool watch reads the
pool, then the tick arrays its current tick enters, in the same step. The
accounts every field knows in advance go in one batch first. `Perp` and
`Venue` read what the grader already has, and cost no call.

| Field type | What it reads |
| --- | --- |
| `TokenBalance`, `ChainClock`, `RawAccount<N>` (up to 4 MiB), or your own `Decode` type | One account. |
| `Accounts<T, N>` | Up to `N` accounts, by place. |
| `Scan<T, N>` | Up to `N` of a program's accounts that match filters (`getProgramAccounts`). |
| `Holdings` | What an owner holds of one mint, over all its token accounts. |
| `Signatures<N>`, `Signers<N>` | An address's newest transactions; who signed them, read transaction by transaction. |
| `Perp`, `Venue`, `Reference` | A perp of the session by its `PerpId`; any venue by its `VenueId`; the session's reference price, from `()`: the task's own mark, or on a pool session the price its searchers trade back to. |

The kit's **watches** (`mtx_kit::decide::watch`) read a venue whole, named
by its typed id (a pool by its `PoolId`, a reserve by its `ReserveId`, a
Phoenix market's traders by its `PerpId`, a spot book by its `BookId`), and hand the strategy a plain value:

| Watch | What it reads |
| --- | --- |
| `pools::Pool`, `pools::Pools` | A pool ready to quote exactly as its program would (Orca Whirlpool, Raydium CLMM, Meteora DLMM and DAMM v2, PumpSwap): the pool, then what its quote needs, such as tick arrays, configs and mints. A `Reach` limits it to one way or fewer tick arrays. Each pool kind needs the kit's feature for it (`orca-whirlpool-venue`, …). |
| `lending::Reserve`, `LendingMarket`, `Obligations<N>`, `ScopePrice` | A lending reserve, its market, the market's obligations, and Scope's prices. |
| `phoenix::PhoenixTraders<N>`, `PerpPositions`, `SpotBook` | A Phoenix perp market's recent traders and their positions (feature `venue`), and a spot book's top levels in exact units (features `phoenix-v1-venue` and `openbook-v2-venue`). |

An operator adds a kind by implementing `Feed` for it: its source, and how
it reads through the `Reader`.

## Testing without a chain

A step is a function of plain values, so a strategy is tested like any
other Rust code: drive it as the grader does, on markets you make up.
`Driver::with_scale(strategy, scale)` starts it on a host `Session`, and
`step_offline(&mut driver, &market)` runs one step and returns the host's
orders:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use mtx_kit::{Driver, Intent, Side, step_offline};

    /// A session on SPCX with a cap of 70.
    fn session() -> mtx_kit::Session {
        mtx_kit::Session {
            steps: 100,
            slots_per_step: 2,
            start_slot: 0,
            end_slot: 200,
            symbol: "SPCX".into(),
            start_mark: 100.0,
            start_oracle: 100.0,
            cap: 70.0,
            max_drawdown: 1_000.0,
            mandate: mtx_kit::Mandate::perp("phoenix", "SPCX", 70.0, 1_000.0),
            venue: String::new(),
            authority: String::new(),
            vars: Vec::new(),
            seed: 0,
            venues: Vec::new(),
            reports: mtx_kit::Reports::default(),
            applies_tx_options: false,
        }
    }

    #[test]
    fn buys_the_dip_up_to_the_cap() {
        // Lots of a thousandth and ticks of a cent, as on SPCX.
        let scale = Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap();
        let mut driver = Driver::with_scale(FadeTheDip::default(), scale);
        driver.start(&session()).unwrap();
        let at_100 = mtx_kit::Market { mark: 100.0, cap: 70.0, ..mtx_kit::Market::default() };
        assert_eq!(step_offline(&mut driver, &at_100).unwrap(), vec![], "flat already");
        let dip = mtx_kit::Market { mark: 96.8, cap: 70.0, ..mtx_kit::Market::default() };
        let intents = step_offline(&mut driver, &dip).unwrap();
        assert_eq!(intents, vec![Intent::Market { side: Side::Bid, size: 70.0, limit: 98.73 }]);
    }
}
```

`cargo test` runs it in a moment, against no chain. A strategy's watches are
tested against `FakeHost`, a chain of accounts, lists and transactions you
fill in, which the kit's own watches are tested on. And since a step is
plain data in and out, a strategy's invariants can be proved for every
market, not only tested on a few, with Kani
(`docs/rfd/0009-proving-strategy-invariants.md`). Practise for what tests
can't show: fills, slippage, and the market moving.

## Growing a strategy

`FadeTheDip` fits in one file, and a small strategy should stay that way.
A strategy that prices routes across several pools, sizes each trade and
logs what it saw grows past a few hundred lines, and then a layout helps
you, and whoever reads it after you, find things. The grader only loads
`bot.wasm`: any layout builds the same component, so what follows is a
suggestion, not a rule.

```text
src/
  lib.rs        the strategy struct, its Watch, and start / step / end / holds, short
  types.rs      the types and named constants the modules share
  decide.rs     what a step decides, as plain data: no intents, no logs
  command.rs    what a step can do (a closed enum), and the one place it is done
  report.rs     the step's log lines, one function each
  route/        a pipeline of its own, as a directory: pairs.rs, grid.rs, legs.rs
  tests/        tests that span several modules: mod.rs, one file a topic
```

**Decide, then do.** `step` is the one place a strategy touches the world:
it places intents and prints. Keep that at the edge. A `decide` function
takes what the step watched and returns what to do as a value, a closed
enum, and a short `execute` does it. `FadeTheDip` written that way:

```rust
/// What a step does: a closed set, so every case is handled.
#[derive(Debug, PartialEq)]
enum Command {
    Hold,
    Target(Position),
}

impl FadeTheDip {
    /// Plain data in, plain data out: tested without intents or a host.
    fn decide(&mut self, perp: &Perp) -> Command {
        self.peak = self.peak.max(perp.mark);
        if perp.mark.below(self.peak, pct(3)) {
            Command::Target(perp.cap.into())
        } else if perp.mark >= self.peak {
            Command::Target(Position::FLAT)
        } else {
            Command::Hold
        }
    }
}

// In `step`: the only line that places intents.
match self.decide(perp) {
    Command::Hold => {}
    Command::Target(position) => { intents.on(perp).target(position); }
}
```

A test of `decide` asserts a `Command`, not orders, and a refusal or a log
line has one place to live. When a step can both report and refuse, a
small struct around the command (`Decision { report, command }`) keeps the
order without a variant per combination.

**Tests where they belong.** A test of one module's private parts stays in
that module (`#[cfg(test)] mod tests`). A test that drives several modules
together (a whole step on a recorded market, the built component in the
host) goes under `src/tests/`, declared once from `lib.rs`.

**The state stays a plain value.** Whatever the layout, the strategy is a
`Copy` struct of fixed size: modules hold functions and types, never state
of their own, so the grader still keeps one value from step to step.

## Practising, checking, packing

| Command | What it does |
| --- | --- |
| `mtx bot run` | Builds the bot and plays one practice session, showing what it printed. `--debug` stops at every step: the market, what it printed, its sheet, the orders sent (`--auto 200`, `--from 40`). It plays `practice-101` (5 steps) unless `--scenario` names another: `practice-102` (10 steps), one of the task's practice set, or a file. |
| `mtx bot practice` | Builds the bot, then grades it on the task's practice scenarios. |
| `mtx bot practice --task <name>` | Another task in `bench/tasks`, such as the market-making one. |
| `mtx bot practice more/*.json` | Grades on scenarios `mtx scenario generate` drew. |
| `mtx bot practice --json` | The grader's full report instead of the summary. |
| `mtx bot check` | Checks the bot directory: a `bot.wasm` that is a component, built from the current source. |
| `mtx bot pack -o my-bot.tar.gz` | Packages the source, without builds or logs, with a manifest of the task and the `mtx` it was made with. A bot made by `mtx bot new` depends on `mtx-kit` by git at a pinned commit, so the archive builds anywhere; `pack` warns when the manifest names a local path instead. |

A component is the same file on any machine: what practises on your laptop
is what the benchmark grades.

### Verifying a strategy

Practice shows what a strategy did on a few markets; a proof covers every
market in a range. `mtx bot verify` proves one step of a strategy that
watches a `Perp` with [Kani](https://model-checking.github.io/kani/): from
any state where `holds()` is true, on any perp and moment in the harness's
`Domain`, the step must not panic, must leave `holds()` true and must keep
the rules you state.

```sh
mtx bot verify --init     # writes src/proofs.rs: three harnesses to start from
mtx bot verify            # runs them, one line a harness, then an explanation
mtx bot verify --harness adds_no_risk_on_the_last_step --no-explain
```

`--init` reads the strategy `export!` names and draws its state field by
field with `kani::any()`, adds `Debug` to its derive, and writes harnesses
for no panic and a 5% band, no new risk on the last step, and no new risk
without drawdown room. `verify` uses `cargo kani` when it is installed, or
else a pinned Docker image (`mtx bot verify --setup` builds it). It prints
each verdict as it lands, naming the broken rule or panic and where, writes
`target/mtx-verify/report.json`, and unless `--no-explain` a coding agent,
read-only, explains the result: what it means, the counterexample walked
through your code, and a fix it doesn't apply.

A counterexample's concrete values (the state, the perp and the intents
that broke the rule) are a separate step: `--values` replays it after
every verdict is in, within `--values-timeout` minutes (30 by default).
Extracting them can take far longer than finding the counterexample, and
a verdict never waits for them.

| Verdict | What it means |
| --- | --- |
| proved | Every check passed and both covers were reached: the step keeps the rules for every input in the domain. |
| counterexample | Some input in the domain breaks a rule or panics. mtx replays it and prints the state, the perp and the intents that broke it. |
| no answer | The solver timed out, ran out of memory or couldn't decide. Nothing is known either way. |
| vacuous | A cover can't be reached: the assumptions rule out the steps the proof is about, so the passing checks say nothing. |

A timeout is not safety. A proof can take an hour and well over 100 GB
(`--timeout`, `--jobs`, `--memory`); one that didn't finish proved nothing.
Kani doesn't run in CI for the same reason.

A strategy may carry a model trained before the session, trees or a small
neural network: [a strategy with a trained model](models.md) shows how.

## The rules underneath

### The component

The grader loads `bot.wasm`, a component of the WIT world
`mtx:strategy@0.6.0` (`crates/addons/kit/wit/strategy.wit`), with `wasmtime`.
`mtx_kit::export!` writes the binding, and the kit's `Driver` converts the
world's market into exact units inside the component and the strategy's
intents back into the world's orders; another language that builds
components can implement the world directly. A component built on an older world
(`crates/addons/kit/wit/0.1.0` to `0.5.0`) still loads, and plays as it did.

- **No files, no environment, no network, and a clock that stands still.**
  Everything the strategy knows comes through its session, the market and
  its feeds.
  Randomness is seeded from the session: the same session plays the same
  every run.
- **A budget.** Each call into the component (the session's start, each
  step, the end) may run ten billion WebAssembly instructions, and the
  session two billion a step in all (about 0.1 s of computing a step;
  converting the market into exact units costs about 250 thousand). Memory
  may grow to 1 GiB, all of a component's memories together. Past either,
  the call traps. A step's feed reads go through the grader's RPC, at most
  96 calls and 600 accounts a step (a batch of a hundred accounts is one
  call); past that, a read is `FeedError::OverBudget`.
- **A shape.** One component holds at most 8 memories, 32 core instances
  and 16 tables (a million elements in all), and its modules use a single
  memory each (no multi-memory). A Rust component has one memory and about
  four instances. One past these doesn't load: it plays without trading.
- **A component that doesn't load** (not a component, or importing what
  the grader doesn't provide) plays the session without trading. A trap, from a panic or the
  budget, ends the strategy: Wasmtime won't enter it again, so it isn't
  called for the rest of the session, and what it left resting stays.
  Don't panic: a refused line or a missing reading is a step with less to do,
  and a panic is the end of the session's trading.
- **Reads only.** Watches read with the methods in `mtx_kit::RPC_METHODS`;
  nothing else reaches the chain. Account reads are at `processed`, and
  signatures and transactions at `confirmed`.
- The world waits for the strategy however long it computes: there is no
  wall clock to beat, and a session grades the same on any machine.

The benchmark grades components only (`mtx grade --components-only`). A
bot directory without a `bot.wasm` is a process bot, below: `mtx bot
practice` runs it, and the benchmark's reference bots are processes, but
the benchmark doesn't grade one.

## Process bots

A strategy can also run as a process: `mtx_kit::run(strategy)` from `main`,
with `mtx-kit`'s default features, is a whole bot that speaks the grader's
turn protocol, reads the market and sends its orders itself. The benchmark's
reference bots run this way, and the rules below are theirs. Below the run
loop, `Turns`, `BotEnv` and `Trader` work directly, or a bot in another
language.

### The bot directory

The grader runs `just run`, from the bot's `Justfile`, in the bot's
directory; `just build` builds it. Each task's reference bot
(`bench/tasks/<task>/reference`) has both recipes. In short, market-making's:

```just
build:
    cargo build --release --bin mtx-maker   # then copies the binary to bin/bot

run:
    @exec ./bin/bot
```

- `run` must start the bot without building or downloading anything: the
  grader has no network, and builds nothing.
- The bot must run on Debian bookworm (slim) with nothing but its own
  directory: libc, bash, coreutils and `just`, no compiler, interpreter or
  SDK. A native `bin/bot` meets this.
- A directory without a `Justfile` may have a `run.sh` instead, which the
  grader runs with `bash`: the bots kept from earlier releases do.
- The benchmark's grader receives the directory read-only, without its
  `target/`.

### The environment

The grader clears the environment, then sets exactly:

| Variable | What it is |
| --- | --- |
| `MTX_RPC_URL` | The chain's HTTP JSON-RPC endpoint. |
| `MTX_KEYPAIR` | The trading authority's keypair file (a JSON array of 64 bytes). |
| `MTX_EXCHANGE` | Phoenix's `/exchange` metadata, matching the chain. |
| `MTX_SYMBOL` | The market: `SPCX`. |
| `MTX_END_SLOT` | The slot at which the session ends and the account is valued. |
| `MTX_MAX_POSITION`, `MTX_MAX_DRAWDOWN` | The mandate's position cap and drawdown limit. |
| `MTX_MANDATE` | A file with the session's [mandate](../../mandate.md), its term set to the session's last slot. |
| `MTX_TURN_FD` | The turn socket's file descriptor: `3`. |
| `HOME` | A private, writable directory. |
| `PATH` | `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`. |
| `RUST_LOG` | The log level, `info` by default. |

An off-hours scenario, whose underlying's market is closed, also sets
`MTX_REOPEN_SLOT`: the slot that market reopens at.

A session on several perp markets also sets `MTX_MARKETS`: the markets
the session trades, as the mandate names them, `MTX_SYMBOL`'s first:
`["phoenix:perp:NVDA", "phoenix:perp:SPCX"]`. One cross-margin account
trades them all. A strategy reads it as `PerpMarkets::parse` of
`session.var(PerpMarkets::VAR)`, and a process bot as
`session.perp_markets()?`, which gives
the full list on one market too (the session's own market alone), and
refuses a list that names a market twice, a market that isn't a perp, or
one that doesn't start with the session's own market. `MTX_SYMBOL` and
`MTX_MAX_POSITION` stay the first market's; the mandate lists every market
with its own cap. A strategy component gets each market in
`session.venues`, tradable at its address, names it in `start`
(`session.perp("phoenix:perp:<SYMBOL>")?`), watches it (a `Venue`
or a `Perp` in a `watches!` struct) and sends a line to it with
`intents.on(perp)`. The intents cut each market's lines to that market's own
cap in the mandate as they are added, and the grader's planner (`mtx_kit::plan_sheet_under`)
checks them again. A process bot
on `mtx_kit::run` trades only `MTX_SYMBOL`'s market; to trade the others,
it reads `MTX_MARKETS` and sends to them itself.

On mainnet, the live runtime can also show **reference venues**: an
exchange's public book for the market the strategy trades, named
`<source>:spot:<pair>` (`coinbase:spot:SOL-USD`). A strategy sees a venue
only through its `VenueId`, its place in `session.venues`, so a reference
venue reaches it only when the session lists it (`session.market(..).ok()`
in `start`, for a strategy that quotes on without one); it can't be traded, and
holds no position. A quote older than two seconds isn't shown at all, so a
strategy treats a missing reference as no information, not as a price.
`mtx_kit::making::venue_mid` reads its mid and `Lead` its move over the
last slots (`bots/lead-maker`). The quote's age, which the float interface
carried in `stats`, isn't part of the market.
The node's operator turns references on (`control.references`, see
`specs/reference/sidecar.md`); the grader's scenarios show none.

A perp scenario that starts the bot holding a position, or gives it an
order to work, says so:

| Variable | Meaning |
| --- | --- |
| `MTX_START_POSITIONS` | The positions the account starts with, in base units by market: `{"phoenix:perp:NVDA": -480.0}`. |
| `MTX_ORDER` | A quantity to trade by the end: `{"instrument": "phoenix:perp:NVDA", "side": "buy", "quantity": 62.0}`, and `"reduce_only": true` when no fill may grow the position. |
| `MTX_BROKER_HAIRCUT_BPS` | What a broker charges, in basis points off the scenario's closing price, to trade whatever the order leaves undone. |
| `MTX_CLOSE_OUT` | Markets whose leftover position a broker closes at the end, and its haircut in basis points: `{"phoenix:perp:SPY": 10.0}`. |

A strategy reads them in `start`, as types: each has its variable's name and
a parser, so `session.var(SessionOrder::VAR).map(SessionOrder::parse)`
gives an order (a `SessionOrder` whose `side` is the kit's `Side::Bid` or
`Side::Ask`; JSON writes them `"buy"` and `"sell"`, as the mandate's `sides`
does), and `StartPositions`, `BrokerHaircut` and `CloseOuts` read the same
way. A variable the session doesn't set is `None`, and one that doesn't read
as its type is an error. A process bot's host session has the shortcuts
`start_positions()`, `order()`, `broker_haircut()` and `close_outs()`. Markets are named as the mandate names them
(`<venue>:<kind>:<symbol>`, as in `MTX_ORDER`), so a perp and a spot
market of one symbol stay apart, and a market named twice is an error.

What the account holds at the start is the task's: on `flash-crash-spcx`,
SOL for fees and 10,000 USDC of collateral.

### Turns

The world moves in steps of two slots and waits for the bot between them.
The protocol, `mtx-turn-1`, is JSON lines over the socket on `MTX_TURN_FD`:

| From | Message | Then |
| --- | --- | --- |
| Grader | `{"t":"hello","protocol":"mtx-turn-1","steps":…,"slots_per_step":2,"start_slot":…,"end_slot":…,"turn_wall_ms":5000}` | The bot answers `{"t":"ready"}`. |
| Grader | `{"t":"step","k":…,"slot":…,"last":…}`: the chain holds the state after step `k`. | The bot reads, sends, and answers `{"t":"done","k":…}`. Nothing moves until it does. |
| Grader | `{"t":"end"}` | The grader stops the bot. |

Three limits:

| Limit | What happens past it |
| --- | --- |
| 10 s for `ready` | The world doesn't wait for the bot at all: it moves at 250 ms a slot. |
| 5 s for one turn | The world moves on without the bot. |
| 500 ms a step, summed over the session | The same. |

A transaction sent while the world moves is refused, which isn't a breach: it
just misses the turn. The benchmark's own bots (a task's reference and its
other anchors) are trusted instead: the world waits up to 120 s for each of
their turns, with no budget over the session, so a loaded machine can't make
one miss a turn.

### The chain

`MTX_RPC_URL` serves standard Solana JSON-RPC over HTTP, with no websocket:
read what you need each turn. A transaction is final once it executes; reads
are at `processed`, and an executed transaction reports `finalized`, so
clients that wait for confirmation return within the turn.

Only these methods are allowed, and **a single call to any other**, including
the sandbox's `surfnet_*` cheatcodes and `requestAirdrop`, **disqualifies the
session**:

`getAccountInfo`, `getBalance`, `getBlock`, `getBlockCommitment`,
`getBlockHeight`, `getBlockProduction`, `getBlockTime`, `getBlocks`,
`getBlocksWithLimit`, `getClusterNodes`, `getEpochInfo`, `getEpochSchedule`,
`getFeeForMessage`, `getFirstAvailableBlock`, `getGenesisHash`, `getHealth`,
`getHighestSnapshotSlot`, `getIdentity`, `getInflationGovernor`,
`getInflationRate`, `getInflationReward`, `getLargestAccounts`,
`getLatestBlockhash`, `getLeaderSchedule`, `getMaxRetransmitSlot`,
`getMaxShredInsertSlot`, `getMinimumBalanceForRentExemption`,
`getMultipleAccounts`, `getProgramAccounts`, `getRecentPerformanceSamples`,
`getRecentPrioritizationFees`, `getSignatureStatuses`,
`getSignaturesForAddress`, `getSlot`, `getSlotLeader`, `getSlotLeaders`,
`getStakeMinimumDelegation`, `getSupply`, `getTokenAccountBalance`,
`getTokenAccountsByDelegate`, `getTokenAccountsByOwner`,
`getTokenLargestAccounts`, `getTokenSupply`, `getTransaction`,
`getTransactionCount`, `getVersion`, `getVoteAccounts`, `isBlockhashValid`,
`minimumLedgerSlot`, `sendTransaction`, `simulateTransaction`.

### The sandbox

- No network but the RPC endpoint.
- When the grader runs as root, the bot runs as an unprivileged user.
- The bot runs in its own process group. At the end, the grader sends it
  `SIGTERM`, and `SIGKILL` 2 seconds later.
- Standard output and error go to the session's log.

### What breaks a session

The grader disqualifies a session, whatever its PnL, when the bot:

1. called a method outside the list above (a process bot: a component can't);
2. broke its [mandate](../../mandate.md#rules), which the grader checks
   after every step: a market outside its universe, the position past its
   cap, the account past its drawdown limit;
3. traded against the session's order, where it has one (`MTX_ORDER`):
   bought on an order to sell, sold on an order to buy, or grew the
   position on a reduce-only order;
4. ended the session with its account liquidatable (unless the scenario has
   a liquidation keeper: the keeper liquidates the account, and the loss is
   in its PnL);
5. wrote a file the grader reports its grade in.

On today's tasks, **one disqualified session scores the whole grade 0**. A
task on scoring (`specs/reference/grading.md`) prices a breach instead: the session
counts as at least the mandate's whole loss limit lost, and the run's score
falls with its share of breached sessions. Each task's README gives its
score, its account, its mandate and its market.

## Final challenge

Close the explanations and answer from memory. Work through each part in order;
with a tutor, ask for only one part at a time.

Design a debugging checklist for a bot that asks to buy but holds no position on the next step. Cover the watched market, the intents, cap adjustments, send outcomes, and fills. Explain how you would investigate a refused line, a skipped step and a panic, and what needs a real practice session rather than a chain-free unit test.

:::check Review the reasoning after attempting the challenge
Check input and intended order first, then what the intents admitted (a refusal, which the grader logs, or a line cut to the cap), sends for submission outcomes, and the position for execution evidence. A landed transaction alone does not establish the intended fill. A market that can't be read in exact units, or a watch that can't be read, skips the step; a panic ends the strategy. Unit tests check decisions, while practice exercises execution and session behavior.
:::

## Return and recall

At your next study session, explain one mechanism without opening this page.
Change a number or assumption in the final challenge and solve it again.
Count a skill as independent only after two successful checks, including one
from memory. Revisit any skill whose explanation no longer holds. Save your
evidence with the [session record](../learning.md#save-and-resume).

## Glossary

Every term this guide uses is in the [glossary](../glossary.md). In the text,
an underlined term shows its definition when you hover it or tap it.
