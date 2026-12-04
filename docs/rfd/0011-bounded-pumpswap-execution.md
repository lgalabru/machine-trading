# RFD 0011: Bounded PumpSwap execution before graduation trading

State: discussion
Authors: Ludovic Galabru, astra · Started: 2026-12-01

## Problem

Can we enter and exit a PumpSwap position while enforcing a caller's
spending and execution limits, including when the exit becomes unavailable?

[Issue 13](https://github.com/lgalabru/machine-trading/issues/13) proposes
trading across bonding-curve graduation. We start with an already migrated
pool. Graduation adds a second program and a liquidity transition before
we have proved the simpler round trip.

mtx owns protocol adapters, wallet checks, transaction construction,
confirmation, accounting, mandate enforcement and public benchmarks.
luthor owns token selection, learned signals, production policies, capital
allocations, wallet identities and deployment evidence. Fixtures use
synthetic traders. Public protocol accounts are permissible fixtures;
operator activity is not.

## Sketch

### First milestone: a bounded round trip

Implement PumpSwap in `mtx-kit` beside the existing AMM adapters. Reuse
the chain client, token decoding and transaction plumbing. Connect the
adapter to runtime execution only after the fork checks pass. Reuse the
wallet and risk work in [RFD 0008](0008-live-pool-execution.md) and
[RFD 0009](0009-shared-execution-risk.md).

The first supported profile is an established canonical WSOL pool with
explicitly supported token extensions and fee routing. Unsupported pool
modes fail with a typed reason. An unsupported mode is not silently
treated as an ordinary pool.

1. Pin the program bytes, IDL revision, account snapshot and slot. Decode
   pool ownership, canonical address, mint pair, vaults and configuration.
   Validate mint authorities and token extensions against caller-supplied
   requirements. Read related state from one coherent snapshot.
2. Quote with integer arithmetic, current fee configuration and signed
   virtual quote reserves. Check the effective reserve sum for overflow,
   negativity and zero liquidity even when the protocol promises validity.
   Separately check real vault liquidity available to settle the trade.
3. Accept explicit spending, position, fee, slippage and quote-age bounds.
   Include existing holdings and unresolved sends in exposure. Reject
   future-dated or stale observations. Budget native SOL for fees and rent
   separately from WSOL used for the swap.
4. Build a buy with a maximum quote input and a sell with a positive
   minimum quote output. Bind each plan to its mint, pool, direction,
   amounts and observation. Revalidate before signing. Bound RPC calls,
   simulations, account reads, sends and confirmation waits.
5. On a local Surfpool fork, buy, confirm, sell the acquired inventory,
   confirm and reconcile token and native SOL balances. Include fees and
   rent in the ledger. Simulation success and submission acceptance are
   not confirmed fills.
6. Leave an unknown transaction outcome pending and reserve its budget.
   Reconcile its signature before rebuilding. Test restart recovery and
   ensure duplicate receipts cannot double-count costs or fills.

RPC latency and confirmation dominate this path. Batch account reads;
local decoding and quoting operate on bounded account buffers. Measure
read, simulation and confirmation latency independently. No performance
claim precedes measurements.

### Acceptance matrix

| Scenario | Required result |
| --- | --- |
| Supported pool, stable state | Buy and sell settle within encoded bounds; balances reconcile |
| Wrong owner, mint, vault or canonical address | Refuse before signing |
| Unsupported extension, pool mode or fee layout | Refuse with a specific reason |
| Negative virtual reserves | Preserve the sign; quote against checked effective reserves |
| Effective liquidity exceeds spendable vault balance | Refuse an output the vault cannot settle |
| Zero reserves, arithmetic overflow, fee exceeds budget | Refuse without a send |
| Existing holdings or pending buy consumes the cap | Refuse additional exposure |
| Quote expires or state moves beyond tolerance | Refuse locally or fail the on-chain threshold |
| Processed transaction fails | No fill; transaction cost counted once |
| Send times out after landing | Reconcile the original signature; no duplicate buy |
| Exit disabled or liquidity disappears | Report retained inventory and failed exit; do not invent a close |
| Restart with a pending transaction | Restore reservations and reconcile before spending |

A stop-loss is an attempt to exit under a policy. It does not guarantee a
fill or cap losses during a gap, a halt or disappearing liquidity.

### Benchmark after execution parity

Candidate family: `pump-swap-entry-exit`. Candidate thesis: a good bot
profits because it conditions entry and exit on observable flow and
executable liquidity, after fees and price impact, and abstains when the
trade cannot satisfy its mandate.

This is a hypothesis to calibrate, not a claim of an available edge.
Include continuation, reversal, quiet, thin-liquidity and unavailable-exit
draws. Match observable prefixes across different outcomes. Generate
counterparty flow with ordinary transactions where possible; reserve
state overrides for explicit protocol faults and controlled fixtures.

Compare no trade, blind entry, fixed-horizon exit and a public adaptive
reference. Measure net realized outcome, residual inventory, drawdown,
costs and refusal reasons independently. Audit value using the existing
profile's reference prices. Report conservative executable liquidation
proceeds separately, never a manipulable spot mark. Changing the score's
valuation convention requires an explicit decision before publication.
An unavailable valuation cannot become zero inventory or free PnL.

Freeze regime odds, caps and scoring only after calibration. Safety checks
must permit no trade, but a profitable-task score must not reward it.
Do not copy the Phoenix task scaffold's SPCX caps or drawdown units.
Run the authoring interview once those benchmark choices are settled.

Then extend the same execution and accounting checks across graduation
for `pump-graduation`, including completion without migration, delayed
migration and refusal of a stale curve trade after completion.

## Open questions

- Which program revision and fee modes can we prove? Pin one fixture and
  compare both directions against program execution, including rounding.
- Can existing snapshot recipes package every fee and token account for
  network-free replay? Prove it with outbound network access disabled.
- Does the proposed observable signal carry an edge after costs? Run the
  strategy ladder on disjoint generated seeds before publishing a task.
- How do we value inventory when an exit is unavailable? Compare a
  conservative liquidation bound with actual later liquidation outcomes;
  disclose the convention before scoring agents.

## Risks

Old templates can prepare valid accounts while using obsolete fee
assumptions. A successful sell alone does not establish buy/sell parity.
Artificial reserve edits can create an apparent edge no trader could
capture. A passing fork test establishes compatibility with its pinned
program, not future deployments or a profitable production strategy.

## What we learned

### 2026-12-01

The [protocol investigation](../RESEARCH.md#pumpswap-execution-2026-12-01)
found existing Surfpool preparation and sell tests, but no round-trip
proof. Signed virtual reserves and fee routing require a pinned fixture.
The [validation guide](../reference/pumpswap-validation.md) defines the evidence gate.

Status: task design only. No PumpSwap adapter, round-trip proof or live
execution authorization is supplied by this record.
