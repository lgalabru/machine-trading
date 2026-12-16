# ADR 0010: Studio research loop

Status: accepted · Living design
Updated: 2026-12-15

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

## Workspace to result

The workspace contains a bot crate, editable scenarios and prediction plans.
Studio's workspace is the strategy's own directory: opened on the workspace
`mtx bot new` makes, it resolves to the one strategy under `strategies/` and
keeps scenarios, plans and runs there.
The server validates paths and file versions, seeds examples, invokes builds or
the configured agent and publishes session events. The browser presents editor
state and measured market state. An agent's textual completion is not a session
result. Saving or previewing a plan must not be presented as execution.

For perps, scenario metadata and host controls currently assume Phoenix. For
prediction markets, the plan selects a native adapter and measured replay schema.
The market selector changes both authoring context and display, and must avoid
carrying a stale result across markets. A viewer cannot invent missing balances
or reinterpret an unsupported venue as a supported one.

See [perpetual support](0012-perpetual-support.md) and
[prediction support](0011-prediction-market-support.md) for the end-to-end paths,
dependency limits and manual test instructions. These own venue details; this
ADR owns the common workspace, agent and UI boundary.

## Failure and access boundaries

Malformed authored files enter validation/repair rather than execution. Failed
runs retain bounded diagnostics and explicit failure state.

A Play reports its preparation as `progress` events (building, built,
starting, started, failed) so the page and the terminal show where the wait
is. A cold `cargo build` is most of it (about 15 s for a new bot on a warm
cargo cache, 2026-12-09); the market's start is a fraction of a second in a
release build. Studio therefore builds when it opens, behind the same lock as
Build and Play, so a build is never run twice at once and the first Play
usually starts from a built `bot.wasm`. One Play may be starting at a time;
a build is stopped after 15 minutes.

Every composer message ends with the agent's answer or an error under it. An
error that says the agent's own login is missing or expired (ACP's
`Authentication required`, or the harness's wording) is shown as how to sign
that agent back in, with a Retry; the agent's process is dropped so the retry
starts a fresh one. Studio starts the picked agent when a page opens, so a
login problem the agent sees at its start shows before anyone types. An
expired OAuth session that only the first prompt reveals shows under that
prompt instead. Recorded evidence
can be inspected independently, but cannot authorize a new transaction. A local
agent may edit and execute in its workspace using its configured permissions;
the Studio server's path checks are not a substitute for an agent sandbox.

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
