# RFD 0003: Evaluate better research tools separately from model adaptation

State: discussion
Authors: MTX maintainers · Started: 2026-12-05

## Problem

Benchmark failures can come from missing tools, poor experiment selection or
model behavior. Changing all three together makes an improvement uninterpretable.

## Sketch

Start from observed failed trajectories. Add bounded tools for inspection,
strategy checks and experiment comparison. Evaluate tool changes, agent-loop
changes and selection policy independently. Keep final hidden evaluation separate
from practice exploration. Attempt model adaptation only after the environment
has stable interfaces and reproducible evidence.

## Open questions

- Which repeated failure is caused by tooling? Classify saved trajectories
  before selecting an intervention.
- Does the intervention improve held-out outcomes at matched token/time budgets?
  Use fresh private draws and retain failures, costs and artifact identity.
- Does model adaptation add value beyond the improved harness? Compare against
  that baseline without reusing the evaluation set for training or selection.

## Risks

More practice can overfit the family. Better selected attempts can masquerade
as a better model. Provider usage gaps can invalidate cost comparisons.

## What we learned

2026-12-05: The [harness](../../bench/harness/README.md) is implemented infrastructure;
this experiment is not a deployed adaptation service. The earlier Strands and
Ergo studies remain in [research evidence](../../ops/research/NOTES.md).

2026-12-13: The tool interface is adopted in [ADR 0013](../adr/0013-agent-tools-over-mcp.md):
`mtx mcp --tools bot` serves read-only, typed tools over the practice set and
practice runs' sessions to any MCP client, so "hermes with these tools" and
"hermes alone" differ only by the tools. No run has used them yet; the
question of whether they improve held-out outcomes is still open, and loop
changes (hooks, enforced journals) remain a harness's, outside MCP.
