//! `mtx bot verify`: prove a strategy's step with Kani, and say what came of
//! it.
//!
//! The kit writes the harnesses (`mtx_kit::prove_step!`); this runs them,
//! each in its own process with a deadline, and reads every result into one
//! of four verdicts ([`verdict::Verdict`]): proved, a counterexample, no
//! answer, or vacuous, printed as each lands. With `--values`, and only
//! after every verdict is in, a counterexample is replayed natively for its
//! concrete values: concrete playback keeps a far larger formula than
//! verification, so it never holds a verdict up. The summary and `target/mtx-verify/report.json` are
//! deterministic; an agent's explanation, read-only and told the verdicts as
//! facts, comes after them and decides nothing. Kani never runs in CI: a
//! proof takes minutes to hours and up to hundreds of gigabytes.

mod explain;
mod init;
mod kani;
mod playback;
mod runner;
mod verdict;

use std::{
    collections::{BTreeMap, VecDeque},
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::Serialize;

pub use self::runner::setup;
use self::{
    kani::{Check, Status},
    runner::{Invocation, Runner},
    verdict::{Exit, Verdict},
};
use crate::author::Agent;

/// The longest one harness may run before it is killed, in minutes, when
/// `--timeout` isn't given. The first strategy's band harness proved in 81
/// minutes on a 128-core Linux machine, and its last-step harness failed in
/// 4: half an hour answers the quick ones and stops the rest early.
pub const TIMEOUT_MIN_DEFAULT: u64 = 30;
/// The longest `--timeout` accepted, in minutes: a day. A proof that needs
/// longer wants a smaller domain, not a longer wait.
const TIMEOUT_MIN_MAX: u64 = 24 * 60;
/// The longest extracting a counterexample's values may take, in minutes,
/// when `--values-timeout` isn't given. Concrete playback keeps a much
/// larger formula than verification: the first strategy's last-step
/// harness fails in 4 minutes on a 128-core machine and its playback rerun
/// went past 60 (one SSA conversion alone took 1,473 s). Half an hour
/// recovers the values of small steps and gives up on the rest.
pub const VALUES_TIMEOUT_MIN_DEFAULT: u64 = 30;
/// The most of a Kani log read, in bytes. CBMC's `aborting path` and
/// `Unwinding loop` lines run to tens of megabytes on a long proof; past
/// this, the verdict lines at the end would be cut, which reads as no
/// answer, never as a pass.
pub const LOG_BYTES_MAX: u64 = 512 << 20;
/// The most harnesses one run verifies: a strategy has a few; a crate with
/// more is better verified a few at a time with `--harness`.
const HARNESSES_MAX: usize = 64;
/// The most harnesses running at once, whatever `--jobs` says: each is a
/// CBMC process that can take a core and up to hundreds of gigabytes.
const JOBS_MAX: usize = 64;

/// A SAT or SMT solver CBMC can use (`cargo kani --solver`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Solver {
    Cadical,
    Kissat,
    Minisat,
    Bitwuzla,
    Cvc5,
    Z3,
}

impl Solver {
    fn flag(self) -> &'static str {
        match self {
            Solver::Cadical => "cadical",
            Solver::Kissat => "kissat",
            Solver::Minisat => "minisat",
            Solver::Bitwuzla => "bitwuzla",
            Solver::Cvc5 => "cvc5",
            Solver::Z3 => "z3",
        }
    }
}

/// `mtx bot verify`'s options.
pub struct Options<'a> {
    pub bot: &'a Path,
    /// Harnesses to run; all of the crate's when empty.
    pub harnesses: &'a [String],
    pub timeout_min: u64,
    pub jobs: Option<usize>,
    /// `None`: the harness's own `#[kani::solver]`, else CaDiCaL.
    pub solver: Option<Solver>,
    pub json: bool,
    /// The agent that explains the result; `None` with `--no-explain`.
    pub explain: Option<Agent>,
    pub memory_gib: Option<u64>,
    /// Extract each counterexample's concrete values, within this many
    /// minutes a harness; `None` leaves them out (`--values` not given).
    pub values_timeout_min: Option<u64>,
}

/// `target/mtx-verify/report.json`.
#[derive(Debug, Serialize)]
pub struct Report {
    pub bot: PathBuf,
    #[serde(rename = "crate")]
    pub krate: String,
    pub runner: Runner,
    pub solver: Option<Solver>,
    pub timeout_min: u64,
    /// `--values`' budget a harness, when values were asked for.
    pub values_timeout_min: Option<u64>,
    pub jobs: usize,
    pub harnesses: Vec<HarnessReport>,
}

/// One harness's result.
#[derive(Debug, Serialize)]
pub struct HarnessReport {
    pub name: String,
    #[serde(flatten)]
    pub verdict: Verdict,
    /// Wall time of the run, Kani's build included.
    pub time_s: f64,
    /// CBMC's own time, as Kani reports it.
    pub verification_time_s: Option<f64>,
    /// How many checks ended in each status.
    pub check_counts: BTreeMap<Status, usize>,
    /// The checks that matter to the verdict: every one that didn't pass,
    /// and the covers.
    pub checks: Vec<Check>,
    /// The harness's domain and rules, as its `prove_step!` writes them.
    pub domain: Option<String>,
    pub rules: Option<String>,
    /// Each replay's `mtx-verify:` lines (or a panic's message): the
    /// counterexample's concrete values, with `--values`.
    pub values: Vec<Vec<String>>,
    /// Why a counterexample has no values: not asked for, out of time, or
    /// the replay failed.
    pub values_error: Option<String>,
    /// Wall time of extracting the values, when they were asked for.
    pub values_time_s: Option<f64>,
    pub log: PathBuf,
}

/// `mtx bot verify --init`.
pub fn scaffold(bot: &Path) -> Result<String> {
    let bot = bot
        .canonicalize()
        .with_context(|| format!("no bot at {}", bot.display()))?;
    let done = init::init(&bot)?;
    let how = if done.is_field_by_field {
        "drawing each field of the state with kani::any()"
    } else {
        "with a stub to fill in: draw each field of the state with kani::any() (see the comment)"
    };
    Ok(format!(
        "wrote {} for {}, {how}\nthree harnesses: never_panics_and_keeps_its_band, adds_no_risk_on_the_last_step, adds_no_risk_without_drawdown_room\nrun them with `mtx bot verify --bot {}`",
        done.proofs.display(),
        done.strategy,
        bot.display()
    ))
}

/// `mtx bot verify`: run the harnesses, report, and explain.
pub fn run(options: &Options<'_>) -> Result<String> {
    let minutes = [Some(options.timeout_min), options.values_timeout_min];
    if minutes
        .into_iter()
        .flatten()
        .any(|m| m == 0 || m > TIMEOUT_MIN_MAX)
    {
        bail!("--timeout and --values-timeout are from 1 to {TIMEOUT_MIN_MAX} minutes");
    }
    let bot = options
        .bot
        .canonicalize()
        .with_context(|| format!("no bot at {}", options.bot.display()))?;
    let krate = package_name(&bot)?;
    let runner = Runner::detect()?;
    if runner == Runner::Native && options.memory_gib.is_some() {
        eprintln!("note: --memory limits Docker runs only; `cargo kani` runs here without one");
    }
    let mount = match runner {
        Runner::Native => bot.clone(),
        Runner::Docker => runner::mount_root(&bot)?,
    };
    let scratch = bot.join("target/mtx-verify");
    std::fs::create_dir_all(&scratch).with_context(|| scratch.display().to_string())?;
    let harnesses = if options.harnesses.is_empty() {
        discover(runner, &mount, &bot, &krate, &scratch)?
    } else {
        options.harnesses.to_vec()
    };
    if harnesses.is_empty() || harnesses.len() > HARNESSES_MAX {
        bail!(
            "{} has {} harnesses: mtx bot verify runs 1 to {HARNESSES_MAX} (`mtx bot verify --init` writes three)",
            krate,
            harnesses.len()
        );
    }
    let jobs = options
        .jobs
        .unwrap_or_else(runner::default_jobs)
        .clamp(1, JOBS_MAX)
        .min(harnesses.len());
    let context = Shared {
        runner,
        mount: &mount,
        bot: &bot,
        krate: &krate,
        scratch: &scratch,
        options,
    };
    eprintln!("{}", context.announce(harnesses.len(), jobs));
    // Every verdict first, each printed as it lands: values never hold one up.
    let mut results = in_parallel(&harnesses, jobs, |name| verify_one(&context, name))?;
    match options.values_timeout_min {
        Some(minutes) => extract_values(&context, &mut results, jobs, minutes)?,
        None => note_values_not_asked(&mut results),
    }
    let report = Report {
        bot: bot.clone(),
        krate,
        runner,
        solver: options.solver,
        timeout_min: options.timeout_min,
        values_timeout_min: options.values_timeout_min,
        jobs,
        harnesses: results,
    };
    finish(&report, options, &scratch)
}

/// Write the report, print it (and the explanation), and fail unless every
/// harness proved.
fn finish(report: &Report, options: &Options<'_>, scratch: &Path) -> Result<String> {
    let json = serde_json::to_string_pretty(report)?;
    let report_path = scratch.join("report.json");
    std::fs::write(&report_path, &json).with_context(|| report_path.display().to_string())?;
    let not_proved = report
        .harnesses
        .iter()
        .filter(|h| h.verdict != Verdict::Proved)
        .count();
    if options.json {
        println!("{json}");
    } else {
        println!("{}", summary(report));
        println!("report: {}", report_path.display());
    }
    if let Some(agent) = options.explain {
        println!();
        let out = scratch.join("explanation.md");
        // The verdicts stand without it: a failed explanation is a note.
        let explained = runner::mount_root(&report.bot)
            .and_then(|workspace| explain::explain(agent, report, &report.bot, &workspace, &out));
        if let Err(error) = explained {
            eprintln!("note: no explanation: {error:#}");
        }
    }
    if not_proved > 0 {
        bail!(
            "{not_proved} of {} harness{} not proved",
            report.harnesses.len(),
            if report.harnesses.len() == 1 {
                ""
            } else {
                "es"
            }
        );
    }
    Ok(format!("all {} proved", report.harnesses.len()))
}

/// What every harness's run shares.
struct Shared<'a> {
    runner: Runner,
    mount: &'a Path,
    bot: &'a Path,
    krate: &'a str,
    scratch: &'a Path,
    options: &'a Options<'a>,
}

impl Shared<'_> {
    /// The line that opens a run: what runs, how, and where its logs go.
    fn announce(&self, harnesses: usize, jobs: usize) -> String {
        format!(
            "verifying {harnesses} harness{} of {} with {}, {jobs} at a time, {} min each at most; logs in {}",
            if harnesses == 1 { "" } else { "es" },
            self.krate,
            match self.runner {
                Runner::Native => "cargo kani",
                Runner::Docker => runner::IMAGE,
            },
            self.options.timeout_min,
            self.scratch.display()
        )
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.options.timeout_min * 60)
    }

    /// `--solver`, when asked for, for every `cargo kani` run.
    fn solver_args(&self) -> Vec<String> {
        self.options
            .solver
            .map(|s| vec!["--solver".to_string(), s.flag().to_string()])
            .unwrap_or_default()
    }
}

/// Run `work` on each of `items`, `jobs` at a time; results in `items`' order.
fn in_parallel<I: Sync, T: Send>(
    items: &[I],
    jobs: usize,
    work: impl Fn(&I) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    assert!(jobs >= 1 && jobs <= items.len(), "jobs within 1..=items");
    let queue = Mutex::new(items.iter().enumerate().collect::<VecDeque<_>>());
    let results: Mutex<Vec<(usize, Result<T>)>> = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let next = queue.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
                    let Some((index, item)) = next else { break };
                    let result = work(item);
                    results
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push((index, result));
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap_or_else(|p| p.into_inner());
    assert_eq!(results.len(), items.len(), "every item ran once");
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

/// Run one harness and classify it.
fn verify_one(context: &Shared<'_>, name: &str) -> Result<HarnessReport> {
    let short = short_name(name);
    let log = context.scratch.join(format!("{short}.log"));
    let target = context.runner.target(context.scratch, context.krate, short);
    let mut args = harness_args(name);
    args.extend(context.solver_args());
    let invocation = Invocation {
        runner: context.runner,
        mount: context.mount,
        dir: context.bot,
        target: &target,
        memory_gib: context.options.memory_gib,
        args,
    };
    eprintln!("  {short}: started");
    let (exit, took) = runner::run(&invocation, &log, context.timeout())?;
    let text = playback::read_log(&log)?;
    let output = kani::parse(&text);
    let verdict = verdict::classify(exit, &output);
    eprintln!(
        "  {short}: {} in {}{}",
        verdict.label(),
        crate::ui::clock(took.as_secs()),
        landed(&verdict)
    );
    let (domain, rules) = declared(&context.bot.join("src"), short);
    Ok(HarnessReport {
        name: name.to_string(),
        verdict,
        time_s: took.as_secs_f64(),
        verification_time_s: output.verification_time_s,
        check_counts: counts(&output.checks),
        checks: output
            .checks
            .into_iter()
            .filter(|c| c.is_cover() || !matches!(c.status, Status::Success | Status::Unreachable))
            .collect(),
        domain,
        rules,
        values: Vec::new(),
        values_error: None,
        values_time_s: None,
        log,
    })
}

/// What a verdict found, for the line printed as it lands: a counterexample's
/// broken rules and panics, each where it broke.
fn landed(verdict: &Verdict) -> String {
    match verdict {
        Verdict::Counterexample { broken } => {
            let named: Vec<String> = broken
                .iter()
                .map(|b| match b.is_named {
                    true => format!("{} (at {})", b.name, b.location),
                    false => b.name.clone(),
                })
                .collect();
            format!(": {}", named.join("; "))
        }
        Verdict::Proved | Verdict::NoAnswer { .. } | Verdict::Vacuous { .. } => {
            match verdict.detail() {
                detail if detail.is_empty() => String::new(),
                detail => format!(": {detail}"),
            }
        }
    }
}

/// `--values`: each counterexample's concrete values, `jobs` at a time,
/// after every verdict is in. One that runs out of time keeps its verdict.
fn extract_values(
    context: &Shared<'_>,
    results: &mut [HarnessReport],
    jobs: usize,
    minutes: u64,
) -> Result<()> {
    let wanted: Vec<usize> = (0..results.len())
        .filter(|&i| matches!(results[i].verdict, Verdict::Counterexample { .. }))
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = wanted.iter().map(|&i| results[i].name.clone()).collect();
    let jobs = jobs.min(names.len());
    let timeout = Duration::from_secs(minutes * 60);
    let extracted = in_parallel(&names, jobs, |name| Ok(replay(context, name, timeout)))?;
    assert_eq!(
        extracted.len(),
        wanted.len(),
        "one extraction a counterexample"
    );
    for (index, (values, error, took)) in wanted.into_iter().zip(extracted) {
        results[index].values = values;
        results[index].values_error = error;
        results[index].values_time_s = Some(took.as_secs_f64());
    }
    Ok(())
}

/// Without `--values`, say how to get them.
fn note_values_not_asked(results: &mut [HarnessReport]) {
    for result in results {
        if matches!(result.verdict, Verdict::Counterexample { .. }) {
            result.values_error = Some(format!(
                "not extracted: `mtx bot verify --harness {} --values` replays it for them, which can take far longer than finding it",
                short_name(&result.name)
            ));
        }
    }
}

/// The counterexample's replays, or why there are none, and how long that
/// took: a failed replay leaves the verdict standing, without its values.
fn replay(
    context: &Shared<'_>,
    name: &str,
    timeout: Duration,
) -> (Vec<Vec<String>>, Option<String>, Duration) {
    let short = short_name(name);
    eprintln!("  {short}: extracting the counterexample's values");
    let started = std::time::Instant::now();
    let solver = context.solver_args();
    let playback = playback::Playback {
        runner: context.runner,
        mount: context.mount,
        bot: context.bot,
        krate: context.krate,
        harness: name,
        scratch: context.scratch,
        timeout,
        memory_gib: context.options.memory_gib,
        extra_args: &solver,
    };
    let (values, error) = match playback::replay(&playback) {
        Ok(replayed) if replayed.replays.is_empty() => (
            Vec::new(),
            Some("the replays printed no mtx-verify: lines".into()),
        ),
        Ok(replayed) => (replayed.replays, None),
        Err(error) => (Vec::new(), Some(format!("{error:#}"))),
    };
    let took = started.elapsed();
    match &error {
        None => eprintln!("  {short}: values in {}", crate::ui::clock(took.as_secs())),
        Some(why) => eprintln!("  {short}: no values: {why}"),
    }
    (values, error, took)
}

fn counts(checks: &[Check]) -> BTreeMap<Status, usize> {
    let mut counts = BTreeMap::new();
    for check in checks {
        *counts.entry(check.status).or_insert(0) += 1;
    }
    counts
}

/// `--harness <name>`, and `--exact` for a full path (`proofs::x`, as
/// `cargo kani list` names it): Kani's filter otherwise matches any harness
/// whose path contains the name, so `x` would run `x_too` as well.
fn harness_args(name: &str) -> Vec<String> {
    let mut args = vec!["--harness".to_string(), name.to_string()];
    if name.contains("::") {
        args.push("--exact".to_string());
    }
    args
}

/// A harness's name without its module path: `proofs::x` is `x`.
fn short_name(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

/// The summary: one line a harness, verdict, rule and time, then each
/// counterexample's values. Deterministic: the same report prints the same.
pub fn summary(report: &Report) -> String {
    let width = report
        .harnesses
        .iter()
        .map(|h| short_name(&h.name).len())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for harness in &report.harnesses {
        let line = format!(
            "{:<width$}  {:<14} {:>8}  {}",
            short_name(&harness.name),
            harness.verdict.label(),
            crate::ui::clock(harness.time_s as u64),
            harness.verdict.detail(),
        );
        // Writing to a String can't fail.
        let _ = writeln!(out, "{}", line.trim_end());
    }
    for harness in &report.harnesses {
        if !matches!(harness.verdict, Verdict::Counterexample { .. }) {
            continue;
        }
        let _ = writeln!(out, "\n{}: counterexample", short_name(&harness.name));
        for (index, lines) in harness.values.iter().enumerate() {
            let _ = writeln!(out, "  replay {}:", index + 1);
            for line in lines {
                let _ = writeln!(out, "    {line}");
            }
        }
        if let Some(error) = &harness.values_error {
            let _ = writeln!(out, "  (no concrete values: {error})");
        }
    }
    out.trim_end().to_string()
}

/// The crate's `[package] name`.
fn package_name(bot: &Path) -> Result<String> {
    let path = bot.join("Cargo.toml");
    let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let manifest: toml::Table = toml::from_str(&text).context("reading Cargo.toml")?;
    manifest
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_string)
        .with_context(|| format!("{} names no package", path.display()))
}

/// The crate's harnesses, by `cargo kani list --format json`.
fn discover(
    runner: Runner,
    mount: &Path,
    bot: &Path,
    krate: &str,
    scratch: &Path,
) -> Result<Vec<String>> {
    eprintln!("listing {krate}'s harnesses (cargo kani list builds the crate first)");
    let target = runner.target(scratch, krate, "list");
    let invocation = Invocation {
        runner,
        mount,
        dir: bot,
        target: &target,
        memory_gib: None,
        args: vec!["list".into(), "--format".into(), "json".into()],
    };
    let log = scratch.join("list.log");
    let (exit, _) = runner::run(
        &invocation,
        &log,
        Duration::from_secs(TIMEOUT_MIN_DEFAULT * 60),
    )?;
    if exit == Exit::TimedOut {
        bail!("`cargo kani list` timed out (see {})", log.display());
    }
    // Kani 0.68 writes kani-list.json where it runs; later ones in the
    // target directory's `kani/`.
    let mut places = vec![bot.join("kani-list.json")];
    if let runner::Target::Directory(dir) = &target {
        places.push(dir.join("kani/kani-list.json"));
    }
    let path = places.iter().find(|p| p.is_file()).with_context(|| {
        format!(
            "`cargo kani list` wrote no kani-list.json (see {})",
            log.display()
        )
    })?;
    let text = std::fs::read_to_string(path)?;
    if path.starts_with(bot) && !path.starts_with(scratch) {
        // It isn't the bot's: written into its directory by the listing.
        std::fs::remove_file(path).with_context(|| path.display().to_string())?;
    }
    harnesses_listed(&text)
}

/// Every standard harness in a `kani-list.json`, in file then name order.
fn harnesses_listed(text: &str) -> Result<Vec<String>> {
    let list: serde_json::Value = serde_json::from_str(text).context("reading kani-list.json")?;
    let files = list
        .get("standard-harnesses")
        .and_then(serde_json::Value::as_object)
        .context("kani-list.json has no standard-harnesses")?;
    let mut names = Vec::new();
    for harnesses in files.values() {
        let harnesses = harnesses
            .as_array()
            .context("a file's harnesses are a list")?;
        names.extend(
            harnesses
                .iter()
                .filter_map(|h| h.as_str())
                .map(str::to_string),
        );
    }
    Ok(names)
}

/// The `domain:` and `rules:` a `prove_step!` in `src` declares for
/// `harness`, as written; `None` for a harness written another way.
fn declared(src: &Path, harness: &str) -> (Option<String>, Option<String>) {
    let file = playback::harness_file(src, harness).ok().flatten();
    let text = file
        .and_then(|f| std::fs::read_to_string(f).ok())
        .unwrap_or_default();
    prove_step_arguments(&text, harness).map_or((None, None), |(d, r)| (Some(d), Some(r)))
}

fn prove_step_arguments(text: &str, harness: &str) -> Option<(String, String)> {
    let header = format!("fn {harness} for ");
    let at = text.find(&header)?;
    let rest = &text[at..];
    let end = rest.find("\n}")?;
    let body = &rest[..end];
    let domain = body.split("domain:").nth(1)?.split("rules:").next()?;
    let rules = body.split("rules:").nth(1)?;
    let clean = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_end_matches(',')
            .to_string()
    };
    Some((clean(domain), clean(rules)))
}

#[cfg(test)]
mod tests;
