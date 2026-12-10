# RFD 0001: Require execution parity before expanding funded venues

State: discussion
Authors: MTX maintainers · Started: 2026-12-05

## Problem

A protocol profile or shadow quote is easy to mistake for a funded execution
adapter. PumpSwap and future prediction venues need evidence of supported
transaction construction, settlement and recovery before live exposure.

## Sketch

Start with one bounded action or atomic round trip using synthetic accounts.
Freeze program bytes and initial accounts. Compare quote, built transaction,
simulation, confirmation and normalized accounting. Exercise unavailable exits,
partial or rejected execution, changed accounts and restart recovery. Expose a
capability only for the cases whose evidence passes.

## Open questions

- Which PumpSwap settlement and token variants are supported? Answer with the
  [failure matrix](../../specs/reference/pumpswap-validation.md).
- What makes reviewed fixture evidence reusable after a revision? Bind program,
  account and adapter identities, then test deliberate mismatches.
- What additional observations would admit live prediction trades? Define and
  validate an adapter contract before adding routing to the offline fixture.
- Can proprietary market-maker swaps preserve an atomic route's final inventory?
  Replay BisonFi's stale successful no-op after an earlier leg and prove an
  independent on-chain final balance condition reverts the entire transaction.
- Can HumidiFi be quoted without replacing its caller? Replay the actual router
  and deployed program with signature verification, unmodified Clock and
  Instructions sysvar. Bind evidence to program bytes and schema; v8 evidence
  cannot admit v9. Test both directions, multiple sizes, stale and future slots,
  depleted vaults, caller mismatches and program upgrades against unchanged-price
  controls that lose fees rather than manufacture profit.

## Risks

A successful fork replay does not prove mainnet deployment readiness.
Private operator identities and capital allocations must not enter fixtures.

## What we learned

2026-12-10: Token-2022 transfer fees are quoted on Meteora DAMM v2 and DLMM:
the fee in force at the bank's epoch, capped at its maximum, on the trader's
input and on the pool's output, with the minimum output set on what the
trader receives. Mainnet swaps on transfer-fee pools, quoted from the pool
read just before them at the swap's epoch, matched to the atom (DAMM v2: 48,
41 paying a fee; DLMM: 25 paying a fee among 146 exact). Fork swaps through
the builders matched too (DAMM v2: 22, 14 paying a fee; DLMM: 24 on six fee
pairs) and every swap one atom tighter was refused, which shows both
programs check the minimum after the output's fee. No mainnet case reached
a fee's maximum; the cap is covered by unit tests only. Hooks with a program,
confidential transfers, non-transferable, permanent-delegate, default-frozen
and paused mints are refused on every venue (`Mint::swap_refusal`); PumpSwap
also refuses transfer-fee mints. Orca and Raydium CLMM still don't quote
transfer fees.

2026-12-10: Meteora DLMM has an independent kit adapter and runtime pool seat,
from the program's IDL and observed behaviour. 96 mainnet swaps quoted from the
pair's state read just before them matched to the atom, across bins, variable
fees, every volatility branch and both directions; 16 fork swaps built by the
adapter moved exactly the quoted amounts and left bins as predicted, with
one-atom-tighter minimums refused. Limit-order bins, other fee collection modes
and transfer-fee or hook mints are refused.

2026-12-10: PumpSwap has a kit adapter (`mtx_kit::protocols::pumpswap`) and
runtime pool seat. Quotes matched 60 mainnet trades to the atom from their
own events, and 20 v2 trades built by the adapter on a Surfpool fork moved
exactly the quoted amounts, with one-atom-tighter thresholds refused. This
answers quote and builder parity for SOL- and USDC-quoted pools only; the
frozen-binary fixture, failure matrix and restart reconciliation in the
[checklist](../../specs/reference/pumpswap-validation.md) remain open.

2026-12-05: The [live scope](../../specs/reference/live.md) separates implemented profiles
from proposals. [Forecast](../adr/0011-prediction-market-support.md) proves a local
historical binary round only. Preserve this distinction in UI and docs.

2026-12-05: The [prop-AMM intake](../adr/0002-shared-trading-contracts.md#proprietary-market-maker-intake)
validates coherent BisonFi v3 and HumidiFi v9/v8 observations. Screening is only a
prerequisite for exact simulation. Surfpool's BisonFi failure tests demonstrate
successful zero-output swaps; HumidiFi's router shim and scenario keep-alive
do not establish mainnet execution parity. A bounded background SVM worker and
version-bound executable quote evidence remain unimplemented.
