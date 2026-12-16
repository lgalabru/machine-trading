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
| `start`, `step` and the strategy's state | Unassessed | |
| Observations versus intents | Unassessed | |
| Dip entry and exit | Unassessed | |
| Failure cases and grading | Unassessed | |
| Verifying a rule, reading a counterexample | Unassessed | |

### Predict, test, explain

Pause before each debug step and write the expected observation, decision, and resulting position separately. Compare with the next output. Repeat on practice-102 without copying the practice-101 predictions. Record the first mismatch and explain its cause.


:::glance
- **You write:** a `Strategy`, in Rust, built into `bot.wasm`
- **It counts:** in whole lots and ticks, never in floating-point dollars
- **It prints:** with `println!` or `log!`, into the session's log
- **You watch it:** `mtx bot run --debug`, a block per step
- **It trades:** by filling in the step's intents, which keep the position cap for it
- **You verify it:** `mtx bot verify`, every market in a range, not only the ones you played
:::

## 1. Set up

You need Rust with the `wasm32-wasip2` target, [`just`](https://just.systems),
and `mtx` (`just install mtx` in the repository); no Docker.

```sh
mtx bot new ~/my-bot          # a strategy that watches the market and never trades
cd ~/my-bot
```

`mtx bot new` makes a workspace: an `mtx.yaml` that marks it, the
strategy's crate in `strategies/starter`, and `submission/`, which this
guide doesn't need (it decides how sends land on a live runtime). The `mtx` commands in this guide
run from the workspace and find the strategy there. It checks for `just` and
the `wasm32-wasip2` target, and on a terminal offers to install the target if
it's missing; `--yes` asks nothing. `--101` starts from this guide's finished
strategy instead, in `strategies/first-strategy`. The strategy is in
`strategies/starter/src/lib.rs`, called `src/lib.rs` from here on. `just
build`, in the strategy's directory, builds it into `bot.wasm`, a WebAssembly
component: the one file the grader loads.

## 2. A strategy that prints

Put this in `src/lib.rs`:

```rust
use mtx_kit::prelude::*;

#[derive(Clone, Copy, Default)]
struct Printer;

impl Strategy for Printer {
    // What it watches: one perp.
    type Watch = Perp;

    /// Once, before the first step: which market it watches, and what
    /// doesn't change in the session.
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        // The task's own market: the printer runs on any perp task, to show what
        // it is. A strategy written for one market names it instead
        // (`session.perp("phoenix:perp:SPCX")?`).
        let perp = session.task_perp()?;
        println!(
            "{} for {} steps, from slot {} to {}",
            perp.symbol, session.steps, session.start_slot, session.end_slot
        );
        println!(
            "the mark starts at {}; I may hold up to {} {} either way",
            perp.show_price(perp.mark_at_start()?),
            perp.show(perp.cap),
            perp.symbol
        );
        Ok(perp.id)
    }

    /// Every step: what it watches, as it is now, and no intents.
    fn step(&mut self, now: &Now, perp: &Perp, _intents: &mut Intents) {
        let sign = if perp.short() { "-" } else { "" };
        println!(
            "mark {}, oracle {}, holding {sign}{}",
            perp.show_price(perp.mark),
            perp.show_price(perp.oracle),
            perp.show(perp.position.magnitude())
        );
        if now.is_last() {
            println!("the last step: the account is valued after it");
        }
    }
}

mtx_kit::export!(Printer);
```

A strategy is a struct, and the struct is its **state**: what it carries
from one step to the next. It is `Copy`, a plain value the grader keeps
between steps; this one carries nothing. `type Watch` says what it reads at
every step: here a `Perp`, a perpetual future. `start` runs once, with the
`Session`: what doesn't change. It says which market the strategy watches,
and returns it: the printer takes the task's own perp
(`session.task_perp()?`), because it is meant to run on any perp task. What
that gives has the market's id, typed as a perp's (a `PerpId`, which the
`Perp` watch takes), and reads as the market's `VenueInfo`: its symbol,
starting mark and cap. `start` returns a `Result`: a market the
session doesn't have refuses the session before its first step, and the `?`
on `mark_at_start()` passes that on. `step` runs at every step, with
`Now` (where the session is, and what became of the last intents), the `Perp`
as it is then, and empty `Intents`. It can't fail, and it can't reach out to
the chain: everything it decides from is in its arguments. `end`, which this
one leaves out, runs once the session is over. `export!` makes the strategy
the component.

The market is in the venue's own units, not in dollars: a position is a
whole number of **lots** (a thousandth of an SPCX here), a price a whole
number of **ticks** (a cent), and the types say which: `Size` and `Position`
count lots, `Price` ticks. Whole numbers don't round, so a strategy's
arithmetic is exact. `show_price` and `show` print them in dollars and in
SPCX.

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
          │ the mark starts at $138.21; I may hold up to 70.000 SPCX either way

━━ step 1 of 5 · slot 469000716 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
 market   mark 138.21   oracle 138.19   index 138.19   bid 138.19 · ask 138.20
          position flat   resting 0/0   pnl +$0.00   drawdown $0.00
 printed  │ mark $138.21, oracle $138.19, holding 0.000
 sheet    empty: no orders
 cost     20.2K fuel · 0 rpc
  enter: next step · c: run to the end · q: stop showing steps
```

Each block is one step:

| Row | What it shows |
| --- | --- |
| `market` | What `step` was handed, shown in dollars for reading: Phoenix's mark (which values the account), the oracle, the index, the book's best bid and ask, the position, the orders resting, and an estimate of the session's PnL and drawdown |
| `printed` | What the strategy printed during the call, `println!`, `eprintln!` and `log` alike |
| `sheet` | What it asked for |
| `sent` | The orders the grader sent from it, and what became of each: ✓ landed, ✗ failed (with the venue's reason), – not sent (with why); the strategy gets the same in the next step's `now.sends` |
| `cost` | What the call spent: fuel (about one unit per WebAssembly instruction) and `rpc` reads |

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

/// Buys a 1% dip below where the session started, sells the recovery.
#[derive(Debug, Clone, Copy, Default)]
struct BuyTheDip {
    /// The mark the session started at.
    start: Price,
}

impl Strategy for BuyTheDip {
    type Watch = Perp;

    // Which perp: the tutorial's, named as the mandate's universe writes
    // it. A session without it is refused before the first step.
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        let spcx = session.perp("phoenix:perp:SPCX")?;
        self.start = spcx.mark_at_start()?;
        Ok(spcx.id)
    }

    fn step(&mut self, _now: &Now, perp: &Perp, intents: &mut Intents) {
        if perp.flat() && perp.mark.below(self.start, pct(1)) {
            log!(
                "mark {}, 1% under the start: buying",
                perp.show_price(perp.mark)
            );
            intents.on(perp).target(perp.cap.half());
        } else if perp.long() && perp.mark >= self.start {
            log!("back to the start: selling");
            intents.on(perp).target(Position::FLAT);
        }
    }
}

mtx_kit::export!(BuyTheDip);
```

This one is written for one market, so it names it: `session.perp("phoenix:perp:SPCX")`
finds SPCX's perp in the mandate's universe, the list of what the session
may trade, and checks it is a perp. On a task without it, the `?` refuses the
session before its first step, rather than letting a dip buyer for SPCX
trade something else. The strategy's state is its one field: SPCX's
starting mark, in ticks, set once in `start` and kept by the grader from
step to step. The dip is 1%,
`pct(1)` (100 basis points), and `perp.mark.below(self.start, pct(1))` asks
whether the mark is at least 1% under the start, with the threshold rounded
toward the start: the rounding never makes the strategy buy sooner than it
says.

It doesn't send orders. `intents.on(perp).target(perp.cap.half())` says
where it wants to be on that perp (every intent names its market, and a
perp's offers orders: `target`, `buy`, `quote`, …), and the
intents turn that into a market order, cut to the cap as it is
added: what it returns is what will be sent. A plain `target` trades it all
in one order, at no worse than 2% from the mark; `target_with` takes a
`Pace` to spread it out. If the cap leaves no room, the line is refused,
nothing is added, and the grader logs why. In `practice-101` the dip
recovers:

```sh
mtx bot run --debug
```

```
━━ step 2 of 5 · slot 469000718 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
 market   mark 134.08   oracle 134.06   index 134.06   bid 134.06 · ask 134.07
          position flat   resting 0/0   pnl +$0.00   drawdown $0.00
 printed  │ mark $134.08, 1% under the start: buying
 sheet    buy 35 ≤ 136.76
 sent     ✓ market buy 35 ≤ 136.76
 cost     27.4K fuel · 0 rpc

━━ step 3 of 5 · slot 469000720 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
 market   mark 134.09   oracle 134.06   index 134.06   bid 134.06 · ask 134.13
          position +35 @ 134.09   resting 0/0   pnl +$0.35   drawdown $0.00
 sheet    empty: no orders
 cost     73.6K fuel · 0 rpc

━━ step 4 of 5 · slot 469000722 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
 market   mark 138.21   oracle 138.21   index 138.21   bid 138.21 · ask 138.22
          position +35 @ 134.09   resting 0/0   pnl +$144.55   drawdown $0.00
 printed  │ back to the start: selling
 sheet    sell 35 ≥ 135.45
 sent     ✓ market sell 35 ≥ 135.45
 cost     24.5K fuel · 0 rpc
```

At step 2 the mark is 13,408 ticks ($134.08), 2.99% below the start of
$138.21, so the strategy asks for half the cap: 35 SPCX, 35,000 lots. The
intents add one market buy that may fill up to 2% past the mark: 13,408 ×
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
│ mark $134.08, 1% under the start: buying

practice-102  −$146.23   bound $1160.96   reference —
```

The strategy bought the first 3% and then held all the way down, because
it only sells at the start. That is the lesson of a strategy this simple:
it is right about the scenarios it was written for, and has no plan for
the others. A next version might cut the position past a loss, or wait for
the fall to slow before buying.

## 5. Grade it

`mtx bot run` plays one session. `mtx bot practice` grades the strategy the
way the benchmark does, on all of a task's practice scenarios. This
strategy names SPCX, so grade it on the SPCX task:

```sh
mtx bot practice --task weekend-gap-spcx
```

On a task that trades another market, such as the default flash-crash task
on NVDA, every session is refused before its first step: `phoenix:perp:SPCX`
isn't in that mandate's universe. To trade NVDA, the strategy says so in
`start` (`session.perp("phoenix:perp:NVDA")?`).

A strategy is plain Rust, so you can also test it without a chain:
`step_offline` runs one step through a `Driver` on a market you make up and
returns the orders it sends ([Testing without a chain](writing-a-bot.md#testing-without-a-chain)).

The benchmark grades the strategy on scenarios it has never seen, and a
mandate it must not break: a position past the cap, or a drawdown past the
limit, scores the whole grade 0. The intents keep the cap for you; the
drawdown is the strategy's to watch (`now.drawdown_room()`). The [guide to
writing a bot](writing-a-bot.md) covers those rules, the intents in full,
and how to watch anything else on the chain.

## 6. Verify it

Grading plays a strategy on a few sessions. It can't tell you what the
strategy does on the market nobody drew. `mtx bot verify` answers a
different question: is there *any* market, within ranges you set, where
one step of the strategy breaks a rule? It uses [Kani](https://model-checking.github.io/kani/),
which checks every input at once rather than trying them one by one.

**ELI5.** A test is "I tried it on these markets and it behaved". A
verification is "I looked for a market where it misbehaves, and either
found one, or there is none in the range".

Set it up once:

```sh
mtx bot verify --init
```

It writes `src/proofs.rs`: one proof per rule, over any perp with prices up
to a million ticks, a cap up to a million lots, any moment of a session of
up to a thousand steps, and any state of your strategy. The rules start as
sensible defaults:

- never panic, and keep whatever `holds()` says must hold;
- every price within 5% of the mark;
- no new risk on the last step;
- no new risk once the drawdown limit is used up.

Then run it:

```sh
mtx bot verify --harness adds_no_risk_on_the_last_step
```

```
adds_no_risk_on_the_last_step: counterexample in 17:34: rule: no new risk on the last step
```

Each proof ends in one of four verdicts:

| Verdict | Means |
| --- | --- |
| **proved** | no market in the range breaks the rule |
| **counterexample** | a market that breaks it exists; `--values` replays it for its numbers |
| **no answer** | the proof ran out of time or memory: nothing is known, which is *not* a pass |
| **vacuous** | the ranges rule out every step that does anything, so the proof says nothing |

After the verdicts, a coding agent explains them: in one sentence, then
simply, then walking the counterexample through your `step`, then exactly
what was proven and what wasn't, and how to fix it (`--no-explain` skips
it).

Here the verdict is right: the dip buyer can open a position on the last
step. If the mark is 1% under the start when the session's final step
comes, `perp.flat() && perp.mark.below(self.start, pct(1))` is true and
the strategy targets half the cap, with no time left to sell. `step` never
looks at `now`, so it can't know it's the last step.

:::check Predict before you fix
Which one condition, added to the first `if`, removes the counterexample?
Would you also change the second branch, and why?
:::

A fix: buy only when there is time to sell, and close on the last step.

```rust
if perp.flat() && !now.is_last() && perp.mark.below(self.start, pct(1)) {
    intents.on(perp).target(perp.cap.half());
} else if perp.long() && (perp.mark >= self.start || now.is_last()) {
    intents.on(perp).target(Position::FLAT);
}
```

Proofs take minutes to hours and a lot of memory: the band proof on this
strategy needs about 180 GB. Run the proof you're working on with
`--harness`, give a big machine the rest, and read a "no answer" as
unknown, never as safe. A log line formats numbers, which is what a proof
pays for most: `log!` compiles to nothing under Kani. [Verifying a
strategy](writing-a-bot.md#verifying-a-strategy) covers the options.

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
