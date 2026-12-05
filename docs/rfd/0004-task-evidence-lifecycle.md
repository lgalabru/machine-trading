# RFD 0004: Derive task readiness from revision-bound evidence

State: discussion
Authors: MTX maintainers · Started: 2026-12-05

## Problem

A manually marked check can outlive the task, image or adapter it reviewed.
Agents need to know which claims remain valid after a change.

## Sketch

Bind definition, implementation, evaluation and publication evidence to the
inputs it actually covers. Show missing or stale evidence separately from a
failed check. Compute the next useful action without interpreting a manual
review as executable proof. Keep operating deployment evidence separate.

## Open questions

- Which input changes invalidate each check? Define a dependency table and
  test mutations of mandates, snapshots, images, scorer and reference bots.
- How should a human review bind to a revision? Specify reviewer scope and
  immutable evidence identity without granting execution authority.
- Can reusable venue parity evidence cover multiple tasks? Require matching
  adapter/program identities and explicit exclusions.

## Risks

An overly broad fingerprint wastes review; an overly narrow one accepts stale
claims. A status UI must not turn partial evidence into a production guarantee.

## What we learned

2026-12-05: [Task authoring contracts](../../specs/contracts/benchmark.md#task-authoring-checks)
already expose typed phases and manual checks. Their ordering is presentation,
not a complete prerequisite engine. This RFD covers the remaining evidence model.
