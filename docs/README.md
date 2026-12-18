# Working in MTX

MTX is public infrastructure for developing, evaluating and running trading
strategies. Start here when changing the project. Read the relevant decision,
follow its implementation links, then verify the behavior in code and tests.
A proposal is not an implemented capability, and a passing simulation is not
permission to trade a funded wallet.

## Read the theme that owns your change

ADRs are maintained architecture documents, one per major theme. Read the
end-to-end flow and its limits before changing an implementation detail.

| Theme | What it owns |
| --- | --- |
| [0001: Codebase design](adr/0001-codebase-design.md) | Dependency direction, minimal dependencies, composability, public/private ownership and testing rules |
| [0002: Shared trading contracts](adr/0002-shared-trading-contracts.md) | Positions, market/venue boundaries, capabilities and atomic composition |
| [0003: Strategy lifecycle](adr/0003-strategy-lifecycle.md) | Source → component → research/evaluation → configured execution → holds, finality and recovery; operator feed sources, routes, senders and inclusion policies; pending intents ([guide](../specs/reference/pending-intents.md)) |
| [0004: Mandate and authority](adr/0004-mandate-and-authority.md) | Policy scope, evidence, shared budgets and who may authorize actions |
| [0006: Benchmark methodology](adr/0006-benchmark-methodology.md) | What is measured, private draws, anchors, scoring, aggregation, uncertainty and costs |
| [0007: Evaluation lifecycle](adr/0007-eval-lifecycle.md) | Task readiness, artifact capture, verification, bounded sessions, caches, checkpoints and regrading |
| [0008: Benchmark automation](adr/0008-benchmark-automation.md) | Worker canaries, orchestration, drain/resume, resource profiles, release identity and public readback |
| [0010: Studio research loop](adr/0010-studio-research-loop.md) | Workspace, composer, validation, execution/display and local access boundaries |
| [0011: Prediction market support](adr/0011-prediction-market-support.md) | Product semantics, Forecast choice/coupling, executor and viewer, extension work and end-to-end tests |
| [0012: Perpetual support](adr/0012-perpetual-support.md) | Product semantics, Phoenix choice/coupling, simulation/live boundaries, second-venue work and Studio tests |
| [0013: Agent tools over MCP](adr/0013-agent-tools-over-mcp.md) | The `mtx mcp` toolsets (task authoring, bot development), their crate boundary, typing, errors, elicitation, limits and what the bot tools may show |

Start with methodology for **what a score means**, evaluation lifecycle for
**how one artifact is assessed**, and benchmark automation for **how a run is
operated and published**. Strategy lifecycle explains **what can happen to a
strategy**, while mandate/authority defines **what it is allowed to do**.
This separation keeps each fact owned by one document.

For a new benchmark task, use the [public task-author checklist](../specs/guides/bots/adding-a-task.md)
and the task-design skill it links. The [prop-AMM guide](../specs/guides/strategies/propamm-arbitrage.md)
explains the proposed BisonFi/HumidiFi task, with execution gaps tracked in
its [venue profile](../specs/venues/propamm.md).

## Crate boundaries

Dependency arrows below mean **depends on**, not runtime message flow.
These are direct internal library dependencies from the checked-in manifests;
feature and target conditions still apply.

| Crate | Direct internal dependencies | Boundary to preserve |
| --- | --- | --- |
| `mtx-core` | None | Shared economic vocabulary and pure policy; no chain clients or UI |
| `mtx-acp` | None | Coding-agent process protocol; no trading authority |
| `mtx-addon-kit` | `core` | The minimal strategy kit: the strategy interface, the general watches, the trading model, models, proofs and the component; with `solana`, token decoding and the decoders' shared pieces; with `chain`, the RPC and transaction layer and lending. No protocol; without `chain` no async runtime, and it builds for `wasm32-wasip2` |
| `mtx-addon-pyth`, `-orca`, `-raydium`, `-meteora`, `-pumpswap`, `-propamm`, `-openbook` | `addon-kit` (not every one), `addon-kit` (`solana`); `openbook` also `addon-pyth` | One external protocol each; no other protocol's code |
| `mtx-addon-phoenix` | `addon-kit`, optional `core`, `addon-kit` (`solana`), `addon-pyth`, `addon-openbook` | Phoenix Eternal and v1, the Phoenix watches, a perp's units from the metadata, the process runner |
| `mtx-addon-kamino`, `mtx-addon-pools` | `addon-kit`; `pools` also `addon-kit` (`solana`) and optional AMM crates | The Kamino watches; the pool watch over the AMM crates |
| `mtx-kit` | `addon-kit`, `addon-kamino`, `addon-phoenix`, optional others | The strategy SDK's facade: one dependency line, every path, every feature; no grader or application dependency |
| `mtx-runtime` | `core`, `kit` | Component hosting and execution authority; no benchmark or UI dependency |
| `mtx-grader` | `core`, `kit`, `runtime` | Simulation, evaluation and evidence; no CLI dependency |
| `mtx-mcp` | `core`, `grader` | MCP tools for coding agents: protocol, schemas and errors over library code; no CLI dependency (task authoring arrives through a port) |
| `mtx-cli` | `core`, `grader`, `mcp`, optional `kit`, `acp` | User-facing composition, commands and Studio |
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
| Perpetuals | [Phoenix program checks and Studio walkthrough](adr/0012-perpetual-support.md#implementation-and-automated-verification) |
| Forecast | [Protocol checks](../ops/research/jupiter-forecast/README.md) plus [Studio walkthrough](../specs/venues/jupiter-forecast.md#test-the-studio-flow) |

Task fingerprints hash files only, so `mtx task sync` writes them on any
platform; only `mtx task sync --anchors` (playing the anchor digests) needs
Linux. Full tests may require snapshots, toolchains or local validators; report what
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
| [0003: Research harness](rfd/0003-strategy-research-harness.md) | Tool interface adopted in ADR 0013; open: which tools and loop changes improve held-out strategy quality? |
| [0004: Task evidence](rfd/0004-task-evidence-lifecycle.md) | How does readiness survive, or become stale after, a revision? |
| [0005: Competition formats](rfd/0005-competition-formats.md) | Which event should we build and what fairness rules does it require? |
| [0006: Operator intake and routes](rfd/0006-operator-intake-and-routes.md) | Adopted in ADR 0003; open: can a non-geyser source send account writes safely? |
| [0007: Pending intents](rfd/0007-pending-intents.md) | Adopted in ADR 0003; open: oracle decoding, and what view book and lending predictors share |
| [0008: Same-slot reactive execution](rfd/0008-same-slot-reactive-execution.md) | Token pairs, priority delivery and run end adopted in ADR 0003; open: predicted-state execution, pool discovery, long-tail venues |
| [0009: Proving strategy invariants](rfd/0009-proving-strategy-invariants.md) | Adopted into ADR 0003: strategies as pure steps over exact units, proved with Kani. |
| [0010: Strategies in Lean](rfd/0010-strategies-in-lean.md) | Parked: could a strategy be written and proved in Lean, compiled to sBPF with lean-svm? |
| [0011: Pure strategy components](rfd/0011-pure-strategy-components.md) | Can the strategy world drop `rpc`, with the host reading the declared watches? |
| [0012: Execution arena](rfd/0012-execution-arena.md) | Step 1 built (`mtx arena`: up to 20 strategies in one amm session); open: does the arena rank them as mainnet would? |
| [0013: Inclusion policies](rfd/0013-inclusion-policies.md) | Strategies' own submissions honoured live, default and native policies adopted in ADR 0003; open: richer context, live fates for learning, ranking submissions in the arena |
| [0014: world.xyz prediction markets](rfd/0014-world-prediction-markets.md) | How should mtx replay, benchmark and trade world.xyz's 15-minute markets on the generic prediction path? |

## Maintain themes, not a stream of mini-ADRs

`docs/` contains this hub, living architecture themes in `adr/`, and unresolved
proposals in `rfd/`. **Update the existing theme in the same change as the code.**
ADRs are improvable current-state documents, not an append-only decision journal.
Git preserves old wording and rationale. A small new feature, bug fix, cache or
resource adjustment does not justify another ADR.

Before creating a document:

1. Find the theme that owns the behavior. Update its flow, rationale, dependency
   boundary, limitations and verification steps. Remove obsolete claims instead
   of appending a contradictory dated paragraph.
2. For a substantial reversal, explain the former choice and the reason for the
   change briefly in that theme. Keep the current behavior clear. Use the commit
   history for detailed chronology.
3. Create a new ADR only for a distinct durable theme that cannot fit coherently
   in an existing one. Add it to the table above. Identifiers stay stable; numbers
   retired through consolidation are not reused.
4. Use an RFD for genuinely unresolved alternatives and measurable questions.
   When settled, fold the accepted design into its owning ADR and mark the RFD
   adopted with that link. Do not automatically create an ADR for every RFD.

Each theme explains scope, current design, why it was chosen, end-to-end flow,
implementation entry points, trade-offs, gaps and verification. A venue-support
ADR also defines the product, explains the venue choice, identifies coupling,
shows what a second venue needs, and covers Studio plus automated/manual tests.
Use enough detail to make the theme useful; no arbitrary one-page limit.

Exact commands, schemas and large procedural checklists stay in the relevant
`specs/` reference. Dated measurements stay beside research in `ops/research/`.
Link those sources without duplicating their full contents. This README is the
navigation glue, not another architecture manual. Keep `Updated` dates honest.
The local `design-docs` skill follows these same living-theme rules.

The 2026-12-05 reboot's earlier records are preserved in the
[pre-reboot revision](https://github.com/lgalabru/machine-trading/tree/20e39f1b/docs).
Bare record numbers in historical task artifacts and dated source comments refer
to that old series. In the new series, 0005 was folded into strategy lifecycle
and 0009 into benchmark automation. Consolidation changes the documentation map,
not measured benchmark evidence or runtime capabilities.
Dated [research evidence](../ops/research/NOTES.md) supplies provenance, not a
second architecture manual.
