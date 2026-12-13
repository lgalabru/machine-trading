# The complete task contract

Start here before `create_task`. A task is a reproducible test of a trading
decision plus the teaching material and execution contracts needed to
interpret its score. Copying a task folder is only scaffolding.

## Deliverable matrix

Record each row in the task's design record as existing coverage, new work
or not applicable with a reason. Link files and tests, not a check mark alone.

| Concern | Required evidence |
| --- | --- |
| Thesis | Observable information, decision, source of gains, costs and losing regimes |
| Position | Economic claim or obligation, units, valuation and settlement; existing position profile or new accounting work |
| Market and venue | Interaction mechanism, account identity, supported actions, prices, fills and unsupported modes |
| Mandate | Every rule mapped to a measurement and audit; boundary and refusal tests; unsupported requirements rejected |
| Execution | Pinned programs and state; quote/build/submit/confirm/reconcile parity; restart and unavailable-exit cases |
| Teaching | Position and strategy guides with explicit market mechanics, or reviewed reuse; worked examples, costs, risks, mandate mapping and tested labs |
| Family | Seeded draws, justified odds, adverse and quiet regimes, no-tells audit and independent valuation |
| Strategies | Frozen public reference and informed anchors, blind baselines, exploits and control pairs |
| Evaluation | scoring gates, ladder order, uncertainty, agent runs, leakage review, reproducible artifact identities |
| Publication | Agent instruction, README realism limits, site links, registry, image isolation and release checks |
| Deployment | Separate evidence for the exact strategy, runtime, mandate and task revisions; never inferred from evaluation |

Use [the concept definitions](../../../specs/concepts.md). Swapping through an
AMM changes spot inventory; LP provision creates a different claim. Receiving an
LST and waiting for a withdrawal are different positions. Market-making is a
strategy, not an instrument profile. A component action tag is not support proof.

An existing position on a new venue usually needs a venue adapter and profile,
not a new mandate version. Add mandate semantics only when an outcome cannot be
expressed by current fields. Update schema, reader, validation, measurement,
enforcement, examples and compatibility tests together. Quote-age checks do not
become mandate fields merely because a new venue needs them.

The public [authoring checklist](../../../specs/guides/bots/adding-a-task.md)
explains the CLI/MCP workflow. For atomic spot cycles, `arbitrage` starts from
`backrun-sol-usdc`; it preserves component anchors but does not implement a
new venue. The [prop-AMM profile](../../../specs/venues/propamm.md) lists
the evidence required before a BisonFi/HumidiFi family can be calibrated.

## Order of work

1. Inventory support and write the thesis and design record. When an idea is
   unsettled, record it in an RFD. Do not fabricate regime odds or allocations.
2. Close execution and measurement gaps. Prove the protocol path on a pinned
   fork before building a benchmark around it. This does not authorize mainnet.
3. Write or extend guides with `skills/trading-task-guide/SKILL.md`. Use their
   examples to expose unclear units, impossible promises and missing semantics.
4. Scaffold only from a compatible base. The current `shocks` and `making`
   bases are Phoenix tasks. Do not publish their generator under a PumpSwap name.
5. Implement and calibrate family, anchors, mandate and failure cases together.
   Follow scoring checklist in `specs/reference/development.md` and run the release gates.
6. Record exact revisions and evidence. Open a PR describing capabilities and
   remaining gaps. Complete publication and deployment reviews independently.

## What the tooling establishes

`TaskStep` contains definition, implementation, evaluation and publication
sub-enums. Every step has an exhaustive guide. CLI names are phase-qualified,
for example `implementation.reference-strategy`; MCP takes a phase/step object.
`StepState` remains a closed enum.
`done` means the existing file check passed. `manual` means a review cannot be
inferred from files. Mandate coverage, teaching quality, ladder runs, agent trials and execution
parity require review; a placeholder file must not promote them. Deployment
evidence lives in the separate operating lifecycle, not this checklist.
`task status` suggests unfinished file work first, then manual reviews.

Gate reports show manual reviews as `not_run`. Their aggregate pass flag means
no automated failure, not that every manual review passed. Gate reports now
make this explicit with `verdict: incomplete` until all checks are resolved.

The current tool does not persist review decisions or verify evidence freshness.
Do not call that limitation a completed lifecycle engine. The proposal is
[RFD 0004](../../../docs/rfd/0004-task-evidence-lifecycle.md).

## PumpSwap as the forcing example

RFD 0011 and its proposed venue profile are design evidence. The six synthetic
mandate tests prove existing audit semantics only. The bounded-token-entry guide
is an operator explanation, not yet a complete instrument/strategy teaching lab.
No PumpSwap adapter, round-trip fixture, evaluated family or deployment is proved.

Before promotion, fill those gaps in order. A fork sell test cannot stand in for
a buy/sell lifecycle. A guide cannot imply an implemented feature, and a mainnet
success cannot repair a leaky benchmark. Keep operator records outside mtx.

## Model new choices in types

Use an enum for a closed set and group variants by their execution domain.
Keep wire conversion at the boundary. Prefer `ScoringPlan::Headline` to a
boolean combined with a freely chosen ceiling. Prefer `AuditOutcome` to
calling both a missing measurement and a measured excess a breach.

A submitted transaction is not execution evidence. An incomplete gate report
is not a passed review. Add failure-path tests for these distinctions when a
new task requires new infrastructure, and update the relevant contract in `specs/contracts/` before
changing the public shape. Follow `specs/reference/scoring-migration.md` for the one
supported scorer; do not add another scoring implementation for a new task.
