//! `mtx bot new`: make a bot from a template, check the toolchain it needs,
//! and say what to do next.
//!
//! On a terminal it asks for what it wasn't given (a name, a template) and
//! offers to fix what's missing (the `wasm32-wasip2` target). With `--yes`,
//! or anywhere that isn't a terminal, it asks nothing: it takes the defaults,
//! prints plain lines and says how to fix what's missing.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use dialoguer::{Confirm, Input, Select, console::Style, theme::ColorfulTheme};

use crate::{bot, ui};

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

/// What a new bot starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Template {
    /// Connects, watches the market and never trades (bots/starter).
    Starter,
    /// The tutorial's strategy: buys a 1% dip, sells the recovery
    /// (bots/first-strategy).
    FirstStrategy,
}

impl Template {
    /// Every template, in declaration order (clap's `ValueEnum`).
    fn all() -> &'static [Template] {
        <Template as clap::ValueEnum>::value_variants()
    }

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
    pub template: Option<Template>,
    /// Depend on the kit by git at the commit this mtx was built from.
    pub git: bool,
    pub repo: Option<&'a Path>,
    /// Take every default, ask nothing.
    pub yes: bool,
}

/// What `new` asks the person at the terminal; tests answer for them.
pub trait Prompts {
    fn name(&mut self) -> Result<String>;
    fn template(&mut self) -> Result<Template>;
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
        fetch_in_background(&made.dir);
    }
    Ok(made.next_steps)
}

/// A bot just made: where, and what to run next.
#[derive(Debug)]
pub struct Made {
    pub dir: PathBuf,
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
    let template = match options.template {
        Some(template) => template,
        None if interactive => prompts.template()?,
        None => Template::Starter,
    };
    let kit = kit_dependency(options.git, options.repo)?;
    refuse_unusable(&dir, options.repo)?;
    let dir = write_files(&dir, template, &kit)?;
    let shown = shown_path(&dir);
    check_toolchain(toolchain, prompts, interactive)?;
    if interactive && prompts.git_init()? {
        git_init(&dir);
    }
    Ok(Made {
        next_steps: next_steps(&shown),
        dir,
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

/// The `mtx-kit` dependency line: by git at this build's commit, or by path
/// to the checkout.
fn kit_dependency(git: bool, given_repo: Option<&Path>) -> Result<String> {
    if git {
        let rev = bot::BUILT_COMMIT.context(
            "this mtx wasn't built from a git checkout, so it can't pin the SDK by commit: leave out --git",
        )?;
        return Ok(format!(
            r#"mtx-kit = {{ git = "{}", rev = "{rev}", {} }}"#,
            bot::REPO_URL,
            bot::KIT_FEATURES
        ));
    }
    let sdk = bot::repo(given_repo)?.join("crates/kit");
    Ok(format!(
        r#"mtx-kit = {{ path = "{}", {} }}"#,
        sdk.display(),
        bot::KIT_FEATURES
    ))
}

/// Refuse before making anything: a directory with files in it, or one
/// inside the checkout, whose workspace would claim the bot.
fn refuse_unusable(dir: &Path, given_repo: Option<&Path>) -> Result<()> {
    if dir.exists() && dir.read_dir()?.next().is_some() {
        bail!("{} exists and isn't empty", dir.display());
    }
    let absolute = std::path::absolute(dir)?;
    if let Ok(root) = bot::repo(given_repo)
        && (absolute.starts_with(&root) || absolute.starts_with(bot::BUILT_FROM))
    {
        bail!(
            "{} is inside the machine-trading checkout, whose workspace would claim it: make the bot somewhere else",
            dir.display()
        );
    }
    Ok(())
}

/// Write the bot, a line per file, and return its canonical directory.
fn write_files(dir: &Path, template: Template, kit: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir.join("src")).with_context(|| dir.display().to_string())?;
    let dir = dir.canonicalize()?;
    let cargo = cargo_toml(kit);
    let files: [(&str, &str); 6] = [
        ("Cargo.toml", &cargo),
        ("Cargo.lock", bot::LOCKFILE),
        ("src/lib.rs", template.lib()),
        ("Justfile", bot::STARTER_JUSTFILE),
        ("AGENTS.md", bot::STARTER_AGENTS),
        (".gitignore", "/target\n/bot.wasm\n"),
    ];
    let shown = shown_path(&dir);
    for (file, contents) in files {
        std::fs::write(dir.join(file), contents).with_context(|| format!("{shown}/{file}"))?;
        ui::done(format!("Created {}", ui::dim(format!("{shown}/{file}"))));
    }
    ui::note(format!(
        "from the {} template: {}",
        template.name(),
        template.about()
    ));
    Ok(dir)
}

fn cargo_toml(kit: &str) -> String {
    format!(
        r#"# A bot for the machine-trading bench. What the grader runs and allows:
# https://lgalabru.github.io/machine-trading/guides/bots/writing-a-bot.html
[package]
name = "bot"
edition = "2024"
version = "0.1.0"
publish = false

# A strategy component: `just build` builds it for wasm32-wasip2 into bot.wasm.
[lib]
crate-type = ["cdylib"]
path = "src/lib.rs"

[dependencies]
{kit}

# Its own workspace, wherever it's created.
[workspace]
"#
    )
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

/// What to run next, aligned, for stdout.
pub fn next_steps(shown: &str) -> String {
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
        ui::bold(format!("{shown}/src/lib.rs")),
        ui::dim(GUIDE_URL)
    ));
    text
}

/// The xterm-256 color nearest the Machine Trading accent `#A2EF5B`:
/// `#AFFF5F`. dialoguer's `console` 0.15 has no true color.
const ACCENT_256: u8 = 155;

/// Asks at the terminal: an arrow-key menu for the template, line editing
/// for the name, in the accent color.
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
                active_item_prefix: accent.apply_to("›".to_string()),
                active_item_style: accent.clone().bold(),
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

    fn template(&mut self) -> Result<Template> {
        let width = Template::all()
            .iter()
            .map(|t| t.name().len())
            .max()
            .unwrap_or(0);
        let items: Vec<String> = Template::all()
            .iter()
            .map(|t| format!("{:width$}  {}", t.name(), t.about()))
            .collect();
        let chosen = Select::with_theme(&self.theme)
            .with_prompt("Start from")
            .items(&items)
            .default(0)
            .interact()?;
        Ok(Template::all()[chosen])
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
    fn template(&mut self) -> Result<Template> {
        unreachable!("a non-interactive bot new never asks for a template")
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

    #[test]
    fn template_names_are_their_command_line_names() {
        for template in Template::all() {
            let value = clap::ValueEnum::to_possible_value(template).unwrap();
            assert_eq!(value.get_name(), template.name());
        }
        assert_eq!(Template::all().len(), 2);
    }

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
            template: None,
            git: false,
            repo: None,
            yes,
        }
    }

    #[test]
    fn a_non_interactive_new_writes_every_file_and_the_next_steps() {
        let dir = scratch();
        let next = create(options(Some(&dir), true), &mut NoPrompts, READY, false)
            .unwrap()
            .next_steps;
        for file in [
            "Cargo.toml",
            "Cargo.lock",
            "Justfile",
            "AGENTS.md",
            "src/lib.rs",
            ".gitignore",
        ] {
            assert!(dir.join(file).is_file(), "no {file}");
        }
        let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert_eq!(lib, Template::Starter.lib(), "the starter by default");
        assert!(next.contains("mtx bot run --debug"), "{next}");
        assert!(next.contains("mtx bot practice"), "{next}");
        assert!(next.contains("mtx studio"), "{next}");
        assert!(next.contains("/src/lib.rs"), "{next}");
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
    fn a_template_is_written_as_asked() {
        let dir = scratch();
        let mut asked = options(Some(&dir), true);
        asked.template = Some(Template::FirstStrategy);
        create(asked, &mut NoPrompts, READY, false).unwrap();
        let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert_eq!(lib, Template::FirstStrategy.lib());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn without_a_terminal_a_directory_is_required() {
        let error = create(options(None, true), &mut NoPrompts, READY, false).unwrap_err();
        assert!(error.to_string().contains("mtx bot new <dir>"), "{error}");
    }

    #[test]
    fn it_refuses_a_full_directory_and_the_checkout() {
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

        let inside = bot::repo(None).unwrap().join("bots/mtx-bot-new-test");
        assert!(create(options(Some(&inside), true), &mut NoPrompts, READY, false).is_err());
        assert!(!inside.exists(), "refused, but made {}", inside.display());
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

    /// Answers like a person who takes every default but says yes to git.
    struct Answers {
        asked: Vec<&'static str>,
    }

    impl Prompts for Answers {
        fn name(&mut self) -> Result<String> {
            self.asked.push("name");
            Ok("neo".into())
        }
        fn template(&mut self) -> Result<Template> {
            self.asked.push("template");
            Ok(Template::Starter)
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
    fn interactively_it_asks_only_for_what_it_lacks() {
        let dir = scratch();
        let mut answers = Answers { asked: vec![] };
        let mut given = options(Some(&dir), false);
        given.template = Some(Template::Starter);
        let missing = Toolchain {
            has_wasm_target: Some(false),
            has_just: true,
        };
        create(given, &mut answers, missing, true).unwrap();
        assert_eq!(answers.asked, ["install", "git"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
