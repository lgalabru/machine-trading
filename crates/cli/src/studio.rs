//! `mtx studio`: a workbench for a strategy and its scenarios
//! (`docs/adr/0010-studio-research-loop.md`). This is the server: the page
//! (`studio.html`) talks to it over one WebSocket, `/ws`, in messages
//! shaped like the Debug Adapter Protocol's: requests and their responses,
//! and events.
//!
//! The server owns the workspace (a strategy crate and its scenarios), the
//! build, the debug session and the coding agent. A session is the grader's,
//! as `mtx bot run` plays it; it stops and resumes because the debugger is
//! the grader's [`StepObserver`], which blocks until the page says go. The
//! world waits for a component, so stopping changes nothing in the session.

use std::{
    collections::HashMap,
    io::BufRead,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail};
use axum::{
    Router,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::{Html, IntoResponse},
    routing::get,
};
use futures::{SinkExt, StreamExt};
use mtx_grader::{
    grade::{self, GradeOptions},
    scenario::Scenario,
    wasm::{StepObserver, StepTrace},
};
use mtx_kit::{Action, Intent, Session, Side};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::{
    acp::{AgentClient, PermissionPolicy, TurnEvent},
    author::Agent,
    notice::{self, NoticeLevel},
};

/// The page. `MTX_STUDIO_PAGE` serves a file from disk instead, read on
/// every load: for working on the page without rebuilding `mtx`.
const PAGE: &str = include_str!("studio.html");
/// The protocol's test page, at `/dev`: every request a button, every
/// event in a log.
const DEV_PAGE: &str = include_str!("studio/dev.html");
/// The page's own files (bundled scripts), served at `/studio/<name>`; from
/// disk, beside `MTX_STUDIO_PAGE`, when that is set.
static ASSETS: include_dir::Dir<'static> =
    include_dir::include_dir!("$CARGO_MANIFEST_DIR/src/studio");

/// A request the server answers with `success: false`, a `message`, and a
/// body the page acts on (a conflict's current file, a scenario's
/// diagnostics).
#[derive(Debug)]
struct Rejected {
    message: String,
    body: Value,
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Rejected {}

/// A file's version, as `file/read`, `file/changed` and `file/write` carry
/// it: its content's hash.
fn version(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}
/// Where the workspace's scenarios are.
const SCENARIOS: &str = "scenarios";
/// The studio's own state in the workspace: the agent picked.
const SETTINGS: &str = ".mtx/studio.json";
/// Files the server pushes to the page when they change on disk.
const WATCHED: &[&str] = &[
    "src",
    SCENARIOS,
    "predictions",
    "prediction-runs",
    "Cargo.toml",
];

pub struct StudioOptions<'a> {
    pub dir: &'a Path,
    pub task: Option<&'a str>,
    pub repo: Option<&'a Path>,
    pub port: u16,
    pub open: bool,
    /// The address to listen on: loopback by default. Any other address
    /// (`0.0.0.0` for the local network) requires a token, which the URL
    /// the studio prints carries.
    pub host: &'a str,
}

/// `mtx studio`.
pub async fn studio(options: StudioOptions<'_>) -> Result<()> {
    // The bot's directory, or its Cargo.toml.
    let given = if options.dir.file_name().is_some_and(|n| n == "Cargo.toml") {
        options.dir.parent().unwrap_or(Path::new("."))
    } else {
        options.dir
    };
    let given = if given.as_os_str().is_empty() {
        Path::new(".")
    } else {
        given
    };
    let dir = crate::workspace::strategy_dir(given)?
        .canonicalize()
        .with_context(|| format!("no bot at {}", options.dir.display()))?;
    if !dir.join("Cargo.toml").is_file() || !dir.join("src/lib.rs").is_file() {
        bail!(
            "{} isn't a strategy: mtx studio opens a crate with src/lib.rs, as `mtx bot new` makes. \
             Run it from the bot's workspace or directory, or pass --bot-path",
            dir.display()
        );
    }
    let root = crate::bot::repo(options.repo)?;
    let task = crate::bot::resolve_task(&root, options.task)?;
    let snapshot = crate::bot::task_snapshot(&root, &task)?;
    seed_scenarios(&dir)?;
    seed_predictions(&dir)?;
    seed_agents(&dir)?;
    let (events, _) = broadcast::channel(4096);
    let studio = Arc::new(Studio {
        dir: dir.clone(),
        task,
        snapshot,
        events,
        seq: AtomicU64::new(1),
        debug: Mutex::new(None),
        agent: Mutex::new(AgentState::default()),
        written: Mutex::new(HashMap::new()),
        start_mark: Mutex::new(None),
        launching: AtomicBool::new(false),
        building: Mutex::new(()),
    });
    studio.load_settings();
    tokio::spawn(watch(studio.clone()));
    // Build while the page loads, so the first Play doesn't wait on cargo.
    let warming = studio.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(error) = build_if_stale(&warming) {
            tracing::warn!("the studio couldn't build the strategy ahead of Play: {error:#}");
        }
    });

    let host: std::net::IpAddr = options
        .host
        .parse()
        .with_context(|| format!("--host {} isn't an IP address", options.host))?;
    // Off loopback, the studio is someone's editor, files and agent: only
    // with the token.
    let token = (!host.is_loopback()).then(|| uuid::Uuid::new_v4().simple().to_string());
    let app = Router::new()
        .route("/", get(page))
        .route("/dev", get(|| async { Html(DEV_PAGE) }))
        .route("/studio/{*path}", get(asset))
        .route("/ws", get(ws))
        .layer(axum::middleware::from_fn_with_state(
            token.clone(),
            require_token,
        ))
        .with_state(studio.clone());
    let listener = tokio::net::TcpListener::bind((host, options.port)).await?;
    let port = listener.local_addr()?.port();
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let local = format!("http://127.0.0.1:{port}");
    match &token {
        None => notice::print(
            NoticeLevel::Success,
            "mtx studio",
            &format!("{name} · {}\n{local}", studio.task),
        ),
        Some(token) => {
            let lan = if host.is_unspecified() {
                lan_address()
            } else {
                Some(host)
            };
            let remote = lan.map(|ip| format!("http://{ip}:{port}/?token={token}"));
            let mut body = format!("{name} · {}\n{local}/?token={token}", studio.task);
            if let Some(remote) = &remote {
                body.push_str(&format!("\n{remote}"));
            }
            body.push_str("\nthe token opens the studio: its files, builds and agent");
            notice::print(NoticeLevel::Success, "mtx studio, on the network", &body);
            if let Some(remote) = &remote
                && let Some(qr) = qr(remote)
            {
                eprintln!("{qr}");
            }
        }
    }
    if options.open {
        let url = match &token {
            Some(token) => format!("{local}/?token={token}"),
            None => local,
        };
        crate::play::open_browser(&url);
    }
    axum::serve(listener, app).await?;
    Ok(())
}

/// The studio's own scenarios, a few steps long and plain to read: the
/// first to play in a new workspace.
pub(crate) const FIRST_SCENARIO: &str = "practice-101";

/// The studio's own scenarios' names (`studio/scenarios/`).
pub(crate) fn builtin_scenarios() -> Vec<String> {
    let mut names: Vec<String> = ASSETS
        .get_dir("scenarios")
        .into_iter()
        .flat_map(|d| d.files())
        .filter_map(|f| {
            f.path()
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
        })
        .collect();
    names.sort();
    names
}

/// One of the studio's own scenarios, by name.
pub(crate) fn builtin_scenario(name: &str) -> Option<&'static [u8]> {
    ASSETS
        .get_file(format!("scenarios/{name}.json"))
        .map(|f| f.contents())
}

fn seed_predictions(dir: &Path) -> Result<()> {
    for folder in ["predictions", "prediction-runs"] {
        let path = dir.join(folder);
        std::fs::create_dir_all(&path)?;
        if !path.canonicalize()?.starts_with(dir) {
            bail!("prediction directories must stay inside the workspace");
        }
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join("predictions/example.json"))
    {
        Ok(mut file) => std::io::Write::write_all(
            &mut file,
            include_bytes!("../../core/src/prediction/fixtures/scenario.json"),
        )?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // Preserve the operator's authored example, including concurrent edits.
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// A workspace without an `AGENTS.md` gets the starter's: the rules the
/// agent reads on every turn (every line documented). One it has is its own.
fn seed_agents(dir: &Path) -> Result<()> {
    let to = dir.join("AGENTS.md");
    if !to.exists() {
        std::fs::write(&to, crate::bot::STARTER_AGENTS)?;
    }
    Ok(())
}

/// Every workspace gets the studio's own scenarios (`studio/scenarios/`)
/// that it lacks.
fn seed_scenarios(dir: &Path) -> Result<()> {
    let scenarios = dir.join(SCENARIOS);
    std::fs::create_dir_all(&scenarios)?;
    for name in builtin_scenarios() {
        let to = scenarios.join(format!("{name}.json"));
        if !to.exists()
            && let Some(bytes) = builtin_scenario(&name)
        {
            std::fs::write(&to, bytes)?;
        }
    }
    Ok(())
}

struct Studio {
    dir: PathBuf,
    task: String,
    snapshot: PathBuf,
    events: broadcast::Sender<String>,
    seq: AtomicU64,
    debug: Mutex<Option<Arc<Control>>>,
    agent: Mutex<AgentState>,
    /// What the server wrote itself, and when: the watcher doesn't echo it.
    written: Mutex<HashMap<PathBuf, SystemTime>>,
    /// The mark the last session started at; before one, the snapshot's.
    start_mark: Mutex<Option<(String, f64)>>,
    /// A Play between its request and its session: a second one is refused.
    launching: AtomicBool,
    /// Held for a whole `cargo build`: the warm-up build, Build and Play
    /// share one target directory and one `bot.wasm`.
    building: Mutex<()>,
}

impl Studio {
    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    /// Send an event to every page.
    fn event(&self, event: &str, body: Value) {
        let message =
            json!({ "seq": self.next_seq(), "type": "event", "event": event, "body": body });
        let _ = self.events.send(message.to_string());
    }

    /// Where a Play is, for the page's button and the terminal's log.
    fn progress(&self, stage: Stage, launched: Instant, mut body: Value) {
        let elapsed_ms = u64::try_from(launched.elapsed().as_millis()).unwrap_or(u64::MAX);
        body["stage"] = json!(stage.as_str());
        body["elapsed_ms"] = json!(elapsed_ms);
        tracing::info!(stage = stage.as_str(), elapsed_ms, "a play's progress");
        self.event("progress", body);
    }

    /// Where a prediction run is, for the page's status line, its console
    /// and the terminal. Only the first of the identical runs is told.
    fn prediction_progress(&self, progress: &mtx_grader::forecast::Progress) {
        use mtx_grader::forecast::Stage as Run;
        if progress.run != 1 {
            return;
        }
        let elapsed_ms = u64::try_from(progress.elapsed.as_millis()).unwrap_or(u64::MAX);
        let (stage, mut body) = match &progress.stage {
            Run::Starting => ("starting", json!({})),
            Run::Ready => ("ready", json!({})),
            Run::Step {
                index,
                count,
                action,
            } => (
                "step",
                json!({"step": index + 1, "steps": count,
                    "action": crate::prediction::step_name(*action)}),
            ),
            Run::Resolving => ("resolving", json!({})),
            Run::Settled => ("settled", json!({})),
        };
        body["stage"] = json!(stage);
        body["elapsed_ms"] = json!(elapsed_ms);
        tracing::info!(stage, elapsed_ms, "a prediction run's progress");
        self.event("prediction_progress", body);
    }

    fn output(&self, category: &str, text: &str) {
        self.event("output", json!({ "category": category, "text": text }));
    }

    /// A path inside the workspace, or an error.
    fn path(&self, rel: &str) -> Result<PathBuf> {
        let clean = Path::new(rel)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
        if !clean || rel.is_empty() {
            bail!("{rel} isn't a path in the workspace");
        }
        Ok(self.dir.join(rel))
    }

    fn load_settings(&self) {
        if let Some(settings) = crate::review::read_json(&self.dir.join(SETTINGS)) {
            let mut agent = self.agent.lock().unwrap_or_else(|e| e.into_inner());
            agent.pick = agent_named(settings["agent"].as_str().unwrap_or_default());
            agent.model = settings["model"].as_str().map(str::to_string);
        }
    }

    fn save_settings(&self) -> Result<()> {
        let agent = self.agent.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.dir.join(SETTINGS);
        std::fs::create_dir_all(path.parent().unwrap_or(&self.dir))?;
        std::fs::write(
            path,
            serde_json::to_string_pretty(&json!({
                "agent": agent.pick.map(agent_id),
                "model": agent.model,
            }))? + "\n",
        )?;
        Ok(())
    }
}

/// The cookie the page keeps the token in, once it has opened with it.
const TOKEN_COOKIE: &str = "mtx_studio";

/// Off loopback, every request carries the token: in the URL (`?token=`),
/// which sets the cookie, or in the cookie.
async fn require_token(
    State(token): State<Option<String>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{StatusCode, header};
    let Some(token) = token else {
        return next.run(request).await;
    };
    let in_query = request
        .uri()
        .query()
        .into_iter()
        .flat_map(|q| q.split('&'))
        .any(|pair| pair == format!("token={token}"));
    let in_cookie = request
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .any(|c| c.trim() == format!("{TOKEN_COOKIE}={token}"));
    if !in_query && !in_cookie {
        return (
            StatusCode::UNAUTHORIZED,
            "mtx studio: open the URL it printed, with its token",
        )
            .into_response();
    }
    let mut response = next.run(request).await;
    if in_query
        && let Ok(cookie) =
            format!("{TOKEN_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict").parse()
    {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    response
}

/// This machine's address on its local network: the one its default
/// route uses (a UDP socket's, connected; nothing is sent).
fn lan_address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    socket.local_addr().ok().map(|a| a.ip())
}

/// A QR code of `text`, for a phone or a tablet's camera, in half blocks.
fn qr(text: &str) -> Option<String> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let width = code.width();
    let dark = |x: i64, y: i64| {
        x >= 0
            && y >= 0
            && (x as usize) < width
            && (y as usize) < width
            && code[(x as usize, y as usize)] == qrcode::Color::Dark
    };
    let mut out = String::new();
    // A quiet zone of two modules, and two rows of modules a line.
    let (from, to) = (-2i64, width as i64 + 2);
    let mut y = from;
    while y < to {
        for x in from..to {
            out.push(match (dark(x, y), dark(x, y + 1)) {
                (true, true) => ' ',
                (true, false) => '▄',
                (false, true) => '▀',
                (false, false) => '█',
            });
        }
        out.push('\n');
        y += 2;
    }
    Some(out)
}

async fn page() -> impl IntoResponse {
    match std::env::var_os("MTX_STUDIO_PAGE") {
        Some(path) => {
            Html(std::fs::read_to_string(path).unwrap_or_else(|e| format!("MTX_STUDIO_PAGE: {e}")))
        }
        None => Html(PAGE.to_string()),
    }
}

async fn asset(axum::extract::Path(path): axum::extract::Path<String>) -> axum::response::Response {
    use axum::http::{StatusCode, header};
    let kind = match path.rsplit('.').next() {
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("html") => "text/html; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    };
    let clean = Path::new(&path)
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    let bytes = if !clean {
        None
    } else if let Some(page) = std::env::var_os("MTX_STUDIO_PAGE") {
        Path::new(&page)
            .parent()
            .and_then(|dir| std::fs::read(dir.join("studio").join(&path)).ok())
    } else {
        ASSETS.get_file(&path).map(|f| f.contents().to_vec())
    };
    match bytes {
        Some(bytes) => ([(header::CONTENT_TYPE, kind)], bytes).into_response(),
        None => (StatusCode::NOT_FOUND, format!("no {path}")).into_response(),
    }
}

async fn ws(upgrade: WebSocketUpgrade, State(studio): State<Arc<Studio>>) -> impl IntoResponse {
    upgrade.on_upgrade(move |socket| connection(socket, studio))
}

/// One page: its requests in, every event out.
async fn connection(socket: WebSocket, studio: Arc<Studio>) {
    let (mut sink, mut stream) = socket.split();
    let mut events = studio.events.subscribe();
    let (replies, mut replies_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let send = tokio::spawn(async move {
        loop {
            let text = tokio::select! {
                Some(reply) = replies_rx.recv() => reply,
                event = events.recv() => match event {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                else => break,
            };
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });
    while let Some(Ok(message)) = stream.next().await {
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(request) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let studio = studio.clone();
        let replies = replies.clone();
        tokio::spawn(async move {
            let seq = request["seq"].as_u64().unwrap_or(0);
            let command = request["command"].as_str().unwrap_or_default().to_string();
            let result = handle(&studio, &command, &request["arguments"]).await;
            let response = match result {
                Ok(body) => json!({
                    "seq": studio.next_seq(), "type": "response", "request_seq": seq,
                    "command": command, "success": true, "body": body,
                }),
                Err(error) => json!({
                    "seq": studio.next_seq(), "type": "response", "request_seq": seq,
                    "command": command, "success": false, "message": format!("{error:#}"),
                    "body": error.downcast_ref::<Rejected>().map(|r| r.body.clone()).unwrap_or(json!({})),
                }),
            };
            let _ = replies.send(response.to_string());
        });
    }
    send.abort();
}

/// What a page opening is told: the workspace, its scenarios and agent.
fn initialize(studio: &Studio) -> Result<Value> {
    Ok(json!({
        "workspace": studio.dir,
        "task": studio.task,
        "files": workspace_files(&studio.dir),
        "scenarios": scenario_names(&studio.dir),
        // What a new page opens: the studio's five-step scenario.
        "defaultScenario": scenario_names(&studio.dir)
            .into_iter()
            .find(|n| n == FIRST_SCENARIO)
            .or_else(|| scenario_names(&studio.dir).into_iter().next()),
        "agent": agent_pick(studio),
        "session": session_state(studio),
    }))
}

async fn handle(studio: &Arc<Studio>, command: &str, args: &Value) -> Result<Value> {
    let str_arg = |name: &str| -> Result<String> {
        args[name]
            .as_str()
            .map(str::to_string)
            .with_context(|| format!("{command} needs `{name}`"))
    };
    match command {
        "initialize" => {
            // A page opening is the time to find out whether the agent can
            // answer at all.
            let warming = studio.clone();
            tokio::task::spawn_blocking(move || warm_agent(&warming));
            initialize(studio)
        }
        "session/history" => Ok(json!({
            "events": studio
                .debug
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|c| c.history())
                .unwrap_or_default(),
        })),
        "composer/history" => Ok(json!({
            "messages": studio.agent.lock().unwrap_or_else(|e| e.into_inner()).history.clone(),
        })),
        "prediction/scenario" => {
            let path = prediction_path(studio, &str_arg("path")?)?;
            Ok(serde_json::to_value(crate::prediction::scenario(&path)?)?)
        }
        "prediction/run" => {
            let path = prediction_path(studio, &str_arg("path")?)?;
            let output = studio
                .dir
                .join("prediction-runs")
                .join(format!("{}.json", uuid::Uuid::new_v4()));
            let parent = output
                .parent()
                .context("prediction output has no parent")?
                .canonicalize()?;
            if !parent.starts_with(&studio.dir) {
                bail!("prediction output must stay inside the workspace");
            }
            let reporting = Arc::clone(studio);
            let report: mtx_grader::forecast::Report =
                Arc::new(move |progress| reporting.prediction_progress(&progress));
            crate::prediction::execute(&path, &output, report).await
        }
        "prediction/read" => {
            let path = prediction_path(studio, &str_arg("path")?)?;
            crate::prediction::read(&path)
        }
        "file/read" => {
            let path = studio.path(&str_arg("path")?)?;
            let text =
                std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
            Ok(json!({ "version": version(&text), "text": text }))
        }
        "file/write" => {
            let rel = str_arg("path")?;
            let path = studio.path(&rel)?;
            let text = str_arg("text")?;
            // Saved over a version the page didn't load: someone else wrote it.
            if let (Some(base), Ok(current)) =
                (args["baseVersion"].as_str(), std::fs::read_to_string(&path))
                && version(&current) != base
            {
                return Err(Rejected {
                    message: "conflict".into(),
                    body: json!({ "conflict": true, "version": version(&current), "text": current }),
                }
                .into());
            }
            if rel.starts_with("predictions/") && rel.ends_with(".json") {
                let plan: mtx_core::prediction::scenario::Scenario = serde_json::from_str(&text)?;
                crate::prediction::validate_scenario(&plan)?;
            }
            if rel.starts_with(&format!("{SCENARIOS}/"))
                && rel.ends_with(".json")
                && let Err(error) = serde_json::from_str::<Scenario>(&text)
            {
                return Err(Rejected {
                    message: format!("{rel} isn't a scenario: {error}"),
                    body: json!({ "diagnostics": [{
                        "file": rel, "line": error.line(), "column": error.column(),
                        "endLine": error.line(), "endColumn": error.column(),
                        "severity": "error", "message": error.to_string(),
                    }] }),
                }
                .into());
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, &text)?;
            if let Ok(modified) = std::fs::metadata(&path).and_then(|m| m.modified()) {
                studio
                    .written
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(path, modified);
            }
            Ok(json!({ "version": version(&text) }))
        }
        "scenario/read" => {
            let name = str_arg("name")?;
            let path = studio.dir.join(SCENARIOS).join(format!("{name}.json"));
            let scenario = Scenario::load(&path).with_context(|| path.display().to_string())?;
            plan_json(studio, &scenario)
        }
        "build" => {
            let studio = studio.clone();
            let built = tokio::task::spawn_blocking(move || {
                let _building = studio.building.lock().unwrap_or_else(|e| e.into_inner());
                build(&studio)
            })
            .await??;
            Ok(built)
        }
        "launch" => launch(studio, args).await,
        "continue" | "pause" | "next" | "terminate" | "setBreakpoints" | "setSpeed" => {
            let control = studio
                .debug
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .context("no session: launch one")?;
            control.command(command, args);
            if command == "continue" {
                studio.event("continued", json!({}));
            }
            Ok(control.status())
        }
        "restart" => {
            let last = {
                let debug = studio.debug.lock().unwrap_or_else(|e| e.into_inner());
                debug.as_ref().map(|c| c.launch.clone())
            };
            let launch_args = last.context("no session to restart")?;
            if let Some(control) = studio
                .debug
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                control.command("terminate", &Value::Null);
            }
            Box::pin(launch(studio, &launch_args)).await
        }
        "agents/list" => Ok(json!({ "selected": agent_pick(studio), "agents": discover_agents() })),
        "agents/select" => {
            let agent = agent_named(&str_arg("agent")?).context("no such agent")?;
            {
                let mut state = studio.agent.lock().unwrap_or_else(|e| e.into_inner());
                state.pick = Some(agent);
                state.model = args["model"]
                    .as_str()
                    .map(str::to_string)
                    .filter(|m| !m.is_empty());
                drop_client(&mut state);
            }
            studio.save_settings()?;
            // Start the new agent now: a sign-in problem shows before the
            // first message, not after it.
            let warming = studio.clone();
            tokio::task::spawn_blocking(move || warm_agent(&warming));
            Ok(agent_pick(studio))
        }
        "composer/send" => {
            let text = str_arg("text")?;
            let context = args["context"].clone();
            let studio = studio.clone();
            let images: Vec<Value> = args["images"].as_array().cloned().unwrap_or_default();
            tokio::task::spawn_blocking(move || compose(&studio, &text, &context, &images)).await?;
            Ok(json!({}))
        }
        // Retry after signing in, with no message to resend: start it again.
        "composer/check" => {
            studio
                .agent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .warm_failed = false;
            let warming = studio.clone();
            tokio::task::spawn_blocking(move || warm_agent(&warming)).await?;
            Ok(json!({}))
        }
        "composer/cancel" => {
            let state = studio.agent.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((client, session)) = &state.client {
                client.cancel(session)?;
            }
            Ok(json!({}))
        }
        other => bail!("unknown command {other}"),
    }
}

fn prediction_path(studio: &Studio, name: &str) -> Result<PathBuf> {
    if name.len() > mtx_core::prediction::TEXT_BYTES_MAX {
        bail!("prediction path is too long");
    }
    let path = studio.path(name)?.canonicalize()?;
    if !path.starts_with(&studio.dir) {
        bail!("prediction file must be inside the workspace");
    }
    Ok(path)
}

/// The workspace's files the page may open: sources and scenarios.
fn workspace_files(dir: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for top in WATCHED {
        walk(dir, &dir.join(top), &mut files);
    }
    files.sort();
    files
}

fn walk(root: &Path, path: &Path, out: &mut Vec<String>) {
    if path.is_file() {
        if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.display().to_string());
        }
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        walk(root, &entry.path(), out);
    }
}

fn scenario_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join(SCENARIOS))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_string_lossy()
                .strip_suffix(".json")
                .map(str::to_string)
        })
        .collect();
    names.sort_by_key(|n| {
        let digits = n.len() - n.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        (
            n[..n.len() - digits].to_string(),
            n[n.len() - digits..].parse::<u64>().unwrap_or(0),
        )
    });
    names
}

/// Push the page any watched file that changed on disk, by the agent or by
/// another editor; not the server's own writes.
async fn watch(studio: Arc<Studio>) {
    let mut seen: HashMap<PathBuf, SystemTime> = HashMap::new();
    let mut first = true;
    loop {
        for rel in workspace_files(&studio.dir) {
            let path = studio.dir.join(&rel);
            let Ok(modified) = std::fs::metadata(&path).and_then(|m| m.modified()) else {
                continue;
            };
            let before = seen.insert(path.clone(), modified);
            if first || before == Some(modified) {
                continue;
            }
            let ours = studio
                .written
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&path)
                .is_some_and(|at| *at == modified);
            if ours {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&path) {
                let by = if studio.agent.lock().unwrap_or_else(|e| e.into_inner()).busy {
                    "agent"
                } else {
                    "disk"
                };
                if by == "agent" {
                    notice::print(NoticeLevel::Info, "The agent edited", &rel);
                }
                studio.event(
                    "file/changed",
                    json!({ "path": rel, "version": version(&text), "text": text, "by": by }),
                );
            }
        }
        first = false;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Build the strategy into `bot.wasm`, streaming the compiler's output and
/// returning its diagnostics, by file and line.
fn build(studio: &Studio) -> Result<Value> {
    studio.output("build", "building the strategy for wasm32-wasip2…");
    let started = Instant::now();
    let mut child = Command::new("cargo")
        .args([
            "build",
            "--release",
            "--lib",
            "--target",
            "wasm32-wasip2",
            "--message-format=json-diagnostic-rendered-ansi",
        ])
        .current_dir(&studio.dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running cargo")?;
    let stderr = child.stderr.take();
    let stdout = child.stdout.take().context("cargo's output")?;
    let child = Mutex::new(child);
    let (finished, finished_rx) = std::sync::mpsc::channel::<()>();
    let progress = std::thread::scope(|scope| -> Result<(Vec<Value>, Option<PathBuf>)> {
        // A build past the limit is killed: its pipes close and the reads
        // below end.
        let child = &child;
        scope.spawn(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                finished_rx.recv_timeout(BUILD_TIMEOUT)
            {
                // Exited between the timeout and the kill: nothing to stop.
                let _ = child.lock().unwrap_or_else(|e| e.into_inner()).kill();
                studio.output(
                    "build",
                    &format!(
                        "error: the build took over {} s and was stopped",
                        BUILD_TIMEOUT.as_secs()
                    ),
                );
            }
        });
        if let Some(stderr) = stderr {
            scope.spawn(|| {
                for line in std::io::BufReader::new(stderr)
                    .lines()
                    .map_while(Result::ok)
                {
                    studio.output("build", &line);
                }
            });
        }
        let mut diagnostics = Vec::new();
        let mut wasm = None;
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match message["reason"].as_str() {
                Some("compiler-message") => {
                    let m = &message["message"];
                    if let Some(rendered) = m["rendered"].as_str() {
                        studio.output("build", rendered);
                    }
                    if let Some(span) = m["spans"]
                        .as_array()
                        .and_then(|s| s.iter().find(|s| s["is_primary"] == json!(true)))
                    {
                        diagnostics.push(json!({
                            "file": span["file_name"],
                            "line": span["line_start"],
                            "column": span["column_start"],
                            "endLine": span["line_end"],
                            "endColumn": span["column_end"],
                            "severity": m["level"],
                            "message": m["message"],
                        }));
                    }
                }
                Some("compiler-artifact") => {
                    if let Some(file) = message["filenames"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .find(|f| f.ends_with(".wasm"))
                    {
                        wasm = Some(PathBuf::from(file));
                    }
                }
                _ => {}
            }
        }
        // The watchdog has nothing left to do; a dropped receiver is fine.
        let _ = finished.send(());
        Ok((diagnostics, wasm))
    });
    let (diagnostics, wasm) = progress?;
    let status = child
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .wait()?;
    let ok = status.success() && wasm.is_some();
    if let (true, Some(wasm)) = (ok, &wasm) {
        std::fs::copy(wasm, studio.dir.join(mtx_grader::wasm::BOT_WASM))?;
        studio.output("build", "built bot.wasm");
    }
    let build_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if ok {
        notice::print(
            NoticeLevel::Success,
            "Built",
            &format!("bot.wasm in {}", seconds(build_ms)),
        );
    } else {
        let errors: Vec<String> = diagnostics
            .iter()
            .filter(|d| d["severity"] == json!("error"))
            .take(3)
            .map(|d| {
                format!(
                    "{}:{}  {}",
                    d["file"].as_str().unwrap_or("?"),
                    d["line"],
                    d["message"].as_str().unwrap_or_default()
                )
            })
            .collect();
        notice::print(NoticeLevel::Error, "Build failed", &errors.join("\n"));
    }
    let built = json!({ "ok": ok, "diagnostics": diagnostics, "build_ms": build_ms });
    studio.event("built", built.clone());
    Ok(built)
}

/// A cargo build of one strategy takes seconds warm and a few minutes cold,
/// fetching and compiling the SDK; fifteen minutes is a stuck build.
const BUILD_TIMEOUT: Duration = Duration::from_secs(900);

/// `ms` as seconds, to a tenth.
fn seconds(ms: u64) -> String {
    format!("{:.1} s", ms as f64 / 1000.0)
}

/// Build when the strategy changed since `bot.wasm`, waiting for a build
/// already running. `None` when nothing needed building.
fn build_if_stale(studio: &Studio) -> Result<Option<Value>> {
    let _building = studio.building.lock().unwrap_or_else(|e| e.into_inner());
    if !stale(&studio.dir) {
        return Ok(None);
    }
    build(studio).map(Some)
}

/// The stages a Play goes through before its first step, as the page and
/// the terminal show them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Building,
    Built,
    Starting,
    Started,
    Failed,
}

impl Stage {
    fn as_str(self) -> &'static str {
        match self {
            Stage::Building => "building",
            Stage::Built => "built",
            Stage::Starting => "starting",
            Stage::Started => "started",
            Stage::Failed => "failed",
        }
    }
}

/// The one Play allowed between its request and its session; released when
/// dropped, whichever way the launch ends.
struct Launching<'a>(&'a AtomicBool);

impl<'a> Launching<'a> {
    fn take(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Launching(flag))
    }
}

impl Drop for Launching<'_> {
    fn drop(&mut self) {
        let was = self.0.swap(false, Ordering::AcqRel);
        assert!(was, "a launch guard releases a taken flag");
    }
}

/// Whether the strategy changed since `bot.wasm` was built.
fn stale(dir: &Path) -> bool {
    let built = std::fs::metadata(dir.join(mtx_grader::wasm::BOT_WASM)).and_then(|m| m.modified());
    let Ok(built) = built else {
        return true;
    };
    let mut files = Vec::new();
    walk(dir, &dir.join("src"), &mut files);
    files.push("Cargo.toml".into());
    files.iter().any(|f| {
        std::fs::metadata(dir.join(f))
            .and_then(|m| m.modified())
            .is_ok_and(|m| m > built)
    })
}

/// Start a session on a scenario: build if the strategy changed, then play
/// it in the grader, stopping where the page asked.
async fn launch(studio: &Arc<Studio>, args: &Value) -> Result<Value> {
    let Some(_launching) = Launching::take(&studio.launching) else {
        bail!("a session is starting: wait for it");
    };
    let launched = Instant::now();
    if let Some(control) = studio
        .debug
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        && !control.finished()
    {
        bail!("a session is running: terminate it first");
    }
    let name = args["scenario"]
        .as_str()
        .context("launch needs `scenario`")?
        .to_string();
    let path = studio.dir.join(SCENARIOS).join(format!("{name}.json"));
    let scenario = Scenario::load(&path).with_context(|| path.display().to_string())?;
    let snapshot = crate::bot::snapshot_for(&studio.snapshot, &scenario.symbol)?;
    prepare(studio, launched).await?;
    notice::print(
        NoticeLevel::Info,
        &format!("Playing {name}"),
        &scenario.description,
    );
    let control = Arc::new(Control::new(args, studio.clone(), launched));
    *studio.debug.lock().unwrap_or_else(|e| e.into_inner()) = Some(control.clone());
    let studio = studio.clone();
    // Its own thread and runtime: the grader's session isn't `Send`, and the
    // observer blocks a worker while the page decides.
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                control.finish();
                studio.event("terminated", json!({ "error": format!("{error:#}") }));
                return;
            }
        };
        let logs = studio.dir.join("target/mtx-studio-logs");
        let _ = std::fs::create_dir_all(&logs);
        let keys = mtx_grader::keys::SessionKeys::random();
        let report = runtime.block_on(async {
            tokio::select! {
                biased;
                () = control.cancel.notified() => None,
                report = grade::grade(GradeOptions {
                    snapshot_dir: &snapshot,
                    bot_dir: &studio.dir,
                    scenarios: std::slice::from_ref(&scenario),
                    log_dir: &logs,
                    jobs: 1,
                    first_bot_user: 0,
                    reference_dir: None,
                    informed: None,
                    anchor_jobs: 1,
                    regimes: None,
                    stop_on_disqualify: false,
                    detail_dir: None,
                    annotations: None,
                    components_only: true,
                    trusted: false,
                    observer: Some(control.clone() as Arc<dyn StepObserver>),
                    keys: &keys,
                    scoring_sessions: false,
                    host: None,
                    anchors_from: None,
                }) => Some(report),
            }
        });
        let body = match report {
            // Ended from the page: at the step it was on.
            None => json!({
                "scenario": scenario.name,
                "terminated": true,
                "k": control.lock().k,
            }),
            Some(Ok(report)) => {
                let result = &report.scenarios[0];
                json!({
                    "scenario": scenario.name,
                    "pnl_usd": result.session.pnl_usd,
                    "bound_pnl_usd": result.bound_pnl_usd,
                    "reference_pnl_usd": scenario.reference_pnl_usd,
                    "disqualified": result.disqualified,
                    "stopped": result.session.turns.stopped,
                    "not_graded": report.not_graded,
                })
            }
            Some(Err(error)) => json!({ "error": format!("{error:#}") }),
        };
        let usd = |v: &Value| {
            v.as_f64().map(|v| {
                if v < 0.0 {
                    format!("−${:.2}", -v)
                } else {
                    format!("+${v:.2}")
                }
            })
        };
        match (&body["error"], &body["terminated"]) {
            (Value::String(error), _) => notice::print(
                NoticeLevel::Error,
                &format!("{} failed", scenario.name),
                error,
            ),
            (_, Value::Bool(true)) => notice::print(
                NoticeLevel::Warning,
                &format!("{} stopped", scenario.name),
                &format!("at step {}", body["k"].as_u64().map_or(0, |k| k + 1)),
            ),
            _ => notice::print(
                if body["disqualified"].is_null() {
                    NoticeLevel::Success
                } else {
                    NoticeLevel::Error
                },
                &format!(
                    "{} {}",
                    scenario.name,
                    usd(&body["pnl_usd"]).unwrap_or_default()
                ),
                &[
                    Some(format!(
                        "bound ${:.2}",
                        body["bound_pnl_usd"].as_f64().unwrap_or(0.0)
                    )),
                    usd(&body["reference_pnl_usd"]).map(|r| format!("reference {r}")),
                    body["disqualified"]
                        .as_str()
                        .map(|d| format!("disqualified: {d}")),
                    body["stopped"]
                        .as_str()
                        .map(|s| format!("the strategy stopped: {s}")),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n"),
            ),
        }
        control.event("terminated", body);
        control.finish();
    });
    Ok(json!({ "scenario": name }))
}

/// Build if the strategy changed, saying so to the page as it goes, up to
/// the session's start.
async fn prepare(studio: &Arc<Studio>, launched: Instant) -> Result<()> {
    if stale(&studio.dir) {
        studio.progress(Stage::Building, launched, json!({}));
    }
    let builder = studio.clone();
    let built = tokio::task::spawn_blocking(move || build_if_stale(&builder)).await??;
    match built {
        Some(built) if built["ok"] != json!(true) => {
            studio.progress(Stage::Failed, launched, json!({ "reason": "build" }));
            bail!("the strategy doesn't build: see the build output");
        }
        Some(built) => studio.progress(
            Stage::Built,
            launched,
            json!({ "cached": false, "build_ms": built["build_ms"] }),
        ),
        None => studio.progress(Stage::Built, launched, json!({ "cached": true })),
    }
    studio.progress(Stage::Starting, launched, json!({}));
    Ok(())
}

/// A debug session's controls, shared by the page's requests and the
/// grader's observer, which blocks on them.
struct Control {
    /// When its Play was asked for: the page's and the terminal's timings.
    launched: Instant,
    state: Mutex<ControlState>,
    wake: Condvar,
    studio: Arc<Studio>,
    /// What `launch` was asked: `restart` asks it again.
    launch: Value,
    /// Fired by `terminate`: the session's runtime drops the grader's future,
    /// which stops its surfnet and its bot.
    cancel: tokio::sync::Notify,
    /// The session's RPC: its transactions' explorer links read from it.
    rpc: Mutex<Option<String>>,
    /// The session's chain once it's over, kept so its RPC stays up for the
    /// explorer until the next session replaces this one.
    world: Mutex<Option<Box<dyn std::any::Any + Send>>>,
}

#[derive(Debug, Clone, PartialEq)]
enum Mode {
    Running,
    /// Stopped at a step, waiting for the page.
    Stopped,
    /// Stop after the next step.
    Step,
    /// Stop at the next step there is.
    Pause,
    /// Run out the session without stopping or reporting.
    Terminating,
    Finished,
}

struct ControlState {
    mode: Mode,
    /// The strategy has started: before, the market is still being set up.
    started: bool,
    /// The session's events so far, for a page that reloads: `started`,
    /// each `step`, each `stopped`, `terminated`.
    history: Vec<Value>,
    breakpoints: Breakpoints,
    ms_per_step: u64,
    stop_on_entry: bool,
    /// The last step seen.
    k: Option<u64>,
}

#[derive(Default)]
struct Breakpoints {
    steps: Vec<u64>,
    on_orders: bool,
    on_fill: bool,
    on_trap: bool,
}

impl Breakpoints {
    fn from(args: &Value) -> Self {
        Self {
            steps: args["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .collect(),
            on_orders: args["onOrders"] == json!(true),
            on_fill: args["onFill"] == json!(true),
            on_trap: args["onTrap"] == json!(true),
        }
    }
}

impl Control {
    fn new(args: &Value, studio: Arc<Studio>, launched: Instant) -> Self {
        Self {
            launched,
            state: Mutex::new(ControlState {
                mode: Mode::Running,
                started: false,
                history: Vec::new(),
                breakpoints: Breakpoints::from(&args["breakpoints"]),
                ms_per_step: args["msPerStep"].as_u64().unwrap_or(0),
                stop_on_entry: args["stopOnEntry"] == json!(true),
                k: None,
            }),
            wake: Condvar::new(),
            studio,
            launch: args.clone(),
            cancel: tokio::sync::Notify::new(),
            rpc: Mutex::new(None),
            world: Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ControlState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn command(&self, command: &str, args: &Value) {
        let mut state = self.lock();
        if state.mode == Mode::Finished {
            return;
        }
        match command {
            "continue" => state.mode = Mode::Running,
            "next" => state.mode = Mode::Step,
            "pause" if state.mode == Mode::Running => state.mode = Mode::Pause,
            "terminate" => {
                state.mode = Mode::Terminating;
                self.cancel.notify_one();
            }
            "setBreakpoints" => state.breakpoints = Breakpoints::from(args),
            "setSpeed" => state.ms_per_step = args["msPerStep"].as_u64().unwrap_or(0),
            _ => {}
        }
        self.wake.notify_all();
    }

    fn status(&self) -> Value {
        let state = self.lock();
        json!({
            "state": match state.mode {
                Mode::Stopped => "stopped",
                Mode::Terminating | Mode::Finished => "terminated",
                Mode::Running | Mode::Step | Mode::Pause if !state.started => "starting",
                Mode::Running | Mode::Step | Mode::Pause => "running",
            },
            "k": state.k,
            "msPerStep": state.ms_per_step,
        })
    }

    /// Send an event to the page, and keep it for `session/history`.
    fn event(&self, event: &str, body: Value) {
        self.lock()
            .history
            .push(json!({ "event": event, "body": body }));
        self.studio.event(event, body);
    }

    fn history(&self) -> Vec<Value> {
        self.lock().history.clone()
    }

    fn finished(&self) -> bool {
        self.lock().mode == Mode::Finished
    }

    fn finish(&self) {
        self.lock().mode = Mode::Finished;
        self.wake.notify_all();
    }

    /// Stop, tell the page, and wait for it to say go.
    fn stop(
        &self,
        mut state: std::sync::MutexGuard<'_, ControlState>,
        reason: &str,
        k: Option<u64>,
    ) {
        state.mode = Mode::Stopped;
        let body = json!({ "reason": reason, "k": k });
        state
            .history
            .push(json!({ "event": "stopped", "body": body }));
        self.studio.event("stopped", body);
        while state.mode == Mode::Stopped {
            state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl StepObserver for Control {
    fn rpc(&self, url: &str) {
        *self.rpc.lock().unwrap_or_else(|e| e.into_inner()) = Some(url.to_string());
    }

    fn keep(&self, world: Box<dyn std::any::Any + Send>) {
        *self.world.lock().unwrap_or_else(|e| e.into_inner()) = Some(world);
    }

    fn started(&self, session: &Session, printed: &[String], failed: Option<&str>) {
        *self
            .studio
            .start_mark
            .lock()
            .unwrap_or_else(|e| e.into_inner()) =
            Some((session.symbol.clone(), session.start_mark));
        self.lock().started = true;
        self.studio.progress(
            Stage::Started,
            self.launched,
            json!({ "steps": session.steps }),
        );
        let since_play_ms = u64::try_from(self.launched.elapsed().as_millis()).unwrap_or(u64::MAX);
        notice::print(
            NoticeLevel::Info,
            "Market started",
            &format!("{} after Play", seconds(since_play_ms)),
        );
        let rpc = self.rpc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.event(
            "started",
            json!({ "session": session_json(session), "printed": printed, "failed": failed, "rpc": rpc }),
        );
        let state = self.lock();
        if state.stop_on_entry && state.mode == Mode::Running {
            self.stop(state, "entry", None);
        }
    }

    fn step(&self, trace: &StepTrace) {
        let mut state = self.lock();
        if state.mode == Mode::Terminating {
            return;
        }
        let k = trace.market.k;
        state.k = Some(k);
        drop(state);
        self.event("step", trace_json(trace));
        let state = self.lock();
        let b = &state.breakpoints;
        let trapped = trace
            .failed
            .as_deref()
            .is_some_and(|f| f.starts_with("trapped"));
        let hit = b.steps.contains(&(k + 1))
            || (b.on_orders && !trace.intents.is_empty())
            || (b.on_fill
                && trace.sent.iter().any(|(a, r)| {
                    r.landed() && !matches!(a, Action::Book(mtx_kit::BookAction::CancelAll))
                }))
            || (b.on_trap && trapped);
        match state.mode {
            Mode::Step => self.stop(state, "step", Some(k)),
            Mode::Pause => self.stop(state, "pause", Some(k)),
            Mode::Running if hit => {
                self.stop(state, if trapped { "trap" } else { "breakpoint" }, Some(k))
            }
            Mode::Running if state.ms_per_step > 0 => {
                let pace = Duration::from_millis(state.ms_per_step);
                // Paced: a pause or a step arriving meanwhile still stops here.
                let (state, _) = self
                    .wake
                    .wait_timeout(state, pace)
                    .unwrap_or_else(|e| e.into_inner());
                match state.mode {
                    Mode::Pause => self.stop(state, "pause", Some(k)),
                    Mode::Step => self.stop(state, "step", Some(k)),
                    Mode::Running | Mode::Stopped | Mode::Terminating | Mode::Finished => {}
                }
            }
            // Unpaced and no breakpoint hit, or not running: nothing to wait for.
            Mode::Running | Mode::Stopped | Mode::Terminating | Mode::Finished => {}
        }
    }
}

fn session_json(s: &Session) -> Value {
    json!({
        "symbol": s.symbol,
        "steps": s.steps,
        "slots_per_step": s.slots_per_step,
        "start_slot": s.start_slot,
        "end_slot": s.end_slot,
        "start_mark": s.start_mark,
        "start_oracle": s.start_oracle,
        "cap": s.cap,
        "max_drawdown": s.max_drawdown,
        "vars": s.vars,
    })
}

fn side(side: Side) -> &'static str {
    match side {
        Side::Bid => "bid",
        Side::Ask => "ask",
    }
}

fn intent_json(intent: &Intent) -> Value {
    match intent {
        Intent::Target {
            position,
            execution,
        } => json!({
            "kind": "target", "position": position,
            "slice": execution.slice, "maxPerStep": execution.max_per_step,
            "slippageBps": execution.slippage_bps,
        }),
        Intent::Quote { bid, ask, size } => {
            json!({ "kind": "quote", "bid": bid, "ask": ask, "size": size })
        }
        Intent::Market {
            side: s,
            size,
            limit,
        } => json!({ "kind": "market", "side": side(*s), "size": size, "limit": limit }),
        Intent::Limit {
            side: s,
            price,
            size,
        } => json!({ "kind": "limit", "side": side(*s), "price": price, "size": size }),
        Intent::CancelAll => json!({ "kind": "cancelAll" }),
        // What the studio doesn't draw yet, as the kit writes it.
        other => json!({ "kind": "other", "text": format!("{other:?}") }),
    }
}

fn action_json(action: &Action) -> Value {
    match action {
        Action::Book(mtx_kit::BookAction::Market {
            side: s,
            size,
            limit,
        }) => json!({ "kind": "market", "side": side(*s), "size": size, "limit": limit }),
        Action::Book(mtx_kit::BookAction::Limit {
            side: s,
            price,
            size,
        }) => json!({ "kind": "limit", "side": side(*s), "price": price, "size": size }),
        Action::Book(mtx_kit::BookAction::PostOnly {
            side: s,
            price,
            size,
        }) => json!({
            "kind": "limit", "side": side(*s), "price": price, "size": size, "postOnly": true,
        }),
        Action::Book(mtx_kit::BookAction::CancelAll) => json!({ "kind": "cancelAll" }),
        other => json!({ "kind": "other", "text": format!("{other:?}") }),
    }
}

/// A step's trace, as the `step` event carries it.
fn trace_json(trace: &StepTrace) -> Value {
    let m = &trace.market;
    json!({
        "k": m.k,
        "steps": trace.steps,
        "market": {
            "k": m.k, "slot": m.slot, "last": m.last,
            "steps_left": m.steps_left, "slots_left": m.slots_left,
            "mark": m.mark, "oracle": m.oracle, "index": m.index,
            "best_bid": m.best_bid, "best_ask": m.best_ask,
            "position": { "size": m.position.size, "entry_usd": m.position.entry_usd },
            "cap": m.cap, "max_drawdown": m.max_drawdown,
            "resting_bids": m.resting_bids, "resting_asks": m.resting_asks,
            "pnl": m.pnl, "peak_pnl": m.peak_pnl, "drawdown": m.drawdown,
        },
        "printed": trace.printed,
        "failed": trace.failed,
        "intents": trace.intents.iter().map(intent_json).collect::<Vec<_>>(),
        "notes": trace.notes,
        "sent": trace.sent.iter().map(|(a, r)| json!({
            "action": action_json(a),
            "ok": r.landed(),
            // Held, to land in a later step: not a failure.
            "pending": matches!(r, mtx_kit::SendState::Submitted(_) | mtx_kit::SendState::Delayed),
            "error": r.reason(),
            "signature": match r {
                mtx_kit::SendState::Landed(signature) | mtx_kit::SendState::Submitted(signature) => Some(signature.as_str()),
                mtx_kit::SendState::Failed { signature, .. } => signature.as_deref(),
                _ => None,
            },
        })).collect::<Vec<_>>(),
        "fuel": trace.fuel,
        "rpc_calls": trace.rpc_calls,
        // As the session measured it at this step, before the strategy's
        // turn: `position_change` is what filled during the step before.
        "account": trace.account.map(|a| json!({
            "value_usd": a.value_usd,
            "pnl_usd": a.pnl_usd,
            "drawdown_usd": a.drawdown_usd,
            "position": a.position,
            "position_change": a.position_change,
            "level_usd": a.level_usd,
            // With the scenario's `impact`: how far trades have the book
            // from the scenario's level.
            "impact_bps": a.impact_bps,
            // What traded on the market since the step before, between
            // anyone: the candles' highs, lows and volume.
            "trades": a.trades,
        })),
    })
}

/// Where a session is, for a page that loads or reloads.
fn session_state(studio: &Studio) -> Value {
    let debug = studio.debug.lock().unwrap_or_else(|e| e.into_inner());
    let Some(control) = debug.as_ref() else {
        return json!({ "state": "idle" });
    };
    let mut status = control.status();
    status["scenario"] = control.launch["scenario"].clone();
    if status["state"] != json!("terminated") {
        status["breakpoints"] = control.launch["breakpoints"].clone();
    }
    status
}

/// A scenario as the market panel draws it before a session: its plan in
/// steps, on the axis a session's steps share.
fn plan_json(studio: &Studio, scenario: &Scenario) -> Result<Value> {
    const SLOTS_PER_STEP: u64 = 2;
    // The last session's start, when it traded this market.
    let measured = studio
        .start_mark
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .filter(|(symbol, _)| *symbol == scenario.symbol)
        .map(|(_, mark)| mark);
    let snapshot = mtx_grader::snapshot::holding(&studio.snapshot, &scenario.symbol)
        .and_then(|dir| mtx_grader::snapshot::Manifest::load(&dir).ok())
        .and_then(|m| m.mark_of(&scenario.symbol));
    let start = measured.or(snapshot).unwrap_or(100.0);
    let steps = scenario.duration_slots.div_ceil(SLOTS_PER_STEP);
    let plan: Vec<Value> = (0..steps)
        .map(|k| {
            let at = (k + 1) * SLOTS_PER_STEP;
            let level = mtx_grader::making::level_at(&scenario.path, at);
            json!({ "k": k, "mark_usd": start * (1.0 + level / 100.0), "level_pct": level })
        })
        .collect();
    let takers: Vec<Value> = scenario
        .making
        .iter()
        .flat_map(|m| m.takers.iter())
        .chain(scenario.tape.iter())
        .map(|t| {
            json!({
                "k": (t.slot / SLOTS_PER_STEP).saturating_sub(1),
                "side": serde_json::to_value(t.side).unwrap_or_default(),
                "size": t.size,
            })
        })
        .collect();
    Ok(json!({
        "scenario": serde_json::to_value(scenario)?,
        "steps": steps,
        "slots_per_step": SLOTS_PER_STEP,
        "start_mark_usd": start,
        // Before a session has played, the snapshot's mark: a session starts
        // a few cents from it.
        "start_mark_estimated": measured.is_none(),
        "plan": plan,
        "takers": takers,
    }))
}

#[derive(Default)]
struct AgentState {
    pick: Option<Agent>,
    model: Option<String>,
    client: Option<(Arc<AgentClient>, String)>,
    /// A turn is running: files changing now are the agent's.
    busy: bool,
    /// The conversation, for a page that reloads: each message and tool
    /// call as the page last saw it.
    history: Vec<Value>,
    /// The next message's number.
    messages: u64,
    /// Whether the agent takes images in a prompt (ACP's
    /// `promptCapabilities.image`), once it has started.
    images: bool,
    /// Whether this client has had the studio's primer, sent with the
    /// first prompt it answers.
    primed: bool,
    /// A start ahead of the first message failed and said so: pages
    /// opening again don't repeat it until someone asks.
    warm_failed: bool,
}

/// Forget the agent's process: the next prompt starts a new one.
fn drop_client(state: &mut AgentState) {
    state.client = None;
    state.primed = false;
    state.warm_failed = false;
}

fn agent_id(agent: Agent) -> &'static str {
    match agent {
        Agent::ClaudeCode => "claude-code",
        Agent::Codex => "codex",
    }
}

fn agent_named(id: &str) -> Option<Agent> {
    clap::ValueEnum::value_variants()
        .iter()
        .copied()
        .find(|agent| agent_id(*agent) == id)
}

fn agent_pick(studio: &Studio) -> Value {
    let state = studio.agent.lock().unwrap_or_else(|e| e.into_inner());
    json!({ "agent": state.pick.map(agent_id), "model": state.model, "busy": state.busy })
}

/// The coding agents this machine can run, and whether each is ready.
fn discover_agents() -> Vec<Value> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    <Agent as clap::ValueEnum>::value_variants()
        .iter()
        .copied()
        .map(|agent| {
            // Each agent is mtx's own (`mtx claude-acp`, `mtx codex-acp`):
            // it needs the harness's command, not an adapter or Node.
            let installed = agent.installed();
            let (key, login, cli, models): (&str, PathBuf, &str, &[&str]) = match agent {
                Agent::ClaudeCode => (
                    "ANTHROPIC_API_KEY",
                    home.join(".claude"),
                    "claude",
                    &[
                        "claude-opus-5-5",
                        "claude-sonnet-5-5",
                        "claude-fable-5-1",
                        "claude-haiku-5-5",
                    ],
                ),
                Agent::Codex => (
                    "OPENAI_API_KEY",
                    home.join(".codex/auth.json"),
                    "codex",
                    &[],
                ),
            };
            let authenticated = std::env::var_os(key).is_some() || login.exists();
            let available = installed && authenticated;
            let reason = if !installed {
                Some(format!(
                    "install {}: the `{cli}` command isn't on your PATH",
                    agent.name()
                ))
            } else if !authenticated {
                Some(format!("set {key}, or run `{cli}` once to log in"))
            } else {
                None
            };
            json!({
                "id": agent_id(agent),
                "name": agent.name(),
                "available": available,
                "reason": reason,
                "adapter": format!("mtx {}", agent.subcommand()),
                "via": if installed { "builtin" } else { "missing" },
                "models": std::iter::once(json!({ "id": "", "name": "default" }))
                    .chain(models.iter().map(|m| json!({ "id": m, "name": m })))
                    .collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// What the agent is told about the workspace, before the first prompt.
fn primer(studio: &Studio) -> String {
    let mtx = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "mtx".into());
    format!(
        r#"You are working in an mtx studio workspace, {dir}: a trading strategy for the machine-trading bench, and the market scenarios it plays. The person sees the studio's page: an editor on these files, a chart of the scenario, and the session step by step when they press Play.

The strategy is a Rust crate (src/lib.rs) on mtx-kit, built into a WebAssembly component: a `#[derive(Clone, Copy, Default)]` struct that is its own state (what it remembers between steps, a plain value), with `impl Strategy` (`use mtx_kit::prelude::*;`): `type Watch = Perp;` (what it reads: one perp; several things go in a `mtx_kit::watches!` struct), `start(&mut self, &Session) -> Result<PerpId, Unresolved>`, `step(&mut self, &Now, &Perp, &mut Intents)`, and an optional `end`, exported with `mtx_kit::export!(MyStrategy)`. A strategy names the market it trades: `start` finds it by its id in the mandate's universe (`let spcx = session.perp("phoenix:perp:SPCX")?;`, the scenario's instrument), keeps what it needs (`spcx.mark_at_start()?`, `spcx.cap`, `spcx.symbol`) and returns `Ok(spcx.id)` (a `PerpId`), where its watch is; a session without that market is refused before the first step, so when a scenario's instrument changes, the name in `start` changes with it. Everything is in exact units: sizes in lots (`Size`, `Position`; `Position::FLAT`, `size.half()`), prices in ticks (`Price`; `perp.mark_fine` for finer signals), money in micro-USD (`Money`, `Pnl`); `spcx.units(..)` and `spcx.at_price(..)` convert a parameter written in units or dollars, once, in `start`. `step` reads the perp (`perp.mark`, `perp.oracle`, `perp.best_bid`, `perp.best_ask`, `perp.position`, `perp.cap`, `perp.flat()`, `perp.long()`; `perp.mark.below(reference, pct(1))`) and the step (`now.step`, `now.slot`, `now.pnl`, `now.drawdown_room()`, `now.is_last()`), and fills the intents, each placed on its market with `intents.on(perp)`, which offers what a perp takes: `intents.on(perp).target(position)`, `.buy(size, limit)`, `.sell(..)`, `.bid(price, size)`, `.ask(..)`, `.quote(bid, ask, size)`, `.cancel_all()` (a pool's `intents.on(pool)` offers swaps instead, so a swap on a perp doesn't compile). Each line is cut to the cap as it is added and what the call returns is what will be sent; a refused line is logged, with nothing to handle. `mtx_kit::log` shows in the session's log, and `perp.show_price(..)` and `perp.show(..)` print in the market's units. The guide: https://lgalabru.github.io/machine-trading/guides/bots/writing-a-bot.html

Scenarios are JSON files in scenarios/, one market session each (the {task} task's format):
- `name` (the file's name, without .json), `description` (one plain sentence of what happens), `symbol`: the market, a Phoenix perp. The ones a session can move, at their price: {marks}. Use the ticker the person means when it's there (NVDA for an NVIDIA chart), and set the mandate's instrument to match (`phoenix:perp:NVDA`). A session starts at that market's real price.
- `duration_slots`: the session's length. A step is 2 slots: 10 slots is 5 steps.
- `path`: waypoints `{{"slot": s, "level_pct": p}}`. At slot s the market starts to move to p% from its starting mark (-3.0 is 3% below it, 0.0 back to the start), and holds there until the next waypoint.
- Phoenix moves its price at most 4% at once: a move larger than that lands in parts, one 4% step every 2 slots. The next waypoint must start after the move ends: at or after slot s + 2 * ceil(|move| / 4%) + 1. From 0% to +5% at slot 5 takes 2 steps, so the next waypoint starts at slot 10 or later.
- `mandate`: its instrument is `phoenix:perp:<symbol>`; keep `max_drawdown_usd` (the loss limit) as it is. `max_position` is the position cap, in units of the market: the account holds $10,000 of collateral, so size the cap to about $10,000 of the market at its price above: about 70 SPCX, 5 ETH, 0.15 BTC. Sizes in a strategy are in those units too: a rule like "trade only when the change is at least 1 unit" never trades BTC; size it from the cap (`perp.cap`, in lots) instead.
- After writing or changing a scenario, check it: `{mtx} scenario check scenarios/<name>.json`. It says what's wrong and how to fix it. The studio also checks every scenario you touched when your turn ends, and sends you its problems.

To try the strategy yourself: `{mtx} bot run --bot {dir} --scenario scenarios/<name>.json`. It builds, plays one session, and prints what the strategy printed and its PnL (and `--debug --auto 0` for every step). The person can also press Play on the page.

When a message carries an image, the image is the market the person means, even when they say "this scenario": the page's open scenario is only context.

When you're asked about a situation (a market described, or a screenshot of a chart):
1. Reproduce it as a new scenario, named after it: a chart of NVDA falling into earnings is `nvda-earnings-selloff`, and its description names NVDA and the day. Copy the chart, not its gist: read the line at 20 to 40 points along the session (the opening move, each leg and bounce, the low, where it closes) and make each a waypoint, with each level as the chart has it. The sizes are the chart's: read them off its price axis; when it has none, find the day's real move (the ticker's open, low and close; search the web if you can) and scale the line to it. Say where the numbers came from. Check the scenario. The page switches to it when you create it.
2. Run the current strategy on it, then change src/lib.rs for it, run it again, and run it on the other scenarios to show what the change costs there.
3. Teach as you answer: the person wants to understand the market, not just get a bot. Open with what the chart shows and why markets do that (who is selling, why bounces fail, what an earnings date does to positioning), in plain words with the chart's own numbers. Then the idea that trades it and why it works here; what the strategy made, step by step at the moments that matter; when the same idea loses (the day that looks like this and isn't). Keep changes small and explained; each message may carry the page's context (the open file, the scenario, the step on screen, the last build's errors).

{prediction}"#,
        prediction = include_str!("studio/prediction-authoring.md"),
        dir = studio.dir.display(),
        task = studio.task,
        marks = held_marks(&studio.snapshot),
    )
}

/// Each market a session can move and its price, for the agent: `NVDA $159`.
fn held_marks(task_snapshot: &Path) -> String {
    mtx_grader::snapshot::held_symbols(task_snapshot)
        .iter()
        .filter_map(|symbol| {
            let dir = mtx_grader::snapshot::holding(task_snapshot, symbol)?;
            let mark = mtx_grader::snapshot::Manifest::load(&dir)
                .ok()?
                .mark_of(symbol)?;
            Some(format!("{symbol} ${mark:.2}"))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The workspace's scenario files, and when each last changed.
fn scenario_times(dir: &Path) -> HashMap<String, Option<SystemTime>> {
    workspace_files(dir)
        .into_iter()
        .filter(|name| {
            (name.starts_with("scenarios/") || name.starts_with("predictions/"))
                && name.ends_with(".json")
        })
        .map(|name| {
            let modified = std::fs::metadata(dir.join(&name))
                .and_then(|m| m.modified())
                .ok();
            (name, modified)
        })
        .collect()
}

/// The scenarios a turn wrote that don't load, and why.
fn broken_scenarios(
    dir: &Path,
    before: &HashMap<String, Option<SystemTime>>,
) -> Vec<(String, String)> {
    scenario_times(dir)
        .into_iter()
        .filter(|(name, at)| before.get(name) != Some(at))
        .filter_map(|(name, _)| {
            let path = dir.join(&name);
            let checked = if name.starts_with("predictions/") {
                crate::prediction::scenario(&path).map(|_| ())
            } else {
                Scenario::load(&path)
                    .map(|_| ())
                    .map_err(anyhow::Error::from)
            };
            checked.err().map(|error| (name, format!("{error:#}")))
        })
        .collect()
}

/// How many times the studio sends a turn's broken scenarios back to the
/// agent before leaving them to the person.
const SCENARIO_FIXES: usize = 2;

/// Record a composer event, and send it: a message's chunks land on the
/// message with its `id`, a tool call's updates on the call with its.
fn composer_event(studio: &Studio, event: &str, body: Value) {
    {
        let mut state = studio.agent.lock().unwrap_or_else(|e| e.into_inner());
        let id = body["id"].clone();
        match state
            .history
            .iter_mut()
            .rev()
            .find(|m| m["id"] == id && m["kind"] == json!(event))
        {
            Some(entry) if event == "composer/message" => {
                let text = format!(
                    "{}{}",
                    entry["text"].as_str().unwrap_or_default(),
                    body["text"].as_str().unwrap_or_default()
                );
                entry["text"] = json!(text);
                entry["done"] = body["done"].clone();
            }
            Some(entry) => {
                let kind = entry["kind"].clone();
                *entry = body.clone();
                entry["kind"] = kind;
            }
            None => {
                let mut entry = body.clone();
                entry["kind"] = json!(event);
                state.history.push(entry);
            }
        }
    }
    studio.event(event, body);
}

fn next_message_id(studio: &Studio) -> String {
    let mut state = studio.agent.lock().unwrap_or_else(|e| e.into_inner());
    state.messages += 1;
    format!("m{}", state.messages)
}

/// One prompt to the agent, its reply streamed to the page. `images` are
/// pasted screenshots, `{mimeType, data}` (base64), sent as ACP image
/// blocks. Scenarios the turn breaks go back to the agent to fix.
fn compose(studio: &Studio, text: &str, context: &Value, images: &[Value]) {
    let first_line: String = text
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(100)
        .collect();
    let name = studio
        .agent
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pick
        .unwrap_or(Agent::ClaudeCode)
        .name();
    let shots = if images.is_empty() {
        String::new()
    } else {
        format!(
            " (and {} image{})",
            images.len(),
            if images.len() == 1 { "" } else { "s" }
        )
    };
    notice::print(
        NoticeLevel::Info,
        &format!("Asked {name}{shots}"),
        &first_line,
    );
    let user = next_message_id(studio);
    composer_event(
        studio,
        "composer/message",
        json!({ "id": user, "role": "user", "text": text, "done": true, "images": images.len() }),
    );
    // Every message ends with an answer or an error under it.
    if let Err(error) = converse(studio, text, context, images) {
        report_agent_error(studio, Some(&user), &error);
    }
}

/// The agent's turn on a message, and the turns fixing the scenarios it
/// broke.
fn converse(studio: &Studio, text: &str, context: &Value, images: &[Value]) -> Result<()> {
    let (client, session, first) = {
        let mut state = studio.agent.lock().unwrap_or_else(|e| e.into_inner());
        if state.busy {
            bail!("the agent is still answering: cancel it first");
        }
        let pick = state.pick.unwrap_or(Agent::ClaudeCode);
        if state.client.is_none() {
            studio.output("agent", &format!("starting {}…", pick.name()));
            let started = start_client(studio, pick, state.model.as_deref())?;
            state.images = started.images;
            state.client = Some((started.client, started.session));
        }
        let first = !state.primed;
        state.primed = true;
        if !images.is_empty() && !state.images {
            bail!(
                "{} doesn't take images here: describe the chart instead",
                pick.name()
            );
        }
        state.busy = true;
        let (client, session) = state
            .client
            .as_ref()
            .map(|(c, s)| (c.clone(), s.clone()))
            .unwrap_or_else(|| unreachable!());
        (client, session, first)
    };
    let mut text = prompt_text(text, context);
    if first {
        text = format!("{}\n\n{text}", primer(studio));
    }
    let mut blocks = vec![json!({ "type": "text", "text": text })];
    blocks.extend(images.iter().map(
        |image| json!({ "type": "image", "mimeType": image["mimeType"], "data": image["data"] }),
    ));
    let mut before = scenario_times(&studio.dir);
    run(studio, &client, &session, blocks)?;
    for _ in 0..SCENARIO_FIXES {
        let broken = broken_scenarios(&studio.dir, &before);
        if broken.is_empty() {
            return Ok(());
        }
        let list: Vec<String> = broken
            .iter()
            .map(|(file, error)| format!("- {file}: {error}"))
            .collect();
        let note = format!(
            "mtx refused {}:\n{}",
            if broken.len() == 1 {
                "a scenario"
            } else {
                "scenarios"
            },
            list.join("\n")
        );
        notice::print(
            NoticeLevel::Warning,
            "A scenario doesn't load",
            &list.join("\n"),
        );
        let id = next_message_id(studio);
        composer_event(
            studio,
            "composer/message",
            json!({ "id": id, "role": "studio", "text": note, "done": true }),
        );
        before = scenario_times(&studio.dir);
        studio.agent.lock().unwrap_or_else(|e| e.into_inner()).busy = true;
        run(
            studio,
            &client,
            &session,
            vec![
                json!({ "type": "text", "text": format!("{note}\n\nFix the file (`mtx scenario check` says why), then reply in one line.") }),
            ],
        )?;
    }
    Ok(())
}

/// The person's message, with the page's context after it.
fn prompt_text(text: &str, context: &Value) -> String {
    if context.is_null() || context.as_object().is_some_and(|o| o.is_empty()) {
        return text.to_string();
    }
    format!(
        "{text}\n\n<studio-context>\n{}\n</studio-context>",
        serde_json::to_string_pretty(context).unwrap_or_default()
    )
}

/// A tool call as the agent has described it so far.
#[derive(Default)]
struct Call {
    title: Option<String>,
    status: Option<String>,
    kind: Option<String>,
    input: Value,
    content: Value,
    locations: Value,
}

impl Call {
    fn merge(
        &mut self,
        title: Option<String>,
        status: Option<String>,
        kind: Option<String>,
        input: Option<Value>,
        content: Option<Value>,
        locations: Option<Value>,
    ) {
        if title.is_some() {
            self.title = title;
        }
        if status.is_some() {
            self.status = status;
        }
        if kind.is_some() {
            self.kind = kind;
        }
        if let Some(input) = input.filter(|v| !v.is_null()) {
            self.input = input;
        }
        if let Some(content) = content.filter(|v| !v.is_null()) {
            self.content = content;
        }
        if let Some(locations) = locations.filter(|v| !v.is_null()) {
            self.locations = locations;
        }
    }

    fn action(&self) -> crate::tools::Action {
        crate::tools::describe(
            self.title.as_deref().unwrap_or_default(),
            self.kind.as_deref(),
            &self.input,
        )
    }

    /// The call as `composer/tool` carries it: its line in words, and what
    /// the page shows when it's opened (the input, the output, a diff).
    fn json(&self, id: &str, run: &str, run_summary: &str) -> Value {
        let title = self.title.as_deref().unwrap_or_default();
        let mut output = Vec::new();
        let mut diffs = Vec::new();
        for item in self.content.as_array().into_iter().flatten() {
            match item["type"].as_str() {
                Some("diff") => diffs.push(json!({
                    "path": item["path"],
                    "old": clip(item["oldText"].as_str().unwrap_or_default()),
                    "new": clip(item["newText"].as_str().unwrap_or_default()),
                })),
                _ => {
                    if let Some(text) = item["content"]["text"]
                        .as_str()
                        .or_else(|| item["text"].as_str())
                    {
                        output.push(text.to_string());
                    }
                }
            }
        }
        json!({
            "id": id,
            "run": run,
            "runSummary": run_summary,
            "summary": crate::tools::describe_line(title, self.kind.as_deref(), &self.input),
            "title": self.title,
            "kind": self.kind,
            "status": self.status.as_deref().unwrap_or("pending"),
            "input": clip_value(&self.input),
            "output": clip(&output.join("\n")),
            "diffs": diffs,
            "locations": self.locations,
        })
    }
}

/// The most of one text a tool call's details carry to the page.
const DETAIL_CHARS: usize = 4000;

fn clip(text: &str) -> String {
    if text.chars().count() <= DETAIL_CHARS {
        return text.to_string();
    }
    let kept: String = text.chars().take(DETAIL_CHARS).collect();
    format!(
        "{kept}\n… ({} more characters)",
        text.chars().count() - DETAIL_CHARS
    )
}

/// A tool's input with its long strings clipped (a file it writes, whole).
fn clip_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(clip(s)),
        Value::Array(items) => Value::Array(items.iter().map(clip_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), clip_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Stream one turn to the page.
fn run(
    studio: &Studio,
    client: &Arc<AgentClient>,
    session: &str,
    prompt: Vec<Value>,
) -> Result<()> {
    let result = (|| -> Result<()> {
        let mut turn = client.prompt_blocks(session, prompt)?;
        // ACP updates a tool call by its id, often with only what changed:
        // the page gets the whole call each time, in words (axel's
        // `describe_line`), and the run of calls it belongs to, summed up
        // (`summarize`): calls between two of the agent's messages are a run.
        let mut calls: HashMap<String, Call> = HashMap::new();
        let mut reply = next_message_id(studio);
        let thought = next_message_id(studio);
        let mut run_id: Option<String> = None;
        let mut run_calls: Vec<String> = Vec::new();
        // Whether `reply` has text yet: text after a run of calls is a new
        // message, below the run, not more of the one above it.
        let mut spoken = false;
        loop {
            match turn.recv_timeout(Duration::from_secs(600))? {
                TurnEvent::Text(chunk) => {
                    if run_id.is_some() && spoken {
                        composer_event(
                            studio,
                            "composer/message",
                            json!({ "id": reply, "role": "agent", "text": "", "done": true }),
                        );
                        reply = next_message_id(studio);
                    }
                    spoken = true;
                    // The agent speaks: the next calls start a new run.
                    run_id = None;
                    run_calls.clear();
                    composer_event(
                        studio,
                        "composer/message",
                        json!({ "id": reply, "role": "agent", "text": chunk, "done": false }),
                    )
                }
                TurnEvent::Thought(chunk) => composer_event(
                    studio,
                    "composer/message",
                    json!({ "id": thought, "role": "thought", "text": chunk, "done": false }),
                ),
                TurnEvent::ToolCall {
                    id,
                    title,
                    status,
                    kind,
                    raw_input,
                    content,
                    locations,
                } => {
                    calls
                        .entry(id.clone())
                        .or_default()
                        .merge(title, status, kind, raw_input, content, locations);
                    let run = run_id
                        .get_or_insert_with(|| next_message_id(studio))
                        .clone();
                    if !run_calls.contains(&id) {
                        run_calls.push(id.clone());
                    }
                    let actions: Vec<crate::tools::Action> = run_calls
                        .iter()
                        .filter_map(|c| calls.get(c))
                        .map(Call::action)
                        .collect();
                    composer_event(
                        studio,
                        "composer/tool",
                        calls[&id].json(&id, &run, &crate::tools::summarize(&actions, 80)),
                    );
                }
                TurnEvent::Done(reason) => {
                    composer_event(
                        studio,
                        "composer/message",
                        json!({ "id": reply, "role": "agent", "text": "", "done": true, "stop": format!("{reason:?}") }),
                    );
                    return Ok(());
                }
                TurnEvent::Failed(error) => return Err(error.into()),
            }
        }
    })();
    let mut state = studio.agent.lock().unwrap_or_else(|e| e.into_inner());
    state.busy = false;
    if result.is_err() {
        drop_client(&mut state);
    }
    result
}

/// An agent process with its ACP session open.
struct Started {
    client: Arc<AgentClient>,
    session: String,
    images: bool,
}

/// Start `pick` and open its session in the studio's directory.
fn start_client(studio: &Studio, pick: Agent, model: Option<&str>) -> Result<Started> {
    let log = std::fs::File::create(studio.dir.join("target/mtx-studio-agent.log"))
        .or_else(|_| std::fs::File::create(std::env::temp_dir().join("mtx-studio-agent.log")))?;
    let client =
        AgentClient::spawn_with_stderr(pick.command(model), PermissionPolicy::AllowAll, log.into())
            .with_context(|| pick.how_to_install())?;
    let init = client.initialize().context("ACP initialize")?;
    let images = init.agent_capabilities["promptCapabilities"]["image"] == json!(true);
    let session = client
        .new_session(&studio.dir, &[])
        .context("ACP session/new")?;
    if let Some(model) = pick.session_model(model) {
        client
            .set_model(&session, model)
            .context("ACP session/set_model")?;
    }
    Ok(Started {
        client: Arc::new(client),
        session,
        images,
    })
}

/// Start the picked agent before anyone types, so a sign-in problem it
/// can see at its start shows at once. An expired login some agents only
/// find on the first prompt; that one shows under the message.
fn warm_agent(studio: &Studio) {
    let (pick, model) = {
        let state = studio.agent.lock().unwrap_or_else(|e| e.into_inner());
        if state.busy || state.client.is_some() || state.warm_failed {
            return;
        }
        let Some(pick) = state.pick else { return };
        (pick, state.model.clone())
    };
    match start_client(studio, pick, model.as_deref()) {
        Ok(started) => {
            let mut state = studio.agent.lock().unwrap_or_else(|e| e.into_inner());
            // A prompt started its own meanwhile, or the pick changed: this
            // one goes, and its process with it.
            if state.client.is_none() && state.pick == Some(pick) && !state.busy {
                state.images = started.images;
                state.client = Some((started.client, started.session));
            }
        }
        Err(error) => {
            report_agent_error(studio, None, &error);
            // After the report, which forgets the client and its flags.
            studio
                .agent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .warm_failed = true;
        }
    }
}

/// Why an agent couldn't answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentFailure {
    /// Its own login is missing or expired: only its owner can fix it.
    SignedOut,
    Other,
}

impl AgentFailure {
    fn as_str(self) -> &'static str {
        match self {
            AgentFailure::SignedOut => "signed_out",
            AgentFailure::Other => "other",
        }
    }
}

/// What agents say when their login is missing or expired: ACP's
/// "Authentication required" (-32000), and the harnesses' own wording.
const SIGNED_OUT_SIGNS: [&str; 7] = [
    "authentication required",
    "failed to authenticate",
    "oauth",
    "please run /login",
    "not logged in",
    "login required",
    "unauthorized",
];

fn classify_agent_error(raw: &str) -> AgentFailure {
    let lower = raw.to_ascii_lowercase();
    if SIGNED_OUT_SIGNS.iter().any(|sign| lower.contains(sign)) {
        AgentFailure::SignedOut
    } else {
        AgentFailure::Other
    }
}

/// How to sign `agent` back in, in the words of its own command line.
fn sign_in_hint(agent: Agent) -> &'static str {
    match agent {
        Agent::ClaudeCode => {
            "Claude Code isn't signed in, or its session expired. Run `claude` in a terminal and use /login, then press Retry."
        }
        Agent::Codex => {
            "Codex isn't signed in, or its session expired. Run `codex login` in a terminal, then press Retry."
        }
    }
}

/// The longest raw error the thread shows; the console and the terminal
/// have it whole.
const AGENT_ERROR_CHARS_MAX: usize = 400;

/// An error chain with the causes it repeats said once: agents nest the
/// same message in several layers.
fn without_repeats(raw: &str) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for part in raw.split(": ").map(str::trim) {
        if !part.is_empty() && !seen.contains(&part) {
            seen.push(part);
        }
    }
    let joined = seen.join(": ");
    match joined.char_indices().nth(AGENT_ERROR_CHARS_MAX) {
        Some((end, _)) => format!("{}…", &joined[..end]),
        None => joined,
    }
}

/// What the thread says when `agent` fails with `raw`.
fn agent_error_text(agent: Agent, failure: AgentFailure, raw: &str) -> String {
    match failure {
        AgentFailure::SignedOut => sign_in_hint(agent).to_string(),
        AgentFailure::Other => {
            format!("{} couldn't answer: {}", agent.name(), without_repeats(raw))
        }
    }
}

/// Put an agent's failure in the thread, under the message it answers, and
/// whole in the terminal.
fn report_agent_error(studio: &Studio, reply_to: Option<&str>, error: &anyhow::Error) {
    let raw = format!("{error:#}");
    let failure = classify_agent_error(&raw);
    let agent = {
        let mut state = studio.agent.lock().unwrap_or_else(|e| e.into_inner());
        state.busy = false;
        if failure == AgentFailure::SignedOut {
            drop_client(&mut state);
        }
        state.pick.unwrap_or(Agent::ClaudeCode)
    };
    notice::print(
        NoticeLevel::Error,
        &format!("{} couldn't answer", agent.name()),
        &raw,
    );
    let id = next_message_id(studio);
    composer_event(
        studio,
        "composer/message",
        json!({
            "id": id, "role": "error", "text": agent_error_text(agent, failure, &raw),
            "failure": failure.as_str(), "agent": agent.name(), "raw": raw,
            "replyTo": reply_to, "done": true,
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_round_trip_their_ids() {
        for agent in <Agent as clap::ValueEnum>::value_variants() {
            assert_eq!(agent_named(agent_id(*agent)), Some(*agent));
        }
        assert_eq!(agent_named("unknown"), None);
    }

    /// A studio on `dir`, with no task or snapshot behind it: enough for the
    /// steps of a Play before its session.
    fn studio_on(dir: &Path) -> Arc<Studio> {
        let (events, _) = broadcast::channel(64);
        Arc::new(Studio {
            dir: dir.to_path_buf(),
            task: "test".into(),
            snapshot: dir.join("no-snapshot"),
            events,
            seq: AtomicU64::new(1),
            debug: Mutex::new(None),
            agent: Mutex::new(AgentState::default()),
            written: Mutex::new(HashMap::new()),
            start_mark: Mutex::new(None),
            launching: AtomicBool::new(false),
            building: Mutex::new(()),
        })
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mtx-studio-play-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).expect("workspace");
        dir.canonicalize().expect("canonical workspace")
    }

    /// The stages a page was told, in order.
    fn stages(events: &mut broadcast::Receiver<String>) -> Vec<String> {
        let mut stages = Vec::new();
        while let Ok(text) = events.try_recv() {
            let event: Value = serde_json::from_str(&text).expect("an event is JSON");
            if event["event"] == "progress" {
                assert!(event["body"]["elapsed_ms"].is_u64(), "{event}");
                stages.push(
                    event["body"]["stage"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                );
            }
        }
        stages
    }

    #[tokio::test]
    async fn a_built_strategy_goes_straight_to_starting() {
        let dir = scratch();
        std::fs::write(dir.join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "").unwrap();
        // Written after the sources: nothing to build.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(dir.join(mtx_grader::wasm::BOT_WASM), b"").unwrap();
        let studio = studio_on(&dir);
        let mut events = studio.events.subscribe();
        prepare(&studio, Instant::now())
            .await
            .expect("nothing to build");
        assert_eq!(stages(&mut events), ["built", "starting"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_strategy_that_doesnt_build_ends_its_play_as_failed() {
        let dir = scratch();
        // Not a manifest cargo can read: the build fails at once.
        std::fs::write(dir.join("Cargo.toml"), "not toml [").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "").unwrap();
        let studio = studio_on(&dir);
        let mut events = studio.events.subscribe();
        assert!(prepare(&studio, Instant::now()).await.is_err());
        assert_eq!(stages(&mut events), ["building", "failed"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_second_play_is_refused_while_one_starts() {
        let dir = scratch();
        let studio = studio_on(&dir);
        let first = Launching::take(&studio.launching).expect("the first takes it");
        let error = launch(&studio, &json!({ "scenario": "any" }))
            .await
            .expect_err("a second launch while one starts");
        assert!(error.to_string().contains("starting"), "{error}");
        drop(first);
        assert!(
            Launching::take(&studio.launching).is_some(),
            "released when dropped"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What the owner saw: Claude Code's expired login, nested twice.
    const EXPIRED: &str = "agent returned error -32603: Internal error: Failed to authenticate: OAuth session expired and could not be refreshed: Failed to authenticate: OAuth session expired and could not be refreshed";

    #[test]
    fn an_expired_login_reads_as_signed_out() {
        assert_eq!(classify_agent_error(EXPIRED), AgentFailure::SignedOut);
        assert_eq!(
            classify_agent_error("agent returned error -32000: Authentication required"),
            AgentFailure::SignedOut
        );
        assert_eq!(
            classify_agent_error("agent returned error -32603: Internal error: rate limited"),
            AgentFailure::Other
        );
        assert_eq!(
            classify_agent_error("timed out waiting for the agent"),
            AgentFailure::Other
        );
    }

    #[test]
    fn each_agent_is_told_its_own_way_to_sign_in() {
        let claude = agent_error_text(Agent::ClaudeCode, AgentFailure::SignedOut, EXPIRED);
        assert!(
            claude.starts_with("Claude Code isn't signed in"),
            "{claude}"
        );
        assert!(
            claude.contains("/login") && claude.contains("Retry"),
            "{claude}"
        );
        assert!(
            !claude.contains("OAuth"),
            "the hint, not the raw error: {claude}"
        );
        let codex = agent_error_text(Agent::Codex, AgentFailure::SignedOut, EXPIRED);
        assert!(codex.contains("`codex login`"), "{codex}");
        assert!(!codex.contains("claude"), "{codex}");
    }

    #[test]
    fn a_raw_error_says_each_cause_once_within_its_bound() {
        assert_eq!(
            without_repeats(EXPIRED),
            "agent returned error -32603: Internal error: Failed to authenticate: OAuth session expired and could not be refreshed"
        );
        let other = agent_error_text(Agent::Codex, AgentFailure::Other, "x: y: x: y");
        assert_eq!(other, "Codex couldn't answer: x: y");
        let long = "a".repeat(AGENT_ERROR_CHARS_MAX * 2);
        assert_eq!(
            without_repeats(&long).chars().count(),
            AGENT_ERROR_CHARS_MAX + 1
        );
    }

    #[test]
    fn breakpoints_read_the_page_s_arguments() {
        let b = Breakpoints::from(&json!({ "steps": [3, 40], "onOrders": true }));
        assert_eq!(b.steps, [3, 40]);
        assert!(b.on_orders && !b.on_fill && !b.on_trap);
    }

    #[test]
    fn a_prompt_carries_the_page_s_context_after_it() {
        assert_eq!(prompt_text("hi", &json!({})), "hi");
        let text = prompt_text("why no buy?", &json!({ "step": 33 }));
        assert!(
            text.starts_with("why no buy?\n\n<studio-context>"),
            "{text}"
        );
        assert!(text.contains("\"step\": 33"), "{text}");
    }

    #[test]
    fn agents_are_named_both_ways() {
        for agent in [Agent::ClaudeCode, Agent::Codex] {
            assert_eq!(agent_named(agent_id(agent)), Some(agent));
        }
        assert_eq!(discover_agents().len(), 2);
    }
}

#[cfg(test)]
mod prediction_authoring_tests {
    use super::*;

    fn workspace() -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("mtx-studio-prediction-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).expect("workspace");
        path.canonicalize().expect("canonical workspace")
    }

    #[test]
    fn authored_prediction_errors_reach_the_composer_repair_loop() {
        let dir = workspace();
        seed_predictions(&dir).expect("seed");
        assert!(broken_scenarios(&dir, &HashMap::new()).is_empty());
        let path = dir.join("predictions/example.json");
        let mut plan: Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("JSON");
        plan["steps"][0]["action"] = "invented_action".into();
        std::fs::write(&path, plan.to_string()).expect("write invalid agent output");
        let broken = broken_scenarios(&dir, &HashMap::new());
        assert_eq!(broken.len(), 1);
        assert_eq!(broken[0].0, "predictions/example.json");
        seed_predictions(&dir).expect("reopen workspace");
        assert_eq!(
            std::fs::read_to_string(path).expect("read"),
            plan.to_string()
        );
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn prediction_seed_refuses_symlinked_output_directories() {
        let dir = workspace();
        let outside = workspace();
        std::os::unix::fs::symlink(&outside, dir.join("prediction-runs")).expect("symlink");
        assert!(seed_predictions(&dir).is_err());
        assert!(!outside.join("example.json").exists());
        std::fs::remove_dir_all(dir).expect("cleanup workspace");
        std::fs::remove_dir_all(outside).expect("cleanup outside");
    }
}
