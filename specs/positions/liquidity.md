# Position profile: liquidity positions

Status: proposed, not implemented

An LP position is a claim on assets supplied to an AMM, plus fees owed to its
owner. Depending on the pool, ownership is represented by a fungible share or
by a position account with a range or bins. It is distinct from the wallet's
spot inventory and from the pool where swaps execute.

## Required accounting

A future adapter must identify the owner's claim and read the assets a withdrawal
would return, including claimable fees. Valuation uses independent asset reference
prices. Assets represented by the claim must not also count as wallet inventory.
A concentrated position can become entirely one asset as the price leaves its
range. Fee income does not remove this exposure or guarantee a profit.

A range change, fee collection, deposit and withdrawal need their own transaction
construction and audit evidence. A swap receipt cannot establish those actions.
The existing `amm` mandate reference alone does not define their enforcement.

## Implementation boundary

`Holding` has no liquidity variant. The AMM execution adapter sends swaps, not
liquidity-management instructions. Component vocabulary for liquidity actions
does not establish runtime support. Implement the position representation,
valuation, measurements and refusal tests before enabling these actions.

See the [AMM market profile](../markets/amm.md) for supported swaps.
