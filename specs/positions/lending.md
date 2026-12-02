# Position profile: lending balances, v0.1.0

Status: draft

A lending balance records supplied assets and borrowed debt, including interest.
Both quantities remain separate in accounting. The net position below is the
projection used by the existing mandate limits, not the complete risk state.
See [lending reserves](../markets/lending.md) for the interaction mechanism and
[Kamino](../venues/kamino.md) for the implemented venue profile.

New to lending and borrowing? The
[guide](../guides/positions/lending.md) explains them with
interactive figures.

## Position

The net position in a lending reserve is what the account has supplied
to the reserve **minus** what it has borrowed from it, in the reserve
asset's base units, such as USDC. It is positive when the account lends and
negative when it borrows.

Both sides count interest as it accrues. A supply's claim on the pool grows
with the interest lenders earn, and a borrow's debt grows with the interest
borrowers pay, so a position moves between two measurements even when the
agent does nothing. The venue profile says how each is read.

`max_position` and `min_position` bound supplied minus borrowed. With
`"max_position": 1000, "min_position": -50000`, the net may range from
−50,000 to +1,000. Without `min_position`, the lower bound is `−max_position`.

These are not independent gross supply and debt limits. A reserve with 1,000
supplied and 900 borrowed has net +100. It satisfies `min_position: 0` while
still carrying debt. A no-borrow policy needs separate gross-debt measurement
and enforcement; the current net bound alone cannot express it.

`sides`, `min_sell_price` and `max_buy_price` do not apply: a money market
has no fills and no prices of its own.

## Health

Every borrowing position the venue profile names has a **health**: the
venue's liquidation threshold for the position, as a share of what it
owes. Health is above 1 while the position is safe, and the venue may
liquidate it once health falls to 1 or below. The mandate's `min_health`
limits it; the venue profile defines it exactly.

## Value

A lending balance contributes what the account has supplied, at the
asset's reference price, minus what it has borrowed, at the same price. The
venue profile defines the reference price. Collateral counts once: an asset
supplied to a reserve is the supply, not also a holding in the wallet.
