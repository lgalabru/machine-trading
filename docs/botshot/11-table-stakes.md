# Table Stakes: private signals in a cash-backed market

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

Each player's private number contributes to a terminal contract value, while
forced quotes make inactivity costly. mtx has order-book execution, quoting
obligations and actor scheduling. It does not yet provide this contract's
settlement program, private deal protocol or a general multi-entrant table.
A simulated Phoenix market is not automatically a cash-backed prediction
contract with arbitrary settlement value.

## Recommended revision

Pilot four agents and integers 1 through 13, so settlement lies between 4 and
52 quote units per contract. Use a dedicated simulated clearing ledger first.
Buyers reserve their bid amount. Sellers reserve the maximum settlement
liability, accounting for any proceeds under a precisely specified margin rule.
The simplest first rule reserves the full 52 units per short contract, releasing
it at settlement. No unsecured shorts or negative chip balances are permitted.

This is an extension with less direct reuse than Fine Print. Keep the game
engine separate unless a reusable bounded-contract venue abstraction clearly
benefits other mtx tasks. An on-chain program is a later adapter with its own
implementation and validation scope.

## Missing reusable mtx work

Implement a multi-seat turn coordinator as outlined in [Fine Print](07-fine-print.md).
Deal and commit all private numbers before the hand. A commitment includes the
match, hand, seat, number and a high-entropy nonce, preventing brute-force recovery
from the tiny number domain. Reveal numbers and nonces at settlement. Commitments
prove consistency with the reveal, not fairness of the initial random deal.

Define integer-price limit orders, collateral reservations, cancellation,
self-trade prevention and deterministic matching priority. All seats see one
pre-turn snapshot. Clearing uses the committed priority and records fills.
Settlement transfers the exact contract payoff once, releases collateral and
reconciles aggregate chips. Open orders expire before settlement.

Forced quoting is a host-installed obligation with minimum quantity, maximum
spread, duration and available-collateral checks. The rulebook must say what
happens when a blind cannot fund both sides. Recommend elimination before the
hand and redealing among surviving seats, rather than creating an impossible
obligation. Cap the pilot at 40 hands, four open orders per seat and one 1-KiB
chat message per seat per turn.

## Application responsibilities

Bot Shot owns seating, table merges, blind schedules, private model calls and
broadcast. Private numbers must not reach a live public stream visible to teams.
Show hole cards on a delay or after the hand. Show optional agent-produced
rationales as commentary, not as verified internal reasoning. Spectator betting
and paid blind acceleration are outside the first version.

## Acceptance and next experiment

Test exact settlement bounds, insufficient collateral, partial fills, duplicate
settlement, cancellation races and elimination before a deal. Exhaustively check
small synthetic hands for asset conservation. Test signaling and collusion as
game-design concerns even when protocol validation succeeds.

## Risks and open questions

A large collateral requirement may suppress trading, while weak margin allows
bankruptcy. Compare full collateral with a separately specified netting model
using scripted agents before considering leverage. The first milestone is a
replayable deterministic table, not a language-model tournament.
