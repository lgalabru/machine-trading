//! Authored prediction scenarios on the in-process Forecast fixture: both
//! resolutions, all four trades, quote-only paths, the mandate's and the
//! venue's refusals, a timeout, and two executions at once.

use std::{
    net::{TcpListener, UdpSocket},
    sync::{Arc, Mutex},
    time::Duration,
};

use mtx_core::prediction::{Action, Outcome, Phase, scenario::Scenario};
use mtx_grader::forecast::{self, Progress, Report, Stage};

fn plan() -> Scenario {
    serde_json::from_str(include_str!(
        "../../core/src/prediction/fixtures/scenario.json"
    ))
    .expect("the public scenario")
}

fn quiet() -> Report {
    Arc::new(|_: Progress| {})
}

fn step(action: &str, ppm: u32, amount: u64, minimum: u64) -> serde_json::Value {
    serde_json::json!({"action": action, "yes_price_ppm": ppm,
        "amount_atoms": amount, "minimum_output_atoms": minimum})
}

fn with_steps(mut plan: Scenario, steps: Vec<serde_json::Value>) -> Scenario {
    plan.steps = serde_json::from_value(serde_json::Value::Array(steps)).expect("steps");
    plan
}

/// The last frame shows `winner` resolved, its winnings redeemed and the
/// venue settled down to nothing.
fn assert_settled(replay: &mtx_core::prediction::Replay, winner: Outcome) {
    let last = replay.frames.last().expect("frames");
    assert_eq!(last.action, Action::Settle);
    assert_eq!(last.phase, Phase::Resolved { winner });
    assert_eq!(last.collateral_atoms, 0);
    assert_eq!(last.venue_cash_atoms, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_example_matches_the_recorded_evidence() {
    let stages = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&stages);
    let report: Report = Arc::new(move |progress: Progress| {
        if progress.run == 1 {
            seen.lock().unwrap().push(progress.stage);
        }
    });
    let replay = forecast::execute(&plan(), report).await.expect("runs");
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/forecast-reversal.json")).expect("fixture");
    assert_eq!(serde_json::to_value(&replay).unwrap(), expected);
    assert_settled(&replay, Outcome::No);
    let stages = stages.lock().unwrap().clone();
    assert_eq!(stages.first(), Some(&Stage::Starting));
    assert_eq!(stages.last(), Some(&Stage::Settled));
    let steps = stages
        .iter()
        .filter(|stage| matches!(stage, Stage::Step { .. }))
        .count();
    assert_eq!(steps, 2, "one stage per authored step");
}

#[tokio::test(flavor = "multi_thread")]
async fn quotes_alone_trade_nothing() {
    let plan = with_steps(
        plan(),
        [800_000, 200_000, 500_000]
            .into_iter()
            .map(|ppm| step("observe", ppm, 0, 0))
            .collect(),
    );
    let replay = forecast::execute(&plan, quiet()).await.expect("runs");
    let prices: Vec<_> = replay
        .frames
        .iter()
        .filter_map(|f| f.yes_price_ppm)
        .collect();
    assert_eq!(
        prices,
        [799_999, 199_999, 500_000],
        "one frame per quote, quoted"
    );
    assert!(
        replay
            .frames
            .iter()
            .all(|f| f.yes_atoms == 0 && f.no_atoms == 0)
    );
    assert_eq!(replay.frames.last().unwrap().action, Action::Settle);
}

#[tokio::test(flavor = "multi_thread")]
async fn yes_wins_after_a_buy_and_a_sale() {
    let mut yes = with_steps(
        plan(),
        vec![
            step("buy_yes", 300_000, 2_000_000, 1),
            step("sell_yes", 800_000, 1_000_000, 1),
        ],
    );
    yes.resolution = Outcome::Yes;
    let replay = forecast::execute(&yes, quiet()).await.expect("runs");
    assert_settled(&replay, Outcome::Yes);
    assert!(replay.frames.iter().any(|f| f.action == Action::Redeem));
}

#[tokio::test(flavor = "multi_thread")]
async fn no_wins_after_a_buy_and_a_sale() {
    let plan = with_steps(
        plan(),
        vec![
            step("buy_no", 300_000, 2_000_000, 1),
            step("sell_no", 800_000, 1_000_000, 1),
        ],
    );
    let replay = forecast::execute(&plan, quiet()).await.expect("runs");
    assert_settled(&replay, Outcome::No);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mandate_refuses_a_position_past_its_limit() {
    let mut plan = plan();
    plan.mandate.universe[0].max_position = 1.0;
    let error = forecast::execute(&plan, quiet())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("the mandate refuses this trade"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mandate_refuses_a_side_it_does_not_allow() {
    let mut plan = plan();
    plan.mandate.universe[0].sides = Some(vec![mtx_core::Side::Sell]);
    let error = forecast::execute(&plan, quiet())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("the mandate refuses this trade"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_venue_refuses_an_unreachable_minimum_output() {
    let mut plan = plan();
    plan.steps[0].minimum_output_atoms = 100_000_000;
    let error = forecast::execute(&plan, quiet())
        .await
        .unwrap_err()
        .to_string();
    // The venue's MinimumOutput error, 11.
    assert!(
        error.contains("failed in simulation") && error.contains("11"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_past_its_deadline_fails() {
    let error = forecast::execute_within(&plan(), quiet(), Duration::from_millis(1))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("exceeded"), "{error}");
}

/// Two executions at once, while this test holds Surfpool's CLI ports: a
/// run that bound a fixed port would fail.
#[tokio::test(flavor = "multi_thread")]
async fn two_executions_share_no_port() {
    assert_eq!(
        surfpool_types::RpcConfig::default().tpu_quic_port,
        0,
        "TPU on an ephemeral port"
    );
    // RPC and websocket over TCP; TPU-QUIC over UDP.
    let tcp: Vec<_> = [8899, 8900]
        .into_iter()
        .filter_map(|port| TcpListener::bind(("127.0.0.1", port)).ok())
        .collect();
    let udp = UdpSocket::bind(("127.0.0.1", 8004)).ok();
    let (plan_a, plan_b) = (plan(), plan());
    let (a, b) = tokio::join!(
        forecast::execute(&plan_a, quiet()),
        forecast::execute(&plan_b, quiet())
    );
    assert_eq!(a.expect("first"), b.expect("second"));
    drop((tcp, udp));
}
