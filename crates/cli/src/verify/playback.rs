//! A counterexample's concrete values: rerun the harness with
//! `--concrete-playback=print`, put the tests it prints into a scratch copy
//! of the bot crate, replay each natively (`cargo kani playback`), and keep
//! the `mtx-verify:` lines the kit's harness printed on the failing path.
//! The bot's own source is never touched.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use super::{
    kani,
    runner::{self, Invocation, Runner, Target},
};

/// How deep the scratch crate sits under the bot directory
/// (`target/mtx-verify/playback/<harness>/crate`): its relative path
/// dependencies climb this many directories back to where the bot's start.
const SCRATCH_DEPTH: usize = 5;
/// The most files a bot crate's copy holds: a strategy is a few source
/// files; past this, it is copying something it shouldn't.
const COPY_FILES_MAX: usize = 1_000;
/// The longest a panic message read from a replay is, in lines.
const PANIC_LINES_MAX: usize = 4;

/// What a replay showed: the `mtx-verify:` lines of each playback test that
/// printed any, and a panic's message for a failure that isn't one of the
/// harness's named checks.
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct Replayed {
    pub replays: Vec<Vec<String>>,
}

/// Everything one harness's playback needs.
pub struct Playback<'a> {
    pub runner: Runner,
    pub mount: &'a Path,
    pub bot: &'a Path,
    pub krate: &'a str,
    pub harness: &'a str,
    pub scratch: &'a Path,
    /// The whole extraction's budget: the rerun, the build and the replays.
    pub timeout: Duration,
    pub memory_gib: Option<u64>,
    pub extra_args: &'a [String],
}

/// Rerun `harness` for its counterexample's values, and replay them.
pub fn replay(playback: &Playback<'_>) -> Result<Replayed> {
    assert!(!playback.timeout.is_zero(), "an extraction has time to run");
    let deadline = Instant::now() + playback.timeout;
    // Directories and source go by the harness's own name; Kani by its path.
    let short = super::short_name(playback.harness);
    let dir = playback.scratch.join("playback").join(short);
    let print_log = dir.with_extension("print.log");
    std::fs::create_dir_all(&dir).with_context(|| dir.display().to_string())?;
    let target = playback
        .runner
        .target(playback.scratch, playback.krate, short);
    let mut args = super::harness_args(playback.harness);
    args.extend([
        "-Z".to_string(),
        "concrete-playback".to_string(),
        "--concrete-playback=print".to_string(),
    ]);
    args.extend(playback.extra_args.iter().cloned());
    let printed = Invocation {
        runner: playback.runner,
        mount: playback.mount,
        dir: playback.bot,
        target: &target,
        memory_gib: playback.memory_gib,
        args,
    };
    let (exit, _) = runner::run(&printed, &print_log, playback.timeout)?;
    if exit == super::verdict::Exit::TimedOut {
        return Err(out_of_time(playback.timeout));
    }
    let text = read_log(&print_log)?;
    // Concrete playback has CBMC build the failing trace, which can take
    // more memory than finding the failure: the first strategy's last-step
    // harness fails in 22 minutes on a 64 GB laptop, and its rerun for
    // values runs out of memory there. The verdict stands without them.
    if kani::parse(&text).is_out_of_memory {
        bail!(
            "the rerun for concrete values ran out of memory: building the failing trace takes more than finding it (see {})",
            print_log.display()
        );
    }
    let tests = kani::playback_tests(&text);
    if tests.is_empty() {
        bail!(
            "Kani printed no playback test (see {})",
            print_log.display()
        );
    }
    let krate = dir.join("crate");
    scratch_copy(playback.bot, &krate)?;
    insert_tests(&krate, short, &tests)?;
    let mut replayed = Replayed::default();
    let replay_target = playback
        .runner
        .target(playback.scratch, playback.krate, "playback");
    for test in &tests {
        let name = kani::playback_test_name(test).context("a playback test without a name")?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(out_of_time(playback.timeout));
        }
        let lines =
            replay_one(playback, &krate, &replay_target, name, &dir, left).map_err(|error| {
                match error.is::<OutOfTime>() {
                    true => out_of_time(playback.timeout),
                    false => error,
                }
            })?;
        if !lines.is_empty() && !replayed.replays.contains(&lines) {
            replayed.replays.push(lines);
        }
    }
    Ok(replayed)
}

/// A replay that ran past the extraction's deadline.
#[derive(Debug)]
struct OutOfTime;

impl std::fmt::Display for OutOfTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("out of time")
    }
}

impl std::error::Error for OutOfTime {}

/// What the report says when the values took longer than `--values-timeout`.
fn out_of_time(timeout: Duration) -> anyhow::Error {
    anyhow::anyhow!(
        "the values couldn't be recovered within {} min",
        timeout.as_secs() / 60
    )
}

/// Replay one test within `timeout`; its `mtx-verify:` lines, or a panic's
/// message.
fn replay_one(
    playback: &Playback<'_>,
    krate: &Path,
    target: &Target,
    name: &str,
    dir: &Path,
    timeout: Duration,
) -> Result<Vec<String>> {
    let log = dir.join(format!("{name}.log"));
    let invocation = Invocation {
        runner: playback.runner,
        mount: playback.mount,
        dir: krate,
        target,
        memory_gib: playback.memory_gib,
        args: vec![
            "playback".into(),
            "-Z".into(),
            "concrete-playback".into(),
            "--".into(),
            name.into(),
            "--nocapture".into(),
        ],
    };
    let (exit, _) = runner::run(&invocation, &log, timeout)?;
    if exit == super::verdict::Exit::TimedOut {
        return Err(OutOfTime.into());
    }
    let text = read_log(&log)?;
    let lines = kani::verify_lines(&text);
    if !lines.is_empty() {
        return Ok(lines);
    }
    Ok(panic_message(&text))
}

/// `panicked at <where>:` and the message under it, as one line.
fn panic_message(text: &str) -> Vec<String> {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if let Some(at) = line.split("panicked at ").nth(1) {
            let message: Vec<&str> = lines
                .by_ref()
                .take(PANIC_LINES_MAX)
                .take_while(|l| !l.starts_with("note:") && !l.trim().is_empty())
                .collect();
            return vec![format!(
                "panic at {} {}",
                at.trim_end_matches(':'),
                message.join(" ")
            )];
        }
    }
    Vec::new()
}

/// Read a log up to [`super::LOG_BYTES_MAX`].
pub fn read_log(path: &Path) -> Result<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).with_context(|| path.display().to_string())?;
    let mut bytes = Vec::new();
    file.take(super::LOG_BYTES_MAX)
        .read_to_end(&mut bytes)
        .with_context(|| path.display().to_string())?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Copy the bot crate (its manifest, source, everything but builds) to
/// `to`, as a workspace of its own whose path dependencies still resolve.
fn scratch_copy(bot: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        std::fs::remove_dir_all(to).with_context(|| to.display().to_string())?;
    }
    let mut copied: usize = 0;
    copy_dir(bot, to, &mut copied)?;
    let manifest_path = to.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest_path)?;
    let mut manifest: toml::Table = toml::from_str(&text).context("reading Cargo.toml")?;
    let depth = to.strip_prefix(bot).map(|p| p.components().count());
    assert_eq!(
        depth,
        Ok(SCRATCH_DEPTH),
        "the scratch crate sits where its paths climb from"
    );
    let climb = "../".repeat(SCRATCH_DEPTH);
    for table in runner::dependency_tables_mut(&mut manifest) {
        for (_, spec) in table.iter_mut() {
            if let Some(path) = spec.get_mut("path")
                && let Some(text) = path.as_str()
                && !Path::new(text).is_absolute()
            {
                *path = toml::Value::String(format!("{climb}{text}"));
            }
        }
    }
    // Its own workspace: inside the bot's, Cargo would refuse a crate the
    // workspace doesn't list.
    manifest.insert("workspace".into(), toml::Value::Table(toml::Table::new()));
    std::fs::write(&manifest_path, toml::to_string(&manifest)?)?;
    if let Some(lock) = runner::lockfile(bot) {
        std::fs::copy(&lock, to.join("Cargo.lock")).with_context(|| lock.display().to_string())?;
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path, copied: &mut usize) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| to.display().to_string())?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(
            name.to_str(),
            Some("target" | "bin" | "bot.wasm" | ".git" | "logs" | "Cargo.lock")
        ) {
            continue;
        }
        *copied += 1;
        if *copied > COPY_FILES_MAX {
            bail!("the bot crate holds more than {COPY_FILES_MAX} files to copy");
        }
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            copy_dir(&path, &to.join(&name), copied)?;
        } else {
            std::fs::copy(&path, to.join(&name)).with_context(|| path.display().to_string())?;
        }
    }
    Ok(())
}

/// Append the tests to the source file that defines the harness, so they
/// call it from its own module.
fn insert_tests(krate: &Path, harness: &str, tests: &[String]) -> Result<()> {
    let file = harness_file(&krate.join("src"), harness)?
        .with_context(|| format!("no source file in the bot defines `fn {harness}`"))?;
    let mut text = std::fs::read_to_string(&file)?;
    for test in tests {
        text.push('\n');
        text.push_str(test);
    }
    std::fs::write(&file, text).with_context(|| file.display().to_string())
}

/// The `.rs` file under `dir` with `fn <harness>(` or `fn <harness> for`.
pub fn harness_file(dir: &Path, harness: &str) -> Result<Option<PathBuf>> {
    let mut stack = vec![dir.to_path_buf()];
    let mut seen: usize = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            seen += 1;
            if seen > COPY_FILES_MAX {
                bail!("more than {COPY_FILES_MAX} files under {}", dir.display());
            }
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path)?;
                if defines(&text, harness) {
                    return Ok(Some(path));
                }
            }
        }
    }
    Ok(None)
}

fn defines(text: &str, harness: &str) -> bool {
    text.match_indices("fn ").any(|(at, _)| {
        text[at + 3..]
            .strip_prefix(harness)
            .is_some_and(|rest| rest.starts_with('(') || rest.starts_with(" for "))
    })
}
