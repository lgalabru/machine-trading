//! The book maker, minding the takers: it quotes off the book like
//! `bots/book-maker`, and stops quoting the side one-sided takers are
//! hitting.
//!
//! On mainnet's SOL perp, the book maker's paper fills earn the half-spread
//! (+0.7 bp) and lose about 1.6 bp to the move after them: takers who know
//! the next tick fill it just before the price moves. Their orders come
//! one-sided first. So this maker reads the market's trades each step
//! (`market.tape`), and when the takers' recent volume is mostly one way
//! ([`GUARD_THRESHOLD_PPM`]) it pulls the side they are hitting (the asks
//! when they buy) and holds it off for a few slots. The other side keeps
//! quoting, and sheds inventory into the move.
//!
//! The same idea won GPT-6 Astra's market-making bot its score on the
//! bench (0.12.0), where a trained model read the takers' flow before a
//! jump. That model learned the bench's generator; this guard takes only
//! the mechanism, with thresholds from mainnet's own history (`luthor
//! study`, see [`GUARD_THRESHOLD_PPM`]): it helps the few fills that follow
//! one-sided flow, which on SOL are few.
//!
//! Everything it does is `mtx_kit::making`'s, composed here: each block is
//! tested on its own there.

use mtx_kit::{
    making::{
        Flow, Guard, GuardConfig, Mid, Momentum, Pull, Requote, Sizing, TouchConfig, View, place,
        quotes, taker_flow, touch_targets,
    },
    prelude::*,
};

/// The quote's size, as a share of the position cap: two fills the same
/// way reach it.
const QUOTE_PARTS_OF_CAP: u64 = 2;

/// The momentum window, in steps (2 slots each: about 2.4 s).
const MOMENTUM_STEPS: usize = 3;

/// Requote at least this often even if nothing moved.
const REQUOTE_SLOTS: u64 = 20;

/// A quote under a lot isn't sent: Phoenix's SOL base lot.
const SIZE_MIN: Lots = match Lots::new(1) {
    Ok(lot) => lot,
    Err(_) => panic!("one lot is in range"),
};

/// The takers' window, in slots: about 3 seconds.
const FLOW_WINDOW_SLOTS: u64 = 8;

/// When to pull a side: four fifths of at least 1 SOL of taker volume one
/// way, held 8 slots (about 3 seconds, a 10-second markout's third).
///
/// Measured with `luthor study` on 6,938 of the book maker's maker fills
/// on mainnet (2026-11-21/22, overnight): over 8 slots, fills after flow
/// against them marked out at -0.85 bp [-1.16, -0.54] against -0.55 bp
/// [-0.62, -0.48] for fills after no trade. The window separates them best
/// (3 slots has too few, 16 blurs them), the share is nearly always all
/// one way (SOL's trades are few and large, a median of 4.9 SOL), so the
/// threshold matters little and 1 SOL is a trade's size. The catch: only
/// 6% of fills follow any trade, so the guard moves the mean by about
/// 0.02 bp. Most bad fills are hit by the very trade that moves the price.
pub const GUARD_THRESHOLD_PPM: i64 = 600_000;
const GUARD_VOLUME_MIN_UNITS: u64 = 1;
const GUARD_HOLD_SLOTS: u64 = 8;

/// The strategy.
#[derive(Default)]
pub struct FlowMaker;

/// What it carries from step to step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Minding {
    sizing: Sizing,
    momentum: Momentum,
    requote: Requote,
    guard: Guard,
    /// The side pulled at the last step, to log only a change.
    pulled: Option<Pull>,
}

impl Invariant for Minding {
    fn holds(&self) -> bool {
        self.sizing.size <= self.sizing.cap
    }
}

impl Minding {
    /// Quoting half the cap a side, with the guard's volume in the
    /// session's lots.
    pub fn new(cap: Lots, lots_per_unit: u64) -> Self {
        let volume_min = GUARD_VOLUME_MIN_UNITS.saturating_mul(lots_per_unit);
        Minding {
            sizing: Sizing {
                size: cap.div_floor(QUOTE_PARTS_OF_CAP),
                cap,
                size_min: SIZE_MIN,
            },
            momentum: Momentum::new(MOMENTUM_STEPS),
            requote: Requote::new(REQUOTE_SLOTS),
            guard: Guard::new(GuardConfig {
                threshold_ppm: GUARD_THRESHOLD_PPM,
                volume_min: Lots::new(volume_min).unwrap_or(Lots::MAX),
                hold_slots: GUARD_HOLD_SLOTS,
            }),
            pulled: None,
        }
    }
}

impl Strategy for FlowMaker {
    type State = Minding;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Minding, ()) {
        let minding = Minding::new(session.limits.cap, lots_per_unit(&session.scale));
        log(&format!(
            "quoting off the book, minding the takers: cap {} lots, size {} lots, pull past \
             {GUARD_THRESHOLD_PPM} ppm of {GUARD_VOLUME_MIN_UNITS} unit over \
             {FLOW_WINDOW_SLOTS} slots, for {GUARD_HOLD_SLOTS}",
            minding.sizing.cap.get(),
            minding.sizing.size.get(),
        ));
        (minding, ())
    }

    fn decide(&self, minding: &Minding, market: &Market, _: &(), sheet: &mut Sheet) -> Minding {
        let mut next = *minding;
        let prices = market.prices;
        let (Some(best_bid), Some(best_ask)) = (prices.best_bid, prices.best_ask) else {
            return next;
        };
        let Some(mid) = Mid::of(best_bid, best_ask).filter(|_| best_ask > best_bid) else {
            return next;
        };
        let held = market.account.position;
        let slot = market.clock.slot;
        let view = View {
            best_bid,
            best_ask,
            oracle: prices.oracle,
            held,
            cap: next.sizing.cap,
            momentum_ppm: next.momentum.push(mid),
        };
        let flow = taker_flow(market.tape.iter(), VenueId::OWN, slot, FLOW_WINDOW_SLOTS);
        let pull = next.guard.update(slot, flow);
        if next.pulled != Some(pull) {
            log_pull(slot, pull, flow);
            next.pulled = Some(pull);
        }
        let targets = touch_targets(&view, &TouchConfig::default()).without(pull);
        let quotes = quotes(targets, held, next.sizing);
        if next.requote.due(slot, quotes) {
            place(sheet, quotes);
        }
        next
    }
}

fn log_pull(slot: u64, pull: Pull, flow: Option<Flow>) {
    let side = match pull {
        Pull::Neither => "quoting both sides",
        Pull::Bids => "pulling the bids",
        Pull::Asks => "pulling the asks",
    };
    let takers = flow.map_or("quiet".into(), |flow| {
        format!("{:+} ppm of {} lots", flow.share_ppm, flow.volume.get())
    });
    log(&format!("slot {slot}: {side} (takers {takers})"));
}

/// The session's lots per base unit. The kit's scale converts lots to base
/// units only, so this inverts one lot, once, at the start.
fn lots_per_unit(scale: &Scale) -> u64 {
    let one_lot = scale.base(SIZE_MIN);
    assert!(one_lot > 0.0, "a lot is a positive amount");
    (1.0 / one_lot).round() as u64
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(FlowMaker);

#[cfg(test)]
mod tests;
