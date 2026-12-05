# Design

Machine Trading shares a strategy component and market runtime across research,
benchmark evaluation and experimental live execution. These modes share code,
but their evidence and authority differ.

| Mode | Entry point | What it establishes |
| --- | --- | --- |
| Studio | `mtx studio --bot-path <directory>` | Interactive editing, builds and scenario replay; no hidden benchmark certification |
| Benchmark | `just bench`, Harbor and `mtx grade` | Submitted artifact behavior on evaluator-seeded hidden sessions |
| Live | Embedded runtime, Geyser feed and `mtx live --socket <path>` | Experimental execution under configured mandates, funded setup and durable risk admission |
| Publication | `just publication <version>` | Registry and explorer readback; no new inference or trading |

Start with [Studio](reference/studio.md), [benchmark methodology](reference/methodology.md)
or [live execution](reference/live.md). Exact wire and persistence rules live in
[CONTRACTS](CONTRACTS.md). The [documentation index](README.md) distinguishes
current behavior, decisions, research and proposals. Neither simulation scores
nor imported Prime evaluations establish live profitability or hosted parity.

The principal implementation boundaries are `mtx-core` for contracts and pure
accounting, `mtx-kit` for strategy helpers and venue/chain clients, `mtx-runtime`
for components and live hosting, `mtx-grader` for scenarios and scoring, and
`mtx-cli` for commands, Studio and review. `bench/harness` adapts Harbor and keeps
provider credentials and private verification evidence outside agent sandboxes.
Operator policy, wallet identities and deployment evidence stay outside this repo.

## Studio research loop

Studio resolves a bot crate and task snapshot, seeds editable practice scenarios,
and serves its editor and WebSocket control API. Builds compile the strategy;
launch starts an isolated simulation session with pause, step, restart and replay.
The composer can invoke an installed coding agent against the workspace. It is
not the benchmark's isolated agent environment or the live control socket.

Loopback is the default. Off-loopback access requires the generated bearer token;
this is an editor with local file and agent access, not a public hosted service.
See [Studio operations](reference/studio.md) and the implementation in
[`studio.rs`](../crates/cli/src/studio.rs).

## Release identity

`bench/release.toml` pins the CLI/task/image release and independent build tools.
`just check-release` checks those copies and the explicitly named leaderboard
schema. Library crate versions describe Rust APIs, not benchmark results.
Harbor's numeric revision is registry provenance, not our semantic version.
Publication resolves the explicit tag and verifies every immutable task digest.

The current source release remains `17.0.0`; its corrected public benchmark
label is `0.17.0`. Archives and task images retain their original identities.
The `0.17.1` registry documentation patch does not represent another run.
`bench/publications/0.17.0.json` records all destination versions. New releases
use the same benchmark and source version, starting with `0.18.0`. See
[publication acceptance](#benchmark-publication-acceptance) and
[ADR 0033](adr/0033-separate-release-tags-from-registry-revisions.md).

## Task authoring

CLI and MCP share `TaskStep`, its four purpose-specific sub-enums, states
and exhaustive guide text in
`crates/cli/src/authoring.rs`. File checks and manual reviews remain distinct.
Instrument/mandate support, teaching guides, ladder evaluation, agent trials and
execution parity are explicit reviews that cannot pass merely because a file
exists. Deployment evidence belongs to the separate operating lifecycle. The
[process reference](../skills/trading-task-design/references/task-process.md)
defines the deliverables. [RFD 0013](rfd/0013-task-evidence-lifecycle.md)
proposes separate task maturity, operating evidence and freshness dimensions;
no maturity badge or evidence verifier is implemented yet.

Repository skills live in `skills/`. `.claude/skills` is a relative symlink
to that directory, so Claude discovers the same files without separate copies.
Edit and add skills at the canonical root path.

## Benchmark release and publication

The release workflow builds runtime, development and agent images for amd64 and
arm64. Publication pins task images by digest and publishes the Harbor dataset.
A benchmark consumes a released dataset. Agents develop their artifacts in an
environment separate from hidden verification. The evaluator supplies the hidden
seed; it is excluded from agent inputs and published artifacts.

```mermaid
flowchart LR
    A[Release tag] --> B[Build and pin images]
    B --> C[Publish Harbor dataset]
    C --> D[Run benchmark trials]
    D --> E[Verify submitted artifacts]
    E --> F[Publish results to Hugging Face]
    F --> G[Merge result manifest and rebuild explorer]
```

Release and benchmark publication have approval gates. A constrained SSH
dispatcher runs benchmark jobs; API keys stay outside the agent environment.
[ADR 0002](adr/0002-bench-machine-over-ssh.md) records the dispatcher decision.
[Development](reference/development.md#automation) owns the commands, environment setup
and operational instructions. The executable definitions are
[release.yml](../.github/workflows/release.yml),
[bench.yml](../.github/workflows/bench.yml) and
[the dispatcher](../ops/bench/bench-dispatch).

## Production benchmark worker admission

For releases starting with `0.18.0`, batches containing Hermes models select
`WorkerEnvironment` for Docker and
`CachedVerifier` for both original and artifact-only grading. The worker profile
requests eight CPUs and 64 GiB per verifier. Admission reserves one quarter of
host CPU and RAM for agents and host services, checks cgroup limits, and rejects
oversubscription. A shared bounded permit is acquired before verifier startup.
Agent sandboxes receive 16 GiB, up from the 17.0.0 image
limit of 6 GiB, and retain their published CPU count. They receive no private
checkpoint mount. A pool refuses conflicting profiles instead of changing live
limits. Execution, resource-queue and environment-startup budgets are separate.

`WorkerEnvironment` mounts a private persistent checkpoint directory only in
verifiers. Regrades name the original attempt's checkpoint namespace. Component
checkpoint keys validate every scoring input; native anchors still run fresh.
Checkpoint files are outside public trial artifacts and are never uploaded.

`just bench-canary <private-output>` installs the real pinned Hermes adapter,
runs an oracle attempt on every task, and regrades those saved artifacts. It
requires identical scores and unchanged completed checkpoint records. It makes
no inference calls. Proxy and lifecycle failure tests run in the same installed
Harbor interpreter. The receipt names the exact commit, images and worker profile.
A canary is never an eligible public benchmark result.

Before paid attempts, `preflight.py` checks Docker, Compose, Buildx, local pinned
images, installed Rust and Harbor, published task digests, selected model routes,
agent headroom and Harbor/Hugging Face credentials. It requires a matching canary
receipt no older than seven days. This expiry gates new admission, not an active
run's continuation. The receipt is retained beside the batch plan. A canary for
unreleased `0.18.0` images has not been run merely because these helpers pass unit
tests. The real receipt is a required release acceptance artifact.

## Experimental Forecast integration

MTX pins the Surfpool SDK, core and types to one exact revision. Forecast's
issuer replay is maintained upstream; `ops/research/jupiter-forecast/replay.py`
checks the source revision, builds it and invokes the canonical offline suite.
The Forecast integration workflow repeats that proof when the pin changes.

This is issuer validation, not a registered benchmark task. The trading gate
still requires a reproduced venue swap, settlement, reference strategy and
agent-to-publication trial. Read-only probes cannot declare benchmark readiness.
See [Forecast research](RESEARCH.md#jupiter-forecast-feasibility-2026-12-04)
for observations and the remaining acceptance gate.

## Benchmark scheduling and baseline reuse

Harbor's total trial limit includes installation, model execution and verification.
`just bench` accepts separate `agents`, `cached` and `grading_slots` arguments.
For example, six total slots and three agent slots let grading overlap model work.
The legacy cached profile and the production worker profile differ in resources.
Neither reduces attempts, hidden sessions or the agent time budget. The
[production profile](#production-benchmark-worker-admission) overrides sandbox
resources before startup for qualifying releases.

With `cached=1`, `mtx_verifier:CachedVerifier` limits grading across jobs on the same
worker using file locks. Operators must use the same cache root and slot limit for
those jobs; conflicting limits are refused. Change the stored `grading-slots`
setting only after all jobs using the cache have stopped. Twenty-four graders at four CPUs reserve 96 logical CPUs; choose a
smaller limit on smaller workers. The legacy cached profile gives each verifier 12 GiB, enough
for four sessions under the grader's conservative memory accounting. Agent
containers retain their task resources. Existing runs can use
`bench/harness/verifier_resources.py BATCH --hours 48` to raise only that batch's
verifier memory without restarting trials. A phase already running keeps the worker
count it chose at startup, so this watcher alone cannot accelerate that phase.
New verifiers need the larger limit before grading begins. Each adjustment is
recorded in the batch.

The grader drives each admitted session on Tokio's blocking thread pool. This
lets CPU work in separate sessions run concurrently while the async runtime
serves RPC and timers. The existing `--jobs`, bot-user and memory limits bound
admission. We create owned inputs only when a worker slot opens. Completion
order does not change scenario order, key derivation or scoring. Early stopping
cancels and joins admitted workers before another grading phase begins. Cleanup
has a two-minute deadline; exceeding it fails the grade. Dropping a grade also
signals cancellation to its workers.

Component anchors can reuse `--anchors-out` results through `--anchors-from`.
A private worker cache keys entries by task configuration, test script and hidden
seed digest. The grader independently verifies its executable, snapshot, drawn
scenarios, seed, anchor components and scoring mode. An incompatible cache fails;
it never silently supplies another baseline. Native-process anchors still run
fresh because their complete execution identity is not supported by this format.
Native anchors in source release `17.0.0` include flash crash, funding carry
and weekend gap.

The first successful grade saves the anchor data and complete reference/informed
trajectories and logs. Later grades restore that evidence into their own results.
A digest manifest detects corrupted or missing evidence. Agent containers never
receive the cache or a mount of its directory. Only the separate verifier receives
anchor data. Cold misses compute independently. Writers lock only while publishing a
validated cache entry; warm readers grade concurrently.
Queue waits have separate bounds and do not consume the original grading deadline.
The outer Harbor timeout includes that waiting allowance.
Per-trial `verifier/cache.json` records reuse and resources without publishing secrets.

Managed jobs finalize each completed Hermes attempt before admitting its
replacement. The finalizer retains the original result and atomically syncs
usage, trajectory and completion records. Missing trajectory evidence drains
admission after already-active work finishes, without rerunning the paid agent.
Job cost aggregates are refreshed from the finalized trial records.

Scheduling overrides apply when a Harbor job starts. An existing job does not
reload its configuration file. We do not interrupt paid model work to apply them.

Artifact-only recovery can select
`pinned_grader_verifier:PinnedGraderVerifier` with explicit `grader_path`,
`grader_sha256` and `grader_revision` arguments. This verifies the executable
before upload and after installation in the separate verifier, then records
both original and replacement hashes in `verifier/grader-override.json`.
Published images and source attempts remain unchanged. Baseline caches are
separated by executable hash. Recovery must establish score and trajectory
parity before selecting a replacement; the adapter verifies identity, not
semantic equivalence. Harbor retains the source agent output and cost record.

The proxy syncs a request intent before forwarding each paid call. It requires
an attempt identity and records completion, HTTP failure or interruption under
the same call ID. Provider request IDs are retained without request bodies or
credentials. A disconnected client does not discard the upstream usage trailer.
An unfinished intent remains an unknown charge. Duplicate and corrupt ledger
records fail validation instead of silently changing cost coverage.

The proxy usage ledger preserves recorded API spend even when some responses
carry no price. Trial metadata records the reported subtotal and priced and
unpriced call counts. A complete trial cost remains absent until every call
is priced. The benchmark viewer shows incomplete model totals as lower bounds
and reports trial coverage. These amounts exclude infrastructure costs.

Artifact recovery can select `recovery_verifier:RecoveryVerifier` with explicit
`workers` and `execution_timeout_sec` limits. This adapter verifies the container
CPU and memory allocation, pins the grader by digest, and changes only the two
session-concurrency arguments in the bundled test script. It runs each grade
independently, without baseline-cache locks. Its execution budget is explicit
and bounded at 24 hours; the normal verifier keeps the published task budget.
An audit records the binary, script hashes, worker count and recovery budget.
Recovery selection checks missing verifier results and trial logs as well as
the top-level exception: an earlier agent error can mask a later grading timeout.

## Bounded verifier execution

The Harbor adapter records grading status separately from agent status. Managed
jobs reject an outer verifier deadline shorter than execution plus cleanup.
Cold baseline-cache misses compute independently. Only publishing a validated
cache entry holds its lock; no grade waits behind another full grade.

## Resumable component grading

`MTX_SESSION_CHECKPOINT_DIR` enables private, durable session checkpoints.
The caller supplies a persistent directory with mode `0700`, outside agent
mounts and published trial artifacts. A completed component session records its
full report, timeline and bot log through an atomic, synced write. A restarted
grade with identical inputs restores that session. Incomplete writes are ignored;
corrupt completed records fail the grade. Native process anchors still run fresh.

Checkpoint identity covers the grader executable, snapshot, component, private
key derivation identity, scoring rules, scenario, session index and latent input.
Observers and external turn hosts are rejected because replaying a stored result
would skip their effects. A namespace lock rejects concurrent writers. Existing
running graders are not retrofitted with checkpoints.

## Benchmark drain and resume

New `just bench` runs use `managed_job.py` around pinned Harbor 0.25.0.
`just bench-drain BATCH` closes admission. Each admitted trial finishes its
agent, verifier, artifact collection and existing retry policy. Waiting
verification remains part of that admitted trial. Nothing is killed to meet a
drain deadline. `just bench-status BATCH` reports active and pending work.

The dispatcher creates at most the configured number of trial tasks. It records
an atomic original trial plan before admission, and checkpoints lifecycle state
separately from Harbor's results. A drained job retains an unset `finished_at`;
we do not publish partial work as a completed job. SIGINT and SIGTERM request
this same drain, including repeated signals. The batch launcher keeps its API
proxy alive until its jobs exit.

`just bench-resume BATCH` runs on the same worker and matching checkout. It
restores the original evaluation seed, proxy address, task configuration and
pending trial names. Fresh proxy credentials are issued only to resumed agents.
Completed trial records, including failures, are retained without rerunning
model work. Existing trajectories and costs are not rewritten or counted again.
The resumed batch is scanned for provider-key leaks before its scan marker is
renewed. Reporting and publication remain separate commands after resume.

An exclusive job lock rejects overlapping runners. Changed plans, incomplete
trial records and missing batch jobs are errors, never a reason to delete
artifacts. Forced kills and machine failures cannot finish active work; resume
refuses such incomplete records for explicit recovery. This is checkpointing
between trials, not inside a model call or simulation session.

The current legacy launchers and standalone recovery scripts do not acquire
these controls retroactively. Drain refuses an unmanaged batch. We leave them
running until an explicit, separately validated migration. Passing `0` for the
final `graceful` recipe argument retains the legacy launcher for operators that
need it.

## Benchmark harness installation

Hermes installation uses a pinned source archive cached once per worker under
an exclusive lock. Each trial receives a fresh copy, verifies its digest and
Git commit, then runs the pinned installer's dependency and configuration
stages. We do not clone GitHub from every trial. The cache contains public
source and the verified installer only, never sessions, credentials or a
previous trial's home.

## Canonical benchmark generation

Scenario fingerprints include a fixed draw of generated scenarios. Floating
point math in that draw can differ across operating systems. We generate and
check canonical fingerprints on Linux, the verifier's platform. `mtx task sync`
refuses changed fingerprints on other hosts before writing any generated file.
Local tests still check the other generated files. Linux CI checks all files.

## One benchmark scorer

The benchmark uses one formula with two purposes. Headline scores require
reference and informed anchors. Diagnostic scores may substitute an analysis
ceiling but cannot certify a task. The type separates those choices before
scoring begins. Session aggregation does not compute a fallback reward.
Reports and rescoring use the same scorer and retain a scoring-spec hash.
See the [contract](CONTRACTS.md#scoring) and [migration](reference/scoring-migration.md).

Submission is separate from execution. The runtime keeps a submitted signature
while awaiting a receipt, and never counts it as landed merely because the
transport accepted it. Gate verdicts similarly separate absent failure from
complete evidence: missing checks produce `incomplete`. Fast ladder checks also report an
inconclusive order when the sample does not establish a reversal at 95%
confidence. Full ladders retain their strict ordering requirement.

## Prime benchmark publication

Harbor remains the task registry and evaluation runner. Prime mirrors its
immutable dataset releases and the public result tables. The release workflow
publishes a Verifiers adapter after Harbor succeeds. The bench publication
acceptance workflow imports missing results after the manifest reaches `main`.
Neither operation runs inference, training or benchmark compute.

`ops/prime/publish.py` binds the Prime package version to the Harbor dataset
digest. Result imports validate task digests, trial counts and mean rewards
against the published release manifest. Samples contain original task prompts,
stable task IDs, rollout numbers, rewards and provenance. Full conversations
and artifacts remain in the existing public result archive and review links.

Each import has a content-derived identity. Retries discover and verify existing
records before enabling public leaderboard visibility. Partial uploads fail
without appending duplicate samples. Workflow concurrency serializes publishers;
local operators must likewise run only one publisher at a time. Existing Prime
versions with a different dataset digest fail instead of being overwritten.
See [publication operations](reference/development.md#prime-publication).

## Public benchmark release labels

The public release 0.17.0 was initially published under `17.0.0`. The viewer
and dataset card display `0.17.0`; existing review URLs, archive addresses and
raw provenance retain `17.0.0`. Relabeling does not rewrite graded evidence.
Dataset cards render recorded `score` values for current score generations and
`skill` ratios for legacy v1 reports. Zero is a valid score, not missing data.

Prime publication accepts a public package version separately from an explicit
source version. It resolves the source in Harbor and verifies the published
wheel's digest against it. Imported evaluation metadata retains both versions;
a relabeled destination has its own idempotency key. Existing imports without
a relabel keep their original keys.

## Registry documentation

Registry pages lead with the GitHub light/dark banner, a shared introduction and
links to the repository and benchmark explorer. `bench/cards/header.md` is the
shared text; Harbor and Prime READMEs carry that introduction, while the results
card includes it at generation time. `bench/cards/results.md` contains the
results-specific introduction. The Prime publisher retains its package README
and appends immutable source provenance instead of replacing the README.

The 0.17.1 Harbor/Prime documentation patch does not create a new benchmark run.
Results remain 0.17.0. Harbor's documentation revision has the same seven task
digests; Prime's package retains the original taskset module and dependencies.

Prime evaluation imports distinguish the benchmark version, immutable source
version and destination package version. A documentation patch can therefore
receive the completed benchmark without relabeling its results. Trial rewards
remain unchanged. Prime's mean trial reward is distinct from the official
`benchmark_score`, which averages recorded task scores after task-level raw
aggregation and clamping. Both are retained, with the per-task scores in metadata.


## Benchmark publication acceptance

A result archive upload is not a completed publication. We commit a version map
in `bench/publications/<public-version>.json` before uploading. It names the
immutable source release, Prime package, Harbor documentation revision and
leaderboard. New benchmark and source versions must match. Only the historical
`17.0.0` archive maps to public `0.17.0`; documentation packages may have a patch
version without changing the measured task digests.

`ops/publication/run.py` reads the pinned result table and verifies Harbor task
pins and scores, the generated Hugging Face card, every Prime model and sample,
and the live Pages data and viewer. The official score remains the mean of
clamped task means. Prime's native mean trial reward is checked separately.
Missing cost data stays missing and must agree with the immutable source.

Each stage writes an atomic receipt. Completion requires all five stages.
Reruns revalidate remote evidence and reuse existing evaluations. Repair mode
refreshes the generated card and imports missing Prime evaluations. It never
starts inference. Missing Harbor publication or conflicting immutable evidence
fails acceptance and needs an explicit corrected publication plan. We do not
silently replace measured evidence or mutate immutable package versions.

The protected `Benchmark publication acceptance` workflow runs after relevant
main changes and successful Specs deployments. Receipts are retained as CI
artifacts. Pages keeps an in-progress deployment alive and caches exported data
by manifest and exporter inputs. UI changes refresh the viewer over that cache
and validate the export before deployment. A first cache miss still rebuilds
historical exports. This pipeline does not implement distributed trial claims
or replace worker-level graceful drain and resume.

See [ADR 0030](adr/0030-verify-publication-through-readback.md).
## Positions and interaction mechanisms

We separate the account's economic state from the endpoint where it acts.
`Holding` represents spot inventory, perpetual positions and lending balances.
`MarketRef` identifies a mandate-authorized endpoint. `MarketKind` distinguishes
an order book's product from an AMM or lending mechanism. `InterfaceKind` names
the component interface profile, which can include reserved unsupported actions.
Strategies choose actions over these objects; market-making is a strategy.

The [concept definitions](../specs/concepts.md) connect positions, markets,
venues and strategies. Site navigation and task-authoring reviews follow those
categories. LP and staking documents remain explicit proposals, not evidence
that execution, valuation or enforcement exists. Existing mandate wire names
stay stable; the [contract](CONTRACTS.md#positions-and-interaction-endpoints)
lists the Rust API changes.

## Risk policy and enforcement

The shared contract lives in `mtx-core`, allowing sidecars to implement private
policy without linking the kit or runtime. `RiskPolicy` supplies judgment;
`RiskEnforcer` supplies deterministic budget admission and reservations.
Private operators choose limits and strategy allocations. Public infrastructure
implements their enforcement, accounting and audit interfaces.

Hosted live strategies share a durable fee authority in `live::risk`. RPC and
TPU clients are wrapped below the desk, covering orders and cancellations.
The runtime verifies the signed message and payer before reserving all three
fee scopes atomically. Strategies cannot bypass the wrapper through raw sends.
Existing mandate planning and observed-position enforcement remain in place.

The initial snapshot is synced and atomically installed once. Subsequent
admissions append bounded, sequenced, checksummed events and sync the log before
transport. Recovery replays the log and validates accounting totals. A separate
lifetime lock serializes writers. Missing logs and torn records refuse recovery.
Any uncertain write stops further admission until recovery. The journal binds
reservations to signatures and message digests and retains unresolved outcomes.
The [contracts](CONTRACTS.md) define limits, commands and recovery semantics.

Shared fee risk does not establish full portfolio valuation. Live pools require
one explicit round-trip or inventory execution profile, funded setup and shared
risk admission; pools without a live profile are shadow-only. [RFD 0009](rfd/0009-shared-execution-risk.md) tracks the
broader engine and [RFD 0008](rfd/0008-live-pool-execution.md) the pool launch gates.
[ADR 0005](adr/0005-shared-fee-admission.md) records this boundary.

## Resource budget

Hosted admission verifies the signed message and consumes a fresh local evidence
snapshot. Background refresh quotes a blockhash and base signature fee, consumes
the shared balance cache and reconciles receipts. It runs at most once per 250 ms per strategy;
reads have deadlines, no refresh work queues up, and stale evidence denies sends.
The supported fee calculation uses checked integer arithmetic. It refuses unknown
fee shapes. [ADR 0007](adr/0007-cache-risk-evidence.md) explains the boundary.

The ledger holds at most 4096 records and 128 configured scopes of each kind.
Its snapshot read is capped at 8 MiB. Admission and settlement never clone the
ledger. Maintained totals are independently checked during recovery. A durable
append still precedes transmission. Measure that sync on the deployment disk;
local arithmetic measurements do not establish end-to-end latency.

Other runtime flows are documented in [the sidecar interface](reference/sidecar.md) and
[the transaction layer](reference/tx-layer.md).

The ignored durable and warmed-admission benchmarks separate storage latency
from full gate latency. Select the ledger filesystem explicitly with `TMPDIR`;
a memory-backed temporary directory does not measure durable storage. Signing,
background refresh and transport are excluded from the warmed-gate measurement.
Deployment evidence belongs to each operator. Durability remains mandatory;
no transaction is released before reservation commit.

## Transaction delivery recovery

Leader tracking and preconnection stay in the pinned Agave TPU client. A hosted
send reserves fee risk once, then retains its identical signed packet in a
bounded delivery controller. Queue acceptance starts observation, not a success
claim. Recovery uses refreshed leaders and an optional RPC fallback. The RPC
route disables its own retransmission queue so our attempt budget controls work.

We stop retransmitting after a processed observation or a negative validity
check, but keep observing until confirmation or the delivery deadline. Transient
RPC errors do not terminate observation. We never re-sign, automatically replace
an expired message or infer non-execution from elapsed wall time. The risk ledger
keeps unresolved reservations. See [delivery contracts](CONTRACTS.md#bounded-tpu-delivery)
and [ADR 0008](adr/0008-bounded-identical-transaction-delivery.md).

At the default eight attempts and fanout two, the upper payload per transaction
is about 20 KiB, excluding transport framing. The 256-controller ceiling retains
at most 308 KiB of wire packets plus decoded transactions and tasks. Status
polling has a worst-case ceiling of 640 requests per second at default cadence;
validity adds at most seven reads per transaction. The lower risk pending limit
also bounds hosted traffic. Network latency dominates recovery; the first TPU
enqueue performs no recovery RPC. Retry handles share storage and do not re-encode.

The hosted risk cache already sources confirmed RPC blockhashes. Direct TPU
clients now do too. Feed receipt time is not chain validity evidence. Richer
blockhash provenance and height metadata remain research work in RFD 0010;
this controller checks the exact signed hash rather than estimating expiry.

## Risk observability

The control status exposes bounded operational counters separately from the
synced fee ledger. The gate records admission outcomes under a short accounting
lock, with no telemetry I/O on submission. The background worker counts failed
evidence refresh or reconciliation cycles. Status derives pending count from the
bounded durable records. Monitoring failure cannot grant admission or release
exposure. Operators retain and analyze these observations in their private
sidecars. Counters identify their authority-open time because restart resets them.

### Agent supervision

We keep model inference outside transaction admission. The public
`risk::decision::DecisionSource` contract produces fixed-size proposals from
operator-defined observations. The operator owns the observation schema, models,
parameter selection and decision artifacts. An operator may replace a naive
source without replacing the execution risk authority.

The deterministic `ProposalGate` binds a proposal to an agent, target, evidence
snapshot, policy revision, monotonic sequence and short validity window.
Permissions are explicit and default to none. Supported actions observe, hold,
cancel or request reduced exposure. They do not change capital limits or resume
trading. A host must authenticate the source independently of its claimed ID,
persist the consumed sequence under its admission lock, and verify the requested
operation through the normal execution controls. The proposal API alone does
not implement an agent service or authorize an emergency fee bypass.

Traits are not a process sandbox. An untrusted decision worker must not receive
wallet keys or writable runtime control access. A trusted broker authenticates
its proposals, records decisions and executes only validated actions. Parameter
or model changes create new policy revisions and invalidate outstanding proposals.

### Fee ledger maintenance

We checkpoint the risk snapshot every 1,024 events, before the bounded WAL fills.
The snapshot carries an absolute applied sequence. We sync and publish it before
atomically replacing the WAL. Recovery accepts an empty replacement or a complete
old prefix, validates framing and checksums, and skips already applied events.
A missing or corrupt log still refuses recovery. Storage failure holds admission.

Background maintenance selects one retained record per refresh. A finalized
receipt plus an invalid recent blockhash in the finalized bank permits retirement.
We transfer the settled fee into cumulative portfolio, wallet and strategy totals.
Unknown outcomes and legacy records without blockhash evidence remain retained.
Retirement releases evidence capacity, never capital or lifetime fee consumption.
Both admission paths reject durable nonce shapes. Maintenance adds no network
call to warmed admission. A checkpoint occasionally adds a bounded snapshot sync.
Old binaries cannot read the extended ledger; rollback requires a compatible
binary, never restoration of an older accounting snapshot after live activity.

### Host exits and risk holds

A runtime creates separate ordinary and host-exit transports over one durable
risk authority. Ordinary orders use the refreshed fee cache. Host exits quote
their exact transaction on the control path and wait at most ten seconds for
fresh shared balance evidence that includes prior settlement. They add no balance
RPC scan and cannot use stale evidence during trading-cache backoff. Only host cancellation and
native reduce-only builders receive the exit capability. Guest orders, including
guest cancellation requests, retain the ordinary guarded transport. Neither a
sheet flag nor an agent proposal can select the host capability.

An optional `exit_reserve` protects fees, native balance and pending capacity in
every scope. Its fee amount covers its reserved slots at the transaction fee
ceiling. Ordinary orders also preserve enough retained-record capacity for exits.
An exit may pass an operator hold, but storage faults, accounting faults, native
balance, total budgets and fee ceilings still apply. An absent reserve refuses
live host exits. The runtime never chooses or funds a reserve for an operator.

Host cancellations wait for confirmation even when normal orders fire and forget.
Flattening uses a venue-enforced reduce-only IOC, bounded slippage and a subsequent
position read. Partial fills and unreadable/nonzero positions report unfinished
exits. A host exit has a 120-second deadline; timeouts retain unknown outcomes.
Automatic flattening requires successful cancellation first. Stopped components
may still have resting orders; a missing execution seat cannot prove cancellation.

The kill switch also holds the shared fee authority before attempting exits, so
an already-running step cannot continue normal admission. This shared hold needs
an explicit risk resume in addition to strategy resume. Control holds are synced
to the state file and parent directory before network exits. Exit failure does not
undo the persisted hold. A live automatic mandate breach also synchronously holds
the shared fee authority before attempting exits. Its lifecycle save still runs
in the background, but restart cannot reopen ordinary admission while that save
is pending. Shadow breaches do not hold live admission. A failed lifecycle write
stays dirty for retry; a failed authority write faults ordinary admission.

### Shared wallet accounting and recovery evidence

Finalized receipts now settle exact wallet and strategy flows in the same WAL
event as network fees. Signature-bound digests make retries idempotent and reject
conflicts. Retired signatures do not remove economic totals. Native movement
before fees remains unclassified until a venue or instruction adapter establishes
whether it is principal, rent, a tip or another cost. Receipt balances retain slot
provenance; conflicting same-slot ordering is explicitly ambiguous.

A single `mtx-balances` thread owns declared wallet balance reads. Strategies
subscribe through a bounded channel and receive coalesced balance changes.
`getMultipleAccounts` batches up to 100 addresses without splitting a wallet
across finalized banks. Native accounts and the union of declared token accounts
are read every 500 milliseconds while subscribed, or every minute when idle.
Both intervals are configurable. Dropping a subscription restores idle polling;
retained declarations keep the Portfolio view useful. No model runs per poll.
Setup and trading consume the same cache, including native fee evidence.
Native fee admission retains its one-second age limit and refuses a bank older
than its latest settled receipt. Settled fees after a cache read are deducted. Changed balances persist; unchanged
balances refresh freshness without another disk write. Missing accounts do not
become invented holdings. This is declared-account coverage, not a complete
wallet scan, venue collateral, liabilities or valuation.

`receipt_rpc_url` optionally separates finalized transaction history from the
low-latency submission endpoint. Receipt errors never release reservations.
Trading evidence retries back off from two seconds to thirty seconds on errors;
failed evidence remains unavailable for admission during backoff.

Fee migrations require an exact ledger sequence, a hold and no pending receipts.
The durable event changes limits without resetting settled costs or signature
identity. External startup configuration must then match. No migration resumes
admission or clears a fault. New settlement events and inventory snapshots require
compatible rollback binaries, never an older accounting snapshot.

Host flattening needs a finalized exit receipt and a later finalized venue view
with no position or orders. We validate the return program, asset, data size and
bank slot. The proof is bounded and per market. A view from an earlier bank and a
submission acknowledgement cannot establish recovery.

## Deployment setup

Setup is a sub-step of an installed strategy. A v0.4.0 mandate can declare
`setup`: the funding mint, cumulative input and native-cost ceilings, protected
native reserve, exact token inventory targets, slippage cap and concrete AMM
venues. Older mandates retain their behavior. Components that parse mandates
must support v0.4.0 before receiving one.

The runtime installs a durable `setup` hold before stepping. `mtx live setup
<name>` advances at most one acquisition or reconciliation on a worker outside
the slot loop. The host compares direct exact-output routes among the supplied
Orca Whirlpool and Raydium CLMM pools. The selected transaction enforces maximum
input and exact output on chain. We support standard SPL token wallet inventory;
venue deposits, token extensions and multi-hop acquisition adapters are outside
this implementation. No shadow deployment acquires assets.

Setup requires an exclusive live wallet within this runtime, with no unrelated
unresolved sends. Existing shadow observers may share it. The same guarded
transport enforces fee authority for setup and trading. Setup does not grant
permission to bypass unsupported live venues or any other risk gate.

`<logs>/<name>.setup.json` retains authority and the pending signature under a
process lock. We sync a reservation before transmission. Restart, removal and
reinstallation do not replenish it. Each submitted attempt conservatively consumes
its maximum token input and quoted native cost, including both possible ATA rents.
Only a finalized receipt clears a submitted pending signature. Unknown outcomes and
receipt-limit violations retain it. Setup never blindly resends or treats a
transport acknowledgement as settlement. A missing established ledger fails
closed. Limits stop after 32 attempts, independent of spend ceilings.

Readiness requires fresh finalized wallet inventory at or after the last setup
receipt. Frozen tokens do not count. Native SOL remains separate from token
inventory and must already cover bootstrap fees and the protected reserve.
`resume` checks readiness again; it cannot override setup. Setup completion
cannot lift an operator, kill, feed or mandate hold. Status exposes the setup
sub-step beside the deployed strategy's existing lifecycle.

The AMM setup adapter counts standard associated token accounts only. Other
owner accounts remain visible in inventory but do not establish spendability
for an AMM seat. Native SOL is never counted as wrapped-token inventory.

Setup wallet exclusivity is checked both when acquisition starts and when an
asynchronously prepared strategy is registered. A second live deployment cannot
enter that wallet while its setup hold remains. Shadow observers do not acquire
assets and do not take this exclusion. This check stays on the control path.

Setup obtains admission evidence synchronously in its background worker. Trading
keeps its warmed evidence cache. A risk hold prevents starting a new acquisition,
but does not prevent reconciliation. A proven pre-send refusal releases the fresh
setup reservation durably while retaining its attempt count. Unknown transport
outcomes retain the reservation. Error text never establishes non-submission.

Pause, kill, component replacement and mandate changes interrupt a setup
worker instead of waiting for its network deadline. The worker retains its
step boundary until it publishes completion. A generation check prevents a
cancelled queued worker from replacing a new mandate's result. Cancellation
retains any durable pending signature for reconciliation and lifts no hold.

## Funded atomic pool round trips

Live pool strategies opt into `PoolsSpec.roundtrip` and deployment setup.
The first profile settles in classic SPL USDC and uses classic WSOL only
as an intermediate asset. A host guard matches both complete instructions
to fresh host-built quotes. It accepts an exact-output purchase followed
by a Raydium exact-input sale of the identical WSOL amount, in one atomic
transaction. Setup creates the accounts. Trading strips account creation
instructions and cannot spend rent implicitly.

The settlement ceiling is checked against finalized associated-account
inventory. A wallet has at most one unresolved transaction across every
strategy sharing it. Durable fee reservations retain this exclusion through
transport errors and restart. Submission count and elapsed-time limits are
journaled with the reservation. Their clock starts at the first admitted
setup or trading transaction. Restarting or replacing a strategy cannot
reset them. Expiry refuses further admission; it does not undo pending work.

Quote validation and inventory admission use cached evidence with no new
RPC on the signing path. Pool quote acquisition remains network-bound.
The first verified wallet snapshot establishes the live mark baseline;
paper capital is never spendable live inventory. Token receipts and native
fee accounting remain separate evidence. A caller-supplied USDC cost allowance
is not an independent SOL/USD price oracle or a promise of net profit.

Older ledgers load with no round-trip runs. After the first such reservation,
rollback requires a reader that understands the new run records. Never erase
the ledger to roll back or renew a run. Public infrastructure supplies the
profile; private operators choose routes, capital, components and run limits.

## Explicit run renewal

Expired round-trip wallets can receive an operator-issued time-window renewal.
The renewal is a distinct durable journal event under the existing authority
lock, with sequence-based concurrency control. Replay validates the same held,
settled and bounded conditions as admission. Renewal never rewrites old receipts
or resets spending and submission counters. Reloading a strategy cannot renew it.
The status API exposes expiration separately from strategy stepping.

This is a control-plane operation: one bounded state validation and durable
append. Trading adds only an optional deadline comparison, with no new RPC,
allocation or model invocation. The shared fee gates remain authoritative.

## Meteora position execution

The kit's `meteora-damm-v2-venue` feature provides pure checked decoding,
quoting and instruction planning; `meteora-damm-v2` adds batched chain reads.
It uses the existing 256-bit arithmetic and has no SDK dependency on Anchor.
Pool trading fees include time and market-cap schedules, dynamic volatility
fees and output/token-B/compounding collection modes. Token-2022 support is
an explicit metadata-only allowlist. Unknown extensions refuse execution.

A host refreshes known pool state with one six-account request, then quotes
locally without network calls. The live cache retains account ownership and
write slots; a Meteora observation requires a bank clock and refuses accounts
from a later slot. Cache observations serve monitoring; executable plans use
batched RPC snapshots. The live inventory profile connects these plans to
shared risk admission and finalized receipt accounting. Existing inventory
requires explicit adoption provenance. Unknown outcomes retain reservations.

Positions, cost basis, entry signatures, wallet identities and exit thresholds
are operator inputs. They do not appear in public examples or protocol tests.
USDC conversion is a separately allowed route leg with its own output floor;
WSOL proceeds are never relabelled USDC. An unavailable exit is retained
inventory and an alert, not zero inventory or a successfully capped loss.

The pure `mtx_core::exit` kernel evaluates caller-supplied profit, loss and
trailing rules against executable net liquidation values. It tracks one pending
intent, completed target quantities, realized proceeds and failed-attempt costs.
Rejected valuations leave state unchanged. The kernel does not persist, sign or
submit. Its host must bind the policy and state to durable receipt accounting
before using its decisions in a live inventory strategy. The inventory profile
does not automatically install this exit policy.

## Inventory-cycle recovery

The [account observer](../ops/observer/README.md) archives bounded finalized
`getMultipleAccounts` snapshots for offline investigation. One request per
configured interval amortizes RPC overhead across the declared accounts. It
records missing accounts and unavailable evidence explicitly. The archive has
a process lock, fixed byte ceiling and per-record synchronization. The observer
has no signing or submission path and never establishes trading readiness.
Raw snapshots are not complete candles or verified external trade volume.

The reusable inventory-cycle kernel separates transaction lifecycle from strategy
signals. It has one pending intent and one held lot, bound to exact transaction
identity. Unknown outcomes retain the pending reservation. Failed attempts retain
buy quota. Finalized sales reduce both quantity and its proportional cost basis;
rounding residue remains with inventory until the final sale.

The runtime's `risk::InventoryCycle` wraps this kernel with the existing durable
snapshot writer and process lock. It writes a complete bounded checkpoint before
publishing a transition. Storage failure requires recovery, and missing historical
state cannot silently reset budgets. The kernel has no RPC, model, disk or network
work. A checkpoint is at most 8 KiB. A real transition requires file and directory
synchronization, expected to dominate its fixed-size integer arithmetic. This work
belongs on order admission and receipt handling, never on every market update.

The standalone store remains available to offline consumers. Hosted inventory
uses the shared risk WAL, route guard and finalized receipt reader described
under [inventory admission](#inventory-admission-and-exact-output-routes). Operator
signals, allocations and production identities remain outside MTX. See the
[inventory-cycle contract](CONTRACTS.md#inventory-cycle-transition-kernel).

The bounded observer also supports prospective finalized transaction collection
through `ops/observer/transactions.py`. Cursor advancement follows durable
transaction evidence, with explicit gaps on missing history or oversized
backlogs. `swaps.py` decodes exact DAMM v2 CPI events and tags configured
operator signers. It supplies raw observations, not completed signal bars or
trading authority. Configuration and archives remain operator-owned.

## Inventory admission and exact-output routes

Inventory-cycle registration binds one wallet to one strategy and immutable
caller-supplied limits. A reservation writes its inventory intent, exact signature,
blockhash and fee reservations in one authority event. Finalized wallet deltas
settle both ledgers together. Unknown outcomes retain the wallet lease. Other
senders cannot use the registered wallet. An unaccounted bridge-token residual
faults admission and leaves the pending inventory reservation intact.

A host venue guard stages a bounded route plan. The guarded transport compares
the complete compiled message before accepting its signed identity. Staging is
not durable authority. A restart discards staged proofs and preserves admitted
transactions. Spendable tokens come from the shared finalized inventory index.
Blockhash expiry comes from the same cached RPC response as the blockhash.

Inventory intents support exact source spend and bounded source spend. Bounded
spend reserves the maximum and settles actual cost and quantity. The attempt and
turnover reservation is not refunded. Older checkpoints default to exact spend.

The DAMM v2 adapter supports exact-output swaps with a fixed received quantity
and maximum source spend. It checks the same snapshot identities, token behavior,
fees, vault liquidity and freshness as exact-input plans. Upstream synthetic
vectors cover both modes. The isolated fork tests verify actual wallet deltas
and on-chain refusal of impossible input or output thresholds.


This adds host admission primitives and a route guard. Strategy lifecycle setup,
market-history inputs and operator policy assembly must explicitly select and
connect them. Registering an inventory wallet is irreversible through ordinary
configuration reload. Older runtimes refuse the new journal events; do not roll
back to a binary without inventory admission support after registration.

The live pool host selects the inventory guard through `PoolsSpec.inventory`.
It subscribes to the declared mints through the shared balance worker, verifies
the signer against the profile, and values the held inventory through its
WSOL/USDC reference. Setup must fund settlement and bridge accounts without
purchasing the inventory token. The inventory account must exist before an
entry is admitted. Deposits and withdrawals outside tracked receipts require
explicit reconciliation rather than silently changing position cost basis.
Private signal assembly and complete historical inputs remain operator
requirements; existing-position adoption is explicit as described below; this profile alone is not a strategy.

Setup can install a receiving account without acquiring its token. A zero
quantity target is satisfied only by an observed unfrozen account. The host
builds one idempotent ATA creation instruction, simulates it, reserves native
cost, and waits for its receipt and subsequent finalized inventory. Failed or
missing accounts cannot be mistaken for readiness. Positive targets retain the
existing bounded acquisition path. This prevents setup purchases from creating
an untracked inventory position before the strategy starts.

## Adopted inventory

A caller can explicitly declare an inherited position in the inventory profile.
Its opening quantity must equal fresh finalized custody inventory; the snapshot
must include the declared evidence slot. The caller audits the basis and its
evidence digest. An adoption mark is distinguished from acquisition cost, so
post-adoption gains cannot be presented as lifetime investment profit.

The opening is journaled once after setup and before its hold lifts. It consumes
no new-buy quota and cannot change on reload. Partial sales conserve its remaining
basis using the same integer accounting as acquired positions. Subsequent deposits
still require explicit reconciliation. A read-only control status exposes the
position and exact last receipt to sidecars without granting signing authority.


## Operator policy context

Private policy workers can supply bounded, sequence-bound input to inventory
components through `mtxStrategyContext`. File IO runs outside the executor's
admission path. An expired or mismatched context fails closed. The runtime's
inventory and fee WAL, mandate checks and receipt reconciliation remain the
execution authority. The [contract](CONTRACTS.md#scoped-operator-context)
defines the envelope and the separate read-only quote utility.

## Proven recent-blockhash nonlanding

`risk_reconcile_expired` is an explicit operator recovery path for an unresolved
ordinary order. Held admission and an exact ledger sequence are required before
and after the network scan. The history reader follows finalized parent links
from an operator-selected end slot to the reserved recent blockhash. Every block
must be present, hashes and heights must link, and the transaction signature must
be absent throughout. The end block must be at least 300 block heights later,
conservatively exceeding Solana's 150-block processing age. Durable nonce and
inventory-cycle recovery are unsupported and fail closed.

The scan is outside the authority mutex, capped at 512 blocks, 180 seconds,
five requests per second, 10 seconds per request and 4 MiB per response. It is
an administrative slow path, never part of slot evaluation. A successful
`Expired` journal event releases the fee reservation without adding an economic
receipt or resetting cumulative submissions. The evidence remains in the bounded
record set and survives checkpoints. Reaching the existing record cap refuses
new admission; it does not discard nonlanding evidence. Missing transaction
lookups alone remain insufficient. RPC evidence has the same trusted-provider
boundary as finalized receipt reconciliation.

## Human interaction

`inbox` in `mtx-core` defines notifications, alerts, tasks and expiring
fixed-choice decisions. The kit re-exports the module. Hosts supply their
own durable delivery and authenticated identity boundary. This vocabulary
has no I/O, queues or trading-loop hooks. Human answers are evidence of
intent, never an exemption from a mandate or risk check.

System prerequisites use `inbox::Kind::Requirement`. Human responses cannot
satisfy them. Hosts record completion only from the authoritative evidence
for that prerequisite, such as fresh finalized deployment readiness.

## PumpSwap execution proposal

PumpSwap execution is planned, not implemented. The first milestone is a
bounded buy and sell on a pinned Surfpool fixture, before trading across
graduation. [RFD 0011](rfd/0011-bounded-pumpswap-execution.md) defines the
scope; the [validation guide](reference/pumpswap-validation.md) defines the evidence
needed before enabling an adapter. The existing mandate schema is
unchanged. Execution requirements complement its outcome limits.

## Durable execution history

The risk journal records submission observations and finalized execution
snapshots alongside accounting mutations. A bounded snapshot book survives
reservation retirement and checkpoints. Sidecars recover it through the local
control protocol described in `CONTRACTS.md`, without chain requests in the
strategy evaluation path. Finalized accounting and the corresponding execution
outcome are applied from one journal event. Delivery observations add a durable
write after transport returns, while the pre-send reservation still protects
unknown outcomes if the process stops between those writes.

Older fee-only records retain an unknown execution result. Historical timestamps
are not reconstructed. The new snapshot and event formats require an upgraded
runtime for recovery; rollback to a runtime that cannot decode them is unsupported.

## Prediction market inspection

`mtx_core::prediction` separates a binary contract and issuer from its venue
listing. The shared replay format carries explicit outcome mints, quote
age, resolution and token accounting. The Forecast exporter in
`ops/research/jupiter-forecast/record.py` measures the pinned upstream
protocol replay twice and requires identical frames. It does not duplicate
the issuer or venue instruction builders.

Studio's Execution/Prediction view and `mtx scenario play FILE
--prediction-replay` share `studio/prediction.js`. Both read through the
bounded CLI validator and shared mandate auditor. Recorded mode does not
start a surfnet, authorize transactions or turn a debug file into a live
strategy. Default scenario play remains the existing Phoenix workflow.
Unsupported audit evidence is visible as incomplete. Live prediction
execution and a prediction benchmark family remain separate work. Authored
offline execution is described below.

See [contracts](CONTRACTS.md#prediction-replay-evidence), the
[venue profile](../specs/venues/jupiter-forecast.md), and
[ADR 0034](adr/0034-separate-prediction-contracts-from-venues.md).

### Authored prediction execution

Studio's composer distinguishes perps from prediction requests using its
market-kind context and a dedicated prediction authoring contract. It writes
validated plans in `predictions/`; new plans switch the market panel to a
prediction preview. The Run prediction action executes the selected plan,
and measured output in `prediction-runs/` drives the shared widget. Existing
Phoenix scenario authoring and strategy execution remain separate.

`prediction::scenario::Scenario` is venue-independent. CLI adapter dispatch
owns Forecast's price, transfer, policy and fixture-identity limits. The
executor wraps the pinned upstream harness, freezing the supplied plan and
checking simulated balances with the same MTX binary's mandate auditor before
sending each exact transaction once. It compares confirmed balances afterward
and repeats on another fresh local Surfpool. Studio admits one runner per
process; subprocesses, plans and diagnostics have explicit bounds.

This is offline protocol execution with fixture identities. It does not add
live Jupiter routing or a prediction WASM strategy interface. See
[ADR 0035](adr/0035-admit-offline-prediction-trades-from-simulation.md).

The Studio routing decision and its manual test walkthrough are linked from
[ADR 0036](adr/0036-route-studio-prediction-plans-to-measured-replays.md).

## Background market preparation

Market preparation belongs outside strategy evaluation. Adapters prove finalized
coverage and normalize observations. `mtx-core::preparation` maintains a bounded
window and emits descriptive profiles and reproducible stress scenarios.
Operators choose entry requirements, research horizons, capital and trading
policy in their own repositories. They decide separately whether an existing
position can exit using fresh custody and executable quotes.

An observer may start a new archive at an explicit historical timestamp.
Discovery persists its pagination cursor and uses at most two signature pages
per poll, within the existing request pacing and poll deadline. Finding the
baseline does not prove receipt coverage. The normal finalized receipt scan
must fetch, validate and checkpoint every intervening transaction. An unavailable
receipt, pruned provider history or exhausted discovery budget cannot become a
ready history window. Existing archives are not rewritten to manufacture an
older start. Historical valuation also requires contemporaneous conversion
observations; current exchange rates cannot value past trades.

Profile updates scan at most 10,081 observations; the initial retained raw data
is under 250 KiB before container and checkpoint overhead. Stress work is capped
at 262,144 simulated intervals. No network call, simulation, checkpoint encoding
or unbounded queue is added to the per-slot trading path. Hosts publish profiles
atomically and enforce timestamp freshness on consumption.
