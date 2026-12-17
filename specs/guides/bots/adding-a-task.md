# Guide: adding a benchmark task

Status: authoring reference

A task tests one trading decision under a documented execution and scoring
contract. A copied folder is the beginning of implementation, not evidence
that a new venue works or that its scores are meaningful.

Use the repository's
[trading-task-design skill](https://github.com/lgalabru/machine-trading/blob/main/skills/trading-task-design/SKILL.md),
[complete task contract](https://github.com/lgalabru/machine-trading/blob/main/skills/trading-task-design/references/task-process.md),
and [pre-publication checklist](https://github.com/lgalabru/machine-trading/blob/main/skills/trading-task-design/references/review-checklist.md).
The [trading-task-guide skill](https://github.com/lgalabru/machine-trading/blob/main/skills/trading-task-guide/SKILL.md)
covers teaching material. These are existing shared procedures, not separate
rules introduced by this page.

## Start from the right execution model

Authoring runs on any platform; playing the anchor digests
(`mtx task sync --anchors`) needs Linux.
Use `mtx task new --help` from a development build with the `generate` feature
(the default). `mtx mcp` offers the same interview through `create_task`.

| Base | Copies | Appropriate starting point |
| --- | --- | --- |
| `shocks` | `flash-crash-nvda` | Directional trading through price shocks |
| `making` | `market-making-cbrs` | Quoting against grader-run counterparties |
| `arbitrage` | `backrun-sol-usdc` | Atomic spot cycles, component anchors and trigger steps |

The arbitrage base retains the source snapshot, old generator and source
venue contract until the author replaces them. It creates a reference copy
and an informed-bot placeholder, empty practice directory and unfinished
design. It neither creates a new adapter nor produces calibrated anchors.

A synthetic research starting point for the proposed prop-AMM family:

```sh
mtx task new \
  --name propamm-arbitrage-sol-usdc \
  --title 'Prop-AMM arbitrage' \
  --base arbitrage \
  --summary 'Research atomic SOL/USDC cycles against a proprietary market maker.' \
  --thesis 'sizes executable cycles and abstains when costs or stale quotes erase the edge' \
  --wins 'verify both legs, account for costs, enforce final settlement' \
  --loses 'trade every mid-price gap with a fixed clip' \
  --regimes 'fresh gaps, gaps inside costs, thin inventory and unavailable quotes; odds require calibration' \
  --max-position 9 \
  --max-drawdown-usd 100 \
  --hidden-sessions 72
mtx task status propamm-arbitrage-sol-usdc
mtx task guide definition.thesis-and-design
```

The cap and loss limit above are explicit illustrative inputs, not calibrated
recommendations or a replacement for the atomic inventory mandate. Choose
actual limits from the task's collateral and accounting. The scaffold is
intentionally unready and is not added to the published benchmark by this PR.

## The checklist

- [ ] **Define:** identify the position, venue mechanism and decision. Write
  the skill thesis, costs, losing cases and observable signals in the design
  record. Inventory existing contracts and unsupported behavior.
- [ ] **Prove execution:** pin binaries and state, use synthetic traders, run
  offline, test both directions and reconcile on-chain balances. Cover rejected,
  no-op, partial and unavailable-exit cases as applicable.
- [ ] **Enforce:** map every mandate rule to measurement and audit. Test both
  sides of each boundary. Distinguish transaction rollback from post-trade audit.
- [ ] **Teach:** publish mechanics, worked gains/losses, units, risks and mandate
  limits. Test interactive examples and label simulation limits.
- [ ] **Generate:** implement an independent seeded family, including adverse
  and quiet cases. Remove inherited generator and snapshot assumptions.
- [ ] **Calibrate:** freeze reference and informed anchors under identical
  costs and constraints. Add blind baselines, exploits and paired controls.
- [ ] **Evaluate:** run readiness and scoring gates, fresh hidden sets, model
  trials and uncertainty checks. Inspect winning bots for structural leaks.
- [ ] **Publish:** pin images, check task/anchor fingerprints on the required
  platform, verify isolation and instructions, and include the task in the
  release only after its gates pass. Deployment is separate evidence.

`mtx task status <name>` returns typed steps and a next action;
`mtx task guide <phase.step>` explains that action. Use the exact identifier
reported by status. `mtx gates --help` describes the readiness command.
Never mark an infrastructure failure as a measured zero-performance result.

## First prop-AMM task: what remains

The [BisonFi/HumidiFi profile](../../venues/propamm.md) lists adapter and fixture
gaps. Begin with one PMM/AMM pair per session, cover both PMMs before claiming
both supported, and reuse [spot accounting](../../positions/spot.md).
Do not treat upstream scenario overrides as a quote or swap adapter. Explicitly
prove BisonFi's zero-output success and HumidiFi's stale rejection paths.

Public protocol fixtures, reference strategies and benchmark results belong in
mtx. Production signals, bidding policy, allocations, wallet identities and
operator deployment evidence belong in the operator's private repository.
