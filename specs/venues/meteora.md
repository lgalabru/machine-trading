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

Classic SPL Token and Token-2022 mints with metadata or a transfer fee are
supported. Mint and freeze authorities must satisfy caller-supplied
requirements. A transfer fee is quoted on both transfers, at the fee config
in force at the snapshot's epoch (older or newer) and its maximum: the program
swaps what arrives after the input's fee, and the minimum output is compared
with what the trader receives after the output's fee, so a plan's minimum is
set on that amount. Exact output on a charging mint is refused. Refused
mints: a transfer hook with a program set (no hook is known to be a no-op, so
none is allowed), confidential transfers, non-transferable, a permanent
delegate, new accounts frozen by default, or paused, and any other extension not known to leave a
transfer alone. Checked on 22 swaps through the builder on a Surfpool fork
(14 paying a transfer fee, on the input or the output), each moving the
trader's accounts by exactly the quote, each refused one atom tighter, and on
48 mainnet swaps on transfer-fee pools quoted from the pool read just before
them (41 paying a fee: 23 on the input, 18 on the output), every amount on
both sides of both transfers matched to the atom.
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

## DLMM pairs

`meteora-dlmm:amm:<PAIR>` names a DLMM pair (`LBUZKhRxPF3XUpBCjp4YzTKgLccjZhTSDM9YuVaPwxo`)
by its address; its base is token X and its quote token Y. The
`meteora-dlmm-venue` kit feature decodes the pair, its bin arrays and its
bitmap extension, quotes exact input bin by bin with the base and variable
fees, the volatility references' decay and the protocol share, and advances a
pair through a quote; `meteora-dlmm` adds `swap2` with a minimum output and
the walked bin arrays. It is an independent implementation from the
program's IDL, matched to 146 mainnet swaps and 40 fork swaps to the atom (see
the module documentation).

Token-2022 transfer fees are quoted: the program swaps what arrives after
the input's fee, its event reports the bins' output before the output's fee,
and the minimum output is compared with what the trader receives. 25 mainnet
swaps that paid a fee (16 on the input, 9 on the output) matched to the
atom, and 24 fork swaps on six fee pairs moved exactly the quote, each
refused one atom tighter. The runtime reads both
mints with the pair and resolves the fee config at the clock's epoch.

Refused before signing: a fee collection mode other than the default, a pair
not enabled or not yet activated, a bin on the path with limit orders open
or being filled, a mint with a transfer hook with a program set (no hook is known to be a no-op, so
none is allowed), confidential transfers, non-transferable, a permanent
delegate, new accounts frozen by default, or paused, exact output and
price-limited swaps. Tokenized stocks whose mints carry a permanent delegate
and confidential transfers are therefore refused. A swap needs the bin arrays it walks; the
runtime reads three each side of the active one. The pending-intent registry
decodes `swap`, `swap2` and the exact-out forms, with the same
associated-token-account rule as DAMM v2 for direction, and the predictor
advances a pair's bins and active id through each quoted swap.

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
