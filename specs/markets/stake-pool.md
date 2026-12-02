# Market profile: staking deposits and withdrawals (`stake-pool`), v0.1.0

Status: draft, proposed (not yet agreed)

The bot interface's `stake-pool` market kind (`mtx:strategy@0.2.0`) needs a
profile; this is the proposal.

A stake pool takes SOL, stakes it with validators, and issues a liquid
staking token (an LST, such as JitoSOL or mSOL) that redeems for a growing
amount of SOL. A **deposit** pays SOL and receives the token at the pool's
exchange rate; a **withdrawal** returns the token for SOL, at once (a fee)
or as a stake account that unlocks at the end of the epoch.

## Position

The wallet holds an LST as spot inventory. Once a withdrawal burns or locks
that token, the account may instead hold a redemption claim. Record that claim
separately with its asset, amount, settlement condition and availability. Do not
count both the original tokens and the claim for the same value.

## Sides

A deposit is a **buy** of the token, a withdrawal a **sell**, at the pool's
exchange rate (SOL per token) as the deposit or withdrawal recorded it.

## Value

Market value, redemption value and immediately realizable exit value may differ.
The proposed adapter must state which value each mandate rule uses and expose
redemption delays. An exchange rate alone cannot establish an executable exit.
These valuation and settlement rules are not implemented. The mandate reader
rejects `stake-pool`; a component interface tag does not enable staking.

## Open questions

- Whether the value uses the pool's exchange rate or the token's market
  price when the two differ (a depeg).
- How an epoch boundary in a session is modelled (the rate moves once an
  epoch).
