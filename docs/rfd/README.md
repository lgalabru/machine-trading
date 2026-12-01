# Requests for discussion

Ideas before they are decisions: rough, possibly wrong, but precise about
the question they ask. An RFD starts as `idea`, moves to `discussion` while
someone works on it, and ends `adopted` (with the ADR that records the
decision), `parked` or `abandoned`, with the reason. Number them in order
and never reuse a number. Decisions themselves live in [`../adr/`](../adr/).

| # | Title | State |
| --- | --- | --- |
| [0001](0001-instrument-traits.md) | Traits split by trading mechanism, state typed by instrument | Discussion |
| [0002](0002-wasm-strategies.md) | Strategies compiled to wasm, called by the grader | Discussion |
| [0003](0003-studio.md) | `mtx studio`, a workbench for a strategy and its scenario | Discussion |
| [0004](0004-strategies-on-mainnet.md) | Strategies on mainnet, run by a geyser plugin | Discussion |
| [0005](0005-atomic-arbitrage-tasks.md) | Atomic arbitrage tasks: liquidations with flash loans, backruns, LST cycles | Discussion |
| [0006](0006-the-strategy-lifecycle.md) | The strategy lifecycle: holds, not a state someone sets | Discussion |
| [0007](0007-tasks-measured-against-mainnet.md) | 0.15, tasks measured against mainnet | Discussion |
| [0008](0008-live-pool-execution.md) | Live pool execution with measured funding and enforced limits | Discussion |
| [0009](0009-shared-execution-risk.md) | Shared execution risk with operator policy | Discussion |
| [0010](0010-leader-aware-transaction-delivery.md) | Leader-aware transaction delivery | Discussion |
| [0011](0011-bounded-pumpswap-execution.md) | Bounded PumpSwap execution before graduation trading | Discussion |
| [0012](0012-task-evidence-lifecycle.md) | Derive task maturity from revision-bound evidence | Discussion |
