//! The bot toolset through a real MCP client, over an in-memory pipe: what a
//! coding agent sees, schemas, successes and every failure the agent can act
//! on. The practice set is a real task's; the session details were written by
//! the grader's own writer (see fixtures/README.md).

use std::{path::PathBuf, time::Duration};

use mtx_mcp::bot::{BotConfig, BotTools};
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, CallToolResult},
    service::RunningService,
};
use serde_json::{Value, json};

/// How long one test may wait on the server. Every tool reads local files;
/// a call taking this long is a hang, not a slow disk.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

fn practice_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../bench/tasks/weekend-gap-spcx/environment/practice")
}

fn details_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/details")
}

async fn connect(config: BotConfig) -> RunningService<RoleClient, ()> {
    let (server_side, client_side) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let server = BotTools::new(config, "0.0.0-test")
            .serve(server_side)
            .await
            .expect("the server starts");
        // The session ends when the client hangs up; that is not a failure.
        let _ = server.waiting().await;
    });
    ().serve(client_side).await.expect("the client connects")
}

async fn real() -> RunningService<RoleClient, ()> {
    connect(BotConfig {
        practice_dir: practice_dir(),
        details_dir: details_dir(),
    })
    .await
}

async fn call(
    client: &RunningService<RoleClient, ()>,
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

/// A successful call's structured content.
fn ok(result: CallToolResult) -> Value {
    assert_ne!(result.is_error, Some(true), "{:?}", result.content);
    result.structured_content.expect("a structured result")
}

/// A failed call's typed error body.
fn failed(result: CallToolResult) -> Value {
    assert_eq!(
        result.is_error,
        Some(true),
        "the call should fail: {:?}",
        result.structured_content
    );
    result.structured_content.expect("a typed error body")
}

#[tokio::test]
async fn every_tool_publishes_typed_arguments_and_an_object_result() {
    let client = real().await;
    let tools = client.list_all_tools().await.unwrap();
    let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "get_scenario",
            "get_session_steps",
            "list_scenarios",
            "list_sessions"
        ]
    );
    for tool in &tools {
        let output = tool
            .output_schema
            .as_ref()
            .unwrap_or_else(|| panic!("{} has an output schema", tool.name));
        assert_eq!(
            output.get("type"),
            Some(&json!("object")),
            "{}'s result is an object",
            tool.name
        );
        assert!(
            tool.description.as_ref().is_some_and(|d| d.len() > 80),
            "{} says when to use it",
            tool.name
        );
    }
    let steps = tools
        .iter()
        .find(|t| t.name == "get_session_steps")
        .unwrap();
    let properties = &steps.input_schema["properties"];
    // Doc comments become the schema's descriptions.
    assert!(
        properties["limit"]["description"]
            .as_str()
            .unwrap()
            .contains("at most 200")
    );
    let info = client.peer_info().expect("server info");
    assert!(
        info.instructions
            .as_deref()
            .is_some_and(|i| i.contains("never run a grade"))
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn scenarios_lists_the_practice_set_with_its_limits() {
    let client = real().await;
    let set = ok(call(&client, "list_scenarios", json!({})).await);
    let scenarios = set["scenarios"].as_array().unwrap();
    let files = std::fs::read_dir(practice_dir()).unwrap().count();
    assert_eq!(scenarios.len(), files);
    let names: Vec<&str> = scenarios
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "listed by name");
    for scenario in scenarios {
        assert_eq!(scenario["symbol"], "SPCX");
        assert!(scenario["duration_slots"].as_u64().unwrap() > 0);
        let instruments = scenario["instruments"].as_array().unwrap();
        assert!(!instruments.is_empty());
        assert!(instruments[0]["max_position"].as_f64().unwrap() > 0.0);
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn scenario_gives_the_mandate_as_the_bot_receives_it() {
    let client = real().await;
    let set = ok(call(&client, "list_scenarios", json!({})).await);
    let name = set["scenarios"][0]["name"].as_str().unwrap().to_string();
    let detail = ok(call(&client, "get_scenario", json!({ "name": name })).await);
    assert_eq!(detail["name"], name.as_str());
    let mandate = &detail["mandate"];
    assert!(mandate["universe"].is_array());
    assert!(mandate.get("version").is_some());
    // The mandate is the library's format: it reads back as one.
    serde_json::from_value::<mtx_core::Mandate>(mandate.clone()).expect("a core mandate");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn scenario_refuses_unknown_names_and_paths() {
    let client = real().await;
    let unknown = failed(
        call(
            &client,
            "get_scenario",
            json!({ "name": "no-such-scenario" }),
        )
        .await,
    );
    assert_eq!(unknown["kind"], "not_found");
    assert!(unknown["hint"].as_str().unwrap().contains("list_scenarios"));
    let path = failed(call(&client, "get_scenario", json!({ "name": "../../secret" })).await);
    assert_eq!(path["kind"], "invalid_argument");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn sessions_reports_outcomes_and_disqualifications_by_the_grades_rule() {
    let client = real().await;
    let run = ok(call(&client, "list_sessions", json!({})).await);
    let sessions = run["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    let calm = &sessions[0];
    assert_eq!(calm["scenario"], "calm");
    assert_eq!(calm["pnl_usd"], 12.5);
    assert_eq!(calm["reference_pnl_usd"], 20.0);
    assert_eq!(calm["disqualified"], Value::Null);
    assert_eq!(calm["peak_position"], 40.0);
    assert_eq!(calm["steps"], 120);
    let crash = &sessions[1];
    assert_eq!(crash["scenario"], "crash");
    assert!(
        crash["disqualified"]
            .as_str()
            .unwrap()
            .contains("requestAirdrop")
    );
    assert_eq!(crash["refused_calls"], 1);
    let totals = &run["totals"];
    assert_eq!(totals["sessions"], 2);
    assert_eq!(totals["pnl_usd"], -67.5);
    assert_eq!(totals["reference_pnl_usd"], 15.0);
    assert_eq!(totals["disqualified"], 1);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn without_a_practice_run_the_tools_say_how_to_get_one() {
    let empty = std::env::temp_dir().join(format!("mtx-mcp-empty-{}", uuid::Uuid::new_v4()));
    let client = connect(BotConfig {
        practice_dir: empty.join("practice"),
        details_dir: empty.join("details"),
    })
    .await;
    let sessions = failed(call(&client, "list_sessions", json!({})).await);
    assert_eq!(sessions["kind"], "not_available");
    assert!(sessions["hint"].as_str().unwrap().contains("--details"));
    let scenarios = failed(call(&client, "list_scenarios", json!({})).await);
    assert_eq!(scenarios["kind"], "not_available");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn session_steps_pages_through_a_timeline() {
    let client = real().await;
    let first = ok(call(&client, "get_session_steps", json!({ "scenario": "calm" })).await);
    assert_eq!(first["total_steps"], 120);
    assert_eq!(first["from"], 0);
    assert_eq!(first["steps"].as_array().unwrap().len(), 50);
    assert_eq!(first["next_from"], 50);
    assert_eq!(first["steps"][0]["position"], 40.0);

    let last = ok(call(
        &client,
        "get_session_steps",
        json!({ "scenario": "calm", "from": 100, "limit": 200 }),
    )
    .await);
    let steps = last["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 20);
    assert_eq!(steps[0]["index"], 100);
    assert_eq!(steps[19]["index"], 119);
    assert_eq!(last["next_from"], Value::Null);
    assert_eq!(steps[19]["position"], 0.0);

    let end = ok(call(
        &client,
        "get_session_steps",
        json!({ "scenario": "calm", "from": 120 }),
    )
    .await);
    assert!(end["steps"].as_array().unwrap().is_empty());
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn session_steps_refuses_what_it_cannot_page() {
    let client = real().await;
    for limit in [0, 201] {
        let error = failed(
            call(
                &client,
                "get_session_steps",
                json!({ "scenario": "calm", "limit": limit }),
            )
            .await,
        );
        assert_eq!(error["kind"], "invalid_argument", "limit {limit}");
        assert!(error["message"].as_str().unwrap().contains("200"));
    }
    let past = failed(
        call(
            &client,
            "get_session_steps",
            json!({ "scenario": "calm", "from": 121 }),
        )
        .await,
    );
    assert_eq!(past["kind"], "invalid_argument");
    let missing = failed(
        call(
            &client,
            "get_session_steps",
            json!({ "scenario": "volatile" }),
        )
        .await,
    );
    assert_eq!(missing["kind"], "not_found");
    assert!(missing["hint"].as_str().unwrap().contains("list_sessions"));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_malformed_detail_file_is_unreadable_not_a_crash() {
    let dir = std::env::temp_dir().join(format!("mtx-mcp-bad-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("bot")).unwrap();
    std::fs::write(dir.join("bot/broken.json.gz"), b"not gzip").unwrap();
    let client = connect(BotConfig {
        practice_dir: practice_dir(),
        details_dir: dir.clone(),
    })
    .await;
    let error = failed(call(&client, "list_sessions", json!({})).await);
    assert_eq!(error["kind"], "unreadable");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("broken.json.gz")
    );
    client.cancel().await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
