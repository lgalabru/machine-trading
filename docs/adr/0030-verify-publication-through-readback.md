# ADR 0030: Require public readback before accepting a benchmark publication

Status: accepted (2026-12-04)

## Context

Uploading a package left Prime evaluations stale. Independent labels and README
updates drifted across registries. Repeated pushes cancelled Pages exports,
leaving the public viewer behind successful uploads. See the publication
follow-up in [RESEARCH](../RESEARCH.md#benchmark-publication-acceptance-follow-up-2026-12-04).

## Decision

We commit one version plan and accept publication only after reading back all
five stages: immutable source, Harbor, Hugging Face, Prime and Pages. We retain
atomic stage receipts, but never use an old receipt to skip remote validation.
Repairs reuse existing evaluations and preserve immutable measured evidence.
The workflow runs inside the existing protected publication environment.

We cache immutable viewer data and refresh HTML separately. In-progress Pages
deployments finish before the newest pending deployment starts. The flow and
repair boundaries live in [DESIGN](../DESIGN.md#benchmark-publication-acceptance).

## Consequences

A registry or deployment delay can make acceptance fail after an upload succeeds.
That failure is intentional and retryable. New releases require a version plan.
Conflicting immutable packages require a new documentation revision or an
explicit evidence correction. This does not schedule distributed benchmark work
or establish Prime execution parity from imported results.
