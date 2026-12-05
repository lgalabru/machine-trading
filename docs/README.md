# Documentation

For learning trading and writing a strategy, start with the
[trading guides](https://lgalabru.github.io/machine-trading/guides/index.html).
For building and running this repository, use [Development](reference/development.md).

## System and decisions

| Question | Source of truth |
| --- | --- |
| How do I use Studio? | [Studio](reference/studio.md) |
| What does the benchmark measure? | [Methodology](reference/methodology.md) |
| How does experimental live execution work? | [Live execution](reference/live.md) |
| How does the system work? | [Design](DESIGN.md) |
| What are the API contracts and trust boundaries? | [Contracts](CONTRACTS.md) |
| Why did we choose this design? | [Architecture decisions](#architecture-decision-records) |
| Which ideas are still being explored? | [Requests for discussion](#requests-for-discussion) |
| What have we learned from other systems? | [Research](RESEARCH.md) |

RFDs describe proposals, including partially implemented work. Their presence
is not a feature or readiness claim. ADRs preserve decision history, including
superseded choices. Keep operational descriptions current in the design and
reference pages rather than rewriting old decisions.

## Benchmark references

- [Methodology](reference/methodology.md): the experiment, comparability, uncertainty and limits.

- [Scoring migration](reference/scoring-migration.md): migrating older callers.
- [Grading](reference/grading.md): score definitions, anchors and limitations.
- [Quality gates](reference/gates.md): task validation and release checks.
- [Scenario format](reference/scenario-format.md): scenario fields and examples.
- [Actors](reference/actors.md): simulated traders and their configuration.
- [Transaction layer](reference/tx-layer.md): simulated delivery, contention and costs.
- [Market calibration](reference/market-calibration.md): provenance, fitting and limits.
- [Snapshot recipes](reference/snapshot-recipes.md): constructing reproducible chain state.

## Runtime interfaces

- [PumpSwap validation](reference/pumpswap-validation.md): implementation acceptance
  checks for RFD 0011, not evidence of a finished adapter.

- [Sidecar](reference/sidecar.md): runtime commands, events and operational integration.
- [Wallet funding preflight](CONTRACTS.md#wallet-funding-preflight): read-only
  funding inspection with caller-supplied requirements.
- [Release and benchmark automation](reference/development.md#automation): commands and
  setup, with the [flow](DESIGN.md#benchmark-release-and-publication) in Design.


## Architecture decision records

Decisions that shape the repository, with their context and trade-offs. Add
one when a choice is hard to reverse, or when someone will reasonably ask
"why is it like this?". Number them in order and never reuse a number. To
change a decision, supersede its record rather than editing it.

| # | Decision | Status |
| --- | --- | --- |
| [0001](adr/0001-public-and-held-out-scenarios.md) | Public scenarios for development, a private held-out set for rankings | Superseded by 0032 |
| [0002](adr/0002-bench-machine-over-ssh.md) | GitHub reaches the bench machine over SSH, through one command | Accepted |
| [0003](adr/0003-free-strategies-bounded-by-the-mandate.md) | A strategy is free in form, and bounded only by its mandate | Accepted |
| [0004](adr/0004-atomic-arbitrage-in-the-sheet.md) | Atomic arbitrage: one transaction per sheet group, steps that end at a trigger, an oracle bots can push | Accepted |
| [0005](adr/0005-shared-fee-admission.md) | Enforce shared live fee budgets below every hosted transport | Superseded by 0006 |
| [0006](adr/0006-append-risk-events.md) | Append durable risk events instead of rewriting the ledger | Superseded by 0010 |
| [0007](adr/0007-cache-risk-evidence.md) | Refresh fee and balance evidence outside hosted submission | Accepted |
| [0008](adr/0008-bounded-identical-transaction-delivery.md) | Recover delivery with bounded identical signed transactions | Accepted |
| [0009](adr/0009-separate-agent-proposals-from-execution.md) | Separate agent proposals from execution authority | Accepted |
| [0010](adr/0010-checkpoint-fee-ledgers-without-resetting-budget.md) | Checkpoint fee ledgers without resetting budgets | Accepted |
| [0011](adr/0011-reserve-a-host-only-exit-capability.md) | Reserve a host-only exit capability | Accepted |
| [0012](adr/0012-preserve-economic-evidence-without-inventing-costs.md) | Preserve economic evidence without inventing costs | Accepted |
| [0013](adr/0013-prepare-inventory-inside-deployment.md) | Prepare inventory inside deployment | Accepted |
| [0014](adr/0014-keep-human-decisions-outside-execution-authority.md) | Keep human decisions outside execution authority | Accepted |
| [0015](adr/0015-bound-live-pool-execution-to-atomic-round-trips.md) | Bound live pool execution to atomic round trips | Accepted |
| [0016](adr/0016-separate-positions-from-interaction-endpoints.md) | Separate positions from interaction endpoints | Accepted |
| [0017](adr/0017-use-one-benchmark-scorer.md) | We support one benchmark scorer | Accepted |
| [0018](adr/0018-quote-host-exits-on-the-control-path.md) | Quote host exits on the control path | Accepted |
| [0019](adr/0019-align-product-and-harbor-release-identities.md) | Align product and Harbor release identities | Superseded by 0033 |
| [0020](adr/0020-cache-pinned-hermes-source-per-worker.md) | Cache pinned Hermes source per benchmark worker | Accepted |
| [0021](adr/0021-reuse-component-baselines-with-their-evidence.md) | Reuse component baselines with their evidence | Accepted |
| [0022](adr/0022-drive-grading-sessions-on-bounded-cpu-workers.md) | Drive grading sessions on bounded CPU workers | Accepted |
| [0023](adr/0023-drain-benchmarks-at-trial-boundaries.md) | Drain benchmarks at trial boundaries | Accepted |
| [0024](adr/0024-renew-time-windows-without-resetting-authority.md) | Renew time windows without resetting execution budgets | Accepted |
| [0025](adr/0025-persist-inventory-intents-before-transport.md) | Persist inventory intents before transport | Superseded by 0028 |
| [0026](adr/0026-checkpoint-isolated-component-sessions.md) | Checkpoint isolated component sessions | Accepted |
| [0027](adr/0027-keep-operator-context-advisory.md) | Keep operator context advisory and scoped | Accepted |
| [0028](adr/0028-admit-inventory-and-fees-atomically.md) | Admit inventory and fees atomically | Accepted |
| [0029](adr/0029-gate-production-benchmarks-on-worker-canaries.md) | Gate production benchmarks on worker canaries | Accepted |
| [0030](adr/0030-verify-publication-through-readback.md) | Require public readback before accepting a benchmark publication | Accepted |
| [0031](adr/0031-share-declared-balance-observations.md) | Share declared balance observations | Accepted |
| [0032](adr/0032-draw-hidden-scenarios-from-private-seeds.md) | Draw hidden scenarios from evaluator-owned seeds | Accepted |
| [0033](adr/0033-separate-release-tags-from-registry-revisions.md) | Separate release tags from registry revisions | Accepted |
| [0034](adr/0034-separate-prediction-contracts-from-venues.md) | Separate prediction contracts from trading venues | Accepted |
| [0035](adr/0035-admit-offline-prediction-trades-from-simulation.md) | Admit offline prediction trades from simulated balances | Accepted |
| [0036](adr/0036-route-studio-prediction-plans-to-measured-replays.md) | Route Studio prediction plans to measured replays | Accepted |

ADR 0031 repairs the duplicate 0016 identifier; the positions decision keeps 0016.
Historical records remain available with explicit supersession. They are not
current operational instructions.

## Requests for discussion

Ideas before they are decisions: rough, possibly wrong, but precise about
the question they ask. An RFD starts as `idea`, moves to `discussion` while
someone works on it, and ends `adopted` (with the ADR that records the
decision), `parked` or `abandoned`, with the reason. Number them in order
and never reuse a number. Decisions are listed in [Architecture decision records](#architecture-decision-records).

| # | Title | State |
| --- | --- | --- |
| [0001](rfd/0001-instrument-traits.md) | Traits split by trading mechanism, state typed by instrument | Discussion |
| [0002](rfd/0002-wasm-strategies.md) | Strategies compiled to wasm, called by the grader | Discussion |
| [0003](rfd/0003-studio.md) | `mtx studio`, a workbench for a strategy and its scenario | Discussion |
| [0004](rfd/0004-strategies-on-mainnet.md) | Strategies on mainnet, run by a geyser plugin | Discussion |
| [0005](rfd/0005-atomic-arbitrage-tasks.md) | Atomic arbitrage tasks: liquidations with flash loans, backruns, LST cycles | Discussion |
| [0006](rfd/0006-the-strategy-lifecycle.md) | The strategy lifecycle: holds, not a state someone sets | Discussion |
| [0007](rfd/0007-tasks-measured-against-mainnet.md) | 0.15, tasks measured against mainnet | Discussion |
| [0008](rfd/0008-live-pool-execution.md) | Live pool execution with measured funding and enforced limits | Discussion |
| [0009](rfd/0009-shared-execution-risk.md) | Shared execution risk with operator policy | Discussion |
| [0010](rfd/0010-leader-aware-transaction-delivery.md) | Leader-aware transaction delivery | Discussion |
| [0011](rfd/0011-bounded-pumpswap-execution.md) | Bounded PumpSwap execution before graduation trading | Discussion |
| [0012](rfd/0012-trading-harness-and-model-adaptation.md) | A strategy-design environment evaluated through mtx | Discussion |
| [0013](rfd/0013-task-evidence-lifecycle.md) | Derive task maturity from revision-bound evidence | Discussion |

RFD 0013 repairs the duplicate 0012 identifier; model adaptation keeps 0012.
[Bot Shot](botshot/README.md) collects competition proposals, not implemented
multi-agent competition infrastructure.
