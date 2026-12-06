# Guide: arbitrage against a proprietary market maker

Status: guide; BisonFi/HumidiFi task and mtx adapters are proposed

Start with [spot](../positions/spot.md) and [arbitrage](arbitrage.md).
The [venue research](../../venues/propamm.md) separates available scenario
controls from the execution work still needed for benchmark 0.18.

## Learn this guide

Use the [learning method](../learning.md). Before opening the answers:

1. Is a higher displayed sell price enough to justify buying elsewhere?
2. What does a confirmed transaction prove about the amount received?
3. Can a loss limit make an unavailable exit execute?

Practice four skills: convert units, calculate net cycle proceeds, distinguish
quote freshness from a promised fill, and map a failed cycle to its enforcement.
Predict the result of the lab, change one input, then explain the difference.

:::glance
- Start with cash and finish with cash after two exchanges.
- Count both exchanges' costs before treating a price gap as profit.
- The maker may change its price or stop filling before your trade arrives.
- Check what the whole transaction receives, not just whether it succeeded.
- These examples teach a proposed task; they do not place trades.
:::

:::eli5
One shop sells an item for $100 and another offers $101 for it. That dollar
is yours only if both exchanges happen at the expected terms and the costs
are smaller than a dollar. An advertised offer can disappear while you walk
between shops. An atomic transaction puts both exchanges in one operation,
but it still needs a rule that rejects an incomplete exchange.
:::

## The ticket and ledger

You have $1,000. Use SOL at an illustrative $100 to connect the shared guide
example to the proposed SOL/USDC task. Treat one USDC as $1 for this teaching
model; actual accounting must specify its conversion source.

| Ticket | Amount and meaning |
| --- | --- |
| Buy | 5 SOL at $100, before costs |
| Sell | 5 SOL at a displayed $101 |
| Combined variable cost | 20 basis points of the $500 buy notional: $1 |
| Transaction cost | $0.10, a synthetic all-in fee/tip assumption |
| Starting cash | $1,000; buy cash required is conservatively $501.10 |

The price gap gives $5 gross. Subtract $1 and $0.10: the cycle earns $3.90.
Here all variable costs are conservatively reserved on the buy side.

| Sell price | Gross: 5 × (sell − 100) | Net: gross − 1 − 0.10 | Ending cash |
| --- | ---: | ---: | ---: |
| $101.00 | $5.00 | $3.90 | $1,003.90 |
| $100.10 | $0.50 | −$0.60 | $999.40 |
| $100.00 | $0.00 | −$1.10 | $998.90 |

A real proprietary maker has its own size tiers, inventory effects and spread.
Use executable quotes for each leg; do not substitute this linear formula.

## Explore the cost of a gap

```lab
{
  "model": "propamm.cycle",
  "title": "Does the displayed gap pay the costs?",
  "lede": "Predict net profit before changing the gap or costs.",
  "controls": [
    {"id":"size","label":"SOL traded","min":0,"max":9,"step":1,"value":5,"format":"num"},
    {"id":"gap","label":"Sell-price advantage per SOL","min":0,"max":2,"step":0.1,"value":1,"format":"usd"},
    {"id":"cost","label":"Combined variable costs (basis points)","min":0,"max":100,"step":5,"value":20,"format":"num"}
  ],
  "presets": [
    {"label":"Gap covers costs","set":{"gap":1},"note":"Five SOL earn $3.90 after the assumed costs."},
    {"label":"Misleading small gap","set":{"gap":0.1},"note":"Five SOL lose $0.60 despite the higher displayed sell price."},
    {"label":"Abstain","set":{"size":0},"note":"No transaction means no trading costs and unchanged $1,000 cash."}
  ],
  "caption":"Synthetic prices and linear costs, no slippage curve, latency, failures or private maker policy. Size is capped at 9 SOL so the starting cash covers the modeled purchase and costs."
}
```

## Freshness, fills and atomicity

BisonFi's tested stale path can return success with zero output even when a
minimum output was supplied. HumidiFi's tested stale path rejects. A router
must recognize both cases. A successful RPC response is not a balance receipt.

Atomicity means a transaction's failing instruction rolls back its state
changes. It does not mean every successful instruction traded. Require a
transaction-wide balance/profit condition, and prove that a no-op first leg
cannot leave an unwanted second-leg position. Failed transactions may still
cost fees; a rollback does not promise free retries.

## Parameters, risks and choices

| Parameter | Who controls it | What the bot must check |
| --- | --- | --- |
| Size and minimum proceeds | Bot, within the mandate | Units, executable output, final inventory |
| Maker quote and tiers | Venue or synthetic scenario | Publication age and size-dependent output |
| Fees, tips and attempt count | Execution configuration and bot | Net edge and cumulative cost allowance |
| Allowed assets and residual inventory | Mandate | Every leg and final measured balances |

:::group
::risk Stale or consumed liquidity
Another fill or publication can invalidate the simulation before landing.
::
::risk Refilled fixtures
Resetting a payout vault every slot can manufacture inventory and profit.
::
::use Observable net edge
The task is useful when information available to the bot supports better
sizing or abstention than a fixed-clip baseline.
::
::avoid Guaranteed synthetic profit
If every visible gap pays and every quote always fills, the task mainly tests
API use. Include quiet, adverse and unavailable-venue cases.
::
:::

## Under a mandate

Use the existing [mandate](../../mandate.md): `allowances` identifies permitted
markets/assets; `limits.inventory.numeraire` selects the mint and
`max_other_usd` bounds residual non-numeraire inventory after each transaction.
`limits.max_costs_usd` bounds cumulative fees and tips; `max_drawdown_usd`
bounds measured loss. Exact audit support must be verified for a new adapter.

A mandate audit and an order's settlement condition have different jobs. The
audit detects prohibited outcomes; the transaction condition prevents a bad
cycle from committing. Neither guarantees liquidity or a profitable exit.

## Check yourself

:::check Why does the $100.10 sale lose money?
The five-SOL gross gain is $0.50, below $1.10 costs. Selling at a higher price
is compatible with losing cash over the full cycle.
:::

:::check A stale first leg confirms with zero output. Can the second leg safely proceed?
Only if the transaction's settlement checks enforce the intended whole-cycle
outcome. Confirmation alone and a stale-path minimum output are insufficient.
Test rollback and inspect the final balances.
:::

## Final challenge and recall

A four-SOL cycle buys at $100, sells at $100.50, and costs 40 basis points
plus $0.10. Calculate net profit, then explain why that calculation does not
prove an executable trade. Identify the units and the checks needed if one
leg does nothing.

:::check Reasoning
Gross is $2; variable cost is $1.60; net is $0.30. Quotes can change or fail,
so verify freshness, executable quantities and transaction-wide settlement.
SOL units differ from its integer atoms, and USDC uses its own decimals.
Audit allowed assets, residual inventory, costs and losses independently.
:::

Tomorrow, repeat with a $0.20 gap and explain the decision without opening the
answer. Record evidence using the [learning method](../learning.md).
See the [glossary](../glossary.md) and [task-author checklist](../bots/adding-a-task.md).
