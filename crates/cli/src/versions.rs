//! Which version produced a score, and the gate that keeps versions apart.
//!
//! Each trial's report carries the task's fingerprint and the scoring
//! spec's hash (`mtx_grader::versions`). `mtx bench publish`, `review`,
//! `compare` and `rescore` read them as [`Stamp`]s and refuse to aggregate
//! or compare trials of one task whose stamps differ (see [`enforce`]),
//! unless `--allow-version-mismatch` is given; the output then shows the
//! mismatch. The task fingerprint itself is [`fingerprint`].
//!
//! The agent's `mtx` (built without `host`) has only what `mtx grade`
//! needs: where the verifier's fingerprint is, and which one a grade
//! records.

#[cfg(feature = "host")]
use std::collections::BTreeMap;
use std::path::Path;
#[cfg(feature = "generate")]
use std::path::PathBuf;

#[cfg(feature = "generate")]
use anyhow::Context;
#[cfg(feature = "host")]
use anyhow::{Result, bail};
#[cfg(feature = "generate")]
use mtx_grader::versions::{GRADER_VERSION, hash_parts};
#[cfg(feature = "host")]
use serde_json::{Value, json};

/// The starter every task's model begins from: the image copies it to
/// `/app/bot` and the SDK, so its code and notes are part of every task.
#[cfg(feature = "generate")]
pub const STARTER_DIR: &str = "bots/starter";

/// The image's definition outside any task's folder: what it installs, the
/// SDK's workspace, and the helpers a model runs.
#[cfg(feature = "generate")]
pub const IMAGE_FILES: [&str; 4] = [
    "bench/image/Dockerfile",
    "bench/image/sdk-workspace.toml",
    "bench/image/mtx-practice",
    "bench/image/time-left",
];

/// Where the verifier finds its task's fingerprint, written there by
/// `mtx task sync` (from `bench/tasks/<task>/tests/task.fingerprint`).
pub const VERIFIER_FINGERPRINT: &str = "/tests/task.fingerprint";
/// The file `mtx task sync` writes, under a task's folder.
#[cfg(feature = "generate")]
pub const FINGERPRINT_FILE: &str = "tests/task.fingerprint";
/// What a missing stamp reads as.
#[cfg(feature = "host")]
pub const UNVERSIONED: &str = "unversioned";

/// The fingerprint a grade records: the one given, else the file the
/// verifier ships (blank counts as none).
pub fn recorded_fingerprint(given: Option<String>, file: &Path) -> Option<String> {
    given
        .or_else(|| std::fs::read_to_string(file).ok())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

#[cfg(feature = "generate")]
/// The seed and size of the scenario draw whose bytes stand for the task's
/// scenario family and its parameters. Public, never a hidden set's.
const FAMILY_SEED: u64 = 0x7461_736b_6670;
#[cfg(feature = "generate")]
/// The size of the draw when a verifier names none: the hidden sets' own.
const FAMILY_COUNT: usize = 72;

#[cfg(feature = "generate")]
/// The hidden draw's size, from the verifier's `--count`.
fn draw_count(script: &str) -> usize {
    let mut words = script.split_whitespace();
    while let Some(word) = words.next() {
        if word == "--count"
            && let Some(n) = words.next().and_then(|n| n.parse().ok())
            && n > 0
        {
            return n;
        }
    }
    FAMILY_COUNT
}

#[cfg(feature = "generate")]
/// Keys of `task.toml` that only describe the task (or point at a build of
/// it): they don't change what it measures.
const COSMETIC_KEYS: &[&str] = &[
    "version",
    "description",
    "keywords",
    "authors",
    "emoji",
    "market",
    "summary",
    "skill",
    "leak_needles",
    "docker_image",
    "build_timeout_sec",
];

#[cfg(feature = "generate")]
/// A task's fingerprint: a hash over everything that changes what it
/// measures. `read` gives a file of the task's folder (`root`-relative, or
/// None), so a caller can overlay files not yet written (see `tasks::render`).
///
/// In: `task.toml` without its cosmetic keys (version, description,
/// authors, README table texts, image digests); `instruction.md` (the
/// mandate and the scoring rules); `tests/test.sh` (the grader's flags);
/// `environment/Dockerfile` without digests; `environment/practice/`; the
/// anchors, `reference/` and `checks/bots/informed/` (sources, not build
/// output); the scenario family and its parameters, as the bytes of a fixed
/// public draw of its generator, as large as the verifier's, and the
/// generator's parameters; every file of the snapshot; the grader's version
/// and `tests/anchor.digest` (its fields, not its comments), which says what the engine does to the
/// anchors (see [`crate::anchors`]); and what the image gives every task's
/// model: the starter it begins from, its notes included ([`STARTER_DIR`]),
/// and the image's definition ([`IMAGE_FILES`]) without digests. The files
/// are the ones git tracks (see [`tracked_files`]). Out: READMEs,
/// DESIGN.md, the checks' ladder and other bots, the verifier's Dockerfile,
/// and the engine's and the SDK's source: an edit to it moves a fingerprint
/// only if it changes how the anchors play.
pub fn fingerprint(
    root: &Path,
    task: &str,
    read: &dyn Fn(&Path) -> Option<Vec<u8>>,
) -> Result<String> {
    let folder = PathBuf::from("bench/tasks").join(task);
    let get = |rel: &str| read(&folder.join(rel));
    let toml_text = get("task.toml").with_context(|| format!("{task}: no task.toml"))?;
    let mut toml: toml::Value = toml::from_str(&String::from_utf8_lossy(&toml_text))
        .with_context(|| format!("{task}/task.toml"))?;
    strip(&mut toml);
    let generator = toml["metadata"]["mtx"]["generator"]
        .as_str()
        .with_context(|| format!("{task}: no [metadata.mtx] generator"))?
        .to_string();
    let snapshot = toml["metadata"]["snapshot"].as_str().map(str::to_string);

    let mut parts: Vec<(String, Vec<u8>)> = vec![
        ("grader".into(), GRADER_VERSION.to_string().into_bytes()),
        ("task.toml".into(), serde_json::to_vec(&toml)?),
    ];
    for rel in ["instruction.md", "tests/test.sh"] {
        parts.push((rel.into(), get(rel).unwrap_or_default()));
    }
    // A digest changes with every rebuild of an image, not with the task.
    let dockerfile = String::from_utf8_lossy(&get("environment/Dockerfile").unwrap_or_default())
        .lines()
        .map(|l| l.split("@sha256:").next().unwrap_or(l).to_string())
        .collect::<Vec<_>>()
        .join("\n");
    parts.push(("environment/Dockerfile".into(), dockerfile.into_bytes()));
    for dir in ["environment/practice", "reference", "checks/bots/informed"] {
        for rel in tracked_files(root, &folder.join(dir), &["target", "bin", "node_modules"]) {
            let bytes = read(&rel).unwrap_or_default();
            parts.push((rel.display().to_string(), bytes));
        }
    }
    if let Some(snapshot) = snapshot {
        let dir = PathBuf::from("snapshots").join(&snapshot);
        for rel in tracked_files(root, &dir, &[]) {
            let bytes = read(&rel).unwrap_or_default();
            parts.push((rel.display().to_string(), bytes));
        }
    }
    // What the image gives every task's model besides the task's folder:
    // the starter it begins from, with its notes, and the image's own
    // definition. Image digests are left out, as above.
    for rel in tracked_files(
        root,
        Path::new(STARTER_DIR),
        &["target", "bin", "node_modules"],
    ) {
        let bytes = read(&rel).unwrap_or_default();
        parts.push((rel.display().to_string(), bytes));
    }
    for file in IMAGE_FILES {
        let text = String::from_utf8_lossy(&read(Path::new(file)).unwrap_or_default())
            .lines()
            .map(|l| l.split("@sha256:").next().unwrap_or(l).to_string())
            .collect::<Vec<_>>()
            .join("\n");
        parts.push((file.to_string(), text.into_bytes()));
    }
    // The digest's fields, not the file's bytes: its header and comments can
    // be reworded without moving a fingerprint. A file that doesn't parse
    // counts as its bytes, so changing it still does.
    let digest_file = get(crate::anchors::DIGEST_FILE).unwrap_or_default();
    let digest_part = match crate::anchors::Digest::parse(&String::from_utf8_lossy(&digest_file)) {
        Some(d) => format!("{}\n{}\n{}", d.informed, d.inputs, d.digest).into_bytes(),
        None => digest_file,
    };
    parts.push((crate::anchors::DIGEST_FILE.into(), digest_part));
    let family = mtx_grader::generators::generator(&generator)
        .with_context(|| format!("{task}: no generator {generator}"))?;
    let script = String::from_utf8_lossy(&get("tests/test.sh").unwrap_or_default()).to_string();
    let drawn = (family.hidden)(draw_count(&script), FAMILY_SEED, false)
        .with_context(|| format!("{task}: drawing {generator}"))?;
    parts.push((
        format!("family {generator}"),
        serde_json::to_vec(&json!([drawn.scenarios, drawn.annotations]))?,
    ));
    parts.push((
        format!("family {generator} parameters"),
        (family.params)().into_bytes(),
    ));
    Ok(hash_parts(
        parts.iter().map(|(l, b)| (l.as_str(), b.as_slice())),
    ))
}

#[cfg(feature = "generate")]
/// Drop the cosmetic keys from a parsed `task.toml`, at any depth.
fn strip(value: &mut toml::Value) {
    match value {
        toml::Value::Table(table) => {
            table.retain(|k, _| !COSMETIC_KEYS.contains(&k));
            table.iter_mut().for_each(|(_, v)| strip(v));
        }
        toml::Value::Array(items) => items.iter_mut().for_each(strip),
        _ => {}
    }
}

#[cfg(feature = "generate")]
/// The files under `dir` (relative to `root`), sorted: those git tracks or
/// that aren't added yet (`--cached --others --exclude-standard`), without
/// any directory named in `skip` (build output). Ignored files (a
/// snapshot's 175 MB `surfnet.json`) never count, and a new task's files
/// count before they are `git add`ed, so the fingerprint doesn't depend on
/// that. A root that isn't a git checkout of its own (a scratch copy) reads
/// the disk instead.
pub(crate) fn tracked_files(root: &Path, dir: &Path, skip: &[&str]) -> Vec<PathBuf> {
    let mut out = match git_files(root, dir) {
        Some(files) => files,
        None => disk_files(root, dir),
    };
    out.retain(|rel| {
        let name = rel.file_name().map(|n| n.to_string_lossy().to_string());
        !matches!(name.as_deref(), Some("bot.wasm" | ".DS_Store"))
            && !rel
                .components()
                .any(|c| skip.contains(&c.as_os_str().to_string_lossy().as_ref()))
    });
    out.sort();
    out.dedup();
    out
}

#[cfg(feature = "generate")]
/// What git lists under `dir`, if `root` is the top of a git checkout.
fn git_files(root: &Path, dir: &Path) -> Option<Vec<PathBuf>> {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
    };
    let top = git(&["rev-parse", "--show-toplevel"])?;
    let top = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
    if top.canonicalize().ok()? != root.canonicalize().ok()? {
        return None;
    }
    let listed = git(&[
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
        &dir.to_string_lossy(),
    ])?;
    Some(
        listed
            .stdout
            .split(|b| *b == 0)
            .filter(|f| !f.is_empty())
            .map(|f| PathBuf::from(String::from_utf8_lossy(f).to_string()))
            .collect(),
    )
}

#[cfg(feature = "generate")]
fn disk_files(root: &Path, dir: &Path) -> Vec<PathBuf> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
            return;
        };
        for entry in entries.flatten() {
            let rel = dir.join(entry.file_name());
            if entry.path().is_dir() {
                walk(root, &rel, out);
            } else {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, dir, &mut out);
    out
}

/// What a trial says about its versions.
#[cfg(feature = "host")]
#[derive(Debug, Clone, PartialEq)]
pub struct Stamp {
    pub trial: String,
    /// The task's short name.
    pub task: String,
    pub fingerprint: Option<String>,
    pub scoring: Option<String>,
}

#[cfg(feature = "host")]
impl Stamp {
    /// From a grade's report (`versions` in it).
    pub fn of_report(trial: &str, task: &str, report: &Value) -> Self {
        let get = |k: &str| report["versions"][k].as_str().map(str::to_string);
        Self {
            trial: trial.to_string(),
            task: task.to_string(),
            fingerprint: get("task_fingerprint"),
            scoring: get("scoring_hash"),
        }
    }
}

/// Trials of one task whose stamps disagree on one field.
#[cfg(feature = "host")]
#[derive(Debug, Clone, PartialEq)]
pub struct Mismatch {
    pub task: String,
    /// `task fingerprint` or `scoring spec`.
    pub field: &'static str,
    /// Each value (or `unversioned`) and the trials that carry it.
    pub groups: BTreeMap<String, Vec<String>>,
}

/// The mismatches among `stamps`, per task and field. Trials of different
/// tasks are never compared with each other.
#[cfg(feature = "host")]
pub fn mismatches(stamps: &[Stamp]) -> Vec<Mismatch> {
    let mut out = Vec::new();
    let mut tasks: Vec<&str> = stamps.iter().map(|s| s.task.as_str()).collect();
    tasks.sort();
    tasks.dedup();
    for task in tasks {
        for (field, pick) in [
            (
                "task fingerprint",
                (|s: &Stamp| s.fingerprint.clone()) as fn(&Stamp) -> _,
            ),
            ("scoring spec", |s: &Stamp| s.scoring.clone()),
        ] {
            let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for s in stamps.iter().filter(|s| s.task == task) {
                groups
                    .entry(pick(s).unwrap_or_else(|| UNVERSIONED.to_string()))
                    .or_default()
                    .push(s.trial.clone());
            }
            if groups.len() > 1 {
                out.push(Mismatch {
                    task: task.to_string(),
                    field,
                    groups,
                });
            }
        }
    }
    out
}

/// The trials with no fingerprint or no spec hash: written before versions,
/// or graded without them.
#[cfg(feature = "host")]
pub fn unversioned(stamps: &[Stamp]) -> Vec<String> {
    stamps
        .iter()
        .filter(|s| s.fingerprint.is_none() || s.scoring.is_none())
        .map(|s| s.trial.clone())
        .collect()
}

#[cfg(feature = "host")]
fn short(value: &str) -> &str {
    value.get(..12).unwrap_or(value)
}

/// The mismatches as lines for a person.
#[cfg(feature = "host")]
pub fn describe(mismatches: &[Mismatch]) -> String {
    mismatches
        .iter()
        .map(|m| {
            let groups = m
                .groups
                .iter()
                .map(|(value, trials)| {
                    format!(
                        "{} ({} trial{})",
                        short(value),
                        trials.len(),
                        plural(trials.len())
                    )
                })
                .collect::<Vec<_>>()
                .join(" vs ");
            format!("{}: {} differs: {groups}", m.task, m.field)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(feature = "host")]
fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

#[cfg(feature = "host")]
pub fn to_json(mismatches: &[Mismatch]) -> Value {
    Value::Array(
        mismatches
            .iter()
            .map(|m| json!({ "task": m.task, "field": m.field, "groups": m.groups }))
            .collect(),
    )
}

/// The gate: with mismatches, fail naming them and the flag, or (with
/// `allow`) say so on stderr and go on.
#[cfg(feature = "host")]
pub fn enforce(what: &str, mismatches: &[Mismatch], allow: bool) -> Result<()> {
    if mismatches.is_empty() {
        return Ok(());
    }
    if allow {
        eprintln!(
            "warning: {what} mixes versions (--allow-version-mismatch):\n{}",
            describe(mismatches)
        );
        return Ok(());
    }
    bail!(
        "{what} mixes versions; their scores aren't on one scale:\n{}\npass --allow-version-mismatch to go on anyway",
        describe(mismatches)
    )
}

/// The versions each task's trials carry, for a release's `release.json`:
/// the value when all agree, else `mixed`.
#[cfg(feature = "host")]
pub fn by_task(stamps: &[Stamp]) -> Value {
    let mut out = serde_json::Map::new();
    let mut tasks: Vec<&str> = stamps.iter().map(|s| s.task.as_str()).collect();
    tasks.sort();
    tasks.dedup();
    for task in tasks {
        let one = |pick: fn(&Stamp) -> &Option<String>| {
            let mut values: Vec<Option<&String>> = stamps
                .iter()
                .filter(|s| s.task == task)
                .map(|s| pick(s).as_ref())
                .collect();
            values.sort();
            values.dedup();
            match values.as_slice() {
                [Some(v)] => json!(v),
                [None] => Value::Null,
                _ => json!("mixed"),
            }
        };
        out.insert(
            task.to_string(),
            json!({
                "task_fingerprint": one(|s| &s.fingerprint),
                "scoring_hash": one(|s| &s.scoring),
            }),
        );
    }
    Value::Object(out)
}

// The stamps and the gate are host-side, and so are these tests' tools (a
// results root, uuid): the agent's mtx only records a fingerprint.
#[cfg(all(test, feature = "host"))]
pub(crate) mod tests {
    use super::*;

    fn stamp(trial: &str, task: &str, fp: Option<&str>, sc: Option<&str>) -> Stamp {
        Stamp {
            trial: trial.into(),
            task: task.into(),
            fingerprint: fp.map(Into::into),
            scoring: sc.map(Into::into),
        }
    }

    #[test]
    fn the_same_versions_are_no_mismatch_and_other_tasks_are_never_compared() {
        let stamps = [
            stamp("a", "t1", Some("f1"), Some("s")),
            stamp("b", "t1", Some("f1"), Some("s")),
            stamp("c", "t2", Some("f2"), Some("s2")),
        ];
        assert!(mismatches(&stamps).is_empty());
        assert!(enforce("x", &mismatches(&stamps), false).is_ok());
    }

    #[test]
    fn a_different_fingerprint_or_spec_hash_is_refused_unless_allowed() {
        let stamps = [
            stamp("a", "t1", Some("f1"), Some("s1")),
            stamp("b", "t1", Some("f2"), Some("s2")),
            stamp("c", "t1", None, Some("s2")),
        ];
        let found = mismatches(&stamps);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].field, "task fingerprint");
        assert_eq!(found[0].groups.len(), 3);
        assert_eq!(found[1].field, "scoring spec");
        let error = enforce("this batch", &found, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("t1: task fingerprint differs"), "{error}");
        assert!(error.contains("--allow-version-mismatch"), "{error}");
        assert!(enforce("this batch", &found, true).is_ok());
        assert_eq!(to_json(&found)[0]["groups"]["f1"][0], "a");
    }

    #[test]
    fn trials_without_versions_agree_with_each_other_but_not_with_stamped_ones() {
        let old = [stamp("a", "t", None, None), stamp("b", "t", None, None)];
        assert!(mismatches(&old).is_empty());
        assert_eq!(unversioned(&old), ["a", "b"]);
        let mixed = [
            stamp("a", "t", None, None),
            stamp("b", "t", Some("f"), Some("s")),
        ];
        assert_eq!(mismatches(&mixed).len(), 2);
        assert_eq!(unversioned(&mixed), ["a"]);
    }

    #[test]
    fn a_grade_records_the_given_fingerprint_else_the_verifiers_file() {
        let file = std::env::temp_dir().join(format!("mtx-fp-{}", uuid::Uuid::new_v4().simple()));
        assert_eq!(recorded_fingerprint(None, &file), None);
        std::fs::write(&file, "abc\n").unwrap();
        assert_eq!(recorded_fingerprint(None, &file).as_deref(), Some("abc"));
        assert_eq!(
            recorded_fingerprint(Some("x".into()), &file).as_deref(),
            Some("x")
        );
        std::fs::write(&file, "\n").unwrap();
        assert_eq!(recorded_fingerprint(None, &file), None);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_stamp_reads_a_reports_versions_and_a_release_summarises_them() {
        let report = json!({"versions": {"task_fingerprint": "ff", "scoring_hash": "ss"}});
        let s = Stamp::of_report("t", "task", &report);
        assert_eq!(
            (s.fingerprint.as_deref(), s.scoring.as_deref()),
            (Some("ff"), Some("ss"))
        );
        assert_eq!(Stamp::of_report("t", "task", &json!({})).fingerprint, None);
        let v = by_task(&[s.clone(), stamp("u", "task", Some("gg"), Some("ss"))]);
        assert_eq!(v["task"]["task_fingerprint"], "mixed");
        assert_eq!(v["task"]["scoring_hash"], "ss");
    }

    /// The fingerprint itself is only built with `generate`.
    #[cfg(feature = "generate")]
    mod fingerprints {
        use std::path::PathBuf;

        use super::super::*;

        fn disk(root: &Path) -> impl Fn(&Path) -> Option<Vec<u8>> + '_ {
            move |p| std::fs::read(root.join(p)).ok()
        }

        /// A copy of one real task's folder in a scratch repo root.
        fn scratch(task: &str) -> PathBuf {
            let root =
                std::env::temp_dir().join(format!("mtx-fp-{}", uuid::Uuid::new_v4().simple()));
            let from = crate::authoring::repo_root().join("bench/tasks").join(task);
            let to = root.join("bench/tasks").join(task);
            crate::authoring::copy_dir(&from, &to, &["target", "bin"]).unwrap();
            git(&root, &["init", "-q"]);
            track(&root);
            root
        }

        fn git(root: &Path, args: &[&str]) {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }

        /// What `git add` does to a file a test wrote.
        fn track(root: &Path) {
            git(root, &["add", "-A"]);
        }

        /// The fingerprint with `rel` replaced by `f` of it, then put back.
        fn with(root: &Path, task: &str, rel: &str, f: &dyn Fn(String) -> String) -> String {
            let path = root.join("bench/tasks").join(task).join(rel);
            let before = std::fs::read_to_string(&path).unwrap_or_default();
            std::fs::write(&path, f(before.clone())).unwrap();
            let fp = fingerprint(root, task, &disk(root)).unwrap();
            std::fs::write(&path, before).unwrap();
            fp
        }

        #[test]
        fn the_fingerprint_moves_with_what_a_task_measures_and_not_with_wording() {
            let task = "flash-crash-nvda";
            let root = scratch(task);
            let base = fingerprint(&root, task, &disk(&root)).unwrap();
            assert_eq!(base.len(), 64);
            assert_eq!(base, fingerprint(&root, task, &disk(&root)).unwrap());
            // Cosmetic: not in it.
            for rel in ["README.md", "DESIGN.md"] {
                assert_eq!(with(&root, task, rel, &|t| t + "\nreworded"), base, "{rel}");
            }
            let version = |t: String| t.replacen("\nversion = \"", "\nversion = \"9", 1);
            assert_eq!(with(&root, task, "task.toml", &version), base, "version");
            let digest = |t: String| t.replace("@sha256:", "@sha256:0");
            assert_eq!(with(&root, task, "task.toml", &digest), base, "digest");
            // What it measures: each one moves it, and no two alike.
            let mut seen = vec![base];
            for (rel, what, f) in [
                (
                    "instruction.md",
                    "mandate",
                    (|t| t + "\nloss limit 1") as fn(String) -> String,
                ),
                ("tests/test.sh", "grader flags", |t| {
                    t + "\n# --loss-weight 2"
                }),
                ("environment/practice/practice-1.json", "practice", |t| {
                    format!(" {t}")
                }),
                ("reference/Cargo.toml", "anchor", |t| t + "\n# x"),
                ("task.toml", "spec", |t| {
                    t.replace("[agent]", "[agent]\nextra = 1")
                }),
            ] {
                let fp = with(&root, task, rel, &f);
                assert!(!seen.contains(&fp), "{what} didn't move the fingerprint");
                seen.push(fp);
            }
            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn the_scenario_family_is_in_the_fingerprint() {
            let task = "flash-crash-nvda";
            let root = scratch(task);
            let a = fingerprint(&root, task, &disk(&root)).unwrap();
            // Another family under the same folder: only the generator differs.
            let b = with(&root, task, "task.toml", &|t| {
                t.replace(
                    "generator = \"flash-crash-nvda\"",
                    "generator = \"weekend-gap\"",
                )
            });
            assert_ne!(a, b);
            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn the_digest_file_counts_by_its_fields_not_its_comments() {
            let task = "flash-crash-nvda";
            let root = scratch(task);
            let path = root
                .join("bench/tasks")
                .join(task)
                .join(crate::anchors::DIGEST_FILE);
            let text = std::fs::read_to_string(&path).unwrap();
            let base = fingerprint(&root, task, &disk(&root)).unwrap();
            std::fs::write(
                &path,
                format!("# reworded header\n# more\n{text}\n# trailer\n"),
            )
            .unwrap();
            assert_eq!(base, fingerprint(&root, task, &disk(&root)).unwrap());
            let digest = text.lines().find(|l| l.starts_with("digest: ")).unwrap();
            std::fs::write(&path, text.replace(digest, "digest: 00")).unwrap();
            assert_ne!(base, fingerprint(&root, task, &disk(&root)).unwrap());
            let inputs = text.lines().find(|l| l.starts_with("inputs: ")).unwrap();
            std::fs::write(&path, text.replace(inputs, "inputs: 00")).unwrap();
            assert_ne!(base, fingerprint(&root, task, &disk(&root)).unwrap());
            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn the_whole_snapshot_the_anchor_digest_and_the_grader_version_are_in_the_fingerprint() {
            let task = "flash-crash-nvda";
            let root = scratch(task);
            let base = fingerprint(&root, task, &disk(&root)).unwrap();
            let toml =
                std::fs::read_to_string(root.join("bench/tasks").join(task).join("task.toml"))
                    .unwrap();
            let snapshot = toml::from_str::<toml::Value>(&toml).unwrap()["metadata"]["snapshot"]
                .as_str()
                .unwrap()
                .to_string();
            let mut seen = vec![base];
            for rel in [
                format!("snapshots/{snapshot}/exchange.json"),
                format!("snapshots/{snapshot}/surfnet.json.gz"),
                format!("bench/tasks/{task}/{}", crate::anchors::DIGEST_FILE),
            ] {
                let path = root.join(&rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, "one").unwrap();
                track(&root);
                let one = fingerprint(&root, task, &disk(&root)).unwrap();
                std::fs::write(&path, "two").unwrap();
                let two = fingerprint(&root, task, &disk(&root)).unwrap();
                assert_ne!(one, two, "{rel}");
                assert!(!seen.contains(&one), "{rel}");
                seen.push(one);
            }
            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn the_starter_and_the_image_are_in_the_fingerprint_but_not_its_digests() {
            let task = "flash-crash-nvda";
            let root = scratch(task);
            let mut seen = vec![fingerprint(&root, task, &disk(&root)).unwrap()];
            for rel in [
                "bots/starter/AGENTS.md",
                "bots/starter/src/lib.rs",
                "bench/image/Dockerfile",
                "bench/image/time-left",
            ] {
                let path = root.join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, format!("{rel}\n")).unwrap();
                track(&root);
                let fp = fingerprint(&root, task, &disk(&root)).unwrap();
                assert!(!seen.contains(&fp), "{rel} didn't move the fingerprint");
                seen.push(fp);
            }
            // A rebuilt base image's digest isn't the task changing.
            let image = root.join("bench/image/Dockerfile");
            std::fs::write(&image, "FROM rust@sha256:aa\n").unwrap();
            let one = fingerprint(&root, task, &disk(&root)).unwrap();
            std::fs::write(&image, "FROM rust@sha256:bb\n").unwrap();
            assert_eq!(one, fingerprint(&root, task, &disk(&root)).unwrap());
            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn the_engines_source_is_not_in_the_fingerprint_but_its_behaviour_is() {
            let task = "flash-crash-nvda";
            let root = scratch(task);
            let base = fingerprint(&root, task, &disk(&root)).unwrap();
            // A doc comment in the kit, a comment in the grader, a new file in
            // core, a lockfile and a toolchain: none changes what a task does
            // (an engine edit that does shows in the anchor digest, played by CI).
            for rel in [
                "crates/kit/src/lib.rs",
                "crates/grader/tests/files.rs",
                "crates/core/NOTES.md",
                "Cargo.lock",
                "rust-toolchain",
            ] {
                let path = root.join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, "/// x\n").unwrap();
                track(&root);
                assert_eq!(
                    base,
                    fingerprint(&root, task, &disk(&root)).unwrap(),
                    "{rel}"
                );
            }
            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn a_new_task_counts_before_it_is_added_and_ignored_files_never_do() {
            let task = "flash-crash-nvda";
            let root = scratch(task);
            std::fs::write(root.join(".gitignore"), "*.orig\nsurfnet.json\n").unwrap();
            track(&root);
            let base = fingerprint(&root, task, &disk(&root)).unwrap();
            let folder = root.join("bench/tasks").join(task);
            // Ignored files and build output.
            for rel in [
                "environment/practice/practice-1.json.orig",
                "reference/notes.orig",
                "reference/target/x",
            ] {
                let path = folder.join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, "x").unwrap();
            }
            assert_eq!(base, fingerprint(&root, task, &disk(&root)).unwrap());
            // A file `mtx task new` just wrote counts without `git add`, and the
            // same after it: one sync is enough.
            std::fs::write(folder.join("reference/src/new.rs"), "fn x() {}\n").unwrap();
            let untracked = fingerprint(&root, task, &disk(&root)).unwrap();
            assert_ne!(base, untracked);
            track(&root);
            assert_eq!(untracked, fingerprint(&root, task, &disk(&root)).unwrap());
            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn the_draw_is_as_large_as_the_verifiers_and_its_size_is_in_the_fingerprint() {
            assert_eq!(draw_count("grader \\\n  --count 72 \\\n  --x"), 72);
            assert_eq!(draw_count("--count 9"), 9);
            assert_eq!(draw_count("no count here"), FAMILY_COUNT);
            let task = "flash-crash-nvda";
            let root = scratch(task);
            let a = fingerprint(&root, task, &disk(&root)).unwrap();
            let b = with(&root, task, "tests/test.sh", &|t| {
                t.replace("--count 72", "--count 73")
            });
            assert_ne!(a, b);
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    /// A root of finished, graded trials: `(task, fingerprint, scoring)` each.
    pub(crate) fn root_of(trials: &[(&str, Option<&str>, Option<&str>)]) -> crate::review::Root {
        let dir = std::env::temp_dir().join(format!("mtx-ver-{}", uuid::Uuid::new_v4().simple()));
        for (n, (task, fp, sc)) in trials.iter().enumerate() {
            let trial = dir.join(format!("job/{task}__{n}"));
            std::fs::create_dir_all(trial.join("verifier")).unwrap();
            std::fs::write(
                trial.join("result.json"),
                json!({"trial_name": format!("{task}__{n}"), "task_name": format!("o/{task}"),
                    "finished_at": "x", "agent_info": {"model_info": {"name": "m"}}})
                .to_string(),
            )
            .unwrap();
            let mut report = json!({"headline": "headline", "reward": 0.5, "scoring": {"raw": 0.5}, "scenarios": []});
            report["versions"] = json!({"task_fingerprint": fp, "scoring_hash": sc});
            std::fs::write(trial.join("verifier/report.json"), report.to_string()).unwrap();
        }
        crate::review::Root {
            label: dir.file_name().unwrap().to_string_lossy().into_owned(),
            path: dir,
            published: false,
        }
    }

    #[test]
    fn a_root_reads_its_trials_stamps_and_the_gate_reads_the_root() {
        let root = root_of(&[
            ("t", Some("f1"), Some("s")),
            ("t", Some("f2"), Some("s")),
            ("u", Some("g"), Some("s")),
        ]);
        let stamps = crate::review::stamps_of(&root);
        assert_eq!(stamps.len(), 3);
        let found = mismatches(&stamps);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].task.as_str(), found[0].field),
            ("t", "task fingerprint")
        );
        std::fs::remove_dir_all(&root.path).unwrap();
    }

    #[tokio::test]
    async fn review_refuses_a_root_that_mixes_versions() {
        let root = root_of(&[("t", Some("f1"), Some("s")), ("t", Some("f2"), Some("s"))]);
        let options = |allow| crate::review::ReviewOptions {
            allow_version_mismatch: allow,
            port: 0,
            open: false,
            start: None,
        };
        let error = crate::review::review(vec![root.clone()], options(false))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("task fingerprint differs"), "{error}");
        std::fs::remove_dir_all(&root.path).unwrap();
    }
}
