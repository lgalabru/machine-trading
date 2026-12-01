# ADR 0011: Reserve a host-only exit capability

Status: accepted (2026-12-01)

## Context

A shared hold could prevent cancellation, and ordinary orders could consume every
fee and pending slot. Letting a strategy mark arbitrary transactions as exits
would turn the emergency path into a way around admission controls.

## Decision

The runtime gives a distinct capability only to trusted host cancellation and
native reduce-only builders. We reserve explicit fee and capacity headroom in
all scopes. Exit admission may bypass an operator hold, but not faults or total
limits. The capability shares ordinary evidence and durable accounting.
See [host exits](../DESIGN.md#host-exits-and-risk-holds) and
[Phoenix research](../RESEARCH.md#phoenix-host-exits-2026-12-01).

## Consequences

No additional refresh task or network call enters warmed admission. An operator
must size the reserve before live hosting; absent configuration refuses exits.
Confirmation and a subsequent position read replace submission acknowledgments
as host exit evidence. Venue conformance and full portfolio valuation remain
separate launch requirements. Rust capability separation is not an OS sandbox.
