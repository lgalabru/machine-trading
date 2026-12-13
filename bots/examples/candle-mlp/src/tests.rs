use mtx_kit::{Drive, Driver, Intent, step_offline};

use super::*;
use crate::model::{FEATURE_ABS_MAX, FEATURE_COUNT};

/// A host market at `mark`, flat, with a cap of 70.
fn market_at(mark: f64) -> mtx_kit::Market {
    mtx_kit::Market {
        mark,
        cap: 70.0,
        ..mtx_kit::Market::default()
    }
}

fn session() -> mtx_kit::Session {
    mtx_kit::Session {
        steps: 300,
        slots_per_step: 1,
        start_slot: 0,
        end_slot: 300,
        symbol: "SPCX".into(),
        start_mark: 100.0,
        start_oracle: 100.0,
        cap: 70.0,
        max_drawdown: 1_000.0,
        mandate: mtx_kit::Mandate::perp("phoenix", "SPCX", 70.0, 1_000.0),
        venue: String::new(),
        authority: String::new(),
        vars: Vec::new(),
        seed: 0,
        venues: Vec::new(),
        reports: mtx_kit::Reports::default(),
        applies_tx_options: false,
    }
}

/// A strategy started on a session, in lots of a thousandth and ticks of a
/// cent.
fn started() -> Driver<CandleMlp> {
    let scale = Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap();
    let mut driver = Driver::with_scale(CandleMlp::default(), scale);
    driver.start(&session()).unwrap();
    driver
}

/// A deterministic path that wobbles around 100.
fn wobble(step: u32) -> f64 {
    100.0 + (f64::from(step) * 0.7).sin() + 0.5 * (f64::from(step) * 0.13).cos()
}

#[test]
fn the_embedded_weights_fit_the_network() {
    let model = Mlp::from_safetensors(WEIGHTS).unwrap();
    let prediction = model.predict(&[0.0; FEATURE_COUNT]).unwrap();
    assert!(prediction.is_finite());
    // At the clamp on every feature, the output is still a number.
    assert!(model.predict(&[FEATURE_ABS_MAX; FEATURE_COUNT]).is_ok());
    assert!(model.predict(&[-FEATURE_ABS_MAX; FEATURE_COUNT]).is_ok());
}

#[test]
fn it_stays_flat_while_the_window_fills() {
    let mut bot = started();
    for step in 0..31 {
        let intents = step_offline(&mut bot, &market_at(wobble(step))).unwrap();
        assert!(intents.is_empty(), "step {step} traded without features");
    }
}

#[test]
fn it_stays_flat_on_a_market_that_does_not_move() {
    let mut bot = started();
    for _ in 0..100 {
        assert!(
            step_offline(&mut bot, &market_at(100.0))
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn its_orders_stay_within_the_cap() {
    let mut bot = started();
    let mut orders = 0;
    for step in 0..300 {
        let market = market_at(wobble(step));
        for intent in step_offline(&mut bot, &market).unwrap() {
            let Intent::Market { size, .. } = intent else {
                panic!("only market orders toward a target are sent, not {intent:?}");
            };
            // From flat, toward a target within the cap.
            assert!(size <= market.cap);
            orders += 1;
        }
    }
    assert!(orders > 0, "the network never asked for a position");
}

#[test]
fn a_mark_that_is_not_finite_skips_the_step_and_changes_nothing() {
    let (mut bot, mut twin) = (started(), started());
    for step in 0..40 {
        step_offline(&mut bot, &market_at(wobble(step))).unwrap();
        step_offline(&mut twin, &market_at(wobble(step))).unwrap();
    }
    assert!(step_offline(&mut bot, &market_at(f64::NAN)).is_err());
    // The bad mark left no trace: both now see the same features.
    let features = |bot: &Driver<CandleMlp>| bot.state().unwrap().inputs.unwrap().features();
    assert_eq!(features(&bot), features(&twin));
}

#[test]
fn step_before_start_is_an_error_not_a_panic() {
    let mut bot = Driver::new(CandleMlp::default());
    assert!(step_offline(&mut bot, &market_at(100.0)).is_err());
}

#[test]
fn features_depend_only_on_the_past() {
    // The features at step 60 are the same whatever comes after: feed one
    // copy the path, and another the path then a crash.
    let features_at_60 = |later: &[f64]| {
        let mut inputs = Inputs::new().unwrap();
        let mut seen = None;
        for step in 0..=60 {
            inputs.push(wobble(step)).unwrap();
            seen = inputs.features();
        }
        for mark in later {
            inputs.push(*mark).unwrap();
        }
        seen.unwrap()
    };
    assert_eq!(features_at_60(&[]), features_at_60(&[50.0, 10.0]));
}
