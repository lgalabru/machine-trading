# Venue profile: PumpSwap (`pump`), v0.1.0

Status: kit adapter and runtime pool seat implemented; funded-execution
evidence incomplete (see [Implementation status](#implementation-status))

This profile describes how PumpSwap fits the existing
[AMM market profile](../markets/amm.md). The bonding curve and graduation
are outside this first profile.
The implementation plan is [RFD 0001](../../docs/rfd/0001-venue-execution-parity.md).

<a id="instruments-and-identity"></a>

## Markets and identity

`pump:amm:<ADDRESS>` names a PumpSwap pool by its account address.
`pump:amm:*` would match pools of this venue, narrowed by the mandate's
`assets` when supplied. A ticker, token name or `pump` address suffix is
not proof of pool identity or mint eligibility.

PumpSwap's program is `pAMMBay6oceH9fJKBRHGP5D4bD4sWpmSwMn52FMfXEA`.
The pool's `base_mint` and `quote_mint` define the pair and price units.
The initial execution target is a canonical migrated pool quoted in WSOL.
Admission must verify ownership, pool derivation, both vaults and their
mint and authority fields, and the mint programs and extensions.

## Measurements

The position is the wallet's base-token holding in whole token units.
Quotes and transaction bounds use integer atoms and each mint's decimals.
Native SOL for transaction fees and account rent is separate from WSOL
available for swapping. Converting SOL to WSOL does not create wealth.

The proposed adapter must quote with the current fee configuration and
signed effective quote reserves:

```text
effective quote reserves = quote vault balance + virtual_quote_reserves
```

`virtual_quote_reserves` is signed `i128` and may be negative. Check the
sum before conversion to unsigned arithmetic. Effective reserves set the
curve; the real vault still has to fund settlement. Zero or invalid
liquidity cannot produce a tradable quote.

Fees can route outside the two pool vaults. A vault-only delta is not
sufficient evidence of the trader's fee-inclusive price. Reconcile
transaction token balances and fee transfers for one swap; multi-swap
transactions need unambiguous per-instruction attribution before support.
Network fees, priority fees, tips and rent are recorded separately from
the swap's token exchange. Failed processed transactions can still cost
network fees.

Account value follows the existing pool and spot profiles. Executable
liquidation proceeds are a separate risk diagnostic. They must not silently
replace the mandate's reference valuation or use a trader-manipulated
pool mark as an independent price. A missing price prevents an honest
inventory or drawdown audit.

## Execution requirements

A buy must encode a maximum quote input. A sell must encode a positive
minimum quote output. Both need a supported fee-account layout and an
observation fresh enough for the caller's policy. A simulation is evidence
about one state, not a promise of execution or future liquidity.

Unsupported token extensions and pool modes must be refused before
signing. A timed-out submission is unresolved, not failed: preserve its
reservation and reconcile the original signature before another order
can spend that budget.

## Implementation status

The mandate parser accepts the reference shape and existing v0.3.0 limits.
It does not establish that a pool exists or that a host supports its venue.

`mtx_kit::protocols::pumpswap` (feature `pumpswap`) decodes the pool, the
global config and the Pump Fees schedule, quotes exact-in sells, exact-in
buys and exact-out buys with the tiered fees and signed effective quote
reserves, and builds the v2 trades (`sell_v2`, `buy_exact_quote_in_v2`,
`buy_v2`). The runtime's AMM venue hosts `pump:amm:<ADDRESS>` pools through
the same pool seat, state and prediction path as Orca and Raydium, and the
pending-intent registry decodes PumpSwap trades. Evidence, recorded in the
module documentation:

- 60 mainnet trades of all three kinds, quoted from the reserves and fee
  rates their own events report: every amount and fee matched to the atom.
- 20 v2 trades through the builder on a Surfpool fork of mainnet (three SOL
  pools, one USDC pool): every trade moved the trader's accounts by exactly
  the quote, and every trade one atom past its quote was refused.

Refused before signing: mayhem-mode pools and cashback coins (the program
refuses v2 trades on them), exact-out sells (no such instruction), and
price-limited swaps. Token-2022 coins without a transfer fee trade like
classic ones (37 of the 60 mainnet trades are on Token-2022 coins). A base or
quote mint with a transfer fee in either config is refused, since how the
program accounts for it was not established; so is a mint with a transfer hook with a program set (no hook is known to be a no-op, so
none is allowed), confidential transfers, non-transferable, a permanent
delegate, new accounts frozen by default, or paused.

Still missing for the [validation checklist](../reference/pumpswap-validation.md):
a fixture frozen to the program's bytes and replayed offline, the failure
matrix, restart reconciliation of a timed-out trade, and grader
integration. Live pool hosting remains subject to the existing
[launch gates](../../docs/adr/0003-strategy-lifecycle.md).

The [bounded-position example](../examples/pumpswap-bounded-position.json)
uses a synthetic pool address. Its tests cover mandate auditing only.

## Protocol sources

The investigation pins upstream documentation at
`e244b35ba70864c029411e81ed1bbd4dee4d2926`:

- [PumpSwap state and instructions](https://github.com/pump-fun/pump-public-docs/blob/e244b35ba70864c029411e81ed1bbd4dee4d2926/docs/PUMP_SWAP_README.md)
- [Negative virtual quote reserves](https://github.com/pump-fun/pump-public-docs/blob/e244b35ba70864c029411e81ed1bbd4dee4d2926/docs/NEGATIVE_VIRTUAL_QUOTE_RESERVES.md)
- [Fee recipient changes](https://github.com/pump-fun/pump-public-docs/blob/e244b35ba70864c029411e81ed1bbd4dee4d2926/docs/BREAKING_FEE_RECIPIENT.md)

A production adapter must additionally pin and test the deployed program.
Documentation revision alone does not prove binary compatibility.
