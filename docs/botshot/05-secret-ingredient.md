# Secret Ingredient: live strategy design before hidden evaluation

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

The original runs training live, displays validation scores, then trades frozen
models. This aligns most closely with the pending RFD 0012 strategy-design proposal:
models design strategies using bounded experiments, with exploration, selection
and final evaluation separated. That RFD is a research proposal. Existing bot
creation, practice, packaging and hidden grading supply the baseline tools.

## Recommended revision

Make the first event a strategy-building challenge. Teams may write code, tune
parameters or train a small embedded model. The required final artifact is a
Wasm bot, so the event measures the strategy produced rather than prescribing
GPU training. Give each team 40 minutes of development and reserve 20 minutes
for the final show, subject to an actual grading-throughput rehearsal.

The live leaderboard uses declared development scenarios only. A score revealed
every minute becomes training feedback, even if the underlying cases are hidden.
Do not call that stream the final holdout. Freeze the final artifact before
generating or revealing any final results. Use a separate optional selection
set with a strict query cap and no subsequent artifact revision.

## Missing reusable mtx work

Add a bounded experiment interface binding artifact digest, scenario-set digest,
resource profile and result digest. Reuse existing CLI commands where possible.
Expose queued, running, completed, failed and cancelled states plus measured
compute. Cap each team at two concurrent experiments and 40 completed development
evaluations for the initial rehearsal. Interrupted work cannot count as a valid
final artifact.

Add an atomic submission freeze: validate a component, hash it, record the
manifest, and keep the last accepted artifact. The deadline freezes that accepted
version, not whatever a build directory contains at the buzzer. A later upload
cannot replace it. Preserve compiler and dependency provenance for source builds.

Add paired candidate reports and a final evaluation manifest that cannot refer
to development-only cases. Task-generation secrets and grader internals remain
outside team containers. Any training export uses only permitted development
observations and actions. Preserve baseline and anchor qualifications rather
than calling the reference bot the maximum possible score.

## Application responsibilities

Bot Shot owns development containers, identical compute grants, model or GPU
access, clocks, workspace reset and the broadcast. On-chain hash publication is
an optional receipt after freeze, not the artifact storage mechanism. A pit stop
belongs in a later format: once a model learns from a live round, subsequent
rounds are adaptation evaluation rather than untouched final evaluation.

## Acceptance and open questions

Test upload at the deadline, incomplete builds, cancelled experiments, duplicate
submissions and loss of the coordinator after freeze. Verify that final scenarios
cannot be read through logs, tools or cached files. Regrade the frozen component
and compare economic outputs. Charge failed experiments to the published compute
budget so deliberate failures cannot buy extra search.

## Risks and next experiment

GPU training may consume most of the event without producing a valid bot. Start
with existing coding harnesses and skills, as RFD 0012 proposes. Run a four-team
rehearsal and measure candidate count, validity rate and final runtime before
building custom training orchestration or promising minute-by-minute updates.
