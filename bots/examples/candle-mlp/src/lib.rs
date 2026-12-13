//! An example: a strategy that trades on a small neural network.
//!
//! The network (`src/model.rs`: 8 features, two hidden layers of 32, one
//! output) predicts the return over the next 8 steps from the mark's recent
//! path. `just train` trains it with candle on synthetic prices and writes
//! `model.safetensors`; this strategy embeds that file, builds the same
//! features every step with `mtx_kit::features`, and holds a position in
//! proportion to the prediction.
//!
//! ```sh
//! just --justfile bots/examples/candle-mlp/Justfile train   # model.safetensors
//! just --justfile bots/examples/candle-mlp/Justfile build   # bot.wasm
//! mtx bot practice --bot bots/examples/candle-mlp
//! ```
//!
//! It shows the plumbing, not an edge: the network learned a made-up
//! market, and a real session owes it nothing. Train yours on scenarios
//! (`mtx scenario generate`). The guide is `specs/guides/bots/models.md`.

mod model;

use mtx_kit::prelude::*;

use crate::model::{Inputs, Mlp};

/// The trained weights, inside the component: a strategy has no files.
static WEIGHTS: &[u8] = include_bytes!("../model.safetensors");

/// The prediction at which the strategy holds the whole cap, in
/// volatilities of the horizon. On held-out training paths the predictions
/// have a standard deviation of 0.32 (`just train` prints it), so the cap
/// is reached about one step in eight.
const PREDICTION_AT_CAP: f64 = 0.5;

/// The smallest change of target worth trading, as a share of the cap:
/// following every flicker of the prediction would pay the spread each
/// step.
const REBALANCE_SHARE_MIN: f64 = 0.2;

/// The strategy: the network, built once from the embedded weights. It
/// reads only those bytes: no file, clock or network. `None` if they don't
/// fit the network, which every step then reports.
struct CandleMlp {
    model: Option<Mlp>,
}

impl Default for CandleMlp {
    fn default() -> Self {
        let model = Mlp::from_safetensors(WEIGHTS);
        if let Err(why) = &model {
            log(&format!("the network didn't load: {why}"));
        }
        CandleMlp { model: model.ok() }
    }
}

/// The rolling state the features need, and the session's units to read
/// the mark in.
#[derive(Clone, Copy)]
struct Reading {
    inputs: Option<Inputs>,
    scale: Scale,
}

impl Invariant for Reading {}

impl Strategy for CandleMlp {
    type State = Reading;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Reading, ()) {
        let inputs = Inputs::new();
        if let Err(why) = &inputs {
            log(&format!("the features can't be built: {why}"));
        }
        println!("loaded the network for {}", session.symbol);
        let reading = Reading {
            inputs: inputs.ok(),
            scale: session.scale,
        };
        (reading, ())
    }

    fn decide(&self, reading: &Reading, market: &Market, _: &(), sheet: &mut Sheet) -> Reading {
        let (Some(model), Some(mut inputs)) = (&self.model, reading.inputs) else {
            log("no network or no features: holding");
            return *reading;
        };
        // Feed the mark first: this step's features include this step.
        let mark = reading.scale.price(market.prices.mark);
        if let Err(why) = inputs.push(mark) {
            log(&format!("the mark {mark} wasn't taken: {why}"));
            return *reading;
        }
        let next = Reading {
            inputs: Some(inputs),
            ..*reading
        };
        // While the window fills there is no prediction: stay as we are.
        let Some(features) = inputs.features() else {
            return next;
        };
        match model.predict(&features) {
            Ok(prediction) => rebalance(prediction, market, sheet),
            Err(why) => log(&format!("no prediction: {why}")),
        }
        next
    }
}

/// Hold a share of the cap in proportion to `prediction`, when the change
/// is worth a trade.
fn rebalance(prediction: f64, market: &Market, sheet: &mut Sheet) {
    // The share of the cap to hold: long when a rise is predicted.
    let share = (prediction / PREDICTION_AT_CAP).clamp(-1.0, 1.0);
    let cap = market.limits.cap.get() as f64;
    // Within the cap by the clamp; rounded to whole lots.
    let target = (cap * share).round() as i64;
    let held = market.account.position.get();
    // Sized from the cap, so it works on a market of any unit size.
    if (target - held).unsigned_abs() as f64 >= cap * REBALANCE_SHARE_MIN {
        println!("predicted {prediction:.3}: target {target} lots");
        let target = SignedLots::new(target).expect("a share of the cap is in range");
        // Refused only when already there or the cap leaves no room.
        let _ = sheet.target(target, Pace::default());
    }
}

mtx_kit::export!(CandleMlp);

#[cfg(test)]
mod tests;
