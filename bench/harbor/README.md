# Harbor leaderboard

`bench/release.toml` explicitly selects the leaderboard definition of the
current release, as `leaderboard-0.18.json` for `machine-trading-0.18`.
`leaderboard-0.17.json` defines `machine-trading-0.17`, the completed 0.17.0
run. Documentation package `0.17.1` is not a new run.
For future releases, prepare the definition and publication plan before upload.
A shortened trajectory smoke is never a leaderboard submission.

Publish the dataset before launching the full jobs. Run against
`solana-foundation/machine-trading@<version>`, with the same hidden draw on
all participating workers. Verify publication with `python3 -I bench/check_release.py
--published`. After publication, associate only its returned immutable digest:

```sh
harbor hub leaderboard update \
  solana-foundation/machine-trading/machine-trading-<release> --ref sha256:<published-digest>
```

Finalize trajectories and costs with `bench/harness/finish_trials.py`
before uploading. Require a clean `bench/harness/models.py scan` of each
batch. Upload each completed Harbor job, not its enclosing batch:

```sh
harbor upload <job-directory> --public --org solana-foundation
```

Generate task scores with `bench/report.py --json <summary-path>`.
Use its recorded task scores, which clamp the mean raw score across
attempts. The overall score is the equal mean of all seven task scores,
as in the benchmark viewer. Do not use Harbor's mean of individual
trial rewards as a substitute.

Before creating each model's row, verify five graded attempts per task,
matching task fingerprints and scoring hashes, a common hidden draw,
and a trajectory for every attempt. Record every uploaded backing trial
ID in `trial_ids`. Count all attempts in `trials` and in the cost total,
including void attempts. If any cost is missing, omit `total_cost_usd`
and report the number in `unpriced_trials`; never publish a partial total.

Create rows with `harbor hub leaderboard row create
solana-foundation/machine-trading/machine-trading-<release> --config <rows.json>`.
Each row holds `metadata`, `metrics`, `status: "display"`, and `trial_ids`.
The definition specifies the required metadata and metrics. Keep model
names and harness versions explicit, link the uploaded jobs in
`metadata.jobs`, and record the benchmark source commit in `metadata.commit`.

Read the leaderboard back with `harbor hub leaderboard show
solana-foundation/machine-trading/machine-trading-<release> --json` and compare
every row to the local summary before declaring publication complete.
Remove "Results pending." from the description when full results exist.

After uploading, run the [publication acceptance workflow](../../specs/reference/development.md#accept-a-benchmark-publication). A successful Harbor upload alone does not verify the other registries or live explorer.
