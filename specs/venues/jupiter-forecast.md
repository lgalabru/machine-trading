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
[research notes](../../docs/RESEARCH.md).
