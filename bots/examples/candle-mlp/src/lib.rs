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

use std::sync::OnceLock;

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

/// The network, built once from the embedded weights: it reads only those
/// bytes, no file, clock or network. It lives beside the strategy, not in
/// it: a strategy is a plain value the host copies each step, and the
/// network is fixed data it only reads. `None` if the weights don't fit it.
fn model() -> Option<&'static Mlp> {
    static MODEL: OnceLock<Option<Mlp>> = OnceLock::new();
    MODEL
        .get_or_init(|| match Mlp::from_safetensors(WEIGHTS) {
            Ok(model) => Some(model),
            Err(why) => {
                log(&format!("the network didn't load: {why}"));
                None
            }
        })
        .as_ref()
}

/// The strategy: the rolling state its features need. `None` until the
/// session starts, or if the features can't be built.
#[derive(Clone, Copy, Default)]
struct CandleMlp {
    inputs: Option<Inputs>,
}

impl Strategy for CandleMlp {
    type Watch = Perp;

    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        // The perp it trades, as the practice scenarios' universe names it.
        let spcx = session.perp("phoenix:perp:SPCX")?;
        match Inputs::new() {
            Ok(inputs) => self.inputs = Some(inputs),
            Err(why) => log(&format!("the features can't be built: {why}")),
        }
        if model().is_some() {
            println!("loaded the network for {}", spcx.symbol);
        }
        Ok(spcx.id)
    }

    fn step(&mut self, _now: &Now, perp: &Perp, intents: &mut Intents) {
        let (Some(model), Some(inputs)) = (model(), self.inputs.as_mut()) else {
            log("no network or no features: holding");
            return;
        };
        // Feed the mark first: this step's features include this step.
        let mark = perp.scale.price(perp.mark);
        if let Err(why) = inputs.push(mark) {
            log(&format!("the mark {mark} wasn't taken: {why}"));
            return;
        }
        // While the window fills there is no prediction: stay as we are.
        let Some(features) = inputs.features() else {
            return;
        };
        match model.predict(&features) {
            Ok(prediction) => rebalance(prediction, perp, intents),
            Err(why) => log(&format!("no prediction: {why}")),
        }
    }
}

/// Hold a share of the cap in proportion to `prediction`, when the change
/// is worth a trade.
fn rebalance(prediction: f64, perp: &Perp, intents: &mut Intents) {
    // The share of the cap to hold: long when a rise is predicted.
    let share = (prediction / PREDICTION_AT_CAP).clamp(-1.0, 1.0);
    let cap = perp.cap.get() as f64;
    // Within the cap by the clamp; rounded to whole lots.
    let target = (cap * share).round() as i64;
    let held = perp.position.get();
    // Sized from the cap, so it works on a market of any unit size.
    if (target - held).unsigned_abs() as f64 >= cap * REBALANCE_SHARE_MIN {
        println!("predicted {prediction:.3}: target {target} lots");
        intents
            .on(perp)
            .target(Position::new(target).expect("a share of the cap is in range"));
    }
}

mtx_kit::export!(CandleMlp);

#[cfg(test)]
mod tests;
