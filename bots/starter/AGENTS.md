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

## A trained model

A strategy may embed a model trained before the session: `mtx_kit::features`
(rolling returns, volatility, bars), `mtx_kit::trees` (gradient-boosted trees
from `include_bytes!`) and the `candle` feature (small neural networks) help.
The guide: https://lgalabru.github.io/machine-trading/guides/bots/models.html
