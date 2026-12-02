# ADR 0015: Bound live pool execution to atomic round trips

Status: accepted (2026-12-01)

## Context

Shadow pool hosting does not establish funded execution safety. Independent
legs can leave intermediate exposure. An exact-input instruction can permit
partial fills, as recorded in [RESEARCH](../RESEARCH.md#atomic-amm-completion-semantics-2026-12-01).

## Decision

We expose an explicit USDC-settled profile with an exact-output first leg
and a Raydium exact-input closing leg. Host-built instructions, zero price
limits, identical intermediate amounts, integer return bounds and a single
atomic transaction are mandatory. Only classic SPL tokens are supported.
We serialize unresolved sends per wallet and journal run limits alongside
fee reservations. Setup establishes accounts and funding before execution.
See [DESIGN](../DESIGN.md#funded-atomic-pool-round-trips).

## Consequences

This excludes other settlement assets, token extensions, partial closing
fills and simultaneous wallet sends. Finalized inventory can throttle
throughput, intentionally bounding this initial live profile. Private
operators retain strategy selection and sizing. No new-run reset exists;
accounting history cannot be deleted to regain submission authority.
