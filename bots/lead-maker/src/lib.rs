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
//! the flow maker.
//!
//! Everything it does is `mtx_kit::making`'s, composed here.

use mtx_kit::{
    making::{
        Guard, GuardConfig, Lead, Mid, Momentum, PPM_WHOLE, Pull, Requote, Sizing, TouchConfig,
        View, lead_call, place, quotes, taker_flow, touch_targets, venue_mid,
    },
    prelude::*,
};

/// The quote's size, as a share of the position cap.
const QUOTE_PARTS_OF_CAP: u64 = 2;

/// The momentum window, in steps (2 slots each: about 2.4 s).
const MOMENTUM_STEPS: usize = 3;

/// Requote at least this often even if nothing moved.
const REQUOTE_SLOTS: u64 = 20;

/// Phoenix's SOL base lot.
const SIZE_MIN: Lots = match Lots::new(1) {
    Ok(lot) => lot,
    Err(_) => panic!("one lot is in range"),
};

/// The takers' guard, as the flow maker's (`bots/flow-maker`).
const FLOW_WINDOW_SLOTS: u64 = 8;
const FLOW_THRESHOLD_PPM: i64 = 600_000;
const FLOW_VOLUME_MIN_UNITS: u64 = 1;
const FLOW_HOLD_SLOTS: u64 = 8;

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

/// The strategy.
#[derive(Default)]
pub struct LeadMaker;

/// What it carries from step to step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Watching {
    sizing: Sizing,
    momentum: Momentum,
    requote: Requote,
    flow: Guard,
    /// The reference, if the session has it, its recent mids, and the pull
    /// its moves call for.
    reference: Option<VenueId>,
    lead: Lead,
    leading: Guard,
    /// The pulls at the last step, to log only a change.
    pulled: Option<(Pull, Pull)>,
}

impl Invariant for Watching {
    fn holds(&self) -> bool {
        self.sizing.size <= self.sizing.cap
    }
}

impl Watching {
    /// Quoting half the cap a side, minding the takers in the session's
    /// lots, and watching `reference` if the session has it.
    pub fn new(cap: Lots, lots_per_unit: u64, reference: Option<VenueId>) -> Self {
        let volume_min = FLOW_VOLUME_MIN_UNITS.saturating_mul(lots_per_unit);
        Watching {
            sizing: Sizing {
                size: cap.div_floor(QUOTE_PARTS_OF_CAP),
                cap,
                size_min: SIZE_MIN,
            },
            momentum: Momentum::new(MOMENTUM_STEPS),
            requote: Requote::new(REQUOTE_SLOTS),
            flow: Guard::new(GuardConfig {
                threshold_ppm: FLOW_THRESHOLD_PPM,
                volume_min: Lots::new(volume_min).unwrap_or(Lots::MAX),
                hold_slots: FLOW_HOLD_SLOTS,
            }),
            reference,
            lead: Lead::new(LEAD_WINDOW_SLOTS),
            // Any call from the lead pulls: the guard only holds it.
            leading: Guard::new(GuardConfig {
                threshold_ppm: PPM_WHOLE,
                volume_min: Lots::ZERO,
                hold_slots: LEAD_HOLD_SLOTS,
            }),
            pulled: None,
        }
    }
}

impl Strategy for LeadMaker {
    type State = Watching;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Watching, ()) {
        let reference = session.venue(REFERENCE);
        let watching = Watching::new(session.limits.cap, lots_per_unit(&session.scale), reference);
        log(&format!(
            "quoting off the book, minding the takers and {REFERENCE} ({}): cap {} lots, pull on \
             a {LEAD_PPM} ppm move over {LEAD_WINDOW_SLOTS} slots, for {LEAD_HOLD_SLOTS}",
            if reference.is_some() {
                "in the session"
            } else {
                "not in the session"
            },
            watching.sizing.cap.get(),
        ));
        (watching, ())
    }

    fn decide(&self, watching: &Watching, market: &Market, _: &(), sheet: &mut Sheet) -> Watching {
        let mut next = *watching;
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
        let takers = taker_flow(market.tape.iter(), VenueId::OWN, slot, FLOW_WINDOW_SLOTS);
        let by_flow = next.flow.update(slot, takers);
        let reference_mid = next.reference.and_then(|venue| venue_mid(market, venue));
        let moved = next.lead.push(slot, reference_mid);
        let by_lead = next.leading.hold(slot, lead_call(moved, LEAD_PPM));
        if next.pulled != Some((by_flow, by_lead)) {
            let reference = moved.map_or("no reference".into(), |moved| format!("{moved:+} ppm"));
            log(&format!(
                "slot {slot}: takers {by_flow:?}, {REFERENCE} {by_lead:?} ({reference})"
            ));
            next.pulled = Some((by_flow, by_lead));
        }
        let targets = touch_targets(&view, &TouchConfig::default())
            .without(by_flow)
            .without(by_lead);
        let quotes = quotes(targets, held, next.sizing);
        if next.requote.due(slot, quotes) {
            place(sheet, quotes);
        }
        next
    }
}

/// The session's lots per base unit. The kit's scale converts lots to base
/// units only, so this inverts one lot, once, at the start.
fn lots_per_unit(scale: &Scale) -> u64 {
    let one_lot = scale.base(SIZE_MIN);
    assert!(one_lot > 0.0, "a lot is a positive amount");
    (1.0 / one_lot).round() as u64
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(LeadMaker);

#[cfg(test)]
mod tests;
