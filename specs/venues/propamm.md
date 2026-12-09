# Venue research: BisonFi and HumidiFi spot markets

Status: mtx observations and routed atomic cycles implemented; benchmark task proposed

BisonFi and HumidiFi quote spot exchanges from maker-controlled state. Buying
SOL with USDC creates a [spot position](../positions/spot.md); neither this
swap nor a quote makes the trader a liquidity provider. These spot venues are
separate from the [Forecast prediction venue](jupiter-forecast.md).

## What is available

The pinned Surfpool revision contains BisonFi version-3 and HumidiFi schema-9
and legacy schema-8 scenario templates. Its HumidiFi suite replays a pinned
public program and account snapshot offline, with explicit router-shim limits.
mtx provides batched, validated observations through `mtx-kit::protocols::propamm`,
and builds two-market cycles through Jupiter's router with a settlement
floor (its `router` module), replayed offline through the deployed router
and venue programs. The round-trip host checks settlement bounds and
receipts, and strategies can ask it for host-quoted cycle intents. It does
not model either maker's pricing (a quote comes from simulation), and it
has no calibrated benchmark family yet.
The `arbitrage` task-authoring base copies the existing Orca/Raydium task. It
does not enable either new venue. Studio execution and funded trading are
unverified for these spot adapters.

| Control or behavior | BisonFi v3 | HumidiFi schemas 9 / 8 |
| --- | --- | --- |
| Scenario controls | Fair value, depth, spread | Fair value, spread tiers, payout vault |
| Quote publication | Pool slot/time plus shared market tick | Market quote slot |
| Stale path | Can succeed with zero output, ignoring minimum output | Rejects with `0xfaded` |
| Inventory caveat | Modeled depth must not exceed vault balances | Repeated vault resets overwrite swap-owned state |
| Other execution dependency | Shared tick account; same-slot depth consumption | Routed instruction slot window can add a fallback spread |

These are version-specific findings from Surfpool's
[BisonFi guide](https://github.com/solana-foundation/surfpool/blob/b36b41ada96f535a0dbb1e30a0dd0f26ebc570bd/crates/core/src/scenarios/protocols/bisonfi/README.md)
and [HumidiFi guide](https://github.com/solana-foundation/surfpool/blob/b36b41ada96f535a0dbb1e30a0dd0f26ebc570bd/crates/core/src/scenarios/protocols/humidifi/v9/README.md).
Revalidate account layouts and binary hashes when changing fixtures. Template
support is not a reconstruction of a maker's private pricing policy.

## Evidence required for the first task

1. Pin public program binaries, account state, schema, mint decimals and clock.
   Use synthetic trader identities. Prove both swap directions with upstream
   networking disabled, including BisonFi's shared tick dependency.
2. Compare quotes, simulations and settled token deltas across sizes. Cover
   stale quotes, absent tick, depleted payout inventory, spread changes and
   same-slot competing fills. A healthy, undislocated round trip loses costs.
3. Prove a transaction-wide settlement condition rolls back both legs when
   either does not fill. An inventory audit after landing cannot undo a trade.
4. Test keep-alive stop/resume using upstream's empty `keepAlive` override.
   Do not score outages while an automatic refresh keeps the maker live.
5. Connect the adapters to existing spot accounting, bounded atomic groups,
   fee accounting and mandate enforcement. Then calibrate the family and
   anchors through the [task checklist](../guides/bots/adding-a-task.md).

The [teaching guide](../guides/strategies/propamm-arbitrage.md) explains the
trading decision with synthetic numbers. Its lab is not a venue simulator.
