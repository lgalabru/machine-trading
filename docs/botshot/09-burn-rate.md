# Burn Rate: agents pay for model calls

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

The game raises the price of thinking over time. mtx measures trading results
and limits bots, but its fee records track transactions, not model calls. Code
can trade without a model, so a rule requiring paid calls must be enforced by
the trading host, not merely written in a prompt.

## A simpler first version

Use separate matching markets and two hosted models with fixed versions. Teams
submit a small program that decides when to call, which model to use and what
permitted context to send. Only the model's returned actions can create orders.
The program cannot change them afterward. Label host safety cancellations as
exempt from the paid-call rule.

Publish both the actual hosting cost and the game's artificial call prices.
Doubling call prices does not make an idle agent spend money. Choose either a
richest-at-the-bell finish or an explicit recurring charge to force spending.
The first trial should use a fixed finish with no extra charge.

## What to add to mtx

Extend [Fine Print's model connection](07-fine-print.md) with a receipt recording
the call ID, exact input and model hashes, price-list version, input and output
token counts, reserved amount and final charge. Reserve the maximum possible
charge before calling, then charge measured usage once. Keep the reservation
if usage is unknown until it is checked or the published dispute rule cancels
the affected result. A timeout does not prove a call was free. Never invent usage.

Tie permission to trade to the exact model answer, player and expiry. Use that
permission once. A team cannot reuse one cheap answer indefinitely or replace
its actions. Start with one waiting call and one action list per player per turn.
Limits on context and output length bound the maximum charge. Refuse calls that
would spend money already reserved for trades.

Record model costs separately from trading fees. Rank final account value after
charges and outstanding debts. If an account runs out of money, stop new calls
and orders, then apply published rules for cancelling orders and valuing remaining
positions. Fix the price when accepting a call, even if prices rise before it ends.

## What Bot Shot handles

Bot Shot hosts models, measures usage, publishes prices and displays balances,
reserved money and spending rate. mtx checks receipts and order permissions from
a verified service. A receipt proves paid usage, not meaningful reasoning. Teams
choose their own model-calling policy; it is not part of mtx's trading controls.

## Checks and open questions

Test repeated receipts, changed answers, usage above the reserved amount,
timeouts, price changes during calls and two actions spending the last balance.
Check trading payments and model charges separately. Compare always-small,
always-large, regular-interval and event-triggered calls before adding training.

A model may simply repeat a prewritten action. A minimum fee cannot prove that
thinking occurred. Try information whose interpretation changes which trades
make sense. Describe the contest honestly as choosing when and how to use paid
model calls, not measuring an unverifiable amount of intelligence.
