# ADR 0013: Agent tools over MCP

Status: accepted · Living design
Updated: 2026-12-13

## Scope and concepts

MTX gives coding agents tools through the [Model Context Protocol](https://modelcontextprotocol.io)
(MCP): a client, such as Claude Code, Codex, hermes or a Strands harness,
starts `mtx mcp` and calls typed tools over stdio. One server binary carries
two **toolsets**, chosen when it starts:

- **author**: guides a person, and the agent helping them, through making a
  benchmark task: an interview, the task's checklist, each step's procedure.
- **bot**: helps an agent develop a strategy against a task's practice set:
  the scenarios and mandates it must respect, and what a practice run's
  sessions did, step by step.

A toolset is a product boundary, not a convenience. The author toolset writes
files in a checkout; the bot toolset only reads, and only what the task already
gives the agent.

## Current design and rationale

### A crate of its own, over library code

`mtx-mcp` owns the protocol layer: server wiring, tool schemas, results,
errors, elicitation and limits. It contains no trading logic. Each bot tool
re-exposes code that already exists in a library crate: scenarios and stored
sessions from `mtx-grader`, mandates from `mtx-core`. A rule that matters to
a tool is fixed in that library, once, for every consumer.

The author toolset's logic lives in the CLI, entangled with task metadata,
anchors and publishing. Rather than move it, `mtx-mcp` defines the
`TaskAuthoring` port: the operations the tools need, generic over the CLI's
own specification and step types, so the schemas stay exact and no type is
copied. The CLI implements the port and wires it; `mtx-mcp` never depends on
the CLI. When the authoring logic moves to a library, the port's implementation
moves with it and the tools do not change.

The dependency direction follows [ADR 0001](0001-codebase-design.md):
`mtx-mcp` depends on `core` and `grader`; `cli` depends on `mtx-mcp`.

### Why MCP, and why first

A tool written once serves every client that speaks MCP, including the
harnesses and RL trainers we may adopt later. It also separates the variable
[RFD 0003](../rfd/0003-strategy-research-harness.md) cares about: a run with
hermes and these tools differs from a run with hermes alone only by the tools.
Loop changes (hooks, enforced journals, reviewers) belong to a harness and are
not attempted here: MCP cannot enforce a loop.

### Conventions every tool follows

- **Named verb then noun.** `list_` returns many items, `get_` one, `create_`
  writes; any other verb must say what it does as plainly. The verb comes
  first because it is what a model chooses a tool by; clients already
  prefix the server's name, which groups a toolset's tools.
- **Typed both ways.** Arguments derive `JsonSchema` and `Deserialize`;
  results derive `JsonSchema` and `Serialize` and return as `Json<T>`, so
  clients get an output schema and structured content. Closed sets are enums.
  Free JSON appears only where a library already defines the wire format,
  such as a mandate.
- **Doc comments are the schema.** A field's `///` comment becomes its JSON
  Schema description, so the code and what the model reads cannot drift.
  A tool's description says when to use it and what to call next.
- **Two kinds of failure.** A failure the agent can act on (an unknown
  scenario, no practice run yet, a file over its limit) is a tool result with
  `isError` set and a typed body: a `kind`, a `message` and a `hint` naming
  the next call. Arguments that don't fit the schema come back the same
  visible way, naming what the tool takes, so the model can fix the call.
  A broken server is a JSON-RPC error. A tool never answers a failure with a
  success-shaped body.
- **Elicitation only with a person present.** The author toolset asks for
  missing answers with forms, when the client advertises form elicitation,
  with a timeout. Without it, it returns the open questions for the agent to
  ask. The bot toolset never elicits: it runs unattended in a benchmark
  container, where a form would hang the trial.
- **Everything is bounded.** File reads, directory listings, scenarios per
  set, steps per page and elicitation waits each have a named limit with its
  reason. A request over a limit is refused with the limit in the message.

### What the bot toolset may show

The bot toolset re-presents what the task already hands the agent: practice
scenario files, their mandates, and the evidence the agent's own practice runs
write. It reads no hidden scenario, seed, anchor bot or grader configuration,
and it cannot run a grade itself. Practice still runs through `mtx-practice`,
the verifier's rules, so there is one way to grade; the tools read what that
run wrote. A result with these tools is a different harness configuration, and
[ADR 0006](0006-benchmark-methodology.md) treats the harness as part of what is
measured: such runs are a separate track, never mixed into a model's headline.

## End-to-end flow

**Author:** Claude Code starts `mtx mcp` (author is the default in a host
build) → `create_task` interviews the author through up to three forms →
the CLI's port validates and scaffolds `bench/tasks/<name>` → `get_task_status`
returns the checklist with the next step → `get_step_guide` returns its procedure.

**Bot:** the client starts `mtx mcp --tools bot` with the practice directory
and a details directory (`--practice`, `--details`, or `MTX_PRACTICE_DIR` and
`MTX_PRACTICE_DETAILS`) → the agent grades practice with `--details` pointing
there, so the grader writes one detail file per session → the agent calls
`list_scenarios` and `get_scenario` for the set and its mandates, `list_sessions` for the
run's outcomes (PnL, the reference's, disqualification, positions, drawdown,
refused calls), and `get_session_steps` to page through one session's timeline.
`mtx-practice` does not pass `--details` yet: see the gaps below.

## Dependencies and extension boundaries

`rmcp` is the protocol implementation, with `schemars` for schemas; both were
already dependencies of the CLI's earlier in-tree server.

What an agent's `mtx` offers is part of the benchmark environment, so the CLI
gates both toolsets. The author toolset needs `generate` (with `mtx-mcp`'s
`author` feature) and never reaches an agent: it describes how tasks and their
families are built. The bot toolset needs the CLI's `bot-tools` feature, which
host builds turn on and the task image's `--no-default-features` build leaves
off. An agent's `mtx` therefore has no `mcp` command, not even in its help,
until a benchmark track builds the image with `--features bot-tools` and says
so in its release identity. The bot toolset needs nothing from `host` or
`generate`: it builds into an agent's `mtx` without the generators.

A new tool goes in `crates/mcp/src/<toolset>/`, one module per tool when it
has its own types, calls into a library, and comes with a test through a real
client. A tool that needs logic no library has yet gets that logic in the
lowest library that can own it first.

## Implementation map

| Piece | Where |
| --- | --- |
| Serving on stdio | [`crates/mcp/src/lib.rs`](../../crates/mcp/src/lib.rs) |
| Errors and their wire shape | [`crates/mcp/src/error.rs`](../../crates/mcp/src/error.rs) |
| Limits | [`crates/mcp/src/limits.rs`](../../crates/mcp/src/limits.rs) |
| Author tools and the `TaskAuthoring` port | [`crates/mcp/src/author.rs`](../../crates/mcp/src/author.rs) |
| The port's implementation, over [`authoring.rs`](../../crates/cli/src/authoring.rs) | [`crates/cli/src/mcp.rs`](../../crates/cli/src/mcp.rs) |
| Bot tools | [`crates/mcp/src/bot.rs`](../../crates/mcp/src/bot.rs) |
| Re-exposed library code | `mtx_grader::scenario::Scenario::load`, `mtx_grader::grade::{StoredSession::read, disqualification}`, `mtx_core::Mandate` |
| Command and toolset choice | `mtx mcp [--tools author\|bot] [--practice DIR] [--details DIR]`, in [`crates/cli/src/mcp.rs`](../../crates/cli/src/mcp.rs) and [`main.rs`](../../crates/cli/src/main.rs) |

## Verification

`cargo test -p mtx-mcp --all-features` runs each tool through an in-process
client and server pair: listing tools with their schemas, success, every
error kind, forms answered, partly answered, declined and unsupported, and
the limits. The bot tests read a real task's practice set in place and
detail files the grader's own writer produced
([fixtures](../../crates/mcp/tests/fixtures/README.md)). The CLI's tests
(`cargo test -p mtx-cli --bin mtx mcp::`) cover the port's implementation
against the checkout's real tasks. `just agent-build-check` lints and tests the agent's `mtx` without the
bot tools, as images ship it, and with `--features bot-tools`, as a track
would build it.

## Trade-offs and gaps

- No task image builds `bot-tools` yet, hermes isn't configured to start the
  server, and `mtx-practice` writes no detail files. Wiring all three changes
  what the agent's environment offers, so it ships with a new benchmark
  track, not inside an existing release.
- No tool runs practice or compares two runs yet; both are next, and a run
  tool needs progress reporting and cancellation for grades that take minutes.
- The authoring logic still lives in the CLI behind the port.
- Whether these tools improve held-out strategy quality is
  [RFD 0003](../rfd/0003-strategy-research-harness.md)'s open question, not a
  claim of this design.
