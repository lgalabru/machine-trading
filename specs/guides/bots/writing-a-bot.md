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
`guard.rs`) and `mtx-kit` (`crates/kit`).

## Learn this guide

Use the [learning method](../learning.md) to work one question at a time.
Answer the diagnostic before reading the explanations below. Unknown is a useful
starting point; write your reasoning rather than guessing.

### Starting questions

1. What belongs in `init` rather than `decide`, and what belongs in the state?
2. Why is a submitted order sheet not a record of completed fills?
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

Trace one order from the sheet through the next market observation. Identify the send result, position, and notes you would inspect. In a local test, exercise a failed decision as well as a successful one. Compare the resulting behavior with the guide’s error and sandbox rules.


:::glance
- **You write:** a `Strategy`: a pure function from its state and the market to orders
- **It counts:** in whole lots, ticks and atoms, never in floating-point dollars
- **The grader does:** the market reads, your declared reads, sending your orders, signed with the session's key
- **Your orders are:** lines on a sheet, each cut to the mandate's cap as you add it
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

`mtx bot new` lists each file it makes, checks the toolchain and offers to
install the `wasm32-wasip2` target if it's missing; `--template
first-strategy` starts from the tutorial's strategy instead of the starter,
and `--yes` asks nothing. The strategy is in `src/lib.rs`, and `just build` (the bot's `Justfile`)
builds it into `bot.wasm`. `mtx bot practice` builds it, runs the same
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

#[derive(Default)]
struct FadeTheDip;

impl Strategy for FadeTheDip {
    /// The highest mark seen so far.
    type State = Ticks;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Ticks, ()) {
        (session.start_mark, ())
    }

    fn decide(&self, peak: &Ticks, market: &Market, _: &(), sheet: &mut Sheet) -> Ticks {
        let mark = market.prices.mark;
        let peak = (*peak).max(mark);
        let cap = SignedLots::long(market.limits.cap);
        // A refusal (already there, no room under the cap) is a step with
        // nothing to do.
        if mark <= peak.down_by_ceil(Bps::of(300)) {
            let _ = sheet.target(cap, Pace::default()); // be long the whole cap
        } else if mark >= peak {
            let _ = sheet.target(SignedLots::ZERO, Pace::default()); // back to flat
        }
        peak
    }
}

mtx_kit::export!(FadeTheDip);
```

`export!` makes the strategy the component; it needs a `Default` strategy,
which the grader starts from. The strategy holds no mutable fields: what it
carries from one step to the next is its **state**, here the peak, which
`init` sets and `decide` returns. Everything is in the venue's whole units:
the mark in **ticks** (a cent on SPCX), the cap and positions in **lots** (a
thousandth of an SPCX), the dip in basis points.

`decide` never sends anything itself. It adds lines to the sheet, and each
line is cut to the cap as it is added, so what `target` returns is what will
be sent, after `decide` returns:

| Step | SPCX | `decide` asks for | The sheet holds | Position after |
| --- | --- | --- | --- | --- |
| 10 | $100.00 | flat | nothing: already flat | 0 |
| 40 | $96.80 | `target(70 SPCX)` | one market buy of 70 SPCX, at no more than $98.73 | 70 |
| 41 | $96.50 | `target(70 SPCX)` | nothing: already there (the sheet refuses with `AtTarget`) | 70 |
| 60 | $100.10 | `target(0)` | one market sell of 70 SPCX, at no less than $98.10 | 0 |

Each order may fill up to 2% from the mark, rounded to a whole tick the
tighter way: 9,680 × 1.02 = 9,873.6 ticks, so a buy at no more than 9,873
($98.73); 10,010 × 0.98 = 9,809.8, so a sell at no less than 9,810
($98.10). `Pace::default()` trades it all in one order; a `Pace` with a
`slice` splits a large trade into orders a transaction's compute budget can
carry, `per_step_max` spreads it over steps, and `participation` holds it to
a share of the tape.

## What the grader does

Over one session:

| When | The grader | Your hook |
| --- | --- | --- |
| At start | Loads `bot.wasm`, reads the session and its mandate. | `init(&Session)`: the first state, and where each feed comes from. |
| Every step | Reads the market in exact units, then your feeds: each field reads what its type needs, reads that depend on reads included. | |
| | Hands you the market, the feeds and an empty sheet. | `decide(&State, &Market, &Feeds, &mut Sheet) -> State`: fill in the sheet, return the next state. |
| After `decide` | Sends the sheet's lines in order, and moves the world on. | |
| At the end | Ends the session after its last step. | `end(&State, Option<&Market>)`, optional. |

`decide` can't fail: a line the sheet refuses is a step with less to do,
and the refusal says why (`Refusal::NoRoom`, `AtTarget`, …). If the market
can't be read in exact units (a price that isn't a number), the grader skips
the step. If a feed can't be read, the step goes on and the feed says so
(`FeedError::Unavailable`, `Missing`, …). What the strategy prints
(`println!`, `eprintln!`, or `log`) goes to the session's log, up to 1 MiB a
call; `mtx bot run` shows it.

`Session` holds what doesn't change: the clock (`steps`, `slots_per_step`,
`start_slot`, `end_slot`), the `symbol`, the `limits` (the cap and the
drawdown limit, in lots and atoms) and the full `mandate`, the mark and
oracle at the start, the `scale` that converts the venue's units to and from
dollars and base units, every venue as `venues` (`session.venue("phoenix:perp:SPCX")`
gives its `VenueId`), the venues' metadata as text (`metadata`: Phoenix's
`/exchange` response, which `mtx_kit::venue::PhoenixVenue` reads), the
trading key (`authority`), what the steps report (`reports`), the task's
variables (`var("MTX_REOPEN_SLOT")` on an off-hours task) and a `seed`.
`init` is where names and text become the indices and numbers the state
keeps.

## The market

`Market` is a plain value, read before each step, in the venue's whole
units. It holds no text and nothing on the heap: every list has a fixed
capacity, and says how many entries didn't fit (`dropped()`).

| Field | What it is |
| --- | --- |
| `clock` | The step (`step`, from 0), the chain's `slot`, the `steps_left`, and `is_last()`. |
| `prices` | Phoenix's `mark` (which values your account), `oracle` and `index` in ticks, rounded to the nearest; the book's `best_bid` and `best_ask`, if it has them; and the same three prices finer than a tick (`mark_precise`, …, as `PreciseTicks`), for signals measured in basis points. |
| `account` | Your `position` (signed lots, positive long), what you have resting (`resting_bids`, `resting_asks`: every bid and ask placed since your last cancel or quote, filled or not), and your `pnl`, `peak_pnl` and `drawdown` in atoms (micro-USD): an estimate that leaves out fees, funding and slippage, which the grader counts. |
| `limits` | The mandate's cap (70,000 lots: 70 SPCX) and drawdown limit, each rounded the strict way. |
| `venues` | Each of the session's markets that the step read, yours first, in its own units: its best bid and ask, its book (`depth`) where the session reports it, your position, open orders, liquidity positions and lending account there, and its cap. `market.venue(id)` finds one by its `VenueId`. |
| `tape`, `fills` | Every trade since the last step on every venue, and your own among them: empty where the scenario reports no tape, as SPCX's sessions don't. |
| `sends` | What became of each line and raw transaction of your last sheet: its place, venue and client id, its state (`Landed`, `Failed`, `NotSent`, `Delayed`, `Expired`, …) with its signature where it ran, the host's reason as short text (`reason`), and slot, fee and tip where the session knows them. |
| `rfqs` | Requests for quotes open at this step, one-sided or two-way, each with the id an answer names. |
| `fees` | The fee market (recent priority fees, the tip floor, the next leaders), in a session with a transaction layer. |
| `trigger`, `pending` | On a trigger step, the transaction the step ended right behind; on a live step woken by pending intents, the intents. |
| `unix_timestamp` | The world's clock, when the scenario reports it. |

And one helper: `drawdown_room()`, how far you are from the drawdown limit
on the estimate. The cap needs none: the sheet keeps it.

## The order sheet

`Sheet` holds what you want sent, at most 32 lines and two raw
transactions. Each method adds a line and returns what it admitted, or
refuses and adds nothing:

| Call | What the line is |
| --- | --- |
| `target(position, pace)` | Market orders toward `position` (signed lots), at no worse than the mark moved by `pace.slippage`, paced by `per_step_max`, `slice` and `participation`. |
| `quote(bid, ask, size)` | Cancels your resting orders, then rests a post-only bid and ask of `size`: three lines. |
| `buy(size, limit)`, `sell(size, limit)` | A market order, filling no worse than `limit`. |
| `bid(price, size)`, `ask(price, size)` | A resting order. |
| `reduce(side, size, limit)` | A market order that only brings the position back toward flat. |
| `cancel_all()` | Cancels every resting order. |

These act on your own market. `sheet.on(venue)` gives a **draft** for any of
the session's venues, with the same calls and the rest: `cancel(client_id)`,
`swap(side, SwapAmount, limit)`, `add_liquidity`, `remove_liquidity`,
`deposit`, `withdraw`, `borrow`, `repay`, `liquidate`, `flash`,
`push_price`, `respond(rfq, bid, ask, size)` and `cycle(digest)`.

**The cap is kept as you write.** Each line is cut so that no fill can take
the venue's position past its cap, counting every order you have resting,
and every earlier line on the sheet, as filled. A cancel, or a quote, which
cancels first, clears what was resting. In SPCX, at a cap of 70:

| You're at | You ask for | What the sheet admits |
| --- | --- | --- |
| 0 SPCX | `target(500 SPCX)` | a buy of 70 |
| +60 SPCX | `quote($99, $101, 20 SPCX)` | a bid of 10 (60 + 10 = 70) and an ask of 20 |
| 0 SPCX | `bid($99, 50)`, then `bid($98, 50)` | bids of 50 and 20 |
| 0 SPCX, bids of 40 resting | `buy(50, $101)` | a market buy of 30 |
| 0 SPCX | `buy(50, …)`, then `buy(50, …)`, then `buy(…)` | 50, then 20, then `Err(Refusal::NoRoom)` |

What a call returns is what goes out: there is no later step that cuts it.
The grader's own planner still checks every order behind the sheet, as the
mandate's audit checks the account; on a sheet's lines it has nothing to
cut. Each order is its own transaction, sent in order; the grader stops at
the first that fails, and the rest of the sheet waits for the next step.

**A draft can say more.** Set options on the draft before the call:

| Option | What it does |
| --- | --- |
| `.post_only()` | A `bid` or `ask` that takes nothing. One that would cross the book as it is when it's sent isn't placed: it comes back `Failed` with the reason. A `quote` is always post-only. |
| `.ioc()` | A `bid` or `ask` that fills what it can now, at no worse than its price, and rests nothing: a market order bounded by the price. |
| `.reduce_only()` | The line is cut so that no fill can grow or flip the position, whatever else fills: the sheet's earlier lines that shrink it, and what rests on its side, count as filled; earlier lines that grow it count as not filled. The orders also carry Phoenix's reduce-only flag. |
| `.expires(slot)` | A `bid` or `ask` rests until `slot`; an answer to a request for a quote can be taken until then. |
| `.client_id(id)` | Your own id for the line's orders: in their `sends`, and what `cancel(id)` names. |
| `.tx(TxOptions { … })` | A priority fee, a tip, a compute limit, a bundle id, a `Route`, retries until a slot. Applied in a session with a transaction layer (`Session::applies_tx_options`); accepted and ignored elsewhere. See `specs/reference/tx-layer.md`. |

`sheet.on(VenueId::OWN).post_only().client_id(7).bid(price, size)` rests a
post-only bid with an id; `sheet.reduce(Side::Ask, size, limit)` sells what
you hold, and no more.

**A route lands whole or not at all.** `sheet.atomic(tx, |route| { … })`
puts every line the closure adds in one transaction, sent with `tx`. Inside
it a line that would be cut is refused instead (`Refusal::WouldCut`): a
route needs the amounts it was written with. If the closure returns an
error, or the group breaks a rule (more than eight lines, more than one
flash loan, none at all), the sheet is exactly as it was before. A `flash`
loan exists only inside a group, repaid with its fee after the group's last
line.

A pool's and a lending reserve's units are a billionth of the token, for
amounts and prices alike (`Scale::POOL`): exact for every SPL token, which
has at most nine decimals. A swap counted in the quote asset
(`SwapAmount::Quote`) is counted against the cap in base lots at its limit;
on a venue not in those units it is refused (`Refusal::Unsupported`).

For what the sheet can't say, a component can build a transaction itself:
`sheet.raw(RawTransaction { … })`, sent and signed by the grader after the
sheet's orders. Its instructions, accounts and data have fixed capacities
(four instructions, 24 accounts each, 1,232 bytes of data), and it names
its accounts by address, as the authority, as one of the transaction's fresh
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
its drawdown limit. What became of it is in the next step's `sends`
(`SendSource::Raw`, with its signature, slot and fee, or `Delayed` where the
task's faults held it: it may still land, so don't send it again). Raw
transactions on one sheet don't see each other, so one that needs an account
another creates goes in the same transaction or a later step.

## Reading the chain: feeds

`decide` can't read the chain: everything it decides from is in its
arguments, so a step is a pure function, a session replays exactly, and the
grader knows every read a strategy will make before it makes one. What the
market doesn't carry, a strategy declares as **feeds**, a struct whose field
types say what the grader reads and decodes:

```rust
mtx_kit::feeds! {
    struct Inputs, sources InputsSources {
        /// The treasury's USDC.
        treasury: TokenBalance,
        /// The chain's clock.
        clock: ChainClock,
    }
}
```

`init` returns where each comes from (`InputsSources { treasury:
Source::at(address), clock: Source::at(Address::CLOCK) }`); before every
step the grader reads them, and `decide` gets an `Inputs` whose fields are
`Reading`s: the value and the slot it was read at, or why there is none
(`FeedError::Unavailable`, `Missing`, `WrongOwner`, `Undecodable`,
`OverBudget`). `reading.fresh(market.clock.slot, max_age)` refuses a stale
one.

A field's type owns its reading. It reads through a `Reader` the grader
hands it, which caches (two fields that need one account read it once) and
bounds the step: at most 96 calls (a batch of up to a hundred accounts, a
program scan, an address's signatures and a transaction are one each) and
600 accounts, past which a read is `OverBudget`. Reads that depend on reads
are the type's own business: a pool watch reads the pool, then the tick
arrays its current tick enters, in the same step. The accounts every field
knows in advance go in one batch first.

| Field type | What it reads |
| --- | --- |
| `TokenBalance`, `ChainClock`, `RawAccount<N>` (up to 4 MiB), or your own `Decode` type | One account. |
| `Accounts<T, N>` | Up to `N` accounts, by place. |
| `Scan<T, N>` | Up to `N` of a program's accounts that match filters (`getProgramAccounts`). |
| `Holdings` | What an owner holds of one mint, over all its token accounts. |
| `Signatures<N>`, `Signers<N>` | An address's newest transactions; who signed them, read transaction by transaction. |

The kit's **watches** (`mtx_kit::decide::watch`) read a venue whole, named
by its `VenueId`, and hand the strategy a plain value:

| Watch | What it reads |
| --- | --- |
| `pools::Pool`, `pools::Pools` | A pool ready to quote exactly as its program would (Orca Whirlpool, Raydium CLMM, Meteora DLMM and DAMM v2, PumpSwap): the pool, then what its quote needs, such as tick arrays, configs and mints. A `Reach` limits it to one way or fewer tick arrays. Each pool kind needs the kit's feature for it (`orca-whirlpool-venue`, …). |
| `lending::Reserve`, `LendingMarket`, `Obligations<N>`, `ScopePrice` | A lending reserve, its market, the market's obligations, and Scope's prices. |
| `phoenix::PhoenixTraders<N>`, `PerpPositions`, `SpotBook` | A Phoenix perp market's recent traders and their positions (feature `venue`), and a spot book's top levels in exact units (features `phoenix-v1-venue` and `openbook-v2-venue`). |

## Testing without a chain

A step is a pure function of plain values, so a strategy is tested like any
other Rust code: build a market, make the sheet the grader would, call
`decide`, and read the lines:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buys_the_dip_up_to_the_cap() {
        // SPCX at $96.80 and a cap of 70 SPCX: ticks of a cent, lots of a thousandth.
        let market = Market {
            prices: Prices { mark: Ticks::new(9_680).unwrap(), ..Prices::default() },
            limits: Limits { cap: Lots::new(70_000).unwrap(), ..Limits::default() },
            ..Market::default()
        };
        let mut sheet = Sheet::for_market(&market);
        let peak = FadeTheDip.decide(&Ticks::new(10_000).unwrap(), &market, &(), &mut sheet);
        assert_eq!(peak.get(), 10_000, "the peak stays");
        let orders: Vec<Order> = sheet.lines().map(|line| line.order).collect();
        let buy = Order::Take { side: Side::Bid, size: Lots::new(70_000).unwrap(), limit: Ticks::new(9_873).unwrap() };
        assert_eq!(orders, vec![buy]);
    }
}
```

`cargo test` runs it in a moment, against no chain. A strategy's feeds are
tested the same way: `FakeHost` is a chain of accounts, lists and
transactions you fill in, and `Inputs::read(&sources, &mut Reader::new(&mut
host, &session, slot))` reads them from it as the grader would. To check what
the grader would send, in its own floats, drive the strategy as the grader
does: `Driver::with_scale(strategy, scale)` starts it on a host `Session`, and
`step_offline(&mut driver, &host_market)` returns the host's orders. And
since a step is plain data in and out, a strategy's invariants can be proved
for every market, not only tested on a few, with Kani
(`docs/rfd/0009-proving-strategy-invariants.md`). Practise for what tests
can't show: fills, slippage, and the market moving.

## Practising, checking, packing

| Command | What it does |
| --- | --- |
| `mtx bot run` | Builds the bot and plays one practice session, showing what it printed. `--debug` stops at every step: the market, what it printed, its sheet, the orders sent (`--auto 200`, `--from 40`). It plays `practice-101` (5 steps) unless `--scenario` names another: `practice-102` (10 steps), one of the task's practice set, or a file. |
| `mtx bot practice` | Builds the bot, then grades it on the task's practice scenarios. |
| `mtx bot practice --task <name>` | Another task in `bench/tasks`, such as the market-making one. |
| `mtx bot practice more/*.json` | Grades on scenarios `mtx scenario generate` drew. |
| `mtx bot practice --json` | The grader's full report instead of the summary. |
| `mtx bot check` | Checks the bot directory: a `bot.wasm` that is a component, built from the current source. |
| `mtx bot pack -o my-bot.tar.gz` | Packages the source, without builds or logs, with a manifest of the task and the `mtx` it was made with. A bot made by `mtx bot new` depends on `mtx-kit` by a path on your machine, and `pack` says so: `mtx bot new --git` depends on it by git instead, so the archive builds anywhere. |

A component is the same file on any machine: what practises on your laptop
is what the benchmark grades.

A strategy may carry a model trained before the session, trees or a small
neural network: [a strategy with a trained model](models.md) shows how.

## The rules underneath

### The component

The grader loads `bot.wasm`, a component of the WIT world
`mtx:strategy@0.5.0` (`crates/kit/wit/strategy.wit`), with `wasmtime`.
`mtx_kit::export!` writes the binding, and the kit's `Driver` converts the
world's market into exact units inside the component and the sheet back
into the world's orders; another language that builds components can
implement the world directly. A component built on an older world
(`crates/kit/wit/0.1.0` to `0.4.0`) still loads, and plays as it did.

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
  Don't panic: a refused line or a missing feed is a step with less to do,
  and a panic is the end of the session's trading.
- **Reads only.** Feeds read with the methods in `mtx_kit::RPC_METHODS`;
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
`session.venues`, tradable at its address, resolves its `VenueId` in `init`
(`session.venue("phoenix:perp:<SYMBOL>")`) and sends a line to it with
`sheet.on(venue)`; each step's `market.venues` carries its position and top.
The sheet cuts each market's lines to that market's own cap in the mandate
as they are added, and the grader's planner (`mtx_kit::plan_sheet_under`)
checks them again. A process bot
on `mtx_kit::run` trades only `MTX_SYMBOL`'s market; to trade the others,
it reads `MTX_MARKETS` and sends to them itself.

On mainnet, the live runtime can also show **reference venues**: an
exchange's public book for the market the strategy trades, named
`<source>:spot:<pair>` (`coinbase:spot:SOL-USD`). A strategy sees a venue
only through its `VenueId`, its place in `session.venues`, so a reference
venue reaches it only when the session lists it; it can't be traded, and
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

A strategy reads them in `init`, as types: each has its variable's name and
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

Design a debugging checklist for a bot that asks to buy but holds no position on the next step. Cover the observed market, the sheet, cap adjustments, send outcomes, and fills. Explain how you would investigate a refused line, a skipped step and a panic, and what needs a real practice session rather than a chain-free unit test.

:::check Review the reasoning after attempting the challenge
Check input and intended order first, then what the sheet admitted (a refusal, or a line cut to the cap), sends for submission outcomes, and the position for execution evidence. A landed transaction alone does not establish the intended fill. A market that can't be read in exact units skips the step; a panic ends the strategy. Unit tests check decisions, while practice exercises execution and session behavior.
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
