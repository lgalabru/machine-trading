# PumpSwap trade fixtures

`trades.json.gz` holds 60 PumpSwap trades from mainnet slots 479,887,564 to
479,887,566 (2026-12-10): 27 `sell`, 3 `sell_v2`, 14 `buy_exact_quote_in`,
6 `buy_exact_quote_in_v2` and 10 `buy`. Each is the only PumpSwap trade of
its transaction and its top-level instruction, so the instruction says what
the amount fixes.

The pre-trade reserves, fee rates and amounts come from the `BuyEvent` /
`SellEvent` the program emits through its event authority
(`idl/pump_amm.json`, `pump-fun/pump-public-docs@e244b35`): the reserves are
the vault balances before the trade and `virtual_quote_reserves` the pool's
signed correction. Gathered with `getSignaturesForAddress` and
`getTransaction` on the public RPC; the signature locates each one.

The fee rates each event reports were also checked against the live Pump
Fees schedule for PumpSwap (`5PHirr8joyTMp9JMm6nW7hNDVyEYdkzDqazxPD7RaTjx`,
25 SOL tiers, 25 stable tiers): of the 56 trades whose pool and mint were
still readable, every one paid either its quote mint's tier for its market
cap or the flat fees. Which of the two a pool owes (its origin) was checked
by unit test only, on the README's migrated pool.
