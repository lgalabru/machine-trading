# Studio

Studio is the local strategy research workbench. It edits a bot crate, builds its
WebAssembly component and replays editable scenarios against a task snapshot.
It does not submit a benchmark result or connect that bot to a funded live wallet.

```sh
mtx bot new ~/my-strategy
mtx studio --bot-path ~/my-strategy
```

The bot directory must contain `Cargo.toml` and `src/lib.rs`. `--bot-path` also
accepts the manifest itself. `--task` selects a task, `--repo` selects the MTX
checkout, `--port` selects a port and `--no-open` suppresses browser launch.
The default task resolves through the CLI's bot helper.

## Research loop

1. Edit the strategy or a workspace scenario. Version checks reject saving over
   a file that changed since the editor loaded it.
2. Build the component. Compiler diagnostics return to the editor.
3. Launch a scenario. Pause, step, continue, restart or terminate the simulation.
4. Inspect charts, orders, logs and the session history. Adjust the bot or scenario.

The server seeds practice scenarios and agent guidance in the workspace. Its
composer can invoke a locally installed coding agent. That agent works with the
local workspace and its configured credentials; it is not the isolated Harbor
agent used for official evaluations. Practice replay does not produce hidden-set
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
