# ADR 0013: Prepare inventory inside deployment

Status: accepted (2026-12-01)

## Context

Installing a component does not establish that its wallet holds the assets it
needs. Treating setup as strategy code would expose acquisition authority to a
guest and make restart recovery depend on that guest's behavior.

## Decision

We make setup a host-controlled sub-step of deployment. A versioned mandate
states explicit authority and desired inventory. The host constructs a separate
bounded acquisition, reserves its maximum spend durably, and reconciles its
signature before planning another. A dedicated lifecycle hold gates execution.
The operator chooses assets, amounts and allowed routes. MTX implements reusable
checks, construction, transport and confirmation.

## Consequences

Setup adds slow control-plane work and a small durable ledger, with no network
calls added to strategy steps. Native bootstrap funds remain necessary. Unknown
outcomes block progress. Initial adapters support direct standard-token AMM
acquisitions into the wallet, not arbitrary venue provisioning. The existing
live-venue guards remain independent.

See [Deployment setup](../DESIGN.md#deployment-setup) and
[the wire contract](../CONTRACTS.md#deployment-setup).
