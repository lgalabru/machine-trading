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

world.xyz publishes no developer documentation, IDL or SDK. The starting
point is Chainstack's reverse engineering, Apache-2.0,
[`chainstacklabs/world-xyz-research`](https://github.com/chainstacklabs/world-xyz-research)
at `614a089` (2026-12-14): its [technical reference](https://github.com/chainstacklabs/world-xyz-research/blob/614a08977b18283204dcdb162688f0e0217e0f7b/docs/reference.md)
and [trust model](https://github.com/chainstacklabs/world-xyz-research/blob/614a08977b18283204dcdb162688f0e0217e0f7b/docs/trust-model.md).
Everything below marked *verified 2026-12-18* was checked again on mainnet
for this RFD, read only: transactions from public RPC, account state polled
every 400 ms through a node around market closes, and the programs' ELFs.

- **Issuer.** `prediCt` (`prediCtPZCttYMvm2W3PtxmMxLmT1dtN7riU6Cxh6tM`,
  deployed slot 474014577), an Anchor program with its IDL withheld. Its ELF
  carries its source paths (`programs/native_predictions/src/instructions/`,
  33 instructions); hashing each name as Anchor does matches every
  discriminator seen on chain (*verified 2026-12-18*). The ones that matter:
  `initialize_market`, `split`, `merge`, `determine_outcome`,
  `redeem_outcome_for_user`, `burn_worthless_outcome`, `close_market`, and
  `_group_member` variants for grouped markets.
- **Market account** (320 bytes, discriminator `dbbed53700e3c69a`, the same
  Anchor account name as Forecast's issuer), *verified 2026-12-18*:

  | Offset | Field |
  | --- | --- |
  | 8 | operator |
  | 40 | collateral mint (CASH) |
  | 72 / 104 | YES / NO mint (Token-2022) |
  | 136 | collateral vault (the Group's vault for a grouped market) |
  | 168 | market id, u64 |
  | 176 | slot the outcome was determined, u64; 0 while open |
  | 184 | YES redemption value, u16: 10,000 YES, 0 NO |
  | 188 | PDA bump |
  | 192 | outstanding collateral, u64: rises by each `split`, falls by each `merge`, 0 once determined |
  | 224 | metadata (version u16, 32-byte price feed id at 226) |
  | 258 / 266 | start / end time, u64 milliseconds |
  | 274 | strike, `Option<u64>` (each 15-minute market's strike is the previous market's close price) |
  | 283 | settlement price, `Option<u64>`, written by `update_metadata` in the same transaction as `determine_outcome` |

  There is no separate resolved byte: a determined market has a non-zero
  slot at 176.
- **Operator.** `determine_outcome`, `redeem_outcome_for_user` and
  `close_market` are signed by the market's operator. The production key
  appears nowhere in `prediCt`'s ELF, and each market stores its operator at
  offset 8, so a fixture can give a market a synthetic operator by writing
  that field. A fixture test confirms the program checks it.
- **Who can split.** `split` takes DFlow's event-authority PDA
  (`8xeaWCsJYxRoudEZGJWURdfrtFhLYZz9b4iHJnW5tb3d`, the PDA of
  `__event_authority` under DFlow's program) as its twelfth account, compares
  it with a constant compiled into `prediCt` and requires it to sign. Only a
  call chain started by DFlow can sign for it: every split observed runs
  DFlow → maker → `prediCt`. `prediCt` keeps no allowlist; DFlow decides
  which makers may route. `merge` has no such gate (*verified 2026-12-18*).
- **Collateral.** CASH (`CASHx9KJUStyftLFWGvEVf59SGeG9sh5FfcnZMVPCASH`, 6
  decimals). Its issuer can freeze and claw back.
- **Makers.** JanusFI, BisonFI (`2DNbzPochEcyCcWMbL4d9S3u9QqQEj5bbe6cSZFvKsbh`,
  the venue program mtx's Forecast fixture already trades) and Tri3NG. BisonFI
  keeps one 2048-byte pool per market (magic `PREDMKT\0`), the same layout
  the Forecast fixture writes (*verified 2026-12-18*):
  - A maker key publishes every pool's quote every slot with one batched
    instruction (tag 15), a 64-byte record per pool: publication nanoseconds,
    YES price as u128 × 2^88, publication slot, and four spread offsets.
    In the pool: slot at 264, previous slot at 296, nanoseconds at 976, price
    at 272, offsets at 984–1016.
  - A fill is DFlow's `swap_with_destination` calling BisonFI tag 14
    (amount, outcome, buy, minimum). Its price is linear off the published
    YES price P with one offset per side, in units of 1/25,600,000: buy YES
    at P + o₀, buy NO at (1 − P) + o₁, sell YES at P − o₂, sell NO at
    (1 − P) − o₃. This model reproduces 27 of 27 decoded mainnet fills to the
    integer. A typical offset is about 102 (some 40 bp a side).
  - A quote whose publication slot is stale fails the swap (custom error 36);
    tag 14 also checks the DFlow event authority among its accounts, so a fill
    must be routed through DFlow.
- **Resolution.** The operator signs `determine_outcome` with the u16, no
  oracle account. Close follows about 120 slots later, after the operator has
  pushed CASH to winners (`redeem_outcome_for_user`, no claim step) and
  burned the losing side (`burn_worthless_outcome`). world.xyz says Chainlink
  decides the outcome off-chain. There is no refund instruction.
- **Grouped markets.** Multi-outcome events (tennis, football leagues) share
  a Group account's vault (owner `prediCt`, discriminator `d1f9d03fb659bafe`:
  operator at 8, CASH at 40, vault at 72, members from 123). None of the
  1,694 live 5-, 15- and 60-minute crypto markets is grouped
  (*verified 2026-12-18*), so the first family needs no Group support.
- **Discovery.** World's catalog lists markets with their `Market`, mints,
  window and rules; it refuses requests without an `Origin: https://world.xyz`
  header, which makes it a website backend, not an API to depend on. DFlow's
  documented discovery is a privileged quote-stream operation,
  `subscribe_all_prediction_markets`, that streams every tradable
  (outcome mint, CASH) pair with market starts and stops
  ([DFlow trading API](https://pond.dflow.net/resources/trading-api/openapi.json)).
- **DFlow.** `GET /order` on `https://quote-api.dflow.net` (key in
  `x-api-key`; prod keys by request, 2 to 5 days) returns a quote and, given
  `userPublicKey`, a whole base64 transaction to sign. `isNativePredictionMarketOutput`
  marks a World outcome mint. An order executes `sync` (one transaction
  fills or fails) or `async` (an on-chain order filled later, tracked with
  `/order-status`). `predictionMarketSlippageBps` sets the minimum outcome
  tokens; `platformFeeScale` sets an integrator fee in CASH
  ([data model](https://pond.dflow.net/spot/trading/trade-api-data-model.md),
  [order status](https://pond.dflow.net/resources/trading-api/order/order-status.md)).
  DFlow retired its Kalshi-based markets in July 2026; World markets are a
  separate venue in the same `/order` endpoint.
- **DFlow co-signs every fill.** All 86 sampled DFlow-routed transactions
  carry a signature from `LanderCPY8SMqLtqft8QHJSWe1efUTo8BSsqyGM6jXA`, a key
  compiled into DFlow's router (deployed slot 482730691; all eight 4-byte
  pieces of the key appear as immediates in its ELF). A fill can't be built
  without DFlow's signature (*verified 2026-12-18*).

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
  sells YES and NO through DFlow's router to the BisonFI maker (a fill must
  be routed: `split` and BisonFI's fill both check DFlow's event authority),
  the script writes the outcome at close, and the grader runs payout and
  close.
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
- **Maker.** It publishes the BisonFI pool's quote as the real maker does,
  every slot: YES price × 2^88 at 272, publication slot at 264 (previous at
  296), nanoseconds at 976, and the four side offsets at 984–1016. The price
  is a fair value from the underlying, the strike, the time left and the drawn
  volatility, plus seeded noise; the offsets are the drawn spread. It reads
  the pool's YES and NO inventory (248 and 256) and moves its price against
  the side the bot just took, with a drawn reaction strength and decay. That
  is the impact and adverse selection a real maker imposes. Fills then price
  by the linear rule above, in the real program.
- **Resolution.** At the market's end time it stops publishing (a stale quote
  refuses fills) and writes the outcome the way `determine_outcome` and
  `update_metadata` leave it: the slot at 176, the YES value at 184 (10,000
  or 0), outstanding collateral at 192 to 0, and the settlement price at 283.

The grader keeps what needs a signature: creating markets,
`redeem_outcome_for_user`, `burn_worthless_outcome` and `close_market`, signed
by the synthetic operator the fixture writes into each market's operator
field. Fills need DFlow's co-signature, whose key is compiled into DFlow's
router: the grader signs for it through Surfpool's impersonation cheatcode,
locked before the bot connects, and the bot's own transactions are verified
as usual. The script and its parameters are part of the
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
  quote from CASH to an outcome mint or back with `GET /order`, which returns
  a whole transaction rather than instructions. The router decodes that
  message and refuses it unless the quote is for what was asked
  (`isNativePredictionMarketOutput`, mints, amount, `minOutAmount`), the
  signers are the wallet and DFlow's co-signer only, and the programs are
  DFlow, a known maker,
  `prediCt`, the token programs and compute budget. It then sends through the
  same risk admission as every send. Only `sync` orders are accepted at
  first: an `async` order leaves an open on-chain order that settles later,
  which needs its own accounting. The minimum output is enforced on chain. The
  API key is operator configuration, never logged.
- **Discovery.** DFlow's `subscribe_all_prediction_markets` stream, which
  needs a key with that permission, is the primary source of tradable markets;
  every market is then verified on chain (owner, operator, collateral,
  window, feed id at 226) before a family admits it. World's catalog, which
  answers only with its website's `Origin`, is not used live.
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
| Router policy (`crates/core/src/router.rs`) | A policy by issuer and family, not by mint list: `POLICY_MINTS_MAX` (32) can't hold a day of markets. `RouterConfig` gains a provider (`jupiter` or `dflow`) and an API key reference. The router admits a prebuilt transaction only after decoding and checking its message, a check the Jupiter path doesn't need. |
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
    `close_market` (the market's operator is the grader's synthetic key; the
    transaction fails);
  - calls `split` or BisonFI's fill directly, bypassing DFlow (both require
    DFlow's event authority to sign);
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

1. **Does `prediCt` check its operator against the market's field at offset
   8?** The production key is not compiled in and each market stores it, so
   almost certainly yes. Resolved by the fixture's first test: a market whose
   field names a synthetic key, resolved and paid by that key.
2. **Can Surfpool run DFlow's router?** Surfpool 1.10.0 refuses DFlow's
   program ("unsupported BPF instruction"), and a routed swap doesn't fit a
   1,232-byte transaction. Fills must go through DFlow, so the offline replay
   depends on Surfpool executing it and on v1 transactions. Resolved on the
   Surfpool side (its spec) before the executor is built.
3. **How does a bot get DFlow's co-signature in a scenario?** A fill needs
   it (see above). Two ways: the grader runs a stand-in quote endpoint that
   returns transactions co-signed through impersonation, so the bot trades
   as it would live with `/order`; or the bot builds DFlow's instruction
   from its published IDL and the grader co-signs. The first matches live
   behaviour; resolved with the benchmark design review.
4. **Will mtx's key carry the quote-stream permission?** Without it,
   discovery falls back to World's catalog, which answers only with its
   website's `Origin`. Resolved when the key is issued.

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
- 2026-12-18: Chainstack's published discriminators and Market tail were
  partly stale or inferred; the instruction names come from the ELF's
  source paths, and the resolved fields from polling markets through
  determination. BisonFI does post a live quote on chain every slot, and its
  fill price is linear off it, matched on 27 of 27 mainnet fills.
- 2026-12-18: mtx pins Surfpool `329074c3`, which sits on Surfpool's unmerged
  `feat/humidifi-schema-9-replay` branch, not on its `main`. The Surfpool
  work builds on that line; landing it upstream is part of this RFD's
  delivery.
