//! An mtx workspace: a directory with `mtx.yaml` at its root and one crate
//! per strategy under `strategies/`, as `mtx bot new` makes it.
//!
//! ```text
//! my-bot/
//!   mtx.yaml
//!   strategies/
//!     starter/
//! ```
//!
//! The commands that take a strategy's directory also take a workspace's,
//! and find the strategy in it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// The file whose presence marks a workspace's root.
pub(crate) const MANIFEST: &str = "mtx.yaml";
/// Where a workspace keeps its strategies, one crate a directory.
pub(crate) const STRATEGIES_DIR: &str = "strategies";
/// The most entries read under `strategies/`: far above any workspace kept
/// by hand, and low enough that a wrong directory is refused, not walked.
const STRATEGY_ENTRIES_MAX: usize = 256;
/// The most directories looked through, upward, for a workspace's root: far
/// deeper than any project sits, and a bound on a walk up a strange mount.
#[cfg(feature = "host")]
const ANCESTORS_MAX: usize = 64;

/// The root of the workspace `start` is in: the nearest of `start` and its
/// ancestors holding `mtx.yaml`, or `None` outside any workspace. Only
/// `mtx bot new`, a host command, looks for one.
#[cfg(feature = "host")]
pub(crate) fn root_of(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .take(ANCESTORS_MAX)
        .find(|dir| dir.join(MANIFEST).is_file())
        .map(Path::to_path_buf)
}

/// The strategy's crate that `given` means: `given` itself, unless it's a
/// workspace, in which case the one strategy it holds. A workspace holding
/// several is refused, since guessing would build and grade the wrong one.
pub(crate) fn strategy_dir(given: &Path) -> Result<PathBuf> {
    if !given.join(MANIFEST).is_file() {
        return Ok(given.to_path_buf());
    }
    let mut names = strategies(given)?;
    let shown = given.display();
    match names.len() {
        0 => bail!(
            "the workspace at {shown} has no strategy: a strategy is a crate under {STRATEGIES_DIR}/, like {STRATEGIES_DIR}/starter/Cargo.toml"
        ),
        1 => {
            let dir = given.join(STRATEGIES_DIR).join(names.remove(0));
            assert!(
                dir.join("Cargo.toml").is_file(),
                "a listed strategy is a crate"
            );
            Ok(dir)
        }
        _ => bail!(
            "the workspace at {shown} holds several strategies ({}): name the one you mean, like {}",
            names.join(", "),
            given.join(STRATEGIES_DIR).join(&names[0]).display()
        ),
    }
}

/// The names of a workspace's strategies, sorted: each directory under
/// `strategies/` that holds a Cargo.toml.
fn strategies(root: &Path) -> Result<Vec<String>> {
    let dir = root.join(STRATEGIES_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        // A workspace whose strategies/ was never made holds none.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| dir.display().to_string()),
    };
    let mut names = Vec::new();
    for (read, entry) in entries.enumerate() {
        if read >= STRATEGY_ENTRIES_MAX {
            bail!(
                "{} holds over {STRATEGY_ENTRIES_MAX} entries: that isn't a workspace's strategies",
                dir.display()
            );
        }
        let entry = entry.with_context(|| dir.display().to_string())?;
        if !entry.path().join("Cargo.toml").is_file() {
            continue;
        }
        // A name that isn't UTF-8 can't be shown or passed back: not a strategy.
        if let Ok(name) = entry.file_name().into_string() {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch workspace for the test named `test`, with these
    /// strategies, each an empty crate.
    fn workspace(test: &str, strategies: &[&str]) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("mtx-workspace-{}-{test}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(MANIFEST), "").unwrap();
        for name in strategies {
            let dir = root.join(STRATEGIES_DIR).join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("Cargo.toml"), "").unwrap();
        }
        root
    }

    #[test]
    fn a_workspace_means_its_one_strategy() {
        let root = workspace("one", &["starter"]);
        // Not a crate: a directory without a Cargo.toml isn't a strategy.
        std::fs::create_dir_all(root.join(STRATEGIES_DIR).join("notes")).unwrap();
        assert_eq!(
            strategy_dir(&root).unwrap(),
            root.join("strategies/starter")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_directory_that_is_no_workspace_means_itself() {
        let root = workspace("itself", &["starter"]);
        let strategy = root.join("strategies/starter");
        assert_eq!(strategy_dir(&strategy).unwrap(), strategy);
        let nowhere = root.join("no-such-directory");
        assert_eq!(strategy_dir(&nowhere).unwrap(), nowhere);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_workspace_without_a_strategy_is_refused() {
        for root in [workspace("none", &[]), {
            let root = workspace("none-but-a-directory", &[]);
            std::fs::create_dir_all(root.join(STRATEGIES_DIR)).unwrap();
            root
        }] {
            let error = strategy_dir(&root).unwrap_err().to_string();
            assert!(error.contains("has no strategy"), "{error}");
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    #[cfg(feature = "host")]
    fn the_root_is_the_nearest_directory_with_the_manifest() {
        let root = workspace("root", &["starter"]);
        let strategy = root.join("strategies/starter/src");
        std::fs::create_dir_all(&strategy).unwrap();
        assert_eq!(root_of(&root), Some(root.clone()));
        assert_eq!(root_of(&strategy), Some(root.clone()));
        // A workspace inside a workspace is its own.
        let inner = root.join("strategies/starter");
        std::fs::write(inner.join(MANIFEST), "").unwrap();
        assert_eq!(root_of(&strategy), Some(inner));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(root_of(Path::new("/")), None);
    }

    #[test]
    fn a_workspace_with_several_strategies_says_which_there_are() {
        let root = workspace("several", &["starter", "arb"]);
        let error = strategy_dir(&root).unwrap_err().to_string();
        assert!(error.contains("(arb, starter)"), "{error}");
        assert!(error.contains("strategies/arb"), "{error}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
