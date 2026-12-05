# Jupiter Forecast integration research

Issuer and local venue trading replays are proven with synthetic quotes.
The scored benchmark task and grader are not implemented yet.

The canonical fixture and lifecycle test live in
[Surfpool PR #999](https://github.com/solana-foundation/surfpool/pull/999).
MTX pins all three Surfpool crates to the same full revision in `Cargo.toml`.
This directory keeps the integration runner and read-only venue probes, not
another copy of the issuer instructions or binary fixtures.

## Run the pinned protocol replays

Supply a clean Surfpool checkout at the exact revision in MTX's `Cargo.toml`:

```sh
uv run ops/research/jupiter-forecast/replay.py \
  --surfpool-source /path/to/surfpool-checkout \
  --output /tmp/forecast-results.json
python3 -m unittest discover -s ops/research/jupiter-forecast -v
```

The runner rejects a different revision or modified tracked files, builds the
CLI with `--locked`, then invokes the upstream replay. It uses MTX's `target`
directory by default; `--target-dir` selects another build cache. Rust, Git
and `uv` are required. Python must be 3.11 or newer. Build and dependency
installation can use the network; all protocol execution is offline.

The four lifecycles create a synthetic market, mint paired YES/NO tokens,
verify authentic historical Chainlink reports, resolve and redeem. Two
controls resolve NO; two opening-price shocks resolve YES using the same
closing report. Each variant must reproduce balances, supplies and receipts.
The upstream test registers actual scenario overrides over RPC and checks
rejection paths, including invalid report signatures and shifted windows.

Acquisition in the four issuer runs uses collateral-backed pair issuance.
The two venue runs below execute swaps. Neither establishes automatic holder
settlement, arbitrary synthetic signed reports or venue liquidity. Changing
the stored expiry alone was not shown to prevent pair issuance; resolution
closes issuance. See the upstream README for exact layout preconditions.

The `Forecast integration` GitHub workflow checks the revision guards and
replays the same source when the dependency pin or these tools change. Its
result artifact is protocol execution evidence, not a publishable benchmark result.

Two additional trading lifecycles create a market in the actual prediction
venue, use synthetic 50-cent quotes, buy YES, sell half, buy NO, resolve,
redeem and settle. They also test minimum-output, stale-quote and
empty-liquidity rejection. Receipts and balances must match across fresh runs.
The shared upstream fixture includes the venue binaries and provenance.

## Probe live trading evidence

```sh
python3 ops/research/jupiter-forecast/venue_probe.py \
  --output /tmp/forecast-venue-evidence.json
```

Set `FORECAST_RPC_URL` to a caller-supplied read RPC if the public endpoint
limits requests. Neither the URL nor credentials are included in reports.
This samples at most two live rounds and four unsigned buy quotes, reads
mint supply, and scans at most 2,048 BisonFi program accounts for the exact
outcome mints in recognized v3 layouts. It also scans at most 4,096 dedicated
prediction-venue accounts and matches their issuer-market keys. Responses are
bounded to 2 MiB and
requests time out after 20 seconds. It never signs or submits transactions.

A positive quote is not a fill. No pool match excludes only these mints in
this BisonFi program at the recorded slot. It says nothing about other rounds
or other venues. The report always keeps `benchmark_ready: false`.

`probe.py` also samples six issuer transactions and optionally checks local
account hydration through a loopback RPC. That older probe's `unproven` list
is its own scope, not a claim about the separate canonical replay.

## Remaining trading acceptance gate

Historical swap identification, a frozen venue fixture, buy/sell, verified
resolution, redemption and venue settlement now pass offline. Two fresh runs
agree, including minimum-output, stale-quote and empty-liquidity rejection.
Quotes are explicit synthetic inputs. The publisher quote-update path and live
API routing remain unproven.

Next add reusable venue quote controls, the benchmark task, reference strategy
and grader, then run an agent trial through publication.

A synthetic pool in an unrelated venue cannot stand in for evidence of the
production route. The latest bounded observations are in
[RESEARCH.md](../../../docs/RESEARCH.md#jupiter-forecast-feasibility-2026-12-04).

### Studio and scenario inspection

After building the exact pinned binary with `replay.py`, export measured
frames with `record.py --surfpool-source PATH --surfpool BINARY --output
forecast.prediction.json`. The recorder executes the canonical venue
lifecycle twice, requires identical observations, and never sends to a
non-loopback RPC. Use that file in Studio's Execution/Prediction tab or
`mtx scenario play forecast.prediction.json --prediction-replay`.

This is recorded inspection, not live authorization. The public sample in
`crates/core/src/prediction/fixtures/forecast.json` is generated from the
synthetic fixture. See the [venue profile](../../../specs/venues/jupiter-forecast.md)
and [Socratic guide](../../../specs/guides/positions/prediction.md).

### Authored scenarios

`mtx prediction check PLAN` validates an executable plan.
`mtx prediction run PLAN --out RESULT` freezes that plan, prepares the pinned
toolchain, simulates and admits each trade through MTX, confirms its balances,
and repeats the experiment before writing the result. Studio's prediction
composer instructions and Run prediction button use this path.

Quote-only plans use `observe` with both amount fields zero. The common
scenario model is venue-independent; native adapter dispatch owns Forecast's
fixture identity, transfer/quote limits and executor selection.

Run admission unit tests with:

```sh
uv run --with solders==0.29.0 python -m unittest discover \
  -s ops/research/jupiter-forecast -v
python3 ops/research/jupiter-forecast/verify_execution.py \
  --mtx /path/to/mtx --surfpool-source /path/to/pinned-surfpool \
  --surfpool /path/to/surfpool
```

The integration verifier checks both winners, all four trade actions, a
quote-only path and three refusal cases. CI builds both binaries, runs this
suite, and retains the canonical fixture-drift check.
