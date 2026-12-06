# ADR 0012: Perpetual market support

Status: accepted · Living design
Updated: 2026-12-05

## Product and scope

A perpetual future is price exposure without a fixed expiry. A long benefits
from a price increase; a short benefits from a decrease. Collateral supports
leveraged exposure. Funding transfers, trading fees, margin requirements and
liquidation affect the account independently of the spot price path. Mark and
oracle prices need not be the last traded price.

MTX represents this economic state with shared positions, holdings and mandates.
Its implemented perp venue is Phoenix Eternal. Phoenix v1 spot order books are
a separate product; having a spot adapter does not establish perp support.
See the [position profile](../../specs/positions/perp.md) for shared semantics.

## Venue decision and rationale

Phoenix provides a concrete real-program path for the current benchmark:
snapshot exchange metadata, order-book execution, margin/account views, funding,
liquidation and observable fills. The SDK and pinned fork let the grader exercise
protocol behavior rather than substitute a toy matching engine. These capabilities
explain keeping Phoenix as the first implemented venue.

This is the current engineering rationale, not a retrospective claim that we
benchmarked every alternative or proved Phoenix economically superior. A new
venue must demonstrate equivalent evidence for the capabilities it exposes.
The [Phoenix profile](../../specs/venues/phoenix.md#perpetual-markets) specifies
account/fill measurements and known limits, including valuation treatment of
unsettled funding. Do not assume a generic economic definition is fully measured
by every adapter.

## Snapshot instruction compatibility

Snapshot programs keep their original identity. Surfpool tries the current funding
instruction first. When no clamp or divisor is requested, it may try the older
encoding in a fresh local sandbox. At most two attempts run, and only successful
writes are applied. Explicit new fields disable fallback, including zero values.
The `informed_boundary` regression exercises the older benchmark program; Surfpool
also tests the current program. We do not upgrade snapshot binaries or refresh
benchmark expectations to work around an instruction-format mismatch.

## End-to-end flow

1. A task or Studio workspace selects a snapshot, symbol, mandate and scenario.
   Phoenix exchange metadata resolves symbols, market addresses and lot sizes.
2. Local Surfpool loads real program/account state. Grader setup funds and
   onboards synthetic traders, applies supported capabilities, and configures
   price paths, actors, funding and keeper behavior for the scenario.
3. The hosted strategy receives market/account observations and proposes orders.
   Shared mandate checks bound what it may do; host-owned venue seats construct
   and submit supported transactions.
4. Phoenix programs execute the orders. Adapter measurements normalize fills,
   positions, collateral and account value. Read fills from events, not merely
   position differences; liquidation or deleveraging can move exposure otherwise.
5. The session records trajectory, costs, holdings and rule outcomes. Evaluation
   applies the shared scorer to matching candidate/anchor sessions.
6. Studio presents the session as chart, orders, logs and timeline. Funded live
   execution instead enters the separate setup, risk and receipt lifecycle;
   success on the fork does not authorize a live account.

## How tightly are we coupled to Phoenix?

| Layer | Current coupling |
| --- | --- |
| `mtx-core` | Venue-independent perp exposure, holdings and mandate vocabulary; no Phoenix client dependency |
| `mtx-kit` | Phoenix Eternal types, exact lot/tick conversion, trader/decoder and execution driver; optional SDK features matter |
| Runtime market/seat traits | General extension points, but `PerpMarket` is currently a Phoenix implementation |
| Runtime live path | Phoenix-specific metadata, dispatch, observations and supported exit behavior |
| Grader | Phoenix setup/onboarding, scenario overrides, actors, margin/fill measurement and task snapshots |
| Studio | Generic editor/session controls, but perp composer instructions and chart inputs assume Phoenix markets |
| Build and fixtures | `phoenix-rise` is pinned in the workspace manifest; exchange metadata and snapshot/program identity are part of the experiment |

The public interfaces provide an extension direction, not a claim that replacing
a venue string is enough. `MarketKind::Perpetual` does not dynamically load a
second perp exchange. Phoenix price-move controls also constrain authored paths;
Studio documents their scheduling in its composer instructions.

## Supporting another perp venue

Start from one explicit product and capability set. Add protocol account/event
decoding, market discovery, exact quantity/price conversion, instruction building
and collateral/margin/funding measurement. Map them to existing economic types;
refuse unsupported orders and policy evidence rather than approximate silently.

Implement the runtime venue/market/seat boundary and explicit dispatch. For live
use, integrate funded setup, fresh evidence, guarded signing/transport, receipt
accounting and supported exits. For simulation, provide pinned program/accounts,
synthetic onboarding, controllable scenario inputs, actors and normalized session
reports. Test maker and taker fills, multi-account exposure, funding, liquidation,
fees, duplicate events, stale state and rejection paths.

Generalize Studio's venue selection, authoring contract and metadata discovery
before claiming authoring support. Preserve the existing chart/report contract
where its semantics apply; extend it explicitly for fields it cannot represent.
A second perp venue should reuse the scorer, not add a competing reward formula.
Task calibration and anchor evidence must be recomputed when market behavior
changes. Review feature gates so users of unrelated SDK capabilities do not
inherit a new venue's dependencies.

## Studio compatibility and manual test

Use the matching MTX checkout and snapshot/toolchain from the
[development prerequisites](../../specs/reference/development.md#prerequisites).
From that checkout, choose a fresh workspace:

```sh
mtx bot new ../perp-study --repo "$PWD"
mtx studio --bot-path ../perp-study --repo "$PWD" --task flash-crash-nvda
```

Select **Perpetuals**, choose an available workspace scenario and build the
strategy. Play, pause, step and restart; confirm the symbol, chart, orders, logs
and position observations agree with the selected scenario. A fresh starter
may intentionally place no trades: a chart moving is not a filled-order test.
Use a known trading reference for fill/accounting checks.

With a configured coding agent, describe an NVDA price move and inspect the
resulting scenario before execution. It must reference an available Phoenix
market and preserve the mandate. Try an unknown symbol or malformed scenario:
validation should refuse it rather than show a successful run. Switch to
Prediction markets and back to verify market context and controls do not leak.
Studio is local research, not a hidden evaluation or funded-trading console.

## Implementation and automated verification

Read [`venue traits`](../../crates/runtime/src/venue.rs),
[`Phoenix venue`](../../crates/runtime/src/venue/phoenix.rs),
[`perp market`](../../crates/runtime/src/venue/perps.rs),
[`grader setup`](../../crates/grader/src/phoenix.rs),
[`session`](../../crates/grader/src/session.rs) and
[`Studio`](../../crates/cli/src/studio.rs). The
[scenario format](../../specs/reference/scenario-format.md) owns exact fields.

Run focused runtime/grader tests for the boundary changed, then task gates and
anchor/probe checks for affected tasks. With required snapshots and build tools:

```sh
cargo test -p mtx-grader --test phoenix_liquidation -- --ignored
just geyser-parity
```

Inspect the named test's requirements before running it. `geyser-parity` builds
reference bots and the plugin, then compares its behavior to local grading and
exercises live controls on a surfnet. No manual Studio pass replaces those
program/accounting tests. No test of a live control on a local fork proves
mainnet performance.

## Trade-offs and evolution

Using real programs gives protocol fidelity but couples tests to precise program,
SDK and snapshot versions. Synthetic actors, market paths and delivery models
remain modeling assumptions. Evolve this document with each newly supported
venue or capability, keeping the dependency table and Studio/test coverage honest.
