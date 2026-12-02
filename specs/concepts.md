# Positions, markets and strategies

Status: draft

A strategy chooses actions. A market identifies where those actions happen.
A position records the resulting assets, claims or obligations. A venue profile
connects these concepts to a protocol's accounts and instructions.

## The distinctions

| Concept | Question | Example |
| --- | --- | --- |
| Asset | What unit can the account own or owe? | SOL, USDC, an LST |
| Instrument | What product is traded? | A SOL perpetual or a spot pair |
| Position | What does the account hold or owe? | Spot inventory, a signed perp position, supplied collateral and debt |
| Market | Where can the account act? | A specific order book, AMM pool or lending reserve |
| Mechanism | How does the interaction work? | Matching orders, swapping against a curve, lending, staking |
| Venue | Which protocol implements it? | Phoenix, Orca, Kamino |
| Strategy | Why and when does the account act? | Market-making, arbitrage, bounded token entry |

An AMM pool is not an additional asset class. Swapping through it changes
[spot inventory](positions/spot.md). Providing liquidity creates a separate
[liquidity position](positions/liquidity.md), with different claims and risks.
The current AMM adapter supports swaps only.

A stake pool issues and redeems an LST. Buying that LST on an order book,
buying it through an AMM, and receiving it from a staking deposit can all
produce the same asset. An unsettled withdrawal is a different claim. See the
proposed [staking mechanism](markets/stake-pool.md).

A money market is a lending mechanism. Its [position profile](positions/lending.md)
keeps supplied assets and debt separate, even when a mandate limits their net.
Market-making is a strategy and can operate on different instruments.

## Authorization and accounting

A mandate authorizes interaction with named markets. Its existing JSON field
`instrument` and strings such as `orca:amm:<pool-address>` retain their spelling.
They are market references, not identities for everything held in a portfolio.
See [market references](mandate.md#market-references).

The same token balance may be visible through several allowed markets. Count
that inventory once when valuing the wallet. Permission to swap through a pool
does not establish support for LP accounting or permission to use an unsupported
instruction. Every action still needs its adapter and mandate enforcement.

## Adding a task

Describe these separately before selecting a task template:

1. The position and its units, valuation, gains and losses.
2. The market mechanism, venue, account identity and supported actions.
3. The strategy decision being evaluated.
4. The mandate measurements and refusal paths for those actions and positions.

A new venue for an existing position usually needs an adapter and venue profile.
A new claim, such as an LP position or delayed withdrawal, needs accounting and
enforcement semantics too. A profile marked proposed is not implementation evidence.
