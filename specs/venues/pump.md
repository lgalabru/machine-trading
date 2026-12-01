# Venue profile: PumpSwap (`pump`), proposed v0.1.0

Status: proposed, no execution adapter

This profile proposes how PumpSwap fits the existing
[AMM market profile](../markets/amm.md). It does not add support to the
runtime. The bonding curve and graduation are outside this first profile.
The implementation plan is [RFD 0011](../../docs/rfd/0011-bounded-pumpswap-execution.md).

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
There is no PumpSwap kit adapter, runtime seat, grader integration or
verified round-trip fixture in this change. Live pool hosting remains
subject to the existing [launch gates](../../docs/rfd/0008-live-pool-execution.md).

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
