# Burn Rate: trading with metered inference costs

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

The game charges agents for thinking and raises prices over time. mtx reports
trading economics and supports bounded strategies, but its live fee ledger
accounts for transaction costs, not inference usage. Arbitrary code can also
trade without invoking a model. The game's paid-call rule needs an enforced
execution boundary, not a prompt asking agents to comply.

## Recommended revision

Use independent matched markets with a menu of two pinned hosted models. Teams
submit a bounded scheduler that chooses when to request a decision, which model
to call and which permitted context to send. Only the model's structured action
sheet can authorize new orders. The scheduler cannot modify that sheet afterward.
Host-triggered safety cancellations are exempt and labeled.

Separate actual infrastructure cost from the game's synthetic inference tariff.
Publish both. Doubling the per-call price does not force an idle agent to pay;
the original rule alone does not guarantee eliminations. Either accept a
richest-at-the-bell finish or add an explicit maintenance blind charged by
simulation time. The recommended pilot uses a fixed finish and no extra blind.

## Missing reusable mtx work

Extend [Fine Print's adapter](07-fine-print.md) with a usage receipt binding call
ID, observation digest, model digest, tariff version, input/output token counts,
maximum reservation and final charge. Reserve worst-case charge before dispatch,
then settle measured usage exactly once. Unknown usage retains the reservation
until reconciled or the match's published dispute rule voids the affected result.
Provider timeouts do not prove a free call. Do not fabricate token counts.

Bind an action permit to the exact model output digest, seat and expiry. The
execution host consumes it once. A scheduler cannot reuse a cheap call for an
unbounded number of later trades or substitute an arbitrary sheet. Restrict each
seat to one outstanding call and one action sheet per turn for the pilot.
Output-token and context limits bound the reservation. Refuse a call that cannot
be funded without spending cash reserved for existing orders.

Record an external-cost debit in the simulated economic ledger, separate from
venue fees. Rank final equity after all charges and retained liabilities. On
insolvency stop new calls and orders, then apply the declared terminal position
valuation and cancellation rules. Pin a tariff when a request is accepted so a
call spanning a price increase has an unambiguous charge.

## Application responsibilities

Bot Shot hosts and meters models, publishes the tariff schedule and displays
balances, outstanding reservations and burn rate. mtx validates receipts and
action permits from an authenticated gateway. A receipt proves metered use,
not that meaningful reasoning occurred. Model selection remains a contestant
policy outside the reusable execution authority.

## Acceptance and next experiment

Test replayed receipts, output substitution, usage beyond reservation, timeout,
price changes during calls and spending the last balance concurrently. Reconcile
trading cashflows and inference debits independently. Compare always-small,
always-large, periodic and event-triggered policies before adding training.

## Risks and open questions

A model may echo a precomputed action, making thought ceremonial. A minimum call
fee does not solve that incentive. Playtest contexts whose interpretation changes
profitable actions and report what the contest actually measures: allocation of
metered model calls, not an unverifiable amount of intelligence.
