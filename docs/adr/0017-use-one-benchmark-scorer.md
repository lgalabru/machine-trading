# ADR 0017: We support one benchmark scorer

Status: accepted (2026-12-01)

## Context

The experimental benchmark's seven checked-in tasks use the informed-anchor
formula, but the CLI still defaults to an older reward formula. Versioned
names and a boolean headline switch preserve incompatible combinations.
A caller can request a headline with a diagnostic ceiling, and a report
consumer can mistake a fallback reward for the requested score.

## Decision

We retain one formula and distinguish purpose with `ScoringPlan::Headline`
and `ScoringPlan::Diagnostic(Ceiling)`. Headline scoring is the default and
requires informed anchors. Diagnostic scoring may use analysis ceilings.
There is no legacy reward implementation or silent report migration.

We retain the scoring-spec hash to identify formula and parameter changes.
The [design](../DESIGN.md#one-benchmark-scorer) describes the flow. The
[migration guide](../reference/scoring-migration.md) names the breaking interfaces.

## Consequences

Scripts, report readers and Rust callers must migrate together. Historical
reports cannot be rescored through an old implementation in this release.
A failed headline publishes no score. A failed diagnostic may retain raw
session evidence, explicitly marked unscored, for anchor analysis.
