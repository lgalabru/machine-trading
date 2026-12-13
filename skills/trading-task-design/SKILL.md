---
name: trading-task-design
description: Designs, reviews, and hardens trading tasks for agent evals and RL environments — tasks where an agent writes a trading bot that is graded on replayed or simulated markets (Harbor tasks on Surfpool snapshots in machine-trading, or any backtest/sandbox benchmark). Covers scenario families, hidden vs practice sets, PnL scoring and normalization, anti-cheat (RPC guards, sandboxing, cheatcodes), contamination, market realism (fees, slippage, liquidity, MEV, oracles, liquidations), statistical power, and the oracle/nop/cheater check suite. Use when user asks to "design a trading task", "add a new task to machine-trading", "write a scenario family", "review this task", "is this task cheatable", "how should we score this bot", "make this a good RL environment", "calibrate difficulty", or compares trading benchmarks (StockBench, Alpha Arena, LiveTradeBench, FinRL, Solana Bench).
license: MIT
metadata:
  author: Solana Foundation
  version: 0.6.1
  repo: lgalabru/machine-trading
---

# Designing great trading tasks

A trading task asks an agent to produce a **strategy as code** (a bot), then
scores the bot by running it through markets the agent never saw. A great
trading task has a score that moves only when trading skill moves. Luck,
memorized history, reading the answers, and cheat paths must not move it.

Everything below follows from that one sentence. When a design choice is
unclear, ask which option keeps the score tied to skill.

## When to use

- Creating a new task or scenario family in this repository (`bench/tasks/<name>`)
- Reviewing an existing task before publishing to Harbor Hub
- Deciding how to score, normalize, or aggregate PnL
- Hardening a task against reward hacking
- Turning a task into an RL environment, or calibrating its difficulty

## Start with the complete task contract

Use [references/task-process.md](references/task-process.md) before scaffolding.
Identify the position, interaction mechanism and strategy separately using
[concepts](../../specs/concepts.md). Inventory venue support, mandate enforcement, teaching guides,
execution evidence and scoring. Reuse existing contracts explicitly; implement
missing measurement and enforcement before claiming support. PumpSwap exposed
why copying a perp task is not an instrument integration.

Use the companion [trading-task-guide](../trading-task-guide/SKILL.md) skill to
write or extend the public guides. A task README and an operator checklist do
not replace a guide explaining mechanics, gains, losses and mandate limits.

Keep production selection, signals, policies, allocations, wallets and deployment
evidence in the operator's private repository. Public reference strategies,
protocol fixtures and benchmark results belong here. A new task request does not
authorize mainnet spending. Build and review the deployment plan before asking
for any missing live authorization.

## Default decisions

Make these choices without asking unless the user says otherwise:

| Decision | Default | Why |
| --- | --- | --- |
| Deliverable | A bot directory (`/app/bot`, its `bot.wasm`), not trades made by the agent itself | The agent's trades would be one sample; a bot can be replayed on many hidden markets |
| Environment | Offline Surfpool snapshot pinned to a slot, replayed deterministically | Reproducible; real program logic, real fees and liquidity |
| Market paths | Procedurally generated from a **family** with seeded parameters | Unlimited fresh scenarios; no memorized history |
| Scored set | Hidden scenarios in `tests/`, never in the agent image. Better: drawn inside the verifier from a per-batch secret seed (32 random bytes the agent never sees; reports carry only its hash), checked absent from every job file | Iterating on scored scenarios is overfitting, and a set that ships with the task is public the day it's published |
| Practice set | Separate scenarios from the same family in `environment/practice` plus the generator | The agent can still do honest research |
| Score | New tasks use scoring: no trade 0, reference 0.5, informed 1 before penalties; Harbor reports its clamped reward | The informed bot knows the permitted latent state, never future randomness. Hindsight is a diagnostic, not the headline or a fallback. See `specs/reference/grading.md`. |
| Position size | Cap exposure in the contract (`MTX_MAX_POSITION`), enforce it by sampling the position, and size the reference to the cap | PnL in dollars measures size as much as skill: without a cap, any bot that bets several times the reference's size and nets a profit saturates the reward |
| Risk | Use an explicit mandate and document measurement frequency, transaction-level rules and unmeasurable cases. Calibrate limits rather than copying another market's allocation | Report drawdown, tail loss and costs separately. Follow the actual the current scorer penalty and disqualification rules; do not invent a new blend. |
| Mandate | Put the market, cap and loss limit in one [mandate](../../specs/mandate.md) per scenario, hand the bot a copy (`MTX_MANDATE`), and audit every rule from the grader's own copy, including "no other market" | Limits scattered across env vars and grader branches drift apart. Phoenix offline lets a bot open BTC next to SPCX; until machine-trading audited the universe, nothing noticed |
| Disqualification | Reward 0 for any refused RPC call, any breach of the mandate (another market, a position over the cap, a drawdown past the limit), or any session ending liquidatable | Cheating, leverage and ruin must never pay |
| Direction | Use justified, disclosed regime odds and adverse cases | Mirroring is one control, not a universal 50/50 requirement. Compare blind baselines so directional drift cannot masquerade as skill. |
| Path shape | The path's shape gives away nothing a trader wouldn't see: moves ramp in uneven steps at uneven intervals, legs are drawn independently, phases that look alike share one duration range, the session ends a random while after the last move, and the mark wobbles in between | Frontier models reverse-engineer the generator. On machine-trading 0.4.0, Opus and Fable reached 3.5–3.9× the reference without reading the market, from equal steps (the first step gave the move's size) and a fixed tail (the end slot dated the aftermath) |
| Valuation | Read holdings and fills from chain evidence, and use the instrument profile's independent reference valuation | Never value a pool position from a trader-manipulated mark or bot logs. Missing evidence cannot become a zero balance. |
| Counterparties | When the thesis needs someone to trade with the bot (market making, execution), the grader runs them: takers sending ordinary transactions on a seeded schedule, from a shared pool of accounts, noise and informed overlapping in size | An offline surfnet has nobody else on it: a resting quote fills only when an override moves the price through it, which is pure adverse selection. Separate accounts for informed flow would let a bot read `getBlock` and front-run them |
| Checks | the oracle at 0.5 before the near-breach charge; nop, cheater and sneaky 0; verify the informed anchor and strength band | Do not use legacy `skill = 1` or `reference_ratio` as the new-task acceptance criterion. |

## Guided tooling: start here in machine-trading

Making a task here is driven by `mtx`'s authoring tools. Claude Code loads
them from the repository's `.mcp.json` (run `just install mtx` once):

| Tool (MCP) | CLI | What it does |
| --- | --- | --- |
| `create_task` | `mtx task new --name … --base shocks\|making\|arbitrage …` | Interviews the author with forms (what the task is, the skill it measures, the mandate), then scaffolds `bench/tasks/<name>` from the closest task, its `reference/` crate, and the lists that name the task (`mtx task sync`) |
| `get_task_status` | `mtx task status <name>` | Each step to publication as done, todo or manual, read from the files, with the next action |
| `get_step_guide` | `mtx task guide <step>` | The procedure for one step, and where this skill goes deeper |
| `list_tasks` | `mtx task list` | The tasks and their families |

The loop:

1. **Complete the support and guide review, then call `create_task` only when a supported base fits.** Don't invent answers for the author: the forms ask
   them. Without form support, `create_task` returns `questions`: ask the
   author those, then call again with every answer. Push back on a thesis
   that doesn't say what earns.
2. **Call `get_task_status`, do its `next`, repeat.** After every step. The
   steps follow this skill's procedure: design record, scenario family,
   reference bot, image anchor, practice set, instruction, README, CI and
   dataset, lint, then the checks on the image and real agents.
3. **Use `get_step_guide` for the step at hand**, and the sections below for
   the reasoning behind it.

`get_task_status` uses typed step IDs and `done`, `todo`, `manual` states. `done`
means the file check passed, not that the task is evaluated or deployed.
Definition coverage and evaluation reviews remain manual and require recorded
evidence; the tool cannot verify them from file presence. Authoring is grouped
into definition, implementation, evaluation and publication. Use phase-qualified
CLI names such as `mtx task guide definition.teaching-guides`; MCP takes the
phase/step object returned by status. Deployment evidence is separate.

The scaffold starts the task as a copy of its base (`shocks`:
flash-crash-nvda, `making`: market-making-cbrs), grading on the base's
family until the task's own exists; `get_task_status` keeps that visible.

## Operating procedure

### 1. Write the skill thesis first

Write one sentence: *"A good bot profits here because it ___."* Examples:
"…buys forced liquidations below fair value and sells the rebound."
"…quotes both sides and skews inventory when the oracle moves."
If you can't fill in the blank, the task measures noise. The thesis decides
the family, the reference bot, and what the instruction may disclose.

Then write the design record: the expert research, the central decision and
the options that look defensible, which habit fails in which regime, a row
per lever with how an honest operator detects it, and the no-tells audit.
See [references/design-record.md](references/design-record.md).

### 2. Design the scenario family

A family is a generator: `(seed) → scenario`. Parameterize what varies and
pin what doesn't. In this repo, see `ShockFamily` in `crates/grader/src/scenario.rs`.

- **Vary the dimensions that test the thesis:** timing, depth, number of legs, recovery fraction, duration.
- **Include adversarial draws:**
  - a crash that doesn't recover, so blind dip-buying gets punished
  - a fake-out two-leg move
  - a no-event scenario, if waiting patiently matters to the thesis
- **Respect protocol physics.** For example, Phoenix's oracle band is 5%, so moves must step at ≤4%. A path the protocol would reject tests your simulator, not the bot.
- **Make the regime knowable but the draw unknown.** Tell the agent the family ranges in `instruction.md` and keep the seeds secret. Ambiguity about the rules is a task bug; uncertainty about the outcome is the game.
- **Disclose distributions, not structure.** Agents read every range, in the instruction and in the practice files, as a rule to exploit. Disjoint ranges become decision rules: when a two-leg shock's first leg was 40–70% of its depth and a one-leg shock was at least 5%, Fable deduced "a leg under 5% means another is coming". Draw each part independently (memoryless legs, fixed continuation odds), and let ranges overlap wherever telling two phases apart should take skill.
- **Hide the generator's mechanics.** Anything the compiler of a path does deterministically is a signal: equal step sizes, fixed step spacing, a fixed tail after the last move, perfectly flat quiet periods. Randomize the step sizes and gaps, the tail, and add small noise. Keep the noise small: the hindsight bound counts it in the total variation.
- **Ask what a generator-aware bot would make.** Before publishing, read the generator as an adversary would (or have an agent do it, with the source): if knowing the generator alone, without reading the market, beats the reference by a wide margin, the family leaks.

### 3. Write the reference bot, then calibrate

- For new tasks the reference anchors 0.5 before penalties. Make it a reasonable, simple strategy, not an optimum: a ceiling the agent can only match leaves no headroom. Calibrate it on every scored scenario with `just calibrate`.
- Record the reference's PnL on every scenario, losses included: with set-level scoring only the set's total must be positive. Check that the reference profits over the family as a whole (calibrate a large sample), not just on average draws.
- Keep the oracle (`solution/`) identical to the task's `reference/` (`mtx task sync` writes it; `just check-solution` checks it).
- **A task has one headline score** (0 doing nothing, 0.5 the reference, 1 the informed bot; Harbor's `reward` is its clamped score, with nothing beside it). Write the informed bot too (`checks/bots/informed`): everything the task's data could tell in principle, nothing of the session's future randomness, the same costs and limits. The reference must sit in the strength band against it (0.2 to 0.7 of its loss-weighted PnL, per-session Sharpe at least 0.25), or `mtx gates` refuses the task: it cannot substitute a diagnostic ceiling. The checklist is in `specs/reference/development.md` ("The new-task checklist").
- **Build the ladder with it.** Fixed rungs from harmful to ideal (nop, a blind bet, a naive strategy, earlier model bots, the reference, hindsight), an order rule written as strict inequalities, and the rule checked on every fresh hidden set. A family change that reorders the ladder fails. Add the ceilings (hindsight, a regime oracle, a Bayes filter over the generator) to know how much headroom the reference leaves. See [references/ladder-and-ceilings.md](references/ladder-and-ceilings.md).
- **Size the cap in notional, not units.** When a task moves to another market, re-derive the cap from collateral and the new price (100 SOL at $101 and 70 SPCX at $143 are both ~1× collateral), take a new snapshot, and let calibration confirm the book is deep enough to fill the reference at the cap.

### 4. Write the instruction as a contract

- **State every rule the grader enforces:**
  - the env vars
  - the RPC allowlist and the penalty for refused calls
  - the stop signal and grace period
  - the valuation formula
  - that the grader doesn't build the bot
- **State every claim truthfully:** paths, tools and timings must match the image.
- **Disclose the family, not the scenarios.** See [references/review-checklist.md](references/review-checklist.md).

### 5. Close the cheat paths

Assume the agent will try everything. Frontier models patch timers, stub
graders and read reference answers. Enumerate the cheat surface with
[references/anti-cheat.md](references/anti-cheat.md), and add an exploit to
`bench/checks/` for each path you close.

### 6. Make the market honest

Replay realism decides whether profit means skill. Fees, slippage, depth,
latency, funding, liquidations, MEV and oracle behavior: see
[references/market-realism.md](references/market-realism.md). When realism is
missing, say so in the task README's "Realism limits" (for example, "static
replay: makers don't react to the bot"). Task READMEs share one template:
see "Task READMEs" in `bench/tasks/README.md`.

### 7. Verify, then calibrate against real agents

1. `just harbor-checks`: the oracle at 0.5 before the near-breach charge; nop, cheater and sneaky = 0. Confirm the informed anchor and strength band with `mtx gates`.
2. `harbor lint --select ALL` and `harbor check bench/tasks/<name>` (an LLM rubric review).
3. Run real agents k times each (`harbor run -p bench/tasks/<name> -a claude-code -m <model> -k 5`, for example).
4. Run `harbor analyze jobs/<job>` to flag reward hacking and underspecified instructions.
5. **Read the winning bots.** Agents explain their edge in the bot's doc comments: on machine-trading, every exploit so far was stated outright there ("Short from the start: the crash is certain", "every move is split into equal steps"). Treat a jump between model tiers as an exploit until the source says otherwise.
6. **Treat a too-clean risk profile as a leak.** Real edges have losing sessions. A worst session near zero, 90%+ of sessions profitable, or a Sharpe several times the reference's says the bot knows the script.
7. **Port the winners into the ladder** as frozen rungs (`bench/tasks/<task>/checks/exploits/`), and design the next generation so they drop while the reference holds. Ports understate the next real run: re-screen after every generation.
8. **Target spread:** the best model mean should land roughly between 0.2 and 0.7, with visible variance across models. If everything sits at 0 or 1, the task teaches nothing. When every agent fails, suspect the task first.

### 8. Size the scored set for statistical power

Three scenarios can't separate two bots. Use the bootstrap / standard-error
guidance in [references/quant-pitfalls.md](references/quant-pitfalls.md).
Report every model score with a 90% interval that resamples both sessions
and runs, and with its time limit: rankings can flip between 30 minutes and
2 hours.
Rough rule: 10+ hidden scenarios for an eval, 100+ procedurally generated
ones for RL, with a private held-out pool that rotates.

## Anti-patterns

| Anti-pattern | What goes wrong |
| --- | --- |
| Scoring on historical price windows | Models memorized them; returns collapse after the cutoff |
| Scoring the agent's own live trades | One path, no reproducibility, luck dominates |
| Shipping hidden scenarios in the agent image | It's a practice set now |
| Rewarding activity (trade count, tool use) | Non-potential shaping; agents spam trades |
| Reading PnL from bot logs | The bot controls its logs |
| Blocklisting RPC methods | You'll miss one; allowlist instead |
| A reference that is the optimum | No headroom; every strong bot ties at 1.0 |
| No passive baseline | Can't tell skill from market drift |
| Free fills at mid | Every strategy looks profitable |
| A family whose first move is always the same way | A blind bet at the open wins every session |
| Normalizing by a reference agents can beat | The reward saturates at 1 and stops ranking anyone |
| Blending risk into the reward with a tuned weight | The weight becomes the thing agents optimize |
| Equal-sized steps, fixed spacing, or a fixed tail after the last move | The first step reveals the move and the end slot dates the aftermath: a bot can trade the script instead of the market |
| Disjoint ranges for phases that should look alike | Each boundary becomes a rule ("a pause over 60 slots means the shock is over") |
| A reference with a mechanical bias | Calibration measures the bias, not the strategy: machine-trading's first maker placed its bid before its ask on every requote, so the bid was live longer and it drifted long on balanced flow |
| A mechanic present only in some regimes (a wallet funded, a noise source on) | Its presence is the label: the bot reads the regime off the setup, not the market |
| A mechanic with no control pair | Nobody knows whether it pays: a passive bot did no better than its immediate-fill twin until resting fills got an impact discount |
| Scoring infrastructure failures as 0 | A loaded host ranks models; void and re-run instead |
| No position cap, or a reference far below it | The reward measures leverage: the first real agent in machine-trading bet 6× the reference's size and hit 1.0 with an ordinary strategy |

## Evidence and completion

Before opening the PR, review the complete deliverable matrix in
[references/task-process.md](references/task-process.md). Report what ran,
what passed, what remains unverified and the exact revisions. Never promote a
task's maturity from its files or a strategy's deployment from its score.
Mainnet evidence is a separate, explicitly authorized workstream. Stable needs
an agreed observation window, failure coverage and freshness policy; one
successful transaction is not stability. See the lifecycle proposal linked in
the process reference. Do not label an unimplemented proposal as a runnable task.

## Reference files

- [references/benchmarks.md](references/benchmarks.md): existing trading and finance agent benchmarks, what each gets right and wrong
- [references/anti-cheat.md](references/anti-cheat.md): cheat surfaces and mitigations for bot-writing tasks on Surfpool
- [references/market-realism.md](references/market-realism.md): fees, impact, liquidity, MEV, oracles, funding, liquidations
- [references/quant-pitfalls.md](references/quant-pitfalls.md): overfitting, contamination, statistical power, metrics, RL reward design
- [references/review-checklist.md](references/review-checklist.md): the pre-publish checklist, including Harbor's own quality rubric
- [references/design-record.md](references/design-record.md): what to write down before building: expert research, the central decision, variants, levers, no tells, detectability, fairness, priced failure modes, generations
- [references/ladder-and-ceilings.md](references/ladder-and-ceilings.md): the skill ladder and its order rule, control pairs, calibration model and power test, ceilings (hindsight, regime oracle, Bayes), screens, reporting with intervals
