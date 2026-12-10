# ADR 0002: Shared trading contracts

Status: accepted · Living design
Updated: 2026-12-10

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
| AMM swaps | Venue-specific instruction/quote adapters (Orca Whirlpool, Raydium CLMM, Meteora DAMM v2 and DLMM, PumpSwap); an inventory change is not an LP position |
| Proprietary market makers | BisonFi v3 and HumidiFi v9/v8 observations; validated Jupiter cycle construction and pinned real-router replay; no live swap admission |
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

## Proprietary market-maker intake

`mtx-kit::protocols::propamm` decodes supported market layouts and validates
their declared mints, vaults, vault authority and Clock from one bank. Unknown
schemas fail explicitly. HumidiFi v9 observation offsets are covered by
Surfpool's schema-specific deployed-program tests, with v8 retained for legacy
fixtures. This adapter exposes neither version's pricing model. Classic SPL tokens are supported; Token-2022 needs
separate extension and transfer semantics before admission.

Discovery happens once. Subsequent refreshes deduplicate up to sixteen markets
into one `getMultipleAccounts` request, at most 82 accounts. A conservative
data budget is below 64 KiB before RPC encoding for sixteen supported markets.
Network latency dominates this intake, so callers run refreshes in a bounded
background worker and publish immutable snapshots. No RPC, allocation or
simulation is required by `Snapshot::screen`. A changed account identity fails
validation instead of combining discovery state with a different bank.

Screening rejects stale observations, future or stale publications, halted
markets, empty vaults and mismatched BisonFi ticks. Passing screening means
`NeedsExactSimulation`, never an executable quote or submission authority.
Vault balances are custody observations, not executable depth. A one-sided
empty vault conservatively excludes the market from two-sided screening.

BisonFi can return transaction success with zero output when a quote is stale
or its market tick is absent. Its minimum-output argument is insufficient to
guarantee a roundtrip settles. `propamm::router::Leg` validates the supported
Jupiter RouteV2 instruction shape, market identities, token accounts, privileges
and independently approved auxiliary bindings. Unknown variants, fees, splits
and account aliases fail closed. HumidiFi templates retain their authorization
payload and are rejected outside the encoded slot window.

Two validated legs can form one atomic cycle. The router passes the actual
first-hop output to the second and enforces a final return of input plus a
caller-supplied transaction-cost allowance and minimum profit. Integer overflow,
zero input/profit, same-market cycles and incompatible token identities fail.
This builder is not a quote and grants no signing authority. Neither protocol
is yet admitted to the runtime's funded route allowlist.

`cargo test -p mtx-grader --test propamm_router` executes the actual Jupiter and
venue binaries, with real signature verification and captured sysvars. The
[hashed public fixture](../../crates/grader/tests/fixtures/README.md) covers both
venues in both directions, losing-cycle rollback, exact return-floor boundaries,
no retained intermediate tokens and rollback after a successful BisonFi no-op.
Its market-price dislocation is explicitly synthetic. Fixture results cannot
replace fresh exact simulation, host risk admission and finalized accounting.
Template acquisition and simulation belong in bounded background work, not in
the per-slot strategy evaluation path.

`roundtrip::Policy::check_settlement` applies the same capital, fee allowance,
profit and freshness bounds to a routed cycle without inventing a fixed
intermediate amount. `roundtrip::receipt::Contract` defines the admitted token
accounts and minimum return. A successful finalized receipt must preserve the
intermediate balance and meet the net return floor. A failed receipt may debit
only its network fee. Missing, duplicate or unexpected balance evidence fails
closed.

The live risk authority stages one bounded host plan per wallet. Routed messages
must match that plan exactly, including fees and lookup-table message indices,
and pass current inventory, quote-age and durable run checks. The economic
contract is persisted in the same reservation event as fees and the wallet
lease. Restart discards unsent proofs but retains contracts for pending receipts.
Fee-only reconciliation cannot settle a routed cycle. A receipt violation holds
the authority and retains the reservation. Template workers, the trusted venue
guard, strategy interface and private route selection are not yet connected;
these primitives do not enable live trading by themselves.


Layout and failure evidence comes from Surfpool revision
[`2d45b5a7`](https://github.com/solana-foundation/surfpool/tree/2d45b5a7a515212ab2263027006983a2ab38a66e/crates/core/src/tests),
the `bisonfi` and `humidifi` suites. Keep-alive and vault overrides are scenario
tools, not acceptable ways to manufacture production quote freshness.

Run `cargo test -p mtx-kit --no-default-features --features propamm --lib propamm`.
The deterministic tests cover truncated and unknown layouts, ownership,
incoherent banks, account replacement, stale/future boundaries, stopped makers,
empty vaults, missing ticks and one-batch refresh behavior. These kit tests do not execute
the deployed programs. The pinned Surfpool HumidiFi suite separately runs its
schema-9 and legacy schema-8 deployed-program cases offline from hashed public
accounts, with the router-shim limitations described above. Inspect explicit caller-supplied markets with
`MTX_RPC_URL=... cargo run -p mtx-kit --no-default-features --features propamm
--example propamm_observe -- MARKET`. This diagnostic does not sign or send.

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
