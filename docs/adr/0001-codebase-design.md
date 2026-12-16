# ADR 0001: Codebase design

Status: accepted · Living design
Updated: 2026-12-15

## Context

MTX shares trading semantics across benchmark, Studio and live execution.
If each consumer implements its own policy or imports another consumer's
orchestration, behavior drifts and small changes require whole-system tests.
A crate boundary should express an independent responsibility, not a folder
size or a product label.

## Decision

We use an acyclic dependency graph. Independent consumers do not depend on
one another. They compose shared lower-level libraries through explicit
interfaces. We permit necessary foundation dependencies; we do not require
zero dependencies between all workspace crates.

- Keep economic types, mandate rules and state transitions independent of
  chain clients, UI, processes and storage. Do not add Solana SDK types to
  `mtx-core` to satisfy one adapter.
- Put protocol parsing, instruction construction and chain access behind
  narrow adapters. Inject transport, observations and policy inputs instead
  of reading global configuration inside reusable logic.
- Keep host authority outside strategy code. Applications choose and wire
  dependencies; reusable libraries do not import the CLI or discover callers.
- Add a dependency only for a demonstrated requirement. Prefer an existing
  abstraction or a small standard-library implementation. Gate optional
  venue, live and host capabilities with features. Check minimal builds as
  well as the feature combination that uses the new dependency.
- Name each dependency of the crates under `crates/` once, in the root
  manifest's `[workspace.dependencies]`: the version and the features every
  user shares. A crate inherits the entry and adds only its own features, so
  a minimal build stays minimal. The task image's SDK workspace
  (`/opt/mtx/sdk`) carries the same table: `bench/image/Dockerfile` appends
  the root manifest's `[workspace.package]` and `[workspace.dependencies]`
  to `bench/image/sdk-workspace.toml`, so those two tables stay last in the
  root manifest. Bots (`bots/`, `bench/`) are the exception: a bot is a
  folder that also builds outside the workspace, so it names the kit by
  path and its few other dependencies by version.
- Keep the SDK's own tree small: every dependency of `mtx-core`, `mtx-kit`
  and `crates/addons` is compiled into every bot. A few lines in the SDK
  replace a crate for a small job: `mtx_core::variants!` lists a closed
  set's variants, exhaustive by construction (in place of strum's
  `EnumIter`); `mtx_core::dec!` builds a `Decimal` literal in a const (in
  place of `rust_decimal_macros`); `mtx_kit::base58` reads and writes
  Solana's base58, bounded by a v1 transaction (in place of `bs58`).
  Replace a dependency test-first: pin its behaviour in tests against the
  crate, commit, then swap the implementation under the same tests.
- Compose capabilities instead of growing a universal interface. Shared
  mechanisms have one implementation; venue-specific behavior stays at the
  edge. Closed sets use enums, external identifiers remain explicit values.
- Bound work, allocation, retries and I/O. Validate external input and handle
  expected failure explicitly. Assert internal invariants. Use integer or
  decimal accounting with explicit units and checked arithmetic.
- Test pure rules with deterministic inputs. Test adapters at their boundary,
  then exercise real programs with pinned fixtures. Include rejection,
  timeout, cancellation, corrupted evidence and restart cases. A mock passing
  cannot establish protocol parity. Measure before claiming an optimization.
- Keep reusable infrastructure and synthetic examples public. Private
  strategies, wallet identities, allocations and deployment evidence remain
  in operator repositories.

## Consequences

Some code duplication is removed by extracting a shared rule, not by adding a
back-edge between applications. Extraction needs at least a concrete shared
contract, not a speculative framework. Reviewers should reject dependencies
that make lower layers aware of their consumers. This record sets design
rules; it does not claim the existing code is free of architectural debt.

## Implementation and verification

The current dependency map and change checklist are in the
[documentation hub](../README.md#crate-boundaries). Manifests are authoritative:
[`core`](../../crates/core/Cargo.toml), [`kit`](../../crates/kit/Cargo.toml) (and its
crates in [`crates/addons`](../../crates/addons)),
[`runtime`](../../crates/runtime/Cargo.toml), [`grader`](../../crates/grader/Cargo.toml).
Use the [verification matrix](../README.md#verify-a-change) before review.
