# Market profile: lending reserves (`money-market`)

Status: draft

A lending market pools assets from suppliers and lends them to borrowers.
A reserve identifies one asset within that market. Related reserves can share
collateral rules, so an obligation's health may depend on several reserves.

Supply, withdraw, borrow and repay change the account's
[lending balance](../positions/lending.md). That profile defines units, interest,
valuation and the net position used by existing mandate limits. A reserve is
the interaction endpoint, not the balance itself.

The mandate wire name remains `money-market`. A venue profile identifies the
reserve and obligation accounts, supported actions and health measurements.
The [Kamino profile](../venues/kamino.md) records current implementation coverage.
A profile or successful parse does not prove that every health rule is enforced.
