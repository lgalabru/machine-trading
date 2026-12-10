# Venue profile: Meteora (`meteora`), v0.1.0

Status: draft

This profile covers **DAMM v2**, program
`cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG`. Meteora DBC and DLMM are
separate programs and are not supported by this adapter.

## Instruments and mandates

| Reference | Meaning |
| --- | --- |
| `meteora:amm:<ADDRESS>` | DAMM v2 pool at the account address |
| `meteora:amm:*` | Supported pools, restricted by the allowance's asset list |

The pool's owner, discriminator and decoded mints establish its identity.
A wildcard must match **both** decoded assets. A mint ticker is never an
identity or an allowance. The first mint is base, the second quote; selling
base pays token A and receives token B. Neither token is necessarily USDC.

The [synthetic mandate example](../examples/meteora-exit.json) names one
synthetic pool, permits selling only and limits exposure and costs. These
numbers are test inputs, not recommended trading parameters. A mandate
constrains execution; take-profit, trailing-exit and research signals belong
to the caller's strategy. A separate route leg needs a separate allowance.

## Supported execution

The `meteora-damm-v2-venue` kit feature validates accounts and quotes exact
input with integer rounding. `meteora-damm-v2` adds batched RPC snapshots.
`swap2` encodes exact input and a positive minimum output. A zero floor,
expired observation, unsupported layout, unknown token extension, insufficient
real or tracked liquidity, or fee beyond the caller's limit refuses the plan.

Classic SPL Token and Token-2022 metadata-only mints are supported. Mint and
freeze authorities must satisfy caller-supplied requirements. Transfer fees,
hooks, delegates, confidential transfers and unknown extensions are unsupported.
Time/market-cap fee schedules and dynamic fees are included. Concentrated
single-range and compounding collection modes have distinct quote math.
Exact output and partial price-limited swaps are not implemented.

Pending swaps: the runtime's `DammV2Pools` decoder reads top-level `swap` and
`swap2` instructions before replay. Neither names its direction, so the decoder
matches the trader's input and output accounts against the payer's associated
token accounts for both mints and leaves out a swap from any other account. A
partial-fill `swap2` is decoded as exact input. The AMM predictor advances a
concentrated pool's price through each quoted swap (`damm_v2::advance`); fee
accrual and the dynamic fee's volatility tracker are not advanced, and a
compounding pool is not predicted.

## Holdings, fills and costs

Holdings are wallet token balances, including inventory acquired elsewhere.
Native SOL pays fees and rent; it is separate from wrapped SOL inventory.
A finalized successful receipt establishes balance changes. Failed receipts
count network costs without inventing a fill. Unknown outcomes retain pending
reservations across restart and must be reconciled before another attempt.
Use executable net proceeds to value an exit, not a small-trade spot price.
Unavailable liquidation value remains unknown and does not erase inventory.

Live deployment of an existing-inventory strategy is not yet supported by the
control API. Its current live profile allows only WSOL/USDC round trips.
The runtime uses the shared mandate and risk authority. The adapter does not
provide a new signing path or exempt a reducing trade from accounting.
A stop or trailing rule is an exit attempt, not guaranteed proceeds.

## Validation

Synthetic vectors compare against the pinned Meteora SDK. Surfpool 1.9.0
provides `meteora-damm-v2-pool-state` and `meteora-damm-v2-pool-fees` for
fault scenarios: disabled trading, fee spikes and consistent liquidity changes.
Protocol fixtures contain no operator wallets, positions or transaction history.
