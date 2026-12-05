# ADR 0035: Admit offline prediction trades from simulated balances

Status: accepted (2026-12-04)

## Context

The prediction widget accepted recorded evidence, while Studio's authoring
instructions assumed Phoenix perps. Running an agent-authored Forecast plan
requires enforcing its policy before execution, not merely displaying a
compliant historical example. Price arithmetic alone cannot establish exact
post-trade token balances.

## Decision

We separate executable prediction plans from replay evidence. A venue adapter
validates its supported fixture and policies. The local executor simulates
each trade, supplies the resulting account observations to MTX's shared
mandate auditor, and binds one admission to that exact transaction. It checks
confirmed balances and repeats the experiment on a fresh local Surfpool.
Studio routes both plans and measured results to the prediction market view.

## Consequences

We reuse policy semantics rather than implement another risk engine in Python.
Unsupported evidence requirements refuse execution. First use needs the
pinned Surfpool build toolchain. The adapter remains offline and cannot
interpret arbitrary event descriptions as new issuer contracts. Live routing
and prediction strategy components require separate implementations.

See [design](../DESIGN.md#authored-prediction-execution),
[contracts](../CONTRACTS.md#authored-prediction-scenarios) and
[research](../RESEARCH.md).
