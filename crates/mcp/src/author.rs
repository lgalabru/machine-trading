//! The author toolset: an interview, a checklist and each step's procedure
//! for making a benchmark task.
//!
//! The logic lives with the CLI's task metadata, which this crate can't
//! depend on. The tools reach it through the [`TaskAuthoring`] port, generic
//! over the CLI's own specification and step types: the argument and result
//! schemas stay exact, and no type is copied. The interview's three forms are
//! this crate's: they are the protocol, and each names the specification
//! fields it fills.

use std::sync::Arc;

use rmcp::{
    ErrorData, Peer, RoleServer, ServerHandler,
    handler::server::{
        router::tool::ToolRouter,
        wrapper::{Json, Parameters},
    },
    model::{Implementation, ServerCapabilities, ServerConfig},
    schemars::JsonSchema,
    service::{ElicitationError, ElicitationMode},
    tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    error::{ErrorKind, Failure, ToolError},
    limits::{ELICITATION_TIMEOUT, NAME_BYTES_MAX},
};

/// What the author tools need from the code that owns task authoring.
pub trait TaskAuthoring: Send + Sync + 'static {
    /// `create_task`'s arguments: everything the interview collects. Every field
    /// may be left out; the interview asks for what's missing.
    type Spec: Default + DeserializeOwned + JsonSchema + Send + 'static;
    /// An authoring step's id, as `get_task_status` reports it and `get_step_guide`
    /// takes it.
    type Step: Copy + Serialize + DeserializeOwned + JsonSchema + Send + Sync + 'static;

    /// The specification's empty fields, in interview order, each with the
    /// question to put to the author.
    fn missing(&self, spec: &Self::Spec) -> Vec<Question>;
    /// Fold one form's answers into the specification. Refuses an answer
    /// outside its closed set.
    fn answer(&self, spec: &mut Self::Spec, answer: Answer) -> Result<(), ToolError>;
    /// Every problem with the specification at once: none means it can be
    /// scaffolded.
    fn problems(&self, spec: &Self::Spec) -> Vec<String>;
    /// Scaffold the task in the checkout.
    fn scaffold(&self, spec: &Self::Spec) -> Result<Scaffolded, ToolError>;
    /// Each step of the task's road to publication, as its files stand.
    fn status(&self, task: &str) -> Result<Vec<StepView<Self::Step>>, ToolError>;
    /// The procedure for one step.
    fn guide(&self, step: Self::Step) -> &'static str;
    /// The checkout's tasks.
    fn tasks(&self) -> Vec<TaskSummary>;
}

/// A specification field still empty, and how to ask for it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Question {
    /// The `create_task` argument it fills.
    pub field: &'static str,
    /// The question to put to the author.
    pub ask: &'static str,
}

/// A form's answers, for [`TaskAuthoring::answer`].
#[derive(Debug)]
pub enum Answer {
    Basics(Basics),
    Skill(Skill),
    Mandate(MandateForm),
}

/// What scaffolding wrote.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Scaffolded {
    /// The task's id: its directory in bench/tasks.
    pub task: String,
    /// The files written, relative to the checkout.
    pub written: Vec<String>,
}

/// Whether a step is done, by its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StepState {
    /// The step's file checks pass. Not a benchmark or deployment claim.
    Done,
    /// The files show work left.
    Todo,
    /// Needs a person's review or external evidence: files can't tell.
    Manual,
}

impl StepState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Todo => "todo",
            Self::Manual => "manual",
        }
    }
}

/// One step of a task's road to publication.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StepView<S> {
    /// The step: what `get_step_guide` takes.
    pub id: S,
    /// The step's title.
    pub title: String,
    pub state: StepState,
    /// What the files show.
    pub detail: String,
    /// What to do, when the step isn't done.
    pub next: String,
}

/// A task in the checkout.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TaskSummary {
    /// The task's id: its directory in bench/tasks.
    pub name: String,
    /// Its task.toml version, when it has one.
    pub version: Option<String>,
    /// The scenario family it draws from.
    pub family: String,
}

// --- The interview's forms -------------------------------------------------

/// Form 1 of 3: what the task is.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Basics {
    /// Task id: the skill then the instrument, words joined by hyphens, as in funding-squeeze-spcx
    pub name: String,
    /// Short title, as in Funding squeeze
    pub title: String,
    /// One sentence: what the agent's bot does, on which market
    pub summary: String,
    // Forms take a plain list of strings, not a described enum.
    /// Start from: shocks (the market moves along a scripted path; from flash-crash-nvda), making (counterparties; from market-making-cbrs), or arbitrage (atomic spot cycles; from backrun-sol-usdc)
    #[schemars(extend("enum" = ["shocks", "making", "arbitrage"]))]
    pub base: String,
}

/// Form 2 of 3: the skill the task measures.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Skill {
    /// Complete the sentence: a good bot profits here because it ___
    pub thesis: String,
    /// What wins: the expert's method
    pub wins: String,
    /// The habits that lose, and in which regime they fail
    pub loses: String,
    /// How scenarios vary: the regimes and their odds
    pub regimes: String,
}

/// Form 3 of 3: the mandate.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct MandateForm {
    /// Position cap in units of the market's base asset (70 SPCX is about 1x the 10,000 USDC collateral)
    pub max_position: f64,
    /// Loss limit per session in USD (1000 is 10% of collateral)
    pub max_drawdown_usd: f64,
    /// Hidden sessions per grade (72 by default)
    pub hidden_sessions: u32,
}

rmcp::elicit_safe!(Basics, Skill, MandateForm);

/// The interview's forms, in order (declaration order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumIter, strum::EnumCount)]
enum Form {
    Basics,
    Skill,
    Mandate,
}

impl Form {
    fn all() -> impl Iterator<Item = Form> {
        <Form as strum::IntoEnumIterator>::iter()
    }

    /// The specification fields the form fills: it is asked when any is empty.
    fn fields(self) -> &'static [&'static str] {
        match self {
            Form::Basics => &["name", "title", "summary", "base"],
            Form::Skill => &["thesis", "wins", "loses", "regimes"],
            Form::Mandate => &["max_position", "max_drawdown_usd"],
        }
    }

    /// The form's prompt, numbered by its place in the interview.
    fn message(self) -> String {
        let question = match self {
            Form::Basics => "what is it?",
            Form::Skill => {
                "the skill it measures. If you can't complete the thesis, the task measures noise."
            }
            Form::Mandate => {
                "the mandate. Size the reference to the cap, and set the loss limit so it stays inside."
            }
        };
        let place = Form::all()
            .position(|form| form == self)
            .expect("a form is in the interview")
            + 1;
        let count = <Form as strum::EnumCount>::COUNT;
        format!("New trading task ({place}/{count}): {question}")
    }
}

// --- Results -------------------------------------------------------------

/// How `create_task` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NewOutcome {
    /// The task is scaffolded: see `scaffolded` and `status`.
    Created,
    /// Answers are missing or wrong: see `problems` and `questions`, ask the
    /// author, then call `create_task` again with every answer.
    NeedsAnswers,
    /// The author stopped the interview; nothing was written.
    Cancelled,
}

/// What `create_task` did.
#[derive(Debug, Serialize, JsonSchema)]
pub struct NewTask<S> {
    pub outcome: NewOutcome,
    /// What was written, when the task was created.
    pub scaffolded: Option<Scaffolded>,
    /// The new task's checklist, when it was created.
    pub status: Option<TaskStatus<S>>,
    /// Everything wrong with the answers so far.
    pub problems: Vec<String>,
    /// The questions still open, to put to the author.
    pub questions: Vec<Question>,
}

/// A task's checklist.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TaskStatus<S> {
    pub task: String,
    /// How many steps are done, of how many.
    pub done: u32,
    pub total: u32,
    /// The step to do now, when one is left: the first to do, else the
    /// first needing review.
    pub next: Option<StepView<S>>,
    pub steps: Vec<StepView<S>>,
}

/// One step's procedure.
#[derive(Debug, Serialize, JsonSchema)]
pub struct StepGuide<S> {
    pub step: S,
    /// What to do, and where it goes deeper.
    pub guide: &'static str,
}

/// The checkout's tasks.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TaskList {
    pub tasks: Vec<TaskSummary>,
}

// --- Arguments -----------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskParams {
    /// The task's id, a directory in bench/tasks, as in market-making-cbrs. `list_tasks` lists them.
    pub task: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(bound(deserialize = "S: DeserializeOwned"))]
pub struct GuideParams<S> {
    /// The authoring step as a phase and step object, exactly as `get_task_status` returns it. For example: {phase: implementation, step: reference-strategy}.
    pub step: S,
}

// --- Tools ---------------------------------------------------------------

const INSTRUCTIONS: &str = "Guides the making of a machine-trading task. Start with `create_task` (it interviews the author), then call `get_task_status` after every step and follow `next`; `get_step_guide` explains a step. The trading-task-design skill has the reasoning behind each.";

/// The author toolset's server, over an implementation of the port.
pub struct AuthorTools<A: TaskAuthoring> {
    authoring: Arc<A>,
    /// The product version the server reports: `mtx`'s, not this crate's.
    version: &'static str,
    tool_router: ToolRouter<Self>,
}

impl<A: TaskAuthoring> Clone for AuthorTools<A> {
    fn clone(&self) -> Self {
        Self {
            authoring: self.authoring.clone(),
            version: self.version,
            tool_router: self.tool_router.clone(),
        }
    }
}

#[tool_router]
impl<A: TaskAuthoring> AuthorTools<A> {
    /// The tools over `authoring`, reporting `version` as the server's.
    pub fn new(authoring: A, version: &'static str) -> Self {
        Self {
            authoring: Arc::new(authoring),
            version,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "Start a new trading task, guided. Interviews the author with forms for whatever the arguments leave out: the task's id, title and one-line summary, which existing task to start from, the skill thesis, what wins and what loses, how scenarios vary, the position cap and loss limit. Then scaffolds bench/tasks/<name> and its reference bot, and returns the task's checklist with the next step. Without form support it returns `questions`: ask the author those, then call again with every answer."
    )]
    async fn create_task(
        &self,
        peer: Peer<RoleServer>,
        Parameters(mut spec): Parameters<A::Spec>,
    ) -> Result<Json<NewTask<A::Step>>, Failure> {
        let forms = peer
            .supported_elicitation_modes()
            .contains(&ElicitationMode::Form);
        if forms {
            for form in Form::all() {
                let missing = self.authoring.missing(&spec);
                if !missing.iter().any(|q| form.fields().contains(&q.field)) {
                    continue;
                }
                match ask(&peer, form).await? {
                    Some(answer) => self.authoring.answer(&mut spec, answer)?,
                    None => return Ok(Json(cancelled())),
                }
            }
        }
        // Checking and scaffolding read and write the checkout: off the
        // async runtime, as every file-bound port call is.
        let outcome = self
            .blocking(move |authoring| -> Result<NewTask<A::Step>, ToolError> {
                let problems = authoring.problems(&spec);
                if !problems.is_empty() {
                    return Ok(NewTask {
                        outcome: NewOutcome::NeedsAnswers,
                        scaffolded: None,
                        status: None,
                        problems,
                        questions: authoring.missing(&spec),
                    });
                }
                let scaffolded = authoring.scaffold(&spec)?;
                let status = checklist(&scaffolded.task, authoring.status(&scaffolded.task)?);
                Ok(NewTask {
                    outcome: NewOutcome::Created,
                    scaffolded: Some(scaffolded),
                    status: Some(status),
                    problems: Vec::new(),
                    questions: Vec::new(),
                })
            })
            .await??;
        Ok(Json(outcome))
    }

    #[tool(
        description = "Where a task stands on its way to publication: each step (design record, scenario family, reference bot, image anchor, practice set, instruction, README, CI and dataset, lint, image checks) as done, todo or manual, read from the task's files, with what to do next. Call it after every step."
    )]
    async fn get_task_status(
        &self,
        Parameters(params): Parameters<TaskParams>,
    ) -> Result<Json<TaskStatus<A::Step>>, Failure> {
        let task = checked_task(&params.task)?.to_string();
        let steps = self
            .blocking(move |authoring| authoring.status(&task).map(|steps| checklist(&task, steps)))
            .await??;
        Ok(Json(steps))
    }

    #[tool(
        description = "The procedure for one step of making a task, from the trading-task-design skill, with where it goes deeper. Steps are grouped into definition, implementation, evaluation and publication. Deployment evidence is separate."
    )]
    async fn get_step_guide(
        &self,
        Parameters(params): Parameters<GuideParams<A::Step>>,
    ) -> Result<Json<StepGuide<A::Step>>, Failure> {
        Ok(Json(StepGuide {
            step: params.step,
            guide: self.authoring.guide(params.step),
        }))
    }

    #[tool(description = "The repository's tasks, with their versions and scenario families.")]
    async fn list_tasks(&self) -> Result<Json<TaskList>, Failure> {
        let tasks = self.blocking(|authoring| authoring.tasks()).await?;
        Ok(Json(TaskList { tasks }))
    }
}

impl<A: TaskAuthoring> AuthorTools<A> {
    /// Run file-bound port work off the async runtime. A panic in it is the
    /// server's bug, reported as a protocol error.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&A) -> T + Send + 'static,
    ) -> Result<T, ErrorData> {
        let authoring = self.authoring.clone();
        tokio::task::spawn_blocking(move || work(&authoring))
            .await
            .map_err(|e| ErrorData::internal_error(format!("task authoring failed: {e}"), None))
    }
}

#[tool_handler(router = self.tool_router)]
impl<A: TaskAuthoring> ServerHandler for AuthorTools<A> {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("mtx", self.version).with_title("mtx: task authoring"),
            )
            .with_instructions(INSTRUCTIONS)
    }
}

/// Put one form to the author. `None` when they decline or cancel: the
/// interview stops and nothing is written.
async fn ask(peer: &Peer<RoleServer>, form: Form) -> Result<Option<Answer>, Failure> {
    let message = form.message();
    let timeout = Some(ELICITATION_TIMEOUT);
    let answer = match form {
        Form::Basics => peer
            .elicit_with_timeout::<Basics>(message, timeout)
            .await
            .map(|a| a.map(Answer::Basics)),
        Form::Skill => peer
            .elicit_with_timeout::<Skill>(message, timeout)
            .await
            .map(|a| a.map(Answer::Skill)),
        Form::Mandate => peer
            .elicit_with_timeout::<MandateForm>(message, timeout)
            .await
            .map(|a| a.map(Answer::Mandate)),
    };
    match answer {
        Ok(answer) => Ok(answer),
        Err(ElicitationError::UserDeclined | ElicitationError::UserCancelled) => Ok(None),
        Err(ElicitationError::Service(rmcp::service::ServiceError::Timeout { .. })) => {
            Err(ToolError::new(
                ErrorKind::TimedOut,
                format!(
                    "Nobody answered the form within {} seconds; nothing was written.",
                    ELICITATION_TIMEOUT.as_secs()
                ),
            )
            .hint("Call `create_task` again when the author is there, or with every answer as arguments.")
            .into())
        }
        Err(ElicitationError::ParseError { error, .. }) => Err(ToolError::invalid(format!(
            "The form came back in a shape it doesn't take: {error}"
        ))
        .into()),
        Err(other) => Err(ErrorData::internal_error(format!("asking the author: {other}"), None).into()),
    }
}

fn cancelled<S>() -> NewTask<S> {
    NewTask {
        outcome: NewOutcome::Cancelled,
        scaffolded: None,
        status: None,
        problems: Vec::new(),
        questions: Vec::new(),
    }
}

/// A task id the tools look up: a directory name, never a path.
fn checked_task(task: &str) -> Result<&str, ToolError> {
    let task = task.trim();
    let plain = !task.is_empty()
        && task.len() <= NAME_BYTES_MAX
        && task
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if plain {
        Ok(task)
    } else {
        Err(ToolError::invalid(format!(
            "`{task}` isn't a task id: ids are lowercase words and digits joined by hyphens."
        ))
        .hint("Call `list_tasks` for the ids."))
    }
}

/// A task's steps as a checklist, with the one to do now on top.
fn checklist<S: Copy>(task: &str, steps: Vec<StepView<S>>) -> TaskStatus<S> {
    let next = steps
        .iter()
        .find(|s| s.state == StepState::Todo)
        .or_else(|| steps.iter().find(|s| s.state == StepState::Manual))
        .cloned();
    let done = steps.iter().filter(|s| s.state == StepState::Done).count();
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    TaskStatus {
        task: task.to_string(),
        done: count(done),
        total: count(steps.len()),
        next,
        steps,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_form_in_declaration_order() {
        use strum::IntoEnumIterator;
        let every: Vec<super::Form> = super::Form::iter().collect();
        assert_eq!(
            every,
            [
                super::Form::Basics,
                super::Form::Skill,
                super::Form::Mandate
            ]
        );
    }

    use super::*;

    #[test]
    fn forms_are_numbered_by_their_place() {
        assert_eq!(
            Form::Basics.message(),
            "New trading task (1/3): what is it?"
        );
        assert!(
            Form::Mandate
                .message()
                .starts_with("New trading task (3/3): the mandate.")
        );
    }

    fn step(id: u8, state: StepState) -> StepView<u8> {
        StepView {
            id,
            title: format!("step {id}"),
            state,
            detail: String::new(),
            next: String::new(),
        }
    }

    #[test]
    fn the_next_step_is_the_first_to_do_then_the_first_to_review() {
        let status = checklist(
            "t",
            vec![
                step(1, StepState::Done),
                step(2, StepState::Manual),
                step(3, StepState::Todo),
            ],
        );
        assert_eq!(status.next.map(|s| s.id), Some(3));
        assert_eq!((status.done, status.total), (1, 3));

        let reviewed = checklist(
            "t",
            vec![step(1, StepState::Done), step(2, StepState::Manual)],
        );
        assert_eq!(reviewed.next.map(|s| s.id), Some(2));

        let finished = checklist("t", vec![step(1, StepState::Done)]);
        assert!(finished.next.is_none());
    }

    #[test]
    fn task_ids_are_directory_names() {
        assert_eq!(
            checked_task(" market-making-cbrs ").unwrap(),
            "market-making-cbrs"
        );
        for bad in ["", "../x", "Upper", "a/b", "a_b"] {
            assert_eq!(
                checked_task(bad).unwrap_err().kind,
                ErrorKind::InvalidArgument,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn each_form_fills_its_own_fields() {
        let mut all: Vec<&str> = Form::all().flat_map(|f| f.fields()).copied().collect();
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), count, "no field is asked twice");
    }
}
