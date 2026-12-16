# Venue profile: Forecast prediction market

Status: experimental, offline protocol replay

Jupiter Forecast presents binary prediction markets. MTX separates the
Jupiter routing/discovery API, the outcome issuer, and the prediction
trading venue. The existing BisonFi spot PMM profile does not describe this
prediction venue.

| Role | Identity |
| --- | --- |
| Outcome issuer | `2sVcg2dBSUzXkmdZ8M5cp1LbnzDrWJmr6hktkHwB8nY3` |
| Prediction venue program | `2DNbzPochEcyCcWMbL4d9S3u9QqQEj5bbe6cSZFvKsbh` |
| Debug venue ID | `forecast-pmm` |
| Outcome references | `forecast-pmm:spot:<YES-or-NO-mint>` |

The venue pool is derived from `pred_market`, YES mint and NO mint. The
issuer's market account determines the contract. Do not identify either
using a UI label or Jupiter route name.

## What is tested

The pinned Surfpool fixture executes the real issuer and venue binaries
with synthetic identities and liquidity. Two fresh runs agree on buy YES,
sell part of YES, buy NO, authenticated oracle resolution, redeem NO and
settle venue inventory. Minimum-output, stale-quote and empty-liquidity
failures are checked. The fixture conserves collateral across trader cash,
issuer vault, venue cash and treasury.

This is controlled liquidity at a 50-cent quote, not measured production
slippage. The fixture checks quote rejection beyond five slots. Do not
reuse that as a universal threshold for other venues or future versions.
The quote-publishing instruction has not been established; the scenario
writes controlled account data. A live router integration, production
mandate admission and a graded prediction benchmark task are not present.

## Reproduce and inspect

From a checkout of MTX and its exact pinned Surfpool revision:

```sh
uv run ops/research/jupiter-forecast/replay.py \
  --surfpool-source /path/to/pinned-surfpool \
  --output /tmp/forecast-verification.json
uv run ops/research/jupiter-forecast/record.py \
  --surfpool-source /path/to/pinned-surfpool \
  --surfpool target/debug/surfpool \
  --output forecast.prediction.json
mtx scenario play forecast.prediction.json --prediction-replay
```

The first command builds the pinned binary and verifies the protocol. The
second records account frames twice and requires equality. It refuses an
existing output file. Pass the binary built by the first command; the
recorder verifies the source revision but cannot attest an arbitrary binary.

`scenario play --prediction-replay` serves a loopback, read-only viewer.
Previous/Next and the step slider inspect evidence; they do not re-execute
transactions. In Studio, put the file in the workspace, open **Execution →
Prediction**, enter its relative path and choose **Inspect replay**. The
same widget displays outcome quote, quote age, holdings, phase, redemption,
issuer collateral, venue cash, treasury and scoped mandate findings.

Malformed evidence is rejected before display. A missing mandate evidence
requirement appears as incomplete, not compliant. The attached mandate is
an audit input, not a grant of trading authority.

## Adding another venue

Implement an exporter to the shared [binary position contract](../positions/prediction.md).
Keep issuer and listing identities separate. Prove the mapping from
account units, outcome mints and resolution state, conserve collateral,
and supply ordered frames. Refuse unsupported payout semantics. Studio
and scenario inspection need no venue-specific changes. A live execution
adapter needs a separate admission, transport and accounting implementation.

The detailed evidence and remaining protocol questions live in
[research notes](../../ops/research/NOTES.md).

## Describe and run a scenario in Studio

Choose **Prediction markets** beside Composer, or leave **Auto market**
selected and describe a binary outcome market. With a configured coding
agent, Studio supplies the prediction authoring contract instead of asking
for a Phoenix strategy. For example:

> Buy $2 of YES at 40%, then buy $1 of NO after YES reaches 70%. Resolve NO.
> Keep each outcome holding below 10 tokens. Show where the collateral ends.

The agent writes a plan under `predictions/`, checks it, and runs it. Studio
shows the plan in the prediction market panel and replaces it with measured
frames when execution finishes. The same workflow remains available without
an agent: edit `predictions/example.json`, choose **Preview**, then **Run
scenario**. The editor's Run prediction button executes that selected plan.
Selecting **Perpetuals** restores the existing Phoenix chart and strategy path.

The runner starts a fresh local Surfpool twice and requires matching results.
For each trade it simulates the exact transaction, obtains post-trade account
balances, runs the shared MTX mandate auditor, and only then submits that
transaction once. Confirmed balances must match the admitted simulation.
Position or side violations prevent submission. The completed trace is also
audited against a frozen copy of the supplied mandate.

This is a synthetic historical binary round, not an arbitrary event contract.
YES resolution overrides the cached opening observation before the authentic
closing report; NO uses the original observations. Quotes are synthetic,
zero-spread inputs. The venue settlement instruction takes a **u16 YES payout
in basis points**, 10,000 for YES and zero for NO. It is not a boolean winner.
The runner checks this value against the resolved issuer account.

## Test the Studio flow

Use an MTX build containing prediction authoring and the matching source
checkout. Install `git`, `cargo`, `uv` and Surfpool's platform build
dependencies. First execution builds the pinned Surfpool revision; allow
for that build before judging execution time. No live wallet or Jupiter
API key is needed. A coding agent is optional for this manual test.

1. Create a new workspace outside the checkout, then open it. Run these
   commands from the MTX checkout, with a matching `mtx` on `PATH`:

   ```sh
   mtx bot new ../forecast-studio-test --repo "$PWD"
   mtx studio --bot-path ../forecast-studio-test --repo "$PWD"
   ```

2. Choose **Prediction markets**, then open **Execution → Prediction**.
   Preview `predictions/example.json`. Confirm the editor shows the plan
   and the market panel shows its two trades and NO resolution. Preview
   validates intent; it has not executed either trade.

3. Choose **Run scenario** or **Run prediction**. After completion, inspect
   the measured frames: YES purchase, NO purchase, NO resolution and
   redemption. Check holdings, collateral and mandate findings. Look in
   the strategy's `prediction-runs/`
   (`../forecast-studio-test/strategies/starter/prediction-runs/`) for the result and its frozen `.scenario.json` input.
   The runner has required matching results from two fresh instances.

4. Test refusal: change the first mandate entry's `max_position` from `10`
   to `1`, preview and run again. The $2 YES purchase at 40% exceeds that
   cap. Execution must fail before that trade is submitted. Inspect the
   saved `.error.log`; restore the cap to `10`. Do not treat a previous
   successful replay as evidence for this rejected run.

5. Change `resolution` to `"yes"` and run again. Inspect YES redemption.
   To test a quote-only path, change both actions to `"observe"` and both
   amount fields in each step to `0`. A run should show quote changes
   without purchases. Finally select **Perpetuals** and confirm the Phoenix
   chart and strategy controls return.

With a configured coding agent, repeat the prompt in the preceding section.
Inspect the generated plan before trusting the result. The same validation,
execution and display path applies. Asking for an unsupported market must
not be mistaken for creating a new live contract.

## Authored plan limits and CLI

The fixture starts with 100 USDC trader cash and 1,000 USDC treasury cash.
The Forecast adapter accepts 1–24 quote or trade steps, YES quotes from 10% through 90%,
and at most five input units per trade. Buy inputs are collateral; sell
inputs are outcome tokens. Amounts are integer atoms with six decimals.
`minimum_output_atoms` bounds what the trade must return. Quote-only steps
use `action: "observe"` and zero for both amount fields; no trade is invented. An unsupported
venue, mint, payout model or policy is refused before execution.

```sh
mtx prediction check predictions/example.json
mtx prediction run predictions/example.json --out prediction-runs/example.json
mtx scenario play predictions/example.json --prediction-scenario \
  --out prediction-runs/viewer.json
```

Output files are never overwritten. Each run keeps its frozen `.scenario.json`
input beside the measured result, and a bounded `.error.log` if execution
fails. Rejection does not relax a mandate or fall back to fabricated frames.

A run needs nothing beyond `mtx`: it starts two surfnets inside the process
through the Surfpool SDK at the revision MTX pins, loads the fixture MTX
carries (`crates/grader/fixtures/forecast/`), and takes a few seconds. There
is no Surfpool build, no Python and no fixed port. Each surfnet binds its RPC,
websocket and TPU-QUIC servers on ephemeral loopback ports, so runs started
at the same time, by Studio and a coding agent say, never collide. The SDK
has no switch to leave TPU off; an ephemeral port is the next best thing.
`mtx prediction run` shows each stage on a terminal (surfnets ready, step
N/M, resolved and settled); Studio shows the same stages under Run
prediction and logs them to the browser console as `[mtx studio] prediction …`.

A live Jupiter router, arbitrary issuer rounds, prediction WASM strategies,
production mandate enforcement, fees and valuation-based policies remain
outside this adapter. A future venue supplies its own validation and executor;
the common scenario/replay schemas, mandate auditor and widget remain shared.
