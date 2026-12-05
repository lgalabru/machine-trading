# ADR 0002: Shared trading contracts

Status: accepted · Living design
Updated: 2026-12-05

## Context

A position is economic exposure. An order book, AMM or lending market is an
interaction mechanism. Conflating these with a venue name makes policy and
reporting depend on protocol-specific implementation details.

## Decision

We define common holdings, market references, orders, fills and mandates in
`mtx-core`. Venue adapters map protocol accounts and instructions to these
contracts. The SDK exposes the capabilities a strategy can compose without
making the strategy own signing or execution authority.

Atomic sheet groups compile into one transaction in sheet order. Host-owned
compute-budget instructions precede the group; flash borrowing and repayment
surround its body. All lines succeed or fail together. A simulation's trigger
can end a turn inside a slot so the bot and competitors act after that trigger.
Unsupported actions or evidence requirements fail explicitly.

## Capability boundaries

| Product or mechanism | Current integration boundary |
| --- | --- |
| Perpetual exposure | [Phoenix end-to-end support](0012-perpetual-support.md), with venue-specific runtime and scenario assumptions |
| Binary outcome claims | [Forecast plans/replays](0011-prediction-market-support.md), outside the strategy-component execution path |
| Spot order books | Phoenix v1 and OpenBook adapters; shared spot inventory does not make their order semantics identical |
| AMM swaps | Venue-specific instruction/quote adapters; an inventory change is not an LP position |
| Lending | Reserve, supplied-asset and debt observations; supported actions and enforcement vary by profile |
| LP or staking claims | Proposed profiles do not establish executable strategy support |

The [venue profiles](../../specs/venues) specify actual supported measurement and
action semantics. Add explicit capability checks at the boundary that dispatches
them. A shared enum variant or schema field is not proof of implementation.

## Extending a contract

Start with the economic state and evidence needed by policy, then define the
adapter conversion. Keep exact units, valuation rules, identity and missing-data
behavior explicit. Changes to component wire shapes must account for supported
interface versions. Update the authoritative specification, producer, consumer,
audit and refusal tests together. Reuse accounting and scoring where semantics
match; do not force unrelated instruments into a misleading common field.

## Background market preparation

Market preparation belongs outside strategy evaluation. Adapters prove finalized
coverage and normalize observations. `mtx-core::preparation` maintains a bounded
window and emits descriptive profiles and reproducible stress scenarios.
Operators choose entry requirements, research horizons, capital and trading
policy in their own repositories. They decide separately whether an existing
position can exit using fresh custody and executable quotes.

An observer may start a new archive at an explicit historical timestamp.
Discovery persists its pagination cursor and uses at most two signature pages
per poll, within the existing request pacing and poll deadline. Finding the
baseline does not prove receipt coverage. The normal finalized receipt scan
must fetch, validate and checkpoint every intervening transaction. An unavailable
receipt, pruned provider history or exhausted discovery budget cannot become a
ready history window. Existing archives are not rewritten to manufacture an
older start. Historical valuation also requires contemporaneous conversion
observations; current exchange rates cannot value past trades.

Profile updates scan at most 10,081 observations; the initial retained raw data
is under 250 KiB before container and checkpoint overhead. Stress work is capped
at 262,144 simulated intervals. No network call, simulation, checkpoint encoding
or unbounded queue is added to the per-slot trading path. Hosts publish profiles
atomically and enforce timestamp freshness on consumption.

The [observation contract](../../specs/contracts/live-execution.md#market-preparation-observations)
defines bounds and checkpoint semantics. Read
[`preparation`](../../crates/core/src/preparation/mod.rs) and the
[observer](../../ops/observer/README.md) for implementation and historical discovery.
Validate with the preparation unit tests and `ops/observer/test_backfill.py`;
a ready descriptive profile must never be treated as trading authority.

## Consequences

Adding a venue requires proving its mapping and supported capabilities.
Listing a market kind does not imply every adapter implements it. Economic
accounting and mandate semantics can be reused across hosts.

## Implementation and verification

Read [`core`](../../crates/core/src/lib.rs),
[`kit`](../../crates/kit/src/lib.rs), [the mandate](../../specs/mandate.md),
[position profiles](../../specs/positions) and [venue profiles](../../specs/venues).
Test atomic failures as well as each adapter's successful path.
