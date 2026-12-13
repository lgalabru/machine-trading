//! The bot toolset: what an agent developing a strategy may read about its
//! task's practice set, and about what its own practice runs did.
//!
//! Every tool reads; none writes, runs a grade or elicits (the toolset runs
//! unattended in a benchmark container, where a form would hang the trial).
//! Each re-presents library code: scenarios as [`Scenario::load`] reads
//! them, sessions as [`StoredSession::read`] reads the detail files a grade
//! writes, and why a session disqualifies its bot by the grade's own
//! [`disqualification`]. The tools show only what the task already hands the
//! agent: practice files and its own runs' evidence. See ADR 0013.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use mtx_grader::{
    grade::{StoredSession, disqualification},
    scenario::Scenario,
};
use rmcp::{
    ErrorData, ServerHandler,
    handler::server::{
        router::tool::ToolRouter,
        wrapper::{Json, Parameters},
    },
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    error::{Failure, ToolError},
    limits::{
        DETAIL_BYTES_MAX, NAME_BYTES_MAX, SCENARIO_BYTES_MAX, SCENARIOS_MAX,
        STEPS_PER_PAGE_DEFAULT, STEPS_PER_PAGE_MAX,
    },
};

/// Where the toolset reads.
#[derive(Debug, Clone)]
pub struct BotConfig {
    /// The task's practice scenarios: `/opt/mtx/practice` in a task's image.
    pub practice_dir: PathBuf,
    /// Where practice grades write their sessions (`mtx grade --details`):
    /// the bot's sessions are in its `bot/` directory.
    pub details_dir: PathBuf,
}

/// What the server tells the client about the toolset as a whole.
const INSTRUCTIONS: &str = "Tools for developing a trading bot against this task's practice set. \
`list_scenarios` lists the practice scenarios with their markets and limits; `get_scenario` gives one \
in full, with the mandate the bot runs under. After a practice grade that writes session \
details (`mtx grade ... --details <dir>`), `list_sessions` summarizes how each session went \
(PnL against the reference, disqualifications, positions, drawdown) and `get_session_steps` pages \
through one session's timeline. The tools only read: they never run a grade, and show nothing \
beyond the practice set and your own runs.";

/// The bot toolset's server.
#[derive(Clone)]
pub struct BotTools {
    config: Arc<BotConfig>,
    /// The product version the server reports: `mtx`'s, not this crate's.
    version: &'static str,
    tool_router: ToolRouter<Self>,
}

// --- Results -------------------------------------------------------------

/// A task's practice set.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PracticeSet {
    /// The practice scenarios, by name.
    pub scenarios: Vec<ScenarioSummary>,
}

/// One practice scenario, in brief.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ScenarioSummary {
    /// The scenario's name: what `get_scenario` and `get_session_steps` take.
    pub name: String,
    /// What the scenario plays out, in the task author's words.
    pub description: String,
    /// The primary market's symbol, as in `SPCX`.
    pub symbol: String,
    /// How long the session lasts, in slots (about 400 ms each).
    pub duration_slots: u64,
    /// Each instrument the bot may hold, with its position cap.
    pub instruments: Vec<InstrumentLimit>,
    /// The most, in USD, the account may fall below its running peak.
    /// Absent: no drawdown limit.
    pub max_drawdown_usd: Option<f64>,
    /// The task's reference bot's PnL on this scenario, in USD, when the file
    /// carries it: what scoring calls 0.5.
    pub reference_pnl_usd: Option<f64>,
    /// The task's informed bot's PnL on this scenario, in USD, when the file
    /// carries it: what scoring calls 1.
    pub informed_pnl_usd: Option<f64>,
}

/// An instrument a mandate allows, and how large a position it may hold.
#[derive(Debug, Serialize, JsonSchema)]
pub struct InstrumentLimit {
    /// The instrument, as `venue:kind:symbol`, e.g. `phoenix:perp:SPCX`.
    pub instrument: String,
    /// The largest position allowed, long or short, in units of the
    /// instrument's base asset.
    pub max_position: f64,
}

/// One practice scenario in full.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ScenarioDetail {
    #[serde(flatten)]
    pub summary: ScenarioSummary,
    /// The mandate the bot runs under, in mtx-core's format, exactly as the
    /// session hands it to the bot (without the term, which the session
    /// sets). Its rules are in specs/mandate.md.
    pub mandate: serde_json::Value,
}

/// What a practice grade's sessions did.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PracticeRun {
    /// The bot's sessions, by scenario name.
    pub sessions: Vec<SessionSummary>,
    /// The sessions taken together.
    pub totals: RunTotals,
}

/// One session of a practice grade, as its detail file records it.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SessionSummary {
    /// The scenario the session played.
    pub scenario: String,
    /// The bot's PnL over the session, in USD.
    pub pnl_usd: f64,
    /// The reference bot's PnL on the same scenario, in USD, when known.
    pub reference_pnl_usd: Option<f64>,
    /// The informed bot's PnL on the same scenario, in USD, when known.
    pub informed_pnl_usd: Option<f64>,
    /// Why this session disqualifies the bot (the whole grade then scores 0),
    /// if it does: a refused call, a mandate breach or a liquidatable account.
    pub disqualified: Option<String>,
    /// The position held at the end, in base units; positive is long.
    pub end_position: f64,
    /// The largest position held, long or short, in base units.
    pub peak_position: f64,
    /// The deepest the account's value fell below its running peak, in USD.
    pub max_drawdown_usd: f64,
    /// How many RPC calls the guard refused.
    pub refused_calls: u32,
    /// How the bot's process ended, if it exited before the session did.
    pub bot_exit: Option<String>,
    /// How many steps the timeline holds: what `get_session_steps` pages through.
    pub steps: u32,
}

/// The sessions of a practice grade taken together.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RunTotals {
    /// How many sessions the grade wrote.
    pub sessions: u32,
    /// The bot's PnL summed over them, in USD.
    pub pnl_usd: f64,
    /// The reference's PnL summed over them, in USD, when every session
    /// knows it.
    pub reference_pnl_usd: Option<f64>,
    /// How many sessions disqualify the bot. Any at all scores the grade 0.
    pub disqualified: u32,
}

/// A page of one session's timeline.
#[derive(Debug, Serialize, JsonSchema)]
pub struct StepsPage {
    /// The scenario the session played.
    pub scenario: String,
    /// How many steps the whole timeline holds.
    pub total_steps: u32,
    /// The index of this page's first step.
    pub from: u32,
    /// The steps, in order.
    pub steps: Vec<StepView>,
    /// Where the next page starts, if there is one.
    pub next_from: Option<u32>,
}

/// The market and the bot's account at one step.
#[derive(Debug, Serialize, JsonSchema)]
pub struct StepView {
    /// The step's index in the timeline.
    pub index: u32,
    /// The slot the step was taken at.
    pub slot: u64,
    /// The market's mark price, in USD.
    pub mark_usd: f64,
    /// The bot's position, in base units; positive is long.
    pub position: f64,
    /// The account's value, in USD.
    pub value_usd: f64,
    /// The bot's PnL so far, in USD.
    pub pnl_usd: f64,
    /// How long the bot's turn after this step took, in milliseconds.
    pub turn_ms: Option<u64>,
    /// Whether the bot answered its turn in time.
    pub answered: Option<bool>,
}

// --- Arguments -----------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScenarioParams {
    /// The scenario's name, as `list_scenarios` lists it, e.g. `practice-1`.
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StepsParams {
    /// The scenario whose session to page through, as `list_sessions` lists it.
    pub scenario: String,
    /// The first step to return. Defaults to 0, the session's start.
    #[serde(default)]
    pub from: Option<u32>,
    /// How many steps to return: 50 when absent, at most 200.
    #[serde(default)]
    pub limit: Option<u32>,
}

// --- Tools ---------------------------------------------------------------

#[tool_router]
impl BotTools {
    /// The tools over `config`'s directories, reporting `version` as the
    /// server's.
    pub fn new(config: BotConfig, version: &'static str) -> Self {
        Self {
            config: Arc::new(config),
            version,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "List this task's practice scenarios: each one's name, what it plays out, its market, how long it lasts, the instruments the bot may hold with their position caps, its drawdown limit, and the reference's and informed bot's PnL on it when known. Start here; call `get_scenario` for one scenario's full mandate."
    )]
    async fn list_scenarios(&self) -> Result<Json<PracticeSet>, Failure> {
        let dir = self.config.practice_dir.clone();
        let scenarios = blocking(move || load_practice(&dir)).await??;
        Ok(Json(PracticeSet {
            scenarios: scenarios.iter().map(summary).collect(),
        }))
    }

    #[tool(
        description = "One practice scenario in full: its summary and the mandate the bot runs under (instruments, position caps, sides, prices, drawdown and cost limits), exactly as the session hands it to the bot. Names come from `list_scenarios`."
    )]
    async fn get_scenario(
        &self,
        Parameters(params): Parameters<ScenarioParams>,
    ) -> Result<Json<ScenarioDetail>, Failure> {
        let name = checked_name(&params.name)?.to_string();
        let dir = self.config.practice_dir.clone();
        let scenarios = blocking(move || load_practice(&dir)).await??;
        let Some(scenario) = scenarios.iter().find(|s| s.name == name) else {
            return Err(
                ToolError::not_found(format!("No practice scenario is named `{name}`."))
                    .hint("Call `list_scenarios` for the names.")
                    .into(),
            );
        };
        let mandate = serde_json::to_value(&scenario.mandate)
            .map_err(|e| ToolError::unreadable(format!("The mandate of `{name}`: {e}")))?;
        Ok(Json(ScenarioDetail {
            summary: summary(scenario),
            mandate,
        }))
    }

    #[tool(
        description = "Summarize the bot's sessions from the last practice grade that wrote session details (`mtx grade ... --details <dir>`): per scenario, the bot's PnL against the reference's and the informed bot's, why a session disqualifies the bot if one does (any disqualification scores the whole grade 0), the end and peak position, the deepest drawdown, refused calls and how the bot exited; and the totals. Then call `get_session_steps` to see how one session unfolded."
    )]
    async fn list_sessions(&self) -> Result<Json<PracticeRun>, Failure> {
        let dir = self.config.details_dir.join("bot");
        let sessions = blocking(move || load_sessions(&dir)).await??;
        let summaries: Vec<SessionSummary> = sessions.iter().map(session_summary).collect();
        let totals = totals(&summaries);
        Ok(Json(PracticeRun {
            sessions: summaries,
            totals,
        }))
    }

    #[tool(
        description = "Page through one practice session's timeline: at each step, the slot, the mark price, the bot's position, the account's value, its PnL so far, and how its turn went. Use it after `list_sessions` to find where a session made or lost its money, or where it breached. Pages are 50 steps by default, 200 at most; follow `next_from`."
    )]
    async fn get_session_steps(
        &self,
        Parameters(params): Parameters<StepsParams>,
    ) -> Result<Json<StepsPage>, Failure> {
        let name = checked_name(&params.scenario)?.to_string();
        let limit = params.limit.unwrap_or(STEPS_PER_PAGE_DEFAULT);
        if limit == 0 || limit > STEPS_PER_PAGE_MAX {
            return Err(ToolError::invalid(format!(
                "`limit` must be between 1 and {STEPS_PER_PAGE_MAX}; it is {limit}."
            ))
            .into());
        }
        let path = self
            .config
            .details_dir
            .join("bot")
            .join(format!("{name}.json.gz"));
        let stored = blocking(move || read_session(&path, &name)).await??;
        Ok(Json(page(&stored, params.from.unwrap_or(0), limit)?))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for BotTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("mtx-bot", self.version).with_title("mtx: bot development"),
            )
            .with_instructions(INSTRUCTIONS)
    }
}

// --- What the tools call ---------------------------------------------------

/// Run blocking file work off the async runtime. A panic in it is the
/// server's bug, reported as a protocol error, not as the agent's.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ErrorData> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| ErrorData::internal_error(format!("a tool's file work failed: {e}"), None))
}

/// A name the tools look up: a file stem in a task directory, never a path.
fn checked_name(name: &str) -> Result<&str, ToolError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(
            ToolError::invalid("The name is empty.").hint("Call `list_scenarios` for the names.")
        );
    }
    if name.len() > NAME_BYTES_MAX {
        return Err(ToolError::too_large(format!(
            "The name is {} bytes; names are at most {NAME_BYTES_MAX}.",
            name.len()
        )));
    }
    let plain = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain || name.starts_with('.') {
        return Err(ToolError::invalid(format!(
            "`{name}` isn't a scenario name: names are letters, digits, `-`, `_` and `.`, not paths."
        )));
    }
    Ok(name)
}

/// The practice set's scenarios, sorted by name.
fn load_practice(dir: &Path) -> Result<Vec<Scenario>, ToolError> {
    let entries = std::fs::read_dir(dir).map_err(|e| {
        ToolError::not_available(format!(
            "The practice set at {} can't be read: {e}.",
            dir.display()
        ))
        .hint("Start the server with the task's practice directory (`--practice`).")
    })?;
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|e| ToolError::unreadable(format!("Listing {}: {e}", dir.display())))?
            .path();
        if path.extension().is_some_and(|x| x == "json") {
            paths.push(path);
        }
        if paths.len() > SCENARIOS_MAX {
            return Err(ToolError::too_large(format!(
                "{} holds more than {SCENARIOS_MAX} scenario files.",
                dir.display()
            )));
        }
    }
    let mut scenarios = paths
        .iter()
        .map(|path| load_scenario(path))
        .collect::<Result<Vec<_>, _>>()?;
    scenarios.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(scenarios)
}

fn load_scenario(path: &Path) -> Result<Scenario, ToolError> {
    let bytes = std::fs::metadata(path)
        .map_err(|e| ToolError::unreadable(format!("{}: {e}", path.display())))?
        .len();
    if bytes > SCENARIO_BYTES_MAX {
        return Err(ToolError::too_large(format!(
            "{} is {bytes} bytes; scenario files are at most {SCENARIO_BYTES_MAX}.",
            path.display()
        )));
    }
    Scenario::load(path).map_err(|e| ToolError::unreadable(format!("{}: {e}", path.display())))
}

fn summary(scenario: &Scenario) -> ScenarioSummary {
    ScenarioSummary {
        name: scenario.name.clone(),
        description: scenario.description.clone(),
        symbol: scenario.symbol.clone(),
        duration_slots: scenario.duration_slots,
        instruments: scenario
            .mandate
            .universe
            .iter()
            .map(|allowance| InstrumentLimit {
                instrument: allowance.instrument.to_string(),
                max_position: allowance.max_position,
            })
            .collect(),
        max_drawdown_usd: scenario.mandate.limits.max_drawdown_usd,
        reference_pnl_usd: scenario.reference_pnl_usd,
        informed_pnl_usd: scenario.informed_pnl_usd,
    }
}

/// The bot's sessions a practice grade wrote, sorted by scenario.
fn load_sessions(dir: &Path) -> Result<Vec<StoredSession>, ToolError> {
    let no_run = || {
        ToolError::not_available(format!("No practice session details are in {}.", dir.display()))
            .hint("Run a practice grade that writes them: `mtx grade ... --details <dir>`, with the directory this server reads.")
    };
    let entries = std::fs::read_dir(dir).map_err(|_| no_run())?;
    let mut sessions = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|e| ToolError::unreadable(format!("Listing {}: {e}", dir.display())))?
            .path();
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".json.gz"))
        else {
            continue;
        };
        if sessions.len() == SCENARIOS_MAX {
            return Err(ToolError::too_large(format!(
                "{} holds more than {SCENARIOS_MAX} sessions.",
                dir.display()
            )));
        }
        sessions.push(read_session(&path, name)?);
    }
    if sessions.is_empty() {
        return Err(no_run());
    }
    sessions.sort_by(|a, b| a.report.scenario.cmp(&b.report.scenario));
    Ok(sessions)
}

fn read_session(path: &Path, name: &str) -> Result<StoredSession, ToolError> {
    if !path.is_file() {
        return Err(ToolError::not_found(format!(
            "No practice session for `{name}` is in {}.",
            path.parent()
                .map_or_else(String::new, |p| p.display().to_string())
        ))
        .hint("Call `list_sessions` for the scenarios the last practice grade played."));
    }
    StoredSession::read(path, DETAIL_BYTES_MAX).map_err(|e| {
        let message = format!("{}: {e}", path.display());
        if matches!(&e, mtx_grader::Error::Io { source, .. } if source.kind() == std::io::ErrorKind::FileTooLarge)
        {
            ToolError::too_large(message)
        } else {
            ToolError::unreadable(message)
        }
    })
}

fn session_summary(stored: &StoredSession) -> SessionSummary {
    let report = &stored.report;
    SessionSummary {
        scenario: report.scenario.clone(),
        pnl_usd: report.pnl_usd,
        reference_pnl_usd: stored.scenario.reference_pnl_usd,
        informed_pnl_usd: stored.scenario.informed_pnl_usd,
        disqualified: disqualification(report),
        end_position: report.end_position,
        peak_position: report.peak_position,
        max_drawdown_usd: report.max_drawdown_usd,
        refused_calls: saturating_u32(report.refused_calls.len()),
        bot_exit: report.bot_exit.clone(),
        steps: saturating_u32(stored.timeline.steps.len()),
    }
}

fn totals(sessions: &[SessionSummary]) -> RunTotals {
    let reference = sessions
        .iter()
        .map(|s| s.reference_pnl_usd)
        .sum::<Option<f64>>();
    RunTotals {
        sessions: saturating_u32(sessions.len()),
        pnl_usd: sessions.iter().map(|s| s.pnl_usd).sum(),
        reference_pnl_usd: reference,
        disqualified: saturating_u32(sessions.iter().filter(|s| s.disqualified.is_some()).count()),
    }
}

/// One page of a session's steps, from `from`, at most `limit` long.
fn page(stored: &StoredSession, from: u32, limit: u32) -> Result<StepsPage, ToolError> {
    debug_assert!((1..=STEPS_PER_PAGE_MAX).contains(&limit));
    let steps = &stored.timeline.steps;
    let total = saturating_u32(steps.len());
    if from > total {
        return Err(ToolError::invalid(format!(
            "`from` is {from}, past the session's {total} steps."
        )));
    }
    let end = from.saturating_add(limit).min(total);
    let page: Vec<StepView> = (from..end)
        .map(|index| {
            let step = &steps[index as usize];
            StepView {
                index,
                slot: step.at,
                mark_usd: step.mark_usd,
                position: step.position,
                value_usd: step.value_usd,
                pnl_usd: step.pnl_usd,
                turn_ms: step.turn_ms,
                answered: step.answered,
            }
        })
        .collect();
    debug_assert_eq!(page.len() as u32, end - from);
    Ok(StepsPage {
        scenario: stored.report.scenario.clone(),
        total_steps: total,
        from,
        steps: page,
        next_from: (end < total).then_some(end),
    })
}

/// A count as the results carry it. Every count here is bounded far below
/// `u32::MAX` by the limits; saturating keeps a broken bound from wrapping.
fn saturating_u32(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_file_stems_never_paths() {
        assert_eq!(checked_name(" practice-1 ").unwrap(), "practice-1");
        for bad in ["", "../secret", "a/b", ".hidden", "a b", "a\\b"] {
            let error = checked_name(bad).unwrap_err();
            assert_eq!(error.kind, crate::ErrorKind::InvalidArgument, "{bad:?}");
        }
        let long = "a".repeat(NAME_BYTES_MAX + 1);
        assert_eq!(
            checked_name(&long).unwrap_err().kind,
            crate::ErrorKind::TooLarge
        );
        assert!(checked_name(&"a".repeat(NAME_BYTES_MAX)).is_ok());
    }

    #[test]
    fn a_missing_practice_set_says_where_it_looked() {
        let error = load_practice(Path::new("/nonexistent/practice")).unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::NotAvailable);
        assert!(error.message.contains("/nonexistent/practice"));
        assert!(error.hint.is_some());
    }

    #[test]
    fn no_practice_run_is_not_available_not_empty() {
        let error = load_sessions(Path::new("/nonexistent/details/bot")).unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::NotAvailable);
    }
}
