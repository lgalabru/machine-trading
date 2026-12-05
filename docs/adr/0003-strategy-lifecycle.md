# ADR 0003: Strategy lifecycle

Status: accepted · Living design
Updated: 2026-12-05

## Scope and decision

A strategy is code plus declared trading permissions, not a state machine that
can grant itself authority. We use one component host across simulation and
live execution, with separate evidence and admission at each boundary.
The operational lifecycle below describes the flow; it is not a new wire enum.

## From source to executable artifact

An author creates a bot crate, implements the SDK strategy interface and builds
its WebAssembly component. The component receives permitted observations and
returns proposed orders. The host owns signing, transport and enforcement.
Fitted models and hand-written strategies face the same declared resource and
mandate constraints. Native process bots have different isolation and identity
properties; support for them must be checked per execution mode.

Studio edits and replays this workspace. Its local coding agent uses the user's
configured environment; it is not the isolated agent used in official evaluation.
A successful build proves interface compatibility. Practice playback supplies
research evidence. Neither authorizes live funds or proves a held-out score.

## Evaluation and promotion

[Evaluation](0007-eval-lifecycle.md) freezes the submitted artifact and measures
it separately from its author. The artifact identity, mandate, task, images,
scorer and scenario identity determine what the result supports. Changing code
or constraints invalidates an assumption that the old result covers the new run.
There is no automatic promotion from a good benchmark score to funded execution.

A live operator supplies the supported venue configuration, artifact, mandate,
wallet and explicit budgets. Setup checks caller-supplied funding requirements
and prepares supported accounts. A shadow run observes and reports paper actions;
it is not proof that funded orders can land or be unwound.

## Running, holding and stopping

The runtime tracks independent reasons that prevent a strategy from running.
Operator, kill, feed and mandate holds compose. Resuming is an attempt to lift
eligible holds, not an assignment that overrides all other causes. A stopped
or trapped strategy cannot be made healthy by relabeling it. The
[control contract](../../specs/reference/sidecar.md#acting) defines exact replies.

Each permitted action passes host admission. For funded execution, intent and
shared budget reservations are durable before transmission. Supported exits
remain subject to their explicitly reserved capabilities, balances and faults.
Pause or kill cannot recall an already-submitted transaction. Cancellation,
flattening and removal must not be treated as interchangeable outcomes.

## Confirmation, accounting and recovery

A transport acknowledgement is not finality; a timeout is not nonlanding.
Bounded retries reuse the identical signed transaction. Finalized receipts
reconcile reservations. Unknown outcomes retain them until supported evidence
establishes a terminal outcome. Duplicate receipts are idempotent; conflicting
or corrupted evidence stops recovery rather than silently resetting accounting.

Checkpoints preserve cumulative budgets. Renewing a time window does not renew
money authority. Supported inventory profiles persist lot transitions and
recovery intent. An explicit atomic pool round trip is not generic permission
to route arbitrary swaps. Economic receipts retain unknown classification
instead of inventing profit, rent or costs.

## Leader observations and client behavior

The shared TPU transport owns a background discovery task independent of
blockhash refresh. It captures bounded schedule windows and RPC-reported
client identities, exact versions and feature-set IDs. A send reads an
immutable snapshot; network requests, parsing, comparison, logging and retired
snapshot reclamation remain in the background task. Slow readers cannot grow
the retirement queue indefinitely. Publication pauses at its bound and stale
observations expire normally.

Capture time and freshness belong to the evidence. A reported client family
is not proof of its binary revision or scheduler configuration. Generic
`ClientBehavior` returns unknown. Source-pinned models are explicit adapters;
the runtime does not apply a client's model based only on its name, modify
fees, or widen authority. Unknown clients retain their original reported name.
Harmonic variants remain separate identities rather than inheriting Agave or
Firedancer ordering by ancestry.

The [sidecar contract](../../specs/reference/sidecar.md#background-leader-discovery)
owns limits and wire fields. The [source study](../../ops/research/NOTES.md#validator-identity-and-queue-ordering-2026-12-05)
pins the implementation evidence. Discovery tests cover stale observations,
client upgrades, malformed responses, bounded retirement and cancellation.

## Ownership and limitations

The [risk design](0004-mandate-and-authority.md) owns admission semantics.
[Shared contracts](0002-shared-trading-contracts.md) own venue-independent types.
Private operators own strategy selection, signals, allocations and deployment
evidence. MTX provides reusable setup, execution, controls and recovery.
Independent ledger files do not coordinate a shared payer across machines.

## Implementation map

| Stage | Source |
| --- | --- |
| SDK and component host | [`kit`](../../crates/kit/src/lib.rs), [`host`](../../crates/runtime/src/host.rs) |
| Live control and strategy hosting | [`control`](../../crates/core/src/control.rs), [`strategies`](../../crates/runtime/src/live/strategies.rs) |
| Durable risk and receipt storage | [`risk`](../../crates/runtime/src/live/risk/mod.rs), [`store`](../../crates/runtime/src/live/risk/store.rs) |
| Inventory transitions | [`inventory_cycle`](../../crates/core/src/inventory_cycle/mod.rs) |
| Exact setup/recovery interfaces | [Execution contracts](../../specs/contracts/live-execution.md) |

## Verification

Test component traps and resource limits; composed holds and refused resumes;
setup rejection; timeout followed by finalized success; duplicate/conflicting
receipts; and restart with interrupted or corrupted state. Run `just risk-check`
for shared policy and runtime checks. `just risk-validator-check` requires the
local validator setup. `just geyser-parity` compares the plugin and grader on
local snapshots; it does not establish a private operator's deployment readiness.

## Trade-offs and evolution

Conservative unresolved accounting can reduce throughput. We accept that cost
to avoid authorizing duplicate exposure. Extend the existing lifecycle and
capability evidence when adding a venue or recovery mode; do not add a second
state or accounting engine in an application. Update this document when the
flow changes, and keep exact wire fields in the linked contracts.
