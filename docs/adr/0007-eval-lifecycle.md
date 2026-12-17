# ADR 0007: Evaluation lifecycle

Status: accepted · Living design
Updated: 2026-12-05

## Scope and decision

An evaluation measures a saved strategy artifact under a defined experiment.
It is separate from strategy authoring, worker orchestration and publication.
We preserve identity and evidence through the whole evaluation so retries and
optimizations cannot silently change what was measured.

## Prepare the task

A task supplies instructions, practice data, mandate, snapshot, family,
reference and informed strategies, verifier and pinned images. Authoring checks
are grouped as definition, implementation, evaluation and publication.
Some are executable checks; others remain manual reviews. Their display order
is not a complete evidence dependency engine. The proposed improvement lives in
[RFD 0004](../rfd/0004-task-evidence-lifecycle.md).

The [methodology](0006-benchmark-methodology.md) defines the statistical target
and scoring rules. Task gates establish baseline strength, permitted information
and exploit controls before model comparisons are interpreted.

## Produce and freeze the candidate

The isolated coding agent works within its task and time/resource budget. Capture
its trajectory, usage, terminal status and submitted artifact independently.
An agent failure can still leave a valid strategy. Conversely, a clean agent exit
does not prove compilation, grading success or complete billing coverage.
The verifier evaluates the saved artifact, not a regenerated model response.

## Draw and execute sessions

Verification alone receives the private batch seed. Candidate and anchors use
matching draws. The reduced agent image does not gain hidden-generation authority
because a practice command exists in the host CLI.

Each admitted session has its own simulation state and deterministic identity.
CPU-heavy session futures run on bounded Tokio blocking workers; increasing async
concurrency alone would serialize CPU work. Admission respects memory, jobs and
user limits. Output ordering and key derivation must not depend on completion
order. Cancellation joins owned work with a deadline.

## Reuse evidence and resume

Component anchor reuse requires compatible input/execution identity plus complete
reports, trajectories and logs. Component session checkpoints publish completed
records atomically in private persistent storage. Check identity and evidence
before accepting a record; reject corruption and competing writers.

Native process sessions run fresh because a bot directory cannot identify all
external executable dependencies. Restoring a result is also refused where it
would skip observer or external turn-host effects. A checkpoint does not suspend
an active simulation or model call. Work since the last completed boundary can
still be lost after a forced interruption.

## Finish, recover and hand off

Keep submission status, verifier status, raw session evidence, score eligibility
and usage coverage distinct. Failed headline requirements produce no fabricated
score. Diagnostics may retain explicitly unscored evidence. Recovery regrades a
saved artifact without new model inference; it must preserve task and draw
identity and record the grader/resource provenance.

A completed evaluation hands immutable measured artifacts to
[benchmark automation](0008-benchmark-automation.md). Publication acceptance is
a later state. Merely finding a result file or a registry package is insufficient.

## Implementation map

Read [`grade.rs`](../../crates/grader/src/grade.rs),
[`session_checkpoint.rs`](../../crates/grader/src/session_checkpoint.rs),
[`authoring.rs`](../../crates/cli/src/authoring.rs), the
[harness](../../bench/harness/README.md) and
[benchmark contracts](../../specs/contracts/benchmark.md).
Task-specific verifier scripts in [`bench/tasks`](../../bench/tasks) define
actual draw counts and execution configuration.

## Verification

Test cold versus warm caches, identity changes, missing trajectory files,
interrupted checkpoint writes, cancellation, deterministic reports under
parallel completion, and recovery from a saved artifact. Compare scores and full
session evidence before/after optimizations, excluding only elapsed-time fields.
Run the task's anchors and probes as well as grader unit tests. Anchor digests
are played on Linux (`mtx task sync --anchors`); fingerprints are file hashes
and sync anywhere. A local unit suite does not establish
worker resource readiness; that belongs to the automation canary.

## Trade-offs and evolution

Evidence-preserving caches cost storage and must stay inaccessible to evaluated
agents. Native evaluation has fewer safe reuse opportunities. Changes to task
readiness, session recovery or artifact identity belong here; scheduler deployment
and registry repair belong in the automation theme.

## Atomic task authoring

The shared CLI/MCP scaffolder accepts `arbitrage` as a base, copying
`backrun-sol-usdc` and preserving component anchors. Its generator, snapshot
and venue assumptions remain inherited until replaced; its informed anchor is
a marked placeholder. This creates no PMM adapter or published benchmark task.
The [public authoring checklist](../../specs/guides/bots/adding-a-task.md)
connects the commands to the existing task-design and teaching skills. The
[PMM profile](../../specs/venues/propamm.md) records the first family's execution
gaps. Verify this base with the authoring scaffold tests and the site build.
