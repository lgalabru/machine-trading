//! The author toolset through a real MCP client: the interview's forms
//! (answered, declined, malformed and unsupported), the checklist and the
//! guide, over a fake implementation of the port. The CLI's implementation
//! is tested where it lives.
#![cfg(feature = "author")]

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use mtx_mcp::{
    ToolError,
    author::{
        Answer, AuthorTools, Question, Scaffolded, StepState, StepView, TaskAuthoring, TaskSummary,
    },
};
use rmcp::{
    ClientHandler, ErrorData, RoleClient, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig,
        ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationCapability,
        FormElicitationCapability,
    },
    schemars::JsonSchema,
    service::{RequestContext, RunningService},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const CALL_TIMEOUT: Duration = Duration::from_secs(30);

// --- A fake of the port --------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default)]
struct Spec {
    /// The task's id.
    name: String,
    title: String,
    summary: String,
    base: Option<String>,
    thesis: String,
    wins: String,
    loses: String,
    regimes: String,
    max_position: Option<f64>,
    max_drawdown_usd: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum Step {
    Design,
    Reference,
}

#[derive(Default)]
struct Fake {
    scaffolded: Mutex<Vec<String>>,
}

/// The fake as the server holds it; the test keeps another handle to read
/// what was scaffolded.
struct Port(Arc<Fake>);

impl TaskAuthoring for Port {
    type Spec = Spec;
    type Step = Step;

    fn missing(&self, spec: &Spec) -> Vec<Question> {
        let mut out = Vec::new();
        let mut ask = |empty: bool, field: &'static str| {
            if empty {
                out.push(Question { field, ask: "?" });
            }
        };
        ask(spec.name.is_empty(), "name");
        ask(spec.title.is_empty(), "title");
        ask(spec.summary.is_empty(), "summary");
        ask(spec.base.is_none(), "base");
        ask(spec.thesis.is_empty(), "thesis");
        ask(spec.wins.is_empty(), "wins");
        ask(spec.loses.is_empty(), "loses");
        ask(spec.regimes.is_empty(), "regimes");
        ask(spec.max_position.is_none(), "max_position");
        ask(spec.max_drawdown_usd.is_none(), "max_drawdown_usd");
        out
    }

    fn answer(&self, spec: &mut Spec, answer: Answer) -> Result<(), ToolError> {
        match answer {
            Answer::Basics(b) => {
                if !["shocks", "making", "arbitrage"].contains(&b.base.as_str()) {
                    return Err(ToolError::invalid(format!("`{}` isn't a base", b.base)));
                }
                spec.name = b.name;
                spec.title = b.title;
                spec.summary = b.summary;
                spec.base = Some(b.base);
            }
            Answer::Skill(s) => {
                spec.thesis = s.thesis;
                spec.wins = s.wins;
                spec.loses = s.loses;
                spec.regimes = s.regimes;
            }
            Answer::Mandate(m) => {
                spec.max_position = Some(m.max_position);
                spec.max_drawdown_usd = Some(m.max_drawdown_usd);
            }
        }
        Ok(())
    }

    fn problems(&self, spec: &Spec) -> Vec<String> {
        self.missing(spec)
            .into_iter()
            .map(|q| format!("`{}` is missing", q.field))
            .collect()
    }

    fn scaffold(&self, spec: &Spec) -> Result<Scaffolded, ToolError> {
        self.0.scaffolded.lock().unwrap().push(spec.name.clone());
        Ok(Scaffolded {
            task: spec.name.clone(),
            written: vec![format!("bench/tasks/{}/", spec.name)],
        })
    }

    fn status(&self, task: &str) -> Result<Vec<StepView<Step>>, ToolError> {
        if task != "funding-squeeze-spcx" {
            return Err(ToolError::not_found(format!("No task `{task}`.")));
        }
        Ok(vec![
            StepView {
                id: Step::Design,
                title: "Design".into(),
                state: StepState::Done,
                detail: String::new(),
                next: String::new(),
            },
            StepView {
                id: Step::Reference,
                title: "Reference".into(),
                state: StepState::Todo,
                detail: "no reference bot".into(),
                next: "write it".into(),
            },
        ])
    }

    fn guide(&self, step: Step) -> &'static str {
        match step {
            Step::Design => "Write the design record.",
            Step::Reference => "Write the reference bot.",
        }
    }

    fn tasks(&self) -> Vec<TaskSummary> {
        vec![TaskSummary {
            name: "funding-squeeze-spcx".into(),
            version: Some("0.1.0".into()),
            family: "funding-squeeze".into(),
        }]
    }
}

// --- A client that answers forms from a script ----------------------------

/// What the scripted author does with the next form.
#[derive(Debug, Clone)]
enum Reply {
    Accept(Value),
    Decline,
}

#[derive(Clone)]
struct Author {
    forms: bool,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Author {
    fn new(forms: bool, replies: Vec<Reply>) -> Self {
        Self {
            forms,
            replies: Arc::new(Mutex::new(replies.into())),
            asked: Arc::default(),
        }
    }
}

impl ClientHandler for Author {
    fn get_info(&self) -> ClientConfig {
        let mut capabilities = ClientCapabilities::default();
        if self.forms {
            capabilities.elicitation =
                Some(ElicitationCapability::new().with_form(FormElicitationCapability::default()));
        }
        let mut config = ClientConfig::default();
        config.capabilities = capabilities;
        config
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let ElicitRequestParams::FormElicitationParams { message, .. } = request else {
            panic!("the interview asks with forms");
        };
        self.asked.lock().unwrap().push(message);
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("a scripted reply");
        Ok(match reply {
            Reply::Accept(content) => {
                ElicitResult::new(ElicitationAction::Accept).with_content(content)
            }
            Reply::Decline => ElicitResult::new(ElicitationAction::Decline),
        })
    }
}

async fn connect(author: Author) -> (RunningService<RoleClient, Author>, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    let (server_side, client_side) = tokio::io::duplex(1 << 20);
    let port = Port(fake.clone());
    tokio::spawn(async move {
        let server = AuthorTools::new(port, "0.0.0-test")
            .serve(server_side)
            .await
            .expect("the server starts");
        let _ = server.waiting().await;
    });
    let client = author
        .serve(client_side)
        .await
        .expect("the client connects");
    (client, fake)
}

async fn call<C: ClientHandler>(
    client: &RunningService<RoleClient, C>,
    tool: &str,
    arguments: Value,
) -> CallToolResult {
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let Value::Object(map) = arguments {
        params = params.with_arguments(map);
    }
    tokio::time::timeout(CALL_TIMEOUT, client.call_tool(params))
        .await
        .expect("the call answers in time")
        .expect("the call is a valid request")
}

fn ok(result: CallToolResult) -> Value {
    assert_ne!(result.is_error, Some(true), "{:?}", result.content);
    result.structured_content.expect("a structured result")
}

fn basics(base: &str) -> Reply {
    Reply::Accept(json!({
        "name": "funding-squeeze-spcx", "title": "Funding squeeze",
        "summary": "Trade SPCX perps through funding spikes.", "base": base,
    }))
}

fn skill() -> Reply {
    Reply::Accept(
        json!({ "thesis": "it fades crowded funding", "wins": "fade", "loses": "chase", "regimes": "half spike" }),
    )
}

fn mandate() -> Reply {
    Reply::Accept(
        json!({ "max_position": 70.0, "max_drawdown_usd": 1000.0, "hidden_sessions": 72 }),
    )
}

// --- Tests ---------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_interview_asks_three_forms_then_scaffolds() {
    let author = Author::new(true, vec![basics("shocks"), skill(), mandate()]);
    let asked = author.asked.clone();
    let (client, fake) = connect(author).await;
    let result = ok(call(&client, "create_task", json!({})).await);
    assert_eq!(result["outcome"], "created");
    assert_eq!(result["scaffolded"]["task"], "funding-squeeze-spcx");
    assert_eq!(result["status"]["next"]["id"], "reference");
    assert_eq!(
        (
            result["status"]["done"].clone(),
            result["status"]["total"].clone()
        ),
        (json!(1), json!(2))
    );
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 3);
    assert!(asked[0].contains("(1/3)") && asked[2].contains("(3/3)"));
    assert_eq!(*fake.scaffolded.lock().unwrap(), ["funding-squeeze-spcx"]);
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_forms_with_missing_answers_are_asked() {
    let author = Author::new(true, vec![mandate()]);
    let asked = author.asked.clone();
    let (client, _fake) = connect(author).await;
    let arguments = json!({
        "name": "funding-squeeze-spcx", "title": "t", "summary": "s", "base": "shocks",
        "thesis": "th", "wins": "w", "loses": "l", "regimes": "r",
    });
    let result = ok(call(&client, "create_task", arguments).await);
    assert_eq!(result["outcome"], "created");
    assert_eq!(asked.lock().unwrap().len(), 1, "only the mandate form");
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_declined_form_stops_the_interview_and_writes_nothing() {
    let (client, fake) = connect(Author::new(true, vec![basics("shocks"), Reply::Decline])).await;
    let result = ok(call(&client, "create_task", json!({})).await);
    assert_eq!(result["outcome"], "cancelled");
    assert!(fake.scaffolded.lock().unwrap().is_empty());
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_outside_its_set_is_a_tool_error() {
    let (client, fake) = connect(Author::new(true, vec![basics("momentum")])).await;
    let result = call(&client, "create_task", json!({})).await;
    assert_eq!(result.is_error, Some(true));
    let body = result.structured_content.unwrap();
    assert_eq!(body["kind"], "invalid_argument");
    assert!(body["message"].as_str().unwrap().contains("momentum"));
    assert!(fake.scaffolded.lock().unwrap().is_empty());
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_forms_the_open_questions_come_back_for_the_agent_to_ask() {
    let (client, fake) = connect(Author::new(false, vec![])).await;
    let result = ok(call(
        &client,
        "create_task",
        json!({ "name": "funding-squeeze-spcx" }),
    )
    .await);
    assert_eq!(result["outcome"], "needs_answers");
    let fields: Vec<&str> = result["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["field"].as_str().unwrap())
        .collect();
    assert!(!fields.contains(&"name"));
    assert!(fields.contains(&"max_drawdown_usd"));
    assert_eq!(result["problems"].as_array().unwrap().len(), fields.len());
    assert!(fake.scaffolded.lock().unwrap().is_empty());
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_guide_and_list_are_typed() {
    let (client, _fake) = connect(Author::new(false, vec![])).await;
    let tools = client.list_all_tools().await.unwrap();
    let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "create_task",
            "get_step_guide",
            "get_task_status",
            "list_tasks"
        ]
    );
    for tool in &tools {
        let output = tool.output_schema.as_ref().expect("an output schema");
        assert_eq!(output.get("type"), Some(&json!("object")), "{}", tool.name);
    }
    // The step type's schema reaches the client: the guide takes only real steps.
    let guide = tools.iter().find(|t| t.name == "get_step_guide").unwrap();
    assert!(
        serde_json::to_string(&*guide.input_schema)
            .unwrap()
            .contains("reference")
    );

    let status = ok(call(
        &client,
        "get_task_status",
        json!({ "task": "funding-squeeze-spcx" }),
    )
    .await);
    assert_eq!(status["steps"][0]["state"], "done");
    let guide = ok(call(&client, "get_step_guide", json!({ "step": "reference" })).await);
    assert_eq!(guide["guide"], "Write the reference bot.");
    let list = ok(call(&client, "list_tasks", json!({})).await);
    assert_eq!(list["tasks"][0]["family"], "funding-squeeze");

    let unknown = call(&client, "get_task_status", json!({ "task": "nope" })).await;
    assert_eq!(unknown.structured_content.unwrap()["kind"], "not_found");
    let path = call(&client, "get_task_status", json!({ "task": "../etc" })).await;
    assert_eq!(path.structured_content.unwrap()["kind"], "invalid_argument");
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_that_does_not_exist_is_refused_naming_the_real_ones() {
    let (client, _fake) = connect(Author::new(false, vec![])).await;
    // An argument outside the schema comes back to the model as a visible
    // tool error that names what it takes, so it can correct the call.
    let result = call(&client, "get_step_guide", json!({ "step": "publish" })).await;
    assert_eq!(result.is_error, Some(true));
    let text = &result.content[0].as_text().expect("a message").text;
    assert!(
        text.contains("publish") && text.contains("reference"),
        "{text}"
    );
    client.cancel().await.unwrap();
}
