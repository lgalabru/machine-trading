# Studio

Studio is the local strategy research workbench. It edits a bot crate, builds its
WebAssembly component and replays editable scenarios against a task snapshot.
It does not submit a benchmark result or connect that bot to a funded live wallet.

```sh
mtx bot new ~/my-strategy
cd ~/my-strategy
mtx studio                    # or, from anywhere: mtx studio --bot-path ~/my-strategy
```

`--bot-path` takes the workspace `mtx bot new` makes (Studio opens the one
strategy under its `strategies/`), a strategy's directory, which must contain
`Cargo.toml` and `src/lib.rs`, or the manifest itself. Studio keeps its
scenarios, prediction plans and runs in the strategy's directory. `--task` selects a task, `--repo` selects the MTX
checkout, `--port` selects a port and `--no-open` suppresses browser launch.
The default task resolves through the CLI's bot helper.

## Research loop

1. Edit the strategy or a workspace scenario. Version checks reject saving over
   a file that changed since the editor loaded it.
2. Build the component. Compiler diagnostics return to the editor. Studio
   also builds when it opens, so the first Play usually finds `bot.wasm` ready.
3. Launch a scenario. Pause, step, continue, restart or terminate the simulation.
   While a Play is prepared, its button shows the stage ("Building bot…",
   "Starting market…") and the time since it was pressed; the session's state
   then reads `running · step N/M`. The stages and their timings also go to the
   browser console (`[mtx studio] …`) and to the terminal running `mtx studio`.
   A second Play while one is starting is refused, and a build is stopped after
   15 minutes.
4. Inspect charts, orders, logs and the session history. Adjust the bot or scenario.

A prediction-market scenario or replay shows the YES probability over its steps:
the current chance and its change, YES and NO prices in cents, the strategy's
trades marked on the line, and the resolution at its end. Hovering reads the
probability, and the trade, at each point. **Run prediction** executes the
scenario on in-process surfnets in a few seconds and shows where it is (surfnets
ready, step N/M, resolving, settled) with its elapsed time; each stage is also
logged to the browser console as `[mtx studio] prediction …` and to the
terminal running `mtx studio`.

The server seeds practice scenarios and agent guidance in the workspace. Its
composer can invoke a locally installed coding agent. That agent works with the
local workspace and its configured credentials; it is not the isolated Harbor
agent used for official evaluations. Studio starts the picked agent when the page
opens. When the agent can't answer, the thread says why under the message, with
a Retry; an agent that isn't signed in, or whose login expired, gets the command
that signs it back in (`claude` then `/login`, or `codex login`). The raw error
goes to the browser console and the terminal. Practice replay does not produce hidden-set
certification. Use the [benchmark methodology](methodology.md) for that boundary.

## Access and implementation

Studio binds to `127.0.0.1` by default, with an automatically selected port.
`--host 0.0.0.0` enables local-network access and prints a token-bearing URL.
Off-loopback requests require that token. The server exposes local editing and
agent execution, so possession of the URL grants access to those capabilities.
This is not a multi-user hosting or sandbox boundary.

[`studio.rs`](../../crates/cli/src/studio.rs) owns the HTTP/WebSocket service,
workspace validation, builds, agent composer and session controls.
[`studio.html`](../../crates/cli/src/studio.html) is its browser client.
The typed command options live in [`main.rs`](../../crates/cli/src/main.rs).
The [Studio decision](../../docs/adr/0010-studio-research-loop.md) explains the
architecture. The implementation and this page define current behavior.
