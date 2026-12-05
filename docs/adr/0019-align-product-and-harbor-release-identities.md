# ADR 0019: Align product and Harbor release identities

Status: superseded by [0033](0033-separate-release-tags-from-registry-revisions.md)

## Context

Harbor dataset revision 16 exposed `16.0.0` but carried our `0.14.0` tag.
The repository prepared `0.15.0`, and the CLI reported its inherited Cargo
version `0.1.0`. These labels obscured which tasks and binaries a run used.
No full 0.15 benchmark or 0.15 dataset had been published.

## Decision

We skip unpublished 0.15 and 0.16 and use product version `17.0.0` for the next
Harbor dataset revision, CLI binary, task metadata, image tags and leaderboard.
`bench/release.toml` records this version and the independent Rust, Harbor and
Hermes pins. CI and release entry points reject disagreement. See
[Release identity](../DESIGN.md#release-identity).

Publication tags the uploaded content directly. It verifies the registry revision
and task hashes before a benchmark can use it. Leaderboards bind to an immutable
dataset digest. The unused 0.15 leaderboard becomes private and is replaced.

## Consequences

Historical tags and results retain their original meanings. Future product
releases follow Harbor's dataset revision sequence. External tool versions and
library API versions remain independent; they are not renamed to suggest
upstream releases that do not exist.
