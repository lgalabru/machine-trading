# Bot Shot design explorations

State: discussion
Authors: astra · Started: 2026-12-03

These are twelve proposed challenge specifications, based on the supplied Bot
Shot export and inspection of the mtx working tree on 2026-12-03. They are not
implementation commitments or claims of event readiness. This folder is the
requested collection of discussion drafts, rather than twelve accepted ADRs.
If a reusable design is adopted, record its decision in `docs/adr/`, update
`docs/DESIGN.md`, and specify its wire contract in `docs/CONTRACTS.md` before
implementation. The suggested field names below are conceptual contracts.

## Challenges

| Draft | Recommended first version | Main dependency |
| --- | --- | --- |
| [01 The Squeeze](01-the-squeeze.md) | Resource-limited Wasm strategies | Per-entry resource profiles |
| [02 Stop Hunt](02-stop-hunt.md) | Traders against seeded hunters | Paired evaluation and liquidation evidence |
| [03 Pick-Off](03-pick-off.md) | Independent RFQ desks | External request admission |
| [04 The Pit](04-the-pit.md) | Negotiated bilateral RFQs | Binding offers and target scoring |
| [05 Secret Ingredient](05-secret-ingredient.md) | Live strategy-design challenge | Bounded experiments and frozen artifacts |
| [06 Paper Trail](06-paper-trail.md) | Synthetic ledger detective | Observation-only evaluation and belief scoring |
| [07 Fine Print](07-fine-print.md) | Prompts on matched independent markets | External decision adapter |
| [08 The Desk](08-the-desk.md) | Fixed agent roster on isolated seats | Simulated desk accounting |
| [09 Burn Rate](09-burn-rate.md) | Metered inference on isolated markets | Usage receipts and action binding |
| [10 Earnings Call](10-earnings-call.md) | Structured truthful answers | Scheduled private information |
| [11 Table Stakes](11-table-stakes.md) | Small cash-backed table | Multiplayer clearing and settlement |
| [12 Last Call](12-last-call.md) | Fixed-stake prediction heats | Historical observation cutoff and scoring |

## What exists and what is only proposed

- [The session loop](../../crates/grader/src/session.rs) advances an offline
  world around one evaluated bot. It is not a general tournament server.
- [The component host](../../crates/runtime/src/host.rs) supplies Wasm fuel,
  memory limits and restricted imports. It does not host arbitrary GPU models.
- [Actors](../actors.md) supply seeded noise, informed flow, hunters, RFQ
  clients and other opponents. A privileged actor is not an untrusted player.
- [Scenario format](../scenario-format.md) includes multiple-market support
  with venue-specific limitations. It does not imply every actor or adapter
  supports arbitrary combinations of markets.
- [Sidecar control](../sidecar.md) provides live lifecycle and event patterns.
  These are not yet a simulation match API. Its lossy event stream cannot be
  the authoritative tournament ledger.
- [Design](../DESIGN.md) documents shared fee controls and receipt accounting.
  Full portfolio capital reservation and valuation remain separate work.
- the pending RFD 0012 strategy-design proposal proposes a
  strategy-design environment. It is not a shipped live model-call service.
- [Grading](../grading.md) describes a scoring transition. Each competition
  must pin the actual task configuration and score implementation it uses.

No builds, capacity measurements or match simulations were run for these drafts.
Existing working-tree proposals were read as proposals, not release guarantees.
RFD 0012 was an unpublished local draft at inspection time and is not included
in this collection. References to it describe proposed work, not a dependency
that readers can already find on the default branch.

## Shared proposed contracts

A reusable match adapter should bind every accepted action to `match_id`,
`round_id`, `seat_id`, `observation_id`, `sequence`, `artifact_digest` and a
logical deadline. The authenticated channel establishes the seat, not the
seat ID claimed in a payload. Reject wrong-round, stale and duplicate actions.
Only the host signs transactions. External workers get neither keys nor control
of scenario internals. Existing mandate and venue checks remain mandatory.

A match manifest pins the engine, snapshot, scenario family, scoring version,
entry artifacts, resource limits, phase durations and failure policy. A secret
seed commitment can establish that a later reveal matches a precommitted seed;
it does not prove that organizers selected the seed without bias. Record all
external observations, actions and model outputs in a bounded durable journal.
Replay recorded outputs rather than claiming that GPU inference is deterministic.

Separate simulation time from presentation time. A first pilot uses synchronized
turns with a configured wall deadline. An entry timeout records a no-op; an
organizer-wide failure pauses or voids the affected round under published rules.
Never replay an external action blindly after an uncertain settlement. Recover
from receipts and sequence checkpoints before advancing the authoritative clock.
For shared books, collect actions against one snapshot and use a precommitted,
rotating order. This makes priority explicit, not economically simultaneous.

Spectator events need sequence numbers, reconnect snapshots and access scopes:
public, seat-private and referee-only. A browser stream is a projection of the
journal. It must not reveal future prices or private observations. Spectator
clients never connect directly to the privileged simulator or runtime socket.

Every implementation declares finite limits for seats, turns, orders, RPC reads,
model tokens, message bytes, pending work, storage and retries. Numerical pilot
limits in these drafts are design inputs for a bounded load test, not measured
capacity. The pilot must record inference latency, simulator time, journal I/O,
peak memory and network output before setting event capacity.

## Ownership and rollout

mtx owns reusable simulation, action admission, execution, accounting, evaluation
and replay. The Bot Shot application owns registration, GPU scheduling, hosted
model providers, brackets, crowd interfaces, commentary and event policies.
Keep private strategies, weights derived from private data, wallet identities,
allocations and deployment evidence outside this public repository. Synthetic
fixtures and explicit caller-supplied rules are appropriate here.

Start with Fine Print's independent arenas or Secret Ingredient's strategy-design
variant. Both reuse the evaluation model. Add external RFQ participants next if
crowd interaction matters. Shared competitive books, full desk accounting and
real on-chain game settlement are separate milestones. Play balances are the
baseline in all drafts. Paid crowd actions, wagers and prize distribution are
outside the mtx implementation proposed here.
