# Guide: arbitrage against a proprietary market maker

Status: guide; observation and routed cycles implemented, benchmark task proposed

A proprietary market maker, or prop-AMM, quotes a spot exchange from prices
its owner publishes on chain, rather than from a curve anyone can compute.
On Solana, BisonFi and HumidiFi are two. They often reprice before the public
pools do, and that lag is where an arbitrage can open. This guide explains
the trade, what it costs, and the ways a cycle that looks profitable fails.

It assumes [spot](../positions/spot.md) and [arbitrage](arbitrage.md). It uses
the same $1,000, with SOL at an illustrative $100. The figures are a teaching
model with made-up prices, not either venue's pricing.

## Learn this guide

Use the [learning method](../learning.md) to work one question at a time.
Answer the diagnostic before reading the explanations below. "I don't know"
is a useful answer; write your reasoning rather than guessing.

### Starting questions

1. A prop-AMM shows SOL at $101 while a pool sells it at $100. Is buying
   on the pool and selling on the prop-AMM profitable?
2. A swap transaction confirms. What does that prove about the SOL you
   received?
3. Your mandate caps your losses. Can that cap make an exit execute when
   the maker has stopped filling?

### Your skill map

Record a level from 0 to 5 for each skill using the learning method. Aim for
4, demonstrated independently, rather than counting sections read.

| Skill | Starting level | Evidence from practice |
| --- | --- | --- |
| Net cycle proceeds after both legs' costs | Unassessed | |
| Quote freshness against a promised fill | Unassessed | |
| What atomicity rolls back, and what it doesn't | Unassessed | |
| Mapping a failed cycle to the check that stops it | Unassessed | |

### Predict, test, explain

Predict the net profit of the lab's default cycle before you move anything.
Then shrink the gap until the cycle loses, and explain why a higher sell
price can still lose money. Finally, set the size to zero and explain what
abstaining costs.

:::glance
- **The idea:** a maker's published price and a public pool's disagree
- **You hold:** cash at the start and cash at the end; SOL only in between
- **You earn:** the gap, less both exchanges' fees and the transaction's cost
- **You need:** both legs in one transaction, with a floor on what it returns
- **It ends when:** the pool catches up, or the maker reprices or stops
- **Worst case:** a leg that "succeeds" without trading, leaving you holding the other
:::

:::eli5
One shop sells an item for $100 and another offers $101 for it. That dollar
is yours only if both exchanges happen at the expected terms, and the costs
are smaller than a dollar. An advertised offer can disappear while you walk
between shops. Doing both exchanges at once helps, but you still need a rule
that cancels everything if either shop doesn't hand over what it promised.
:::

## What a proprietary market maker is

A public pool prices every swap from its reserves: anyone holding the pool's
state can compute what a swap returns. A prop-AMM's owner instead writes a
fair value, a spread and size tiers into its market account, and the
program prices swaps from them. Each publication carries the slot it was
written in. The venue refuses, or fills nothing, once a publication is older
than the age it allows.

That makes the maker fast: it can move its price every slot, from prices
off chain. A public pool moves only when someone trades against it. So when
SOL moves on the exchanges, the prop-AMM's quote follows within a slot, and
the pool's price stays where it was until an arbitrageur moves it. The trade
this guide teaches is that arbitrageur's: buy where the pool is cheap, sell
to the maker where its price is higher, or the reverse.

A swap through either venue creates [spot](../positions/spot.md) inventory.
Neither makes you a liquidity provider, and neither quote reserves anything
for you.

## The ticket and ledger

You have $1,000. Treat one USDC as $1 for this teaching model; real
accounting must name its conversion source.

| Ticket | Amount and meaning |
| --- | --- |
| Buy | 5 SOL at $100 on the pool, before costs |
| Sell | 5 SOL to the maker at its displayed $101 |
| Combined variable cost | 20 basis points of the $500 bought: $1 |
| Transaction cost | $0.10, a made-up all-in fee and tip |
| Cash needed | $501.10, reserving every cost on the buy side |

The price gap gives $5 gross. Subtract $1 and $0.10: the cycle earns $3.90.

| Sell price | Gross: 5 × (sell − 100) | Net: gross − 1 − 0.10 | Ending cash |
| --- | ---: | ---: | ---: |
| $101.00 | $5.00 | $3.90 | $1,003.90 |
| $100.10 | $0.50 | −$0.60 | $999.40 |
| $100.00 | $0.00 | −$1.10 | $998.90 |

A real maker has its own size tiers, inventory effects and spread, and a
pool's price moves as you trade against it. Price each leg from an
executable quote at your size; this linear formula only teaches the
arithmetic.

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

## Freshness is not a fill

A fresh publication says what the maker's state was. It doesn't say what
your swap will get when it lands. Another trader can fill against the same
quote first, and the maker can reprice or stop in the meantime. The venues
handle an old publication differently:

- **HumidiFi** rejects the swap.
- **BisonFi** can succeed with zero output, even when you set a minimum
  output for that leg.

That second case is the dangerous one. A successful transaction is not a
receipt: read the balances it changed.

Before simulating, mtx screens each observed market and says why it skips
one: the observation is stale, the publication is in the future or too old,
the market is halted, a vault is empty, or BisonFi's shared tick disagrees.
A market that passes is only worth simulating. Screening is never
permission to trade.

## Atomic cycles, and what they roll back

Atomicity means that if any instruction in a transaction fails, the whole
transaction's state changes are undone. It does not mean every instruction
traded: BisonFi's stale path succeeds without trading. A cycle needs one
more rule: a settlement floor on what the whole transaction returns,
checked on chain.
Then a leg that trades nothing leaves the cycle short of its floor, and the
transaction fails and rolls back both legs.

mtx builds such cycles through Jupiter's router. Each leg is an instruction
template checked against the market mtx admitted: the accounts, their
privileges and the slot window the template was signed for. Two legs form
a cycle with a positive input and a guaranteed-profit floor. The router
refuses a substituted account, an unknown fee or route encoding, a split
route, and a template past its slot window. Offline, against the real
Jupiter and venue programs:

- each venue swaps in both directions;
- an unprofitable cycle is rejected with no partial settlement;
- the floor is enforced on the leg's actual output, not its quote;
- BisonFi's successful no-op rolls back the completed first leg.

A failed transaction still pays its fee. A rollback is not a free retry.

## What mtx implements, and what it doesn't

| Piece | State | Where |
| --- | --- | --- |
| Observing BisonFi and HumidiFi markets, validated and screened | Implemented | `mtx-kit::protocols::propamm` |
| Routed two-market cycles with a settlement floor | Implemented | its `router` module |
| Settlement bounds, receipt checks, admission that survives a restart | Implemented | the round-trip host |
| Host-quoted cycle intents a strategy can ask for | Implemented | the strategy interface |
| A model of either maker's private pricing | Not planned | a quote comes from simulation |
| A calibrated benchmark task for this trade | Proposed | [venue research](../../venues/propamm.md) |

So a strategy can observe, quote by simulation, and send a bounded cycle.
Whether that cycle pays on mainnet, at what size and how often, is unmeasured.

## Parameters

| Parameter | Who controls it | What the bot must check |
| --- | --- | --- |
| Size and minimum proceeds | Bot, within the mandate | Units, executable output, final inventory |
| Maker quote and tiers | The venue, or a synthetic scenario | Publication age and size-dependent output |
| Publication age allowed | The venue, and the bot's own screening | Skip what is too old before simulating |
| Fees, tips and attempt count | Execution configuration and bot | Net edge and the cumulative cost allowance |
| Allowed assets and residual inventory | Mandate | Every leg, and the final measured balances |

## Risks

:::group
::risk Stale or consumed liquidity
Another fill, or a new publication, can invalidate your simulation before
your transaction lands.
::
::risk A leg that succeeds without trading
Without a whole-cycle floor, BisonFi's stale path leaves the other leg's
position in your wallet.
::
::risk Fees on failure
A rolled-back cycle still pays its transaction fee and any tip.
::
::risk Refilled test fixtures
Resetting a payout vault every slot manufactures inventory and profit in a
test that mainnet won't repeat.
::
:::

## When to use it, and when not to

:::group
::use The gap is observable and outlasts a slot
Use it when the bot can see the gap from published state, size against the
maker's tiers and the pool's depth, and abstain when costs exceed it.
::
::avoid Every visible gap pays
If every gap in a test pays and every quote fills, the test only exercises
the API. Include quiet, adverse and unavailable-venue cases.
::
::avoid No floor on the cycle
Don't send a cycle whose transaction can commit with one leg traded and the
other not.
::
:::

## Scenarios

Predict the outcome of each before opening its answer. Each starts from the
ticket above: buy 5 SOL at $100 on the pool, sell to the maker.

:::check The maker reprices to $100.20 before you land. What happens to a cycle with a $2 floor?
Gross falls to $1, below $1.10 of costs, so the cycle returns less than its
input and far less than the floor. The transaction fails and both legs roll
back. You pay the $0.10 transaction cost and keep $999.90.
:::

:::check BisonFi's quote is stale, and its leg succeeds with zero output. What does the floor do?
The second leg receives no SOL to sell, so the cycle returns nothing of its
input. That is below the floor: the transaction fails and the first leg's
purchase rolls back. Without the floor, it could commit with the pool's
purchase done and nothing sold.
:::

:::check Screening says a vault is empty. Should the bot simulate the cycle?
No: an empty vault can't pay out, so simulating only spends time. Skip it,
and record why, so the skip can be audited.
:::

## Trading it under a mandate

Use the existing [mandate](../../mandate.md). Its `allowances` name the
permitted markets and assets. `limits.inventory.numeraire` selects the mint
you count in, and `max_other_usd` bounds what you may hold in anything else
after each transaction. `limits.max_costs_usd` bounds cumulative fees and
tips, and `max_drawdown_usd` bounds measured loss.

A mandate audit and a cycle's settlement floor do different jobs. The audit
detects a prohibited outcome after the fact. The floor prevents a bad cycle
from committing at all. Neither guarantees liquidity, or that an exit fills.

## Check yourself

:::check Why does the $100.10 sale lose money?
The five-SOL gross gain is $0.50, below $1.10 of costs. Selling at a higher
price is compatible with losing cash over the whole cycle.
:::

:::check A stale first leg confirms with zero output. Can the second leg safely proceed?
Only if the transaction's settlement floor enforces the whole cycle's
outcome. Confirmation alone, and a minimum output on the stale leg, are not
enough. Test the rollback and inspect the final balances.
:::

:::check What does mtx's screening permit?
Nothing: it says why a market isn't worth simulating. A market that passes
must still be simulated against fresh state, and the cycle admitted by the
host's fee and inventory policy.
:::

## Final challenge

A four-SOL cycle buys at $100, sells at $100.50, and costs 40 basis points
plus $0.10. Calculate its net profit. Then explain why that calculation does
not prove the trade can execute. Name the units involved, and the checks
needed if one leg does nothing.

:::check Reasoning
Gross is $2; variable cost is $1.60; net is $0.30. Quotes can change or fail,
so check freshness, executable quantities and a transaction-wide floor. SOL's
units differ from its integer atoms, and USDC has its own decimals. Audit the
allowed assets, residual inventory, costs and losses separately.
:::

## Return and recall

Tomorrow, repeat the challenge with a $0.20 gap and explain the decision
without opening the answer. Record the evidence using the
[learning method](../learning.md).

## Glossary

The terms this guide uses, such as proprietary market maker, quote
freshness and atomic transaction, are defined in the
[glossary](../glossary.md). The [task-author checklist](../bots/adding-a-task.md)
says what a benchmark task for this trade must prove.
