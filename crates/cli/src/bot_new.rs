//! `mtx bot new`: make a workspace holding one strategy, check the toolchain
//! it needs, and say what to do next.
//!
//! ```text
//! my-bot/
//!   mtx.yaml              marks the workspace
//!   strategies/
//!     starter/            the strategy's crate
//! ```
//!
//! On a terminal it asks for what it wasn't given (a name) and offers to fix
//! what's missing (the `wasm32-wasip2` target). With `--yes`, or anywhere
//! that isn't a terminal, it asks nothing: it takes the defaults, prints
//! plain lines and says how to fix what's missing.
//!
//! Everything it writes is embedded in the binary: the workspace's own files
//! from `crates/cli/templates/workspace`, and each template's strategy, Justfile
//! and AGENTS.md from `bots/`, where the task images take them too. It never
//! reads a checkout, so an installed `mtx` works wherever it runs.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use dialoguer::{Confirm, Input, console::Style, theme::ColorfulTheme};

use crate::{bot, ui, workspace};

/// The compilation target a bot builds for: a WebAssembly component.
const WASM_TARGET: &str = "wasm32-wasip2";
/// The longest bot name, in bytes: a directory name, not a sentence.
const NAME_BYTES_MAX: usize = 64;
/// Downloading a target's standard library takes about a minute on a slow
/// line; ten is a stuck download.
const TARGET_INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_millis(100);
const GUIDE_URL: &str =
    "https://lgalabru.github.io/machine-trading/guides/bots/first-strategy.html";

/// What `mtx.yaml` holds for now: its presence is what marks the workspace,
/// and the strategies are found on disk, so nothing here can drift from them.
const WORKSPACE_MANIFEST: &str = include_str!("../templates/workspace/mtx.yaml");
/// A strategy's manifest, with `{{repo_url}}` and `{{kit_commit}}` to fill in.
const STRATEGY_MANIFEST: &str = include_str!("../templates/workspace/strategy/Cargo.toml");
const STRATEGY_GITIGNORE: &str = include_str!("../templates/workspace/strategy/gitignore");
/// The commit a strategy's SDK is pinned to, when this mtx was built from a
/// git checkout (see `build.rs`).
const KIT_COMMIT: Option<&str> = option_env!("MTX_KIT_COMMIT");

/// What a new strategy starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    /// Connects, watches the market and never trades (bots/starter): the
    /// default, so the plumbing works and the strategy is the author's.
    Starter,
    /// The tutorial's strategy: buys a 1% dip, sells the recovery
    /// (bots/first-strategy). `--101` on the command line.
    FirstStrategy,
}

impl Template {
    /// The template's name, and its strategy's directory under `strategies/`.
    fn name(self) -> &'static str {
        match self {
            Template::Starter => "starter",
            Template::FirstStrategy => "first-strategy",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Template::Starter => "watches the market, never trades",
            Template::FirstStrategy => "the tutorial's strategy: buys a dip, sells the recovery",
        }
    }

    fn lib(self) -> &'static str {
        match self {
            Template::Starter => include_str!("../../../bots/starter/src/lib.rs"),
            Template::FirstStrategy => include_str!("../../../bots/first-strategy/src/lib.rs"),
        }
    }
}

pub struct Options<'a> {
    pub dir: Option<&'a Path>,
    pub template: Template,
    /// Take every default, ask nothing.
    pub yes: bool,
}

/// What `new` asks the person at the terminal; tests answer for them.
pub trait Prompts {
    fn name(&mut self) -> Result<String>;
    fn install_target(&mut self) -> Result<bool>;
    fn git_init(&mut self) -> Result<bool>;
}

/// The toolchain as found on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Toolchain {
    /// `None` when there's no rustup to ask.
    pub has_wasm_target: Option<bool>,
    pub has_just: bool,
}

/// `mtx bot new`, from the command line: asks on a terminal unless `--yes`.
pub fn run(options: Options<'_>) -> Result<String> {
    let interactive = !options.yes && ui::is_interactive();
    let toolchain = probe();
    let made = if interactive {
        create(options, &mut Terminal::new(), toolchain, true)?
    } else {
        create(options, &mut NoPrompts, toolchain, false)?
    };
    if interactive {
        fetch_in_background(&made.strategy_dir);
    }
    Ok(made.next_steps)
}

/// A workspace just made: where, and what to run next.
#[derive(Debug)]
pub struct Made {
    /// Its one strategy's crate, canonical, below the workspace's root.
    pub strategy_dir: PathBuf,
    pub next_steps: String,
}

/// Make the bot and report on it. Asks `prompts` only when `interactive`.
pub fn create(
    options: Options<'_>,
    prompts: &mut dyn Prompts,
    toolchain: Toolchain,
    interactive: bool,
) -> Result<Made> {
    ui::header("mtx bot new");
    let dir = match options.dir {
        Some(dir) => dir.to_path_buf(),
        None if interactive => PathBuf::from(validate_name(&prompts.name()?)?),
        None => bail!("name the bot's directory: mtx bot new <dir> (or run it in a terminal)"),
    };
    let kit_commit = KIT_COMMIT.context(
        "this mtx wasn't built from a git checkout, so it has no SDK commit to pin a strategy to",
    )?;
    refuse_unusable(&dir)?;
    let dir = write_files(&dir, options.template, kit_commit)?;
    let strategy_dir = dir
        .join(workspace::STRATEGIES_DIR)
        .join(options.template.name());
    assert!(
        workspace::strategy_dir(&dir).is_ok_and(|found| found == strategy_dir),
        "a new workspace resolves to the strategy it was made with"
    );
    check_toolchain(toolchain, prompts, interactive)?;
    if interactive && prompts.git_init()? {
        git_init(&dir);
    }
    Ok(Made {
        next_steps: next_steps(&shown_path(&dir), &shown_path(&strategy_dir)),
        strategy_dir,
    })
}

/// A bot's name: lowercase words joined by hyphens, as cargo and a
/// directory listing both read well.
pub fn validate_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.len() > NAME_BYTES_MAX {
        bail!("a bot's name is 1 to {NAME_BYTES_MAX} characters: {name:?}");
    }
    let words_ok = name.split('-').all(|word| {
        !word.is_empty()
            && word
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    });
    if !words_ok {
        bail!(
            "a bot's name is lowercase letters and digits joined by hyphens, like my-bot: {name:?}"
        );
    }
    Ok(name.to_string())
}

/// Refuse before making anything: a directory with files in it. A strategy
/// is its own cargo workspace, so no enclosing one can claim it.
fn refuse_unusable(dir: &Path) -> Result<()> {
    if dir.exists() && dir.read_dir()?.next().is_some() {
        bail!("{} exists and isn't empty", dir.display());
    }
    Ok(())
}

/// Write the workspace, a line per file, and return its canonical directory.
fn write_files(dir: &Path, template: Template, kit_commit: &str) -> Result<PathBuf> {
    let strategy = Path::new(workspace::STRATEGIES_DIR).join(template.name());
    std::fs::create_dir_all(dir.join(&strategy).join("src"))
        .with_context(|| dir.display().to_string())?;
    let dir = dir.canonicalize()?;
    let cargo = strategy_manifest(kit_commit);
    let files: [(PathBuf, &str); 7] = [
        (PathBuf::from(workspace::MANIFEST), WORKSPACE_MANIFEST),
        (strategy.join("Cargo.toml"), &cargo),
        (strategy.join("Cargo.lock"), bot::LOCKFILE),
        (strategy.join("src/lib.rs"), template.lib()),
        (strategy.join("Justfile"), bot::STARTER_JUSTFILE),
        (strategy.join("AGENTS.md"), bot::STARTER_AGENTS),
        (strategy.join(".gitignore"), STRATEGY_GITIGNORE),
    ];
    let shown = shown_path(&dir);
    for (file, contents) in files {
        let path = dir.join(&file);
        let file = file.display();
        std::fs::write(&path, contents).with_context(|| format!("{shown}/{file}"))?;
        ui::done(format!("Created {}", ui::dim(format!("{shown}/{file}"))));
    }
    ui::note(format!(
        "from the {} template: {}",
        template.name(),
        template.about()
    ));
    ui::note(format!("the SDK is mtx-kit at commit {kit_commit}"));
    Ok(dir)
}

/// The strategy's Cargo.toml: the template with the SDK's source filled in.
fn strategy_manifest(kit_commit: &str) -> String {
    assert!(
        kit_commit.len() == 40 && kit_commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "build.rs records a full commit hash: {kit_commit:?}"
    );
    let manifest = STRATEGY_MANIFEST
        .replace("{{repo_url}}", bot::REPO_URL)
        .replace("{{kit_commit}}", kit_commit);
    assert!(
        !manifest.contains("{{"),
        "every placeholder in the strategy template is filled"
    );
    manifest
}

/// How to show `dir`: relative to where the command ran, when it's below it.
fn shown_path(dir: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| cwd.canonicalize().ok())
        .and_then(|cwd| dir.strip_prefix(cwd).ok().map(Path::to_path_buf))
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or_else(|| dir.to_path_buf())
        .display()
        .to_string()
}

/// What's on this machine: the wasm target and `just`.
fn probe() -> Toolchain {
    let installed = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success());
    Toolchain {
        has_wasm_target: installed
            .map(|output| lists_target(&String::from_utf8_lossy(&output.stdout), WASM_TARGET)),
        has_just: Command::new("just")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success()),
    }
}

/// Whether `rustup target list --installed` printed `target`: one per line.
pub fn lists_target(installed: &str, target: &str) -> bool {
    installed.lines().any(|line| line.trim() == target)
}

/// Say what the toolchain lacks, and install the target if asked to.
fn check_toolchain(
    toolchain: Toolchain,
    prompts: &mut dyn Prompts,
    interactive: bool,
) -> Result<()> {
    match toolchain.has_wasm_target {
        Some(true) => ui::done(format!("{WASM_TARGET} target installed")),
        Some(false) if interactive && prompts.install_target()? => install_target(),
        Some(false) => ui::warn(format!(
            "the {WASM_TARGET} target is missing: rustup target add {WASM_TARGET}"
        )),
        None => ui::warn(format!(
            "no rustup found: install Rust (https://rustup.rs), then rustup target add {WASM_TARGET}"
        )),
    }
    if toolchain.has_just {
        ui::done("just installed");
    } else {
        ui::warn("just is missing, and the bot builds with it: https://just.systems");
    }
    Ok(())
}

/// `rustup target add`, for at most [`TARGET_INSTALL_TIMEOUT`].
fn install_target() {
    ui::start(format!("Installing the {WASM_TARGET} target"));
    let child = Command::new("rustup")
        .args(["target", "add", WASM_TARGET])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let outcome = match child {
        Ok(child) => wait_bounded(child, TARGET_INSTALL_TIMEOUT),
        Err(error) => Err(error.to_string()),
    };
    match outcome {
        Ok(()) => ui::done(format!("{WASM_TARGET} target installed")),
        Err(error) => {
            ui::fail(format!(
                "couldn't install the {WASM_TARGET} target: {error}"
            ));
            ui::note(format!("rustup target add {WASM_TARGET}"));
        }
    }
}

/// Wait for `child` to succeed, killing it past `timeout`.
fn wait_bounded(mut child: std::process::Child, timeout: Duration) -> Result<(), String> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("it exited with {status}")),
            Ok(None) if started.elapsed() >= timeout => {
                // Already reaped or gone: nothing left to stop either way.
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("it took over {}s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// `git init` and a first commit. A failure is reported, not fatal: the
/// bot is made either way.
fn git_init(dir: &Path) {
    let steps: [&[&str]; 3] = [
        &["init", "--quiet"],
        &["add", "--all"],
        &[
            "commit",
            "--quiet",
            "--message",
            "chore: start from mtx bot new",
        ],
    ];
    for args in steps {
        let ok = Command::new("git")
            .args(args)
            .current_dir(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !ok {
            // Its own config decides signing and identity: say what to rerun.
            ui::warn(format!(
                "git {} didn't succeed, so the bot has no commit: run `git {}` in it to see why",
                args[0],
                args.join(" ")
            ));
            return;
        }
    }
    ui::done("Made a git repository, with a first commit");
}

/// Fetch the bot's dependencies while its author reads the next steps, so
/// the first build doesn't start with a download. The child outlives this
/// process, bounded by cargo's own network timeouts; nothing waits on it.
fn fetch_in_background(dir: &Path) {
    let spawned = Command::new("cargo")
        .arg("fetch")
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    // Without cargo to spawn, the first build fetches them instead.
    if spawned.is_ok() {
        ui::note("fetching its dependencies in the background");
    }
}

/// What to run next, aligned, for stdout: `shown` is the workspace, where
/// the commands run, and `shown_strategy` its strategy's crate.
pub fn next_steps(shown: &str, shown_strategy: &str) -> String {
    let rows = [
        (format!("cd {shown}"), ""),
        (
            "mtx bot run --debug".to_string(),
            "build it, and watch one session step by step",
        ),
        (
            "mtx bot practice".to_string(),
            "grade it on the practice scenarios",
        ),
        (
            "mtx studio".to_string(),
            "edit it and play it step by step in the browser",
        ),
    ];
    let width = rows
        .iter()
        .map(|(command, _)| command.len())
        .max()
        .unwrap_or(0);
    let mut text = format!("\n{}\n", ui::bold("Next steps"));
    for (command, about) in rows {
        if about.is_empty() {
            text.push_str(&format!("  {}\n", ui::accent(command)));
        } else {
            let padded = format!("{command:width$}");
            text.push_str(&format!("  {}  {}\n", ui::accent(padded), ui::dim(about)));
        }
    }
    text.push_str(&format!(
        "\n  The strategy is in {}\n  First strategy, step by step: {}",
        ui::bold(format!("{shown_strategy}/src/lib.rs")),
        ui::dim(GUIDE_URL)
    ));
    text
}

/// The xterm-256 color nearest the Machine Trading accent `#A2EF5B`:
/// `#AFFF5F`. dialoguer's `console` 0.15 has no true color.
const ACCENT_256: u8 = 155;

/// Asks at the terminal: line editing for the name, yes or no for the rest,
/// in the accent color.
struct Terminal {
    theme: ColorfulTheme,
}

impl Terminal {
    fn new() -> Self {
        let accent = Style::new().for_stderr().color256(ACCENT_256);
        Self {
            theme: ColorfulTheme {
                prompt_prefix: accent.apply_to("?".to_string()),
                success_prefix: accent.apply_to("✓".to_string()),
                values_style: accent,
                hint_style: Style::new().for_stderr().dim(),
                ..ColorfulTheme::default()
            },
        }
    }
}

impl Prompts for Terminal {
    fn name(&mut self) -> Result<String> {
        let name: String = Input::with_theme(&self.theme)
            .with_prompt("Name your bot")
            .default("my-bot".to_string())
            .validate_with(|answer: &String| {
                validate_name(answer).map(drop).map_err(|e| e.to_string())
            })
            .interact_text()?;
        validate_name(&name)
    }

    fn install_target(&mut self) -> Result<bool> {
        Ok(Confirm::with_theme(&self.theme)
            .with_prompt(format!(
                "The {WASM_TARGET} target is missing. Install it now?"
            ))
            .default(true)
            .interact()?)
    }

    fn git_init(&mut self) -> Result<bool> {
        Ok(Confirm::with_theme(&self.theme)
            .with_prompt("Make it a git repository?")
            .default(false)
            .interact()?)
    }
}

/// Asks nothing: a question here is a bug, since `create` only asks when
/// it's interactive.
struct NoPrompts;

impl Prompts for NoPrompts {
    fn name(&mut self) -> Result<String> {
        unreachable!("a non-interactive bot new never asks for a name")
    }
    fn install_target(&mut self) -> Result<bool> {
        unreachable!("a non-interactive bot new never offers an install")
    }
    fn git_init(&mut self) -> Result<bool> {
        unreachable!("a non-interactive bot new never offers git")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        std::env::temp_dir().join(format!("mtx-bot-new-{}", uuid::Uuid::new_v4()))
    }

    const READY: Toolchain = Toolchain {
        has_wasm_target: Some(true),
        has_just: true,
    };

    fn options(dir: Option<&Path>, yes: bool) -> Options<'_> {
        Options {
            dir,
            template: Template::Starter,
            yes,
        }
    }

    #[test]
    fn a_non_interactive_new_writes_a_workspace_and_the_next_steps() {
        let dir = scratch();
        let made = create(options(Some(&dir), true), &mut NoPrompts, READY, false).unwrap();
        assert!(dir.join("mtx.yaml").is_file(), "no mtx.yaml");
        let strategy = dir.join("strategies/starter");
        assert_eq!(made.strategy_dir, strategy.canonicalize().unwrap());
        for file in [
            "Cargo.toml",
            "Cargo.lock",
            "Justfile",
            "AGENTS.md",
            "src/lib.rs",
            ".gitignore",
        ] {
            assert!(strategy.join(file).is_file(), "no {file}");
        }
        let at_the_root: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(at_the_root.len(), 2, "{at_the_root:?}");
        let lib = std::fs::read_to_string(strategy.join("src/lib.rs")).unwrap();
        assert_eq!(lib, Template::Starter.lib(), "the starter by default");
        let next = made.next_steps;
        assert!(next.contains("mtx bot run --debug"), "{next}");
        assert!(next.contains("mtx bot practice"), "{next}");
        assert!(next.contains("mtx studio"), "{next}");
        assert!(next.contains("/strategies/starter/src/lib.rs"), "{next}");
        assert!(!next.contains('\x1b'), "no color off a terminal: {next:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn yes_never_prompts_even_when_the_toolchain_is_missing() {
        let dir = scratch();
        let bare = Toolchain {
            has_wasm_target: Some(false),
            has_just: false,
        };
        // NoPrompts panics on any question.
        create(options(Some(&dir), true), &mut NoPrompts, bare, false).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_tutorial_template_is_written_under_its_own_name() {
        let dir = scratch();
        let mut asked = options(Some(&dir), true);
        asked.template = Template::FirstStrategy;
        create(asked, &mut NoPrompts, READY, false).unwrap();
        let lib =
            std::fs::read_to_string(dir.join("strategies/first-strategy/src/lib.rs")).unwrap();
        assert_eq!(lib, Template::FirstStrategy.lib());
        assert!(!dir.join("strategies/starter").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn without_a_terminal_a_directory_is_required() {
        let error = create(options(None, true), &mut NoPrompts, READY, false).unwrap_err();
        assert!(error.to_string().contains("mtx bot new <dir>"), "{error}");
    }

    #[test]
    fn it_refuses_a_full_directory() {
        let dir = scratch();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("keep.txt"), "mine").unwrap();
        assert!(create(options(Some(&dir), true), &mut NoPrompts, READY, false).is_err());
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            1,
            "nothing written"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    /// The SDK comes by git at a pinned commit, never by a path on this
    /// machine, so a strategy builds wherever it's copied.
    #[test]
    fn the_kit_is_pinned_by_git_commit_never_by_path() {
        let manifest = strategy_manifest(COMMIT);
        let kit = manifest
            .lines()
            .find(|line| line.starts_with("mtx-kit"))
            .expect("a mtx-kit dependency");
        assert!(
            kit.contains(&format!(r#"git = "{}""#, bot::REPO_URL)),
            "{kit}"
        );
        assert!(kit.contains(&format!(r#"rev = "{COMMIT}""#)), "{kit}");
        assert!(
            kit.contains(r#"features = ["component", "venue"]"#),
            "{kit}"
        );
        assert!(!manifest.contains("path = \"/"), "{manifest}");
        assert!(
            manifest.contains("[workspace]"),
            "its own workspace: {manifest}"
        );
    }

    #[test]
    #[should_panic(expected = "full commit hash")]
    fn a_short_commit_is_a_bug_in_the_build_script() {
        strategy_manifest("0123abc");
    }

    #[test]
    fn a_name_is_lowercase_words_joined_by_hyphens() {
        assert_eq!(validate_name("neo").unwrap(), "neo");
        assert_eq!(validate_name(" my-bot-2 ").unwrap(), "my-bot-2");
        assert!(validate_name(&"a".repeat(NAME_BYTES_MAX)).is_ok());
        assert!(validate_name(&"a".repeat(NAME_BYTES_MAX + 1)).is_err());
        for bad in [
            "", "-neo", "neo-", "neo--bot", "Neo", "neo_bot", "neo bot", "../neo",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?} passed");
        }
    }

    #[test]
    fn the_installed_targets_are_read_one_per_line() {
        let listed = "aarch64-apple-darwin\nwasm32-wasip2\n";
        assert!(lists_target(listed, WASM_TARGET));
        assert!(!lists_target(
            "aarch64-apple-darwin\nwasm32-wasip1\n",
            WASM_TARGET
        ));
        assert!(!lists_target("", WASM_TARGET));
        assert!(lists_target("  wasm32-wasip2  \r\n", WASM_TARGET));
    }

    /// Answers like a person who takes every default and declines the rest.
    struct Answers {
        asked: Vec<&'static str>,
    }

    impl Prompts for Answers {
        fn name(&mut self) -> Result<String> {
            self.asked.push("name");
            Ok("neo".into())
        }
        fn install_target(&mut self) -> Result<bool> {
            self.asked.push("install");
            Ok(false)
        }
        fn git_init(&mut self) -> Result<bool> {
            self.asked.push("git");
            Ok(false)
        }
    }

    #[test]
    fn interactively_it_asks_only_for_what_it_lacks_and_never_for_a_template() {
        let dir = scratch();
        let mut answers = Answers { asked: vec![] };
        let missing = Toolchain {
            has_wasm_target: Some(false),
            has_just: true,
        };
        create(options(Some(&dir), false), &mut answers, missing, true).unwrap();
        assert_eq!(answers.asked, ["install", "git"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
