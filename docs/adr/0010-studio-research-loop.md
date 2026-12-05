# ADR 0010: Make Studio a local research loop with explicit market routing

Status: accepted (2026-12-05)

## Context

Editing, authoring and playback need one understandable loop. A perp chart
cannot faithfully represent prediction resolution, and a preview cannot count
as execution evidence.

## Decision

Studio owns a validated workspace, editor, local coding-agent composer and
session controls. Market context selects the authoring contract. Perpetuals
use the existing strategy/scenario path; prediction plans use their executor
and shared measured-replay widget. Preview shows intent. Completed execution
shows measured results. Manual editing and agent authoring share validation.

Bind locally by default. Off-loopback access requires the printed token.
Workspace path checks constrain server operations, but the local coding agent
is not a Harbor sandbox. The UI and agent cannot grant live wallet authority.

## Consequences

Practice playback is neither benchmark submission nor live deployment.
Studio currently requires a bot workspace even for prediction-only work.
Recorded inspection does not re-execute transactions.

## Implementation and verification

Read [`studio.rs`](../../crates/cli/src/studio.rs),
[`studio.html`](../../crates/cli/src/studio.html),
[Studio usage](../../specs/reference/studio.md) and the
[prediction walkthrough](../../specs/venues/jupiter-forecast.md#test-the-studio-flow).
Test market switching, malformed input, rejected runs and stale-result handling.
