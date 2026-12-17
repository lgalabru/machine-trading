# Development

For the proposed PumpSwap adapter and its fork evidence requirements, see
[Validating bounded PumpSwap execution](pumpswap-validation.md).

## Prerequisites

- Rust 1.97.1 (pinned in `rust-toolchain`), [`just`](https://github.com/casey/just),
  Docker with buildx, and [Harbor](https://harborframework.com)
  (`uv tool install harbor`).
- Surfpool comes through Cargo, from the branch of
  [surfpool#902](https://github.com/solana-foundation/surfpool/pull/902)
  (cheatcode locks, SDK snapshots, clock restore), until it ships in a
  release.
- Nothing for the snapshot: its accounts are committed gzipped
  (`snapshots/<name>/surfnet.json.gz`, under 3 MB), and `mtx` decompresses
  them into a temp-directory cache the first time a surfnet starts. To fork
  a fresh one, put a mainnet RPC URL in `.env` as `MTX_FORK_RPC_URL` and run
  `just snapshot-build <name>`, which rebuilds the `.gz` from
  `snapshots/<name>/recipe.toml` ([snapshot recipes](snapshot-recipes.md)).

## Everyday loop

```sh
just bots                                          # build every bot's bin/bot
just snapshot=phoenix-perps-2026-11-13 grade bench/tasks/flash-crash-nvda/reference bench/tasks/flash-crash-nvda/environment/practice/*.json
just test lint                                     # unit tests and clippy
```

`mtx grade` uses the verifier's headline scorer on the calibrated practice
files. Ad hoc execution checks without calibrated anchors use
`mtx grade --evidence-only`, which emits no score. Bot logs land in
`target/logs/`. Don't run heavy builds while grading: a starved machine
slows the grade.

A grade replays exactly: the same bot on the same hidden set (the same
`MTX_EVAL_SEED`) gets the same report, byte for byte but for wall times.
The sessions' keypairs are derived from that secret, so their transactions
and signatures repeat too. A grade of scenario files has no secret and
draws fresh keys, so its own replays agree but two separate grades of a
component that reads signatures can differ in fuel. Load slows a grade, not
its result: sessions run on no clock, trusted bots (the reference,
`--trusted`) get up to two minutes a turn, and the grader's own requests
wait up to ten minutes each, a read that got no answer being made again.
The limit: a request that fails outright rather than slowly (a surfnet that
died, a refused connection) still fails the grade, and a taker order lost
that way counts as failed.

`--replay N` checks it: it runs the grade N times (with `--replay-load
<threads>` busy threads alongside) and fails at the first session report,
the reference's included, that came out differently.

Sessions run in parallel with `--jobs`, each isolated: its own surfnet and
ports, RPC guard, directory and keys, and for a component its own store and
fuel. A strategy component runs inside the grader, with no files and no
network, so up to 32 of its sessions run at once, as many as memory holds
with each strategy at its 1 GiB cap (two in a 6 GB container); a process bot runs as one
of sixteen bot users, so at most sixteen (the verifier runs four). Grades running at once on one machine
never run bots as the same user at the same time (a session's end kills
everything its user runs): a session waits for its user, and
`--first-bot-user` ranges that don't overlap keep them from waiting. A
session starts whenever another ends. The report doesn't depend on `--jobs`:
`--replay-jobs` runs the replays with another number, so `--jobs 16 --replay
2 --replay-jobs 1` checks a parallel grade against a serial one.

The skill ladder grades every rung of a set against the same anchors, so it
runs them once per set: the first rung's grade saves the reference's, the
informed bot's and the nop bot's sessions (`--anchors-out`), and every other
rung's grade reuses them (`--anchors-from`) rather than playing them again.
A grade refuses a saved file unless it was saved by the same grader, from
the same secret, scenarios, snapshot and anchor components (`bot.wasm`), and
under the same session rules. The verifier never reuses anchors.

```sh
MTX_EVAL_SEED=... mtx grade --evidence-only --draw flash-crash-nvda --count 6 --components-only \
  --reference bench/tasks/flash-crash-nvda/reference --bot bench/tasks/flash-crash-nvda/reference \
  --snapshot snapshots/phoenix-perps-2026-11-13 --replay 3 --replay-load 16
```

A finished grade can be scored again without running a session, when a
scoring rule changes: `mtx rescore <report.json>` reads each session's
report and scenario from the grade's detail files (`--details`; by default
`sessions` beside the report, as the verifier writes them), scores them with
the grader's current rules, prints the new report, and says on stderr where
it differs from the old one. With nothing changed it is the same report
(`--check` fails otherwise). `mtx bench rescore <batch or version>` does it
for every trial of a batch or published release. Current reports preserve
exact floating-point values so an unchanged rescore can reproduce them.
Legacy reports use unsupported scoring contracts and must be rerun; see
[the migration guide](scoring-migration.md).

Several strategies can trade one session against each other: `mtx arena`
runs an amm scenario with a transaction layer hosting each component in
`--bots`, the first as the session's bot, each with its own wallet, and
prints every entrant's PnL, sends and fees and their ranking against the
field's median (see [the transaction layer](tx-layer.md#entrants)). Every key
the session draws comes from `--seed`, so the same field on the same seed
plays the same session.

```sh
T=bench/tasks/backrun-thin-pools
mtx arena --snapshot snapshots/thin-pools-2026-11-21 \
  --bots $T/reference,$T/checks/bots/min-tip,$T/checks/bots/overbidder \
  $T/environment/practice/practice-1.json
```

## Write a bot

`mtx bot` is the developer's side of grading, without Harbor or Docker:

```sh
mtx bot new ~/my-bot                       # a workspace, its strategy from bots/starter
mtx bot practice --bot ~/my-bot            # just build, then mtx grade on the practice set
mtx bot practice --task <name> --bot ~/my-bot   # another task in bench/tasks
mtx bot check ~/my-bot                     # a bot.wasm that is a component, not stale
mtx bot pack ~/my-bot -o my-bot.tar.gz     # the source and a manifest, no builds
cd ~/my-bot && mtx bot new arb             # add strategies/arb; then name the strategy you mean
```

- `new` makes a workspace: an `mtx.yaml` at its root, which marks it, and
  the strategy's crate in `strategies/starter`. The other `mtx bot` commands
  and `mtx studio` take either directory: given a workspace, they use the
  one strategy under `strategies/`, and refuse to guess between several.
  Run inside a workspace (`mtx.yaml` in the current directory or above),
  `new <name>` takes a strategy's name, not a path, and adds
  `strategies/<name>` next to `mtx.yaml`.
  The strategy starts from `bots/starter`, a `Strategy` on `mtx-kit`'s run
  loop (`mtx_kit::run`): the same starter the task images hand to
  agents, with its submission in `src/submission.rs` (how it bids to land
  a contested trade: a `mtx_kit::Submission` starting as mtx's default
  share of the edge); `--101` starts from `bots/first-strategy`, the tutorial's. It
  depends on `mtx-kit` by git, at the newest commit of the build's history
  on `origin/main`, and copies the repository's `Cargo.lock`. Every file is
  embedded in the binary (`crates/cli/templates/workspace` and `bots/`), so
  `new` reads no checkout. To build against a local SDK, add a
  `[patch."https://github.com/lgalabru/machine-trading"]` section to the
  strategy's `Cargo.toml`.
- `practice` runs the same `grade::grade` as the verifier, on the task's
  snapshot and `environment/practice` scenarios, with logs in
  `<bot>/target/mtx-practice-logs`. `--json` prints the full report.
- The standard bot artifact is a `wasm32-wasip2` component, including when built
  on macOS. Official grading runs in the pinned Linux verifier environment. The guide, with the rules a bot runs under, is [specs/guides/bots/writing-a-bot.md](../guides/bots/writing-a-bot.md).

## Run, review and publish a bench

A bench runs a released dataset version: `just bench` pulls the tasks from
Harbor's registry, not from this checkout. Release the version first
([Release](#release)); `harbor dataset download
solana-foundation/machine-trading@<version>` says whether it is there.

```sh
# After publishing the version, committing its publication plan, and passing
# worker canaries. Choose model IDs from bench/harness/models.toml.
version=0.18.0
just bench "<model-id>" 5 3 "$version"
just review jobs/bench/<batch>
just publish jobs/bench/<batch> "$version"
git add "bench/results/$version"
# Commit and merge the manifest; then verify publication acceptance.
```

1. **Run.** `just bench` writes `jobs/bench/<batch>/`: the plan
   (`batch.json`: models, harnesses and versions, attempts, the commit),
   the batch's secret (`.seed`, owner-only), and one Harbor job per model.
   Every trial of a batch is graded on the same hidden set, drawn from the
   secret inside the verifier. At the end it checks the secret is in no job
   file, then prints the report (`bench/report.py`): headline scores by model and task,
   with 90% intervals over runs. Use `mtx bench rescore` for paired
   comparisons over sessions and runs.
   - **Machine:** any; an idle one is faster. Sessions run on no clock, so
     load makes a grade slower, not different (see `--replay` above for the
     limit). A trial takes about 8 CPUs
     while it grades; market-making's verifier alone runs about an hour.
   - **Harness:** every model runs in Hermes (NousResearch/hermes-agent,
     pinned in the Justfile, `bench/harness/mtx_hermes.py`), so no model is
     helped or hurt by its harness. Its trials are labelled
     `gpt-6.1-sol · hermes`, apart from 0.11.0 and earlier, which ran in
     each provider's own harness; `native:<model>` still runs one that way,
     on unguarded tasks only: a native harness can't be guarded (its
     provider's API, which its network must allow, can fetch the web for
     it), so `just bench` refuses it on a guarded task. `MTX_UNGUARDED=1`
     allows it for a screen: the batch is stamped `guarded: false` before
     its first trial, its trajectories are scanned for fetch attempts, and
     `publish` refuses it. On a task that ran guarded (its `task.toml`'s
     `[agent] network_mode = "allowlist"`, as it ran), `publish` accepts
     only the bench's Hermes (`mtx_hermes:Hermes` through the key proxy's
     private address) and refuses every other agent, whatever its
     directory: a direct `harbor run` of any installed agent (Codex,
     Claude Code, a plain `hermes`) on a guarded task is unguarded too,
     because Harbor opens the agent's provider host itself. `export`
     refuses the same for what was never published.
     Token and cost evidence is reconciled from retained sessions and the proxy
     usage ledger. Missing prices remain explicit incomplete coverage. `effort` (left empty, each harness keeps its
     default) sets one reasoning effort for every harness; cross-family
     runs pass `high`. Other providers' models (Google, Meta, Kimi, GLM,
     Inkling, any OpenAI-compatible host) are entries in
     `bench/harness/models.toml`; see `bench/harness/README.md`.
   - **Keys:** each model's, from `.env` or `~/.machine-trading.env`:
     `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, or the one models.toml names.
     Hermes's trials never hold a key: a proxy on the bench machine's
     docker bridge (`bench/harness/key_proxy.py`) holds them, and each
     model's trials get a token that opens only that model's model call.
     After the batch, however it ends, every file is searched for every
     key (raw, URL-encoded, base64): clean writes `.scan-passed`, which
     `just publish` requires; a hit quarantines the batch (`.quarantined`).
     `just preflight <models>` checks names and keys with a 1-token
     request; `just bench` runs it for its Hermes models first.
   - **Several machines:** give each the same secret, so every trial sees
     the same hidden set: `MTX_EVAL_SEED="$(cat <batch>/.seed)" just bench
     …`. Then copy each machine's Harbor job directories
     (`jobs/bench/<batch>/<job>/`) into the first batch, note it in
     `batch.json`, and run `python3 -I bench/report.py <batch>`. Start runs
     on one machine a minute apart: two at once can race on Harbor's task
     cache.
   - **A void trial:** rerun it on the same set with the batch's secret.
2. **Review.** Look at what stands out before you publish: read a winning
   run's bot, and check its report for refused calls. A score
   far above the others is a leak until it isn't.
3. **Publish.** `just publish <batch> <version>` compacts the batch into a
   release and refuses if any file holds the batch's secret or an API key.
   It uploads the release, as one archive, to the
   [results dataset](https://huggingface.co/datasets/solana-foundation/machine-trading-results)
   and writes `bench/results/<version>/release.json`: the dataset revision,
   the archive's sha256 and the release's scores. It needs the `hf` CLI
   (`uv tool install huggingface_hub`) and `HF_TOKEN`, a token that may
   write to the `solana-foundation` org. `--force` replaces a release;
   `--local` keeps the whole release in `bench/results/<version>/` and
   uploads nothing. See [bench/results](../../bench/results/README.md) for
   what a release keeps.
4. **Commit and push.** The Pages workflow (`.github/workflows/specs.yml`)
   rebuilds the website whenever `bench/results` changes, fetching each
   release from the dataset. A merged manifest triggers deployment and publication
   acceptance; pushing it alone does not prove the live site has updated. A deploy that times out is rerun with
   `gh run rerun <id> --failed`.

`mtx bench review <version>` browses a published release, and
`mtx bench compare 0.11.0...0.10.0 [--open]` compares skill by task and
model between two.

- **Review page:** a breadcrumb (`mtx › release › task › run › scenario`),
  the tasks as a column of tiles, and an overview: a leaderboard of skill
  by model and task, and skill against cost. A task shows its equity
  curves and one grid of runs × scenarios. A run is one model's attempt (a
  Harbor trial); a scenario is one hidden market session every run shares.
  A row opens the run in a side panel: its numbers, then every scenario as
  a small PnL chart beside the picked one's timeline, the agent (time and
  token breakdowns, where its time went, context and cost over the run),
  the bot and the logs. A column replays that scenario for every run.
  Timelines need the detail files the verifier writes with
  `mtx grade --details`.
- **The website:** every published release is on GitHub Pages at
  `/bench/`, as the same page with its data written out as files
  (`mtx bench export <dir>`; the browser inflates the gzipped ones).
- **Published releases:** compacted (see
  [bench/results](../../bench/results/README.md)), 0.11.0's 40 trials take
  75 MB, most of it sessions step by step, bot logs and trajectories.
  `mtx bench publish --artifacts <dir>` keeps the full release outside the
  repository, as `<dir>/<version>`, and publishes a slim one: the reports,
  rewards, task files and bots, about 6 MB for 0.11.0. `mtx bench slim
  <version> --artifacts <dir>` does the same to a release published before.
  Readers (review, export, compare, rescore) use the full copy when
  `MTX_ARTIFACTS=<dir>` holds it; without it, a slim release still shows the
  leaderboard, comparisons and bots, but no timelines or logs.

## Author and play scenarios

```sh
mtx scenario new "simulate a crash for SPCX" -a claude-code   # writes scenario.json
mtx scenario play "simulate a crash for SPCX" -a claude-code  # authors it, then plays it
mtx scenario play scenario.json                               # replays a saved one
```

- **`new`:** a coding agent (`claude-code` or `codex`, over
  [ACP](https://agentclientprotocol.com/get-started/introduction)) writes a
  [Surfpool scenario](https://github.com/solana-foundation/surfpool/tree/main/crates/core/src/scenarios).
  The agent works against a surfnet restored from the snapshot. `mtx` checks
  what it writes and sends problems back until the scenario passes.
- **`play`:** serves a page with a chart per venue and dimension, and every
  override on a timeline. It has Play, Pause, Reset and Stop, plus a
  workbench with the surfnet's URLs and a live websocket stream. `-v` shows
  the logs instead of progress lines.

## Change a task

One command runs them all and writes one report: `mtx gates <task> --fast`
for the cheap checks, `mtx gates <task>` for the full set (see
[gates](gates.md)). The pieces, one by one:

```sh
just ladder <task>                     # the skill ladder on fresh hidden sets
just image && just harbor-checks       # reference score 0.5; nop and refused exploits 0
just leak-audit <task>                 # the agent's image holds no answer (a guarded task's mtx can't draw)
just network-probe <task>              # a guarded task's agent can't reach ghcr.io or github.com
just keypair-probe                     # a bot can't read the grader's secret, temp dirs, /tests or any keypair file
harbor check bench/tasks/<task>        # LLM review against Harbor's rubric
```

After changing a task's `reference/`, run `mtx task sync` (it copies the
reference into the task's `solution/`) and recalibrate the practice
scenarios (`just calibrate bench/tasks/<task>/reference FILES`). Hidden sets need
no calibration, because the verifier grades the reference on them every
time. Record the change in [the changelog](../../bench/tasks/CHANGELOG.md).

**Versions.** Every grade report carries `versions`: the task's fingerprint
(`mtx task fingerprint <task>`), a hash of the scoring spec and its settings. The fingerprint hashes what changes what a task
measures: `task.toml` without its cosmetic keys, `instruction.md`,
`tests/test.sh`, the practice scenarios, the anchors' sources, the
generator's name and parameters, every file of the snapshot (the files git
lists, added or not: a gitignored `surfnet.json` never counts), the starter
and the image's definition, `GRADER_VERSION` and `tests/anchor.digest`. It
hashes files only, so `mtx task sync` writes the same fingerprint on any
machine. No scenario draw is in it: a draw uses the platform's
floating-point math, which once made fingerprints Linux-only; the
generator's behaviour reaches the fingerprint through the anchor digest.

It hashes the engine's behaviour, not its source. Most engine PRs (a new
venue, a test, a comment, a refactor) leave every task as it was, and a
fingerprint that moved with each would be overridden as routine. Instead
`tests/anchor.digest` holds the SHA-256 of the sessions the task's reference
(and its informed bot, when the task has one; the file says which) plays on a
fixed public draw, without wall times, compute units and signatures: exactly
the fields the identity proof below ignores. An engine, kit or dependency
change that alters what the anchors do moves it, and so the fingerprint.

- CI's `anchor-digests` job builds the anchors and plays them again for every
  task, on a change under `crates/`, `snapshots/` or `.cargo/`, to the root
  `Cargo.toml`, `Cargo.lock` or `rust-toolchain`, and for a task whose
  `tests/anchor.digest` changed. It fails if a
  digest differs from the committed one, or is `pending` (the log then shows
  the file to commit). That is the signal that the change altered a task's
  behaviour: run `mtx task sync --anchors`. The digest is in that task's
  fingerprint, so only that task's fingerprint moves.
- **`GRADER_VERSION`** (`crates/grader/src/versions.rs`) is bumped only for an
  engine change the digests can't see (a guard's rule, a disqualification, a
  cost only a bot meets), never because a digest differs: it moves every
  task's fingerprint.
- `mtx task sync` keeps a digest whose inputs (the anchors' sources, the
  snapshot, the family's parameters, the draw's settings) are unchanged and
  otherwise writes `pending` with a warning, so it works on a Mac and before
  the references are built; the READMEs' tables, `solution/` and the
  fingerprint are written either way. `mtx task sync --anchors` builds the
  anchors (`just --justfile bench/tasks/<task>/reference/Justfile build`) and
  plays the sessions, always: Linux, as root, `just` and Surfpool installed.
  `mtx task anchor-digest [task] [--check]` plays them without writing.
- `mtx task sync` also writes the fingerprint to `tests/task.fingerprint` (the
  verifier reads it from `/tests`); `mtx task check` fails when either file is
  stale or a digest is `pending`, and the "lists are current" test does too.
  After editing anything above, run `mtx task sync` (anywhere; `--anchors` on
  Linux) and commit both files. The family parameters and `GRADER_VERSION` come from the
  running `mtx`, so use one built from the checkout.

When a scoring constant changes, bump `CODE_VERSION`
and re-pin the spec hash test. `bench publish`, `review`, `compare` and
`rescore` refuse to mix trials of one task with different versions, or with
none, unless `--allow-version-mismatch` is given (the output then lists the
mismatch); `bench rescore --scoring ...` puts the trials on one scoring spec,
so it checks only the fingerprint. Not covered: the Surfpool or image build
behind the grader beyond what `Cargo.lock` pins.

The scenario file format, v1 and v2, is in [scenario-format.md](scenario-format.md).
How bots are scored is in [grading.md](grading.md).

## Add a task

Start with the [complete task contract](../../skills/trading-task-design/references/task-process.md):
instrument and venue support, mandate measurement, teaching guides, execution
parity and evaluation evidence. Use the
[guide-writing skill](../../skills/trading-task-guide/SKILL.md) to extend the
existing teaching material. A README alone does not complete that requirement.

`mtx task status` reports typed checks, not a maturity badge. `done` means a
file check passed; `manual` means evidence needs review. Definition coverage,
strategy-ladder, agent-trial and execution-parity reviews explicitly expose
those obligations. Deployment
evidence is separate from this authoring checklist. After unfinished file
work, `next` points to a manual review instead of implying completion.
The tool does not persist review decisions yet. Task evaluation and strategy
deployment are separate evidence dimensions proposed in
[RFD 0004](../../docs/rfd/0004-task-evidence-lifecycle.md).

It's guided. In Claude Code, in this repository, ask for a new task: the
`mtx` MCP server (`.mcp.json`; `just install mtx` first) interviews you
with forms, scaffolds the task and its reference crate, then reports what's
left after every step (`get_task_status`). From a terminal: `mtx task new`
(every answer is a flag), `mtx task status <name>`, `mtx task guide <step>`.

A task is one folder, `bench/tasks/<name>/`:

| | |
| --- | --- |
| `task.toml` | Harbor's task, and `[metadata.mtx]`: the scenario `generator` (a name in `mtx_grader::generators`), the text of the README tables, the leak-audit needles, an `anchor` name if two tasks share a generator, and `component_anchors = true` for a task whose anchors must run as strategy components (requests for quotes reach only components), which the image then builds for `wasm32-wasip2` too |
| `reference/` | The reference bot's crate (a workspace member): the verifier scores against it |
| `solution/` | The oracle's copy of `reference/`, written by `mtx task sync` |
| `checks/` | `ladder.json` (rungs, order rules, the `anchors` and `probes` a task names), `rungs/` (rungs that run a bot), `bots/` (ladder bots' crates; `bots/informed` is a task's informed bot) and `exploits/` (the frozen exploit bots) |
| `environment/`, `tests/`, `instruction.md`, `README.md`, `DESIGN.md` | As the [task template](../../skills/trading-task-design/SKILL.md) |

A task that draws an existing generator touches no shared file: copy a
task's folder, edit it, and run `mtx task sync`. It writes every list that
names the tasks (`bench/tasks/tasks.just` that the Justfile imports,
`bench/image/anchors.txt` that the image build reads, the dataset's
`[[tasks]]`, the README tables, each `solution/`), and `mtx task check` (and
`cargo test`) fails when one is stale. A new generator is a family in
`crates/grader` and one entry in `GENERATORS` (`generators.rs`). `harbor sync`
rewrites the dataset's digests at release; run `mtx task sync` after it, and
commit.

Pick an issue labelled
[`new task`](https://github.com/lgalabru/machine-trading/issues?q=label%3A%22new+task%22),
and follow the [`trading-task-design`](../../skills/trading-task-design/SKILL.md)
skill, which Claude Code loads in this repo. Write the task's README to
[the template](../../skills/trading-task-design/SKILL.md).

### The new-task checklist

A new task's one score is [scoring](grading.md),
from day one: its Harbor `reward` is the clamped score, and it isn't
released until both anchors are ready. Headline scoring requires the
informed anchor. `mtx task new` scaffolds it that way:
`headline = "headline"` in `[metadata.mtx]`, a verifier that grades with
`--scoring headline --scoring-sessions` and grades every session, the informed bot's slot, a ladder that names both
anchors and opts into the probe gate, and the scoring rules in the
instruction. `mtx task status <name>` says which steps are done;
`mtx task guide <step>` says how to do one.

1. **Scaffold.** `mtx task new --name <skill>-<instrument> …` (or ask Claude
   Code), then `cargo update -w` to lock the new crates.
2. **Design.** Fill in `DESIGN.md`, section by section (`guide definition.thesis-and-design`).
3. **Family.** Reuse a registered generator or write one; set it in
   `task.toml`, `tests/test.sh` (`--draw`) and `checks/ladder.json`
   (`family`) (`guide implementation.scenario-family`).
4. **Anchors.** The reference (`reference/`) is the 0.5: a sound, simple
   strategy that uses its risk budget. The informed bot
   (`checks/bots/informed/`, a copy of the reference marked
   `TODO(informed)` until you write it) is the 1: it reads every fact the
   task's data could tell in principle (the session's latent state, which
   the verifier hands it with `mtx grade --informed` and the ladder with
   `tell_latent`) and nothing about the session's future randomness. Both stay named in `checks/ladder.json`'s `anchors`. Freeze
   both, and record their hashes in `DESIGN.md`, before any model run
   (`guide implementation.informed-strategy`).
5. **Calibrate.** Draw the practice scenarios, then calibrate them with the
   reference (`just calibrate`) and with the informed bot
   (`mtx calibrate --informed --scoring-sessions --practice <family>
   --practice-seed <seed> --out <practice dir>`, which redraws the set and
   tells the informed bot each session's latent state host-side; the files
   keep only its PnL and a neutral description, since the generator's own
   states the draw in prose; `mtx gates` fails a task's practice file that
   is not a scenario, holds a latent or roster member, or has the generator's
   description): every practice file carries
   both anchors' PnL, since `mtx-practice` scores practice with the same formula
   (`guide implementation.practice-scenarios`). `mtx task sync` writes the verifier's scoring flags
   into the task's `environment/Dockerfile` (`MTX_PRACTICE_SCORING`), which
   the image's `mtx-practice` passes to `mtx grade`, so practice uses the same scoring contract.
6. **Strength band.** `just ladder <name>`: on its sets, the informed bot
   beats the reference, the reference's loss-weighted PnL is 0.2 to 0.7 of
   the informed bot's (so it is never `anchor_floored`), and its
   per-session Sharpe is at least 0.25 (`anchors.band` and
   `anchors.min_sharpe` adjust them, with a reason in `DESIGN.md`). If the
   reference misses, change the reference or the market, never the band.
7. **Instruction.** Write `instruction.md` as a contract that describes
   scoring only (the scaffold keeps the base task's other sections: drop
   any mention of the hindsight-bound reward or `skill`). Its Scoring
   section keeps the `mtx:scoring` markers: `mtx task sync` writes the scoring rules
   between them from the grader's settings and the verifier's flags, and
   `mtx task check` fails when they're stale (`guide evaluation.scoring-contract`).
8. **Probe gate.** The ladder file's `"probes": {}` opts in; add the probe
   rungs as `bench/checks/probes/README.md` says (`guide evaluation.adversarial-probes`).
9. **README, registry, lint.** Write the README to the template, then
   `mtx task sync` and `harbor lint` (`guide publication.task-readme`, `guide publication.packaging-checks`).
10. **Gates.** `mtx gates <name> --fast` while building, then
    `mtx gates <name>` before a release: it refuses a task without both
    anchors, with a reference outside the strength band (a floored one
    included), with stale scoring rules, or whose verifier doesn't run the
    informed bot on the hidden set (`--informed`, from where the image
    builds it; see [gates](gates.md)).
11. **Identity.** The anchors replay byte for byte (`mtx grade --replay 3`,
    which `mtx gates` runs), and a change to the grader or the CLI leaves
    the existing tasks' reports identical to `origin/main`'s on the same
    hidden set, but for wall times and the per-session keypair's
    signatures. If an identity proof differs, bump `GRADER_VERSION` and run
    `mtx task sync --anchors` (CI's `anchor-digests` job fails until you do).

## Release

Choose the next semantic product version, independently of Harbor's registry
revision. New releases use matching source and benchmark versions. Update
`bench/release.toml`, the CLI package, task metadata, images and leaderboard
together, including `leaderboard_file` in `bench/release.toml` and the
publication plan. `just check-release` checks their agreement. Build the images and run the checks on them
(`just image && just harbor-checks`), commit, then:

```sh
just release     # push both images (amd64 + arm64, ~40 min on Apple silicon),
                 # pin every task to its digest, lint, sync digests, publish
```

Commit the pins and digests it writes. CI checks every push (fmt, clippy,
tests, lint, calibrated scenarios) and runs `mtx gates --fast` on the tasks a
pull request or push changes. Once a week it builds the images and runs the
oracle through Harbor.

The Rust jobs run in a prebuilt image, `ghcr.io/<owner>/machine-trading-ci`
(`bench/ci/Dockerfile`). `ci-image.yml` builds it at the start of a CI run
whenever `bench/ci` or `rust-toolchain` changes, tagged with their hash.
Until anyone can pull it, the jobs run `bench/ci/setup.sh` on the plain Rust
image instead, which is slower but just as correct. One-time step after the
first push to main: in the repository owner's GitHub packages, open
`machine-trading-ci`, then Package settings, and change its visibility to
public. Pull requests from forks use it from then on.

## Automation

Releases and benches can run from GitHub instead of a laptop. Every step
that spends money or publishes waits for a reviewer. The [design overview](../../docs/adr/0008-benchmark-automation.md) shows the flow.

| What | How | Asks a reviewer |
| --- | --- | --- |
| Release X.Y.Z | Align the release metadata with `bench/release.toml`, run `just check-release`, merge, then `git tag vX.Y.Z origin/main && git push origin vX.Y.Z` | Before publishing (`release`) |
| Bench a release's lineup | `gh workflow run bench.yml -f action=release -f version=X.Y.Z [-f guinea_pig=…]` | At each of its three steps (`bench`) |
| Start a bench | `gh workflow run bench.yml -f action=start -f version=X.Y.Z -f models="…"` | Yes (`bench`) |
| Follow it | `gh workflow run bench.yml -f action=status [-f batch=…]` | No (`bench-status`) |
| Publish it | `gh workflow run bench.yml -f action=publish -f batch=… -f version=X.Y.Z` | Yes (`bench`) |

- **`release.yml`**, on a tag `vX.Y.Z` on main. It builds runtime, development and agent images
  natively for amd64 and arm64 and stages them under this repository's
  package, with the workflow's own token. Once approved, it copies them to
  `ghcr.io/solana-foundation/machine-trading`, refusing a tag that exists
  already, and runs `just release-publish`: pin, lint, sync, `mtx task
  check`, publish to Harbor with the release tag, verify the revision and task
  hashes, and bind the leaderboard to that dataset digest. It pushes the pins to
  `release/X.Y.Z` for a pull request. Run `just harbor-checks` on the
  images before tagging, as for a release from a laptop.
- **`bench.yml`**, dispatched by hand. It reaches the bench machine over
  SSH, where a copy of `ops/bench/bench-dispatch` is the only command a
  key may run. The machine checks every argument again, runs only commits
  on `origin/main`, and keeps the API keys. `publish` runs
  `mtx bench publish` there and pushes the `release.json` it wrote to
  `results/<version>-<batch>`; merging it republishes the site.

The keys and the machine's address live in GitHub environments (Settings ›
Environments): `release` deploys from tags `v*.*.*`, `bench` and
`bench-status` from `main`, and `release` and `bench` ask a reviewer.

Setting up a bench machine (Ubuntu): `ops/bench/provision.sh` installs what
mtx-bench-1 runs, at the same versions (Docker with its address pool, uv,
just, Harbor, the Hugging Face CLI), clones the repo and installs the
dispatcher. It leaves the API keys to fill in `~/.machine-trading.env`;
`bash provision.sh --check` says what's missing.

```sh
scp ops/bench/provision.sh <machine>: && ssh <machine> bash provision.sh
```

A release's lineup is `models` in `bench/release.toml`, checked by
`just check-release`. `action=release` benches it on every machine in the
`BENCH_HOSTS` secret, in three steps. Each step waits for the `bench`
reviewer:

1. **Guinea pig.** One model of the lineup (`guinea_pig`, `gemini-neon` by
   default) runs alone on the first machine, after the worker canary
   for the commit if that machine has no receipt for it. A job follows
   it and writes its report to the run's summary.
2. **The rest.** Approving the `release-full` deployment deals the rest of
   the lineup across the machines (`ops/bench/shards.py split`; the first
   machine gets the fewest). Each runs its share with the guinea pig's
   secret, so every trial is graded on the same hidden set. The first
   machine reads the secret from the guinea pig's batch. The others get it
   through a pipe on the runner, from the first machine's `seed` into their
   `shard`, and it never reaches a file, a log or an output. Rejecting the
   deployment stops the release after the guinea pig.
3. **Publish.** Approving `publish` gathers the guinea pig's batch and every
   share into a new batch on the first machine, then publishes it as
   `version`. Each other machine's share comes over as a tar (`export`
   into `import`), without its secret, and is refused unless it holds only
   jobs and plan files and was graded on the guinea pig's secret. `merge`
   refuses shares that disagree on commit, version, attempts or time, writes
   one `batch.json` listing every model, and scans the batch for keys.

Size each share by the machine's cores: a trial wants about 2-3 of them
(mtx-bench-1 holds 39 trials at a load of ~80 on 128). A wait that
outlasts GitHub's six-hour job limit fails; re-run that job and it picks
up where the batches are. If a machine fails to start its share, ask each
machine for `status` before re-running: the dispatcher refuses to start
on a machine that is busy.

`BENCH_HOSTS` lists the machines' addresses, the first machine first,
separated by spaces. `BENCH_KNOWN_HOSTS` holds a host key line for each.
Both go in `bench` and `bench-status`. Every machine needs the dispatcher
and both environments' keys (below). Without `BENCH_HOSTS`, the
workflows use `BENCH_HOST`, a single machine.

To let GitHub's bench workflow reach a machine:

```sh
install -m 755 ops/bench/bench-dispatch ~/bin/bench-dispatch   # on the machine
# One key per environment, its private half only in GitHub:
ssh-keygen -t ed25519 -N '' -C github-actions-bench -f bench
echo "restrict,command=\"$HOME/bin/bench-dispatch\" $(cat bench.pub)" >> ~/.ssh/authorized_keys
```

The dispatcher is a copy, not the checkout's file, so a commit on main
can't widen what a key may run: reinstall it after a change. Why SSH and not
a self-hosted runner: [ADR 0008](../../docs/adr/0008-benchmark-automation.md).

## Read a wallet's funding requirements

`mtx wallet check` checks an operator-supplied native reserve and token
amounts without a keypair, control socket, owner scans or transactions.
It reports exact native and token shortfalls, account rent and unsynced
WSOL. It does not select capital, predict returns or enable live hosting.
See [wallet funding preflight](../contracts/live-execution.md#wallet-funding-preflight) for arguments, units,
exit statuses and the scope of the check.

## Prime publication

The `Release` workflow mirrors the dataset to Prime after Harbor publication.
The publication acceptance workflow imports missing evaluations after the
result manifest merges to `main`, then reads back every model and sample.
`.github/workflows/prime.yml` remains the dataset publisher and manual repair
entry point. A Prime failure leaves the Harbor release and archive intact.
Rerun acceptance after correcting the failed stage.

Configure `PRIME_API_KEY` as an environment secret and `PRIME_TEAM_ID` as an
environment variable in both `release` and `bench`. The key must be allowed to
publish Hub environments and evaluations in the selected team. These values
are required; absent credentials fail the job rather than silently skip Prime.
Existing environment approval and allowed-ref policies still apply to retries.
No inference key, volume or compute access is needed.

The publication tools are pinned to `prime==0.30.0` and `harbor==0.25.0`.
For local publication, install those CLI versions and run with explicit
`PRIME_API_KEY` and `PRIME_TEAM_ID` environment variables:

```sh
"$(uv tool dir)/prime/bin/python" ops/prime/publish.py dataset 0.14.0
"$(uv tool dir)/prime/bin/python" ops/prime/publish.py results 0.14.0 \
  --manifest bench/results/0.14.0/release.json
```

When a package's version differs from the Harbor version it documents, pass
`--source-version` explicitly. For the 0.17.1 documentation package over the 0.17.0 benchmark:

```sh
"$(uv tool dir)/prime/bin/python" ops/prime/publish.py dataset 0.17.1 --source-version 0.17.0
```

The workflow accepts the same `source-version` input. The package uses the public
version; task digests and imported result provenance retain the source version.

Import the completed 0.17.0 benchmark into the 0.17.1 documentation package:

```sh
"$(uv tool dir)/prime/bin/python" ops/prime/publish.py results 0.17.0 \
  --environment-version 0.17.1 \
  --manifest bench/results/0.17.0/release.json
```

Prime's average score is the mean of the original trial rewards. Current
benchmark leaderboards instead average raw scores per task before clamping.
Imports preserve the original rewards and expose the recorded official score as
`benchmark_score`, with `benchmark_task_scores` and separate benchmark/package
versions in metadata. Do not label Prime's mean reward as the official score.

Direct `harbor publish` and local `mtx bench publish` do not invoke Prime.
Run the commands above after those local releases, or dispatch the Prime workflow.
`--check` validates an already-published package and result inputs without writes.
`--slug` and `--team` support other organizations; the team ID must match the slug.
Do not run multiple local publishers concurrently.

The result importer downloads only public, revision-pinned trial tables and
Harbor tasks. It does not upload operator files, evaluation seeds, provider
credentials or inferred model conversations. Prime's `metadata.model`, task-level
`example_id`, `rollout_number`, prompt messages and `show_on_leaderboard` are all
populated and read back. Unequal attempt counts remain recorded per task.

A completed import is reused on retry. An empty evaluation can resume its upload.
A partially populated or conflicting evaluation fails closed: inspect it before
repairing or removing it in Prime, then retry. No evaluation is automatically
deleted. A forced results release with new source contents creates a distinct
import; prior published results remain available.

Checks: `python -m unittest discover -s ops/prime/tests`. These use synthetic
records and mock APIs. No credentials or remote mutations are required.


## Accept a benchmark publication

Before `just publish`, commit `bench/publications/<version>.json`. Copy the
existing plan's fields and use the same public and source version for new runs,
starting with `0.18.0`. Publish the Harbor dataset and leaderboard first. A
README change to an immutable registry package needs a documentation patch
version in the plan. The task digests must remain those measured by the run.

Run `just publication 0.17.0` to reconcile the generated Hugging Face card and
missing Prime evaluations, then verify all destinations. This needs the pinned
Prime and Harbor tools, the release `mtx` binary, `HF_TOKEN`, `PRIME_API_KEY` and
`PRIME_TEAM_ID`. It performs no inference. For read-only verification:

```sh
"$(uv tool dir)/prime/bin/python" ops/publication/run.py \
  --version 0.17.0 --mtx target/release/mtx --receipts jobs/publication
```

Main commits trigger `Benchmark publication acceptance`. Its existing `bench`
environment retains deployment protection and stores `HF_TOKEN` and
`PRIME_API_KEY`, with `PRIME_TEAM_ID` as a variable. A successful Specs deployment
also triggers acceptance. The workflow waits at most 45 minutes for Pages;
an expired wait fails instead of reporting that an upload is deployed.

Read the uploaded `publication-receipts` artifact for the last verified stage.
Rerun after resolving a failed stage. Existing evaluations are discovered and
validated before reuse. Partial or conflicting samples fail closed. An archive,
package, or green upload command alone does not establish publication success.
