# ADR 0011: Prediction market support

Status: accepted · Living design
Updated: 2026-12-15

## Product and scope

A binary prediction contract resolves a stated event into YES or NO. Outcome
tokens represent claims on collateral; after resolution the winning side can
redeem under the issuer's payout rules. Trading an outcome token, issuing it and
resolving the event are different responsibilities. A displayed probability is
a quote, not proof that the event occurs or that an order filled.

MTX currently supports an experimental offline binary Forecast fixture with
normalized plans and measured replays. It does not yet provide arbitrary live
Jupiter event selection, a prediction strategy-component interface or an official
prediction benchmark task.

## Venue decision and rationale

We use Jupiter Forecast as the first integration because research established a
concrete issuer/venue pair and a reproducible local lifecycle on real program
binaries: create, trade both outcomes, resolve, redeem and settle. This is the
engineering basis for the integration, not a claim that it is the largest or
universally best prediction venue.

Jupiter's discovery/routing surface is separate from the issuer and trading
venue. The dedicated prediction venue is not BisonFi's spot PMM. The
[venue profile](../../specs/venues/jupiter-forecast.md) identifies the exact
programs, mints and fixture limitations; the
[research evidence](../../ops/research/NOTES.md#jupiter-forecast-feasibility-2026-12-04)
records the observations behind that choice.

## End-to-end flow

1. Studio receives explicit prediction-market context, or the operator selects
   a plan manually. The composer writes a typed plan in `predictions/`.
2. Shared validation checks schema, binary resolution, bounded steps and mandate.
   The native adapter checks its supported venue, fixture identities and policies.
3. The runner freezes the input and starts two surfnets inside the process
   through the Surfpool SDK at the exact pin in `Cargo.toml`, loaded with the
   fixture MTX carries. Nothing is built or downloaded, and every port is
   ephemeral, TPU-QUIC included: the SDK has no switch to leave TPU off, which
   is wanted upstream. Runs report their stages to the terminal and Studio.
4. Each quote-only step observes without trading. For each trade, the executor
   simulates the exact transaction and submits observed balances to MTX's shared
   mandate auditor. Admission binds to that exact transaction and is consumed once.
5. Submission is followed by confirmed account reads. They must match the admitted
   simulation. Resolution, redemption and venue settlement use the real programs.
6. The two runs execute at once on separate surfnets and must produce matching
   evidence.
   Publish the complete result atomically without replacing an existing artifact.
7. Studio or `mtx scenario play --prediction-replay` displays normalized frames:
   quotes, holdings, resolution, redemption, collateral and mandate findings.

A preview describes intent. A recorded replay is evidence for inspection, not
permission to submit transactions. Failed runs keep diagnostics and must not
present an earlier successful replay as their result.

## Dependency boundary and limitations

| Shared | Forecast-specific |
| --- | --- |
| Binary contract, issuer/listing identities and outcome references | Program accounts, synthetic fixture keys and instruction builders |
| Authored plan and measured replay schemas | Quote/transfer bounds and supported policies |
| Mandate auditor and viewer | Native adapter dispatch and Python executor |
| CLI/Studio validation and result handling | Exact upstream Surfpool revision and lifecycle harness |

The initial schema supports equal-scale binary winner-takes-collateral settlement.
It does not cover void refunds or multi-outcome payouts. The adapter uses a fixed
historical round and synthetic zero-spread quotes, not arbitrary natural-language
creation of new issuer contracts. Supported authored steps are observe, buy/sell
YES and buy/sell NO; authored paths contain 1–24 steps with 10–90% YES quotes.
The profile gives the remaining amount, funding and policy bounds.

Forecast's settlement instruction encodes the YES payout as a u16 in basis
points: 10,000 for YES, zero for NO. That is adapter knowledge, not a generic
boolean encoding to reuse for another protocol. Current mandate checks establish
local fixture admission, not production trading authority or complete valuation.

## Supporting another venue

Implement an explicit adapter for discovery/identity, quote inputs, instructions,
account observations, resolution and redemption. Prove token-scale conversion,
payout semantics, collateral conservation and fill/holding mapping. Refuse a
contract that the shared schema cannot express; extend it deliberately with tests
rather than disguising a different payout model as a binary winner.

Add dispatch and adapter-specific validation at the CLI boundary. Reuse the plan,
auditor and viewer when their contracts suffice. Prove both outcomes, buying,
selling, minimum-output rejection and replay determinism. Live routing additionally
needs guarded transport, funded setup and finalized accounting under the
[strategy lifecycle](0003-strategy-lifecycle.md). A benchmark additionally needs a
family, reference/informed anchors, mandate, grader and publication evidence.

## Studio compatibility and manual test

Use a matching MTX binary/source checkout with `git`, `cargo`, `uv` and Surfpool's
build dependencies. No live wallet or Jupiter API key is required for the fixture.
From the checkout, choose a fresh workspace path:

```sh
mtx bot new ../prediction-study --repo "$PWD"
mtx studio --bot-path ../prediction-study --repo "$PWD"
```

Choose **Prediction markets**, open **Execution → Prediction**, preview
`predictions/example.json`, then choose **Run scenario** or **Run prediction**.
The sample buys $2 YES at 40%, then $1 NO after YES reaches 70%, and resolves NO.
Inspect the measured holdings, redemption and mandate result. Confirm the result
and frozen `.scenario.json` exist under the strategy's `prediction-runs/`
(`../prediction-study/strategies/starter/prediction-runs/`).

Change the first `max_position` from 10 to 1 and rerun: the YES purchase must be
refused before submission. Restore the cap and change `resolution` to `"yes"`:
inspect YES redemption. For quote-only steps, use `"observe"` and zero both amount
fields. Switch back to **Perpetuals** and confirm the chart/strategy controls return.
The [full walkthrough](../../specs/venues/jupiter-forecast.md#test-the-studio-flow)
explains the UI and diagnostic files. Natural-language authoring additionally
requires a configured local coding agent.

## Implementation and automated verification

Read [`core prediction`](../../crates/core/src/prediction/mod.rs),
[`CLI adapter`](../../crates/cli/src/prediction.rs),
[`forecast executor`](../../crates/grader/src/forecast.rs) with its
[fixture](../../crates/grader/fixtures/forecast/SOURCE.md),
[schemas](../../specs/contracts/prediction.md) and
[the integration workflow](../../.github/workflows/forecast.yml).
Run `cargo test -p mtx-grader --test forecast`
([authored scenarios](../../crates/grader/tests/forecast.rs)) for both winners,
all four trade actions, quote-only paths, refusal cases, a deadline and two
concurrent executions. Until 2026-12-09 a Python wrapper built Surfpool from
source and drove a `surfpool start` process; it took minutes on a first run
and collided on Surfpool's fixed TPU port when two runs overlapped.
Keep the canonical measured fixture-drift check. Unit tests alone do not prove
program parity or Studio rendering.

## Trade-offs and evolution

A pinned offline fixture gives reproducibility at the cost of market coverage.
Keep venue-specific mechanics out of the shared viewer. Update this ADR as each
boundary becomes implemented; an API quote, new model prompt or replay screenshot
must not silently upgrade the support claim to live execution.
