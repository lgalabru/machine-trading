# Architecture decision records

Decisions that shape the repository, with their context and trade-offs. Add
one when a choice is hard to reverse, or when someone will reasonably ask
"why is it like this?". Number them in order and never reuse a number. To
change a decision, supersede its record rather than editing it.

| # | Decision | Status |
| --- | --- | --- |
| [0001](0001-public-and-held-out-scenarios.md) | Public scenarios for development, a private held-out set for rankings | Accepted |
| [0002](0002-bench-machine-over-ssh.md) | GitHub reaches the bench machine over SSH, through one command | Accepted |
| [0003](0003-free-strategies-bounded-by-the-mandate.md) | A strategy is free in form, and bounded only by its mandate | Accepted |
| [0004](0004-atomic-arbitrage-in-the-sheet.md) | Atomic arbitrage: one transaction per sheet group, steps that end at a trigger, an oracle bots can push | Accepted |
| [0005](0005-shared-fee-admission.md) | Enforce shared live fee budgets below every hosted transport | Superseded by 0006 |
| [0006](0006-append-risk-events.md) | Append durable risk events instead of rewriting the ledger | Superseded by 0010 |

| [0007](0007-cache-risk-evidence.md) | Refresh fee and balance evidence outside hosted submission | Accepted |
| [0008](0008-bounded-identical-transaction-delivery.md) | Recover delivery with bounded identical signed transactions | Accepted |
| [0009](0009-separate-agent-proposals-from-execution.md) | Separate agent proposals from execution authority | accepted |
| [0010](0010-checkpoint-fee-ledgers-without-resetting-budget.md) | Checkpoint fee ledgers without resetting budgets | accepted |
| [0011](0011-reserve-a-host-only-exit-capability.md) | Reserve a host-only exit capability | accepted |
| [0012](0012-preserve-economic-evidence-without-inventing-costs.md) | Preserve economic evidence without inventing costs | accepted |
| [0013](0013-prepare-inventory-inside-deployment.md) | Prepare inventory inside deployment | Accepted |
| [0014](0014-keep-human-decisions-outside-execution-authority.md) | Keep human decisions outside execution authority | Accepted |
| [0017](0017-use-one-benchmark-scorer.md) | We support one benchmark scorer | accepted |
| [0016](0016-separate-positions-from-interaction-endpoints.md) | Separate positions from interaction endpoints | Accepted |


| [0015](0015-bound-live-pool-execution-to-atomic-round-trips.md) | Bound live pool execution to atomic round trips | accepted |

| [0016](0016-share-declared-balance-observations.md) | Share declared balance observations | accepted |
| [0018](0018-quote-host-exits-on-the-control-path.md) | Quote host exits on the control path | accepted |
| [0019](0019-align-product-and-harbor-release-identities.md) | Align product and Harbor release identities | accepted |
| [0020](0020-cache-pinned-hermes-source-per-worker.md) | Cache pinned Hermes source per benchmark worker | accepted |
| [0021](0021-reuse-component-baselines-with-their-evidence.md) | Reuse component baselines with their evidence | accepted |
| [0024](0024-renew-time-windows-without-resetting-authority.md) | Renew time windows without resetting execution budgets | accepted |

| [0022](0022-drive-grading-sessions-on-bounded-cpu-workers.md) | Drive grading sessions on bounded CPU workers | accepted |
| [0023](0023-drain-benchmarks-at-trial-boundaries.md) | Drain benchmarks at trial boundaries | accepted |
| [0025](0025-persist-inventory-intents-before-transport.md) | Persist inventory intents before transport | superseded by 0028 |

| [0026](0026-checkpoint-isolated-component-sessions.md) | Checkpoint isolated component sessions | accepted |

| [0027](0027-keep-operator-context-advisory.md) | Keep operator context advisory and scoped | accepted |
| [0028](0028-admit-inventory-and-fees-atomically.md) | Admit inventory and fees atomically | accepted |
