//! The flow maker, watching an exchange: it quotes off Phoenix's book like
//! `bots/book-maker`, pulls the side one-sided takers hit like
//! `bots/flow-maker`, and pulls the side an exchange's move runs into
//! before Phoenix's book follows.
//!
//! SOL's price is made on the exchanges. On mtx-alpha, Binance's 1-second
//! returns lined up best with Phoenix's half a second later, and the book
//! maker's fills that came right after Binance moved against them (43% of
//! them) marked out at -1.38 bp [-2.09, -0.81], against -0.63 for fills
//! after no move and -0.12 for fills after a move their way. Those fills
//! are arbitrageurs taking quotes the exchange has already left behind.
//!
//! So when the reference venue ([`REFERENCE`], an exchange's book the live
//! runtime shows in `market.venues`, configured as `control.references`)
//! has moved [`LEAD_PPM`] or more over the last [`LEAD_WINDOW_SLOTS`], the
//! side the move runs into is pulled (the asks when the exchange rose) and
//! held [`LEAD_HOLD_SLOTS`]: about the time Phoenix takes to catch up.
//! Without a reference (none configured, or its stream stale) it quotes as
//! the flow maker. The reference must be one of the session's venues: a
//! venue's id is its place in the session, so a book the runtime shows in
//! the market but doesn't list in the session isn't seen.
//!
//! Everything it does is `mtx_kit::making`'s, composed here.

use mtx_kit::{
    making::{
        Guard, GuardConfig, Lead, Mid, Momentum, PPM_WHOLE, Pull, Requote, Sizing, TouchConfig,
        View, lead_call, place, quotes, touch_targets, venue_mid,
    },
    prelude::*,
};

/// The momentum window, in steps (2 slots each: about 2.4 s).
const MOMENTUM_STEPS: usize = 3;

/// Requote at least this often even if nothing moved.
const REQUOTE_SLOTS: u64 = 20;

/// Phoenix's SOL base lot.
const SIZE_MIN: Size = match Size::new(1) {
    Ok(lot) => lot,
    Err(_) => panic!("one lot is in range"),
};

/// The takers' guard, as the flow maker's (`bots/flow-maker`).
const FLOW_WINDOW_SLOTS: u64 = 8;
const FLOW_THRESHOLD_PPM: i64 = 600_000;
const FLOW_VOLUME_MIN_UNITS: f64 = 1.0;
const FLOW_HOLD_SLOTS: u64 = 8;

/// The perp it quotes, as the mandate's universe names it.
pub const MARKET: &str = "phoenix:perp:SOL";

/// The reference: Coinbase's SOL-USD book, as the runtime names it.
pub const REFERENCE: &str = "coinbase:spot:SOL-USD";

/// The exchange's move that pulls a side: a tick of SOL ($0.01 at $69 is
/// 1.45 bp) over 2 seconds (5 slots), the window the measurement used. A
/// basis point is 100 ppm.
pub const LEAD_WINDOW_SLOTS: u64 = 5;
pub const LEAD_PPM: i64 = 100;

/// How long a pull holds after the exchange last moved: 3 slots, about
/// 1.2 s, past the half second Phoenix takes to follow.
pub const LEAD_HOLD_SLOTS: u64 = 3;

mtx_kit::watches! {
    /// The perp, its trades since the last step, and the reference
    /// exchange's book.
    pub struct Watched, sources WatchedSources {
        perp: Perp,
        tape: Tape,
        reference: Venue,
    }
}

/// The strategy: its quoting, the takers' guard, the reference's recent
/// mids and the pull its moves call for, and the pulls at the last step
/// (to log only a change).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeadMaker {
    sizing: Sizing,
    momentum: Momentum,
    requote: Requote,
    flow: Guard,
    /// Whether the session has the reference: without it, its watch reads
    /// the perp, which isn't a reference.
    has_reference: bool,
    lead: Lead,
    leading: Guard,
    pulled: Option<(Pull, Pull)>,
}

impl Default for LeadMaker {
    fn default() -> Self {
        LeadMaker {
            sizing: sizing(Size::ZERO),
            momentum: Momentum::new(MOMENTUM_STEPS),
            requote: Requote::new(REQUOTE_SLOTS),
            flow: flow_guard(Size::MAX),
            has_reference: false,
            lead: Lead::new(LEAD_WINDOW_SLOTS),
            // Any call from the lead pulls: the guard only holds it.
            leading: Guard::new(GuardConfig {
                threshold_ppm: PPM_WHOLE,
                volume_min: Size::ZERO,
                hold_slots: LEAD_HOLD_SLOTS,
            }),
            pulled: None,
        }
    }
}

/// Quoting half the cap a side.
fn sizing(cap: Size) -> Sizing {
    Sizing {
        size: cap.half(),
        cap,
        size_min: SIZE_MIN,
    }
}

/// The takers' guard, pulling on at least `volume_min` of their volume.
fn flow_guard(volume_min: Size) -> Guard {
    Guard::new(GuardConfig {
        threshold_ppm: FLOW_THRESHOLD_PPM,
        volume_min,
        hold_slots: FLOW_HOLD_SLOTS,
    })
}

impl Strategy for LeadMaker {
    type Watch = Watched;

    /// The perp it quotes, Phoenix's SOL, and the reference if the session
    /// lists it: without one it quotes as the flow maker.
    fn start(&mut self, session: &Session) -> Result<WatchedSources, Unresolved> {
        let sol = session.perp(MARKET)?;
        let reference = session.market(REFERENCE).ok();
        self.sizing = sizing(sol.cap);
        self.flow = flow_guard(sol.units(FLOW_VOLUME_MIN_UNITS));
        self.has_reference = reference.is_some();
        log(&format!(
            "quoting off the book, minding the takers and {REFERENCE} ({}): cap {}, pull on \
             a {LEAD_PPM} ppm move over {LEAD_WINDOW_SLOTS} slots, for {LEAD_HOLD_SLOTS}",
            if self.has_reference {
                "in the session"
            } else {
                "not in the session"
            },
            sol.show(self.sizing.cap),
        ));
        Ok(WatchedSources {
            perp: sol.id,
            tape: sol.id.venue(),
            // Without the reference its watch reads the perp, and
            // `has_reference` keeps it from being taken for one.
            reference: reference.map_or(sol.id.venue(), |reference| reference.id),
        })
    }

    fn step(&mut self, now: &Now, watched: &Watched, intents: &mut Intents) {
        let Ok(perp) = &watched.perp.value else {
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
        let (by_flow, by_lead, moved) = self.pulls(now.slot, watched);
        if self.pulled != Some((by_flow, by_lead)) {
            let reference = moved.map_or("no reference".into(), |moved| format!("{moved:+} ppm"));
            log(&format!(
                "slot {}: takers {by_flow:?}, {REFERENCE} {by_lead:?} ({reference})",
                now.slot
            ));
            self.pulled = Some((by_flow, by_lead));
        }
        let targets = touch_targets(&view, &TouchConfig::default())
            .without(by_flow)
            .without(by_lead);
        let quotes = quotes(targets, perp.position, self.sizing);
        if self.requote.due(now.slot, quotes) {
            place(intents, perp, quotes);
        }
    }

    fn holds(&self) -> bool {
        self.sizing.size <= self.sizing.cap
    }
}

impl LeadMaker {
    /// The side the takers call to pull, the side the reference's move
    /// calls to pull, and that move in ppm, if the reference has a mid.
    fn pulls(&mut self, slot: u64, watched: &Watched) -> (Pull, Pull, Option<i64>) {
        let takers = watched
            .tape
            .value
            .as_ref()
            .ok()
            .and_then(|tape| tape.flow(slot, FLOW_WINDOW_SLOTS));
        let by_flow = self.flow.update(slot, takers);
        let reference_mid = watched
            .reference
            .value
            .as_ref()
            .ok()
            .filter(|_| self.has_reference)
            .and_then(venue_mid);
        let moved = self.lead.push(slot, reference_mid);
        let by_lead = self.leading.hold(slot, lead_call(moved, LEAD_PPM));
        (by_flow, by_lead, moved)
    }
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(LeadMaker);

#[cfg(test)]
mod tests;
