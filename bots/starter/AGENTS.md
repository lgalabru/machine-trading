# This strategy

A trading strategy for the machine-trading bench: a Rust crate (`src/lib.rs`)
on mtx-kit, built into a WebAssembly component. What it may do and how it
runs: https://lgalabru.github.io/machine-trading/guides/bots/writing-a-bot.html

## Every line is documented

Whoever reads this code is learning to trade from it. When you write or
change the strategy, every line you touch says what it does and why:

- Each constant has a `///` comment: what it is, its unit (percent, units of
  the market, dollars, steps) and why it has that value.
- Each type, field and function has a `///` comment: what it's for.
- Each line of logic in a body has a `//` comment, above it or at its end:
  what it does and why, in words a trader can follow without reading Rust.
  Only closing braces, blank lines and a bare `Ok(..)` go without.
- When a line changes, its comment changes with it. A comment that no longer
  matches its code is worse than none.

## Sizes

Sizes are in the market's lots and prices in its ticks (`Size`, `Price`):
exact whole numbers, never floats. Size orders and thresholds from the cap
(`perp.cap`, in lots), never in whole units of the asset: a rule like "trade
only when the change is at least 1 unit" never trades BTC. Convert a
parameter written in units or dollars once, in `start`, and keep it in the
strategy's struct: `market.units(..)` for a size, `market.at_price(..)` for
a price, on the market's `VenueInfo`.

## Markets

The strategy names every market it trades. In `start` it finds each by its
id in the mandate's universe (`session.perp("phoenix:perp:SPCX")?`, or
`session.pool`, `session.reserve`, `session.book`), keeps its typed `id`
(`PerpId`, `PoolId`, `ReserveId`, `BookId`) in the struct, and returns where
its watch is. A session without that market, or with one of another kind, is
refused before the first step. Every intent names its market too, and the
market's kind says what it takes: `intents.on(perp).target(..)` on a perp or
book, `intents.on(pool).swap(..)` on a pool, `intents.on(reserve).deposit(..)`
on a lending reserve. A swap on a perp doesn't compile. This starter uses
`session.task_market()`, the task's own market, and watches it as a `Venue`,
which any kind of market is, because it runs on any task; a strategy
written for one market names it with its kind instead.

## State

The strategy's struct is its state: the host keeps it between steps, and
what `step` leaves in it is what the next step sees. It is `Copy`, a plain
value with no heap: keep windows in fixed arrays (`mtx_kit::features`), not
`Vec`s. What it reads of a venue comes from what it watches (`type Watch`,
a `Perp` for one perp), not from the step's `Now`.

## Layout, as it grows

A suggestion, not a rule: the grader only loads `bot.wasm`. A small strategy
stays in `src/lib.rs`. One that prices several markets, sizes trades and
logs what it saw reads better split by what each part does:

- `lib.rs`: the struct, its `Watch`, and `start` / `step` / `end` / `holds`,
  short, calling into the modules.
- `types.rs`: the types and named constants the modules share.
- `decide.rs`: what a step decides, from what it watched, returned as a
  closed enum (`Hold`, `Target(..)`, `Swap { .. }`, `Refuse(reason)`), with
  no intents and no logs, so a test asserts the decision itself.
- `command.rs`: that enum and the one place it is carried out: the intents
  placed, the log lines written.
- A directory for a pipeline with steps of its own (`route/` with `pairs.rs`,
  `grid.rs`, `legs.rs`); `report.rs` for the log lines.
- Tests of one module's private parts stay in it (`#[cfg(test)] mod tests`);
  tests that drive several modules go under `src/tests/`.

Modules hold functions and types, never state: the struct stays one `Copy`
value. The guide shows it on a small strategy:
https://lgalabru.github.io/machine-trading/guides/bots/writing-a-bot.html#growing-a-strategy

## A trained model

A strategy may embed a model trained before the session: `mtx_kit::features`
(rolling returns, volatility, bars), `mtx_kit::trees` (gradient-boosted trees
from `include_bytes!`) and the `candle` feature (small neural networks) help.
The guide: https://lgalabru.github.io/machine-trading/guides/bots/models.html
