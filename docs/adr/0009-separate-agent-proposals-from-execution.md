# ADR 0009: Separate agent proposals from execution authority

Status: accepted (2026-12-01)

## Context

A slow or probabilistic decision source must not become the mandatory transaction
risk gate. See [market-access research](../RESEARCH.md#market-access-controls-2026-12-01).

## Decision

We use a typed, asynchronous proposal interface and a deterministic gate with
explicit permissions, evidence identity, policy revision, sequence and expiry.
The [agent supervision design](../DESIGN.md#agent-supervision) defines the host's
persistence and execution responsibilities. Operator models and parameters stay
private. Public contracts contain no production choices.

## Consequences

A naive source and a model-backed source share one contract. A checked proposal
cannot bypass transaction risk, raise budgets, clear faults or resume trading.
The host must still provide durable sequence consumption and semantic validation.
This interface does not itself constitute a running autonomous trading service.
