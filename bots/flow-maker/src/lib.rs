//! The book maker, minding the takers: it quotes off the book like
//! `bots/book-maker`, and stops quoting the side one-sided takers are
//! hitting.
//!
//! On mainnet's SOL perp, the book maker's paper fills earn the half-spread
//! (+0.7 bp) and lose about 1.6 bp to the move after them: takers who know
//! the next tick fill it just before the price moves. Their orders come
//! one-sided first. So this maker watches the market's trades each step
//! (its `Tape`), and when the takers' recent volume is mostly one way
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
        quotes, touch_targets,
    },
    prelude::*,
};

/// The perp it quotes, as the mandate's universe names it.
const MARKET: &str = "phoenix:perp:SOL";

/// The momentum window, in steps (2 slots each: about 2.4 s).
const MOMENTUM_STEPS: usize = 3;

/// Requote at least this often even if nothing moved.
const REQUOTE_SLOTS: u64 = 20;

/// A quote under a lot isn't sent: Phoenix's SOL base lot.
const SIZE_MIN: Size = match Size::new(1) {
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
const GUARD_VOLUME_MIN_UNITS: f64 = 1.0;
const GUARD_HOLD_SLOTS: u64 = 8;

mtx_kit::watches! {
    /// The perp, and its trades since the last step.
    pub struct Booked, sources BookedSources {
        perp: Perp,
        tape: Tape,
    }
}

/// The strategy: its sizes, the mid's recent move, what it last quoted, the
/// takers' guard, and the side pulled at the last step (to log a change).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowMaker {
    sizing: Sizing,
    momentum: Momentum,
    requote: Requote,
    guard: Guard,
    pulled: Option<Pull>,
}

impl Default for FlowMaker {
    fn default() -> Self {
        FlowMaker {
            sizing: sizing(Size::ZERO),
            momentum: Momentum::new(MOMENTUM_STEPS),
            requote: Requote::new(REQUOTE_SLOTS),
            guard: guard(Size::MAX),
            pulled: None,
        }
    }
}

/// Quoting half the cap a side: two fills the same way reach it.
fn sizing(cap: Size) -> Sizing {
    Sizing {
        size: cap.half(),
        cap,
        size_min: SIZE_MIN,
    }
}

/// The takers' guard, pulling on at least `volume_min` of their volume.
fn guard(volume_min: Size) -> Guard {
    Guard::new(GuardConfig {
        threshold_ppm: GUARD_THRESHOLD_PPM,
        volume_min,
        hold_slots: GUARD_HOLD_SLOTS,
    })
}

impl Strategy for FlowMaker {
    type Watch = Booked;

    /// The perp it quotes, Phoenix's SOL: its book and its trades.
    fn start(&mut self, session: &Session) -> Result<BookedSources, Unresolved> {
        let sol = session.perp(MARKET)?;
        self.sizing = sizing(sol.cap);
        self.guard = guard(sol.units(GUARD_VOLUME_MIN_UNITS));
        log(&format!(
            "quoting off the book, minding the takers: cap {}, size {}, pull past \
             {GUARD_THRESHOLD_PPM} ppm of {GUARD_VOLUME_MIN_UNITS} unit over \
             {FLOW_WINDOW_SLOTS} slots, for {GUARD_HOLD_SLOTS}",
            sol.show(self.sizing.cap),
            sol.show(self.sizing.size),
        ));
        Ok(BookedSources {
            perp: sol.id,
            tape: sol.id.venue(),
        })
    }

    fn step(&mut self, now: &Now, booked: &Booked, intents: &mut Intents) {
        let Ok(perp) = &booked.perp.value else {
            return;
        };
        // Quote only off a book with both sides, not crossed.
        let (Some(best_bid), Some(best_ask)) = (perp.best_bid, perp.best_ask) else {
            return;
        };
        let Some(mid) = Mid::of(best_bid, best_ask).filter(|_| best_ask > best_bid) else {
            return;
        };
        let view = View {
            best_bid,
            best_ask,
            oracle: perp.oracle,
            held: perp.position,
            cap: self.sizing.cap,
            momentum_ppm: self.momentum.push(mid),
        };
        // No tape this step: no flow to guard against.
        let flow = booked
            .tape
            .value
            .as_ref()
            .ok()
            .and_then(|tape| tape.flow(now.slot, FLOW_WINDOW_SLOTS));
        let pull = self.guard.update(now.slot, flow);
        if self.pulled != Some(pull) {
            log_pull(now.slot, pull, flow);
            self.pulled = Some(pull);
        }
        let targets = touch_targets(&view, &TouchConfig::default()).without(pull);
        let quotes = quotes(targets, perp.position, self.sizing);
        if self.requote.due(now.slot, quotes) {
            place(intents, perp, quotes);
        }
    }

    fn holds(&self) -> bool {
        self.sizing.size <= self.sizing.cap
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

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(FlowMaker);

#[cfg(test)]
mod tests;
