# Experimental live execution

The live runtime hosts strategy components against a chain feed. It runs inside
an embedding process, such as the Geyser plugin, and exposes a local control
socket. `mtx live` is a client of that running service; it does not launch a
validator or turn a Studio replay into a funded deployment.

```sh
mtx live --socket /path/to/control.sock --help
mtx live --socket /path/to/control.sock risk-status
```

The [sidecar reference](sidecar.md) covers integration and events. Exact command
and profile fields are defined by [`control.rs`](../../crates/core/src/control.rs)
and [`live.rs`](../../crates/cli/src/live.rs), with their invariants in
[CONTRACTS](../contracts/live-risk.md).

## Execution modes

Shadow strategies observe live markets but use paper execution. Their results
are not receipts, spendable inventory or evidence of live landing probability.
Funded strategies require a supported venue, signer, mandate, fee authority and
verified setup. Live pools require exactly one of these explicit profiles:

| Profile | Execution boundary |
| --- | --- |
| `PoolsSpec.roundtrip` | USDC-settled atomic round trip with an exact-output opening leg and a matched closing leg |
| `PoolsSpec.inventory` | Tracked inventory through the supported Meteora/Raydium route, with durable cost basis, bounded buys and finalized settlement |

An existing wallet position needs explicit adoption provenance. A deposit is
not automatically a purchase with known cost basis. Adapter code for quoting a
venue does not by itself enable live hosting. PumpSwap, LP and staking execution
remain proposals. The pure exit-policy kernel is not automatically attached to
a live inventory profile.

## Authority and recovery

Guest actions pass mandate checks, host route validation where required, and
shared fee/inventory admission. A durable reservation precedes transmission.
Submission acknowledgement is not execution. Unknown outcomes retain authority
and wallet exclusion until supported reconciliation establishes the result.

Setup is a host-controlled lifecycle step, not unrestricted guest acquisition.
It verifies funded accounts and inventory before lifting its own hold. It cannot
clear operator, kill, feed or mandate holds. Shadow setup never acquires assets.

An operator fee hold blocks ordinary sends. Reserved host cancellation and
reduce-only exits can pass that hold, but still require balances, total budgets
and fault-free accounting. Killing a strategy does not recall already submitted
transactions or prove that all positions were closed. Finalized evidence is
required for completion. The explicit nonlanding scan supports ordinary orders;
it does not resolve inventory-cycle uncertainty by assuming an expired hash
means an order never landed.

## Scope

The runtime provides reusable execution, accounting and enforcement. Operators
supply private strategies, models, allocations, wallet identities and deployment
evidence. Account declarations are not complete wallet discovery or portfolio
valuation. Unit and fork tests establish tested behavior, not production readiness
or a security audit. Benchmark success does not change that boundary.

The implementation entry points are
[`live/mod.rs`](../../crates/runtime/src/live/mod.rs),
[`strategies.rs`](../../crates/runtime/src/live/strategies.rs),
[`risk`](../../crates/runtime/src/live/risk/mod.rs),
[`roundtrip.rs`](../../crates/runtime/src/live/roundtrip.rs) and
[`inventory_route.rs`](../../crates/runtime/src/live/inventory_route.rs).
