//! Records two commits when `mtx` is built from a git checkout:
//!
//! - `MTX_GIT_COMMIT`, the commit it is built from, which `mtx bot pack`
//!   writes into a bot's manifest.
//! - `MTX_KIT_COMMIT`, the commit `mtx bot new` pins a strategy's SDK to: the
//!   newest commit of this build's history that is on `origin/main`. A local
//!   or feature-branch commit may never reach the forge (branches are squash
//!   merged and deleted), and cargo could not fetch it.

fn main() {
    for watched in [
        "../../.git/HEAD",
        "../../.git/refs/heads",
        "../../.git/refs/remotes/origin/main",
        "../../.git/packed-refs",
    ] {
        println!("cargo:rerun-if-changed={watched}");
    }
    let Some(commit) = git(&["rev-parse", "HEAD"]) else {
        return;
    };
    // Without a fetched `origin/main` the build's own commit is the best
    // there is; `mtx bot new` says which commit it pinned.
    let kit_commit = git(&["merge-base", "HEAD", "origin/main"]).unwrap_or_else(|| commit.clone());
    println!("cargo:rustc-env=MTX_GIT_COMMIT={commit}");
    println!("cargo:rustc-env=MTX_KIT_COMMIT={kit_commit}");
}

/// A git command's trimmed output, or `None` when git is missing or fails
/// (a build from a source archive has no repository).
fn git(args: &[&str]) -> Option<String> {
    // A container build (CI's, a release's) runs as root over a checkout
    // another user owns, which git refuses as "dubious ownership" unless the
    // directory is declared safe. This build only reads the commit.
    let out = std::process::Command::new("git")
        .args(["-c", "safe.directory=*"])
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(text)
    } else {
        None
    }
}
