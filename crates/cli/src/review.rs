//! `mtx bench review`: browse a bench's results in a small web UI.
//!
//! Point it at a batch (`jobs/bench/<batch>`), a Harbor job inside one, or a
//! single trial. It finds every trial below the path and serves a page with
//! a leaderboard, each trial's sessions against the reference's, each
//! session step by step (from the verifier's `sessions/` detail files), the
//! agent's trajectory and the bot it wrote.
//!
//! It also serves every release published under `bench/results/<version>`
//! (`mtx bench publish`), so the page can switch to one, or compare them.
//!
//! The server only reads, and only inside the trials it found: never a
//! batch's `.seed`, nor anything else whose name starts with a dot.

use std::{
    collections::HashMap,
    io::Read,
    net::SocketAddr,
    path::{Component, Path as FsPath, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use tracing::info;

use crate::ui;

const PAGE: &str = include_str!("review.html");
/// How deep below the given path trials are looked for: batch, job, trial.
const MAX_DEPTH: usize = 4;
/// The largest file the page may open.
const MAX_FILE_BYTES: u64 = 4 << 20;
/// How much of a trajectory step's message, tool input and tool output the
/// page gets.
const MAX_MESSAGE_CHARS: usize = 6_000;
const MAX_TOOL_CHARS: usize = 3_000;
/// How much of a file an agent wrote the page gets.
const MAX_FILE_CHARS: usize = 60_000;
/// How much of a user message (the task's instruction) the page gets.
const MAX_USER_CHARS: usize = 40_000;
/// Directories inside a trial the page may read files from, and single
/// files it may read.
pub(crate) const FILE_DIRS: &[&str] = &["artifacts/app/bot/", "verifier/bot/"];
pub(crate) const FILES: &[&str] = &[
    "verifier/test-stdout.txt",
    "agent/claude-code.txt",
    "exception.txt",
    "trial.log",
];
/// What a bot's source listing leaves out: build output.
pub(crate) const SKIPPED_DIRS: &[&str] = &["target", "bin", "node_modules", ".git"];

pub struct ReviewOptions {
    /// Show a root whose trials mix versions (see [`crate::versions`]).
    pub allow_version_mismatch: bool,
    pub port: u16,
    pub open: bool,
    /// Where the page opens, after the `#`.
    pub start: Option<String>,
}

/// A directory of trials the page can show: the one asked for, or a
/// published release.
#[derive(Clone, Debug)]
pub struct Root {
    /// The release's version, or the directory's name.
    pub label: String,
    pub path: PathBuf,
    /// Under `bench/results`.
    pub published: bool,
}

struct AppState {
    /// The first is the one asked for.
    roots: Vec<Root>,
    /// Every trial found so far, with its root. A trial keeps its index for
    /// the server's life: new ones (a bench still running) are appended.
    trials: std::sync::Mutex<Vec<(usize, PathBuf)>>,
    /// Task metadata by name and digest, read once.
    tasks: std::sync::Mutex<HashMap<(String, String), Value>>,
}

impl AppState {
    fn trial(&self, n: usize) -> Result<PathBuf, ApiError> {
        self.trials
            .lock()
            .expect("review lock")
            .get(n)
            .map(|(_, dir)| dir.clone())
            .ok_or(ApiError::NotFound)
    }

    /// The root a trial was found under.
    fn root_of(&self, n: usize) -> &Root {
        let i = self
            .trials
            .lock()
            .expect("review lock")
            .get(n)
            .map(|(i, _)| *i)
            .unwrap_or(0);
        &self.roots[i]
    }

    /// Look for trials again, keeping the ones known at their indices.
    fn refresh(&self) -> Vec<(usize, PathBuf)> {
        let mut trials = self.trials.lock().expect("review lock");
        for (i, root) in self.roots.iter().enumerate() {
            for dir in discover(&root.path) {
                if !trials.iter().any(|(_, known)| known == &dir) {
                    trials.push((i, dir));
                }
            }
        }
        trials.clone()
    }

    /// A task's `[task]` table (name, version, description) as its
    /// `task.toml` has it: from Harbor's cache by digest, the trial's local
    /// task path, or this checkout's tasks.
    fn task_meta(&self, root: &FsPath, name: &str, digest: &str, local: Option<&str>) -> Value {
        let key = (name.to_string(), digest.to_string());
        if let Some(meta) = self.tasks.lock().expect("review lock").get(&key) {
            return meta.clone();
        }
        let meta = task_toml(root, name, digest, local)
            .map(|toml| task_table(&toml))
            .unwrap_or_else(|| json!({}));
        self.tasks
            .lock()
            .expect("review lock")
            .insert(key, meta.clone());
        meta
    }
}

/// A task's `task.toml`: a published release's copy, Harbor's cache by
/// digest, the trial's local task path, or this checkout's tasks.
pub(crate) fn task_toml(
    root: &FsPath,
    name: &str,
    digest: &str,
    local: Option<&str>,
) -> Option<String> {
    {
        let short = name.rsplit('/').next().unwrap_or(name);
        let mut candidates = vec![root.join("tasks").join(short).join("task.toml")];
        if let Some(home) = std::env::var_os("HOME") {
            candidates.push(
                PathBuf::from(home)
                    .join(".cache/harbor/tasks/packages")
                    .join(name)
                    .join(digest.trim_start_matches("sha256:"))
                    .join("task.toml"),
            );
        }
        if let Some(local) = local {
            candidates.push(PathBuf::from(local).join("task.toml"));
        }
        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../bench/tasks")
                .join(short)
                .join("task.toml"),
        );
        candidates
            .iter()
            .find_map(|path| std::fs::read_to_string(path).ok())
    }
}

/// `version` and `description` from a `task.toml`'s `[task]` table: enough
/// for a header, without a TOML parser.
fn task_table(toml: &str) -> Value {
    let mut in_task = false;
    let mut meta = serde_json::Map::new();
    for line in toml.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_task = line == "[task]";
            continue;
        }
        if !in_task {
            continue;
        }
        for key in ["name", "version", "description"] {
            if let Some(rest) = line.strip_prefix(key)
                && let Some(value) = rest.trim_start().strip_prefix('=')
                && let Ok(text) = serde_json::from_str::<String>(value.trim())
            {
                meta.insert(key.to_string(), json!(text));
            }
        }
    }
    Value::Object(meta)
}

#[derive(Debug)]
enum ApiError {
    NotFound,
    Bad(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
            Self::Bad(message) => (StatusCode::BAD_REQUEST, message),
            Self::Internal(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

pub async fn review(roots: Vec<Root>, opts: ReviewOptions) -> Result<Value> {
    let primary = roots.first().context("nothing to review")?;
    if discover(&primary.path).is_empty() {
        bail!(
            "no Harbor trials under {} (a trial is a directory whose config.json names it)",
            primary.path.display()
        );
    }
    let mixed = crate::versions::mismatches(&stamps_of(primary));
    crate::versions::enforce(
        &format!(
            "{} ({} trials)",
            primary.label,
            discover(&primary.path).len()
        ),
        &mixed,
        opts.allow_version_mismatch,
    )?;
    let state = Arc::new(AppState {
        roots,
        trials: std::sync::Mutex::default(),
        tasks: std::sync::Mutex::default(),
    });
    let count = state.refresh().iter().filter(|(i, _)| *i == 0).count();
    let app = Router::new()
        .route(
            "/",
            // A new build serves a new page: never let a browser keep the old one.
            get(|| async { ([(header::CACHE_CONTROL, "no-store")], Html(PAGE)) }),
        )
        .route("/api/index", get(get_index))
        .route("/api/index/{release}", get(get_release_index))
        .route("/api/releases", get(get_releases))
        .route("/api/trial/{n}", get(get_trial))
        .route("/api/session/{n}/{role}/{name}", get(get_session))
        .route("/api/trajectory/{n}", get(get_trajectory))
        .route("/api/transcript/{n}", get(get_transcript))
        .route("/api/curves/{n}", get(get_curves))
        .route("/api/file/{n}/{*path}", get(get_file))
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], opts.port)))
        .await
        .context("binding the review server")?;
    let url = format!("http://{}", listener.local_addr()?);
    let page = match &opts.start {
        Some(start) => format!("{url}/#/{start}"),
        None => url.clone(),
    };
    info!(%url, trials = count, "review ready; Ctrl-C to stop");
    ui::done(format!(
        "Reviewing {count} trial{} at {}",
        if count == 1 { "" } else { "s" },
        ui::accent(&page)
    ));
    let releases = state.roots.iter().filter(|r| r.published).count();
    if releases > 0 {
        ui::note(format!(
            "{releases} published release{} to switch to or compare",
            if releases == 1 { "" } else { "s" }
        ));
    }
    if opts.open {
        crate::play::open_browser(&page);
    }
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    ui::clear();
    Ok(json!({
        "root": state.roots[0].path,
        "trials": count,
        "url": page,
        "version_mismatch": crate::versions::to_json(&mixed),
    }))
}

/// Write the review as a static site into `out`: the page, and every answer
/// its API would give for these roots, as files. The scenario detail files
/// and logs stay gzipped: the browser inflates them (`DecompressionStream`).
/// The first root is the one the page opens on.
pub fn export(roots: Vec<Root>, out: &FsPath, site: Option<&str>) -> Result<Value> {
    // Nothing that ran unguarded goes on a site.
    for root in &roots {
        crate::publish::refuse_unguarded(&root.path, &discover(&root.path), false)?;
    }
    let state = AppState {
        roots,
        trials: std::sync::Mutex::default(),
        tasks: std::sync::Mutex::default(),
    };
    let all = state.refresh();
    let api = out.join("api");
    let write = |rel: &str, bytes: &[u8]| -> Result<()> {
        let path = api.join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, bytes).with_context(|| path.display().to_string())
    };
    let json = |v: &Value| serde_json::to_vec(v).unwrap_or_default();
    let gz = |bytes: &[u8]| -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        let _ = std::io::Write::write_all(&mut e, bytes);
        e.finish().unwrap_or_default()
    };
    let err = |e: ApiError| anyhow::anyhow!("{e:?}");
    std::fs::create_dir_all(out)?;
    // On a website, the page says what it is to link previews; `site` is
    // where the site is served, with the preview image at its root.
    let preview = site.map(|site| {
        let site = site.trim_end_matches('/');
        let title = "Machine Trading benchmark";
        let description = "Frontier models write trading bots, graded on hidden market scenarios replayed on an offline copy of Solana mainnet. Every model, run and scenario, step by step.";
        format!(
            "\n<meta name=\"description\" content=\"{description}\">\n<meta property=\"og:type\" content=\"website\">\n<meta property=\"og:site_name\" content=\"Machine Trading\">\n<meta property=\"og:title\" content=\"{title}\">\n<meta property=\"og:description\" content=\"{description}\">\n<meta property=\"og:url\" content=\"{site}/bench/\">\n<meta property=\"og:image\" content=\"{site}/social.png\">\n<meta property=\"og:image:width\" content=\"1280\">\n<meta property=\"og:image:height\" content=\"640\">\n<meta name=\"twitter:card\" content=\"summary_large_image\">\n<meta name=\"twitter:image\" content=\"{site}/social.png\">\n<link rel=\"icon\" href=\"{site}/favicon.ico\" sizes=\"any\">\n<link rel=\"icon\" type=\"image/png\" sizes=\"32x32\" href=\"{site}/favicon-32.png\">\n<link rel=\"apple-touch-icon\" href=\"{site}/apple-touch-icon.png\">\n<meta name=\"apple-mobile-web-app-title\" content=\"mtx\">"
        )
    });
    std::fs::write(
        out.join("index.html"),
        PAGE.replacen(
            "<head>",
            &format!(
                "<head>\n<script>window.MTX_STATIC = true;</script>{}",
                preview.unwrap_or_default()
            ),
            1,
        ),
    )?;
    let mut primary = index_of(&state, None).map_err(err)?.0;
    for (path, detail) in split_index_pnls(&mut primary) {
        write(&path, &json(&detail))?;
    }
    write("index.json", &json(&primary))?;
    for root in &state.roots {
        let mut index = index_of(&state, Some(root.label.clone())).map_err(err)?.0;
        for (path, detail) in split_index_pnls(&mut index) {
            write(&path, &json(&detail))?;
        }
        write(&format!("index/{}.json", root.label), &json(&index))?;
    }
    write("releases.json", &json(&releases_json(&state)))?;
    let mut files = 0usize;
    // Reference sessions a published trial shares with another: the page
    // fetches the owner's file (`session-aliases.json`).
    let index_of_dir: HashMap<PathBuf, usize> = all
        .iter()
        .enumerate()
        .filter_map(|(n, (_, dir))| Some((dir.canonicalize().ok()?, n)))
        .collect();
    let mut aliases = serde_json::Map::new();
    for (n, (_, dir)) in all.iter().enumerate() {
        let trial = trial_json(&state, n).map_err(err)?;
        write(&format!("trial/{n}.json"), &json(&trial))?;
        if trial["summary"]["details"] == json!(true) {
            write(
                &format!("curves/{n}.json"),
                &json(&curves_json(&state, n).map_err(err)?),
            )?;
        }
        if trial["trajectory"] == json!(true) {
            write(
                &format!("trajectory/{n}.json"),
                &json(&trajectory_json(&state, n).map_err(err)?),
            )?;
        }
        if trial["transcript"] == json!(true) {
            write(
                &format!("transcript/{n}.json"),
                &json(&transcript_json(&state, n).map_err(err)?),
            )?;
        }
        for role in ["bot", "reference"] {
            for name in trial["sessions"][role]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                let src = dir
                    .join("verifier/sessions")
                    .join(role)
                    .join(format!("{name}.json.gz"));
                if role == "reference" && !src.is_file() {
                    let owner = shared_references(dir).remove(name).and_then(|file| {
                        // <owner>/verifier/sessions/reference/<name>.json.gz
                        let owner = file.ancestors().nth(4)?.to_path_buf();
                        index_of_dir.get(&owner).copied()
                    });
                    if let Some(owner) = owner {
                        aliases.insert(
                            format!("session/{n}/{role}/{name}"),
                            json!(format!("session/{owner}/{role}/{name}")),
                        );
                    }
                    continue;
                }
                // As the review serves it: a compact release's session
                // expanded, its scenario inlined.
                if let Ok(json) = read_session(dir, role, name) {
                    write(&format!("session/{n}/{role}/{name}.json.gz"), &gz(&json))?;
                    files += 1;
                }
            }
        }
        // What the Strategy and Logs tabs open: the bot's source, the
        // verifier's stdout, and each scenario's bot log.
        let mut paths: Vec<String> = trial["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["path"].as_str().map(str::to_string))
            .collect();
        paths.extend(
            trial["logs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(str::to_string)),
        );
        paths.extend(
            trial["report"]["scenarios"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| {
                    s["scenario"]
                        .as_str()
                        .map(|name| format!("verifier/bot/{name}.log"))
                }),
        );
        for path in paths {
            // A file another trial keeps (a compact release's shared file)
            // is written once, by that trial, and aliased here.
            if !dir.join(&path).exists()
                && !dir.join(format!("{path}.gz")).exists()
                && let Some(owner) = shared_file(dir, &path).and_then(|file| {
                    let rel = file
                        .strip_prefix(dir.parent()?.parent()?.canonicalize().ok()?)
                        .ok()?;
                    // <job>/<trial>/<path>
                    let mut parts = rel.components();
                    let trial = dir
                        .parent()?
                        .parent()?
                        .join(parts.next()?)
                        .join(parts.next()?);
                    index_of_dir.get(&trial.canonicalize().ok()?).copied()
                })
            {
                aliases.insert(
                    format!("file/{n}/{path}"),
                    json!(format!("file/{owner}/{path}")),
                );
                continue;
            }
            if let Ok(text) = file_text(&state, n, &path) {
                write(&format!("file/{n}/{path}.gz"), &gz(text.as_bytes()))?;
                files += 1;
            }
        }
    }
    write("session-aliases.json", &json(&Value::Object(aliases)))?;
    Ok(
        json!({ "out": out, "releases": state.roots.iter().map(|r| r.label.clone()).collect::<Vec<_>>(), "runs": all.len(), "files": files }),
    )
}

/// Trials below `root`, in path order: directories whose `config.json` (or,
/// once done, `result.json`) names a trial. A trial still running has no
/// `result.json` yet.
pub(crate) fn discover(root: &FsPath) -> Vec<PathBuf> {
    let mut found = Vec::new();
    walk(root, 0, &mut found);
    found.sort();
    found
}

fn walk(dir: &FsPath, depth: usize, found: &mut Vec<PathBuf>) {
    let names_a_trial =
        |file: &str| read_json(&dir.join(file)).is_some_and(|r| r.get("trial_name").is_some());
    if names_a_trial("result.json") || names_a_trial("config.json") {
        found.push(dir.to_path_buf());
        return;
    }
    if depth >= MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let hidden = name.to_string_lossy().starts_with('.');
        if !hidden && entry.file_type().is_ok_and(|t| t.is_dir()) {
            walk(&entry.path(), depth + 1, found);
        }
    }
}

pub(crate) fn read_json(path: &FsPath) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// A trial at a glance: what the leaderboard and the trial's header show.
/// A model run outside its provider's own harness (Claude Code, Codex) is
/// its own row: `gpt-6.1-sol · hermes`. Every model runs in Hermes too, so
/// a harness's bias shows next to the providers' own.
fn harness_label(model: &str, configured: &Value, ran: &Value) -> String {
    // The model without its route (`openai/gpt-6.1-sol` through a router),
    // and the harness by the name it gives itself: an agent given by import
    // path (`mtx_hermes:Hermes`) says `hermes`.
    let model = model.rsplit('/').next().unwrap_or(model);
    let agent = ran
        .as_str()
        .or(configured.as_str())
        .map(|a| a.rsplit(':').next().unwrap_or(a).to_lowercase());
    match agent.as_deref() {
        None | Some("claude-code" | "codex") => model.to_string(),
        Some(agent) => format!("{model} · {agent}"),
    }
}

/// A model of a batch's plan by its trials' label: the label of a trial
/// that reached it by its route (`gpt-6-1-sol` → `gpt-6.1-sol · hermes`),
/// else its name as a trial would label it, with the plan's harness.
fn planned_label(planned: &str, plan: &Value, trials: &[Value]) -> String {
    let bare = planned
        .trim_start_matches("hermes:")
        .trim_start_matches("native:");
    let route: String = bare
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if let Some(label) = trials
        .iter()
        .find(|t| t["route"].as_str() == Some(route.as_str()))
        .and_then(|t| t["model"].as_str())
    {
        return label.to_string();
    }
    let agent = &plan["harness"][planned]["agent"];
    harness_label(bare, agent, &Value::Null)
}

/// A trial as the review page lists it.
pub(crate) fn summary_of(root: &Root, n: usize, dir: &FsPath) -> Value {
    summary(root, n, dir)
}

/// Read saved scores without rerunning or substituting a scoring formula.
fn recorded_grade(report: Option<&Value>, rewards: &Value) -> (Value, Value, Value) {
    let pick = |key: &str| {
        report
            .map(|r| &r[key])
            .filter(|v| v.is_number())
            .unwrap_or(&rewards[key])
            .clone()
    };
    let headline = report.and_then(|r| r["headline"].as_str());
    match headline {
        Some("headline") => (
            json!("headline"),
            pick("reward"),
            report
                .map(|r| r["scoring"]["raw"].clone())
                .unwrap_or(Value::Null),
        ),
        Some("v2") => (json!("v2"), pick("reward"), pick("reward")),
        Some("v1") => (json!("v1"), pick("skill"), pick("skill")),
        None if pick("skill").is_number() => (json!("v1"), pick("skill"), pick("skill")),
        // Evidence-only, diagnostic, unknown and failed reports are not grades.
        _ => (Value::Null, Value::Null, Value::Null),
    }
}

fn summary(root: &Root, n: usize, dir: &FsPath) -> Value {
    let result = read_json(&dir.join("result.json")).unwrap_or(Value::Null);
    let config = read_json(&dir.join("config.json")).unwrap_or(Value::Null);
    let report = read_json(&dir.join("verifier/report.json"));
    let rewards = read_json(&dir.join("verifier/reward.json")).unwrap_or(Value::Null);
    let relative = |path: &FsPath| {
        path.strip_prefix(&root.path)
            .unwrap_or(path)
            .display()
            .to_string()
    };
    let scenarios = report
        .as_ref()
        .and_then(|r| r["scenarios"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let disqualified = scenarios
        .iter()
        .filter(|s| !s["disqualified"].is_null())
        .count();
    let pick = |key: &str| {
        report
            .as_ref()
            .map(|r| r[key].clone())
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| rewards[key].clone())
    };
    let display = recorded_grade(report.as_ref(), &rewards);
    let headline = display.0;
    let score = display.1;
    let raw = display.2;
    let agent = &result["agent_result"];
    // Historical grades remain grades. Their schema controls comparison,
    // independently of whether the current scorer can produce them.
    let graded = score.is_number();
    let finished = !result["finished_at"].is_null();
    // success: graded (a timed-out agent's bot is still graded); error:
    // finished without a grade; pending: still running.
    let status = match (finished, graded) {
        (_, true) => "success",
        (true, false) => "error",
        (false, false) => "pending",
    };
    // A running trial has only its config.
    let task_config = if result["config"]["task"].is_object() {
        &result["config"]["task"]
    } else {
        &config["task"]
    };
    // A task run from a local path has no name in its config: the trial's
    // `task_name` has it, else the path's last part.
    let task = task_config["name"]
        .as_str()
        .or(result["task_name"].as_str())
        .map(str::to_string)
        .or_else(|| {
            task_config["path"]
                .as_str()
                .and_then(|p| p.trim_end_matches('/').rsplit('/').next())
                .map(|name| format!("solana-foundation/{name}"))
        })
        .unwrap_or_default();
    let model = result["agent_info"]["model_info"]["name"]
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            config["agent"]["model_name"]
                .as_str()
                .map(|m| m.rsplit('/').next().unwrap_or(m).to_string())
        })
        .map(|model| {
            harness_label(
                &model,
                &config["agent"]["name"],
                &result["agent_info"]["name"],
            )
        });
    let pnls: serde_json::Map<String, Value> = scenarios
        .iter()
        .filter_map(|s| Some((s["scenario"].as_str()?.to_string(), s["pnl_usd"].clone())))
        .collect();
    let reference_pnls: serde_json::Map<String, Value> = scenarios
        .iter()
        .filter_map(|s| {
            Some((
                s["scenario"].as_str()?.to_string(),
                s["reference_pnl_usd"].clone(),
            ))
        })
        .collect();
    json!({
        "id": n,
        "release": root.label,
        "path": relative(dir),
        "job": dir.parent().map(relative).unwrap_or_default(),
        "task": task,
        "task_ref": task_config["ref"],
        "task_path": task_config["path"],
        // The key proxy's route the trial reached its model by, if any: the
        // name the batch's plan gives the model (`gpt-6-1-sol`).
        "route": result["config"]["agent"]["base_url"]
            .as_str()
            .or(config["agent"]["base_url"].as_str())
            .and_then(|u| u.trim_end_matches('/').rsplit('/').next())
            .map(str::to_string),
        "trial": config["trial_name"].as_str().or(result["trial_name"].as_str()),
        "status": status,
        "agent": result["agent_info"]["name"],
        "agent_version": result["agent_info"]["version"],
        "model": model,
        "started_at": result["started_at"],
        "finished_at": result["finished_at"],
        "agent_execution": result["agent_execution"],
        "verifier_execution": result["verifier"],
        "exception": result["exception_info"].as_object().map(|e| json!({
            "type": e.get("exception_type"),
            "message": e.get("exception_message"),
        })),
        "cost_usd": agent["cost_usd"],
        "cost_reported_usd": agent["metadata"]["cost_accounting"]["reported_cost_usd"],
        "tokens": {
            "input": agent["n_input_tokens"],
            "cache": agent["n_cache_tokens"],
            "output": agent["n_output_tokens"],
        },
        "graded": graded,
        "pnls": pnls,
        "reference_pnls": reference_pnls,
        "reward": pick("reward"),
        "raw": raw,
        "skill": pick("skill"),
        "headline": headline,
        "score": score,
        "pnl_usd": pick("pnl_usd"),
        "reference_pnl_usd": pick("reference_pnl_usd"),
        "bound_pnl_usd": pick("bound_pnl_usd"),
        "tampered": report.as_ref().map(|r| r["tampered"].clone()),
        "eval_seed_sha256": report.as_ref().map(|r| r["eval_seed_sha256"].clone()),
        "risk": report.as_ref().map(|r| r["risk"].clone()),
        "versions": report.as_ref().map(|r| r["versions"].clone()),
        "sessions": scenarios.len(),
        "disqualified": disqualified,
        "details": dir.join("verifier/sessions/bot").is_dir(),
    })
}

async fn get_index(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    index_of(&state, None)
}

async fn get_release_index(
    State(state): State<Arc<AppState>>,
    Path(release): Path<String>,
) -> Result<Json<Value>, ApiError> {
    index_of(&state, Some(release))
}

/// The page's index for one root: the one asked for, or a release.
/// Keep scenario distributions out of the first paint's leaderboard data.
/// The page restores the exact values when a task or its chart is opened.
fn split_index_pnls(index: &mut Value) -> Vec<(String, Value)> {
    let release = index["release"]
        .as_str()
        .expect("an index has a release")
        .to_string();
    let tasks = index["tasks"]
        .as_array()
        .expect("an index has tasks")
        .clone();
    let mut files = Vec::with_capacity(tasks.len());
    let mut paths = serde_json::Map::new();
    for (number, task) in tasks.iter().enumerate() {
        let name = task["name"].as_str().expect("a task has a name");
        let path = format!("pnls/{release}/{number}.json");
        let mut rows = Vec::new();
        for trial in index["trials"].as_array_mut().expect("an index has trials") {
            if trial["task"] != name {
                continue;
            }
            let fields = trial.as_object_mut().expect("a trial is an object");
            let pnls = fields.remove("pnls").expect("a summary has PnLs");
            let reference = fields
                .remove("reference_pnls")
                .expect("a summary has reference PnLs");
            rows.push(json!({"id": fields["id"], "pnls": pnls, "reference_pnls": reference}));
        }
        paths.insert(
            name.to_string(),
            json!(format!("/api/pnls/{release}/{number}")),
        );
        files.push((path, json!(rows)));
    }
    index["scenario_pnls"] = Value::Object(paths);
    assert!(files.len() == tasks.len(), "each task has one detail file");
    files
}

fn index_of(state: &AppState, release: Option<String>) -> Result<Json<Value>, ApiError> {
    let at = match &release {
        None => 0,
        Some(label) => state
            .roots
            .iter()
            .position(|r| &r.label == label)
            .ok_or(ApiError::NotFound)?,
    };
    let root = &state.roots[at];
    let all = state.refresh();
    let picked: Vec<(usize, &PathBuf)> = all
        .iter()
        .enumerate()
        .filter(|(_, (i, _))| *i == at)
        .map(|(n, (_, dir))| (n, dir))
        .collect();
    let dirs: Vec<PathBuf> = picked.iter().map(|(_, dir)| (*dir).clone()).collect();
    let trials: Vec<Value> = picked
        .iter()
        .map(|(n, dir)| summary(root, *n, dir))
        .collect();
    // Jobs: the Harbor runs the trials came from, with their configs.
    let mut jobs: Vec<Value> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for dir in &dirs {
        let Some(job) = dir.parent() else { continue };
        if !seen.insert(job.to_path_buf()) {
            continue;
        }
        let result = read_json(&job.join("result.json")).unwrap_or(Value::Null);
        let config = read_json(&job.join("config.json")).unwrap_or(Value::Null);
        jobs.push(json!({
            "path": job.strip_prefix(&root.path).unwrap_or(job).display().to_string(),
            "started_at": result["started_at"],
            "finished_at": result["finished_at"],
            "n_total_trials": result["n_total_trials"],
            "agents": config["agents"],
            "datasets": config["datasets"],
            "n_attempts": config["n_attempts"],
            "n_concurrent_trials": config["orchestrator"]["n_concurrent_trials"],
            "timeout_multiplier": config["agent_timeout_multiplier"],
        }));
    }
    // The batch's plan, if `just bench` wrote one: which models, how many
    // attempts each, so trials not started yet show as queued.
    // A batch is the root or the directory above a job.
    let mut batches: Vec<Value> = Vec::new();
    let mut batch_dirs: Vec<PathBuf> = vec![root.path.clone()];
    batch_dirs.extend(
        dirs.iter()
            .filter_map(|d| Some(d.parent()?.parent()?.to_path_buf())),
    );
    batch_dirs.sort();
    batch_dirs.dedup();
    for dir in &batch_dirs {
        if let Some(plan) = read_json(&dir.join("batch.json")) {
            batches.push(plan);
        }
    }
    // The plan names a model as the batch was started with it
    // (`gpt-6-1-sol`, `claude-opus-5-5`); its trials carry the label their
    // agent reported (`gpt-6.1-sol · hermes`). The page reads the plan in
    // the trials' labels, else each planned name is a model with no runs.
    let batch = batches.first().cloned().map(|mut plan| {
        let labels: Vec<Value> = plan["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m.as_str())
            .map(|planned| json!(planned_label(planned, &plan, &trials)))
            .collect();
        plan["models"] = json!(labels);
        plan
    });
    // Tasks: every task a trial ran, with its metadata and how its trials
    // stand.
    let mut tasks: Vec<Value> = Vec::new();
    let mut names: Vec<String> = trials
        .iter()
        .filter_map(|t| t["task"].as_str().map(str::to_string))
        .filter(|t| !t.is_empty())
        .collect();
    names.sort();
    names.dedup();
    for name in &names {
        let mine: Vec<&Value> = trials.iter().filter(|t| t["task"] == json!(name)).collect();
        let digest = mine
            .iter()
            .find_map(|t| t["task_ref"].as_str())
            .unwrap_or_default();
        let local = mine.iter().find_map(|t| t["task_path"].as_str());
        let meta = state.task_meta(&root.path, name, digest, local);
        let count = |status: &str| mine.iter().filter(|t| t["status"] == json!(status)).count();
        // Planned: the batch's models times its attempts; otherwise each
        // job's agents times its attempts.
        let planned: usize = match batches.is_empty() {
            false => batches
                .iter()
                .map(|batch| {
                    batch["models"].as_array().map(Vec::len).unwrap_or(0)
                        * batch["attempts"].as_u64().unwrap_or(0) as usize
                })
                .sum(),
            true => jobs
                .iter()
                .map(|j| {
                    j["agents"].as_array().map(Vec::len).unwrap_or(1)
                        * j["n_attempts"].as_u64().unwrap_or(0) as usize
                })
                .sum(),
        };
        tasks.push(json!({
            "name": name,
            "short": name.rsplit('/').next(),
            "version": meta["version"],
            "description": meta["description"],
            "ref": digest,
            "trials": mine.iter().map(|t| t["id"].clone()).collect::<Vec<_>>(),
            "counts": {
                "success": count("success"),
                "error": count("error"),
                "pending": count("pending"),
                "queued": planned.saturating_sub(mine.len()),
            },
        }));
    }
    let version = batch
        .as_ref()
        .and_then(|b| {
            b["version"]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            tasks
                .iter()
                .find_map(|t| t["version"].as_str().map(str::to_string))
        });
    let dataset = jobs
        .iter()
        .find_map(|j| j["datasets"][0]["name"].as_str().map(str::to_string));
    let releases: Vec<Value> = state
        .roots
        .iter()
        .enumerate()
        .map(|(i, r)| json!({ "label": r.label, "published": r.published, "primary": i == 0 }))
        .collect();
    Ok(Json(json!({
        "root": root.path,
        "release": root.label,
        "published": root.published,
        "releases": releases,
        "name": if root.published { Some(root.label.clone()) } else { root.path.file_name().map(|n| n.to_string_lossy().to_string()) },
        "dataset": dataset,
        "version": version,
        "batch": batch,
        "tasks": tasks,
        "jobs": jobs,
        "trials": trials,
    })))
}

/// Every root's scores, for switching and comparing: per task, each model's
/// mean skill over its graded trials.
fn releases_json(state: &AppState) -> Value {
    let all = state.refresh();
    let releases: Vec<Value> = state
        .roots
        .iter()
        .enumerate()
        .map(|(i, root)| {
            let trials: Vec<Value> = all
                .iter()
                .enumerate()
                .filter(|(_, (r, _))| *r == i)
                .map(|(n, (_, dir))| summary(root, n, dir))
                .collect();
            let mut out = scores(root, &trials);
            out["primary"] = json!(i == 0);
            out
        })
        .collect();
    json!({ "releases": releases })
}

async fn get_releases(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(releases_json(&state))
}

/// What a task measures, across its renames: releases from 0.11.0 name tasks
/// `<skill>-<instrument>` (`flash-crash-spcx`), earlier ones
/// `<venue>-<skill>` (`phoenix-flash-crash`); both are `flash-crash`, so a
/// comparison across them lines the task up with itself.
pub(crate) fn skill_of(short: &str) -> String {
    const VENUES: &[&str] = &["phoenix-"];
    if let Some(rest) = VENUES.iter().find_map(|v| short.strip_prefix(v)) {
        return rest.to_string();
    }
    match short.matches('-').count() {
        0 | 1 => short.to_string(),
        _ => short
            .rsplit_once('-')
            .map_or(short, |(skill, _)| skill)
            .to_string(),
    }
}

/// What each graded trial under `root` says about its task's and its
/// scoring's version (see [`crate::versions`]). A trial with no report has no
/// grade, so no stamp.
pub(crate) fn stamps_of(root: &Root) -> Vec<crate::versions::Stamp> {
    discover(&root.path)
        .iter()
        .enumerate()
        .map(|(n, dir)| summary(root, n, dir))
        .filter(|t| t["graded"] == json!(true))
        .map(|t| {
            let task = t["task"].as_str().unwrap_or_default();
            let short = task.rsplit('/').next().unwrap_or(task);
            let label = t["trial"].as_str().unwrap_or_default();
            crate::versions::Stamp::of_report(label, short, &t)
        })
        .collect()
}

/// A root's scores from its trials' summaries: per task (by short name),
/// per model, the headline score, mean raw score, reward and PnL of its graded trials.
pub(crate) fn scores_of(root: &Root) -> Value {
    let trials: Vec<Value> = discover(&root.path)
        .iter()
        .enumerate()
        .map(|(n, dir)| summary(root, n, dir))
        .collect();
    scores(root, &trials)
}

fn scores(root: &Root, trials: &[Value]) -> Value {
    let mean = |xs: Vec<f64>| (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64);
    let mut tasks = serde_json::Map::new();
    let mut names: Vec<&str> = trials.iter().filter_map(|t| t["task"].as_str()).collect();
    names.sort();
    names.dedup();
    for name in names {
        let mine: Vec<&Value> = trials.iter().filter(|t| t["task"] == json!(name)).collect();
        let mut models: Vec<&str> = mine.iter().filter_map(|t| t["model"].as_str()).collect();
        models.sort();
        models.dedup();
        let per_model: serde_json::Map<String, Value> = models
            .iter()
            .map(|model| {
                let ts: Vec<&&Value> = mine.iter().filter(|t| t["model"] == json!(model)).collect();
                let graded: Vec<&&Value> = ts
                    .iter()
                    .copied()
                    .filter(|t| t["graded"] == json!(true))
                    .collect();
                let pick =
                    |key: &str| mean(graded.iter().filter_map(|t| t[key].as_f64()).collect());
                (
                    model.to_string(),
                    json!({
                        "trials": ts.len(),
                        "graded": graded.len(),
                        "score": if graded.iter().all(|t| t["headline"] == "headline") {
                            pick("raw").map(|raw| raw.clamp(0.0, 1.0))
                        } else { pick("score") },
                        "skill": pick("skill"),
                        "raw": pick("raw"),
                        "reward": pick("reward"),
                        "pnl_usd": pick("pnl_usd"),
                        "sessions": graded.iter().filter_map(|t| t["sessions"].as_u64()).max(),
                    }),
                )
            })
            .collect();
        let digest = mine
            .iter()
            .find_map(|t| t["task_ref"].as_str())
            .unwrap_or_default();
        let local = mine.iter().find_map(|t| t["task_path"].as_str());
        let version = task_toml(&root.path, name, digest, local)
            .map(|toml| task_table(&toml)["version"].clone())
            .unwrap_or(Value::Null);
        let short = name.rsplit('/').next().unwrap_or(name);
        // Unsupported reports remain visible without a current ranking.
        let kinds: std::collections::BTreeSet<&str> = mine
            .iter()
            .filter(|t| t["graded"] == true)
            .filter_map(|t| t["headline"].as_str())
            .collect();
        let headline = if kinds.len() == 1 {
            kinds.first().copied().expect("one recorded scoring schema")
        } else {
            "unsupported"
        };
        tasks.insert(
            skill_of(short),
            json!({ "name": name, "short": short, "version": version, "headline": headline, "models": per_model }),
        );
    }
    json!({
        "label": root.label,
        "published": root.published,
        "trials": trials.len(),
        "tasks": tasks,
    })
}

/// A trial: what the run panel needs.
fn trial_json(state: &AppState, n: usize) -> Result<Value, ApiError> {
    let dir = state.trial(n)?;
    let sessions = |role: &str| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir.join("verifier/sessions").join(role))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().to_string();
                name.strip_suffix(".json.gz").map(str::to_string)
            })
            .collect();
        if role == "reference" {
            names.extend(shared_references(&dir).into_keys());
        }
        names.sort_by_key(|name| natural_key(name));
        names.dedup();
        names
    };
    let files = trial_files(&dir, &dir.join("artifacts/app/bot"));
    let logs: Vec<String> = FILES
        .iter()
        .filter(|f| dir.join(f).is_file() || dir.join(format!("{f}.gz")).is_file())
        .map(|f| f.to_string())
        .collect();
    let result = read_json(&dir.join("result.json")).unwrap_or(Value::Null);
    let bot_sessions = sessions("bot");
    let root = state.root_of(n);
    // Per session, what the report doesn't carry: what the scenario was drawn
    // as, and how the bot's transactions went.
    let session_stats: serde_json::Map<String, Value> = bot_sessions
        .iter()
        .filter_map(|name| {
            let detail = read_session(&dir, "bot", name).ok()?;
            let detail: Value = serde_json::from_slice(&detail).ok()?;
            let txs = detail["timeline"]["transactions"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0);
            let count = |pick: &dyn Fn(&Value) -> bool| {
                detail["timeline"]["transactions"]
                    .as_array()
                    .map(|t| t.iter().filter(|x| pick(x)).count())
                    .unwrap_or(0)
            };
            let duplicates = count(&|x| x["duplicate"] == json!(true));
            let failed = count(&|x| x["ok"] != json!(true)) - duplicates;
            Some((
                name.clone(),
                json!({
                    "annotation": detail["annotation"],
                    "description": detail["scenario"]["description"],
                    "txs": txs,
                    "failed": failed,
                    "duplicates": duplicates,
                }),
            ))
        })
        .collect();
    Ok(json!({
        "summary": summary(root, n, &dir),
        "session_stats": session_stats,
        "report": read_json(&dir.join("verifier/report.json")),
        "rewards": read_json(&dir.join("verifier/reward.json")),
        "sessions": { "bot": bot_sessions, "reference": sessions("reference") },
        "files": files,
        "logs": logs,
        "trajectory": dir.join("agent/trajectory.json").is_file()
            || dir.join("agent/trajectory.json.gz").is_file(),
        "transcript": dir.join("agent/hermes.txt").is_file()
            || dir.join("agent/hermes.txt.gz").is_file(),
        "exception": result["exception_info"],
        "config": result["config"],
        "timings": {
            "environment_setup": result["environment_setup"],
            "agent_setup": result["agent_setup"],
            "agent_execution": result["agent_execution"],
            "verifier": result["verifier"],
        },
    }))
}

async fn get_trial(
    State(state): State<Arc<AppState>>,
    Path(n): Path<usize>,
) -> Result<Json<Value>, ApiError> {
    trial_json(&state, n).map(Json)
}

/// `hidden-10` after `hidden-9`.
fn natural_key(name: &str) -> (String, u64) {
    let digits = name.len() - name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (head, tail) = name.split_at(name.len() - digits);
    (head.to_string(), tail.parse().unwrap_or(0))
}

/// Source files under `dir`, relative to the trial, build output left out.
/// A trial's files, those another trial of its release keeps for it
/// ([`crate::compact::SHARED_FILES`]) included, sorted by path.
fn trial_files(trial: &FsPath, dir: &FsPath) -> Vec<Value> {
    let mut out = Vec::new();
    list_files(trial, dir, &mut out);
    let prefix = dir
        .strip_prefix(trial)
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    for (path, _) in read_json(&trial.join(crate::compact::SHARED_FILES))
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
    {
        if path.starts_with(&prefix)
            && let Some(file) = shared_file(trial, &path)
        {
            let bytes = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
            out.push(json!({ "path": path, "bytes": bytes }));
        }
    }
    out.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    out
}

fn list_files(trial: &FsPath, dir: &FsPath, out: &mut Vec<Value>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if name.starts_with('.') || kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            if !SKIPPED_DIRS.contains(&name.as_str()) {
                list_files(trial, &path, out);
            }
        } else if let Ok(meta) = entry.metadata() {
            out.push(json!({
                "path": path.strip_prefix(trial).unwrap_or(&path).display().to_string(),
                "bytes": meta.len(),
            }));
        }
    }
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        && !name.starts_with('.')
}

async fn get_session(
    State(state): State<Arc<AppState>>,
    Path((n, role, name)): Path<(usize, String, String)>,
) -> Result<Response, ApiError> {
    let dir = state.trial(n)?;
    if !["bot", "reference"].contains(&role.as_str()) || !safe_name(&name) {
        return Err(ApiError::Bad("no such session".into()));
    }
    let bytes = read_session(&dir, &role, &name)?;
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}

/// The reference sessions a published trial leaves to another trial of its
/// release (`mtx bench publish`): each name, with the file that has it.
/// Only files inside the release, the trial's grandparent, are followed.
fn shared_references(dir: &FsPath) -> std::collections::BTreeMap<String, PathBuf> {
    let Some(release) = dir.parent().and_then(FsPath::parent) else {
        return Default::default();
    };
    let Some(release) = release.canonicalize().ok() else {
        return Default::default();
    };
    read_json(&dir.join(crate::publish::SHARED_REFERENCES))
        .and_then(|v| v.as_object().cloned())
        .into_iter()
        .flatten()
        .filter_map(|(name, rel)| {
            let path = release.join(rel.as_str()?).canonicalize().ok()?;
            (path.starts_with(&release) && path.to_string_lossy().ends_with(".json.gz"))
                .then_some((name, path))
        })
        .collect()
}

/// A session's detail file (`<name>.json.gz`) as JSON bytes: the trial's
/// own, or for a reference session the copy another trial of its release
/// keeps.
fn read_session(dir: &FsPath, role: &str, name: &str) -> Result<Vec<u8>, ApiError> {
    let mut gz = dir
        .join("verifier/sessions")
        .join(role)
        .join(format!("{name}.json.gz"));
    if !gz.is_file()
        && role == "reference"
        && let Some(shared) = shared_references(dir).remove(name)
    {
        gz = shared;
    }
    let file = std::fs::File::open(&gz).map_err(|_| ApiError::NotFound)?;
    let mut json = Vec::new();
    flate2::read::GzDecoder::new(file)
        .read_to_end(&mut json)
        .map_err(|e| anyhow::anyhow!("{}: {e}", gz.display()))?;
    // A compact release's session: as the grader wrote it, for every reader.
    let mut value: Value =
        serde_json::from_slice(&json).map_err(|e| anyhow::anyhow!("{}: {e}", gz.display()))?;
    let release = dir.parent().and_then(FsPath::parent);
    crate::compact::expand_session(&mut value, release);
    Ok(serde_json::to_vec(&value).map_err(anyhow::Error::from)?)
}

/// Where a file of a published trial is: its own, or the copy another
/// trial of its release keeps ([`crate::compact::SHARED_FILES`]).
fn shared_file(dir: &FsPath, path: &str) -> Option<PathBuf> {
    let release = dir.parent().and_then(FsPath::parent)?;
    let rel = read_json(&dir.join(crate::compact::SHARED_FILES))?
        .get(path)?
        .as_str()?
        .to_string();
    crate::compact::inside(release, &rel)
}

/// The most points a session's curve carries in `/api/curves`.
const CURVE_POINTS: usize = 80;

/// A session over its steps, thinned to at most [`CURVE_POINTS`]
/// `[slot offset, PnL, mark]` triples, the last step always kept.
fn curve(detail: &Value) -> Vec<Value> {
    let steps = detail["timeline"]["steps"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let every = steps.len().div_ceil(CURVE_POINTS).max(1);
    steps
        .iter()
        .enumerate()
        .filter(|(i, _)| i % every == 0 || *i + 1 == steps.len())
        .map(|(_, step)| json!([step["at"], step["pnl_usd"], step["mark_usd"]]))
        .collect()
}

/// Every session of a trial at a glance, for the run's session list: what it
/// was drawn as, the bot's and the reference's PnL, and both curves.
fn curves_json(state: &AppState, n: usize) -> Result<Value, ApiError> {
    let dir = state.trial(n)?;
    let mut names: Vec<String> = std::fs::read_dir(dir.join("verifier/sessions/bot"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.strip_suffix(".json.gz").map(str::to_string)
        })
        .collect();
    names.sort_by_key(|name| natural_key(name));
    let parse = |role: &str, name: &str| -> Option<Value> {
        serde_json::from_slice(&read_session(&dir, role, name).ok()?).ok()
    };
    let sessions: Vec<Value> = names
        .iter()
        .filter_map(|name| {
            let bot = parse("bot", name)?;
            let reference = parse("reference", name);
            Some(json!({
                "name": name,
                "description": bot["scenario"]["description"],
                "annotation": bot["annotation"],
                "disqualified": bot["disqualified"],
                "pnl_usd": bot["report"]["pnl_usd"],
                "reference_pnl_usd": reference.as_ref().map(|r| r["report"]["pnl_usd"].clone()),
                "bot": curve(&bot),
                "reference": reference.as_ref().map(curve),
            }))
        })
        .collect();
    Ok(json!({ "sessions": sessions }))
}

async fn get_curves(
    State(state): State<Arc<AppState>>,
    Path(n): Path<usize>,
) -> Result<Json<Value>, ApiError> {
    curves_json(&state, n).map(Json)
}

fn clip(text: &str, max: usize) -> Value {
    if text.chars().count() <= max {
        json!(text)
    } else {
        let head: String = text.chars().take(max).collect();
        json!(format!(
            "{head}\n… ({} more characters)",
            text.chars().count() - max
        ))
    }
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Array(parts) => parts.iter().map(text_of).collect::<Vec<_>>().join("\n"),
        Value::Object(map) => map
            .get("text")
            .or_else(|| map.get("content"))
            .map(text_of)
            .unwrap_or_else(|| value.to_string()),
        other => other.to_string(),
    }
}

/// The agent's trajectory (Harbor's ATIF), condensed: each step's message,
/// tool calls and their output, clipped.
fn trajectory_json(state: &AppState, n: usize) -> Result<Value, ApiError> {
    let dir = state.trial(n)?;
    // Published releases keep it gzipped.
    let trajectory = read_json(&dir.join("agent/trajectory.json"))
        .or_else(|| {
            let file = std::fs::File::open(dir.join("agent/trajectory.json.gz")).ok()?;
            serde_json::from_reader(flate2::read::GzDecoder::new(file)).ok()
        })
        .ok_or(ApiError::NotFound)?;
    let steps: Vec<Value> = trajectory["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|step| {
            let outputs: HashMap<String, String> = step["observation"]["results"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| {
                    (
                        r["source_call_id"].as_str().unwrap_or_default().to_string(),
                        text_of(&r["content"]),
                    )
                })
                .collect();
            let tools: Vec<Value> = step["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|call| {
                    let id = call["tool_call_id"].as_str().unwrap_or_default();
                    let args = &call["arguments"];
                    // What the call acted on, and its input as the page shows
                    // it: a command, a file written, an edit, or the
                    // arguments as JSON.
                    let path = ["file_path", "path", "notebook_path"]
                        .iter()
                        .find_map(|k| args.get(*k).and_then(Value::as_str));
                    let (input, kind) = if let Some(command) = args.get("command") {
                        (text_of(command), "command")
                    } else if let Some(content) = args.get("content").and_then(Value::as_str) {
                        (content.to_string(), "file")
                    } else if let (Some(old), Some(new)) = (
                        args.get("old_string").and_then(Value::as_str),
                        args.get("new_string").and_then(Value::as_str),
                    ) {
                        let lines = |text: &str, mark: char| {
                            text.lines().map(|l| format!("{mark} {l}")).collect::<Vec<_>>().join("\n")
                        };
                        (format!("{}\n{}", lines(old, '-'), lines(new, '+')), "edit")
                    } else {
                        (serde_json::to_string_pretty(args).unwrap_or_default(), "json")
                    };
                    let summary = args
                        .get("description")
                        .and_then(Value::as_str)
                        .or(path)
                        .or_else(|| ["pattern", "query", "url", "prompt", "subject"].iter().find_map(|k| args.get(*k).and_then(Value::as_str)));
                    json!({
                        "name": call["function_name"],
                        "description": summary,
                        "path": path,
                        "kind": kind,
                        "input_chars": input.chars().count(),
                        "input": clip(&input, if kind == "file" { MAX_FILE_CHARS } else { MAX_TOOL_CHARS }),
                        "output": outputs.get(id).map(|o| clip(o, MAX_TOOL_CHARS)),
                    })
                })
                .collect();
            json!({
                "id": step["step_id"],
                "timestamp": step["timestamp"],
                "source": step["source"],
                // The task's instruction and other user messages, whole.
                "message": clip(
                    &text_of(&step["message"]),
                    if step["source"] == json!("user") { MAX_USER_CHARS } else { MAX_MESSAGE_CHARS },
                ),
                "reasoning": step.get("reasoning_content").map(|r| clip(&text_of(r), MAX_MESSAGE_CHARS)),
                "tools": tools,
                "metrics": step["metrics"],
                // What Harbor records and its viewer doesn't show: why the
                // turn ended, subagent and compacted-context steps, LLM calls.
                "stop_reason": step["extra"]["stop_reason"],
                "sidechain": step["extra"]["is_sidechain"],
                "copied": step["is_copied_context"],
                "llm_calls": step["llm_call_count"],
                "model": step["model_name"],
            })
        })
        .collect();
    Ok(json!({
        "agent": trajectory["agent"],
        "final_metrics": trajectory["final_metrics"],
        "steps": steps,
    }))
}

async fn get_trajectory(
    State(state): State<Arc<AppState>>,
    Path(n): Path<usize>,
) -> Result<Json<Value>, ApiError> {
    trajectory_json(&state, n).map(Json)
}

async fn get_transcript(
    State(state): State<Arc<AppState>>,
    Path(n): Path<usize>,
) -> Result<Json<Value>, ApiError> {
    transcript_json(&state, n).map(Json)
}

/// The most of a transcript the page shows: its start and its end.
const MAX_TRANSCRIPT_CHARS: usize = 400_000;

/// Hermes's own transcript of a run (`agent/hermes.txt`, gzipped in a
/// release), cut to its start and end past MAX_TRANSCRIPT_CHARS.
fn transcript_json(state: &AppState, n: usize) -> Result<Value, ApiError> {
    use std::io::Read as _;
    let dir = state.trial(n)?;
    let text = std::fs::read_to_string(dir.join("agent/hermes.txt"))
        .ok()
        .or_else(|| {
            let file = std::fs::File::open(dir.join("agent/hermes.txt.gz")).ok()?;
            let mut text = String::new();
            flate2::read::GzDecoder::new(file)
                .read_to_string(&mut text)
                .ok()?;
            Some(text)
        })
        .ok_or(ApiError::NotFound)?;
    let chars = text.chars().count();
    let text = if chars > MAX_TRANSCRIPT_CHARS {
        let half = MAX_TRANSCRIPT_CHARS / 2;
        let head: String = text.chars().take(half).collect();
        let tail: String = text.chars().skip(chars - half).collect();
        format!(
            "{head}\n\n… {} characters left out …\n\n{tail}",
            chars - MAX_TRANSCRIPT_CHARS
        )
    } else {
        text
    };
    Ok(json!({ "harness": "hermes", "text": text, "chars": chars }))
}

/// A path inside the trial the page may read: a listed file, or one under a
/// listed directory, with no `..` and nothing hidden on the way.
fn allowed(path: &str) -> bool {
    let clean = FsPath::new(path).components().all(|c| match c {
        Component::Normal(part) => !part.to_string_lossy().starts_with('.'),
        _ => false,
    });
    clean && (FILES.contains(&path) || FILE_DIRS.iter().any(|d| path.starts_with(d)))
}

/// A file the page may show, as text (gzipped ones inflated), clipped.
fn file_text(state: &AppState, n: usize, path: &str) -> Result<String, ApiError> {
    let dir = state.trial(n)?;
    if !allowed(path) {
        return Err(ApiError::Bad(format!(
            "{path} isn't a file the review serves"
        )));
    }
    // A published release keeps text logs gzipped beside their name.
    let full = dir.join(path);
    let gz = dir.join(format!("{path}.gz"));
    let (full, gzipped) = if !full.exists() && gz.is_file() {
        (gz, true)
    } else {
        (full, false)
    };
    // A compact release keeps a file once: another trial may have it.
    let real = match full.canonicalize() {
        Ok(real) => {
            // A link inside the trial could point anywhere.
            if !real.starts_with(&dir) || !real.is_file() {
                return Err(ApiError::NotFound);
            }
            real
        }
        Err(_) => shared_file(&dir, path).ok_or(ApiError::NotFound)?,
    };
    let file = std::fs::File::open(&real).map_err(|_| ApiError::NotFound)?;
    let mut reader: Box<dyn Read> = if gzipped {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_FILE_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| anyhow::anyhow!("{path}: {e}"))?;
    let more = reader.read(&mut [0u8; 1]).map(|n| n > 0).unwrap_or(false);
    let mut text = String::from_utf8_lossy(&bytes).to_string();
    if more {
        text.push_str("\n… (the rest isn't shown)");
    }
    Ok(text)
}

async fn get_file(
    State(state): State<Arc<AppState>>,
    Path((n, path)): Path<(usize, String)>,
) -> Result<Response, ApiError> {
    let text = file_text(&state, n, &path)?;
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response())
}

#[cfg(test)]
mod harness_tests {
    use super::*;

    #[test]
    fn a_model_outside_its_providers_harness_is_its_own_row() {
        assert_eq!(
            harness_label("gpt-6.1-sol", &json!("codex"), &Value::Null),
            "gpt-6.1-sol"
        );
        assert_eq!(
            harness_label("claude-opus-5-5", &Value::Null, &json!("claude-code")),
            "claude-opus-5-5"
        );
        assert_eq!(
            harness_label("gpt-6.1-sol", &json!("hermes"), &Value::Null),
            "gpt-6.1-sol · hermes"
        );
        assert_eq!(harness_label("x", &Value::Null, &Value::Null), "x");
        assert_eq!(
            harness_label(
                "openai/gpt-6.1-sol",
                &json!("mtx_hermes:Hermes"),
                &json!("hermes")
            ),
            "gpt-6.1-sol · hermes"
        );
        assert_eq!(
            harness_label("claude-opus-5-5", &json!("mtx_hermes:Hermes"), &Value::Null),
            "claude-opus-5-5 · hermes"
        );
    }

    #[test]
    fn a_plan_names_its_models_as_their_trials_do() {
        let plan = json!({
            "models": ["gpt-6-1-sol", "claude-opus-5-5", "openai/gpt-6.1-sol"],
            "harness": {
                "gpt-6-1-sol": { "agent": "hermes" },
                "claude-opus-5-5": { "agent": "hermes" },
                "openai/gpt-6.1-sol": { "agent": "codex" },
            },
        });
        let trials = [json!({ "model": "gpt-6.1-sol · hermes", "route": "gpt-6-1-sol" })];
        assert_eq!(
            planned_label("gpt-6-1-sol", &plan, &trials),
            "gpt-6.1-sol · hermes"
        );
        // Not started yet: its name, with the plan's harness.
        assert_eq!(
            planned_label("claude-opus-5-5", &plan, &trials),
            "claude-opus-5-5 · hermes"
        );
        assert_eq!(
            planned_label("openai/gpt-6.1-sol", &plan, &trials),
            "gpt-6.1-sol"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_index_defers_pnls_without_changing_values() {
        let mut index = json!({
            "release": "0.14.0",
            "tasks": [{"name": "a"}, {"name": "empty"}],
            "trials": [
                {"id": 7, "task": "a", "score": 0.7,
                 "pnls": {"s": -1.23456789}, "reference_pnls": {"s": 0.0}},
                {"id": 9, "task": "a", "pnls": {}, "reference_pnls": {}}
            ]
        });
        let original = index.clone();
        let files = split_index_pnls(&mut index);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].0, "pnls/0.14.0/0.json");
        assert_eq!(files[1].1, json!([]));
        assert_eq!(index["scenario_pnls"]["a"], "/api/pnls/0.14.0/0");
        assert!(index["trials"][0].get("pnls").is_none());
        for (_, rows) in files {
            for row in rows.as_array().unwrap() {
                let trial = index["trials"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|trial| trial["id"] == row["id"])
                    .unwrap();
                trial["pnls"] = row["pnls"].clone();
                trial["reference_pnls"] = row["reference_pnls"].clone();
            }
        }
        index.as_object_mut().unwrap().remove("scenario_pnls");
        assert_eq!(index, original);
    }

    #[test]
    fn model_score_clamps_after_averaging_raw_runs() {
        let root = Root {
            label: "synthetic".into(),
            path: PathBuf::new(),
            published: false,
        };
        let trials = [-1.0_f64, 0.6].map(|raw| {
            json!({
                "task": "synthetic", "model": "example", "graded": true,
                "headline": "headline", "raw": raw, "reward": raw.max(0.0)
            })
        });
        let result = scores(&root, &trials);
        let model = &result["tasks"]["synthetic"]["models"]["example"];
        assert_eq!(model["score"], 0.0);
        assert_eq!(model["raw"], -0.2);
    }

    #[test]
    fn historical_grades_keep_their_recorded_scale_without_current_fallbacks() {
        let cases = [
            (
                json!({"skill": 3.2, "reward": 0.4}),
                json!("v1"),
                json!(3.2),
            ),
            (
                json!({"headline": "v1", "skill": 0.0}),
                json!("v1"),
                json!(0.0),
            ),
            (
                json!({"headline": "v2", "reward": 0.75}),
                json!("v2"),
                json!(0.75),
            ),
            (
                json!({"headline": "headline", "reward": 0.5}),
                json!("headline"),
                json!(0.5),
            ),
            (
                json!({"headline": "headline", "skill": 3.2}),
                json!("headline"),
                Value::Null,
            ),
            (
                json!({"headline": "diagnostic", "reward": 0.5}),
                Value::Null,
                Value::Null,
            ),
            (
                json!({"headline": "unknown", "skill": 3.2}),
                Value::Null,
                Value::Null,
            ),
            (json!({"scenarios": []}), Value::Null, Value::Null),
        ];
        for (report, expected_kind, expected_score) in cases {
            let (kind, score, _) = recorded_grade(Some(&report), &Value::Null);
            assert_eq!(kind, expected_kind, "{report}");
            assert_eq!(score, expected_score, "{report}");
        }
        let (_, score, raw) = recorded_grade(None, &json!({"skill": 2.5}));
        assert_eq!(score, 2.5);
        assert_eq!(raw, 2.5);
    }

    #[test]
    fn a_trial_whose_headline_grade_failed_is_not_graded() {
        // `mtx grade --scoring headline` that scoring couldn't score writes
        // neither report.json nor reward.json: the trial reads as finished
        // without a grade, with no fallback score.
        let dir =
            std::env::temp_dir().join(format!("mtx-review-{}", uuid::Uuid::new_v4().simple()));
        let trial = dir.join("job/trial-1");
        std::fs::create_dir_all(trial.join("verifier")).unwrap();
        std::fs::write(
            trial.join("result.json"),
            r#"{"trial_name": "trial-1", "finished_at": "2026-11-14T00:00:00Z"}"#,
        )
        .unwrap();
        std::fs::write(
            trial.join("verifier/test-stdout.txt"),
            "--scoring diagnostic: no informed bot",
        )
        .unwrap();
        let root = Root {
            label: "test".into(),
            path: dir.clone(),
            published: false,
        };
        let s = summary(&root, 0, &trial);
        assert_eq!(s["status"], "error");
        assert_eq!(s["graded"], false);
        assert!(s["reward"].is_null() && s["skill"].is_null());
        let (trials, sessions) = crate::tables::tables(&dir, "test");
        assert!(sessions.is_empty());
        assert_eq!(trials.len(), 1);
        for t in &trials {
            assert_eq!(t["graded"], false);
            assert!(t["reward"].is_null() && t["skill"].is_null());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_trial_files_are_served() {
        assert!(allowed("artifacts/app/bot/src/main.rs"));
        assert!(allowed("verifier/bot/hidden-3.log"));
        assert!(allowed("verifier/test-stdout.txt"));
        assert!(!allowed("verifier/report.json"), "not listed");
        assert!(!allowed("artifacts/app/bot/../../../.seed"));
        assert!(!allowed("artifacts/app/bot/.env"));
        assert!(!allowed("/etc/passwd"));
        assert!(!allowed("../.seed"));
    }

    #[test]
    fn curves_thin_to_their_limit_and_keep_the_end() {
        let steps: Vec<Value> = (0..1000)
            .map(|k| json!({ "at": k * 2, "pnl_usd": k as f64 }))
            .collect();
        let points = curve(&json!({ "timeline": { "steps": steps } }));
        assert!(points.len() <= CURVE_POINTS + 1, "{}", points.len());
        assert_eq!(points.last().unwrap(), &json!([1998, 999.0, null]));
        assert!(curve(&json!({})).is_empty());
    }

    #[test]
    fn a_task_is_the_same_across_its_rename() {
        assert_eq!(skill_of("phoenix-flash-crash"), "flash-crash");
        assert_eq!(skill_of("flash-crash-spcx"), "flash-crash");
        assert_eq!(skill_of("phoenix-market-making"), "market-making");
        assert_eq!(skill_of("market-making-cbrs"), "market-making");
        assert_eq!(skill_of("demo"), "demo");
    }

    #[test]
    fn sessions_sort_naturally() {
        let mut names = vec!["hidden-10", "hidden-9", "hidden-1"];
        names.sort_by_key(|n| natural_key(n));
        assert_eq!(names, ["hidden-1", "hidden-9", "hidden-10"]);
    }

    #[test]
    fn session_names_are_plain() {
        assert!(safe_name("hidden-12"));
        assert!(!safe_name("../x"));
        assert!(!safe_name(".seed"));
        assert!(!safe_name(""));
    }
}
