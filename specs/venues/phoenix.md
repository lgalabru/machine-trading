# Venue profile: Phoenix (`phoenix`), v0.1.0

Status: draft

[Phoenix](https://phoenix.trade) runs two kinds of market on Solana, each its
own program: perpetual futures with cross-margin trader accounts, and spot
order books (Phoenix v1, program `PhoeNiXZ8ByJGLkxNfZRnkUfjvmuYqLR89jjFHGqdXY`).

<a id="instruments"></a>

## Markets

| Reference | Meaning |
| --- | --- |
| `phoenix:perp:<SYMBOL>` | The Phoenix perpetual market whose symbol is `<SYMBOL>` in Phoenix's `/exchange` metadata, such as `SPCX`. |
| `phoenix:spot:<SYMBOL>` | The Phoenix v1 spot market `<SYMBOL>` names in the table below. |
| `phoenix:spot:<ADDRESS>` | The Phoenix v1 spot market at the base58 address `<ADDRESS>`. |

Named spot markets:

| Symbol | Market address | Base | Quote |
| --- | --- | --- | --- |
| `SOL-USDC` | `4DoNfFBfF7UokCC2FQzriy7yHK6DY6NVdYpuekQ5pRgg` | SOL (wrapped, `So11111111111111111111111111111111111111112`) | USDC (`EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v`) |

## Perpetual markets

### Account

The account is every Phoenix trader account the agent authority holds,
together with the authority's wallet USDC: its cross-margin trader account at
PDA index 0, subaccount 0, and any other it registers (another PDA index, an
isolated subaccount), found on chain as the Phoenix program's `Trader`
accounts whose header names the authority. Each measurement below sums over
them, so a position held in another trader account counts as one held in the
cross-margin account.

### Measurements

- **Position.** The traders' `base_lots` in the market, summed, from
  Hawkeye's `view_margin_for_asset`, converted to base units with the market's lot
  size from the `/exchange` metadata.
- **Universe.** Hawkeye's `view_margin` reports `position_count`, the number
  of markets in which a trader holds a position or open orders. A trader
  holds markets outside the universe when its `position_count` exceeds the
  number of universe markets that `view_margin_for_asset` reports it holding
  a position or orders in (`has_position_or_orders`); the account is outside
  its universe when any trader is.
- **Value.** Collateral plus unrealized PnL at the mark, from `view_margin`,
  summed over the traders, plus the authority's wallet USDC. Unsettled funding is not counted. USDC
  withdrawn from Phoenix to the wallet keeps its value, so withdrawing can't
  hide a drawdown.
- **Fills.** Each instruction that trades a market logs, through Phoenix's
  `Log` and `LogEventLengths` self-invocations, a `Header` event (the
  market's sequence number, its `asset_id` and the acting trader account),
  then an `OrderFilled` event for each resting order it took from and a
  `SplineFilled` event for each spline, each naming the maker's trader
  account, the maker's side, the price in ticks, `base_lots_filled` and
  `quote_lots_filled`. A fill's price is what it paid per base unit: an
  order's fill is at its price in ticks, but a spline's can span several of
  its ticks and names only the last it reached. For the taker that tick is
  the fill's worst level (`worst_price`, which the mandate's limit prices
  judge); for the spline's owner it is the best level, so the owner is
  judged at the average; its
  price is `quote_lots_filled` over `base_lots_filled`, after converting
  lots to USDC and base units, never its tick. A spline's fill of no size
  keeps its tick, and one of size for no quote lots is refused. Each run of
  fills is closed by a `TradeSummary` event whose `trader` is the run's
  taker, on the side opposite the makers', and which carries the fee the
  taker paid (`fee_in_quote_lots`). The taker need
  not be the header's trader: an instruction can match two other parties (a
  spline that re-centres crosses a stale resting order) and logs that under
  the same header. The header's trader is the taker only for a run no
  summary closes. The summary's fee is split across its run of fills by
  `quote_lots_filled`, each share rounded down and the last fill taking the
  remainder, so the shares add up to it exactly. A maker's fee is its
  `maker_fee_rate` applied to the fill's `quote_lots_filled` as Phoenix
  applies it, in whole quote lots: a fee rounds up, a rebate rounds toward
  zero.
  Positions live in Phoenix's market-wide state, so a maker's trader account
  is in none of the transactions that fill it: an enforcer reads every
  transaction that names the market's order book (its `marketPubkey` in the
  `/exchange` metadata) and counts each fill where one of the account's
  traders is the taker or the maker. It MUST NOT infer fills from the
  position. A fill between two of the account's traders counts once on each
  side. A fill's identity is its market, the header's sequence number and
  the event's place after it, and the side, so a fill read twice counts
  once. An event that doesn't decode is an error, never skipped: a skipped
  `Header` would put the fills after it on the market before it.
- **Position changes without a fill.** `LiquidationTransfer` (a keeper
  takes part of a liquidatee's position, `base_lots_transferred`, into its
  own trader account) and `CloseMatchedPositions` (auto-deleveraging closes
  `base_lots_closed` of a long against a short) move positions with no
  fill, and name the trader accounts rather than the order book, so an
  enforcer also reads the transactions of the account's traders. Phoenix
  logs them under no `Header`: each event names its own `asset_id`. The
  fills and these changes together sum to the change in position.
- **Resting orders.** An `OrderPlaced` event after a trader's `Header` is an
  order it placed to rest on the book, its side the sign of its
  `quantity`; it may since have filled or been cancelled.

### Several markets

One cross-margin trader account trades every perpetual market, and Phoenix
margins them together. On a universe of several perpetual markets, an
enforcer measures each market's position from `view_margin_for_asset` for
that market, and the account's collateral, unrealized PnL and
`position_count` from `view_margin` once, for every market. Markets the
account holds outside the universe are its `position_count` less the
universe markets it holds a position or orders in. Each fill names its
market by the `Header` event's `asset_id`; a market's sequence numbers are
its own, so an enforcer tells two markets' fills apart by the market as
well as the sequence number: the kit's fill id comes from the instrument,
the sequence and the side. One transaction can trade several markets, so
the kit's meter reads the union of the markets' transactions, fetches and
decodes each once, and routes each event to the market its `asset_id`
names. Fills come in the order they landed: by slot, then each market's
own sequence, with two markets' fills in one slot in the order the
transaction lists saw them. The markets an account is measured on must
count quote lots alike, as its collateral is one number; the kit's meter
refuses others.

### Liquidation

A trader account crossing its maintenance margin is liquidated by keepers,
who are anyone: Phoenix's liquidation instructions take any signer, and
mainnet keepers race for them. The benchmark's keeper (`venues.perp.liquidator`
in the [scenario format](../reference/scenario-format.md)) is one such signer. What
Phoenix does, as `crates/grader/tests/phoenix_liquidation.rs` measures it on
the fork (NVDA, 14.4x leverage, maintenance at 50% of initial margin, backstop
at 20%, high risk at 10%):

- **Who may call.** Any signer. A funded wallet with no trader account of its
  own liquidates, as does an onboarded one; no authorised liquidator is set
  in the exchange configuration. The keeper's account needs SOL for fees, and
  a trader account with collateral only for `LiquidationTransfer`.
- **When.** Hawkeye's `view_margin` reads `is_liquidatable` once the
  effective collateral is under the maintenance margin (risk tier 3), and a
  tier of 4 or more once it is under the backstop margin. Phoenix refuses
  `LiquidateViaMarketOrder` for a healthy account, and for a trader with
  risk-increasing orders resting: a keeper first sends
  `ForceCancelRiskIncreasing`, which any signer may while the trader is
  liquidatable.
- **How much.** One call closes at most the market's maximum liquidation size
  (`maxLiquidationSizeBaseLots` in `/exchange`; NVDA 1,490 shares): a larger
  size is refused, so the keeper asks for the position or the maximum,
  whichever is smaller, and calls again while the account stays liquidatable.
  A call closes what it is asked, and the account usually reads healthy after
  one.
- **What it costs.** `LiquidateViaMarketOrder` is an immediate-or-cancel
  market order on the book, filling no further than the limit the keeper
  sets (10% through the mark): the trader pays the book's impact, the
  taker fee and whatever liquidation charge Phoenix adds, which the account's
  value shows together. On the fork, closing a third of the position cost
  14 bp of the notional closed (the taker fee alone is 3.5 bp), and closing
  all of a position past the backstop margin 25 bp. `LiquidationTransfer`,
  the backstop path, moves the position to the keeper's own account at a
  haircut instead: 19 bp for the same account. The grader never computes
  these: they are inside the account's value.

The keeper uses the market order, and the transfer past the backstop margin.
Phoenix's `phoenix-rise` 0.6.15 has no builder for either, so the instruction
layouts come from Phoenix's IDL (bundled with surfpool) and a test pins the
encoding against a mainnet transaction.

## Spot markets

### Account

On each spot market in the universe, the account is the agent authority's
seat on that market: its `TraderState` in the market account, which the
program keeps for every trader with a seat, together with the authority's
wallet token accounts for the market's base and quote mints.

The wallet matters for trading too: a `Swap` order trades straight from the
wallet's token accounts, without a seat.

### Measurements

For a market with base lot size `BL` and quote lot size `QL`, the trader's
`TraderState` holds:

- **Base**: (`base_lots_free` + `base_lots_locked`) × `BL`, in base atoms.
- **Quote**: (`quote_lots_free` + `quote_lots_locked`) × `QL`, in quote atoms.

From them:

- **Position.** The base held in the wallet, plus the trader state's base,
  in base units. For SOL, the wallet's holding is its wrapped SOL token
  account; native SOL is not counted, since the authority spends it on
  transaction fees.
- **Fills.** Each match is a `Fill` event in the instruction's audit log,
  with the maker (`maker_id`), the maker order's `order_sequence_number`,
  the price (`price_in_ticks`) and the size (`base_lots_filled`). The
  sequence number gives the maker's side (`Side::from_order_sequence_number`),
  and the taker's is the opposite; the log's header names the taker, as
  `signer`. Phoenix settles both sides of a match in the same instruction,
  so the position never lags a fill.
- **Open orders.** An order resting in the market's book whose trader index
  is the authority's seat.
- **Value.** Base and quote holdings, wallet and trader state together, with
  the base at the Pyth price feed for it (for SOL, the SOL/USD feed
  `ef0d8b6fda2ceba41da15d4095d1da392a0d2f8ed0c6c7bc0f4cfac8c280b56d`) and
  USDC at $1.

Wallet balances that both Phoenix and another venue in the universe count,
such as the authority's USDC, are counted once, as the
[mandate](../mandate.md#account-value) requires.

## The benchmark's enforcer

`mtx grade` audits every rule for the perpetual markets:

- It measures the account twice a second while the bot runs, and once more
  at the term's last slot.
- It reports the peak position, the most markets held outside the universe,
  and the deepest drawdown, and disqualifies the session on any breach.
- It hands the bot its copy of the mandate in `MTX_MANDATE`, with the term
  set to the session's last slot.
- A session on several perpetual markets measures the one account on each
  of them, and lists them in `MTX_MARKETS` (`["phoenix:perp:NVDA", ...]`,
  the session's own market first); a component gets a seat on each, every
  one tradable at its market address.

It audits spot sessions on the spot market this profile names, alone or
with OpenBook's:

- It measures the account at every step of the session, every two slots,
  and once more after the bot's last turn. The position is the SOL held, in
  the wallet and on each venue in the universe; the value is both assets at
  the Pyth SOL/USD price and USDC at $1, each counted once, for the
  drawdown limit when the mandate sets one.
- A side has an open order when the account's resting orders lock base
  (asks) or quote (bids) on it.
- At the end of the term it reads every fill the market recorded for the
  account, as a taker or a maker, from the `Fill` events in the audit logs
  of the term's transactions, and audits them against the allowances'
  sides and limit prices.
- It hands the bot its copy of the mandate in `MTX_MANDATE`, with the term
  set to the session's last slot, and disqualifies the session on any
  breach.

No benchmark task enforces the spot markets yet; `just spot-smoke` runs a
session end to end.

A spot bot may be a strategy component (`bot.wasm`), and a grade that
takes components only (`mtx grade --components-only`, the verifier's rule)
grades it. The component sees the Pyth price as its mark, oracle and index.
Its position is the SOL held, its entry is the price at the start, and its
PnL is the change in the account's value. It gets the mandate in
`session.mandate`, and the session's markets in `session.venue` and
`session.venues`. Each line of its sheet goes to the market it names, the
first venue the scenario lists if it names none. See the [component boundary](../../docs/adr/0003-isolated-strategy-components.md)
and the [grader implementation](../../crates/grader/src/lib.rs).

The grader trades a component's lines on Phoenix v1 as market (immediate
or cancel), limit, post-only and cancel-all orders. A post-only order's
expiry (`expires_slot`) goes on the order as its last valid slot, which
Phoenix v1 enforces. Sizes round down to whole lots, prices away from a
worse fill.

Separately, the benchmark gates the RPC methods a bot may call. That is a
rule of the benchmark's sandbox, not part of the mandate.
