# The Squeeze: resource-constrained trading rounds

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

The original game halves a GPU memory cap while eliminating low-PnL entries.
mtx can already run isolated strategies through the [Wasm host](../../crates/runtime/src/host.rs)
and evaluate them on [hidden scenarios](../../bench/tasks/README.md). The host
currently has fixed fuel and memory budgets. Wasm memory is not VRAM, and a
component replacement is not a GPU checkpoint loader.

## Recommended revision

Pilot a shrinking **strategy resource budget** competition. Teams submit a
bundle of Wasm components before the event, one per resource tier. Each ring
uses fresh matched scenarios and equal starting balances. Rank cumulative
normalized round returns, not remaining raw balances after unequal resets.
Drop the optional early-shrink multiplier initially: it introduces another
unvalidated scoring mechanism. This variant tests efficient trading code,
including small embedded models, rather than GPU model compression.

Use four tiers and eight entries for the first rehearsal. These bounds keep the
artifact matrix to 32 components. Tier budgets are explicit manifest values,
chosen after reference-bot measurements. Do not equate halving fuel or linear
memory with halving model quality. Reveal the next market only after the tier
artifact is frozen.

## Missing reusable mtx work

1. Add a validated resource profile to component instantiation: per-call fuel,
   total session fuel, aggregate linear-memory bytes and read/output caps.
   Existing defaults remain the benchmark profile. Caller profiles cannot
   exceed host hard limits, and the report records the effective limits.
2. Add a bundle preflight that loads every tier, checks interface versions and
   hashes all artifacts. A tier selection references a digest, never a mutable
   path. Preflight success does not excuse a later trap.
3. Add paired round evaluation and an aggregate result with explicit invalid,
   timeout, breach and void outcomes. Preserve raw economic results beside the
   competition ranking. An organizer failure voids the common round; an entry
   fuel exhaustion follows the published entry-failure rule.

For continuous rings, a later contract must cancel resting orders and account
for inventory before switching. The pilot's fresh sessions avoid pretending
that a model upgrade automatically migrates strategy state safely.

## Application responsibilities and original format

Bot Shot owns the countdown, tier choice, eliminations and standings. To retain
VRAM as the defining constraint, add an isolated external GPU runner and the
[Fine Print decision adapter](07-fine-print.md). Count weights, KV cache and
runtime allocations in the cap; bound CPU offload and host memory too. Preload
verification and inference deadlines belong to that runner. Do not add CUDA
access to the Wasm guest simply to preserve the original wording.

## Acceptance and open questions

Test exact-budget boundaries, aggregate memory across multiple memories, a
missing tier, digest changes, fuel exhaustion and a crash during round commit.
Recorded round inputs must reproduce ranking without rerunning inference.
Run reference bundles across tiers to determine whether the game produces
meaningful degradation rather than universal no-ops. If it does not, retain
fixed weight classes and eliminate only on trading performance.

## Risks and next experiment

Elimination amplifies short-run luck. Use paired seeds and more than one short
session per ring. Measure eight-entry wall time before promising ten-minute
rings. The first experiment compares unchanged references under candidate fuel
profiles; GPU hosting is a separately estimated project.
