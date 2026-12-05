# ADR 0009: Accept releases only after identity checks and public readback

Status: accepted (2026-12-05)

## Context

A successful upload can coexist with stale evaluations, an empty leaderboard
or a Pages deployment showing another release.

## Decision

One version plan names source, benchmark, documentation packages and explicit
leaderboard files. Semantic release tags are independent of registry counters.
The historical source `17.0.0` maps to benchmark `0.17.0` and documentation
packages `0.17.1`; new benchmark and source versions match.

Accept publication only after reading back source integrity, Harbor, Hugging
Face, Prime and Pages. Stage receipts support restart but cannot skip fresh
remote validation. Repairs preserve measured evidence and reuse evaluations.
Documentation-only packages do not create new benchmark results.

## Consequences

Publication may remain incomplete after a successful upload. Conflicting
immutable packages need an explicit correction or new documentation revision.
Imported Prime results do not prove Prime execution parity. Missing costs and
failed attempts must remain distinguishable in the public viewer.

## Implementation and verification

Read [`ops/publication`](../../ops/publication),
[`verify.py`](../../ops/publication/verify.py),
[publication operations](../../specs/reference/development.md#accept-a-benchmark-publication)
and [release checks](../../bench/check_release.py).
Check public data and labels, not only workflow exit codes.
