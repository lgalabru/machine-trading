# ADR 0003: Run strategy components behind a host authority boundary

Status: accepted (2026-12-05)

## Context

A submitted strategy is untrusted code. Benchmark and live hosts need the same
strategy interface without granting it the host's wallet or simulator powers.

## Decision

We run WebAssembly components through `mtx-runtime`. The host supplies the
permitted observations, enforces resource limits and interprets proposed
orders. Venue adapters and guarded transports execute approved actions.
A strategy may use fitted models or hand-written logic within its task limits;
its implementation shape is not a substitute for a mandate.

Benchmark verification owns hidden state and generation authority. The reduced
agent CLI excludes host and generator capabilities through build features.
Studio's local coding agent is a different trust boundary: it edits a local
workspace with the user's configured credentials.

## Consequences

A component build or practice success proves neither a hidden-set score nor
live readiness. Native process sessions have different isolation and identity
properties; checkpoint and cache support must not silently assume equivalence.

## Implementation and verification

Read [`host.rs`](../../crates/runtime/src/host.rs),
[`runtime`](../../crates/runtime/src/lib.rs), [`CLI features`](../../crates/cli/Cargo.toml)
and [writing a bot](../../specs/guides/bots/writing-a-bot.md).
Check the reduced agent build and the runtime's failure-path tests.
