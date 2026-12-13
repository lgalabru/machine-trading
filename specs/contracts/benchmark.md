# Benchmark contracts

## Task authoring checks

`authoring::TaskStep` groups checks by purpose:

- `Definition(DefinitionStep)`: thesis/design, instrument/mandate, teaching guides.
- `Implementation(ImplementationStep)`: family, reference, informed strategy,
  image anchors and practice scenarios.
- `Evaluation(EvaluationStep)`: scoring, probes, ladder, agent trials and execution parity.
- `Publication(PublicationStep)`: agent instructions, README, registry and packaging.

`guide_for(TaskStep)` is exhaustive. The CLI accepts dotted names such as
`mtx task guide implementation.reference-strategy`. CLI help enumerates them.
MCP `get_step_guide` accepts `{"step":{"phase":"implementation","step":"reference-strategy"}}`.
Status `id` fields use the same phase/step object; gate IDs use dotted names.
Unknown steps and phase/step mismatches are rejected. These replace the old
flat names; `anchor`, `anchors`, `verify` and `deployment` are not aliases.
MCP `next.guide` supplies the tool name and typed arguments; `next` is null
when no unfinished check remains.

`StepState` remains `Done`, `Todo` or `Manual`, serialized in lowercase.
Status is ordered by phase and step. `next` selects the first `Todo`, then the
first `Manual`. Definition coverage, ladder, agent trials and execution parity
remain manual reviews. The old combined verification review is split so each
evidence obligation is visible. Ordering is presentation, not a prerequisite
engine. Deployment evidence belongs to the separate operating lifecycle.

Gate reports retain manual reviews as `not_run`. `GateVerdict` is `passed`,
`failed` or `incomplete`. Any failure wins; otherwise empty reports, unrun checks
and inconclusive checks are incomplete. Warnings are disclosed exceptions.
The CLI exits nonzero on failures so exploratory runs remain useful. A zero
exit status is not publication approval: publication requires `passed` plus
its evidence reviews.

These are authoring checks, not verified task maturity. Manual decisions are
not persisted, and file presence cannot mark them done. Deployment review does
not authorize spending. The future evidence contract is proposed in
[RFD 0004](../../docs/rfd/0004-task-evidence-lifecycle.md).


## Scoring

There is one scorer, `mtx_grader::scoring`. `ScoringPlan::Headline` requires
informed anchors in every session. `ScoringPlan::Diagnostic(Ceiling)` permits
analysis ceilings. Both use the same formula. A headline cannot carry an
alternate ceiling. `Params::headline()` constructs the benchmark defaults.

`mtx grade --evidence-only` collects unscored execution evidence and refuses
scoring flags or a reward-file destination. Anchor digests and infrastructure
smokes use it; it cannot produce publication scores.

`mtx grade` defaults to `--scoring headline`. Diagnostic runs use
`--scoring diagnostic`. Reports expose `scoring`; `reward` is absent before scoring completes.
Numeric rewards use `score`
and `score_*`. A failed headline writes no grade report or reward. A failed diagnostic may
retain session evidence with `scoring_refused` and no score fields. Old report
formats are refused by rescoring with an explicit migration error. The
scoring-spec hash identifies the formula and parameters; it is not a selector
for an older implementation. See [migration](../reference/scoring-migration.md).


## Submission and report states

`SendState::Submitted(signature)` means submission was accepted but execution
has not been observed. Only a successful receipt produces `Landed(signature)`.
A missing receipt retains the submitted signature. The transaction pool tracks
that signature until landing, failure or expiry. Older WASM interfaces receive
`delayed` for submitted transactions because they cannot carry pending signatures or off-chain RFQ responses. RFQ acceptance is
`SendState::Responded(request_id)`, never a fabricated transaction receipt.

`SendRecordState` and `TapeAction` replace report strings. Their existing
lowercase JSON values are preserved. Deserialization rejects unknown values.


## Managed benchmark lifecycle

| Command | Contract |
| --- | --- |
| `just bench ...` | Default for new batches. Save a bounded trial plan before admitting work. |
| `just bench-drain BATCH` | Persist a drain request and return immediately. Active trials continue. |
| `just bench-status BATCH` | Report job states, active names, pending counts and whether each runner still holds its lock. |
| `just bench-resume BATCH` | Require a completed managed shutdown, restore the original seed and proxy endpoint, and run only pending trials. |

The job controller uses `running`, `draining`, `drained`, `complete` and
`failed` states. Its direct CLI exits with code 75 after a successful drain;
the batch recipes treat this as a resumable stop. A job is `drained` only when
no admitted trial remains. Terminal failed attempts remain completed records;
resume never silently retries them.

`.mtx-plan.json` format 1 contains the original Harbor trial configurations.
`.mtx-state.json` contains lifecycle state and counts, and `.mtx-drain` is the
durable admission stop. `.mtx-lock` provides same-worker exclusion. Batch
resume also holds `.mtx-batch-lock` and requires `.mtx-stopped`, which the
launcher writes after all child jobs exit and its proxy is stopped. Controllers
do not persist process environments or proxy secrets. Plan compatibility and complete
trial records are checked before Harbor's resume initialization can remove
anything. The original Harbor configuration and lock checks remain enabled.


## Artifact recovery verifier

`recovery_verifier:RecoveryVerifier` requires `grader_path`, `grader_sha256`,
`grader_revision`, `workers` and `execution_timeout_sec`. It accepts 1–16 workers
and an execution budget between the published task budget and 24 hours. The
caller must allocate exactly that many container CPUs and at least 2 GiB per
worker plus 4 GiB overhead. The adapter refuses agent environments and scripts
without exactly one `--jobs 4` and one `--anchor-jobs 4`. Only those two values
change. Recovery does not change the draw, session count, strategy or scoring.


### Grading recovery controls

- `CachedVerifier.execution_timeout_sec`: explicit inner execution budget,
  at least the task budget and at most 24 hours. `memory_mb` accepts 12–256 GiB;
  resizing never lowers an existing allocation.
- `RecoveryVerifier.anchors_directory`: optional validated private anchor cache.
  The grader independently rejects mismatched executable, snapshot, draw, seed,
  rules or anchor components. Reuse restores complete anchor trajectory evidence.
- `verifier/grading-state.json`: independent `running`, `complete`, `timed_out`,
  `interrupted` or `failed` state, execution budget, timestamp and exception type.
  An earlier agent error cannot overwrite this record.
- Managed jobs reject contradictory verifier deadlines before starting a trial.
  The outer deadline covers execution, the configured queue wait, and 600 seconds
  cleanup. Cached verifiers default to a 600-second queue limit, at most one hour.

### Private session checkpoints

- `MTX_SESSION_CHECKPOINT_DIR`: private persistent directory, mode `0700`.
  Contains sensitive verifier state and must never be mounted in an agent or
  uploaded with benchmark results. Only isolated component sessions are resumed.
  The caller retains the same directory across process restarts. Changed inputs
  select a different identity; corrupt completed records are an error.

