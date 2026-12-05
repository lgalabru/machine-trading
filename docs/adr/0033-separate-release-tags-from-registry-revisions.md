# ADR 0033: Separate release tags from registry revisions

Status: accepted (2026-12-04)

## Context

ADR 0019 tied product versions to Harbor's numeric revision. That produced a
`17.0.0` source archive for the intended public benchmark `0.17.0`. Documentation
patches then advanced registry revisions without new evaluations. The old check
would reject a valid `0.18.0` tag and selected leaderboard files by major number.

## Decision

We use semantic release tags independently of registry revision counters. The
release manifest explicitly names its leaderboard file. Publication validates
the requested tag and all task digests, not equality with Harbor's revision label.

The historical source remains `17.0.0`. The publication plan maps it to benchmark
`0.17.0` and documentation packages `0.17.1`. New benchmark and source versions
must match. Package documentation may advance without relabeling measured runs.
See [release identity](../DESIGN.md#release-identity) and
[ADR 0030](0030-verify-publication-through-readback.md).

## Consequences

Old archive addresses and evidence hashes remain valid. Registry revision,
source release, benchmark label and documentation package are explicit fields.
A patch package is not a new benchmark result. Release tests must reject wrong
tags and task hashes while accepting a differing registry revision counter.
