# ADR 0008: Benchmark automation

Status: accepted · Living design
Updated: 2026-12-17

## Scope and decision

Automation turns a declared experiment into a reproducible worker run and a
verified public release. It must catch infrastructure faults before paid work,
preserve completed model work, and verify the public destination after uploads.
A successful shell command is not an end-to-end acceptance criterion.

## Plan and identify the run

Freeze source, task/image identities, harness/model configuration, resources,
attempt counts and private evaluation seed. A version plan names source release,
benchmark label, documentation packages and explicit leaderboard files.
Semantic tags are independent of registry revision counters.

Benchmark and source versions match. Release 0.17.0 was first published as
`17.0.0` by mistake and was renamed on 2026-12-11. Its Harbor revision keeps
`17.0.0` as a second tag, and the review page sends `#/@17.0.0/` addresses to
`#/@0.17.0/`. Documentation package `0.17.1` describes the 0.17.0 run. A documentation-only package
must not relabel existing measured runs or imply that another evaluation occurred.

## Admit workers before model calls

Provider reachability is only one preflight. Production canaries exercise actual
adapter installation, pinned images, oracle grading and checkpoint replay, with
receipts bound to source and effective capacity. Changed source, images or
resource settings invalidate readiness.

The 0.18 production profile requests 64 GiB and eight CPUs per verifier, and
16 GiB per agent sandbox. Requested resources are not proof of effective container
limits: the worker canary must check them. Pinned public Hermes source is cached
once per worker under bounded locking, transferred to fresh trials and verified
inside them. Credentials and trial/session state never enter that source cache.

## Start, observe, drain and resume

GitHub remote control uses a restricted SSH dispatcher rather than a general
shell. Work runs on admitted benchmark workers. Agent and grading concurrency
have separate limits; a Harbor trial includes verification as well as model work.
The [evaluation lifecycle](0007-eval-lifecycle.md) owns CPU workers and safe reuse.

A drain stops admitting new trials and lets already-admitted trials finish,
including grading and artifact collection. Resume retains the exact plan, private
seed and endpoint, validates saved records and uses job locks. Incomplete records
require explicit recovery before a generic resume can discard or overwrite them.
A source change does not retrofit a running process. A forced kill is not a
transparent pause, and drain can take as long as the slowest admitted trial.

## Run a release: guinea pig, then the lineup across machines

A release benches the lineup in `bench/release.toml` (`models`), so who runs
is reviewed with the release rather than typed into a dispatch. One model,
the guinea pig, runs first and alone, so a broken task, grader or harness
costs one model's run instead of the whole lineup's. The rest runs only
after its report has been read and the next deployment approved. Its trials
join the release instead of being thrown away, which is only valid if every
trial grades on one hidden set: each share runs on the guinea pig's secret,
commit, dataset version, attempts and time, and the merge refuses parts that
disagree.

The lineup is split across several machines because one machine's agent and
grading headroom can't hold it (the preflight refuses agents beyond a
quarter of the host's cores and memory). Each machine trusts only GitHub's
dispatcher keys; no machine holds a key to another. The secret therefore
crosses machines through a pipe on the GitHub runner, and the shares' jobs
come back the same way, as a tar the receiver checks member by member. The
secret is never written on the runner, and a share's archive doesn't
contain it, only its SHA-256. The cost is that a GitHub-hosted runner sees
the secret in memory, and the gathered jobs move through the runner's
bandwidth. Direct machine-to-machine keys would avoid both, but every
machine would then trust every other one.

Jobs are named after their model (`model-<name>`) rather than their place
in the list, so shares from different machines can't collide when gathered.
The merged `batch.json` lists every model, and each part's own plan and
scheduling are kept under `parts`. GitHub's six-hour job limit applies to
the wait between steps: a timed-out wait is re-run, and the batches keep
running. The flow and its secrets are documented in the
[runbook](../../specs/reference/development.md#automation), the split and
merge in [`shards.py`](../../ops/bench/shards.py), and the release path is
tested on fake batches in
[`test_dispatch.sh`](../../ops/bench/test_dispatch.sh).

## Preserve trajectories and costs

Collect model output, tool trajectories, submitted artifacts, usage and verifier
evidence as separate durable artifacts. Recover saved strategies without calling
the model again. Missing usage is unknown coverage, not a zero bill. Keep partially
priced totals distinguishable from complete costs. Infrastructure costs are not
model API costs. Provider capacity failure and a graded strategy can coexist.

## Publish and read back

Accept a release only after all five stages are verified from their destinations:
immutable source, Harbor, Hugging Face, Prime and Pages. Stage receipts allow
restart, but an old receipt never substitutes for fresh remote readback. Validate
task identity, model rows, release labels, leaderboard content and the public
viewer, not only package existence.

Repairs reuse evaluations and preserve immutable measured evidence. Conflicting
packages need a deliberate evidence correction or a new documentation revision.
Prime-imported results do not prove Prime execution parity. Registry cards and
banner paths must be refreshed with their documentation package. Cache immutable
viewer data separately from refreshable HTML; let active Pages deployments finish.

## Implementation and operations

Use the [development runbook](../../specs/reference/development.md#run-review-and-publish-a-bench),
[publication acceptance procedure](../../specs/reference/development.md#accept-a-benchmark-publication),
[`ops/bench`](../../ops/bench), [`ops/publication`](../../ops/publication),
[`verify.py`](../../ops/publication/verify.py), the
[harness](../../bench/harness/README.md) and
[lifecycle contracts](../../specs/contracts/benchmark.md#managed-benchmark-lifecycle).
These own exact commands and wire fields.

## Verification

Run `just check-release`, adapter/orchestration tests and publication tests.
Run a revision-bound canary on every production worker before paid attempts.
Exercise failed installation, wrong effective memory, stale receipts, incomplete
trials, drain/resume, missing usage, missing models and stale public viewer data.
Use public readback as the final acceptance gate. Do not claim success because
only a package upload or the GitHub workflow finished.

## Trade-offs and evolution

Cold canaries cost time; public readback can block acceptance after uploads have
succeeded. Those costs prevent late discovery of lost paid work or stale results.
A release splits its lineup across a fixed list of machines, by model, not
by load; scheduling across arbitrary workers and transparent model-call
checkpointing are not implied by this lifecycle. Add supported orchestration
changes here, with their restart semantics and acceptance evidence.
