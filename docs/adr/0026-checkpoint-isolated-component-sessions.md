# ADR 0026: Checkpoint isolated component sessions

Status: accepted (2026-12-04)

## Context

A verifier timeout used to discard completed simulations. Retrying the whole
grade repeated expensive work even though the submitted bot was already saved.
The checkpoint must preserve both scoring inputs and trajectory evidence.

## Decision

We checkpoint completed isolated component sessions in a caller-supplied private
persistent directory. We pin all session inputs, keep the report, timeline and
bot log, and publish each record atomically after syncing it. We reject corrupt
records and concurrent writers. See [DESIGN](../DESIGN.md#resumable-component-grading).

We keep native process sessions fresh because a bot directory does not identify
all executable dependencies of a native process. We reject checkpoint use with
observers or external turn hosts because restoring a result would omit effects.

## Consequences

Process restarts can reuse completed component sessions with identical inputs.
The caller must preserve private storage across container replacement. It must
not upload that storage or expose it to agents. This adds disk writes and storage
proportional to completed session evidence. Active older graders do not gain
checkpoints until a subsequent run uses the new binary.

## References

[Checkpoint contract](../CONTRACTS.md#private-session-checkpoints)
