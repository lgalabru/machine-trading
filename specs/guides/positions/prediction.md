# Guide: prediction markets and outcome tokens

Status: guide

Use the [learning method](../learning.md). The
[binary position profile](../../positions/prediction.md) defines the supported
model; the [Forecast venue profile](../../venues/jupiter-forecast.md) gives
reproduction commands and implementation limits.

## Learn this guide

Before reading, answer:

1. You buy 100 YES tokens for $40. How much can you lose? How much can you gain?
2. A YES quote reaches 90%. Does the issuer now owe you $0.90 per token?
3. The event ends, but no resolution is recorded. Can you redeem yet?

| Skill | Starting level | Evidence |
| --- | --- | --- |
| Calculate binary payout and profit | Unassessed | |
| Separate quote, observation and resolution | Unassessed | |
| Follow redemption and collateral accounting | Unassessed | |
| Apply outcome-specific mandate limits | Unassessed | |

### Predict, test, explain

Predict the ending cash for a $1,000 account buying 100 YES at $0.40.
Test YES and NO resolution in the lab. Explain why the price you paid
changes profit but not the winning token's redemption amount.

:::glance
- Two tokens represent mutually exclusive outcomes.
- Winning tokens redeem for collateral after resolution.
- A market quote is neither an oracle result nor a guarantee.
- A mandate bounds each outcome independently.
:::

:::eli5
You buy tickets that pay $1 if a stated event happens. Tickets for the other
answer pay $1 if it does not. People can trade tickets before the answer is
known. The price people offer is different from the official answer.
:::

## What you hold

Buying 100 YES at $0.40 costs $40 before fees. If YES wins, redemption pays
$100 and profit is $60. If NO wins, YES pays zero and the loss is $40.
Owning NO is not borrowing or shorting YES. Both are nonnegative token
balances with different redemption conditions.

```lab
{
  "model": "prediction.payoff",
  "title": "Price paid versus final payout",
  "lede": "Predict the result before changing the winner.",
  "controls": [
    {"id":"price","label":"YES entry price","min":0.01,"max":0.99,"step":0.01,"value":0.4,"format":"usd"},
    {"id":"quantity","label":"YES tokens","min":1,"max":1000,"step":1,"value":100,"format":"num"},
    {"id":"winner","label":"Resolved winner","type":"choice","options":[["yes","YES"],["no","NO"]],"value":"yes"}
  ],
  "presets": [
    {"label":"YES wins","set":{"winner":"yes"},"note":"100 YES bought for $40 redeem for $100: $60 profit."},
    {"label":"NO wins","set":{"winner":"no"},"note":"The same YES tokens redeem for zero: $40 loss."}
  ],
  "caption":"Teaching model: $1,000 starting cash, no fees, one collateral dollar per winning token. This is not a price forecast."
}
```

## Quotes, clocks and resolution

A quote describes a trading opportunity at a recorded slot. It may expire
before your transaction executes. The oracle supplies observations; the
issuer applies the contract's condition and records the winner. Passing
the advertised close time alone is not evidence of resolution.

## Redemption and settlement

After resolution, a holder redeems winning tokens. The venue also has its
own inventory to settle. These are separate transactions. Losing tokens
may remain in the wallet even though their redemption value is zero.
Track cash, issuer collateral, venue cash and treasury together to explain
where the collateral went.

## Parameters

| Parameter | Who determines it | Meaning |
| --- | --- | --- |
| Condition and outcome mints | Issuer | Exactly what resolves and which tokens pay |
| Quote and freshness | Venue | Current execution terms, subject to rejection |
| Position bounds and sides | Mandate | Permitted holdings and trade direction |
| Route | Router or caller | How to reach a venue; not permission to trade |

## Risks

:::group
::risk Wrong contract
Similar labels can refer to different rounds or issuers. Compare contract
identity and outcome mints, not just the question.
::
::risk Execution and resolution
A favorable quote may be stale. A resolved losing token can still appear
as a nonzero balance. Neither number alone measures redeemable collateral.
::
:::

## When to use it

:::group
::use Inspect a binary payout
Use this model when one winning token redeems for one collateral unit.
::
::avoid Unsupported payout rules
Do not apply it to void refunds, multiple outcomes, redemption fees or
incompatible token scales. The current replay schema refuses those cases.
::
:::

## Scenarios

Generate the measured Forecast replay using the venue profile's commands.
Before moving the slider, predict the next balances:

1. Start with $100 cash. Buy 10 YES for $5.
2. Sell 5 YES for $2.50. Buy 10 NO for $5.
3. NO resolves. Redeem the 10 NO tokens.
4. Settle the venue. Explain why the trader still holds 5 YES.

Check the issuer vault, venue cash and treasury alongside your wallet.
The viewer is recorded evidence, not a live execution console.

## Author an experiment

In Studio, select **Prediction markets** and ask the configured agent:

> Buy $2 of YES at 40%, then $1 of NO when YES reaches 70%. Resolve NO.
> Keep each outcome below 10 tokens. Explain the final cash and losing tokens.

Before running, predict which outcome becomes more expensive and which becomes
cheaper. Then inspect the plan and run it. Explain the difference between
its synthetic quote path and the historical issuer condition being replayed.
Change the YES position cap to one token: predict which trade must be refused
before it reaches the local chain. Restore the original cap only after you
have explained the refusal, not to hide it.

The [venue profile](../../venues/jupiter-forecast.md#describe-and-run-a-scenario-in-studio)
lists supported plans, tooling and limits. This exercise uses local fixtures;
it does not create a new live event contract or trade through Jupiter's API.


## Trading under a mandate

Give YES and NO separate explicit outcome-mint allowances. A maximum of
10 YES does not imply permission to hold 10 NO. The current debug audit
uses MTX's existing position and side checks. It refuses mandates needing
valuation, transaction costs or worst-level execution evidence that this
trace does not contain. It does not authorize a live transaction.

## Check yourself

:::check What is the ending trader cash in the scenario?
$102.50: $100 − $5 + $2.50 − $5 + $10. The remaining five YES tokens pay
zero. Treasury ends at $997.50; issuer collateral and venue cash end at zero.
:::

## Final challenge

Buy 20 YES at $0.60 under a maximum holding of 15 YES. The quote later
moves to $0.80, then NO resolves. Explain the mandate result, the realized
loss after resolution, and why the intermediate quote cannot determine
redemption. Name the accounts you need to check for conserved collateral.

:::check Reasoning
Holding 20 violates the 15-token bound. Losing YES pays zero, so the loss
is $12 before fees. The $0.80 quote is a trading price, not a resolution.
Check trader cash, issuer collateral, venue cash and treasury. Resolution
and redemption must be observed separately from trading quotes.
:::

## Return and recall

Tomorrow, change the purchase to 12 NO at $0.25 and resolve YES. Explain
payout, loss, the separate YES allowance and a stale-quote failure without
opening the answers. Record evidence using the [learning method](../learning.md).

See the [glossary](../glossary.md) for shared trading terms.
