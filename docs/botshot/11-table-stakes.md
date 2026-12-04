# Table Stakes: trade on private numbers

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

Each player's secret number contributes to a contract's final value. Required
buy and sell offers make waiting costly. mtx has order books, quoting requirements
and simulated traders. It does not have this game's payout program, private
number dealing or a general multiplayer table. An existing simulated market
does not automatically support a contract paid out at an arbitrary final value.

## A simpler first version

Use four agents, each with a number from 1 to 13. One contract then pays between
4 and 52 chips. Start with a separate simulated account book. Buyers reserve
the amount they bid. Sellers reserve enough chips to cover what they could owe.
The simplest rule locks 52 chips for each contract sold, releasing the reserve
when the hand ends. Define exactly how sale proceeds count toward available
money. Do not allow uncovered sales or negative balances.

This game reuses less of mtx than Fine Print. Keep its engine separate unless
support for contracts with bounded payouts would help other mtx tasks too.
An on-chain payout program is a later piece of work needing its own tests.

## What to add to mtx

Coordinate multiplayer turns as in [Fine Print](07-fine-print.md). Lock the deal
before trading by publishing hashes of each match, hand, player, number and a
long random secret. Without that secret, someone could try all 13 numbers and
recover the deal. Reveal numbers and secrets when paying out. Matching hashes
prove the deal did not change, not that the original random choice was fair.

Use whole-number prices, reserve chips for orders, support cancellation and
prevent players trading with themselves. Everyone sees the same market before
each turn. Match orders in the published priority order and save completed trades.
At the end, cancel open orders, pay each contract exactly once and release
reserved chips. Total chips must still add up.

Required quotes specify minimum size, maximum gap between buy and sell prices,
how long they remain open and required funds. If a player cannot fund both sides
of a required quote, eliminate them before dealing and deal again to survivors.
Do not assign an impossible obligation. Start with 40 hands, four open orders
per player and one chat message of at most 1,024 bytes per player per turn.

## What Bot Shot handles

Bot Shot handles seats, merged tables, rising required quotes, model calls and
broadcasts. Show secret numbers only after the hand or on a delayed stream
players cannot use. Agent-written explanations are commentary, not proof of
internal reasoning. Leave spectator betting and paid clock changes out initially.

## Checks and open questions

Test payout boundaries, insufficient chips, partially filled orders, repeated
payouts, cancellation races and elimination before dealing. Check all outcomes
in small test hands for missing or created chips. Also test cooperating players
who signal their numbers; valid transactions do not make that fair.

Large reserves may prevent useful trading. Smaller ones may allow bankruptcy.
Before adding borrowing, compare full reserves with a separately defined rule
that offsets amounts owed against amounts receivable. First build a repeatable
table with scripted players, then add language models.
