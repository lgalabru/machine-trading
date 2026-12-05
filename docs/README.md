# Working in MTX

MTX is public infrastructure for developing, evaluating and running trading
strategies. Start here when changing the project. Read the relevant decision,
follow its implementation links, then verify the behavior in code and tests.
A proposal is not an implemented capability, and a passing simulation is not
permission to trade a funded wallet.

## Start with the boundary you are changing

| Work | Decision | Implementation / operational reference |
| --- | --- | --- |
| Add or reorganize code | [Codebase design](adr/0001-codebase-design.md) | [Crate boundaries](#crate-boundaries) |
| Add a market or venue | [Shared trading contracts](adr/0002-shared-trading-contracts.md) | [Venue profiles](../specs/venues), [mandate](../specs/mandate.md) |
| Change strategy hosting | [Component isolation](adr/0003-isolated-strategy-components.md) | [Runtime](../crates/runtime/src/lib.rs), [bot guide](../specs/guides/bots/writing-a-bot.md) |
| Change permission or risk policy | [Authority](adr/0004-mandate-and-authority.md) | [Risk contracts](../specs/contracts/live-risk.md) |
| Change funded execution or recovery | [Durable execution](adr/0005-durable-execution.md) | [Live scope](../specs/reference/live.md), [execution contracts](../specs/contracts/live-execution.md) |
| Change a task or compare models | [Benchmark methodology](adr/0006-benchmark-methodology.md) | [Methodology](../specs/reference/methodology.md), [scoring](../specs/reference/grading.md), [gates](../specs/reference/gates.md) |
| Speed up grading or resume it | [Reproducible grading](adr/0007-bounded-reproducible-grading.md) | [Grader](../crates/grader/src/grade.rs), [recovery contracts](../specs/contracts/benchmark.md) |
| Run a benchmark | [Worker lifecycle](adr/0008-benchmark-worker-lifecycle.md) | [Operations](../specs/reference/development.md#run-review-and-publish-a-bench), [harness](../bench/harness/README.md) |
| Publish results or update registries | [Release identity](adr/0009-publication-identity.md) | [Acceptance procedure](../specs/reference/development.md#accept-a-benchmark-publication) |
| Change Studio | [Research loop](adr/0010-studio-research-loop.md) | [Studio usage](../specs/reference/studio.md), [server](../crates/cli/src/studio.rs) |
| Work on prediction markets | [Prediction execution](adr/0011-prediction-markets.md) | [Forecast test walkthrough](../specs/venues/jupiter-forecast.md#test-the-studio-flow), [schemas](../specs/contracts/prediction.md) |

## Crate boundaries

Dependency arrows below mean **depends on**, not runtime message flow.
These are direct internal library dependencies from the checked-in manifests;
feature and target conditions still apply.

| Crate | Direct internal dependencies | Boundary to preserve |
| --- | --- | --- |
| `mtx-core` | None | Shared economic vocabulary and pure policy; no chain clients or UI |
| `mtx-acp` | None | Coding-agent process protocol; no trading authority |
| `mtx-kit` | `core` | Strategy SDK and venue/chain adapters; no grader or application dependency |
| `mtx-runtime` | `core`, `kit` | Component hosting and execution authority; no benchmark or UI dependency |
| `mtx-grader` | `core`, `kit`, `runtime` | Simulation, evaluation and evidence; no CLI dependency |
| `mtx-cli` | `core`, `grader`, optional `kit`, `acp` | User-facing composition, commands and Studio |
| `mtx-geyser` | `core`, `runtime` | Validator integration; no grader or CLI dependency |

A new abstraction belongs at the lowest layer that can express it without
knowing its consumers. Keep applications and adapters independent where they
have no shared responsibility. Do not pull a large SDK into `core` to avoid
writing a conversion at an adapter boundary. See
[ADR 0001](adr/0001-codebase-design.md) for the review rules.

Other ownership boundaries:

- [`bench/tasks`](../bench/tasks) owns task definitions, references and checks.
  [`bench/harness`](../bench/harness) owns trial integration and artifact capture.
- [`ops`](../ops) owns worker, release and publication operations.
- [`specs`](../specs) owns exact public contracts, venue profiles and user guides.
  [`specs/reference`](../specs/reference) owns operational procedures and formats.
- [`snapshots`](../snapshots) and [`calibration`](../calibration) own reproducible
  market inputs and their provenance.
- Operator-private strategies, signals, wallets, allocations and deployment
  records belong outside this repository. Public reference bots, benchmark
  results and synthetic protocol fixtures are intentional public inputs.

## Trace the main flows

**Benchmark:** task and pinned harness → agent-produced artifact → isolated
verification on private matching draws → sessions and anchor evidence → score
and usage accounting → publication with public readback. Agent completion,
grading success and publication acceptance are separate states.

**Studio:** local workspace → manual or agent-authored edit → validation →
scenario execution → measured replay. Perps execute strategy components;
prediction plans currently execute the offline Forecast fixture. Neither path
publishes a benchmark score or authorizes live funds.

**Live:** explicit operator configuration → setup and evidence → host admission
and durable reservation → guarded transport → finalized receipt → accounting
and recovery. The strategy proposes actions; the host owns authority. An unknown
outcome remains unresolved until evidence establishes what happened.

## Verify a change

Read [development prerequisites](../specs/reference/development.md#prerequisites)
and [`Justfile`](../Justfile) before running checks. Use the smallest relevant
check while editing, then the required CI checks for the changed boundary.

| Change | Verification |
| --- | --- |
| Documentation | `python3 ops/docs/check.py` and `python3 ops/docs/test_check.py` |
| Rust logic | Focused crate tests, then `just fmt`, `just lint`, `just test` as required |
| Chain-only SDK | `just kit-chain-check` |
| Live policy / accounting | `just risk-check`; `just risk-validator-check` requires validator setup |
| Task / scoring / scenario | [Task checklist](../specs/reference/development.md#the-new-task-checklist), [quality gates](../specs/reference/gates.md), anchor/probe tests |
| Benchmark orchestration | Adapter tests plus revision-bound worker canaries; unit tests do not establish worker readiness |
| Publication | `just check-release`, publication tests and public readback |
| Forecast | [Protocol checks](../ops/research/jupiter-forecast/README.md) plus [Studio walkthrough](../specs/venues/jupiter-forecast.md#test-the-studio-flow) |

Canonical scenario fingerprint generation requires Linux. A macOS scaffold
failure at that guard is not evidence of a successful canonical regeneration.
Full tests may require snapshots, toolchains or local validators; report what
actually ran and what remains unverified.

Before a review, check: did this change a public shape, policy, evidence identity,
feature boundary or failure mode? Update the relevant specification and decision.
Test the refusal/recovery path as well as success. Never report a check as passed
because an unrelated or earlier revision passed it.

## Open design work

These are proposals, not promised capabilities. Each names what evidence would
resolve its questions.

| RFD | Question |
| --- | --- |
| [0001: Venue parity](rfd/0001-venue-execution-parity.md) | What evidence admits another funded venue? |
| [0002: Leader-aware delivery](rfd/0002-leader-aware-delivery.md) | Which routing changes measurably improve finalized landing? |
| [0003: Research harness](rfd/0003-strategy-research-harness.md) | Which tools and loop changes improve held-out strategy quality? |
| [0004: Task evidence](rfd/0004-task-evidence-lifecycle.md) | How does readiness survive, or become stale after, a revision? |
| [0005: Competition formats](rfd/0005-competition-formats.md) | Which event should we build and what fairness rules does it require? |

## Keeping this map useful

`docs/` contains this hub, accepted decisions in `adr/`, and unresolved proposals
in `rfd/`. Put commands and schemas in the relevant `specs/` reference, code
contracts beside the implementation, and dated measurements beside research in
`ops/research/`. Link to the source of truth instead of copying its contents.

An ADR explains a meaningful choice, its constraints and consequences. Keep it
short and link implementation plus verification. An RFD states a problem,
concrete sketch, open questions, risks and dated findings. Do not leave an
implemented design marked as an open proposal. Add each new record to this map.

This is the explicit 2026-12-05 documentation reboot. The old numbering and
superseded records remain in the
[pre-reboot revision](https://github.com/lgalabru/machine-trading/tree/20e39f1b/docs).
Bare record numbers inside historical task artifacts and dated source comments
refer to that pre-reboot series; their evidence is not rewritten by this cleanup.
Numbers in this new series are stable from here onward: supersede decisions
with a new record rather than silently reusing an identifier. The reboot
consolidates existing decisions; it does not claim new runtime capabilities.
Dated [research evidence](../ops/research/NOTES.md) remains available for provenance,
not as a second architecture manual.
