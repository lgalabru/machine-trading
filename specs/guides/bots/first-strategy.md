# Guide: your first strategy, step by step

Status: guide

This guide builds two strategies and watches each play a market, one step
at a time. The first trades nothing: it prints what it is handed, so you
can see what a strategy works with. The second buys a dip and sells the
recovery, in under twenty lines, and shows the two ways that ends. Both are
in the repository, as `bots/printer` and `bots/first-strategy`; the
[guide to writing a bot](writing-a-bot.md) has the rest of the details.

They trade SPCX, a perpetual on SpaceX shares, on Phoenix, through two
short scenarios made for reading step by step:

| Scenario | Steps | What happens |
| --- | --- | --- |
| `practice-101` | 5 | SPCX falls 3% at step 2, holds at step 3, and is back where it started at step 4 |
| `practice-102` | 10 | SPCX rises 3% at step 3 and is back at step 5; then it falls 3% at step 7, and 3% more at step 9, and doesn't come back |

The strategy may hold up to 70 SPCX either way. `mtx bot run` plays
`practice-101` unless you name another.

## Learn this guide

Use the [learning method](../learning.md) to work one question at a time.
Answer the diagnostic before reading the explanations below. Unknown is a useful
starting point; write your reasoning rather than guessing.

### Starting questions

1. What can you learn by running a strategy that never trades?
2. Does printing a buy decision establish that an order filled?
3. What assumption makes buying a dip profitable, and what path would break it?

### Your skill map

Record a level from 0 to 5 for each skill using the learning method. Aim for
4, demonstrated independently, rather than counting sections read.

| Skill | Starting level | Evidence from practice |
| --- | --- | --- |
| `init`, `decide` and the state | Unassessed | |
| Observations versus orders | Unassessed | |
| Dip entry and exit | Unassessed | |
| Failure cases and grading | Unassessed | |

### Predict, test, explain

Pause before each debug step and write the expected observation, decision, and resulting position separately. Compare with the next output. Repeat on practice-102 without copying the practice-101 predictions. Record the first mismatch and explain its cause.


:::glance
- **You write:** a `Strategy`, in Rust, built into `bot.wasm`
- **It counts:** in whole lots and ticks, never in floating-point dollars
- **It prints:** with `println!` or `log`, into the session's log
- **You watch it:** `mtx bot run --debug`, a block per step
- **It trades:** by filling in an order sheet, which keeps the position cap for it
:::

## 1. Set up

You need Rust with the `wasm32-wasip2` target, [`just`](https://just.systems),
and `mtx` (`just install mtx` in the repository); no Docker.

```sh
mtx bot new ~/my-bot          # a strategy that watches the market and never trades
cd ~/my-bot
```

On a terminal, `mtx bot new` asks what to start from (the starter, or this
guide's finished strategy), checks for `just` and the `wasm32-wasip2` target,
and offers to install the target if it's missing. `--yes` takes the defaults
and asks nothing. The strategy is in `src/lib.rs`. `just build` builds it into `bot.wasm`, a
WebAssembly component: the one file the grader loads.

## 2. A strategy that prints

Put this in `src/lib.rs`:

```rust
use mtx_kit::prelude::*;

#[derive(Default)]
struct Printer;

/// The session's units, kept to print the market in dollars and base units.
#[derive(Clone, Copy)]
struct Units(Scale);

impl Invariant for Units {}

impl Strategy for Printer {
    type State = Units;
    type Feeds = ();

    /// Once, before the first step: what doesn't change in the session.
    fn init(&self, session: &Session) -> (Units, ()) {
        let scale = session.scale;
        println!(
            "{} for {} steps, from slot {} to {}",
            session.symbol, session.steps, session.start_slot, session.end_slot
        );
        println!(
            "the mark starts at {:.2}; I may hold up to {} {} either way",
            scale.price(session.start_mark),
            scale.base(session.limits.cap),
            session.symbol
        );
        (Units(scale), ())
    }

    /// Every step: the market as it is now, and an empty order sheet.
    fn decide(&self, units: &Units, market: &Market, _: &(), _sheet: &mut Sheet) -> Units {
        let scale = units.0;
        let held = market.account.position;
        let sign = if held.get() < 0 { -1.0 } else { 1.0 };
        println!(
            "mark {:.2}, oracle {:.2}, holding {}",
            scale.price(market.prices.mark),
            scale.price(market.prices.oracle),
            sign * scale.base(held.magnitude())
        );
        if market.clock.is_last() {
            println!("the last step: the account is valued after it");
        }
        *units
    }
}

mtx_kit::export!(Printer);
```

A strategy is a pure function of what it is handed. `init` runs once, with
the `Session`: what doesn't change. It returns the strategy's first
**state**, the one value it carries from step to step, and where its feeds
come from (this one reads none: `()`). `decide` runs at every step, with the
state, the `Market` as it is then and an empty order sheet; it returns the
next state. It can't fail, and it can't reach out to the chain: everything
it decides from is in its arguments. `end`, which this one leaves out, runs
once the session is over. `export!` makes the strategy the component.

The market is in the venue's own units, not in dollars: a position is a
whole number of **lots** (a thousandth of an SPCX here), a price a whole
number of **ticks** (a cent). Whole numbers don't round, so a strategy's
arithmetic is exact. The session's `scale` converts them back for printing:
`scale.price(ticks)` in dollars, `scale.base(lots)` in SPCX.

Run it, step by step:

```sh
mtx bot run --debug
```

`mtx bot run` builds the strategy, plays one practice session, and shows
what it printed. With `--debug` it stops after every step:

```
━━ SPCX · 5 steps of 2 slots · slots 469000714–469000724 ━━━━━━━━━━━━━━━
 session  mark 138.21   oracle 138.19   cap 70   drawdown limit $1000.00
 printed  │ SPCX for 5 steps, from slot 469000714 to 469000724
          │ the mark starts at 138.21; I may hold up to 70 SPCX either way

━━ step 1 of 5 · slot 469000716 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
 market   mark 138.21   oracle 138.19   index 138.19   bid 138.19 · ask 138.20
          position flat   resting 0/0   pnl +$0.00   drawdown $0.00
 printed  │ mark 138.21, oracle 138.19, holding 0
 sheet    empty: no orders
 cost     258.6K fuel · 0 rpc
  enter: next step · c: run to the end · q: stop showing steps
```

Each block is one step:

| Row | What it shows |
| --- | --- |
| `market` | What `decide` was handed, shown in dollars for reading: Phoenix's mark (which values the account), the oracle, the index, the book's best bid and ask, the position, the orders resting, and an estimate of the session's PnL and drawdown |
| `printed` | What the strategy printed during the call, `println!`, `eprintln!` and `log` alike |
| `sheet` | What it asked for |
| `sent` | The orders the grader sent from it, and what became of each: ✓ landed, ✗ failed (with the venue's reason), – not sent (with why); the strategy gets the same in the next step's `market.sends` |
| `cost` | What the call spent: fuel (about one unit per WebAssembly instruction, most of it converting the market into exact units) and `rpc` reads |

Press enter for the next step, `c` to run to the end, `q` to stop showing
steps. `--auto 200` plays on, 200 ms a step; `--from 40` starts showing at
step 40; `--scenario practice-102` plays the other scenario. The world
waits for the strategy, so stopping changes nothing: the session plays
exactly as it would graded.

## 3. A first strategy: buy the dip

A shock is a sudden move; most come back. This strategy waits for the mark
to fall 1% below where the session started, buys half the cap, and sells it
all once the mark is back:

```rust
use mtx_kit::prelude::*;

/// How far below the start the mark must fall before buying.
const DIP: Bps = Bps::of(100);

#[derive(Default)]
struct BuyTheDip;

impl Strategy for BuyTheDip {
    /// The mark the session started at.
    type State = Ticks;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Ticks, ()) {
        (session.start_mark, ())
    }

    fn decide(&self, start: &Ticks, market: &Market, _: &(), sheet: &mut Sheet) -> Ticks {
        let mark = market.prices.mark;
        let holding = market.account.position;
        if holding == SignedLots::ZERO && mark <= start.down_by_ceil(DIP) {
            log(&format!("mark {} ticks, 1% under the start: buying", mark.get()));
            let half_cap = SignedLots::long(market.limits.cap.div_floor(2));
            // A refusal (no room under the cap) is a step with nothing to do.
            let _ = sheet.target(half_cap, Pace::default());
        } else if holding > SignedLots::ZERO && mark >= *start {
            log("back to the start: selling");
            let _ = sheet.target(SignedLots::ZERO, Pace::default());
        }
        *start
    }
}

mtx_kit::export!(BuyTheDip);
```

The strategy's state is the starting mark, in ticks, set once in `init` and
handed back unchanged. The dip is 100 basis points (`Bps::of(100)`), and
`start.down_by_ceil(DIP)` is the start less 1%, rounded up to a whole tick:
the rounding never makes the strategy buy sooner than it says.

It doesn't send orders. `sheet.target(half_cap, Pace::default())` says where
it wants to be, and the sheet turns that into a market order, cut to the
cap as it is added: what it returns is what will be sent. The default pace
trades it all in one order, at no worse than 2% from the mark. If the cap
leaves no room, the sheet refuses the line and adds nothing. In
`practice-101` the dip recovers:

```sh
mtx bot run --debug
```

```
━━ step 2 of 5 · slot 469000718 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
 market   mark 134.08   oracle 134.06   index 134.06   bid 134.06 · ask 134.07
          position flat   resting 0/0   pnl +$0.00   drawdown $0.00
 printed  │ mark 13408 ticks, 1% under the start: buying
 sheet    buy 35 ≤ 136.76
 sent     ✓ market buy 35 ≤ 136.76
 cost     259.2K fuel · 0 rpc

━━ step 3 of 5 · slot 469000720 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
 market   mark 134.09   oracle 134.06   index 134.06   bid 134.06 · ask 134.13
          position +35 @ 134.09   resting 0/0   pnl +$0.35   drawdown $0.00
 sheet    empty: no orders
 cost     306.4K fuel · 0 rpc

━━ step 4 of 5 · slot 469000722 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
 market   mark 138.21   oracle 138.21   index 138.21   bid 138.21 · ask 138.22
          position +35 @ 134.09   resting 0/0   pnl +$144.55   drawdown $0.00
 printed  │ back to the start: selling
 sheet    sell 35 ≥ 135.45
 sent     ✓ market sell 35 ≥ 135.45
 cost     257.3K fuel · 0 rpc
```

At step 2 the mark is 13,408 ticks ($134.08), 2.99% below the start of
$138.21, so the strategy asks for half the cap: 35 SPCX, 35,000 lots. The
sheet adds one market buy that may fill up to 2% past the mark: 13,408 ×
1.02 = 13,676.16 ticks, rounded down to 13,676 ($136.76). At step 3 the
position is there, bought at 134.09, and the strategy asks for nothing: it
holds, and the mark hasn't recovered. At step 4 the mark is back at the
start, and it sells the 35, at no less than 2% under the mark (13,821 ×
0.98 = 13,544.58, rounded up to $135.45). The session ends up **+$139.98**:
the `pnl` estimate's $144.55, less the fees and the spread, which the grade
counts and the estimate leaves out.

## 4. When the dip doesn't come back

Not every shock reverts. In `practice-102`, SPCX first rises 3% and comes
back, which the strategy ignores: it only buys dips. Then it falls 3%, and
3% more, and stays there:

```sh
mtx bot run --scenario practice-102
```

```
│ mark 13408 ticks, 1% under the start: buying

practice-102  −$146.23   bound $1160.96   reference —
```

The strategy bought the first 3% and then held all the way down, because
it only sells at the start. That is the lesson of a strategy this simple:
it is right about the scenarios it was written for, and has no plan for
the others. A next version might cut the position past a loss, or wait for
the fall to slow before buying.

## 5. Grade it

`mtx bot run` plays one session. `mtx bot practice` grades the strategy the
way the benchmark does, on all of the task's practice scenarios (about
two minutes of market each, with a sudden shock somewhere in it):

```sh
mtx bot practice
```

A strategy is plain Rust, so you can also test it without a chain:
`step_offline` runs one step on a market you make up and returns the
orders it sends ([Testing without a chain](writing-a-bot.md#testing-without-a-chain)).

The benchmark grades the strategy on scenarios it has never seen, and a
mandate it must not break: a position past the cap, or a drawdown past the
limit, scores the whole grade 0. The sheet keeps the cap for you; the
drawdown is the strategy's to watch. The [guide to writing a
bot](writing-a-bot.md) covers those rules, the sheet in full, and how to
read anything else from the chain.

## Final challenge

Close the explanations and answer from memory. Work through each part in order;
with a tutor, ask for only one part at a time.

Explain the strategy to someone who has not read its code. Trace an entry, a recovery exit, and a dip that keeps falling. Use the debug output to distinguish an intended order from a position change. Then explain why one profitable practice run cannot establish performance across the graded task.

:::check Review the reasoning after attempting the challenge
A complete answer traces the actual entry and exit conditions, checks the resulting position rather than relying on a print, and identifies the continued-fall loss case. It separates debugging on a known path from evidence across other scenarios, including costs and mandate failures.
:::

## Return and recall

At your next study session, explain one mechanism without opening this page.
Change a number or assumption in the final challenge and solve it again.
Count a skill as independent only after two successful checks, including one
from memory. Revisit any skill whose explanation no longer holds. Save your
evidence with the [session record](../learning.md#save-and-resume).

## Glossary

Every term this guide uses is in the [glossary](../glossary.md).
