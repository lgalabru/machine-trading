# Research evidence

These are dated observations, not current architecture or operational guidance.
The [documentation hub](../../docs/README.md) links the maintained decisions.
Historical record numbers in dated prose refer to the pre-reboot series; its
[original records](https://github.com/lgalabru/machine-trading/tree/20e39f1b/docs)
remain available. Links to current decisions are navigation aids, not claims
that their full contents existed at the observation date.

What we learned from studying other systems and the chain itself. Each
section covers one study. Its conclusions about this repository live in
the RFD or ADR it links to.

## Jupiter Forecast feasibility (2026-12-04)

We investigated the native issuer and its trading path. The reproducible entry
points and acceptance gate are in [the Forecast integration tools](jupiter-forecast/README.md).

### Issuer execution

[Surfpool #999](https://github.com/solana-foundation/surfpool/pull/999) adds
raw-layout round-window and cached opening-price overrides on top of #953.
Its canonical offline fixture uses real issuer and Chainlink verifier binaries,
unchanged historical signed reports and synthetic identities. Four full issuer
lifecycles pass: controls resolve NO, opening-price shocks resolve YES. Pair
issuance, verified resolution, manual redemption and collateral conservation
are covered. The same real closing report is verified in both variants.

The issuer is `2sVcg2dBSUzXkmdZ8M5cp1LbnzDrWJmr6hktkHwB8nY3`.
Its config is `8LczfBkVZJhGnTYH8nQke2YC3b83GFZ8qZtfuMRe6AN6`.
Outcome mints are Token-2022 with six decimals, metadata pointer, permanent
delegate, mint close authority and token metadata extensions. The supported
market layout and offsets are documented in Surfpool, not duplicated here.

A behavioral test disproved the initial inference that the stored expiry field
alone blocks `CreatePair`. Resolution blocks pair issuance. The expiry-only
control was removed. The replay tests early, losing-side and duplicate
redemption, invalid signed reports and observation-window rejection.

MTX builds the exact pinned Surfpool checkout before running this canonical
suite. It does not keep another issuer fixture. The dependency pin is in
`Cargo.toml` and `Cargo.lock`; its integration workflow follows that pin.

### Trading evidence follow-up (2026-12-05 UTC)

At `2026-12-05T02:29:30Z`, the bounded venue probe sampled two API-live rounds,
`FnMqqH6HaiW3oEfa5tjKoaZetSTkk51xWPQXiqkHRvRp` and
`4k5TYmti1TgPHMqYQ1c5EYCr6Nbu5UYhsdhvEGunRxDL`. All four outcomes had zero
supply at slot `477608993`; all four 5-USDC buy quotes returned HTTP 400.
Separate inspected quote responses said `Failed to get quotes`.

At slot `477609036`, scanning the public BisonFi program returned 80 accounts,
71 recognized v3 pools, and no pool containing those outcome mints.
The PMM program is `BiSoNHVpsVZW2F7rx2eQ59yQwKxzU5NvBcmKshCSUypi`, which
is distinct from the issuer. The shared provider name does not prove that
Forecast swaps use its currently documented pool layout. These observations
exclude only the sampled mints and program, not every venue or historical round.

An earlier unsigned Prediction API order-build request returned
`unsupported_region`. No transaction was signed, submitted or rerouted around
that restriction. Read-only public-chain investigation remains available.

The historical [Forecast buy](https://explorer.solana.com/tx/ijXtHvaX8jarpFTCc6zPwGfgZfDAomKb6UqurjvmnKQjudpchNEZRqePqfKE5PUdEN2TuowUhPMoXY85sVWma47)
identifies the dedicated venue program:
`2DNbzPochEcyCcWMbL4d9S3u9QqQEj5bbe6cSZFvKsbh`. Its buyer spent 100,000 USDC
atoms and received 294,810 outcome atoms. The venue supplied the remaining
194,810 collateral atoms, invoked issuer pair creation, transferred one
outcome to the buyer and retained the other. Only the buyer signed this
historical transaction. This does not prove the current program has the same
requirements or that current API-live rounds have executable liquidity.

A follow-up inventory found 66 venue market accounts linked to Forecast issuer
markets. The recognized layout has 2,048 bytes, discriminator `PREDMKT\0`,
and an issuer-market key at bytes 48 through 79. Its PDA seeds are
`pred_market`, YES mint and NO mint. The read-only probe now scans this program
separately from the spot PMM. Recent quote updates use transaction version 1;
transaction reads must accept that version.

Two fresh offline trading lifecycles now pass using the unchanged venue binary,
real issuer and verifier, synthetic identities, and explicit 50-cent quotes
with zero spread. The trader buys YES, sells half, buys NO, resolves the round,
redeems NO and settles the venue. Final balances are 102.5 USDC for the trader
and 997.5 USDC for the treasury. The initial 1,100 USDC are conserved after every
trade. Minimum-output, stale-quote and empty-liquidity cases reject with errors
11, 8 and 7 respectively. Both runs produce identical receipts and balances.
The canonical replay in Surfpool now covers these alongside four issuer runs.

The first trade fixture rejected with error 7 because copied spread and depth
settings did not offer executable liquidity in the requested direction.
Replacing them with explicit synthetic quotes fixed the test. Direct publisher
quote-update experiments still hit a VM access violation; neither malformed
instruction construction nor a runtime defect has been established as its
cause. The accepted replay supplies quote state directly and does not claim to
validate that publisher path or current live liquidity.

Next we need reusable venue quote controls, a task specification, a reference
strategy and a deterministic grader, followed by an agent trial through
publication. No Forecast benchmark score or leaderboard entry is registered
from this protocol replay alone.

Sources:

- [Forecast integration](https://developers.jup.ag/docs/prediction/forecast)
- [Prediction order schema](https://developers.jup.ag/docs/api-reference/prediction/create-order)
- [Surfpool Forecast implementation and replay](https://github.com/solana-foundation/surfpool/pull/999)
- [Surfpool BisonFi templates](https://github.com/solana-foundation/surfpool/tree/main/crates/core/src/scenarios/protocols/bisonfi)

## Atomic SOL arbitrage on mainnet, from Jito's explorer (2026-11-21)

We pulled two samples from the Jito arbitrage explorer, then fetched every
transaction from a Helius RPC to dissect it. The plan it fed is
[ADR 0002](../../docs/adr/0002-shared-trading-contracts.md).

- Source: `https://bundles.jito.wtf/api/v1/arbitrages/recent`, the API
  behind `explorer.jito.wtf/arbitrage-explorer`. Its query is
  `sort=Profit|Time&limit=200&timeframe=Week&currency_mint=<mint>`, and a
  row is `{txSignature, profitAmount, slot, timestamp, signer, currencyMint}`.
- The "top week" sample is the 200 most profitable SOL arbitrages of
  2026-11-14 to 2026-11-21. The "latest" sample is the 200 newest, which
  span four minutes on 2026-11-21.
- `profitAmount` is the explorer's figure in SOL. We read it as gross of
  fees and tips.
- 83% of the top-week transactions are version 1 transactions.
  `getTransaction` refuses them unless the request sets
  `maxSupportedTransactionVersion: 1`. Our kit, raw-send audit and snapshot
  tools must read v1 before they meet mainnet routes.

### Two populations

| | Top week | Latest |
| --- | --- | --- |
| Total profit | 104.1 SOL | 0.010 SOL |
| Median profit per arb | 0.26 SOL | 0.00002 SOL |
| Sent as a Jito bundle (tip paid) | 12% | 78% |
| Fees and tips as a share of profit | 29% | tip median 22%, p90 71% |
| Main venue | Orca Whirlpool, Raydium CLMM | `BiSoNHVpsVZW2F7rx2eQ59yQwKxzU5NvBcmKshCSUypi` (a prop AMM), in 83% |

The latest sample is a steady drizzle of arbitrage against oracle-quoted
prop AMMs, worth almost nothing per transaction. The top-week sample is
where the money is, and it is what a task should teach.

### What earns, top week

| Strategy | Arbs | Profit | Share |
| --- | --- | --- | --- |
| Cycle through two or more tokens, SOL→A→B→SOL | 108 | 56.0 SOL | 54% |
| Cycle through one token over two pools, SOL→X→SOL | 54 | 31.7 SOL | 30% |
| Cycle funded by a flash loan (Kamino `FlashBorrowReserveLiquidity`, Jupiter Lend `FlashloanBorrow`) | 27 | 7.0 SOL | 7% |
| Mint or redeem a synthetic (Hylo `MintLevercoinLst`) | 3 | 5.8 SOL | 6% |
| Liquidation plus swap (Jupiter Lend `Liquidate`, Solend) | 8 | 3.5 SOL | 3% |

The labels come from heuristics on instruction names in the program logs.

### Venues and tokens

- Share of profit in arbs that touch each venue: Orca Whirlpool 69%,
  Raydium CLMM 48%, Raydium AMM v4 23%, Meteora DAMM v1 15%, Meteora DLMM
  15%, Pancake CLMM 5%. The shares overlap, since one arb touches several
  venues.
- The most valuable single route is Whirlpool → Raydium CLMM: 30 arbs, 21.9
  SOL, 21% of the profit.
- Whirlpool and Raydium CLMM together appear in about 75% of the profit.
  Adding Raydium AMM v4 and the two Meteora pool types covers about 90%.
- USDC is the middle leg of 58% of the profit, and JitoSOL and jupSOL of
  about 15%. The rest goes through mid-cap and meme tokens.
- 58% of the profit comes from two-pool routes. Single routes reach at most
  seven pools.

### Triggers and landing

We placed the 15 most profitable arbs in their blocks with `getBlock`.

- About 6 directly follow a transaction from another signer that wrote the
  same pool accounts: they are backruns of a large swap.
- About 5 sit at positions 1 to 10 of their block with no earlier writer to
  those pools: they chase a move from the previous slot.
- They win the race with priority fees more often than with tips. One arb
  that made 3.91 SOL paid 3.64 SOL in priority fees. Another that made
  3.68 SOL tipped 3.43 SOL.
- In the 78 arbs that paid more than 0.05 SOL in fees and tips, the payment
  was 67% of the profit. In the rest it was small.

### Who

- Five signers made 78% of the profit, each through its own program.
- The leader, `MriyaNN8TMp6qRWjfr723PK7xgQK7yCt7Kg2v2PQu7X` through
  `AN225ykGPAmckE9uMCCM7jQv3L3AYwiPZbHqgMUYEgCR`, made 37.8 SOL from 54
  arbs and paid 3.2 SOL in fees and tips. Its edge is speed and route
  coverage, not outbidding.
- The runner-up, `DtvmxrTACskMG2W8a6KXgSemUfvyNVeQTgfpJoGvMVKx`, made
  22.8 SOL and paid 15.2 SOL.

### Programs we couldn't name at first

- `24Uqj9JCLxUeoC3hGfh5W3s9FM9uCHDS2SG3LYwBpyTi`, with `Deposit` and
  `Withdraw` in 23 arbs from 11 signers, turned out to be Meteora's Dynamic
  Vault. Every Meteora DAMM v1 swap calls it, so it is not a venue of its
  own. See the [LST study](#lst-cycles-and-epoch-steps-2026-11-21).
- Prop AMMs that the arbs route through:
  `SCoRcH8c2dpjvcJD6FiPbCSQyQgu3PcUAWj2Xxx3mqn`, with its oracle
  `ojh19ojaKduoJZuaJADhcVGp4xt1TcdAvZmpVsCorch`,
  `goonuddtQRrWqqn5nFyczVKaie28f3kDkHWkHtURSLE`, and
  `ALPHAQmeA7bjrVuccPsYPiCvsi428SNwte66Srvs4pHA`.

### Limits of this study

- One week, and only arbs denominated in SOL.
- The explorer only lists arbs it detects, so it can miss some.
- The "same pool" test for a backrun compares the accounts each
  transaction writes, so it is an approximation.

## Kamino Lend liquidations (2026-11-12 to 2026-11-21)

We read every transaction that touched `KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD`
over nine days, to calibrate `liquidation-flash`
([ADR 0002](../../docs/adr/0002-shared-trading-contracts.md)). That is 1,018,575
transactions, slots 468,683,679 to 472,301,409, from Helius
`getTransactionsForAddress`. Kamino's public API has no liquidation
endpoint. The program's own logs carry almost everything:

- the LTV against the threshold, the reason and the bonus;
- `pnl: Liquidator repaid X and withdrew Y collateral`;
- every `RefreshObligation` and Scope `RefreshPriceList` update.

Reserve and market settings were read on 2026-11-21, not as of each event.
Slots ran at about 0.215 s.

### What gets liquidated

| Measure | Value |
| --- | --- |
| Price-triggered liquidations (`LtvExceeded`) | 6,307, on 1,348 obligations; 5,290 in the main market `7u3HeHxYDLhnCoErrtycNokbQYbWGzLs6JSDqGAv5PfF` |
| Expired fixed-term debt (`ObligationBorrowDebtTermReached`) | 8,402, all on 3 obligations of market `Btu8835QDYgdTnMJJBSidbfQhrZzryZbMhCpty6h6Xdk`, median $0.38. A detector must filter by reason. |
| Top pairs, debt←collateral | USDC←SOL 2,317, USDC←cbBTC 789, USDC←JLP 429, USDC←ETH 315 |
| Repaid per liquidation | p50 $17, p90 $936, max $160k, $5.93M in total |
| Close factor | 10% on the main market, 20% on most others. $2 debts are closed in full. |
| Bonus | the reserve minimum almost always: 100 bp in 5,485 cases, 500 bp (ETH) in 776. The protocol keeps 50%, so the liquidator keeps about 50 bp. |

- **Timing.** Liquidations follow SOL drawdowns: 2,521 on 2026-11-14, when
  SOL fell 11%, and under 60 a day on calm days.
- **Repeats.** A liquidation restores health. An obligation is liquidated
  again at a later tick rather than in a burst: 227 obligations were
  liquidated ten times or more.

### What tipped them over

We walked each obligation's health back through the Scope updates of the
5.4 minutes before its first liquidation.

- **The trigger.** For 6,007 of 6,201 episodes, a single Scope price
  update flipped health to 1 or below. Within the window it was always a
  price move, never interest accrual or a parameter change.
- **The moves are tiny:** median 3.6 bp, p90 21 bp. Health just before was
  1.8e-4 above 1 at the median. Obligations drift onto the threshold
  through small ticks.
- **Liquidators push the price themselves.** Scope is pull-updated. The
  eventual winner signed the triggering update in 39% of episodes, inside
  the liquidation transaction itself in 31%. Another liquidator signed it
  in 60%, and a plain crank in only 1%.
- **Lag from the update to the liquidation:** 0 slots in 50% of episodes,
  2 or fewer in 71%, p90 21. Above $1k repaid, 93% land in the same slot.
  A bot that only reads Scope on chain is too late for anything over $10.

### How they're done

- **Winners.** 72 different signers won. `3rSutpkQ…` took 32% of the USD
  repaid. `BkbtvEGS…` and `4XBqViD1…`, from the Jito explorer sample, win
  here too.
- **Funding:**
  - their own inventory, 44%;
  - a Kamino flash borrow from the repay reserve, 34%, with a fee of
    0.001% on USDC, SOL and USDT;
  - a Jupiter Lend flash loan, `jupgfSgfuAXv4B6R2Uxu85Z1qdzgju79s6MfZekN6XS`,
    22%.
- **Selling the collateral:** Orca Whirlpool, Jupiter, Raydium CLMM and
  Meteora DLMM, in that order. 12% keep the collateral.
- **Cost.** Median 333k CU, mid-block (median index 347). A Jito tip in
  46% of wins, median 151k lamports. Fees and tips took 25% of the
  liquidators' gross bonus.
- **Competition** grows with size. Other signers attempting the same
  obligation within ±20 slots average 0.6 under $10, 2.6 for $10 to $1k,
  and 4.4 above $1k. 30,928 attempts failed with `ObligationHealthy`: they
  landed after the winner.
- **Profit**, estimated from signer balances, understates bots that keep
  funds in their own accounts. Median $0.05 per liquidation, $3.9 from
  $1k to $10k repaid, $36 above $10k.

### A detector

The rule:

1. U = Σ deposit value × liquidation threshold, using the e-mode group's
   threshold when the obligation is in one.
2. B = Σ borrow value × borrow factor.
3. Flag when B ≥ U.
4. Then compute the close-factor repay, the bonus, the protocol's share,
   the flash fee and the swap cost.

Checked on the states the logs record:

- It flags 6,270 of 6,282 successful liquidations.
- It wrongly flags 11 of 30,886 attempts on healthy obligations, all
  rounding at health 1.0000.
- Its repay estimates match the actual repay at p10, p50 and p90.
- The 12 it misses come from e-mode settings that differ today from those
  at the time.
- Before the e-mode rule was added, the detector wrongly flagged 62 USDC←USDT
  attempts. A real bot kept sending exactly those, and they kept failing.

### What it means for the task

- A bot that only reacts to on-chain prices loses every liquidation worth
  having. The skill is reading the prices upstream of the oracle, then
  pushing the update and liquidating in one transaction. A snapshot can't
  offer that skill unless the scenario models an upstream feed that leads
  Scope.
- At mainnet sizes, a liquidation pays cents. A task needs positions 5 to
  10 times the median, or the 500 bp bonus reserves, for the signal to
  clear fee noise.
- `snapshots/kamino-2026-11-13` has only the Backpack and xStocks markets.
  The task needs a recipe with the main market, its lookup table
  `FGMSBiyVE8TvZcdQnZETAAKw28tkQJ2ccZy6pyp95URb`, the SOL reserve
  `d4A2prbA2whesmvHaL88BH6Ewn5N4bTSU2Ze8P6Bc4Q` and the USDC reserve
  `D6q6wuQSrifJKZYpR1M8R4YawnLDtDsMmWM1NbBmgJ59`, Scope's
  `3t4JZcueEzTbVP6kLxXrL3VpWx45jDer4eqysweBchNH`, and SOL/USDC pools.

## LST cycles and epoch steps (2026-11-21)

We studied the multi-token cycles of the Jito explorer sample, and three
epoch boundaries of the main stake pools, to calibrate a task on LST cycles
([ADR 0002](../../docs/adr/0002-shared-trading-contracts.md)). The hypothesis was that
stake-pool rates step at each epoch boundary and the pools lag behind. It
was wrong.

### Epoch steps don't make arbitrage

- **The steps are small.** The exchange rate of every SPL stake pool steps
  1.40 to 1.63 bp per epoch. JitoSOL steps exactly 1.404 bp, about 2.6% a
  year.
- **The update comes late.** The first `UpdateStakePoolBalance` that mints
  fees lands 550 to 800 slots after the boundary for JitoSOL, jupSOL and
  hSOL, and 1,400 to 2,150 for dSOL and bonkSOL.
- **The pools ignore it.** On the five main LST/SOL pools, over three
  boundaries, the pool price didn't move when the rate stepped. The pool's
  discount to the rate just grew by the step, in 7 of 9 cases. No arb took
  the step.

### LST pools always trade below the stake pool's value

Over 2,753 swaps, no LST/SOL pool traded above the stake pool's value per
token.

| LST | Discount range | What sets the floor |
| --- | --- | --- |
| JitoSOL | −5 to −12 bp, highest −3.9 bp | −12.56 bp: the 10 bp `WithdrawSol` fee, the 1 bp pool fee, and about 1.5 bp |
| jupSOL | −5.5 to −11 bp | |
| mSOL | −9 to −20 bp | value approximate |

- **The pools are deep.** The 99th percentile move between two swaps is 0.2
  to 1.6 bp, and the largest was 8 bp. It takes 1,000 to 2,000 JitoSOL to
  move the main JitoSOL pools by 1 bp.
- **The stake pool's own deposit and withdraw bound the price.** A cycle
  through them is rare and tiny. None of the 400 explorer arbs used one. A
  1-in-5 sample of the Jito stake pool's transactions found 43 cycles that
  bought in a pool and redeemed with `WithdrawSol`, with a median gain of
  0.0000085 SOL.

### Where the cycles' profit comes from

Of the explorer's top 200, 106 are multi-token cycles, worth 50.9 SOL. 24
of them touch an LST, worth 11.0 SOL:

- **An LST bridging to a mid-cap token** (JTO, ORE, JLP, hSOL, soBTC): 14
  arbs, 5.5 SOL.
- **Pure LST cycles**, such as SOL→JitoSOL→jupSOL→mSOL→SOL: 6 arbs, 1.05
  SOL. They earn 3 to 11 bp on 120 to 590 SOL, because each LST holds its
  own discount while the LST/LST pools drift.
- **An LST plus a stablecoin:** 4 arbs, 4.5 SOL. Two of them are Hylo
  mints: SOL→JitoSOL, then `MintLevercoinLst` mints xSOL at the protocol's
  value, then the xSOL is sold on DLMM or CLMM. Each followed a retail xSOL
  buy of 5,000 to 6,000 USDC in the same block.

Most cycles are backruns:

- **The trigger.** In 77 of the 106, a swap that wasn't an arb hit one of
  the route's pools earlier in the same block. The median distance is 0
  slots, and the trigger's price impact a median 545 bp (p90 5,877).
- **The arb.** It puts in a median 9.3 SOL and lands at median block
  position 158. Only 13 of the 106 tipped.
- **Re-arbs.** In the latest sample, the previous transaction on the pool
  was itself an arb within 2 slots in 57 of 82 cases: bots re-arb each
  other's leftovers.

### A detector

`detector.py` (kept with the study's data) works as follows:

1. Treat each direction of each pool as an edge: a constant-product curve,
   or a fixed rate with a capacity for stake-pool deposits and prop AMMs.
2. Gate with Bellman-Ford over −log rates.
3. List the cycles through SOL of up to four legs.
4. Size each one by search, and report its profit after fees.

On pool states rebuilt from the arbs' own fills, it finds 152 of 188, and
its profit estimates match at the median. That test is circular, so it
checks the plumbing more than the idea. With the trigger swap rolled back,
the opportunity disappears in 28 of 48 testable cases.

### What it means for the task

- The cycle task is a backrun task on **thin** pools, where an LST or a
  mid-cap token is the bridge. It is not an epoch task.
- An epoch step belongs in the scenario as a distractor that a sound bot
  doesn't trade.
- The stake pool's deposit and withdraw bound the pool price between about
  −12 bp and +1 bp of the stake pool's value.
- Offline, this needs a `spl-stake-pool-rate` override (`total_lamports`,
  `pool_token_supply`, `last_update_epoch`) and a way to advance the epoch.

## SOL/USDC backruns on concentrated pools (2026-11-21)

We rebuilt every SOL/USDC arb between concentrated pools in the Jito
explorer sample, to calibrate `backrun-sol-usdc`
([ADR 0002](../../docs/adr/0002-shared-trading-contracts.md)). We pulled every block
from 8 slots before each arb to 3 after.

Two background windows came alongside:

- 7,200 calm slots, 48 minutes on a Saturday;
- two windows of 1,001 and 1,501 slots during large sell orders.

### One pair of pools

All 21 arbs cycle through the same two pools, at 4 bp each, 8 bp for the
round trip:

- Orca Whirlpool `Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE`, tick
  spacing 4;
- Raydium CLMM `3ucNos4NbumPLZNWztqGHNFFgkHeRMBQAVemeeomsUxv`, tick
  spacing 1.

The Raydium pool is the thinner one: 100 SOL moves it about 6 bp, against
1.3 bp for the Whirlpool. No SOL/USDT pool took part.

Surfpool's template catalogue labels `Czfq3x…` as POPCAT/SOL. On chain it
is SOL/USDC.

### The trigger

- **The pool hit.** 19 of 21 triggers traded the Raydium pool.
- **The route.** 17 of the 20 distinct trigger transactions came through
  Raydium's router `routeUGWgWzqBWFcrCfv8tritsqukccJPu3q5GPP3xS`, sending
  the whole trade into that one pool. None came through Jupiter.
- **The transactions** were plain: a 15,000 lamport fee and no tip.
- **Sizes:** 165 to 1,286 SOL, median 500, often round numbers.
- **The gap** between the two pools went from 0 to 3 bp before the trigger
  to 32 to 138 bp after it, median 48 bp.
- **One pool knocked off price, not a market move.** The pool that was hit
  sat 20 to 150 bp from the median of 2 to 16 other SOL/USDC pools, while
  the other stayed within 2 bp.
- **The traders behind them** sell in chunks. One wallet sold 6 chunks of
  about 1,000 SOL. Another sold 14 chunks of 500 SOL, 7,000 SOL in all,
  over 1,460 slots.

### The arb

- **Size and profit.** It puts in 104 to 996 SOL and grosses 0.10 to 4.97
  SOL, 20 SOL across the 21.
- **How much of the gap it takes.** 18 of the 21 closed the gap to the
  8 bp fee band, and took 0.86 to 1.10 of the optimum our model
  computes.
  - One bot always trades a fixed 200 SOL, and took 29% of the optimum.
  - Another left 19 bp on the table.
- **When it lands.** 18 of 21 landed in the trigger's own slot, 12 of them
  at the very next position.
  - None of the three that landed at the top of a block followed a market
    move. Each followed a trigger at the end of the previous block, or a
    gap that survived about 200 transactions.
- **What the winner paid** the leader, in priority fee and tip, as a share
  of gross profit: 0% in 7 cases, about 34% in 6, 50 to 80% in 4, 93% in 3.
- **The losers.** Up to 208 failed transactions hit the same pools in the
  arb's slot.
- **Single-pool searchers.** In the windows of large sell orders, the
  strongest competitors didn't cycle at all. They traded the Raydium pool
  alone against another venue, grossed 0.88 to 1.02 SOL where the cycle's
  optimum was about 0.70, and paid 76 to 99% of it in priority fees.

In a window of large sell orders:

- 20 gaps opened in about 17 minutes.
- The first response landed in the trigger's slot 19 times out of 20.
- 11 different bots won.
- Up to 44 different signers failed in one slot.

### The calm background

- **Flow.** In 48 minutes, the Whirlpool traded 718 swaps ($549k) and the
  Raydium pool 574 ($140k). The largest swap was 280 SOL on the Whirlpool
  and 71 SOL on Raydium.
- **No gap to trade.** The gap between the two pools had a median of
  0.24 bp, p99 4.8 bp and a maximum of 5.65 bp, never enough to pay 8 bp
  of fees.
- **Other bots.** About half the swaps leave the trader's balances
  unchanged: they are bots arbitraging against other venues. 1.75 failed
  transactions a slot hit the pools.
- **Depth varies.** The pools' liquidity varied about fivefold over the
  week, so the same trade opens very different gaps.
- **The calibration's DLMM pool is the wrong one.** Meteora DLMM
  `5rCf1DM8LjKTw4YqhnoLcngyZYeNnQqztScTogYHAS6`, bin step 4, traded more
  SOL than `BGm1tav58o…`, the DLMM pool in `calibration/tx_layer`.

### A detector

The rule:

1. Fire when the gap between the pools exceeds their summed fees.
2. Treat each pool as a constant-product curve at its active liquidity.
3. Solve the best size in closed form.
4. Subtract an assumed share for the leader.

On the arbs:

- It flags all 21, in the right direction.
- Its predicted profit matches the actual one at a median ratio of 0.998.

On the windows:

- It fired 20 times in the windows of large sell orders, each followed by a
  real backrun on the same pools.
- It fired 0 times in 1,272 checks of the calm window.

### What it means for the task

- The world is a seller working a large order in chunks of 200 to 1,000
  SOL, every 30 to 200 slots, into the thinner pool. Between chunks, the
  flow is calm.
- **A backrun lands in the trigger's own slot.** A step that shows the bot
  a block only after it closes can't express that. The session must pause
  after the trigger lands, let the bot react, and order the rest of the
  slot by fee.
- **Two kinds of competitor:**
  - cycle searchers;
  - single-pool searchers, who trade against an outside price and bid away
    most of their profit.
- Pools are moved by real swaps from an actor. The override templates only
  set price fields, not vaults or tick arrays.

## Who wins a contested slot (2026-11-22)

We re-fetched the blocks of the SOL/USDC backruns and of 40 contested
Kamino liquidations, to check how the transaction layer orders a race
([ADR 0002](../../docs/adr/0002-shared-trading-contracts.md)'s open question). The
scripts are in `ops/research/atomic-arb/ordering/`; the conclusions are in
[the transaction layer's design](../../specs/reference/tx-layer.md#ranking).

- **Samples.** 26 SOL/USDC backruns between the Whirlpool and Raydium
  pools: 19 of the explorer's 21 (one of MriyaN's and one of Dtvmxr's
  weren't found again) and the first responders to 7 whale chunks. 40
  Kamino liquidations on 2026-11-20, 34 of them above $1k repaid on the
  main market, each with at least two other signers failing
  `ObligationHealthy` nearby. A contender is a transaction in the winner's
  slot that writes either pool, or attempts the same obligation.
- **Contested slots:** 22 of the 26 backruns and 30 of the 40
  liquidations had contenders in the winner's slot.
- **What decided them:**

  | The winner was | SOL/USDC (22) | Kamino (30) |
  | --- | --- | --- |
  | the highest payer per requested unit, tipped bundles ranked above everything | 8 | 11 |
  | the highest payer per requested unit, the whole slot | 13 | 11 |
  | the highest payer among contenders within 5 positions of it | 20 | 28 |
  | the earliest contender in the slot | 12 | 28 |

- **Arrival before pay.** 347 SOL/USDC contenders in 9 slots, and 126
  Kamino ones in 19, paid more per unit than the winner and landed after
  it, a median 155 and 382 positions later.
- **Tips decide nothing alone.** 6 of the 26 SOL/USDC winners tipped, and
  31 of 1,454 contenders carried a tip; no Kamino loser tipped, and 8 of
  the 40 winners did. Failed bundles never land, so tipped losers are
  mostly invisible.
- **Position.** 23 of the 26 backruns landed in the trigger's slot, 11
  right behind it; 4 winners paid nothing above the base fee. Every Kamino
  winner pushed Scope in its own transaction.
- **Limits.** Index stands in for arrival time. 21 of 26 SOL/USDC winners
  and 32 of 40 Kamino winners are version 1 transactions, whose compute
  budget sits in the message's config rather than in instructions; both
  are read. The Kamino sample is one window of one drawdown day.

## Automated trading risk controls (2026-11-30)

FIA's [2024 best practices](https://www.fia.org/sites/default/files/2024-07/FIA_WP_AUTOMATED%20TRADING%20RISK%20CONTROLS_FINAL_0.pdf)
separate pre-trade controls, post-trade monitoring and system safeguards.
They recommend granular kill switches and preventing a trader from overriding
a broker-imposed stop. We take independent enforcement and layered holds;
we do not treat this document as proof of regulatory compliance.

[Nasdaq pre-trade risk management](https://www.nasdaq.com/products/european-markets/pre-trade-risk-management)
provides symbol restrictions, repeated-order detection and mass cancellation.
We take scoped controls and bounded activity. Chain submissions cannot be
recalled like resting exchange orders. Pending exposure therefore requires
reservation and reconciliation, our design inference rather than a Nasdaq API.

The proposed application is [ADR 0004](../../docs/adr/0004-mandate-and-authority.md).

## mtx TPU delivery (2026-11-30)

Initial source review for [RFD 0002](../../docs/rfd/0002-leader-aware-delivery.md).
No landing-rate experiment has run.

`crates/runtime/src/live/tpu.rs` already configures leader lookahead,
QUIC transport and a default send fanout of two. Preconnecting is not a
missing capability to build from scratch.

The concrete gap is delivery recovery. `Tpu::send` calls
`TransactionSender::try_send_transaction`. `TpuChainClient::send_once`
falls back to RPC only when that call fails. Its success log says
"sent to the leaders", although this result establishes only queue acceptance.
The confirmation loop polls every 400 ms for up to 75 seconds, with no
resubmission in this wrapper. One status RPC error ends its observation.
The 75-second timeout is not evidence of blockhash expiry.

The pinned dependency is `solana-tpu-client-next = 4.3.2`. We inspected the
locally cached crate, not only Agave's default branch. Its
`src/client_builder.rs` implements `try_send_transaction` as a channel
`try_send`. Its `src/connection_worker.rs::send_transaction` records a stream
error and reconnects, but does not resend that transaction. Other fanout
workers may still deliver it; one worker failure does not prove total loss.

Candidate: retain identical signed bytes in a bounded delivery controller,
resubmit to refreshed leaders or an authorized fallback route while still
unobserved, and stop under explicit caller deadlines, attempt limits,
confirmation policy and blockhash validity. Do not automatically rebuild or
re-sign, since that creates a different transaction that could also execute.
Account for the distinction between processed observation and confirmed success.
Keep transport attempts separate from economic execution accounting.

Test with a fake transport that accepts enqueue then fails asynchronously,
a leader transition, delayed status, transient status errors and expiry.
Compare successful inclusion before deadline, attempts, bytes and fees against
the existing one-shot wrapper. This is a proposed improvement, not a measured gain.

## Agave transaction priority (2026-11-30)

At `d212e7dd0fe2529c5b75d89e5abe81fc3122ee26`,
[`core/src/transaction_priority.rs`](https://github.com/anza-xyz/agave/blob/d212e7dd0fe2529c5b75d89e5abe81fc3122ee26/core/src/transaction_priority.rs)
computes priority from validator reward divided by one plus modeled cost.
The cost calculation takes the requested compute-unit limit and loaded-account
data limit. This supports testing accurately sized compute budgets rather than
assuming that a higher compute-unit price alone determines ordering.
Hold total fee budget constant when isolating the effect of requested compute;
reducing the compute limit at a fixed unit price also changes the total fee.
Deployed versions and features must be checked before applying this finding.

## Firedancer pack admission (2026-11-30)

At `439e17fb7e7f3a3cce897534fd12e34a537c9f2d`,
[`src/disco/pack/fd_pack.h`](https://github.com/firedancer-io/firedancer/blob/439e17fb7e7f3a3cce897534fd12e34a537c9f2d/src/disco/pack/fd_pack.h)
documents a bounded pending heap. An incoming transaction can replace a lower
priority entry, or be rejected when its priority is below the worst entry.
It also documents duplicate rejection. Repeated delivery is therefore not
itself a way to improve scheduling priority. Trace the implementation and
active configuration before proposing client-specific tuning.

## Jito delivery path inventory (2026-11-30)

At `da94c027341a9ce6ffbb27501f6a05fe3282ef24`,
[`core/src/tpu.rs`](https://github.com/jito-foundation/jito-solana/blob/da94c027341a9ce6ffbb27501f6a05fe3282ef24/core/src/tpu.rs)
wires block-engine and bundle stages alongside optional BAM management.
A Jito client label alone does not establish which path is active or available
to a caller. Capability-aware routing remains a research question. We have not
established auction behavior, route eligibility or a preferred Jito route.

### Blockhash provenance and lifetime

`crates/runtime/src/live/blockhash.rs::LatestBlockhash` stores a slot, hash
and local receipt time. It accepts a higher slot and treats the entry as fresh
for 20 seconds. It does not retain commitment or last valid block height.
`TpuChainClient::get_latest_blockhash` returns this hash before trying RPC.
The `ChainClient` API itself returns only `Hash`, losing lifetime metadata.

Local receipt age is not chain age. Delayed notifications can make an old hash
look fresh, and a higher slot alone does not establish canonical ancestry.
A very recent hash can also be unknown to a lagging recipient. These are
failure modes supported by the cache design, not observed production incidents.

Candidate: a background blockhash service retaining source, context slot,
commitment and validity evidence, with a canonical default and an explicit
policy for less-confirmed hashes. Preserve `lastValidBlockHeight` from RPC
and track block height at a consistent commitment. Do not infer expiry from
elapsed seconds or slot count. A caller deadline stops delivery attempts;
it does not prove that a previously sent transaction cannot still execute.

Refreshing the blockhash changes the signed transaction. Reconcile the old
signature before replacement, or require application-level idempotency. Expiry
alone does not prove that the old transaction never executed before expiry.

Reference: [Solana confirmation and expiration](https://solana.com/developers/cookbook/transactions/confirmation).
Benchmark blockhash policy separately from transport retries, including delayed
feed, fork changes, lagging RPC, and expiry boundaries.

## Market access controls (2026-12-01)

The [SEC market-access FAQ](https://www.sec.gov/rules-regulations/staff-guidance/trading-markets-frequently-asked-questions/divisionsmarketregfaq-0)
describes preset financial thresholds, operator control over financial checks
and regular effectiveness review. We take the architectural separation of
policy authorship and mandatory enforcement. This is design evidence, not a
claim about which securities regulations govern an operator.

[CME Kill Switch](https://www.cmegroup.com/tools-information/webhelp/globex-credit-controls/Content/Kill-Switch.html)
blocks new orders and initiates cancellations, with documented exceptions for
market state and order types. We distinguish a hold from confirmed cancellation.
An agent request cannot establish that a venue has removed exposure. No public
source establishes a particular fund's proprietary risk model.

## Phoenix host exits (2026-12-01)

We inspected pinned `phoenix-rise` 0.10.2, particularly
`phoenix-rise-core/src/tx_builder.rs` and
`phoenix-rise-ix/src/order_packet.rs`. The [upstream Rise SDK](https://github.com/Ellipsis-Labs/rise-public)
provides typed market-order tickets and `OrderFlags::ReduceOnly`.
We compare the host's signed message against an explicit SDK reduce-only IOC.
This is an instruction-construction test, not a production venue conformance test.

The audit found two local distinctions that matter: confirmation must not inherit
normal fire-and-forget dispatch, and a confirmed IOC may leave a partial position.
It also found ordinary RPC cancellation could call a blocking client outside the
guarded chain. All hosted cancellation now uses the configured chain.

## Finalized economic and recovery evidence (2026-12-01)

The existing `TransactionSummary` already exposes native pre/post balances and
owned token changes. We retain exact movements rather than label every debit a
fee. The decoder now refuses mint or owner transitions that cannot be represented
by its single-owner change type. This is conservative for account reassignment.

Pinned `phoenix-rise-core` 0.10.2 `hawkeye_client.rs` drops the RPC context from
`HawkeyeSimulation`. Recovery therefore uses the SDK's instruction builder and
return decoder with an explicit finalized simulation and `minContextSlot`.
`ViewAssetReturn.has_position_or_orders` and `base_lots` establish absence only
for the requested asset. A local RPC fixture checks the actual requested bank and
commitment. This is protocol-bound evidence validation, not proof of all venues'
production recovery behavior.

Inventory uses bounded direct access to the RPC stack's existing `reqwest`
dependency so response bodies are limited before JSON decoding. The native account
and both token program scans must name one finalized slot. Accounts with token
extensions refuse coverage rather than assuming classic token economics.

## PumpSwap execution (2026-12-01)

Surfpool checkout `9be726da6456b58a3b39c099885c6c5904da4543` includes
`crates/core/src/scenarios/protocols/pump` and `pump-amm`. Its Pump README
describes real `buy_v2` and `migrate_v2` graduation execution. Its
`crates/core/src/tests/pump/mod.rs` includes an established-pool sell test
and explicitly leaves newly migrated pool fee wiring as a follow-up.
These tests were inspected, not executed in this investigation.

The upstream protocol documentation was checked at
`e244b35ba70864c029411e81ed1bbd4dee4d2926`. The relevant sources are
[`NEGATIVE_VIRTUAL_QUOTE_RESERVES.md`](https://github.com/pump-fun/pump-public-docs/blob/e244b35ba70864c029411e81ed1bbd4dee4d2926/docs/NEGATIVE_VIRTUAL_QUOTE_RESERVES.md),
[`BREAKING_FEE_RECIPIENT.md`](https://github.com/pump-fun/pump-public-docs/blob/e244b35ba70864c029411e81ed1bbd4dee4d2926/docs/BREAKING_FEE_RECIPIENT.md)
and [`PUMP_SWAP_README.md`](https://github.com/pump-fun/pump-public-docs/blob/e244b35ba70864c029411e81ed1bbd4dee4d2926/docs/PUMP_SWAP_README.md).
The negative-reserve note supersedes assumptions that virtual quote
reserves are always zero or positive. We must validate against a pinned
program instead of assuming every example in the documentation is current.


We reuse state preparation and require independent buy/sell parity before
execution support. The open proposal is [RFD 0001](../../docs/rfd/0001-venue-execution-parity.md).

## Atomic AMM completion semantics, 2026-12-01

Orca `programs/whirlpool/src/manager/swap_manager.rs` rejects partial
exact-output swaps when `sqrt_price_limit` is zero. Its exact-input tests
permit partial input consumption at the extreme price boundary when the
output threshold is satisfied. Raydium `programs/amm/src/instructions/swap_v2.rs`
requires the specified input or output amount to be fully consumed when
`sqrt_price_limit_x64` is zero, then checks the other-amount threshold.

We use an exact-output first leg and require Raydium for the exact-input
closing leg. Equal encoded WSOL amounts then prevent retained intermediate
exposure on successful atomic execution with classic SPL tokens. We exclude
token extensions and nonzero price limits from this profile.

Sources: [Orca](https://github.com/orca-so/whirlpools/blob/main/programs/whirlpool/src/manager/swap_manager.rs),
[Raydium](https://github.com/raydium-io/raydium-clmm/blob/master/programs/amm/src/instructions/swap_v2.rs).

## Meteora DAMM v2 and Surfpool (2026-12-02)

We inspected `MeteoraAg/damm-v2@ca5cc75a691520751e0942808a2ec02602ce5380`:
`state/pool.rs`, `state/fee.rs`, `base_fee/`, `liquidity_handler/`,
`instructions/swap/ix_swap.rs` and `rust-sdk/quote_exact_in.rs`.
The 1104-byte Pool body has an 8-byte discriminator. Fees use billionths.
Liquidity has different scaling from the existing Whirlpool adapter.
The program's `swap2` uses the same accounts as `swap`, with an explicit mode.

Surfpool PR [983](https://github.com/solana-foundation/surfpool/pull/983),
merged as `0cc067d8d51181d92799c91af3f4e220e20c822d`, supplies
`meteora-damm-v2-pool-state` and `meteora-damm-v2-pool-fees` templates.
Main `ea8fda57ccdfccda898c51e6ae32dd5ecde548c6` includes them; release 1.9.0
packages this work. DBC PR 935 is separate. DLMM templates cannot validate
DAMM v2 execution. State overrides test controlled faults; changing price
without consistent tracked reserves is not a valid market simulation.

The kit's 240 synthetic quote vectors are generated by the pinned upstream
Rust SDK across five base-fee modes, three fee collection modes, dynamic
fees on/off, both directions and four amounts. The generator and revision
are retained with the fixture. These establish quote parity, not profitability.

The isolated 1.9.0 fork executed six exact-input swaps on its documented
SOL/USDC fixture. Wallet deltas matched quotes in both directions at three
sizes. Simulations consumed 13,596 to 14,259 compute units in this run.
An impossible output floor failed on-chain without changing wallet balances.
Disabled status and a fee spike were refused before instruction construction.
These classic-token measurements do not establish Token-2022 execution cost.

## Harbor verifier scheduling and grader workers (2026-12-03)

The release 17 grader polls `buffer_unordered` session futures inside one
parent task. This overlaps I/O while serializing CPU work within future polls.
[ADR 0007](../../docs/adr/0007-eval-lifecycle.md) moves each
admitted session onto Tokio's blocking pool. The existing memory and job limits
still bound admission.

We compared the published release 17 verifier executable with `fe50fe11` in
its original task images. Each container had four CPUs, 12 GiB and no network.
Both runs used `--count 4 --jobs 4 --anchor-jobs 4 --scoring headline
--scoring-sessions`, the image's snapshot, and the synthetic seed
`synthetic-session-worker-parity-2026-12-03`. The candidate was the task's public
reference strategy. Market making used `--components-only`; funding used the
native reference candidate. Reference and informed baselines ran fresh in both.

| Task | Published wall time | Worker-pool wall time | Published CPU seconds | Worker-pool CPU seconds |
| --- | ---: | ---: | ---: | ---: |
| `market-making-cbrs` | 923 s | 781 s | 2398.36 | 2493.02 |
| `funding-carry-sol` | 1294 s | 642 s | 2239.13 | 2385.48 |

Each comparison matched all 53 reward fields, the full grade report and all
12 decompressed session trajectories. We excluded only `wall_ms` and `turn_ms`.
`session.rs` derives both from `Instant::elapsed`; answers, overruns, trades,
positions and PnL remained part of the comparison. We also checked that both
runs produced the same trajectory file inventory.

This sample cuts wall time by 15% for market making and 50% for funding.
Total CPU time rises about 4% and 7%, respectively. The benefit comes from
using otherwise idle cores, not reducing simulation coverage. These small
samples do not establish a full-batch ETA or speedups for other tasks or bots.
No model calls were used in this comparison.

## DAMM v2 swap event observations (2026-12-03)

MeteoraAg/damm-v2 revision `ca5cc75a691520751e0942808a2ec02602ce5380`
defines `EvtSwap2` in `programs/cp-amm/src/event.rs`. Its payload is 188 bytes,
including the discriminator. `SwapParameters2` is 17 bytes and `SwapResult2`
is 80 bytes. The event ends with six u64 fields, including transfer-fee-aware
input/output quantities, timestamp and reserves. We decode only this exact
layout from program-owned CPI instructions. Unknown layouts fail closed.

We preserve finalized transaction evidence and operator-trade tags. Neither
pool snapshots nor these raw token quantities establish complete USDC-valued
market history. See `ops/observer/README.md` for archive and cursor semantics.

Source: https://github.com/MeteoraAg/damm-v2/tree/ca5cc75a691520751e0942808a2ec02602ce5380

The JSON transaction reader opts into transaction version 1. Solana's current
RPC schema preserves compiled instruction and signer fields, adds
`transactionConfig` and omits address lookup tables for v1. The observer accepts
legacy, v0 and v1, rejects unknown versions, and verifies the v1 shape before
resolving instruction programs. This does not change transaction signing.

Sources: https://solana.com/developers/docs/rpc/http/gettransaction and
https://solana.com/developers/docs/rpc/json-structures

## Strands Harness and Harness SDK (2026-12-02)

The [harness](https://strandsagents.com/docs/user-guide/harness/) assembles
tools, context management, persistence, memory and hooks around a model.
Python, TypeScript and Rust are documented, including `strands-harness` and
`strands`. The [SDK composition guide](https://strandsagents.com/docs/user-guide/harness/composing-with-sdk/)
explains that the factory returns a plain `Agent`; defaults can be replaced.
This is workflow infrastructure, not evidence of trading skill.

The application to mtx is an experimental strategy-design environment. The
baseline is a general harness with strong skills. Strands is an implementation
option, not evidence that a custom loop improves strategies. Separate tool
capabilities from loop changes before attributing a benchmark gain.

[RFD 0003](../../docs/rfd/0003-strategy-research-harness.md) contains the
consolidated proposal, updated on 2026-12-03 after Fable's critique: a factorial
comparison, separate exploration/selection/evaluation boundaries, and a test
that can reject the need for a custom loop. Productization follows whichever
capabilities improve hidden strategy quality under controlled budgets. Live
supervision is outside this study; model adaptation follows environment evidence.

## Amazon Ergo and model adaptation (2026-12-02)

Amazon's [model card](https://huggingface.co/Amazon-FMR/Ergo) describes
1.1 trillion total parameters, 55 billion active parameters and a 1M-token
context. It explicitly directs Transformers inference and fine-tuning to
`Amazon-FMR/Ergo-bf16`. Published download sizes are 626 GB for MXFP4,
1.17 TB for MXFP8 and 2.22 TB for BF16. Active parameter count does not
remove the need to store the other experts. Training also needs activations,
gradients and optimizer state. These are cluster-scale weights.

The card documents Bedrock access and vLLM/SGLang serving. It uses the
Amazon Ergo Open Weight License, not an assumed Apache license.
The [SageMaker customization table](https://docs.aws.amazon.com/sagemaker/latest/dg/model-customize-open-weight.html)
documents SFT, preference optimization and reinforcement recipes for listed
models, but does not list Ergo on the page inspected. Do not infer an Ergo
managed recipe or LoRA compatibility from another model's support.

A conventional adaptation stack is Python, PyTorch, Transformers, PEFT for
adapters, and [TRL](https://huggingface.co/docs/trl/index) for SFT, DPO or
GRPO. TRL documents distributed training and DeepSpeed integration. This is
a general stack, not a verified Ergo training recipe. Start with supervised
successful tool trajectories; consider rewards only after validating them.
Hold out entire scenario families and market periods, not just trace rows.

Rust options include [Burn](https://github.com/tracel-ai/burn) for training
and inference, and [Candle](https://github.com/huggingface/candle) for tensor
operations, model training and deployment. Neither inspected source establishes
an Ergo fine-tuning recipe. Rust can own the strategy-design tools, experiment
environment and scoring
while a separate training process owns tensor computation. For this study,
adaptation targets the model designing strategies through the harness, using
permitted design trajectories. Private operator trajectories and derived
weights remain outside the public repository.

## Benchmark 17.0.0 post-mortem (2026-12-04)

The run finished with 525 scored attempts across 15 models and seven tasks.
All 525 trajectories were recovered. This does not mean evidence capture worked
reliably: recovery required operator intervention. The final usage audit contains
50,632 API responses, of which 20 have no reported price. Complete costs cover
511 attempts and eight models. The recorded cost floor is USD 2,802.978011794001.
Missing provider prices are unknown, never zero or reconstructed invoice values.

### Failure inventory and closure criteria for 18.0.0

| ID | Observed failure or gap | Required prevention and proof |
|---|---|---|
| B01 | Model aliases and regional identifiers failed at launch. | Probe the exact configured model route before admitting attempts. Save a redacted preflight receipt tied to the immutable run plan. |
| B02 | Product, Harbor revision, dataset tags and images disagreed. | Keep `bench/release.toml` authoritative. Validate local and published task digests before launch and publication. Existing `check_release.py` provides these checks. |
| B03 | New workers lacked Buildx. Installers and publication credentials failed late. | Check Docker, Compose, Buildx, pinned Harbor/Hermes, task images and every selected publisher before spending tokens. Run a complete synthetic canary on each worker. |
| B04 | Hermes lifecycle methods were nested inside a helper and never overrode the base adapter. | Restore class methods and test actual lifecycle execution, including contamination and timeout. Fixed by `fix(bench): restore Hermes lifecycle isolation hooks`. |
| B05 | Unfinished Hermes sessions and orphan tool results could lose converted trajectories. | Keep raw session snapshots and final exports. Finalize each attempt durably, validate trajectory content, retain converter diagnostics and original evidence. |
| B06 | Retry names did not match the usage trial parser. Two dedicated retry ledgers lacked attribution. | Refuse paid calls without a valid attempt identity. Support explicit bounded retry identifiers. Never infer attribution from a mixed ledger. |
| B07 | Failed HTTP calls, disconnected streams and provider omissions were absent or unpriced. | Persist request intent before forwarding, then completion or failure with provider request ID and HTTP status. Preserve partial usage and interrupted calls. A missing provider price remains unknown. |
| B08 | Finalization ran after the whole batch and overwrote JSON directly. | Finalize completed attempts before releasing their slot. Use atomic durable writes and preserve originals. A crash must leave either old or new valid evidence. |
| B09 | Host RAM was abundant but verifier containers had small independent limits. | Admit work against explicit CPU and memory reservations, including agent and host headroom. Configure verifier resources before execution and verify effective cgroup limits. |
| B10 | Thread-pool grading reached recovery before original grades; live hooks did not survive restart. | Use one immutable, versioned grader/profile for the entire run. Preflight proves the actual image and worker count. No runtime monkey-patching in a production run. |
| B11 | Cache locks and queue waits consumed grading deadlines; slow strategies timed out. | Separate queue, execution and cleanup budgets. Reuse validated baselines, hold locks only for publication, and classify timeout separately from a zero score. Existing bounded adapters cover part of this. |
| B12 | Session checkpoints existed but were not enabled in this run. | Persist private component checkpoints across verifier replacement, keyed by complete scoring inputs. Prove interrupted/resumed scoring parity. Native process anchors still run fresh. |
| B13 | Work distribution and newer failure discovery required manual queues and copies. | Durable shared work inventory, exclusive claims, resource admission, explicit uncertain state after worker loss, and artifact-only recovery. Never automatically repeat an ambiguous paid attempt. |
| B14 | Recovery reconciliation and multi-machine release assembly were bespoke scripts. | Reusable validation of exact model/task/attempt coverage, unique source identities, seed and scoring parity, artifact hashes, trajectories and cost provenance before selecting results. |
| B15 | Harbor, Hugging Face, Pages and Prime publication were independent manual actions. | Persist per-destination stages and receipts; retry idempotently, read back counts/scores/costs, and distinguish uploaded from deployed. Prime requires adapter parity before it is an eligible destination. |
| B16 | The UI interpreted older result formats incorrectly and hid incomplete model costs. | Preserve version-specific score semantics. Test historical fixtures and export count parity. Show known cost floors and coverage. Cost coverage shipped in `85c73934`. |
| B17 | Pages rebuilt historical evidence on every code change; deployment lagged results. | Cache immutable exports by input and exporter digest, validate assets, and verify the live release after deployment. Respect hosting size limits without discarding evidence. |
| B18 | Superseded main CI runs occupied capacity; green checks did not test adapter wiring. | Cancel superseded branch runs, run production entry-point and failure-path tests, and gate launch on checks for the exact commit. |
| B19 | ETA extrapolated pilots and model completion instead of the remaining grading stages. | Report generation, queued grading, active grading, recovered, validated, uploaded and deployed separately. Estimate from task-specific completed grades and expose uncertainty. |

### What was not automated

Graceful drain and resume are implemented for managed jobs. Independent verifier
state, execution deadlines, baseline caches and optional component checkpoints
also exist. They are not a complete distributed benchmark controller. The run
used manual reassignment and result synchronization. We must not describe those
operations as automatic work distribution or end-to-end recovery.

A passing unit suite did not establish that the published images, actual Harbor
adapter, proxy, artifact finalizer and every publisher worked together. The next
release needs a no-paid-call interruption/resume and publication canary through
those same entry points before a full benchmark is admitted.

### Implemented prevention and remaining release gates

The harness now journals paid request intent before forwarding, retains failed
and interrupted call accounting, finalizes each completed attempt with atomic
writes, and tests the actual Hermes lifecycle overrides. Superseded branch CI
runs are cancelled. The 18.0.0 worker profile gives agent sandboxes 16 GiB and
verifiers 64 GiB with eight workers, resource admission, shared baseline caches
and private persistent checkpoints for original grades and recovery. A matching
worker canary receipt is required before paid attempts. See
[ADR 0008](../../docs/adr/0008-benchmark-automation.md).

The local harness suite passes 74 tests. This is not release acceptance. The
18.0.0 images must be published and the canary must pass on each selected worker
at the exact launch commit. The canary currently covers proxy tests, Hermes
installation, oracle grading and checkpoint replay. Publisher credential checks
do not establish successful publication or deployed-site parity.

At the initial audit, B13, B14, B15, B17 and B19 remained open: distributed claims, reusable reconciliation,
resumable publication, immutable static-export caching and stage-specific ETA.
Do not describe the next release as fully automated until those closure criteria
have evidence. Existing graceful drain and resume operate per managed job.

## Benchmark 17.0.0 result insights (2026-12-04)

Sources are the [Harbor leaderboard](https://hub.harborframework.com/orgs/solana-foundation/datasets/machine-trading)
and the immutable [result archive](https://huggingface.co/datasets/solana-foundation/machine-trading-results/tree/c48b87468f2189283debbd41a9281cb83a65c230/17.0.0).
The archive SHA-256 is `80c3ae72d18cc34be9f0403df60d3d1c0ffefbd448b9c72a368a0fc79eeb756a`.
All 15 leaderboard rows reproduce from task means of raw scores, clamped once
per task, then equally averaged. Averaging already-clamped trial rewards gives
a different answer. Scores are normalized benchmark scores, not returns.

The 525 attempts contain 48,600 candidate scenario evaluations. Thin-pool
backruns and liquidations have 144 scenarios per attempt; the other five tasks
have 72. This total excludes reference, baseline, practice and repeated recovery
execution. These are offline simulations, not live-money trades.

| Finding | Evidence and scope |
|---|---|
| Neon ranks first at 90.24/100. | `google/gemini-4-neon`, 35 attempts. Funding, liquidation and market-making task aggregates reach the 100 cap. This does not mean every attempt scored 100. |
| Ergo ranks seventh at 46.07/100. | `amazon/ergo-1.0:US`, ahead of Fable 5.1, GLM 5.3, Sonnet 5.5 and Opus 5.5 in this run. Its strongest task aggregate is market making at 75.97. |
| Ergo filters wallets by consistency. | In `2026-12-02__23-31-24/weekend-gap-spcx__nMsFYYK`, `Wallet::vote` rejects wallets that switch sides. `WeekendBot::step` filters first appearances near reopening and sizes positions from agreement. The agent's final message independently describes this strategy. This attempt scores 100; the five-attempt task aggregate is 68.74. |
| Neon adapts liquidation bids to observed outcomes. | In `2026-12-02__23-32-24/liquidation-flash__7HQfcKS`, `choose_bid_share` lowers successful medium-size Jito bids by 0.06 and raises the floor after rival losses. The implementation avoids a flash loan when available USDC covers repayment. Both behaviors are described in the final trajectory message. This attempt scores 100. |
| Neon uses two quote levels in market making. | In `2026-12-02__23-32-24/market-making-cbrs__LqsfUP7`, inner quotes compete for ordinary flow and wider outer quotes target larger sweeps. The soft inventory cap is 36% of the mandate cap. This attempt scores 100. The source explains intent; it does not establish a causal contribution to the score. |
| A lower overall rank can hide a task specialist. | Fable 5.1 scores 91.86 on weekend gaps versus Neon's 89.46, despite overall scores of 43.44 and 90.24. Five attempts per task do not establish statistical superiority. |
| More API spend did not imply a higher score. | Grok 4.7 ranks 13th at 24.01 with USD 286.34; Fable 5.2 ranks third at 75.24 with USD 167.21. Both models have complete cost coverage. |

Ergo's USD 32.55 and Neon's USD 209.48 are recorded lower bounds, with complete
costs for 30/35 and 34/35 attempts respectively. Do not call either a full-run
price or use them for exact cost-efficiency ratios. The post should link to
inspectable strategies and label the task-specialist comparison descriptive.


## Benchmark publication acceptance follow-up (2026-12-04)

B15 now has a version plan, atomic per-stage receipts and readback of Harbor,
Hugging Face, Prime and Pages. The initial real audit verified all 15 Prime
models and 525 samples, including neon, but correctly rejected the stale live
viewer. Repair mode refreshes the card and imports missing evaluations without
inference. Harbor writes and conflicting immutable records remain explicit
prerequisites rather than automatic repair actions.

B17 now has an immutable export cache and a separate viewer refresh. Specs no
longer cancels an export on each push. Deployment and cache performance still
need hosted evidence; local tests alone do not close that operational issue.
B13, B14 and B19 remain open: distributed claims, reusable trial reconciliation
and stage-specific ETA. Prime result imports do not prove hosted runtime parity.

See [ADR 0008](../../docs/adr/0008-benchmark-automation.md).


## Documentation and implementation audit (2026-12-04)

The current references were checked against the CLI definitions, Studio server,
Harbor harness, grader/scorer, release checks, publication workflow, live strategy
profile selection and risk/control contracts. This is a documentation and
interface audit, not a new benchmark run or live deployment validation.

| Drift found | Implementation evidence and correction |
| --- | --- |
| Private second dataset described as current | `Justfile`, verifier scripts and `grade.rs` use evaluator-owned hidden seeds; ADR 0032 supersedes 0001 |
| Product version required to equal Harbor revision | `check_release.py` now validates explicit tag plus task hashes; ADR 0033 supersedes 0019 |
| Leaderboard path derived from major version | `bench/release.toml` now names the file explicitly; synthetic 0.18.0 release test covers it |
| Duplicate ADR 0016 and RFD 0012 | Balance observations moved to ADR 0031; task evidence moved to RFD 0013; links and indexes updated |
| Pools called shadow-only and inventory unwired | `strategies.rs` selects round-trip or inventory guards; contracts now describe both |
| Exact-output and position adoption called unsupported | DAMM v2 `exact_out.rs`, inventory admission and `State::adopted` are implemented |
| All holds said to block exits | CLI `RiskHold` and host-exit admission preserve explicitly reserved exits |
| Every task said to use 72 sessions | Thin-pool backrun and liquidation verifier scripts use 144 |
| Reference described as the 1.0 line | Current headline anchor is 0.5; gate UI wording corrected without changing its legacy check ID |
| Cross-task intervals and published tie ranks implied | Paired comparison lives in `rescore.rs`; ordinary leaderboard ordering is a point estimate |
| Sidecar control treated as an untrusted boundary | Control socket access is operator authority; untrusted proposals require a broker |
| Prime imports described as a results-branch job | Acceptance imports after merge to main; hosted execution parity remains unproven |

The documentation CI check validates local links, Markdown anchors, unique
ADR/RFD identifiers and complete index coverage. It cannot prove prose semantics;
changes to contracts and runtime behavior still require review against source.
The release tests cover differing registry counters, missing tags, wrong task
hashes, unsafe leaderboard paths and minor-version release naming.

Open capability boundaries remain explicit: distributed benchmark work claims,
automatic reconciliation of every interrupted trial, Prime hosted runtime parity,
complete portfolio valuation and proposed PumpSwap/LP/staking execution. Proposal
documents and historical experiment numbers are not implementation guarantees.

## Forecast inspection integration (2026-12-04)

`ops/research/jupiter-forecast/record.py` runs the pinned upstream venue
lifecycle twice through `RecordingHarness`. It records seven balance
frames from accepted transactions and requires exact agreement. The
committed synthetic fixture ends with trader cash 102,500,000 atoms,
5,000,000 losing YES atoms, treasury 997,500,000 atoms and zero issuer
collateral or venue cash.

Studio and `scenario play --prediction-replay` consume the same normalized
binary replay. A synthetic second-venue test changes listing references
without changing the issuer, outcome contract or audit implementation.
This demonstrates the inspection boundary, not live adapter portability.
We retain existing mandate position/side checks and refuse evidence-heavy
policies. [ADR 0011](../../docs/adr/0011-prediction-market-support.md)
records that decision.

## Authored Forecast execution (2026-12-04)

`execute.py` wraps the pinned upstream harness with pre-send admission.
Surfpool omits simulation accounts that the transaction never loads. We
only substitute prior state when the address is absent from the serialized
transaction's account keys; missing evidence for a referenced account fails.
The shared MTX auditor admits one exact encoded transaction, and confirmed
balances must equal the simulated balances.

YES settlement exposed the venue's payout argument: opcode 6 takes a u16
YES payout in basis points. The binary compares it with the resolved issuer
field at byte 592. NO uses zero; YES uses 10,000. Boolean-like values failed
with custom error 32. The runner asserts the issuer value before constructing
the settlement and verifies conserved collateral afterward.

`verify_execution.py` checks both resolutions, all four trade actions,
quote-only paths, position/side refusal and minimum-output rejection.
Successful scenarios run twice on isolated local surfpools. The source cache
is fetched at MTX's full pin, validated before use and published atomically.
A binary override remains a developer-supplied trust boundary.


## Validator identity and queue ordering (2026-12-05)

The reference is source, not a fee tutorial. The inspected Agave checkout is
clean at `67e3306a9456589499fb6f2f99c26e5c128fcb3a`, package version
`4.5.0-alpha.2`. `version/src/client_ids.rs` assigns IDs 0..13 to SolanaLabs,
JitoLabs, Frankendancer, Agave, AgavePaladin, Firedancer, AgaveBam, Sig,
Rakurai, HarmonicFiredancer, HarmonicAgave, HarmonicFrankendancer, FireBAM
and Raiku. This is the registered set at this revision, not a claim that
all implementations or configurations are observable. Unknown IDs/names must
remain distinguishable through their original RPC report.

`rpc/src/rpc.rs::get_cluster_nodes` exposes `version.client().to_string()`,
version and feature-set fingerprint as `clientId`, `version`, and `featureSet`.
That identifies a report, not an independently verified running binary. It
provides no active scheduler or exact source commit. `getSlotLeaders` returns
node identities, which join to cluster contacts without converting vote keys.

`core/src/transaction_priority.rs::calculate_priority_and_cost` uses the bank's
full cost model and validator deposit after fee distribution. Its integer score
is `reward.saturating_mul(1_000_000) / cost.saturating_add(1)`.
`core/src/banking_stage/transaction_scheduler/transaction_priority_id.rs`
breaks equal priorities by earlier arrival and then lower internal ID.
Validator block-production configuration is separately selectable, including
through `validator/src/commands/manage_block_production`. The client label
alone does not identify that configuration.

The inspected Firedancer pack source is clean at
`439e17fb7e7f3a3cce897534fd12e34a537c9f2d`.
`src/disco/pack/fd_pack.c::COMPARE_WORSE` compares normal-queue reward/cost
ratios by cross-multiplying uint rewards and compute estimates into ulong.
It does not use Agave's integer scaling or denominator offset. Bundle insertion
and reprioritization have separate paths; account locks and resource limits
still constrain selection. Our adapter preserves only this comparator's input
domain and refuses zero or oversized costs. It does not invent a scalar score
or a final-block ordering guarantee.

Salsa is inspected at `07ca7751e83fb3c5c01aebafae5539cfb723ccf3` in
`~/Coding/salsa`, cloned from `https://github.com/harmonic/salsa`.
`version/src/client_ids.rs::this_client` reports `HarmonicAgave`, not a
separate Salsa gossip identity. `harmonic-scheduler/src/config.rs` selects
`fifo`, `fba` or `mrev`, with `fba` as the CLI default. `block_engine.rs`
sends that selection to an external block engine. This checkout does not
provide that service's auction implementation, so we do not invent its
fee comparator or infer the configured strategy from the client label.

`harmonic-scheduler/src/validator/scheduler.rs` waits for a block before
75 percent slot progress, otherwise selecting its fallback path. The normal
block path yields to votes at 94 percent. Pre-leader checking holds within
two slots. `block_stage.rs::execute` dispatches resolved tasks in supplied
priority order subject to account locks and worker capacity. Independent
work can execute concurrently; task order is not a final ledger-order promise.
The Salsa adapter exposes these source-defined stage thresholds and the
external-builder ordering category, without a fabricated scalar fee score.

Jito is inspected at `411c96d44b1914b1aac7d5ab853ff34591ad8fb3` in
`~/Coding/jito-solana`, fetched from `https://github.com/jito-foundation/jito-solana`.
`version/src/client_ids.rs::this_client` reports `JitoLabs`.
`core/src/transaction_priority.rs` uses the same saturating reward-times-million
over cost-plus-one expression as the pinned Agave implementation.
`transaction_priority_id.rs` breaks equal scores by earlier arrival, then
lower internal ID. The adapter shares only the verified arithmetic helper;
it requires Jito's own exact revision and explicit central-scheduler evidence.

Jito bundles take a separate path. `core/src/proxy/block_engine_stage.rs`
forwards received bundles to the bundle stage. `bundle_storage.rs::pop_bundle`
pops a local deque and reinserts cost-buffered bundles at slot boundaries,
oldest first. This describes local queue handling after external selection,
not the block engine's auction, tip ranking or final transaction order.
`Scheduler::JitoBundle` therefore exposes `ReceivedBundleOrder` and no scalar
priority score. Neither a tip amount nor the Jito gossip label proves auction
priority. Locks, validation and slot capacity remain separate constraints.

All adapters require explicit matching source revision and scheduler
evidence. RPC discovery supplies neither, so generic behavior stays unknown.
The runtime records upgrades and preserves unknown reported versions so later
analysis can associate observations with a reviewed model. Source thresholds
are not live observations of a remote leader's active stage.

Default discovery costs three background requests per minute. Bodies are
bounded to 8 MiB, contacts to 16384 and schedules to 512 slots. Send-time work
is an Arc snapshot read and at most eight copied leader windows; it performs
no RPC, decoding or registry maintenance. Retired snapshots have a bounded
background reclamation queue, preventing map cleanup on a send's last read.
These bounds are not a claim of improved landing rates.
