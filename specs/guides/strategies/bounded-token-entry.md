# Guide: bounding a token entry and exit

Status: guide, PumpSwap execution is proposed

A rising token price does not tell you what your order will cost or
whether you can sell later. Separate the decision to trade from the
checks that bound its execution. mtx provides reusable infrastructure;
an operator chooses the token, signal, allocation and production policy
in their private repository.

This guide explains the existing mandate vocabulary and the planned
[PumpSwap profile](../../venues/pump.md). It is not a runnable trading
tutorial. No PumpSwap adapter or live trading command ships with it.

## Learn this guide

Use the [learning method](../learning.md), answering one question at a time.
These are paper exercises about proposed execution, not live trading tasks.

### Starting questions

1. Why does a ticker fail to identify the accounts a swap will use?
2. Does a maximum position also limit cumulative spending after repeated buys and sells?
3. If a request times out, is it safe to submit a replacement immediately?

### Your skill map

Use the shared 0–5 scale and record demonstrated evidence. Aim for level 4.

| Skill | Starting level | Evidence from practice |
| --- | --- | --- |
| Identity and units | Unassessed | |
| Position and order bounds | Unassessed | |
| Unresolved orders and accounting | Unassessed | |
| Exit failure and proof limits | Unassessed | |

### Predict, test, explain

Before reading each bound below, predict which bad outcome it prevents.
Trace a synthetic order through a timeout, late confirmation, and an attempted
replacement. Explain which reservation must remain until reconciliation.
Then change the case to a failed sell and identify the inventory still held.

## Start with identity and units

Identify the mint and pool, not the ticker. A bonding curve and an AMM
pool have different accounts and execution paths. A token that has already
migrated does not need to graduate again.

Read the base mint, quote mint, decimals, vaults and token programs from
verified accounts. In a token/WSOL pool, price is SOL per whole base token.
An amount sent to the program is in atoms. Native SOL pays network fees
and rent; WSOL funds the swap.

## Write the outcome bounds

The [synthetic example](../../examples/pumpswap-bounded-position.json)
permits one named pool with these teaching values:

| Field | Meaning |
| --- | --- |
| `max_position: 1000` | At most 1,000 whole base tokens, including what the wallet already holds |
| `min_position: 0` | No negative base position |
| `max_buy_price: 0.0001` | At most 0.0001 SOL per whole token, swap fees included |
| `max_drawdown_usd: 5` | At most $5 measured drawdown from the running peak |
| `inventory.max_other_usd: 20` | At most $20 of non-numeraire holdings after each landed transaction |
| `max_costs_usd: 1` | At most $1 cumulative network fees, priority fees and tips |

These are arbitrary test values, not a suggested allocation. The pool
address encodes 32 bytes of value 7 and does not identify a tradable pool.
The template has no term; a session assigns its slot interval.

At the price ceiling, buying 1,000 tokens spends at most 0.1 SOL on that
swap, but this does not create a cumulative 0.1 SOL spending budget.
Selling and buying again can spend more. The inventory and drawdown limits
also require an independent USD valuation. A token/WSOL quote alone does
not supply it.

The example omits `min_sell_price`. A fixed sell floor could prevent an
exit during a crash. Omission does not authorize an execution adapter to
send an unprotected sell: it still needs an order-specific minimum output.

## Bound each order separately

The current mandate has no quote-age, slippage-basis-point, per-order
spend or token-extension fields. These belong in execution requirements;
do not insert invented keys into the mandate JSON.

For example, an operator might allow an order to spend at most 0.01 SOL,
accept at most 50 basis points of deterioration from its quote, and use a
quote no older than two slots. Those teaching values still need an
implementation that enforces them. Every limit must bind at once, including
the mandate's absolute price ceiling and the remaining position room.

For an exact-output buy, round its maximum input toward less permitted
spending. For an exact-input sell, round its minimum output toward more
required proceeds. Reject zero bounds and amounts that cannot satisfy the
chosen limits. Encode the bounds on chain so a changed pool can refuse
the transaction.

Before another order is admitted, include unresolved orders in the
reserved budget. A request timeout does not mean the transaction failed.
Reconcile its signature before replacing it. Count fees on processed
failures and count every receipt only once.

## Prove both directions on a fork

The [contributor procedure](../../../docs/reference/pumpswap-validation.md) starts
with a pinned program and account snapshot. It requires a real buy and
sell with reconciled wallet balances, then tests stale quotes, thin
liquidity, failed transactions and unavailable exits.

A stop-loss tells the strategy when to try selling. It cannot promise a
fill, override an on-chain minimum output, restore liquidity or enable a
disabled sell instruction. Report retained inventory when the exit fails.
A passing fork test proves behavior on its pinned state, not profitability.

## Keep private decisions private

Public tests use synthetic traders and caller-supplied requirements.
Public reference strategies and benchmark results are welcome. Production
token selection, learned signals, bids, allocations, wallet identities
and deployment evidence stay with the operator.

Continue with the [mandate](../../mandate.md#bounded-pool-execution)
or [selling a large position](selling-a-large-position.md).

## Final challenge

Close the explanations. Work through each part separately, showing your reasoning.
You already hold 800 tokens under a 1,000-token cap. A buy for 150 tokens has
an unresolved signature. You want another 100. Calculate the remaining room,
explain the role of the absolute price ceiling and the order-specific bound,
and describe what must happen before replacing the unresolved buy. Finally,
explain what a passing fork buy proves if the sell path has not been tested.

:::check Review the reasoning after attempting the challenge
Reserve the unresolved 150 tokens: only 50 remain available under the cap.
The requested additional 100 do not fit. Both the absolute price ceiling and
the order-specific spend or minimum-output bounds must hold, using verified
mint decimals and units. Reconcile the original signature before replacing
it; a timeout is not proof of failure. A successful fork buy proves neither
an available sell path nor profitability. Test the exit and report retained
inventory when it fails.
:::

## Return and recall

At the next session, explain why a stop-loss cannot guarantee a fill. Repeat
the challenge with a confirmed failed buy and account for any charged fees.
Require two independent checks, including recall, before raising a skill level.
Save the evidence in the [session record](../learning.md#save-and-resume).
