# The Desk: allocate a simulated treasury across fixed agents

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

Players hire, fund and retire trading agents. [Sidecar control](../sidecar.md)
already exposes add, upgrade, pause, resume, mandate and removal patterns.
[Shared risk](../rfd/0009-shared-execution-risk.md) proposes broader capital
reservation, while [implemented design](../DESIGN.md) distinguishes fee controls
from complete portfolio accounting. Neither establishes a tournament treasury
or a twelve-market simulation with all actor types supported.

## Recommended revision

Start with four desks, three markets and at most four agents per desk. Supply a
fixed roster of public reference strategies, compiled as Wasm components. Each
agent has a separate simulated seat; a desk treasury allocates play capital to
it. Human players compete in allocation and timing without requiring continuous
LLM inference. A later variant may let an orchestrator agent issue the same
commands under the same budget.

Run desks on matched independent worlds first. This makes comparing allocations
possible without also designing inter-desk price impact. The roster must expose
clear strengths and weaknesses in rehearsal. Do not assume every reference is
profitable in every regime or suitable as a hireable role.

## Missing reusable mtx work

Add simulation lifecycle commands bound to match, desk, command sequence and
expected state version: hire, allocate, retire and status. Reuse live lifecycle
semantics where appropriate, but do not expose the live socket to players.
Hiring atomically reserves capital and starts a seat. Failure returns only
capital proven unused. Retirement first stops new orders, cancels resting orders,
and unwinds or transfers the position under a declared rule before releasing
capital. A paused strategy can still own resting orders and exposure.

Add desk accounting in integer quote units: free treasury, assigned cash,
reserved order capital, realized cashflows, liabilities, accrued wages and
marked positions. Internal transfers change attribution, not total equity.
Consolidate each asset once. Missing valuation makes the score unavailable,
not zero. Wages accrue by simulation time, never backend processing delay.
Reserve the next wage before allowing a new hire; define insolvency as a
terminal desk state with orderly cancellation, not deletion of its positions.

Keep strategy-local mandates and add a desk-level capital admission boundary.
Concurrent allocation commands cannot spend the same treasury. Persist commands
and ledger events before exposing updated standings. Use the broader risk RFD
for reusable reservation concepts, but do not claim this simulated ledger closes
the live portfolio launch gates.

## Application responsibilities

Bot Shot owns the roster menu, role labels, player controls, wage schedule and
broadcast. mtx takes caller-supplied synthetic policies and limits. Production
allocations and private operator policies do not enter public examples.

## Acceptance and open questions

Test concurrent hires with insufficient capital, duplicate retire commands,
partial liquidation, stale prices, wages across pause/resume and restart during
allocation. The sum of all seat balances plus treasury and recorded costs must
reconcile to desk equity. Compare idle, fixed-allocation and reactive baselines.

## Risks and next experiment

The game may reward discovering one dominant agent rather than allocation.
Rehearse regime changes and role specialization with a fixed roster before
building the human interface. Add shared inter-desk markets only after the
accounting and independent-world game are stable.
