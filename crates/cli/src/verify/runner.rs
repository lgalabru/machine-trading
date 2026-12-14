//! Running `cargo kani`: on this machine when it's installed, else in the
//! pinned Docker image `mtx bot verify --setup` builds. Every run has a
//! deadline that kills the whole process group (or the container), since a
//! proof can run for hours and a timeout gives no answer.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::verdict::Exit;

/// The image `--setup` builds from `Dockerfile` (Kani 0.68.0 on Rust 1.97):
/// tagged with the Kani version, since a concrete-playback test replays only
/// under the Kani that wrote it.
pub const IMAGE: &str = "mtx-kani:0.68.0";
const DOCKERFILE: &str = include_str!("Dockerfile");
/// How often a running harness is polled for its exit and its deadline. A
/// harness takes minutes to hours; a second late is nothing.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// The deepest a bot directory is searched upward for the workspace's
/// `Cargo.lock`: a bot sits a few directories under its workspace.
const LOCKFILE_DEPTH_MAX: usize = 8;

/// Where `cargo kani` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Runner {
    /// `cargo kani` on this machine.
    Native,
    /// `cargo kani` in [`IMAGE`].
    Docker,
}

/// One `cargo kani` invocation: where, with which target directory.
pub struct Invocation<'a> {
    pub runner: Runner,
    /// The directory mounted into the container, at the same path, so every
    /// path (the bot's, its path dependencies') means the same inside.
    pub mount: &'a Path,
    /// The crate to run in.
    pub dir: &'a Path,
    /// A target directory of its own (native) or a named volume (Docker),
    /// so harnesses running at once never share a build.
    pub target: &'a Target,
    /// Docker's `--memory`, in GiB; `None` is no limit.
    pub memory_gib: Option<u64>,
    pub args: Vec<String>,
}

/// A target directory: a path on this machine, or a Docker volume's name.
pub enum Target {
    Directory(PathBuf),
    Volume(String),
}

impl Runner {
    /// `cargo kani` if it's installed, else Docker with the image built.
    pub fn detect() -> Result<Runner> {
        let native = Command::new("cargo")
            .args(["kani", "--version"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if native {
            return Ok(Runner::Native);
        }
        let image = Command::new("docker")
            .args(["image", "inspect", IMAGE])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if image {
            return Ok(Runner::Docker);
        }
        bail!(
            "no `cargo kani` here and no {IMAGE} image: install Kani 0.68 (`cargo install --locked kani-verifier@0.68.0 && cargo kani setup`), or build the image with `mtx bot verify --setup`"
        )
    }

    /// A target for `name` (a harness, `list` or `playback`) of `krate`.
    pub fn target(self, scratch: &Path, krate: &str, name: &str) -> Target {
        match self {
            Runner::Native => Target::Directory(scratch.join("kani-target").join(name)),
            Runner::Docker => Target::Volume(format!("mtx-verify-{krate}-{name}")),
        }
    }
}

/// `mtx bot verify --setup`: build [`IMAGE`] from the pinned Dockerfile.
pub fn setup() -> Result<String> {
    let context = std::env::temp_dir().join(format!("mtx-kani-image-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&context).with_context(|| context.display().to_string())?;
    std::fs::write(context.join("Dockerfile"), DOCKERFILE)?;
    let status = Command::new("docker")
        .args(["build", "--tag", IMAGE])
        .arg(&context)
        .status()
        .context("running `docker build` (is Docker installed and running?)");
    // A failed cleanup leaves one small file in the temp directory.
    std::fs::remove_dir_all(&context).ok();
    if !status?.success() {
        bail!("`docker build` of {IMAGE} failed");
    }
    Ok(format!(
        "built {IMAGE}: `mtx bot verify` uses it where `cargo kani` isn't installed"
    ))
}

/// The `cargo kani` command for `invocation`, ready to spawn.
fn command(invocation: &Invocation<'_>, container: &str) -> Command {
    match (invocation.runner, invocation.target) {
        (Runner::Native, Target::Directory(dir)) => {
            let mut command = Command::new("cargo");
            command
                .arg("kani")
                // An environment variable, not `--target-dir`: `cargo kani
                // playback` takes no such flag.
                .env("CARGO_TARGET_DIR", dir)
                .args(&invocation.args)
                .current_dir(invocation.dir);
            command
        }
        (Runner::Docker, Target::Volume(volume)) => {
            let mount = invocation.mount.display();
            let mut command = Command::new("docker");
            command
                .args(["run", "--rm", "--name", container])
                .arg("--volume")
                .arg(format!("{mount}:{mount}"))
                .arg("--volume")
                .arg(format!("{volume}:/kani-target"))
                .args(["--env", "CARGO_TARGET_DIR=/kani-target"])
                // One registry for every harness: each downloads nothing twice.
                .args([
                    "--volume",
                    "mtx-verify-cargo-registry:/usr/local/cargo/registry",
                ])
                .arg("--workdir")
                .arg(invocation.dir);
            if let Some(gib) = invocation.memory_gib {
                command.arg(format!("--memory={gib}g"));
            }
            command
                .args([IMAGE, "cargo", "kani"])
                .args(&invocation.args);
            command
        }
        _ => unreachable!("a native run has a directory and a Docker run a volume"),
    }
}

/// Run `invocation` with its output (stdout and stderr) in `log`, killing it
/// at `timeout`. Returns how it ended and how long it took.
pub fn run(invocation: &Invocation<'_>, log: &Path, timeout: Duration) -> Result<(Exit, Duration)> {
    assert!(!timeout.is_zero(), "a run has time to run");
    let container = format!("mtx-verify-{}", uuid::Uuid::new_v4());
    let file = std::fs::File::create(log).with_context(|| log.display().to_string())?;
    let mut command = command(invocation, &container);
    command
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file);
    // Its own process group, so a timeout kills CBMC too, not just cargo.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let started = Instant::now();
    let mut child = command
        .spawn()
        .with_context(|| format!("starting {:?}", command.get_program()))?;
    loop {
        if child.try_wait()?.is_some() {
            return Ok((Exit::Finished, started.elapsed()));
        }
        if started.elapsed() >= timeout {
            kill(invocation.runner, &mut child, &container);
            return Ok((Exit::TimedOut, started.elapsed()));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Kill a run that ran out of time: the container, or the process group.
fn kill(runner: Runner, child: &mut std::process::Child, container: &str) {
    if runner == Runner::Docker {
        // The container may be gone already; `docker run --rm` then exits.
        let _ = Command::new("docker")
            .args(["kill", container])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        // A negative pid signals the whole group `process_group(0)` made.
        let _ = Command::new("kill")
            .args(["-KILL", &format!("-{}", child.id())])
            .status();
    }
    // Already dead from the group kill on unix; elsewhere, the child only.
    let _ = child.kill();
    let _ = child.wait();
}

/// The directory a Docker run mounts, and the explanation's session runs
/// in: the deepest one holding the bot and every crate it depends on by
/// path (the kit, in a checkout).
pub fn mount_root(bot: &Path) -> Result<PathBuf> {
    assert!(bot.is_absolute(), "the bot's directory is canonical");
    let manifest = std::fs::read_to_string(bot.join("Cargo.toml"))
        .with_context(|| bot.join("Cargo.toml").display().to_string())?;
    let value: toml::Value = toml::from_str(&manifest).context("reading Cargo.toml")?;
    let mut root = bot.to_path_buf();
    for path in dependency_paths(&value) {
        let dependency = bot
            .join(&path)
            .canonicalize()
            .with_context(|| format!("the path dependency {path}"))?;
        while !dependency.starts_with(&root) {
            if !root.pop() {
                bail!("no directory holds both the bot and {path}");
            }
        }
    }
    Ok(root)
}

/// Every `path = "…"` of a dependency table in a manifest.
pub fn dependency_paths(manifest: &toml::Value) -> Vec<String> {
    let mut paths = Vec::new();
    for table in dependency_tables(manifest) {
        for spec in table.values() {
            if let Some(path) = spec.get("path").and_then(toml::Value::as_str) {
                paths.push(path.to_string());
            }
        }
    }
    paths
}

/// The `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`
/// tables, and the same under each `[target.…]`.
fn dependency_tables(manifest: &toml::Value) -> Vec<&toml::Table> {
    const KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let mut tables: Vec<&toml::Table> = KINDS
        .iter()
        .filter_map(|kind| manifest.get(kind)?.as_table())
        .collect();
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            tables.extend(KINDS.iter().filter_map(|kind| target.get(kind)?.as_table()));
        }
    }
    tables
}

/// The same, mutable, for rewriting paths in a scratch copy.
pub fn dependency_tables_mut(manifest: &mut toml::Table) -> Vec<&mut toml::Table> {
    const KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let mut tables = Vec::new();
    for (key, value) in manifest.iter_mut() {
        if KINDS.contains(&key.as_str()) {
            tables.extend(value.as_table_mut());
        } else if key == "target"
            && let Some(targets) = value.as_table_mut()
        {
            for target in targets.iter_mut().filter_map(|(_, t)| t.as_table_mut()) {
                for (kind, table) in target.iter_mut() {
                    if KINDS.contains(&kind.as_str()) {
                        tables.extend(table.as_table_mut());
                    }
                }
            }
        }
    }
    tables
}

/// The `Cargo.lock` the bot builds with: its own, or its workspace's.
pub fn lockfile(bot: &Path) -> Option<PathBuf> {
    bot.ancestors()
        .take(LOCKFILE_DEPTH_MAX)
        .map(|dir| dir.join("Cargo.lock"))
        .find(|path| path.is_file())
}

/// Harnesses to run at once when `--jobs` isn't given: one a core, and no
/// more than the memory holds at [`MEMORY_PER_HARNESS_GIB`] each, at least
/// one.
pub fn default_jobs() -> usize {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let by_memory = memory_gib().map_or(1, |gib| (gib / MEMORY_PER_HARNESS_GIB).max(1));
    cores
        .min(usize::try_from(by_memory).unwrap_or(usize::MAX))
        .max(1)
}

/// The memory a harness is budgeted when choosing `--jobs`: the first
/// strategy's band harness peaked at about 180 GB with CaDiCaL (Kani 0.68,
/// CBMC 6.11, on a 128-core 1.1 TB Linux machine), the most measured.
pub const MEMORY_PER_HARNESS_GIB: u64 = 180;

/// This machine's memory, in GiB, if it can tell.
fn memory_gib() -> Option<u64> {
    if cfg!(target_os = "macos") {
        let out = Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()?;
        let bytes: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
        return Some(bytes >> 30);
    }
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib >> 20)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_docker_run_mounts_the_root_at_its_own_path_with_a_volume_per_harness() {
        let target = Target::Volume("mtx-verify-bot-h".into());
        let invocation = Invocation {
            runner: Runner::Docker,
            mount: Path::new("/src/mtx"),
            dir: Path::new("/src/mtx/bots/b"),
            target: &target,
            memory_gib: Some(200),
            args: vec!["--harness".into(), "h".into()],
        };
        let command = command(&invocation, "mtx-verify-1");
        assert_eq!(command.get_program(), "docker");
        let args = arguments(&command).join(" ");
        assert!(args.contains("--name mtx-verify-1"), "{args}");
        assert!(args.contains("--volume /src/mtx:/src/mtx"), "{args}");
        assert!(
            args.contains("--volume mtx-verify-bot-h:/kani-target"),
            "{args}"
        );
        assert!(args.contains("CARGO_TARGET_DIR=/kani-target"), "{args}");
        assert!(args.contains("--workdir /src/mtx/bots/b"), "{args}");
        assert!(args.contains("--memory=200g"), "{args}");
        assert!(
            args.ends_with(&format!("{IMAGE} cargo kani --harness h")),
            "{args}"
        );
    }

    #[test]
    fn a_native_run_is_cargo_kani_in_the_crate_with_its_own_target() {
        let target = Target::Directory(PathBuf::from("/b/target/mtx-verify/kani-target/h"));
        let invocation = Invocation {
            runner: Runner::Native,
            mount: Path::new("/b"),
            dir: Path::new("/b"),
            target: &target,
            memory_gib: None,
            args: vec!["--harness".into(), "h".into()],
        };
        let command = command(&invocation, "unused");
        assert_eq!(command.get_program(), "cargo");
        assert_eq!(arguments(&command), ["kani", "--harness", "h"]);
        assert_eq!(command.get_current_dir(), Some(Path::new("/b")));
        let target_dir = command
            .get_envs()
            .find(|(key, _)| *key == "CARGO_TARGET_DIR")
            .and_then(|(_, value)| value);
        assert_eq!(
            target_dir,
            Some(std::ffi::OsStr::new("/b/target/mtx-verify/kani-target/h"))
        );
    }

    #[test]
    fn the_mount_holds_the_bot_and_its_path_dependencies() {
        let root = std::env::temp_dir().join(format!("mtx-verify-mount-{}", uuid::Uuid::new_v4()));
        let bot = root.join("bots/b");
        std::fs::create_dir_all(&bot).unwrap();
        std::fs::create_dir_all(root.join("crates/kit")).unwrap();
        std::fs::write(
            bot.join("Cargo.toml"),
            "[package]\nname = \"b\"\n[dependencies]\nmtx-kit = { path = \"../../crates/kit\" }\n",
        )
        .unwrap();
        let bot = bot.canonicalize().unwrap();
        assert_eq!(mount_root(&bot).unwrap(), root.canonicalize().unwrap());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
