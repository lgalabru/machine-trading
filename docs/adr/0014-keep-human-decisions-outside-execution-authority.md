# ADR 0014: Keep human decisions outside execution authority

Status: accepted (2026-12-01)

## Context

Operators and supervisory agents need a shared vocabulary for human tasks,
alerts and decisions. A UI approval must not bypass the runtime's mandate
or fee authority. Sidecars consume core protocols without linking execution
implementations.

## Decision

We define bounded human inbox messages in `mtx-core` and re-export them from
`mtx-kit`. Hosts own authenticated delivery, persistence and presentation.
Decisions have explicit choices and expiry. An answer records human intent;
consumers still validate current execution authority before acting.

## Consequences

The primitive works without network or storage dependencies. It adds no work
to strategy steps. Hosts must provide durable deduplication and reject stale
or conflicting responses. It does not supply an MCP transport.

## References

- [Human interaction](../DESIGN.md#human-interaction)
