# Validating bounded PumpSwap execution

Status: implementation checklist. The kit adapter and runtime pool seat
exist (`mtx_kit::protocols::pumpswap`); quote-to-program parity in both
directions is shown on a live mainnet fork, not yet on a frozen fixture.

Use this checklist to establish execution evidence for
[RFD 0001](../../docs/rfd/0001-venue-execution-parity.md). The public
[guide](../guides/strategies/bounded-token-entry.md) explains the
limits to operators. The [venue profile](../venues/pump.md) records
protocol identity and measurement requirements.

## Freeze the fixture

Record the program binary hash, program deployment slot, IDL revision,
snapshot slot and all accounts needed by both trade directions. Include
global configuration, current fee configuration and recipients, mint
extensions, pool state, vaults and token programs. An IDL pin without the
program bytes is insufficient.

Use a synthetic funded trader. Store only public protocol state and test
identities. Do not reuse an operator's wallet snapshot or trade history.
Run with network access disabled after materialization to prove that no
missing account is fetched silently. Follow the existing
[snapshot recipes](snapshot-recipes.md) when adding the fixture.

Surfpool's Pump templates are a starting point, not a complete round-trip
proof. The established-pool sell test does not establish buy compatibility
or newly migrated pool compatibility. Keep those cases distinct.

## Establish settlement parity

Read the trader's native SOL, WSOL and base-token balances before setup,
after setup, after a confirmed buy, and after a confirmed sell. Record
account rent, wrapping transfers and returned rent separately. A setup
transfer must not be counted as trading profit or loss.

Compare program execution with the quote to the atom in both directions.
Test rounding boundaries and each supported fee mode. Assert that limits
encoded in the signed transaction match the validated plan. Use real
transactions for the buy and sell; reserve overrides for preparing the
fixture and injecting faults.

Distinguish submission, confirmation and finalized accounting. The current
hosted fee ledger releases reservations only on finalized receipts.
Reconciliation must preserve this contract; see
[hosted fee admission](../contracts/live-risk.md#hosted-fee-admission).

## Exercise the failure matrix

Use the [RFD acceptance matrix](../../docs/rfd/0001-venue-execution-parity.md)
as the case list. Each test records its expected refusal or settlement,
signature when present, actual balances and charged fees. Missing evidence
is a test failure, not a zero balance. Unknown outcomes stay reserved.

Include a buy that lands before its RPC response times out, followed by a
restart. Prove that the next attempt reconciles the same signature and
cannot spend the reserved budget twice. Include an unavailable exit and
prove the report retains the position instead of claiming a completed
round trip.

## Publish evidence and expose the adapter

Before enabling a runtime seat, the PR must identify supported modes,
refused modes, exact fixture revisions, commands actually run and their
results. Add adapter tests to the relevant CI lane. Extend the mandate's
implementation-status table only when the grader can measure its rules.

Do not register a benchmark task that still grades Phoenix scenarios under
a PumpSwap name. Scenario generation, reference strategies, independent
valuation, hidden draws and calibration are a later milestone. Keep issue
13 open until its graduation-specific acceptance criteria are met.

## Checks available now

From the repository root:

```sh
cargo test -p mtx-core --test pumpswap_mandate
npm --prefix specs/site ci
npm --prefix specs/site run build
```

The Rust test validates the synthetic mandate and its existing audit
semantics. The site build checks publication. Neither sends a transaction
or proves PumpSwap support.
