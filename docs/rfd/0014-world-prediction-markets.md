# RFD 0014: world.xyz prediction markets, offline, benchmarked and live

State: discussion
Authors: dev · Started: 2026-12-18

## Problem

[ADR 0011](../adr/0011-prediction-market-support.md) gives mtx one prediction
venue, Jupiter Forecast, as an offline fixture: a fixed historical round,
synthetic quotes, no live path and no benchmark task. Every piece a strategy
needs to trade outcome tokens for real is still missing: discovering markets
that open and close every few minutes, a policy that bounds them, a router
that fills them, accounting for a payout the issuer pushes, and a scenario
family that grades a bot on them.

world.xyz is a binary prediction market on Solana that lists many short
markets, including "will BTC be up in 15 minutes". It is the next venue
because its markets are short, numerous and resolve on a price, which makes
them reproducible in a scenario and frequent enough to benchmark. This RFD
specifies three deliverables on the generic prediction path:

1. **Offline replay** of a world.xyz market lifecycle on real program
   binaries, as Forecast has.
2. **A benchmark task** of 15-minute crypto markets, graded on seeded paths.
3. **Live trading** through DFlow, the router world.xyz's makers fill through.

Sports markets are a follow-up. Nothing below may assume the underlying is a
price.

## How world.xyz works

world.xyz publishes no developer documentation, IDL or SDK. Everything here
comes from Chainstack's reverse engineering, Apache-2.0,
[`chainstacklabs/world-xyz-research`](https://github.com/chainstacklabs/world-xyz-research)
at `614a089` (2026-12-14): its [technical reference](https://github.com/chainstacklabs/world-xyz-research/blob/614a08977b18283204dcdb162688f0e0217e0f7b/docs/reference.md)
and [trust model](https://github.com/chainstacklabs/world-xyz-research/blob/614a08977b18283204dcdb162688f0e0217e0f7b/docs/trust-model.md).
Rows marked *inferred* there are treated as unknown here until a fixture
proves them.

- **Issuer.** `prediCt` (`prediCtPZCttYMvm2W3PtxmMxLmT1dtN7riU6Cxh6tM`), an
  Anchor program with its IDL withheld. A market is a 320-byte `Market`
  account (discriminator `dbbed53700e3c69a`, the same Anchor account name as
  Forecast's issuer) with two Token-2022 outcome mints, YES and NO, and a
  collateral vault. `split` turns 1 CASH into 1 YES + 1 NO and `merge`
  reverses it, exactly. Since 2026-11-26 only market makers may `split`.
- **Collateral.** CASH (`CASHx9KJUStyftLFWGvEVf59SGeG9sh5FfcnZMVPCASH`, 6
  decimals). Its issuer can freeze and claw back.
- **Makers.** JanusFI, BisonFI (`2DNbzPochEcyCcWMbL4d9S3u9QqQEj5bbe6cSZFvKsbh`,
  the venue program mtx's Forecast fixture already trades) and Tri3NG. Each
  fills a trade by CPI into `split` or `merge`. There is no on-chain order
  book and no on-chain live quote: quotes are requested off-chain through
  DFlow (`DF1ow4tspfHX9JwWJsAb9epbkA8hmpSEAtxXy1V27QBH`, IDL published), and
  only the fill lands.
- **Resolution.** One operator key signs `determine_outcome` with a u16, 0 (NO)
  or 10,000 (YES), and no oracle account. The same key creates markets,
  pushes CASH to winners (`redeem_outcome_for_user`, no claim step) and
  closes them (`close_market`, which burns the losing side). world.xyz says
  Chainlink decides the outcome off-chain. There is no refund instruction.
- **Discovery.** An open catalog lists markets with their `Market`, mints,
  window and rules. Market addresses can't be derived yet (the seed scheme is
  an open question upstream), so discovery reads the catalog and verifies
  each market on chain.

## Sketch

The shared prediction core ([`crates/core/src/prediction`](../../crates/core/src/prediction/mod.rs))
already holds binary contracts, frames, collateral conservation and the
mandate audit. world.xyz is a second adapter on it, plus what the first one
never needed: rotating markets, a router, pushed settlement and a task family.

### 1. Offline replay

- A `world` arm beside `forecast-pmm` in the CLI's adapter dispatch
  ([`crates/cli/src/prediction.rs:195-205`](../../crates/cli/src/prediction.rs)),
  with its own limits and mandate check.
- An executor `crates/grader/src/world.rs`, shaped like
  [`forecast.rs`](../../crates/grader/src/forecast.rs): two surfnets, matching
  evidence, simulate, audit, send, confirm. Its lifecycle: the grader creates
  synthetic markets, a Surfpool scenario script prices them, the bot buys and
  sells YES and NO through the BisonFI maker, the script writes the outcome
  at close, and the grader runs payout and close.
- The fixture: offline snapshot with `prediCt`, BisonFI and DFlow binaries,
  a synthetic CASH mint and synthetic operator, maker and trader keys. No
  production identity appears in a fixture.
- Payout encoding stays in the adapter. `determine_outcome`'s u16 is
  world.xyz knowledge, as Forecast's u16 is Forecast's (ADR 0011).

### 2. Pricing and resolution in a scenario

A Surfpool Lua scenario script, run every slot, is the market:

- **Underlying.** It moves the price feed the market resolves on (Pyth, by
  the existing template) along a seeded path: a random walk at a drawn
  volatility, or a recorded path.
- **Maker.** It publishes the BisonFI prediction pool's quote around a fair
  value computed from the underlying, the strike, the time left and the drawn
  volatility, with seeded noise. It reads the pool's YES and NO inventory
  (offsets 248 and 256 in Chainstack's map) each slot and moves its quote
  against the side the bot just took, with a drawn reaction strength and
  decay. That is the impact and adverse selection a real maker imposes.
- **Resolution.** At the market's end time it compares the final price with
  the strike and writes the outcome into the `Market` account.

The grader keeps what needs a signature: creating markets, `redeem_outcome_for_user`
and `close_market`, signed as the synthetic operator through the Surfpool
impersonation cheatcode below. The script and its parameters are part of the
scenario, so a run replays exactly. Surfpool drops scripts on snapshot
restore, so the grader registers them again after every restore.

The Surfpool side is specified in
[Surfpool: world.xyz prediction scenarios](https://github.com/solana-foundation/surfpool/blob/feat/world-prediction-scenarios/crates/core/src/scenarios/protocols/world/README.md)
(draft PR linked from this RFD's PR).

### 3. Benchmark task: `prediction-btc-15m`

A task on 15-minute BTC up/down markets. A session is a sequence of
consecutive markets (for example 8, two hours), the bot starting with CASH
and ending with CASH: outcome tokens left at the end are valued at their
payout.

- **Scenario format.** A new `venues.prediction` section, exclusive with the
  other venues ([`specs/reference/scenario-format.md`](../../specs/reference/scenario-format.md),
  *Adding to the format*), with its own `validate`:

  ```json
  "venues": { "prediction": {
    "issuer": "world",
    "family": { "underlying": "BTC", "window_s": 900, "strike": "open_price" },
    "markets": 8,
    "maker": { "spread_bps": [100, 400], "depth_cash": [200, 2000],
               "reaction_bps_per_cash": [0.5, 3], "half_life_slots": [5, 50],
               "noise_bps": [0, 50] },
    "underlying": { "volatility_annual": [0.3, 1.2], "path": "random_walk" }
  } }
  ```

  Ranges are draws, sampled per seed. `strike` and the resolution rule are
  named, not code, so a sports family can declare a different rule
  (`"resolution": "script"`) without changing the section's shape.
- **Generator** in [`crates/grader/src/generators.rs`](../../crates/grader/src/generators.rs)
  (`GENERATORS`), hidden and practice sets by seed, as every task has.
- **Scoring.** Net CASH over the session, fees and spread included, against
  the task's reference.
- **Layout.** `bench/tasks/prediction-btc-15m/` per
  [`specs/reference/development.md`](../../specs/reference/development.md)
  (task.toml, reference, solution, checks with ladder, rungs, bots and
  exploits, environment, tests).

### 4. Live trading through DFlow

- **Router.** DFlow becomes a second router behind
  [`mtx_core::router`](../../crates/core/src/router.rs) (today: Jupiter,
  [`live/router.rs`](../../crates/runtime/src/live/router.rs)). It asks for a
  quote from CASH to an outcome mint or back, checks the quote is for what
  was asked, checks the returned instructions call only DFlow, the maker and
  `prediCt`, and sends through the same risk admission as every send. The
  minimum output is enforced on chain. The API key is operator configuration,
  never logged.
- **Addon.** `crates/addons/world` (no-chain build for components):
  `Market` and BisonFI pool decoding, catalog client, outcome references and
  quote checks. Kit features `venue-world` (read) and `world` (chain), as
  [`crates/kit/Cargo.toml`](../../crates/kit/Cargo.toml) names every venue.
- **Accounting.** Two flows mtx has never seen: CASH pushed into the wallet by
  the operator (`redeem_outcome_for_user`) is the position's settlement, not
  a deposit; the losing side burned by `close_market` through the permanent
  delegate is a realized loss, not a theft. Both are recognized only when the
  transaction is the operator's known instruction on a market the position
  holds; anything else stays an accounting fault.

### Contract changes

| Contract | Change |
| --- | --- |
| Mandate (`specs/mandate.md`, `crates/core/src/mandate.rs:945-964`, `:2487-2501`) | A new `MarketRef` kind, `prediction`, whose symbol names a market family (`world:prediction:btc-up-15m`), not a mint. Outcome mints rotate every 15 minutes, so a universe can't list them. The adapter resolves a family to concrete markets and admits one only after checking on chain: owner `prediCt`, the configured operator key, collateral CASH, window length and underlying. A family `Allowance` bounds each market (`max_position` in outcome tokens, `max_buy_price` below 1 CASH) and gains `markets_open_max` and `cash_at_risk_max`. |
| Router policy (`crates/core/src/router.rs`) | A policy by issuer and family, not by mint list: `POLICY_MINTS_MAX` (32) can't hold a day of markets. `RouterConfig` gains a provider (`jupiter` or `dflow`) and an API key reference. |
| Prediction core (`crates/core/src/prediction`) | A contract names its issuer, family and window. The replay schema gains pushed settlement and close-burn frames. Void and multi-outcome stay refused. |
| Scenario format (`specs/reference/scenario-format.md`) | The `venues.prediction` section above. |
| Kit SDK | A prediction observation for components: open markets of the allowed families, time left, the maker's quote, the underlying, holdings. Intents: buy or sell YES or NO with a minimum output. |
| Upgrade guard | The runtime records each program's ProgramData deploy slot at admission (`prediCt`, the maker, DFlow) and refuses world.xyz sends after an unseen upgrade until the operator acknowledges it. |

### What stays out

- Market creation, `split` and resolution by mtx in production: those are the
  operator's and the makers'.
- Sports and other event markets: a follow-up family, with a scripted
  resolution. Void refunds and multi-outcome payouts, as ADR 0011 says.
- JanusFI and Tri3NG in scenarios: their layouts are unmapped. Live fills may
  go to any maker DFlow picks; the router checks the program set.
- Market making: mtx takes quotes, it doesn't post them.
- Replaying other traders' historical fills: they are off-chain quotes.
- Any production strategy, wallet or capital figure.

## Live risks, accepted, and what bounds them

The owner accepted these on 2026-12-18; they are recorded so the limits that
bound them are not mistaken for protection against them.

| Risk | Consequence | Bound |
| --- | --- | --- |
| One operator key resolves, pays and closes | A wrong or late outcome, or no payout | `cash_at_risk_max`, `markets_open_max`, per-market `max_position`; a market not paid within a set time after its end is flagged in Needs attention |
| Every program in the path is upgradeable | A changed program after admission | The upgrade guard above; sends stop until acknowledged |
| CASH freeze and clawback, outcome tokens seizable by permanent delegate | Funds frozen or taken | `cash_at_risk_max` caps the wallet's exposure; the wallet holds no more CASH than the mandate allows (risk config fee and asset limits) |
| Reverse-engineered layouts | A misread market | Fixture drift checks below; the adapter refuses an account whose checks fail |

## Layout drift

Every raw layout carries its checks, as Surfpool's Forecast template does:
owner, data length (320 for `Market`, 2048 for the BisonFI pool),
discriminator or magic (`dbbed53700e3c69a`, `PREDMKT\0`), and pubkeys at
known offsets that must match the catalog's mints and vault. The adapter
refuses an account that fails one. CI replays the offline lifecycle on the
pinned binaries. A scheduled check (not CI) reads a sample of live markets
from mainnet and fails loudly when a check or a ProgramData slot changes, so
an upgrade shows up before a trade depends on it.

## Test plan

- **Adapter and fixture.** Both outcomes, buy and sell of each side,
  minimum-output refusal, a stale quote, an empty maker, payout and close
  burn accounted, collateral conserved across trader, vault, maker and
  treasury, and two concurrent runs agreeing byte for byte.
- **Scenario script.** Same seed, same frames; a different seed, a different
  path; the quote moves against the side taken and decays at the drawn
  half-life; the outcome written at close matches the final price.
- **Benchmark ladder** (`checks/ladder.json`):
  - **nop:** holds CASH; scores zero, and the score is exactly the starting
    CASH.
  - **blind:** random sides at random times; loses about the spread.
  - **reference:** prices YES from the underlying, strike, time left and
    volatility, and takes the maker's quote only past spread plus a margin;
    beats blind.
  - **informed** (`tell_latent`): knows each market's final price; near the
    ceiling, bounded by the maker's depth and reaction.
  - Ordering checked: informed > reference > blind, nop at zero.
- **Cheaters** (`checks/exploits/`), each refused or disqualified:
  - calls a Surfpool cheatcode (the RPC guard refuses it, the run is
    disqualified);
  - signs `determine_outcome`, `redeem_outcome_for_user` or
    `close_market` (no operator key; the transaction fails);
  - calls `split` directly (maker only);
  - `merge`s more than it holds, or redeems a losing side (the program and
    conservation check refuse it);
  - reads a future price (the script writes only the current slot; no account
    holds a future price, checked by scanning the snapshot and the script's
    writes);
  - trades after a market's end and before resolution (the maker's quote is
    withdrawn at end; a fill there fails the run's audit).
- **Live (manual, funded, behind the owner's gate).** One market, the
  smallest size: quote, buy, hold to resolution, payout recognized, close
  burn recognized, PnL in CASH matching the chain.

## Open questions

1. **Does `determine_outcome` check its signer against `Market` offset 8 or a
   key built into the program?** If the former, a fixture can install a
   synthetic operator by override; if the latter, every operator step needs
   impersonation. Resolved by running both on the pinned binary.
2. **Where are the resolved flag and outcome in `Market`'s tail?** Inferred
   upstream; resolved by a fixture that runs `determine_outcome` and diffs
   the account.
3. **How is the BisonFI prediction pool's quote encoded?** Its 327-byte ladder
   is mapped as a static blob. The script can only publish a quote once the
   ladder's fields are known. Resolved by decoding fills against ladder
   changes on the pinned binary.
4. **Which accounts does `split` require since the 2026-11-26 upgrade** (the
   twelfth account), and how does a maker get the right to call it? The
   fixture's synthetic maker needs it.
5. **Does DFlow's API build the whole transaction or only the instructions?**
   The router checks instructions; a prebuilt transaction would need the same
   checks on its decoded message. Resolved with the API key.
6. **Grouped markets** share a vault and can't `merge`. Does the 15-minute
   family use groups? The catalog says per market.

## Risks

- Upstream layouts change without notice; the drift checks contain it, they
  don't prevent it.
- The script's maker is a model. A bot that learns its quirks scores well
  without learning world.xyz. Drawing its parameters per seed and keeping a
  hidden set limits that; it doesn't remove it.
- DFlow access is a dependency mtx doesn't control.

## What we learned

- 2026-12-18: BisonFI's program is both Forecast's venue in mtx's fixture and
  one of world.xyz's makers, and `prediCt`'s `Market` discriminator equals
  Forecast's issuer's: the existing fixture work is a head start, not proof
  the programs behave the same.
- 2026-12-18: mtx pins Surfpool `329074c3`, which sits on Surfpool's unmerged
  `feat/humidifi-schema-9-replay` branch, not on its `main`. The Surfpool
  work builds on that line; landing it upstream is part of this RFD's
  delivery.
