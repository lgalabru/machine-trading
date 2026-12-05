# Position profile: binary outcome tokens

Status: experimental, offline scenarios and recorded replay

A binary prediction contract issues two tokens, YES and NO, against one
collateral asset. In the supported winner-takes-collateral model, one unit
of the winning token redeems for one unit of collateral after resolution.
The losing token pays zero. Token balances, market quotes and oracle
observations are separate facts.

## Identities

A contract identifies its issuer, condition, observation window, collateral
mint and two outcome mints. A listing identifies the venue and market that
trades those tokens. A router discovers or constructs a route; it is not
the issuer or the venue. The same contract may have multiple listings.

The recorded-replay schema uses the same decimal scale for outcomes and
collateral. It does not support fractional void payouts, fees on redemption,
multiple outcomes or collateral changes. An adapter must reject those
contracts rather than approximate them.

## Mandate mapping

The debug adapter maps each outcome balance to an explicit
`<venue>:spot:<outcome-mint>` reference. These are normalized holdings and
fill observations, not a claim that the venue exposes an order book.
The reference's mint disambiguates contracts with similar display names.
YES and NO require separate allowances; one is not a short balance of the
other. This mapping does not add a new mandate version or live adapter.

Recorded audits cover position bounds and trade sides. Notional valuation,
worst-level execution prices, costs, deployment requirements and reduce-only
policies need additional evidence and are refused by this reader. Quotes
cannot substitute for a redemption entitlement or an oracle verdict.
A successful audit only covers the supplied observations.

## Implementation boundary

`mtx_core::prediction` contains the common contract, listing, phase, frame
and replay types. Studio and the recorded mode of `mtx scenario play` use
those types without branching on Jupiter. The Forecast exporter is the
protocol-specific adapter. Authored offline plans also use simulated balances for pre-send mandate
admission. There is no live Forecast bot/grader through this interface.

See the [Forecast venue profile](../venues/jupiter-forecast.md) and
[learning guide](../guides/positions/prediction.md).
