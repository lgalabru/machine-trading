//! Guided task authoring: what `mtx task` and the `mtx mcp` tools share.
//!
//! A new task goes through the same steps every time (see the
//! `trading-task-design` skill): a thesis and a design record, a scenario
//! family, a reference bot, an image anchor, practice scenarios, the agent's
//! instruction, the README, CI and the dataset, lint, then the checks that
//! need the image. This module scaffolds a task from the closest existing one,
//! and reads a task's files to say which steps are done and what to do next.
//! Nothing here keeps state of its own: the files are the state.
//!
//! A new task uses headline scoring from the start (GRADING_DECISIONS D1): its
//! `[metadata.mtx]` says `headline = "headline"`, its verifier grades with
//! `--scoring headline` (Harbor's `reward` is the clamped score), its ladder names the two anchors (the reference, 0.5, and
//! an informed bot, 1, in `checks/bots/informed`) and opts into the probe
//! gate, and its instruction carries the scoring rules in plain words
//! ([`crate::scoring_text`]).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{scoring_text, tasks};

/// The task an author starts from: the closest existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Base {
    /// Directional: the market moves along a scripted path (crashes,
    /// squeezes, halts…) and the bot trades it. Starts from
    /// flash-crash-nvda.
    Shocks,
    /// Quoting: the grader runs counterparties (takers, competing makers)
    /// that trade with the bot. Starts from market-making-cbrs.
    Making,
    /// Atomic spot cycles, starting from the SOL/USDC backrun task.
    Arbitrage,
}

impl Base {
    fn task(self) -> &'static str {
        match self {
            Base::Shocks => "flash-crash-nvda",
            Base::Making => "market-making-cbrs",
            Base::Arbitrage => "backrun-sol-usdc",
        }
    }
    /// The scenario generator the base's task draws, which the scaffold
    /// draws until its own exists.
    fn generator(self) -> &'static str {
        match self {
            Base::Shocks => "flash-crash-nvda",
            Base::Making => "market-making",
            Base::Arbitrage => "backrun-sol-usdc",
        }
    }
    /// The name the image builds the base's anchors under (its task.toml's
    /// `anchor`, else its generator), which its verifier runs.
    fn anchor(self) -> &'static str {
        match self {
            Base::Shocks => "flash-crash-nvda",
            Base::Making => "market-making",
            Base::Arbitrage => "backrun-sol-usdc",
        }
    }
}

/// What the interview collects: enough to scaffold a task and start its
/// design record.
/// Every field may be left out: the interview asks for what's missing.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TaskSpec {
    #[schemars(
        description = "The task's id: lowercase words joined by hyphens: the skill, then the instrument, as in `funding-squeeze-spcx`. It names the directory bench/tasks/<name>, the Harbor task solana-foundation/<name>, and (without the instrument) the scenario family."
    )]
    pub name: String,
    #[schemars(description = "A short human title, as in `Funding squeeze`.")]
    pub title: String,
    #[schemars(
        description = "One sentence for task.toml and the README: what the agent's bot does, on which market. As in `Write a bot that trades Phoenix SPCX (SpaceX) perps through funding spikes against the crowded side, on an offline copy of Solana mainnet.`"
    )]
    pub summary: String,
    #[schemars(
        description = "The closest existing task to start from: `shocks` (the market moves along a scripted path and the bot trades it; from flash-crash-nvda), `making` (counterparties; from market-making-cbrs), or `arbitrage` (atomic spot cycles; from backrun-sol-usdc)."
    )]
    pub base: Option<Base>,
    #[schemars(
        description = "The skill thesis, completing `A good bot profits here because it ___`. If it can't be filled in, the task measures noise."
    )]
    pub thesis: String,
    #[schemars(description = "What wins: the expert's method, in a line or two.")]
    pub wins: String,
    #[schemars(
        description = "The habits that lose: what a non-expert does, and in which regime it fails."
    )]
    pub loses: String,
    #[schemars(
        description = "How scenarios vary: the regimes and their odds, as in `half the sessions spike, a quarter decay, a quarter stay calm`."
    )]
    pub regimes: String,
    #[schemars(
        description = "Position cap in whole units of the chosen market's base asset. Derive it from the declared collateral and price; do not copy a different market's cap."
    )]
    pub max_position: Option<f64>,
    #[schemars(
        description = "Loss limit: the most a session may draw down from its peak, in USD. About 10% of collateral is $1,000."
    )]
    pub max_drawdown_usd: Option<f64>,
    #[schemars(
        description = "Hidden sessions per grade. 72 is what both tasks use: fewer couldn't separate the references from simple bots."
    )]
    pub hidden_sessions: Option<u32>,
}

/// Fields the interview asks, with the question it puts to the author.
pub const QUESTIONS: &[(&str, &str)] = &[
    ("name", "The task's id, as in `funding-squeeze-spcx`"),
    ("title", "A short title, as in `Funding squeeze`"),
    (
        "summary",
        "One sentence: what the agent's bot does, on which market",
    ),
    (
        "base",
        "Start from `shocks` (scripted market moves), `making` (counterparties the bot trades with), or `arbitrage` (atomic spot cycles)",
    ),
    ("thesis", "Complete: a good bot profits here because it ___"),
    ("wins", "What wins: the expert's method"),
    ("loses", "The habits that lose, and where they fail"),
    ("regimes", "How scenarios vary: regimes and their odds"),
    (
        "max_position",
        "Position cap in whole units of the chosen base asset",
    ),
    (
        "max_drawdown_usd",
        "Loss limit per session in USD ($1,000 is 10% of collateral)",
    ),
];

impl TaskSpec {
    /// The fields still empty, in interview order.
    pub fn missing(&self) -> Vec<&'static str> {
        let text = |s: &str| s.trim().is_empty();
        QUESTIONS
            .iter()
            .filter(|(field, _)| match *field {
                "name" => text(&self.name),
                "title" => text(&self.title),
                "summary" => text(&self.summary),
                "base" => self.base.is_none(),
                "thesis" => text(&self.thesis),
                "wins" => text(&self.wins),
                "loses" => text(&self.loses),
                "regimes" => text(&self.regimes),
                "max_position" => self.max_position.is_none(),
                "max_drawdown_usd" => self.max_drawdown_usd.is_none(),
                _ => false,
            })
            .map(|(field, _)| *field)
            .collect()
    }

    /// Every problem at once, so an author (or an agent) fixes them in one go.
    pub fn problems(&self, root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for field in self.missing() {
            let question = QUESTIONS
                .iter()
                .find(|(f, _)| *f == field)
                .map(|(_, q)| *q)
                .unwrap_or("");
            out.push(format!("`{field}` is missing: {question}."));
        }
        let name = self.name.trim();
        if !name.is_empty() {
            let ok = name.split('-').all(|w| {
                !w.is_empty()
                    && w.chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            });
            if !ok || !name.contains('-') {
                out.push(format!(
                    "`name` is `{name}`: it must be lowercase words joined by hyphens, the skill then the instrument, as in `funding-squeeze-spcx`."
                ));
            } else if root.join("bench/tasks").join(name).exists() {
                out.push(format!("`name` is `{name}`, but bench/tasks/{name} already exists: pick another, or run task_status on it."));
            } else if tasks::load(root).is_ok_and(|ts| {
                ts.iter()
                    .any(|t| t.reference.package == format!("mtx-bot-{}", family_of(name)))
            }) {
                out.push(format!(
                    "`name` is `{name}`, whose reference package mtx-bot-{} a task already has: pick another name.",
                    family_of(name)
                ));
            }
        }
        if let Some(cap) = self.max_position.filter(|c| !c.is_finite() || *c <= 0.0) {
            out.push(format!(
                "`max_position` is {cap}: it must be positive in the chosen base asset's units."
            ));
        }
        if let Some(limit) = self
            .max_drawdown_usd
            .filter(|l| !l.is_finite() || *l <= 0.0)
        {
            out.push(format!(
                "`max_drawdown_usd` is {limit}: it must be positive ($1,000 is 10% of collateral)."
            ));
        }
        if !self.thesis.trim().is_empty() && self.thesis.trim().len() < 20 {
            out.push(format!(
                "`thesis` is `{}`: say what the bot does that earns, as in `fades shocks that have stopped, sized to survive the ones that keep going`.",
                self.thesis.trim()
            ));
        }
        out
    }
}

/// A task's scenario family: its name without the instrument it trades
/// (`flash-crash-nvda` draws `flash-crash`). Tasks are named for the skill
/// and the instrument; the venue is a means to an end.
pub fn family_of(task: &str) -> String {
    task.rsplit_once('-')
        .map_or(task, |(skill, _)| skill)
        .to_string()
}

/// The repository: found from the working directory up, else from where this
/// binary was built.
pub fn repo_root() -> PathBuf {
    let mut dir = std::env::current_dir().ok();
    while let Some(d) = dir {
        if d.join("bench/tasks").is_dir() && d.join("Justfile").is_file() {
            return d;
        }
        dir = d.parent().map(Path::to_path_buf);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

const TODO: &str = "TODO";

/// Create bench/tasks/<name>, with its reference crate, from the spec's base,
/// and write the lists that name the task. Returns what it wrote.
pub fn scaffold(root: &Path, spec: &TaskSpec) -> Result<Value> {
    let problems = spec.problems(root);
    if !problems.is_empty() {
        bail!(
            "the task can't be created yet:\n- {}",
            problems.join("\n- ")
        );
    }
    let base = spec.base.expect("checked");
    let name = spec.name.trim();
    let family = family_of(name);
    let from = root.join("bench/tasks").join(base.task());
    let to = root.join("bench/tasks").join(name);
    let mut written: Vec<String> = Vec::new();

    // The task: the base's files, renamed, and its own README, design record
    // and instruction. The practice set is the family's, so it starts empty.
    copy_dir(
        &from,
        &to,
        &[
            "practice",
            "README.md",
            "DESIGN.md",
            "instruction.md",
            "checks",
            "bin",
            "target",
        ],
    )?;
    let practice = to.join("environment/practice");
    std::fs::create_dir_all(&practice)?;
    std::fs::write(practice.join(".gitkeep"), "")?;

    let toml_path = to.join("task.toml");
    let toml = std::fs::read_to_string(&toml_path)?;
    let toml = replace_line(
        &toml,
        "name = ",
        &format!("name = \"solana-foundation/{name}\""),
    );
    let toml = replace_line(&toml, "version = ", "version = \"0.1.0\"");
    let toml = replace_line(
        &toml,
        "description = ",
        &format!("description = {}", toml_string(&spec.summary)),
    );
    let toml = replace_section(&toml, "[metadata.mtx]", &metadata(spec, &family, base));
    let toml = retarget_images(&toml, base.task(), name);
    std::fs::write(&toml_path, guard_task_toml(&toml))?;
    // The agent starts from the base's agent image: its `mtx` can't draw
    // scenarios from the family, and its network is closed to the registries
    // that hold the full one (the base's own four tasks keep the dev image).
    let dockerfile_path = to.join("environment/Dockerfile");
    std::fs::write(
        &dockerfile_path,
        guard_dockerfile(&std::fs::read_to_string(&dockerfile_path)?),
    )?;

    let test_path = to.join("tests/test.sh");
    // The verifier's 0.5 is this task's reference, which the image builds
    // under the family's anchor name.
    let test = scoring_verifier(
        &std::fs::read_to_string(&test_path)?,
        &format!("{family}-informed"),
    )
    .replace(
        &format!("--reference /opt/mtx/anchors/{} ", base.anchor()),
        &format!("--reference /opt/mtx/anchors/{family} "),
    )
    // A base already scored by scoring runs its own informed bot: this task's
    // is its own.
    .replace(
        &format!("--informed /opt/mtx/anchors/{}-informed ", base.anchor()),
        &format!("--informed /opt/mtx/anchors/{family}-informed "),
    );
    let test = test.replacen(
        "set -euo pipefail\n",
        &format!(
            "set -euo pipefail\n\n# {TODO}(family): until the `{family}` family exists, this grades on the\n# {base}'s family. See `mtx task status {name}`.\n",
            base = base.task()
        ),
        1,
    );
    std::fs::write(&test_path, &test)?;

    let canary = std::fs::read_to_string(from.join("instruction.md"))?
        .lines()
        .next()
        .filter(|l| l.contains("canary"))
        .unwrap_or_default()
        .to_string();
    let contract = std::fs::read_to_string(from.join("instruction.md"))?;
    let contract = contract
        .find("## The bot contract")
        .map(|i| &contract[i..])
        .unwrap_or("");
    let settings = scoring_text::Settings::of_verifier(&test)?;
    std::fs::write(
        to.join("instruction.md"),
        instruction(spec, &canary, contract, &settings),
    )?;
    std::fs::write(to.join("README.md"), readme(spec))?;
    std::fs::write(to.join("DESIGN.md"), design(spec))?;
    written.push(format!("bench/tasks/{name}/ (from {})", base.task()));

    // The reference bot is the base's, under the family's name; the oracle is
    // a copy of it (the sync writes that).
    let base_task =
        meta_of(root, base.task()).map_err(|e| anyhow::anyhow!("{}: {e}", base.task()))?;
    let bot_to = to.join("reference");
    let new_package = format!("mtx-bot-{family}");
    let new_bin = format!("mtx-{family}");
    let cargo = std::fs::read_to_string(bot_to.join("Cargo.toml"))?
        .replace(
            &format!("\"{}\"", base_task.reference.package),
            &format!("\"{new_package}\""),
        )
        .replace(
            &format!("\"{}\"", base_task.reference.bin),
            &format!("\"{new_bin}\""),
        );
    std::fs::write(bot_to.join("Cargo.toml"), cargo)?;
    let justfile = std::fs::read_to_string(bot_to.join("Justfile"))?.replace(
        &format!("--bin {}", base_task.reference.bin),
        &format!("--bin {new_bin}"),
    );
    std::fs::write(bot_to.join("Justfile"), justfile)?;
    rename_crate(&bot_to, &base_task.reference.package, &new_package)?;
    std::fs::create_dir_all(to.join("solution/src"))?;
    for name in strategy_sources(&bot_to) {
        std::fs::copy(
            bot_to.join("src").join(&name),
            to.join("solution/src").join(&name),
        )?;
    }
    written.push(format!(
        "bench/tasks/{name}/reference (package {new_package}; run `cargo update -w` to lock it)"
    ));

    // The checks: the informed bot's slot, the ladder with both anchors,
    // and the probe gate.
    let informed = to.join("checks/bots/informed");
    copy_dir(&bot_to, &informed, &["bin", "target", "bot.wasm"])?;
    let informed_package = format!("{new_package}-informed");
    let informed_bin = format!("{new_bin}-informed");
    let cargo = std::fs::read_to_string(informed.join("Cargo.toml"))?
        .replace(
            &format!("\"{new_package}\""),
            &format!("\"{informed_package}\""),
        )
        .replace(&format!("\"{new_bin}\""), &format!("\"{informed_bin}\""))
        // Two levels deeper than reference/.
        .replace("path = \"../../../../", "path = \"../../../../../../");
    std::fs::write(informed.join("Cargo.toml"), cargo)?;
    let justfile = std::fs::read_to_string(informed.join("Justfile"))?.replace(
        &format!("--bin {new_bin}"),
        &format!("--bin {informed_bin}"),
    );
    std::fs::write(informed.join("Justfile"), justfile)?;
    rename_crate(&informed, &new_package, &informed_package)?;
    let lib = informed.join("src/lib.rs");
    let source = std::fs::read_to_string(&lib)?;
    std::fs::write(
        &lib,
        format!(
            "//! {INFORMED_TODO}: this is a copy of the reference. Make it the task's informed\n//! bot, scoring's 1: it reads every fact the task's data could tell in\n//! principle (`MTX_REGIME`: the session's latent state, which the verifier\n//! and the ladder's `tell_latent` hand it) but not the session's future,\n//! and trades under the same costs, mandate and latency. Then drop this\n//! paragraph.\n//!\n{source}"
        ),
    )?;
    let probes = probe_rungs(
        root,
        base.task(),
        name,
        &family,
        &base_task.reference.package,
        &new_package,
    )?;
    std::fs::write(
        to.join("checks/ladder.json"),
        serde_json::to_string_pretty(&ladder(name, base.generator(), &probes, sessions(spec)))?
            + "\n",
    )?;
    written.push(format!(
        "bench/tasks/{name}/checks: ladder.json (both anchors, the probe gate), the informed bot's slot (package {informed_package})"
    ));

    // Everything that lists the task is written from its task.toml.
    tasks::sync(root)?;
    written.push("the generated lists (mtx task sync)".to_string());

    Ok(json!({ "task": name, "family": family, "written": written, "status": status(root, name)? }))
}

/// A task's `[metadata.mtx]`, for the scaffold: the base's generator until
/// the author's exists.
fn metadata(spec: &TaskSpec, family: &str, base: Base) -> String {
    format!(
        "generator = {}\nanchor = {}\ncomponent_anchors = {}\nemoji = \"🆕\"\nmarket = {}\nsummary = {}\nskill = {}\nleak_needles = []\nheadline = \"headline\"\n",
        toml_string(base.generator()),
        toml_string(family),
        matches!(base, Base::Arbitrage),
        toml_string(&format!(
            "{TODO}: venue and instrument ({} base)",
            base.task()
        )),
        toml_string(&spec.thesis),
        toml_string(&spec.thesis),
    )
}

/// The instruction's `mtx-practice` line for a scoring task.
const PRACTICE_LINE: &str = "- `mtx-practice`: grades `/app/bot` on the practice scenarios in `/opt/mtx/practice` by the same rules and settings as the hidden scenarios (scoring, each scenario against the reference's and the informed bot's PnL on it), and prints a JSON report: your `reward` (the scoring score), the `scoring` block that explains it, and each session's PnL. Bot logs go to `/tmp/mtx-practice-logs/`. It runs three sessions at a time (`MTX_JOBS=1` for one).";
/// The instruction's `mtx` line for a scoring task: its agent's `mtx` holds no
/// generator (the task is guarded: see [`guard_dockerfile`]).
const MTX_LINE: &str = "- `mtx`: the grader itself. `mtx grade --bot /app/bot --snapshot \"$MTX_SNAPSHOT\" FILE...` plays your bot on scenario files, as `mtx-practice` does for the practice set. There is no way to draw more scenarios from the family: the practice scenarios in `/opt/mtx/practice` are the only ones you have, so the bot has to learn what it can from them.";

/// What a guarded task adds to its `[agent]`: an agent that can reach
/// ghcr.io or github.com can pull the full `mtx` (with the generator) and the
/// reference bots, so its network is its model's (the bench adds the key
/// proxy's address) and the crates registry.
const GUARDED_NETWORK: &str = "# While it works, the agent reaches its model (the bench adds the key proxy's\n# address) and the crates registry, and nothing else: ghcr.io and github.com\n# hold the full grader and the reference bots. The install before it runs\n# keeps [environment]'s network. `just network-probe` checks it.\nnetwork_mode = \"allowlist\"\nallowed_hosts = [\"crates.io\", \"index.crates.io\", \"static.crates.io\"]\n";

/// A task environment's Dockerfile, started from the base's agent image
/// (`<tag>-agent`) instead of its dev image: the `mtx` in it can't draw
/// scenarios from the task's family. The digest is dropped; `just pin-image`
/// pins the agent image's.
pub fn guard_dockerfile(text: &str) -> String {
    text.replace(
        "The dev image (bench/image/Dockerfile, target dev)",
        "The agent image (bench/image/Dockerfile, target agent)",
    )
    .lines()
    .map(|l| match l.strip_prefix("FROM ") {
        Some(image) if image.contains("/machine-trading:") => {
            let image = image.split_whitespace().next().unwrap_or("");
            let image = image.split('@').next().unwrap_or("");
            if image.ends_with("-agent") {
                format!("FROM {image}")
            } else {
                format!("FROM {image}-agent")
            }
        }
        _ => l.to_string(),
    })
    .collect::<Vec<_>>()
    .join("\n")
        + "\n"
}

/// A task.toml whose `docker_image`s (the task's, and its verifier's) are the
/// new task's own, `<registry>/<image>:<tag>-<name>` and `-<name>-verifier`:
/// Harbor runs those, not the Dockerfile, so keeping the base's would run the
/// agent in the base's unguarded image. Unpinned, for `just image` to build
/// and `just pin-image` to pin.
pub fn retarget_images(toml: &str, base_task: &str, name: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in toml.lines() {
        let retargeted = line
            .strip_prefix("docker_image = \"")
            .and_then(|rest| rest.strip_suffix('"'))
            .map(|image| {
                let image = image.split('@').next().unwrap_or("");
                match image.strip_suffix("-verifier") {
                    Some(own) => (own, "-verifier"),
                    None => (image, ""),
                }
            })
            .and_then(|(image, suffix)| {
                let stem = image.strip_suffix(&format!("-{base_task}"))?;
                Some(format!("docker_image = \"{stem}-{name}{suffix}\""))
            });
        out.push(retargeted.unwrap_or_else(|| line.to_string()));
    }
    out.join("\n") + "\n"
}

/// A task.toml with the agent's network limited to [`GUARDED_NETWORK`].
pub fn guard_task_toml(toml: &str) -> String {
    if toml.contains("[agent]") && !toml.contains("allowed_hosts") {
        toml.replacen(
            "user = \"agent\"\n",
            &format!("user = \"agent\"\n{GUARDED_NETWORK}"),
            1,
        )
    } else {
        toml.to_string()
    }
}

/// Point a copied bot's process entry (`src/main.rs`) at its own library,
/// renamed from `from` to `to` (packages, as Cargo.toml names them).
fn rename_crate(dir: &Path, from: &str, to: &str) -> Result<()> {
    let main = dir.join("src/main.rs");
    if let Ok(source) = std::fs::read_to_string(&main) {
        let ident = |package: &str| format!("{}::", package.replace('-', "_"));
        std::fs::write(&main, source.replace(&ident(from), &ident(to)))?;
    }
    Ok(())
}

/// What marks the informed bot's slot until it is written.
pub const INFORMED_TODO: &str = "TODO(informed)";

/// A verifier script graded by scoring alone: `--scoring headline` and
/// `--scoring-sessions`, every session graded (no stop at the first breach: scoring
/// scores each one, D9), and the task's informed bot, which the image builds
/// into `/opt/mtx/anchors/<informed_anchor>`, run on the same hidden set as
/// scoring's 1.
fn scoring_verifier(script: &str, informed_anchor: &str) -> String {
    let scoring = "  --scoring headline \\\n  --scoring-sessions \\\n";
    let script = if script.contains("  --stop-on-disqualify \\\n") {
        script.replacen("  --stop-on-disqualify \\\n", scoring, 1)
    } else if scoring_text::has_flag(script, "--scoring") {
        script.to_string()
    } else {
        script.replacen("mtx grade \\\n", &format!("mtx grade \\\n{scoring}"), 1)
    };
    if scoring_text::has_flag(&script, "--informed") {
        return script;
    }
    let script = script.replacen(
        "\nmtx grade \\\n",
        "\n# The informed bot, scoring's 1, runs on the same sessions after the reference,\n# told each session's latent state (never its future); the bot is told\n# nothing.\nmtx grade \\\n",
        1,
    );
    script.replacen(
        "mtx grade \\\n",
        &format!("mtx grade \\\n  --informed /opt/mtx/anchors/{informed_anchor} \\\n"),
        1,
    )
}

/// The base task's probe rungs (the probe gate's, `bench/checks/probes`),
/// rewritten for the new task, and its `probes` section; the probe crate that
/// wraps the base's reference is copied too. A base without them gives
/// none, and an empty `probes`: the task still opts in.
fn probe_rungs(
    root: &Path,
    base: &str,
    name: &str,
    family: &str,
    base_package: &str,
    new_package: &str,
) -> Result<(Vec<Value>, Value)> {
    let ladder: Value = std::fs::read_to_string(
        root.join("bench/tasks")
            .join(base)
            .join("checks/ladder.json"),
    )
    .ok()
    .and_then(|t| serde_json::from_str(&t).ok())
    .unwrap_or_default();
    let own = format!("bench/tasks/{base}/checks/rungs/probe");
    let mut rungs = Vec::new();
    for rung in ladder["rungs"].as_array().into_iter().flatten() {
        let dir = rung["dir"].as_str().unwrap_or_default();
        if dir.starts_with("bench/checks/probes") {
            rungs.push(rung.clone());
        } else if dir == own {
            let mut rung = rung.clone();
            rung["dir"] = json!(format!("bench/tasks/{name}/checks/rungs/probe"));
            rungs.push(rung);
        }
    }
    let from = root.join(&own);
    if from.join("Cargo.toml").is_file() {
        let to = root
            .join("bench/tasks")
            .join(name)
            .join("checks/rungs/probe");
        copy_dir(&from, &to, &["bin", "target"])?;
        let cargo = replace_line(
            &std::fs::read_to_string(to.join("Cargo.toml"))?,
            "name = \"mtx-probe-",
            &format!("name = \"mtx-probe-{family}\""),
        )
        .replace(
            &format!("{base_package} = {{ path"),
            &format!("{base_package} = {{ package = \"{new_package}\", path"),
        );
        std::fs::write(to.join("Cargo.toml"), cargo)?;
    }
    let probes = match &ladder["probes"] {
        Value::Object(p) if !p.contains_key("exempt") => Value::Object(p.clone()),
        _ => json!({}),
    };
    Ok((rungs, probes))
}

/// A new task's `checks/ladder.json`: doing nothing, the blind bets, the
/// reference and the informed bot, the order between them, both anchors,
/// and the probe gate's rungs and section.
fn ladder(name: &str, family: &str, probes: &(Vec<Value>, Value), count: u32) -> Value {
    let mut rungs = vec![
        json!({ "name": "nop", "dir": "bots/starter" }),
        json!({ "name": "blind-long", "dir": "bench/checks/ladder/blind-long", "may_breach": true }),
        json!({ "name": "blind-short", "dir": "bench/checks/ladder/blind-short", "may_breach": true }),
        json!({ "name": "reference", "dir": format!("bench/tasks/{name}/reference") }),
        json!({ "name": "informed", "dir": format!("bench/tasks/{name}/checks/bots/informed"), "tell_latent": true }),
    ];
    rungs.extend(probes.0.iter().cloned());
    json!({
        "family": family,
        "count": count,
        "min_rule_odds": 0.85,
        "rungs": rungs,
        "anchors": { "reference": "reference", "informed": "informed" },
        "gates": {
            "informed": ["informed"],
            "non_reading": ["nop", "blind-long", "blind-short"]
        },
        "rules": [
            "max(blind-long, blind-short) < reference",
            "reference < informed < hindsight"
        ],
        "exploits": { "bots": [], "max_profitable": 0.75, "below": "informed" },
        "probes": probes.1,
    })
}

/// `text` with the body of the table `header` replaced.
fn replace_section(text: &str, header: &str, body: &str) -> String {
    let Some(start) = text.find(&format!("{header}\n")) else {
        return text.to_string();
    };
    let from = start + header.len() + 1;
    let to = text[from..]
        .find("\n[")
        .map_or(text.len(), |i| from + i + 1);
    format!("{}{body}\n{}", &text[..from], &text[to..])
}

fn replace_line(text: &str, prefix: &str, line: &str) -> String {
    let mut done = false;
    text.lines()
        .map(|l| {
            if !done && l.starts_with(prefix) {
                done = true;
                line.to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

fn toml_string(s: &str) -> String {
    serde_json::to_string(s.trim()).unwrap_or_default()
}

pub(crate) fn copy_dir(from: &Path, to: &Path, skip: &[&str]) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| to.display().to_string())?;
    for entry in std::fs::read_dir(from).with_context(|| from.display().to_string())? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if skip.contains(&name.as_str()) || name.starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &to.join(&name), skip)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), to.join(&name))?;
        }
    }
    Ok(())
}

fn cap(spec: &TaskSpec) -> String {
    spec.max_position
        .map(|c| format!("{c} base units"))
        .unwrap_or_default()
}
fn limit(spec: &TaskSpec) -> String {
    spec.max_drawdown_usd
        .map(|l| format!("${l:.0}"))
        .unwrap_or_default()
}
fn sessions(spec: &TaskSpec) -> u32 {
    spec.hidden_sessions.unwrap_or(72)
}

fn instruction(
    spec: &TaskSpec,
    canary: &str,
    contract: &str,
    settings: &scoring_text::Settings,
) -> String {
    // The base's contract, with a Scoring section of scoring's rules in place of
    // the base's.
    let scoring = format!(
        "## Scoring\n\nYour bot is graded on {sessions} hidden scenarios, drawn from the family for each batch of runs from a secret the grader never writes down: no file anywhere holds them. Every session is graded, a breached one too. <!-- {TODO}: how the hidden set splits by regime, how the account is valued, and anything else this task's grade adds. The rest of this contract came from the base task: make every line describe scoring only (no reward over the hindsight bound, no skill). -->\n\n{block}\n\nThe report also gives your return on capital, your per-session Sharpe ratio, your drawdowns against the loss limit, the share of sessions that made money and your worst session. These explain the score; they aren't scored.\n\n",
        sessions = sessions(spec),
        block = scoring_text::block(settings),
    );
    // The base's tool lines describe legacy practice: under scoring, mtx-practice
    // scores by the verifier's scoring settings, and only calibrated scenarios.
    let contract = contract
        .lines()
        .map(|l| {
            if l.starts_with("- `mtx-practice`") {
                PRACTICE_LINE.to_string()
            } else if l.starts_with("- `mtx`:") {
                MTX_LINE.to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + if contract.ends_with('\n') { "\n" } else { "" };
    let contract = contract.as_str();
    let contract = match contract.find("\n## Scoring\n") {
        Some(i) => {
            let rest = &contract[i + 1..];
            let end = rest[1..].find("\n## ").map_or(rest.len(), |j| j + 2);
            format!("{}{scoring}{}", &contract[..=i], &rest[end..])
        }
        None => format!("{contract}\n{scoring}"),
    };
    format!(
        "{canary}\n{summary}\n\n**You have an hour** (at the standard time limit). When time is up you're stopped, and whatever is in `/app/bot` is graded as it stands, with the `bin/bot` it last built. Keep a working, built bot there all along, and replace it only with a version you've checked is better: an experiment or a parameter sweep still running when time runs out counts for nothing.\n\n## Where it trades\n\n<!-- {TODO}: the market, the snapshot, and the scenario family the hidden sessions are drawn from: every range and odd the grader uses, as distributions, not structure. Regimes: {regimes} -->\n\n{contract}",
        summary = spec.summary.trim(),
        regimes = spec.regimes.trim(),
    )
}

fn readme(spec: &TaskSpec) -> String {
    let name = spec.name.trim();
    format!(
        "# solana-foundation/{name}\n\n{summary}\n\n| | |\n| --- | --- |\n| Market | <!-- {TODO}: the actual instrument, venue and pinned snapshot --> |\n| Sessions | {sessions} hidden per grade; <!-- {TODO}: how they split by regime --> practice |\n| Mandate | {cap} position cap; {limit} loss limit |\n| Scoring | <!-- {TODO}: scoring settings and valuation --> |\n| Reference | <!-- {TODO}: its reward, and what it does in one line --> |\n| Anchors | Scoring: 0.5 the reference; 1 the informed bot, <!-- {TODO}: what it knows, in one line --> |\n\nHow every task is scored, and how risk is enforced, is in the\n[dataset README](../README.md#how-a-bot-is-judged).\n\n## The skill\n\nA good bot profits here because it {thesis}\n\n- **Wins:** {wins}\n- **Loses:** {loses}\n\n## The market\n\n<!-- {TODO}: the scenario family: what moves, how often, what the agent can observe. Regimes: {regimes} -->\n\n## Scoring\n\n<!-- {TODO}: only what's specific to this task: the bound, valuation, extra void or disqualifying conditions. -->\n\n## Baselines\n\n<!-- {TODO}: the check table (oracle, nop, cheater, sneaky), the ladder, the reference's numbers on fresh sets. -->\n\n## Realism limits\n\n<!-- {TODO}: what the simulation doesn't model. -->\n\n## More\n\n- [DESIGN.md](DESIGN.md): the design record.\n- [instruction.md](instruction.md): what the agent is told.\n",
        summary = spec.summary.trim(),
        sessions = sessions(spec),
        cap = cap(spec),
        limit = limit(spec),
        thesis = spec.thesis.trim().trim_end_matches('.').to_string() + ".",
        wins = spec.wins.trim(),
        loses = spec.loses.trim(),
        regimes = spec.regimes.trim(),
    )
}

/// The design record's sections, each a prompt until it's written
/// (see skills/trading-task-design/references/design-record.md).
const DESIGN_SECTIONS: &[(&str, &str)] = &[
    (
        "Expert research",
        "why this is a real expert task, the expert's method, where non-experts go wrong, with sources",
    ),
    (
        "The central decision",
        "the one decision the task is about, and the options that look defensible",
    ),
    (
        "Variants",
        "each regime and the best response to it; a table of which habit fails where",
    ),
    (
        "Levers",
        "what the market does, what a good bot does, and how an honest operator detects each lever",
    ),
    (
        "No tells",
        "the audit: nothing in the path's shape gives away what a trader couldn't see",
    ),
    (
        "Detectability",
        "how early a good bot can tell the regime, measured on generated sets",
    ),
    (
        "Fairness",
        "what the agent is told, what it can learn from practice, and that the reference stays inside the mandate",
    ),
    (
        "Failure modes, priced",
        "each way a bot can lose, and what it costs",
    ),
    (
        "Predictions",
        "what you expect each model tier to score, before running them",
    ),
    (
        "Support and mandate",
        "position profile and valuation; market mechanism, venue and supported actions; mandate measurements and refusals; reused coverage and missing work",
    ),
    (
        "Teaching guides",
        "position, market-mechanism and strategy teaching, worked examples and tested labs, or reviewed links to existing coverage",
    ),
    (
        "Evidence",
        "exact task, strategy, fixture and evaluation revisions; separate deployment evidence and its freshness",
    ),
    ("Generations", "what each version learned"),
];

fn design(spec: &TaskSpec) -> String {
    let mut out = format!(
        "# Design record: {name}\n\nWritten to `skills/trading-task-design/references/design-record.md`. The\nREADME says what the task is; this says why it's built this way, and what\neach version learned.\n\n## Thesis\n\nA good bot profits here because it {thesis}\n\n- **Wins:** {wins}\n- **Loses:** {loses}\n- **Regimes:** {regimes}\n- **Mandate:** {cap} position cap, {limit} loss limit, {sessions} hidden sessions per grade.\n",
        name = spec.name.trim(),
        thesis = spec.thesis.trim().trim_end_matches('.').to_string() + ".",
        wins = spec.wins.trim(),
        loses = spec.loses.trim(),
        regimes = spec.regimes.trim(),
        cap = cap(spec),
        limit = limit(spec),
        sessions = sessions(spec),
    );
    for (title, prompt) in DESIGN_SECTIONS {
        out.push_str(&format!("\n## {title}\n\n<!-- {TODO}: {prompt}. -->\n"));
    }
    out
}

/// Authoring work grouped by purpose, independent of strategy deployment.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(
    tag = "phase",
    content = "step",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
pub enum TaskStep {
    Definition(DefinitionStep),
    Implementation(ImplementationStep),
    Evaluation(EvaluationStep),
    Publication(PublicationStep),
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
    ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum DefinitionStep {
    ThesisAndDesign,
    PositionAndMarketContract,
    TeachingGuides,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
    ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum ImplementationStep {
    ScenarioFamily,
    ReferenceStrategy,
    InformedStrategy,
    ImageAnchors,
    PracticeScenarios,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
    ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum EvaluationStep {
    ScoringContract,
    AdversarialProbes,
    StrategyLadder,
    AgentTrials,
    ExecutionParity,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
    ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum PublicationStep {
    AgentInstructions,
    TaskReadme,
    Registry,
    PackagingChecks,
}

impl TaskStep {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Definition(DefinitionStep::ThesisAndDesign) => "definition.thesis-and-design",
            Self::Definition(DefinitionStep::PositionAndMarketContract) => {
                "definition.position-and-market-contract"
            }
            Self::Definition(DefinitionStep::TeachingGuides) => "definition.teaching-guides",
            Self::Implementation(ImplementationStep::ScenarioFamily) => {
                "implementation.scenario-family"
            }
            Self::Implementation(ImplementationStep::ReferenceStrategy) => {
                "implementation.reference-strategy"
            }
            Self::Implementation(ImplementationStep::InformedStrategy) => {
                "implementation.informed-strategy"
            }
            Self::Implementation(ImplementationStep::ImageAnchors) => {
                "implementation.image-anchors"
            }
            Self::Implementation(ImplementationStep::PracticeScenarios) => {
                "implementation.practice-scenarios"
            }
            Self::Evaluation(EvaluationStep::ScoringContract) => "evaluation.scoring-contract",
            Self::Evaluation(EvaluationStep::AdversarialProbes) => "evaluation.adversarial-probes",
            Self::Evaluation(EvaluationStep::StrategyLadder) => "evaluation.strategy-ladder",
            Self::Evaluation(EvaluationStep::AgentTrials) => "evaluation.agent-trials",
            Self::Evaluation(EvaluationStep::ExecutionParity) => "evaluation.execution-parity",
            Self::Publication(PublicationStep::AgentInstructions) => {
                "publication.agent-instructions"
            }
            Self::Publication(PublicationStep::TaskReadme) => "publication.task-readme",
            Self::Publication(PublicationStep::Registry) => "publication.registry",
            Self::Publication(PublicationStep::PackagingChecks) => "publication.packaging-checks",
        }
    }
}

// Clap accepts dotted names while JSON retains the typed phase and step.
impl ValueEnum for TaskStep {
    fn value_variants<'a>() -> &'a [Self] {
        &[
            Self::Definition(DefinitionStep::ThesisAndDesign),
            Self::Definition(DefinitionStep::PositionAndMarketContract),
            Self::Definition(DefinitionStep::TeachingGuides),
            Self::Implementation(ImplementationStep::ScenarioFamily),
            Self::Implementation(ImplementationStep::ReferenceStrategy),
            Self::Implementation(ImplementationStep::InformedStrategy),
            Self::Implementation(ImplementationStep::ImageAnchors),
            Self::Implementation(ImplementationStep::PracticeScenarios),
            Self::Evaluation(EvaluationStep::ScoringContract),
            Self::Evaluation(EvaluationStep::AdversarialProbes),
            Self::Evaluation(EvaluationStep::StrategyLadder),
            Self::Evaluation(EvaluationStep::AgentTrials),
            Self::Evaluation(EvaluationStep::ExecutionParity),
            Self::Publication(PublicationStep::AgentInstructions),
            Self::Publication(PublicationStep::TaskReadme),
            Self::Publication(PublicationStep::Registry),
            Self::Publication(PublicationStep::PackagingChecks),
        ]
    }

    fn to_possible_value(&self) -> Option<clap::builder::PossibleValue> {
        Some(clap::builder::PossibleValue::new(self.as_str()))
    }
}

impl std::fmt::Display for TaskStep {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// File checks are distinct from reviews that require external evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepState {
    Done,
    Todo,
    Manual,
}

#[cfg(test)]
impl StepState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Todo => "todo",
            Self::Manual => "manual",
        }
    }
}

/// One step of a task's road to publication. Done means the file check
/// passed; it is not a benchmark or deployment maturity claim.
#[derive(Debug, Clone, Serialize)]
pub struct Step {
    pub id: TaskStep,
    pub title: &'static str,
    pub state: StepState,
    pub detail: String,
    pub next: String,
}

impl Step {
    fn new(id: TaskStep, title: &'static str, done: bool, detail: String, next: String) -> Self {
        Self {
            id,
            title,
            state: if done {
                StepState::Done
            } else {
                StepState::Todo
            },
            detail,
            next: if done { String::new() } else { next },
        }
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn todos(text: &str) -> usize {
    text.matches(TODO).count()
}

/// The task as the lists read it: its `[metadata.mtx]` and reference crate,
/// or what is wrong with them.
fn meta_of(root: &Path, task: &str) -> Result<tasks::Task, String> {
    tasks::load_one(root, task.to_string()).map_err(|e| format!("{e:#}"))
}

/// A reference bot's strategy sources, by file name: everything in its `src`
/// but the process entry point, as `just solution` copies them.
fn strategy_sources(bot_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(bot_dir.join("src"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "rs"))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "main.rs")
        .collect();
    names.sort();
    names
}

/// Which steps are done for a task, and what to do next.
pub fn status(root: &Path, task: &str) -> Result<Vec<Step>> {
    let dir = root.join("bench/tasks").join(task);
    if !dir.join("task.toml").is_file() {
        let known = list(root)
            .iter()
            .map(|t| t["name"].as_str().unwrap_or("").to_string())
            .collect::<Vec<_>>();
        bail!(
            "no task `{task}` in bench/tasks (tasks: {}). Create one with task_new.",
            known.join(", ")
        );
    }
    let meta = meta_of(root, task);
    let problem = meta.as_ref().err().cloned().unwrap_or_default();
    let meta = meta.ok();
    let family = meta
        .as_ref()
        .map_or_else(|| family_of(task), |t| t.mtx.generator.clone());
    let mut steps = Vec::new();

    for (id, title) in [
        (
            TaskStep::Definition(DefinitionStep::PositionAndMarketContract),
            "Instrument support and mandate enforcement",
        ),
        (
            TaskStep::Definition(DefinitionStep::TeachingGuides),
            "Teaching guides and worked examples",
        ),
    ] {
        steps.push(Step {
            id,
            title,
            state: StepState::Manual,
            detail: "requires evidence review; file presence cannot establish completion".into(),
            next: guide_for(id).into(),
        });
    }

    let design = read(&dir.join("DESIGN.md"));
    let n = todos(&design);
    steps.push(Step::new(
        TaskStep::Definition(DefinitionStep::ThesisAndDesign),
        "Thesis and design record",
        !design.is_empty() && n == 0,
        if design.is_empty() {
            "no DESIGN.md".into()
        } else {
            format!(
                "{n} section{} still to write",
                if n == 1 { "" } else { "s" }
            )
        },
        format!(
            "Fill in bench/tasks/{task}/DESIGN.md, section by section (mtx task guide definition.thesis-and-design)."
        ),
    ));

    let test = read(&dir.join("tests/test.sh"));
    let draw = test
        .split("--draw")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .unwrap_or("")
        .to_string();
    // The task's generator is one a task already draws or one of its own: it
    // is done when task.toml names a registered generator that test.sh draws.
    let own = family_of(task);
    let base_todo = test.contains("TODO(family)");
    let drawn = meta.is_some() && draw == family && !base_todo;
    let anchor = meta
        .as_ref()
        .map_or_else(|| family.clone(), |t| t.mtx.anchor().to_string());
    steps.push(Step::new(
        TaskStep::Implementation(ImplementationStep::ScenarioFamily),
        "Scenario family",
        drawn,
        if meta.is_none() {
            format!("task.toml's [metadata.mtx] doesn't load: {problem}")
        } else if base_todo {
            format!("tests/test.sh still grades on the base's `{draw}` family")
        } else if draw != family {
            format!("task.toml's generator is `{family}`, but tests/test.sh draws `{draw}`")
        } else {
            format!("test.sh draws `{family}`")
        },
        format!(
            "Either reuse a registered generator ({}) or write the `{own}` family in crates/grader (mtx task guide implementation.scenario-family) and register it in `GENERATORS` (crates/grader/src/generators.rs). Then set `generator` in bench/tasks/{task}/task.toml, make tests/test.sh draw it with `--draw`, point --reference at /opt/mtx/anchors/{anchor} (and --informed at /opt/mtx/anchors/{anchor}-informed), and drop the TODO there.",
            mtx_grader::generators::names().join(", ")
        ),
    ));

    let bot_src = read(&dir.join("reference/src/main.rs"));
    let generated = tasks::stale(root).unwrap_or_default();
    let solution_prefix = format!("bench/tasks/{task}/solution/");
    let solution_stale = generated.iter().any(|p| p.starts_with(&solution_prefix));
    steps.push(Step::new(
        TaskStep::Implementation(ImplementationStep::ReferenceStrategy),
        "Reference bot and oracle",
        meta.is_some() && !bot_src.is_empty() && !solution_stale,
        if meta.is_none() {
            format!("the reference doesn't load: {problem}")
        } else if bot_src.is_empty() {
            "reference/src/main.rs is missing".into()
        } else if solution_stale {
            "solution/ differs from reference/".into()
        } else {
            "reference/, and the oracle matches it".to_string()
        },
        "Write the reference strategy in reference/ (mtx task guide implementation.reference-strategy), then `mtx task sync` to copy it into the oracle.".into(),
    ));

    let scoring = meta
        .as_ref()
        .is_some_and(|t| t.mtx.headline == tasks::Headline::Headline);
    if scoring {
        steps.push(anchors_step(root, task));
    }

    let anchored = meta.is_some() && !generated.iter().any(|p| p.ends_with("anchors.txt"));
    steps.push(Step::new(
        TaskStep::Implementation(ImplementationStep::ImageAnchors),
        "Image anchor registration",
        anchored,
        if anchored { format!("the image builds {} into /opt/mtx/anchors/{anchor}", meta.as_ref().map(|t| t.reference.package.clone()).unwrap_or_default()) } else { "bench/image/anchors.txt doesn't list this task's reference yet".into() },
        "Run `mtx task sync` (the image builds what bench/image/anchors.txt lists), then `just image`.".to_string(),
    ));

    let practice: Vec<PathBuf> = std::fs::read_dir(dir.join("environment/practice"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    let calibrated = practice
        .iter()
        .filter(|p| read(p).contains("\"reference_pnl_usd\""))
        .count();
    // A task that keeps its reference out of practice (`practice_reference =
    // false`) carries no baseline in its practice files: agents shown the
    // reference's PnL tune toward it.
    let hidden = read(&dir.join("task.toml")).lines().any(|l| {
        l.split_once('=')
            .is_some_and(|(k, v)| k.trim() == "practice_reference" && v.trim() == "false")
    });
    let plural = if practice.len() == 1 { "" } else { "s" };
    // the scorer evaluates practice as it scores the hidden set, against both anchors:
    // every practice file carries the reference's and the informed bot's PnL.
    let informed = practice
        .iter()
        .filter(|p| read(p).contains("\"informed_pnl_usd\""))
        .count();
    steps.push(if scoring {
        Step::new(
            TaskStep::Implementation(ImplementationStep::PracticeScenarios),
            "Practice scenarios, calibrated with both anchors",
            !hidden && !practice.is_empty() && calibrated == practice.len() && informed == practice.len(),
            if hidden {
                "the task hides its reference from practice (`practice_reference = false`), but the scorer evaluates practice against it".to_string()
            } else {
                format!("{} practice scenario{plural}: {calibrated} with the reference's PnL, {informed} with the informed bot's", practice.len())
            },
            format!("Draw a practice set from the family (`mtx scenario generate --family {family} --out bench/tasks/{task}/environment/practice --prefix practice --count 6 --seed <any number>`), then `just calibrate bench/tasks/{task}/reference <files>` and `mtx calibrate --informed --scoring-sessions --snapshot snapshots/<snapshot> --bot bench/tasks/{task}/checks/bots/informed --practice {family} --practice-seed <the seed> --practice-count 6 --out bench/tasks/{task}/environment/practice` (it redraws the same set host-side so the informed bot is told each session's latent state, and the files keep only its PnL and a neutral description); a scoring task keeps no `practice_reference = false`."),
        )
    } else if hidden {
        Step::new(
            TaskStep::Implementation(ImplementationStep::PracticeScenarios),
            "Practice scenarios, no reference baseline",
            !practice.is_empty() && calibrated == 0,
            format!("{} practice scenario{plural}, {calibrated} with a baseline (the task hides its reference from practice)", practice.len()),
            format!("Draw a practice set from the family (`mtx scenario generate --family {family} --out bench/tasks/{task}/environment/practice --prefix practice --count 6 --seed <any number>`); the task's `practice_reference = false` keeps `reference_pnl_usd` out of the files."),
        )
    } else {
        Step::new(
            TaskStep::Implementation(ImplementationStep::PracticeScenarios),
            "Practice scenarios, calibrated",
            !practice.is_empty() && calibrated == practice.len(),
            format!("{} practice scenario{plural}, {calibrated} calibrated", practice.len()),
            format!("Draw a practice set from the family (`mtx scenario generate --family {family} --out bench/tasks/{task}/environment/practice --prefix practice --count 6 --seed <any number>`), then `just calibrate bench/tasks/{task}/reference <files>`."),
        )
    });

    let instr = read(&dir.join("instruction.md"));
    let n = todos(&instr);
    let budget = instr.contains("You have an hour");
    steps.push(Step::new(
        TaskStep::Publication(PublicationStep::AgentInstructions),
        "The agent's instruction",
        n == 0 && budget,
        format!(
            "{n} {TODO}{}{}",
            if n == 1 { "" } else { "s" },
            if budget { "" } else { "; no time-budget line" }
        ),
        format!(
            "Write bench/tasks/{task}/instruction.md as a contract (mtx task guide publication.agent-instructions)."
        ),
    ));

    if scoring {
        steps.push(scoring_step(task, &test, &instr));
        steps.push(probes_step(root, task));
    }

    let readme = read(&dir.join("README.md"));
    let sections = [
        "## The skill",
        "## The market",
        "## Scoring",
        "## Baselines",
        "## Realism limits",
        "## More",
    ];
    let missing: Vec<&str> = sections
        .iter()
        .copied()
        .filter(|s| !readme.contains(s))
        .collect();
    let n = todos(&readme);
    steps.push(Step::new(
        TaskStep::Publication(PublicationStep::TaskReadme),
        "README, to the template",
        missing.is_empty() && n == 0,
        if missing.is_empty() {
            format!("{n} {TODO}{}", if n == 1 { "" } else { "s" })
        } else {
            format!("missing {}", missing.join(", "))
        },
        "Fill in the README's sections (template: \"Task READMEs\" in bench/tasks/README.md)."
            .into(),
    ));

    steps.push(Step::new(
        TaskStep::Publication(PublicationStep::Registry),
        "Generated lists",
        meta.is_some() && generated.is_empty(),
        if meta.is_none() {
            format!("task.toml doesn't load: {problem}")
        } else if generated.is_empty() {
            "the Justfile, image, dataset and READMEs list every task".into()
        } else {
            format!(
                "stale: {}",
                generated
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        },
        "Fill in the task's `[metadata.mtx]` in task.toml, then run `mtx task sync`.".into(),
    ));

    let lint = std::process::Command::new("harbor")
        .args(["lint"])
        .arg(&dir)
        .args(["--select", "ALL", "--ignore", "unpinned-image"])
        .output();
    let (lint_ok, lint_detail) = match lint {
        Ok(out) if out.status.success() => (true, "harbor lint passes".to_string()),
        Ok(out) => (
            false,
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .chain(String::from_utf8_lossy(&out.stderr).lines())
                .take(6)
                .collect::<Vec<_>>()
                .join(" · "),
        ),
        Err(_) => (
            false,
            "harbor isn't installed (`uv tool install harbor`)".to_string(),
        ),
    };
    steps.push(Step::new(
        TaskStep::Publication(PublicationStep::PackagingChecks),
        "Harbor lint",
        lint_ok,
        lint_detail,
        format!("harbor lint bench/tasks/{task} --select ALL --ignore unpinned-image"),
    ));

    steps.push(Step {
        id: TaskStep::Evaluation(EvaluationStep::AgentTrials),
        title: "Trials with real agents",
        state: StepState::Manual,
        detail: "requires reviewed agent runs; can't be read from files".into(),
        next: guide_for(TaskStep::Evaluation(EvaluationStep::AgentTrials)).into(),
    });
    for (id, title) in [
        (
            TaskStep::Evaluation(EvaluationStep::StrategyLadder),
            "Strategy ladder on fresh sets",
        ),
        (
            TaskStep::Evaluation(EvaluationStep::ExecutionParity),
            "Pinned execution and accounting parity",
        ),
    ] {
        steps.push(Step {
            id,
            title,
            state: StepState::Manual,
            detail: "requires execution evidence; file presence cannot establish completion".into(),
            next: guide_for(id).into(),
        });
    }
    steps.sort_by_key(|step| step.id);
    Ok(steps)
}

/// A task's `checks/ladder.json`, or null.
fn ladder_file(root: &Path, task: &str) -> Value {
    serde_json::from_str(&read(
        &root
            .join("bench/tasks")
            .join(task)
            .join("checks/ladder.json"),
    ))
    .unwrap_or_default()
}

/// Where a task's anchors must live, from the repository's root: the
/// reference is its own `reference/` crate (what the image builds into
/// `/opt/mtx/anchors/<anchor>` for the verifier), the informed bot its
/// `checks/bots/informed`.
pub fn anchor_dirs(task: &str) -> (String, String) {
    (
        format!("bench/tasks/{task}/reference"),
        format!("bench/tasks/{task}/checks/bots/informed"),
    )
}

/// What's wrong with the rungs a scoring task's ladder names as its anchors,
/// from the ladder file alone: each must be a rung, never `may_breach`, the
/// reference the task's own reference crate, run as it is (no `env`, not
/// told), and the
/// informed bot the task's informed crate, told the session's latent state
/// (`tell_latent`, what the verifier's `--informed` tells it) and not the
/// whole regime (`tell_regime`, which holds the session's future), so
/// neither a better-tuned bot that reads nothing nor an oracle can pose as
/// the 1.
pub fn anchor_rung_problems(ladder: &Value, task: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let (reference_dir, informed_dir) = anchor_dirs(task);
    let norm = |d: &str| d.trim_start_matches("./").trim_end_matches('/').to_string();
    for (role, scale, want) in [
        ("reference", "0.5", reference_dir),
        ("informed", "1", informed_dir),
    ] {
        let Some(name) = ladder["anchors"][role].as_str() else {
            problems.push(format!(
                "ladder.json's `anchors.{role}` names no rung (the {scale})"
            ));
            continue;
        };
        let Some(rung) = ladder["rungs"]
            .as_array()
            .and_then(|rungs| rungs.iter().find(|r| r["name"] == name))
        else {
            problems.push(format!(
                "`anchors.{role}` is `{name}`, which isn't a rung in ladder.json"
            ));
            continue;
        };
        let dir = rung["dir"].as_str().map(norm).unwrap_or_default();
        if dir != want {
            problems.push(format!(
                "the {role} anchor `{name}` runs {dir}, not the task's {role} bot, {want}"
            ));
        }
        if rung.get("env").is_some_and(|e| !e.is_null()) {
            problems.push(format!(
                "the {role} anchor `{name}` sets `env`: an anchor runs as it is"
            ));
        }
        // The ladder leaves a `may_breach` rung's breaches out of its clean-run
        // list, which the strength band reads: an anchor never may.
        if rung["may_breach"] == Value::Bool(true) {
            problems.push(format!(
                "the {role} anchor `{name}` is `may_breach`: an anchor stays inside its mandate, and the ladder must report it if it doesn't"
            ));
        }
        let latent = rung["tell_latent"] == Value::Bool(true);
        let regime = rung["tell_regime"] == Value::Bool(true);
        match role {
            "reference" if latent || regime => problems.push(format!(
                "the reference anchor `{name}` is told the session (`tell_latent` or `tell_regime`): the 0.5 reads the market as a bot does"
            )),
            "informed" if regime => problems.push(format!(
                "the informed anchor `{name}` is told the whole regime (`tell_regime`), the session's future too: that is an oracle, not the 1; tell it the latent state (`tell_latent: true`), as the verifier does"
            )),
            "informed" if !latent => problems.push(format!(
                "the informed anchor `{name}` isn't told the latent state (`tell_latent: true`): without what the verifier tells it, it isn't the 1"
            )),
            _ => {}
        }
    }
    problems
}

/// The anchors a scoring task's ladder names: the task's own bots, the informed
/// one told the latent state and no longer the scaffold's copy of the reference,
/// and the verifier grading against the anchor the image builds from the
/// reference crate. What's wrong, if anything.
pub fn anchor_problems(root: &Path, task: &str) -> Vec<String> {
    let ladder = ladder_file(root, task);
    if ladder.is_null() {
        return vec!["checks/ladder.json is missing or isn't JSON".into()];
    }
    let mut problems = anchor_rung_problems(&ladder, task);
    let (reference, informed) = anchor_dirs(task);
    for (role, dir) in [("reference", &reference), ("informed", &informed)] {
        if !root.join(dir).join("Cargo.toml").is_file() {
            problems.push(format!("the {role} anchor's crate, {dir}, doesn't exist"));
        }
    }
    let unwritten = std::fs::read_dir(root.join(&informed).join("src"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| read(&e.path()).contains(INFORMED_TODO));
    if unwritten {
        problems.push(format!(
            "{informed} is still the scaffold's copy of the reference ({INFORMED_TODO})"
        ));
    }
    // The verifier's 0.5 is the image's build of the reference crate.
    if let Ok(meta) = tasks::load_one(root, task.to_string()) {
        let want = format!("/opt/mtx/anchors/{}", meta.mtx.anchor());
        let test = read(&root.join("bench/tasks").join(task).join("tests/test.sh"));
        if scoring_text::flag_value(&test, "--reference").as_deref() != Some(want.as_str()) {
            problems.push(format!(
                "tests/test.sh doesn't grade against `--reference {want}`, the image's build of {reference}"
            ));
        }
    }
    problems
}

fn anchors_step(root: &Path, task: &str) -> Step {
    let problems = anchor_problems(root, task);
    Step::new(
        TaskStep::Implementation(ImplementationStep::InformedStrategy),
        "Informed strategy and reference binding",
        problems.is_empty(),
        if problems.is_empty() {
            "ladder.json names both anchors, and both bots exist".into()
        } else {
            problems.join("; ")
        },
        format!(
            "Write the informed bot in bench/tasks/{task}/checks/bots/informed and name both anchors in checks/ladder.json's `anchors` (mtx task guide implementation.informed-strategy)."
        ),
    )
}

/// What a scoring task's verifier and instruction lack: the verifier grades with
/// `--scoring headline` and `--scoring-sessions` and every session, and the
/// instruction carries the current scoring rules.
pub fn scoring_problems(test: &str, instruction: &str) -> Vec<String> {
    let mut problems = Vec::new();
    if scoring_text::flag_value(test, "--scoring").as_deref() != Some("headline") {
        problems.push(
            "tests/test.sh doesn't grade with `--scoring headline` (scoring as the one score)"
                .to_string(),
        );
    }
    if !scoring_text::has_flag(test, "--scoring-sessions") {
        problems.push("tests/test.sh doesn't pass `--scoring-sessions`".to_string());
    }
    if scoring_text::has_flag(test, "--stop-on-disqualify") {
        problems.push(
            "tests/test.sh stops at the first breach (`--stop-on-disqualify`): scoring grades every session"
                .to_string(),
        );
    }
    for flag in ["--ceiling", "--eta"] {
        if scoring_text::has_flag(test, flag) {
            problems.push(format!(
                "tests/test.sh passes `{flag}`: a scoring task's 1 is its informed bot, never a given or proxy ceiling"
            ));
        }
    }
    let leftovers = legacy_wording(instruction);
    if !leftovers.is_empty() {
        problems.push(format!(
            "instruction.md still describes legacy scoring ({}): a scoring task has one score",
            leftovers.join(", ")
        ));
    }
    match scoring_text::Settings::of_verifier(test) {
        Err(e) => problems.push(format!("{e:#}")),
        Ok(settings) => match scoring_text::with_block(instruction, &settings) {
            Ok(None) => problems.push("instruction.md has no `mtx:scoring` block".to_string()),
            Ok(Some(text)) if text != instruction => problems.push(
                "instruction.md's scoring rules are stale (`mtx task sync` rewrites them)"
                    .to_string(),
            ),
            Ok(Some(_)) => {}
            Err(e) => problems.push(format!("instruction.md: {e:#}")),
        },
    }
    problems
}

/// The legacy scoring words an instruction holds outside its scoring block:
/// `skill`, the hindsight bound, `reference_ratio`.
pub fn legacy_wording(instruction: &str) -> Vec<&'static str> {
    let outside = match (
        instruction.find("<!-- mtx:scoring begin"),
        instruction.find(scoring_text::END),
    ) {
        (Some(b), Some(e)) if e > b => {
            format!("{}{}", &instruction[..b], &instruction[e..])
        }
        _ => instruction.to_string(),
    }
    .to_lowercase();
    let word = |w: &str| {
        outside.match_indices(w).any(|(i, _)| {
            let before = outside[..i].chars().next_back();
            let after = outside[i + w.len()..].chars().next();
            let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
            edge(before) && edge(after)
        })
    };
    [
        ("skill", "`skill`"),
        ("hindsight bound", "the hindsight bound"),
        ("reference_ratio", "`reference_ratio`"),
    ]
    .into_iter()
    .filter(|(w, _)| word(w))
    .map(|(_, label)| label)
    .collect()
}

fn scoring_step(task: &str, test: &str, instruction: &str) -> Step {
    let problems = scoring_problems(test, instruction);
    Step::new(
        TaskStep::Evaluation(EvaluationStep::ScoringContract),
        "Scored by scoring, and the agent told how",
        problems.is_empty(),
        if problems.is_empty() {
            "the verifier grades by scoring, and instruction.md states its rules".into()
        } else {
            problems.join("; ")
        },
        format!(
            "In bench/tasks/{task}: grade with `--scoring headline --scoring-sessions` and without `--stop-on-disqualify` in tests/test.sh; put the `mtx:scoring` markers in instruction.md's Scoring section and run `mtx task sync` (mtx task guide evaluation.scoring-contract)."
        ),
    )
}

/// The probe gate (bench/checks/probes): a scoring task's ladder declares a
/// `probes` section, `{}` or `{"exempt": "why"}`; once the gate is in the
/// repository, a task that doesn't opt out runs its probe rungs.
pub fn probe_problems(root: &Path, task: &str) -> Vec<String> {
    let ladder = ladder_file(root, task);
    let Some(probes) = ladder["probes"].as_object() else {
        return vec!["ladder.json has no `probes` section".into()];
    };
    if let Some(why) = probes.get("exempt") {
        return if why.as_str().is_some_and(|w| !w.trim().is_empty()) {
            Vec::new()
        } else {
            vec!["ladder.json's `probes.exempt` gives no reason".into()]
        };
    }
    let gate = root.join("bench/checks/probes/Cargo.toml").is_file();
    let runs = ladder["rungs"].as_array().into_iter().flatten().any(|r| {
        r["dir"]
            .as_str()
            .is_some_and(|d| d.starts_with("bench/checks/probes"))
    });
    if gate && !runs {
        vec!["ladder.json opts into the probe gate but lists none of its rungs (bench/checks/probes/README.md)".into()]
    } else {
        Vec::new()
    }
}

fn probes_step(root: &Path, task: &str) -> Step {
    let problems = probe_problems(root, task);
    Step::new(
        TaskStep::Evaluation(EvaluationStep::AdversarialProbes),
        "The probe gate",
        problems.is_empty(),
        if problems.is_empty() {
            "ladder.json opts into the probe gate".into()
        } else {
            problems.join("; ")
        },
        format!(
            "Add `\"probes\": {{}}` to bench/tasks/{task}/checks/ladder.json, and the probe rungs once bench/checks/probes is in the repository (mtx task guide evaluation.adversarial-probes)."
        ),
    )
}

/// The first step not done, if any.
pub fn next(steps: &[Step]) -> Option<&Step> {
    steps
        .iter()
        .find(|s| s.state == StepState::Todo)
        .or_else(|| steps.iter().find(|s| s.state == StepState::Manual))
}

/// Every task, with how far along it is.
pub fn list(root: &Path) -> Vec<Value> {
    let mut names: Vec<String> = std::fs::read_dir(root.join("bench/tasks"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("task.toml").is_file())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let version = read(&root.join("bench/tasks").join(&name).join("task.toml"))
                .lines()
                .find_map(|l| {
                    l.strip_prefix("version = ")
                        .map(|v| v.trim_matches('"').to_string())
                });
            let family =
                meta_of(root, &name).map_or_else(|_| family_of(&name), |t| t.mtx.generator);
            json!({ "name": name, "version": version, "family": family })
        })
        .collect()
}

/// Exhaustive: adding a step requires its authoring instructions.
pub fn guide_for(step: TaskStep) -> &'static str {
    match step {
        TaskStep::Definition(DefinitionStep::ThesisAndDesign) => {
            "Write the design record before building. Thesis: one sentence, `a good bot profits here because it ___`. Then, section by section: expert research (who does this for money, their method, where non-experts go wrong, with sources); the central decision and the options that look defensible; variants (each regime flips the best response); levers with how an honest operator detects each; the no-tells audit; detectability; fairness; failure modes priced; predictions per model tier; generations. If you can't write where non-experts go wrong, the task has no failure mode worth measuring. Deeper: skills/trading-task-design/references/design-record.md."
        }
        TaskStep::Implementation(ImplementationStep::ScenarioFamily) => {
            "A family is a generator `(seed) -> scenario`, in crates/grader: see `ShockFamily` (scenario.rs) for scripted moves and `MakingFamily` (making.rs) for counterparties. Vary what tests the thesis (timing, depth, legs, recovery, duration); include adversarial draws (a move that doesn't revert, a fake-out, a calm session); justify and disclose regime odds, including adverse cases (mirroring is a control, not a universal 50/50 rule); hide the generator's mechanics (uneven steps and gaps, a random tail, small noise); respect protocol physics (Phoenix's oracle band: steps <= 4%). Give it `draw` and `draw_set` (stratified by the family's odds) and a hindsight bound. Register it in `GENERATORS` (crates/grader/src/generators.rs) with its practice and hidden draws; `mtx grade --draw` and `mtx scenario generate --family` take its name. Before publishing, read the generator as an adversary: if knowing it alone beats the reference, it leaks. Deeper: SKILL.md step 2, references/ladder-and-ceilings.md."
        }
        TaskStep::Implementation(ImplementationStep::ReferenceStrategy) => {
            "For new scoring tasks the reference anchors 0.5 before the near-breach charge: a reasonable, simple strategy, not an optimum, sized to the cap and inside the loss limit on every session. Avoid mechanical biases (a bid always placed before the ask). It runs on the same hidden sessions in every grade, so hidden sets need no calibration; practice scenarios do. Keep the oracle identical: `just solution`. Then build the ladder: nop, a blind bet, a naive strategy, the reference, a ceiling, as strict inequalities (`just ladder <family>`). Deeper: SKILL.md step 3, references/ladder-and-ceilings.md."
        }
        TaskStep::Implementation(ImplementationStep::InformedStrategy) => {
            "Scoring has three anchors: doing nothing (0), the reference (0.5) and the informed bot (1). The informed bot is a bot, not a hindsight figure: it knows every fact the task's data could tell in principle (the regime, the informed wallets, the fair-value model, the funding process, the cost curves) but not the session's future randomness, and it trades the same market under the same costs, mandate and latency. What it is told is the session's latent state, which the family's generator picks and classifies (`LATENT_FIELDS` in crates/grader/src/generators.rs: actor identities and the process, never a session's realised draws, so flash-crash's shock tells it nothing): the verifier hands it as MTX_REGIME with `mtx grade --informed`, on the same hidden set as the bot, and the ladder's informed rung gets the same through `tell_latent`. The bot is told nothing. The scaffold puts a copy of the reference in checks/bots/informed, marked TODO(informed): rewrite it, drop the marker, and keep both named in checks/ladder.json's `anchors` ({\"reference\": \"reference\", \"informed\": \"informed\"}). Freeze both before any model run. Calibrate the practice scenarios with each: `just calibrate` for the reference, then `mtx calibrate --informed --scoring-sessions --practice <family> --practice-seed <seed> --out <practice dir>` for the informed bot: it is told each practice session's latent state host-side, and the practice files, which ship in the agent's image, carry its PnL, a neutral description (the generator's states the draw in prose) and never the latent state or a roster (`mtx gates` checks every file, subdirectories too). The strength band (`mtx gates`): on the ladder's sets the informed bot beats the reference, the reference's weighted PnL is between 0.2 and 0.7 of the informed bot's (`anchors.band` overrides), so it's never `anchor_floored`, and its per-session Sharpe is at least 0.25 (`anchors.min_sharpe`)."
        }
        TaskStep::Evaluation(EvaluationStep::ScoringContract) => {
            "A scoring task's verifier grades with `--scoring headline --scoring-sessions`, so Harbor's `reward` is scoring's clamped score and no fallback score is reported, and it grades every session (no `--stop-on-disqualify`). It runs the task's informed bot on the same hidden set with `--informed /opt/mtx/anchors/<anchor>-informed` (the image builds it there from the crate the ladder's `anchors.informed` names, listed in bench/image/anchors.txt by `mtx task sync`): one more bot run per session, after the reference's. The grade fails rather than fall back to the hindsight ceiling when a session lacks the informed bot's PnL; `--loss-weight`, `--risk-weight` and `--anchor-floor` only if the task needs other settings than the grader's. The agent is told the rules (D5): instruction.md's Scoring section holds the `mtx:scoring` markers, and `mtx task sync` writes the rules between them from the grader's settings and test.sh's flags. `mtx task check` fails when they're stale. Write only what's specific to the task around them: the hidden set's size and split, the valuation."
        }
        TaskStep::Evaluation(EvaluationStep::AdversarialProbes) => {
            "The probe gate (bench/checks/probes, D7) grades bots with no skill or a known small amount (gamblers, naive holds, a martingale, levered references, an occasional breacher, honest-but-noisy bots) and fails the task if scoring pays any of them more than it should. A new task opts in: `\"probes\": {}` in checks/ladder.json, which the scaffold writes. Once the gate is in the repository, add its rungs (the scaffold copies them from the base task when it has them; otherwise follow bench/checks/probes/README.md, \"A task opts in\"). A task that can't run them says why: `\"probes\": {\"exempt\": \"why\"}`."
        }
        TaskStep::Implementation(ImplementationStep::ImageAnchors) => {
            "The verifier grades the reference itself on each hidden set, from /opt/mtx/anchors/<family> in the runtime image. `mtx task sync` lists the task's reference in bench/image/anchors.txt, which the image build reads. Rebuild with `just image`."
        }
        TaskStep::Implementation(ImplementationStep::PracticeScenarios) => {
            "Practice scenarios are drawn from the same family as the hidden ones, ship in environment/practice, and carry the reference's PnL so `mtx-practice` can report it: `mtx scenario generate --family <family> --out bench/tasks/<task>/environment/practice --prefix practice --count 6 --seed <any number>`, then `just calibrate bots/<bot> <files>`. Iterating on scored scenarios is overfitting: the hidden set is drawn inside the verifier from the batch's secret."
        }
        TaskStep::Publication(PublicationStep::AgentInstructions) => {
            "The instruction is a contract. State every rule the grader enforces (env vars, the RPC allowlist and the penalty for refused calls, the stop signal and grace period, the valuation, that the grader doesn't build the bot) and every claim truthfully (paths, tools and timings match the image). Disclose the family's distributions, not its structure: overlapping ranges, independent draws. Keep the time-budget line. The scaffold kept the base's contract sections: revise Scoring for this task. Deeper: references/review-checklist.md, references/anti-cheat.md."
        }
        TaskStep::Publication(PublicationStep::TaskReadme) => {
            "Every task README has the same sections (template: \"Task READMEs\" in bench/tasks/README.md): a facts table, The skill, The market, Scoring (only what's specific to the task), Baselines (check table, ladder, reference's numbers), Realism limits, More. Anything every task shares belongs in the dataset README."
        }
        TaskStep::Publication(PublicationStep::Registry) => {
            "Fill in the task's `[metadata.mtx]` in task.toml and run `mtx task sync`: it writes the Justfile's and CI's task lists (bench/tasks/tasks.just), the image's anchors, the dataset's task list and the README tables. `just release` pins digests and publishes."
        }
        TaskStep::Publication(PublicationStep::PackagingChecks) => {
            "`harbor lint bench/tasks/<task> --select ALL --ignore unpinned-image` checks the task's files against Harbor's rules; images are pinned at release."
        }
        TaskStep::Evaluation(EvaluationStep::AgentTrials) => {
            "Run real agents k times each under declared time limits, then `harbor analyze`. Review winning bots and transcripts for leaks and underspecified instructions. Record exact task and bot revisions, losing sessions and uncertainty across sessions and runs. A too-clean risk profile is a reason to investigate, not deployment evidence. See SKILL.md steps 7 and 8."
        }
        TaskStep::Definition(DefinitionStep::PositionAndMarketContract) => {
            "Identify the economic position, market mechanism, venue and strategy separately (specs/concepts.md). Reuse existing profiles with explicit links, or implement missing measurement and enforcement before enabling the task. Add boundary and refusal tests for every mandate rule. Parser acceptance alone is not enforcement. See skills/trading-task-design/references/task-process.md."
        }
        TaskStep::Definition(DefinitionStep::TeachingGuides) => {
            "Write or extend the position and strategy guides, explaining the market mechanism separately. Use skills/trading-task-guide/SKILL.md and specs/site/guides/README.md. Explain the edge, costs, losing cases, units and mandate with worked examples and tested labs. Link reused guides and explain coverage; a README alone is insufficient."
        }
        TaskStep::Evaluation(EvaluationStep::StrategyLadder) => {
            "Run `just harbor-checks` and `just ladder <task>` on fresh hidden sets, check the declared ordering and scoring strength band, and record the task and strategy artifact identities. Include blind baselines, control pairs and frozen exploits. See skills/trading-task-design/references/ladder-and-ceilings.md."
        }
        TaskStep::Evaluation(EvaluationStep::ExecutionParity) => {
            "Prove quote/build/send/confirm/reconcile parity on pinned program bytes and account state. Exercise failures, unavailable exits and restart recovery with synthetic traders. Reuse reviewed evidence only for compatible revisions. Fork parity does not establish mainnet deployment. See specs/reference/pumpswap-validation.md for the first PumpSwap milestone."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> TaskSpec {
        TaskSpec {
            name: "funding-squeeze-spcx".into(),
            title: "Funding squeeze".into(),
            summary: "Write a bot that trades Phoenix SPCX perps through funding spikes.".into(),
            base: Some(Base::Shocks),
            thesis: "harvests the carry and exits before funding flips against it".into(),
            wins: "sizing the carry to the loss limit".into(),
            loses: "holding the crowded side through a squeeze".into(),
            regimes: "half spike, a quarter decay, a quarter calm".into(),
            max_position: Some(70.0),
            max_drawdown_usd: Some(1000.0),
            hidden_sessions: None,
        }
    }

    #[test]
    fn atomic_scaffolding_preserves_component_execution_and_stays_unready() {
        let root = scratch_repo();
        let base = Base::Arbitrage;
        copy_dir(
            &repo_root().join("bench/tasks").join(base.task()),
            &root.join("bench/tasks").join(base.task()),
            &["bin", "target", "practice", "checks"],
        )
        .unwrap();
        let mut spec = spec();
        spec.name = "propamm-arbitrage-sol-usdc".into();
        spec.base = Some(base);
        let result = scaffold(&root, &spec);
        if cfg!(target_os = "linux") {
            result.unwrap();
        } else {
            // Canonical fingerprints are Linux-only; the scaffold files precede sync.
            assert!(result.unwrap_err().to_string().contains("on Linux"));
        }
        let task = root.join("bench/tasks").join(&spec.name);
        let metadata = read(&task.join("task.toml"));
        assert!(metadata.contains("component_anchors = true"));
        assert!(metadata.contains("generator = \"backrun-sol-usdc\""));
        let verifier = read(&task.join("tests/test.sh"));
        assert!(verifier.contains("--reference /opt/mtx/anchors/propamm-arbitrage-sol "));
        assert!(verifier.contains("--informed /opt/mtx/anchors/propamm-arbitrage-sol-informed "));
        assert!(read(&task.join("checks/bots/informed/src/lib.rs")).contains(INFORMED_TODO));
        assert!(!task.join("environment/practice/0.json").exists());
        let check = crate::gates::solution_exports_component(&root, &spec.name);
        assert_eq!(check.status, crate::gates::Status::Pass, "{}", check.detail);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_spec_says_everything_wrong_at_once() {
        let root = repo_root();
        let empty = TaskSpec::default();
        assert_eq!(empty.missing().len(), QUESTIONS.len());
        let mut bad = spec();
        bad.name = "Funding".into();
        bad.max_position = Some(-1.0);
        let problems = bad.problems(&root);
        assert_eq!(problems.len(), 2, "{problems:?}");
        let mut taken = spec();
        taken.name = "flash-crash-nvda".into();
        assert!(taken.problems(&root)[0].contains("already exists"));
        assert!(spec().problems(&root).is_empty());
    }

    /// A scratch repository holding flash-crash-nvda (without its checks)
    /// and the files the task lists are written into.
    fn scratch_repo() -> PathBuf {
        let real = repo_root();
        let root =
            std::env::temp_dir().join(format!("mtx-author-{}", uuid::Uuid::new_v4().simple()));
        copy_dir(
            &real.join("bench/tasks/flash-crash-nvda"),
            &root.join("bench/tasks/flash-crash-nvda"),
            &["bin", "target", "practice", "checks"],
        )
        .unwrap();
        std::fs::copy(real.join("Justfile"), root.join("Justfile")).unwrap();
        for file in [
            "README.md",
            "bench/tasks/README.md",
            "bench/tasks/dataset.toml",
        ] {
            std::fs::copy(real.join(file), root.join(file)).unwrap();
        }
        std::fs::create_dir_all(root.join("bench/image")).unwrap();
        root
    }

    fn state_of(steps: &[Step], id: &str) -> (&'static str, String) {
        let step = steps
            .iter()
            .find(|s| s.id.as_str() == id)
            .unwrap_or_else(|| panic!("no step {id}"));
        (step.state.as_str(), step.detail.clone())
    }

    #[test]
    fn a_scaffold_is_a_task_whose_status_points_at_the_family() {
        let root = scratch_repo();
        let out = scaffold(&root, &spec()).unwrap();
        let task = root.join("bench/tasks/funding-squeeze-spcx");
        assert!(
            read(&task.join("task.toml"))
                .contains("name = \"solana-foundation/funding-squeeze-spcx\"")
        );
        assert!(read(&task.join("task.toml")).contains("version = \"0.1.0\""));
        assert!(read(&task.join("instruction.md")).contains("## The bot contract"));
        assert!(read(&task.join("README.md")).contains("harvests the carry"));
        assert!(read(&task.join("reference/Cargo.toml")).contains("mtx-bot-funding-squeeze"));
        assert!(
            read(&root.join("bench/tasks/tasks.just"))
                .contains("funding-squeeze-spcx=bench/tasks/funding-squeeze-spcx/reference")
        );
        assert!(
            read(&root.join("bench/image/anchors.txt"))
                .contains("funding-squeeze mtx-bot-funding-squeeze mtx-funding-squeeze bench/tasks/funding-squeeze-spcx/reference")
        );
        assert!(
            read(&root.join("bench/tasks/dataset.toml"))
                .contains("solana-foundation/funding-squeeze-spcx")
        );
        let steps = out["status"].as_array().unwrap();
        let state = |id: &str| {
            steps
                .iter()
                .find(|s| {
                    s["id"] == serde_json::to_value(TaskStep::from_str(id, false).unwrap()).unwrap()
                })
                .unwrap()["state"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(state("definition.thesis-and-design"), "todo");
        assert_eq!(state("implementation.scenario-family"), "todo");
        assert_eq!(state("implementation.reference-strategy"), "done");
        assert_eq!(state("evaluation.agent-trials"), "manual");
        assert!(scaffold(&root, &spec()).is_err(), "exists");
        // A task that reuses a registered generator is done with the family
        // once task.toml names it and test.sh draws it.
        let toml = read(&task.join("task.toml"));
        std::fs::write(
            task.join("task.toml"),
            toml.replace(
                "generator = \"flash-crash-nvda\"",
                "generator = \"weekend-gap\"",
            ),
        )
        .unwrap();
        let test = read(&task.join("tests/test.sh"))
            .replace("--draw flash-crash-nvda", "--draw weekend-gap")
            .replace("TODO(family)", "note");
        std::fs::write(task.join("tests/test.sh"), test).unwrap();
        let steps = status(&root, "funding-squeeze-spcx").unwrap();
        let family = steps
            .iter()
            .find(|s| s.id == TaskStep::Implementation(ImplementationStep::ScenarioFamily))
            .unwrap();
        assert_eq!(family.state, StepState::Done, "{}", family.detail);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// What the oracle does: the scaffolded solution's sources replace the
    /// starter's, whose Cargo.toml enables no feature. The component export
    /// has to survive that, for every base.
    #[test]
    fn a_scaffolded_solution_exports_its_component_in_the_starter() {
        for (base, name) in [
            (Base::Shocks, "funding-squeeze-spcx"),
            (Base::Making, "quote-skew-spcx"),
            (Base::Arbitrage, "propamm-arbitrage-sol-usdc"),
        ] {
            let root = scratch_repo();
            let from = repo_root().join("bench/tasks").join(base.task());
            if !root.join("bench/tasks").join(base.task()).exists() {
                copy_dir(
                    &from,
                    &root.join("bench/tasks").join(base.task()),
                    &["bin", "target", "practice", "checks"],
                )
                .unwrap();
            }
            let mut spec = spec();
            spec.name = name.into();
            spec.base = Some(base);
            scaffold(&root, &spec).unwrap();
            let check = crate::gates::solution_exports_component(&root, name);
            assert_eq!(check.status, crate::gates::Status::Pass, "{}", check.detail);
            let reference = read(
                &root
                    .join("bench/tasks")
                    .join(name)
                    .join("reference/src/lib.rs"),
            );
            let solution = read(
                &root
                    .join("bench/tasks")
                    .join(name)
                    .join("solution/src/lib.rs"),
            );
            assert_eq!(
                reference, solution,
                "the solution is the reference's source"
            );
            // The reference's own manifest declares no feature the export
            // waits on: what the solution is built with is the starter's.
            let manifest = read(
                &root
                    .join("bench/tasks")
                    .join(name)
                    .join("reference/Cargo.toml"),
            );
            assert!(!manifest.contains("[features]"), "{manifest}");
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    /// The template end to end: a dummy task scaffolded, checked step by
    /// step and gated, so the scaffold can't rot.
    #[test]
    fn a_new_task_is_scaffolded_ready_for_scoring() {
        let root = scratch_repo();
        scaffold(&root, &spec()).unwrap();
        let name = "funding-squeeze-spcx";
        let task = root.join("bench/tasks").join(name);

        // scoring is its headline, and its verifier grades by scoring, every session.
        let meta = tasks::load_one(&root, name.into()).unwrap();
        assert_eq!(meta.mtx.headline, tasks::Headline::Headline);
        let test = read(&task.join("tests/test.sh"));
        assert!(
            test.contains("  --scoring headline \\\n  --scoring-sessions \\\n"),
            "{test}"
        );
        assert!(!test.contains("--stop-on-disqualify"));
        // The informed bot runs on the same hidden set, from where the image
        // builds it, which anchors.txt lists.
        assert!(
            test.contains(
                "mtx grade \\\n  --informed /opt/mtx/anchors/funding-squeeze-informed \\\n"
            ),
            "{test}"
        );
        assert_eq!(meta.informed_anchor(), "funding-squeeze-informed");
        assert!(read(&root.join("bench/image/anchors.txt")).contains(&format!(
            "funding-squeeze-informed mtx-bot-funding-squeeze-informed mtx-funding-squeeze-informed bench/tasks/{name}/checks/bots/informed"
        )));

        // The instruction states scoring's rules, as the grader's settings write
        // them, in place of the base's legacy Scoring section.
        let instruction = read(&task.join("instruction.md"));
        let settings = scoring_text::Settings::of_verifier(&test).unwrap();
        assert!(scoring_text::is_current(&instruction, &settings));
        assert!(instruction.contains("## Scoring\n\nYour bot is graded on 72 hidden scenarios"));
        assert!(instruction.contains("**Losses count 1.5 times.**"));
        assert!(
            !instruction.contains("sum of the hindsight bounds"),
            "legacy text is gone"
        );
        assert_eq!(instruction.matches("## Scoring").count(), 1);
        assert!(instruction.contains("## What's in your environment"));
        // Practice is scoring's too: the image grades it with the verifier's
        // scoring, and the instruction says so, with no legacy practice line.
        assert!(instruction.contains(PRACTICE_LINE) && instruction.contains(MTX_LINE));
        assert!(!instruction.contains("scenario generate"));

        // Guarded: the agent starts from the agent image, with an allowlist
        // for its network; the verifier keeps none.
        let dockerfile = read(&task.join("environment/Dockerfile"));
        assert!(
            dockerfile.lines().any(|l| l.starts_with("FROM ")
                && l.contains("/machine-trading:")
                && l.ends_with("-agent")),
            "{dockerfile}"
        );
        assert!(dockerfile.contains("target agent"));
        let toml = read(&task.join("task.toml"));
        let agent = toml.split("[agent]").nth(1).unwrap();
        let agent = agent.split("\n[").next().unwrap();
        assert!(agent.contains("network_mode = \"allowlist\""), "{agent}");
        assert!(agent.contains("\"index.crates.io\""));
        let hosts = agent
            .lines()
            .find(|l| l.starts_with("allowed_hosts"))
            .unwrap();
        assert!(!hosts.contains("github.com") && !hosts.contains("ghcr.io"));
        assert!(!hosts.contains("anthropic") && !hosts.contains("openai"));
        // Harbor runs task.toml's docker_image, not the Dockerfile: it is the
        // task's own image, and the verifier's, not the base's.
        let images: Vec<&str> = toml
            .lines()
            .filter_map(|l| l.strip_prefix("docker_image = "))
            .collect();
        assert_eq!(images.len(), 2, "{toml}");
        assert!(
            images.iter().any(|i| i.ends_with(&format!("-{name}\""))),
            "{images:?}"
        );
        assert!(
            images
                .iter()
                .any(|i| i.ends_with(&format!("-{name}-verifier\""))),
            "{images:?}"
        );
        assert!(
            images
                .iter()
                .all(|i| !i.contains('@') && !i.contains("flash-crash-nvda")),
            "{images:?}"
        );
        assert!(!instruction.contains("the reward needs no reference"));
        assert!(
            read(&task.join("environment/Dockerfile"))
                .contains("ENV MTX_PRACTICE_SCORING=\"--scoring headline --scoring-sessions\"")
        );
        let (practice, detail) = state_of(
            &status(&root, name).unwrap(),
            "implementation.practice-scenarios",
        );
        assert_eq!(practice, "todo");
        assert!(detail.contains("with the informed bot's"), "{detail}");
        assert!(read(&task.join("README.md")).contains("| Anchors | Scoring"));

        // Both anchors' slots, and the ladder naming them.
        let informed = task.join("checks/bots/informed");
        let cargo = read(&informed.join("Cargo.toml"));
        assert!(
            cargo.contains("name = \"mtx-bot-funding-squeeze-informed\""),
            "{cargo}"
        );
        assert!(
            cargo.contains("name = \"mtx-funding-squeeze-informed\""),
            "{cargo}"
        );
        assert!(
            cargo.contains("path = \"../../../../../../crates/kit\""),
            "{cargo}"
        );
        assert!(read(&informed.join("Justfile")).contains("--bin mtx-funding-squeeze-informed"));
        // Each process entry runs its own crate's strategy.
        assert!(
            read(&informed.join("src/main.rs")).contains("mtx_bot_funding_squeeze_informed::"),
            "{}",
            read(&informed.join("src/main.rs"))
        );
        assert!(read(&task.join("reference/src/main.rs")).contains("mtx_bot_funding_squeeze::"));
        assert_eq!(
            meta.check_bots,
            vec![format!("bench/tasks/{name}/checks/bots/informed")]
        );
        let ladder: Value = serde_json::from_str(&read(&task.join("checks/ladder.json"))).unwrap();
        assert_eq!(ladder["family"], "flash-crash-nvda");
        assert_eq!(
            ladder["anchors"],
            json!({ "reference": "reference", "informed": "informed" })
        );
        assert_eq!(ladder["probes"], json!({}));
        let names: Vec<&str> = ladder["rungs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["nop", "blind-long", "blind-short", "reference", "informed"]
        );
        // The ladder's informed rung is told what the verifier tells it.
        assert_eq!(ladder["rungs"][4]["tell_latent"], true);
        assert!(ladder["rungs"][4].get("tell_regime").is_none());
        let gate: crate::gates::SignalGate =
            serde_json::from_value(ladder["gates"].clone()).unwrap();
        assert_eq!(gate.informed, ["informed"]);

        // Everything generated is current, the scoring rules included.
        assert!(tasks::stale(&root).unwrap().is_empty());

        // Status: the informed bot is still the reference's copy.
        let steps = status(&root, name).unwrap();
        let (anchors, detail) = state_of(&steps, "implementation.informed-strategy");
        assert_eq!(anchors, "todo");
        assert!(detail.contains(INFORMED_TODO), "{detail}");
        // The base's contract still mentions legacy scores: flagged until the
        // author rewrites those lines for scoring.
        let (scoring, detail) = state_of(&steps, "evaluation.scoring-contract");
        assert_eq!(scoring, "todo");
        assert!(
            detail.contains("still describes legacy scoring"),
            "{detail}"
        );
        let rewritten: String = instruction
            .lines()
            .filter(|l| {
                let l = l.to_lowercase();
                !l.contains("hindsight bound") && !l.contains("skill")
            })
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(task.join("instruction.md"), &rewritten).unwrap();
        let steps = status(&root, name).unwrap();
        let live = crate::gates::informed_on_hidden_sets(&root, name, &test);
        assert_eq!(live.status, crate::gates::Status::Fail);
        assert!(live.detail.contains(INFORMED_TODO), "{}", live.detail);
        assert_eq!(
            state_of(&steps, "evaluation.scoring-contract").0,
            "done",
            "{}",
            state_of(&steps, "evaluation.scoring-contract").1
        );
        assert_eq!(state_of(&steps, "evaluation.adversarial-probes").0, "done");

        // Written, it is an anchor.
        let lib = informed.join("src/lib.rs");
        let source = read(&lib);
        let body = source.split_once("//!\n").unwrap().1;
        std::fs::write(&lib, body).unwrap();
        assert!(anchor_problems(&root, name).is_empty());
        let steps = status(&root, name).unwrap();
        assert_eq!(
            state_of(&steps, "implementation.informed-strategy").0,
            "done",
            "{}",
            state_of(&steps, "implementation.informed-strategy").1
        );
        // And the verifier runs it on hidden sets: the gate passes.
        let live = crate::gates::informed_on_hidden_sets(&root, name, &test);
        assert_eq!(live.status, crate::gates::Status::Pass, "{}", live.detail);
        // Without it, or from another path, or letting the bot be a process
        // (which could read files), it doesn't.
        for broken in [
            test.replace(
                "  --informed /opt/mtx/anchors/funding-squeeze-informed \\\n",
                "",
            ),
            test.replace("anchors/funding-squeeze-informed", "anchors/flash-crash"),
            test.replace("  --components-only \\\n", ""),
        ] {
            let live = crate::gates::informed_on_hidden_sets(&root, name, &broken);
            assert_eq!(live.status, crate::gates::Status::Fail, "{broken}");
        }

        // The anchors are the task's own bots, or none: a `reference` that
        // runs a blind bet, an informed bot that isn't told the regime, or a
        // verifier grading against another anchor is refused.
        let ladder_path = task.join("checks/ladder.json");
        let tamper = |edit: &dyn Fn(&mut Value)| {
            let mut l = ladder.clone();
            edit(&mut l);
            std::fs::write(&ladder_path, l.to_string()).unwrap();
            let problems = anchor_problems(&root, name);
            std::fs::write(&ladder_path, ladder.to_string()).unwrap();
            problems.join("; ")
        };
        let blind = tamper(&|l| l["anchors"]["reference"] = json!("blind-long"));
        assert!(blind.contains("not the task's reference bot"), "{blind}");
        let elsewhere =
            tamper(&|l| l["rungs"][3]["dir"] = json!("bench/tasks/flash-crash-nvda/reference"));
        assert!(
            elsewhere.contains("not the task's reference bot"),
            "{elsewhere}"
        );
        let untold = tamper(&|l| l["rungs"][4]["tell_latent"] = json!(false));
        assert!(untold.contains("isn't told"), "{untold}");
        let oracle = tamper(&|l| l["rungs"][4]["tell_regime"] = json!(true));
        assert!(oracle.contains("future"), "{oracle}");
        let tuned = tamper(&|l| l["rungs"][4]["env"] = json!({ "EDGE": "2" }));
        assert!(tuned.contains("sets `env`"), "{tuned}");
        for i in [3, 4] {
            let breaching = tamper(&|l| l["rungs"][i]["may_breach"] = json!(true));
            assert!(breaching.contains("`may_breach`"), "{breaching}");
        }
        assert!(
            test.contains("--reference /opt/mtx/anchors/funding-squeeze "),
            "{test}"
        );
        std::fs::write(
            task.join("tests/test.sh"),
            test.replace(
                "/opt/mtx/anchors/funding-squeeze ",
                "/opt/mtx/anchors/flash-crash-nvda ",
            ),
        )
        .unwrap();
        let verifier = anchor_problems(&root, name).join("; ");
        assert!(
            verifier.contains("--reference /opt/mtx/anchors/funding-squeeze"),
            "{verifier}"
        );
        std::fs::write(task.join("tests/test.sh"), &test).unwrap();
        assert!(anchor_problems(&root, name).is_empty());

        // A verifier setting changed: the rules are stale until synced.
        std::fs::write(
            task.join("tests/test.sh"),
            test.replace(
                "  --scoring-sessions \\\n",
                "  --scoring-sessions \\\n  --loss-weight 2 \\\n",
            ),
        )
        .unwrap();
        let stale = tasks::stale(&root).unwrap();
        assert_eq!(
            stale,
            [
                PathBuf::from(format!("bench/tasks/{name}/environment/Dockerfile")),
                PathBuf::from(format!("bench/tasks/{name}/instruction.md")),
                // The informed bot was rewritten above: the digest of what
                // the engine does to the anchors was played from the copy.
                PathBuf::from(format!("bench/tasks/{name}/tests/anchor.digest")),
                // The rules the grader reads changed, so the task did.
                PathBuf::from(format!("bench/tasks/{name}/tests/task.fingerprint")),
            ]
        );
        let (scoring, detail) =
            state_of(&status(&root, name).unwrap(), "evaluation.scoring-contract");
        assert_eq!(scoring, "todo");
        assert!(detail.contains("stale"), "{detail}");
        tasks::sync(&root).unwrap();
        // A sync that can't play the anchors leaves the digest pending, and
        // says so; `mtx task check` and CI refuse it.
        assert!(
            tasks::pending_digests(&root)
                .unwrap()
                .contains(&name.to_string())
        );
        assert!(read(&task.join("tests/anchor.digest")).contains("digest: pending"));
        assert!(read(&task.join("tests/task.fingerprint")).trim().len() == 64);
        assert!(read(&task.join("instruction.md")).contains("**Losses count 2 times.**"));
        assert!(read(&task.join("environment/Dockerfile")).contains(
            "ENV MTX_PRACTICE_SCORING=\"--scoring headline --loss-weight 2 --scoring-sessions\""
        ));
        assert_eq!(
            state_of(&status(&root, name).unwrap(), "evaluation.scoring-contract").0,
            "done"
        );

        // The gates: a reference in the band passes; missing metadata uses the same requirements.
        let summary: crate::gates::LadderSummary = serde_json::from_value(json!({
            "sessions": 4,
            "totals": [{ "reference": 75.0, "informed": 190.0 }],
            "pnls": [{ "reference": [40.0, -10.0, 25.0, 20.0], "informed": [90.0, 30.0, -20.0, 90.0] }],
            "rules": [], "exploits": [], "disqualified": []
        }))
        .unwrap();
        let checks = crate::gates::scoring_checks(
            &root,
            name,
            meta.mtx.headline,
            &ladder,
            Some(&summary),
            &read(&task.join("tests/test.sh")),
            false,
        );
        assert_eq!(checks[0].id, "strength-band");
        assert_eq!(
            checks[0].status,
            crate::gates::Status::Pass,
            "{}",
            checks[0].detail
        );
        assert_eq!(checks[1].id, "informed-on-hidden-sets");
        assert_eq!(
            checks[1].status,
            crate::gates::Status::Pass,
            "{}",
            checks[1].detail
        );

        // Opting out of the probe gate takes a reason.
        let mut out = ladder.clone();
        out["probes"] = json!({ "exempt": "" });
        std::fs::write(task.join("checks/ladder.json"), out.to_string()).unwrap();
        assert_eq!(probe_problems(&root, name).len(), 1);
        out["probes"] = json!({ "exempt": "no probe crate for spot yet" });
        std::fs::write(task.join("checks/ladder.json"), out.to_string()).unwrap();
        assert!(probe_problems(&root, name).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn legacy_wording_is_found_outside_the_scoring_block_only() {
        let block = scoring_text::block(&scoring_text::Settings::default());
        assert!(
            legacy_wording(&block).is_empty(),
            "the generated rules are scoring's"
        );
        let text = format!("Intro.\n\n{block}\n\nA skillful bot; `skill_x` too.\n");
        assert!(legacy_wording(&text).is_empty());
        let text =
            format!("Your `skill` is PnL over the reference's.\n{block}\nThe Hindsight Bound.\n");
        assert_eq!(legacy_wording(&text), ["`skill`", "the hindsight bound"]);
        let test = "mtx grade --scoring headline --scoring-sessions --ceiling c.json";
        let problems = scoring_problems(test, &block).join("; ");
        assert!(problems.contains("`--ceiling`"), "{problems}");
    }

    #[test]
    fn a_task_defaults_to_the_current_scoring_requirements() {
        // Omitting headline metadata cannot bypass the scoring requirements.
        let task = "funding-carry-sol";
        let root =
            std::env::temp_dir().join(format!("mtx-default-scoring-task-{}", std::process::id()));
        let from = repo_root().join("bench/tasks").join(task);
        let to = root.join("bench/tasks").join(task);
        std::fs::create_dir_all(to.join("reference")).unwrap();
        let toml = std::fs::read_to_string(from.join("task.toml")).unwrap();
        assert!(toml.contains("headline = \"headline\""));
        std::fs::write(
            to.join("task.toml"),
            toml.replace("headline = \"headline\"\n", ""),
        )
        .unwrap();
        std::fs::copy(
            from.join("reference/Cargo.toml"),
            to.join("reference/Cargo.toml"),
        )
        .unwrap();
        let steps = status(&root, task).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        for id in [
            "implementation.informed-strategy",
            "evaluation.scoring-contract",
            "evaluation.adversarial-probes",
        ] {
            assert!(steps.iter().any(|s| s.id.as_str() == id), "{id}");
        }
    }

    #[test]
    fn every_step_has_a_guide() {
        let nested: Vec<TaskStep> = DefinitionStep::value_variants()
            .iter()
            .copied()
            .map(TaskStep::Definition)
            .chain(
                ImplementationStep::value_variants()
                    .iter()
                    .copied()
                    .map(TaskStep::Implementation),
            )
            .chain(
                EvaluationStep::value_variants()
                    .iter()
                    .copied()
                    .map(TaskStep::Evaluation),
            )
            .chain(
                PublicationStep::value_variants()
                    .iter()
                    .copied()
                    .map(TaskStep::Publication),
            )
            .collect();
        assert_eq!(nested, TaskStep::value_variants());
        for &step in TaskStep::value_variants() {
            assert!(!guide_for(step).is_empty(), "{step}");
            let encoded = serde_json::to_string(&step).unwrap();
            assert!(serde_json::from_str::<Value>(&encoded).unwrap()["phase"].is_string());
            assert_eq!(serde_json::from_str::<TaskStep>(&encoded).unwrap(), step);
            assert_eq!(TaskStep::from_str(step.as_str(), false).unwrap(), step);
        }
        assert!(serde_json::from_str::<TaskStep>("\"deploy-now\"").is_err());
        assert!(serde_json::from_str::<StepState>("\"deployed\"").is_err());
    }

    #[test]
    fn a_step_cannot_belong_to_the_wrong_phase() {
        let step = TaskStep::Implementation(ImplementationStep::ReferenceStrategy);
        assert_eq!(
            serde_json::to_value(step).unwrap(),
            json!({
                "phase": "implementation", "step": "reference-strategy"
            })
        );
        for invalid in [
            json!({"phase": "publication", "step": "scenario-family"}),
            json!({"phase": "deployment", "step": "mainnet"}),
            json!({"phase": "evaluation", "step": "agent-trials", "deployed": true}),
            json!("reference"),
        ] {
            assert!(serde_json::from_value::<TaskStep>(invalid).is_err());
        }
        assert!(TaskStep::from_str("anchors", false).is_err());
        assert!(TaskStep::from_str("deployment", false).is_err());
    }

    #[test]
    fn manual_reviews_remain_after_file_work() {
        let mut steps = vec![
            Step {
                id: TaskStep::Definition(DefinitionStep::TeachingGuides),
                title: "Review the guide",
                state: StepState::Manual,
                detail: String::new(),
                next: guide_for(TaskStep::Definition(DefinitionStep::TeachingGuides)).into(),
            },
            Step::new(
                TaskStep::Implementation(ImplementationStep::ScenarioFamily),
                "Family",
                false,
                String::new(),
                "Build it".into(),
            ),
        ];
        assert_eq!(
            next(&steps).unwrap().id,
            TaskStep::Implementation(ImplementationStep::ScenarioFamily)
        );
        steps[1].state = StepState::Done;
        assert_eq!(
            next(&steps).unwrap().id,
            TaskStep::Definition(DefinitionStep::TeachingGuides)
        );
        steps[0].state = StepState::Done;
        assert!(next(&steps).is_none());
    }
}
