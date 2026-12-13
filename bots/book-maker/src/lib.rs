//! A maker that quotes off the book, not the oracle.
//!
//! On mainnet the Phoenix book leads and the oracle follows: the gap
//! between the book's mid and the oracle predicts the oracle's next move
//! (correlation 0.74 four seconds ahead) and says nothing of the mid's, and
//! the spread is one tick nearly always. A maker quoting around the oracle
//! quotes around a price a few seconds old, 5 bps from the book on average,
//! and its "one tick inside" crosses the book: over half the oracle maker's
//! paper fills took liquidity, and its markouts were -2 to -3 bps.
//!
//! So this maker:
//!
//! - **anchors on the book**: it joins the best bid and ask, and steps one
//!   tick inside only where the spread leaves room without crossing;
//! - **never takes**: every quote is post-only, so a quote the book moved
//!   through is refused rather than filled as a taker;
//! - **skews against inventory in ticks**: holding long, its bid steps back
//!   and its ask stays at the touch, so fills shed the position;
//! - **steps back from a moving book**: when the mid ran more than a few
//!   bps over the last few steps, the side the move runs into (the ask in
//!   a rally) steps back, where a stale quote is picked off;
//! - **steps back when the oracle is far**: a wide gap is a fast market
//!   the book is still finding; both sides step back.
//!
//! The quoting is `mtx_kit::making`'s ([`touch_targets`] with its default
//! [`TouchConfig`]), shared with the flow maker and tested there, in the
//! venue's ticks and lots.
//!
//! It requotes only when a target price changes, or every
//! [`REQUOTE_SLOTS`], to keep its transactions few.

use mtx_kit::{
    making::{Mid, Momentum, Requote, Sizing, TouchConfig, View, place, quotes, touch_targets},
    prelude::*,
};

/// The perp it quotes, as the mandate's universe names it.
const MARKET: &str = "phoenix:perp:SOL";

/// The momentum window, in steps (2 slots each: about 2.4 s).
const MOMENTUM_STEPS: usize = 3;

/// Requote at least this often even if nothing moved, so a quote refused
/// as crossing comes back.
const REQUOTE_SLOTS: u64 = 20;

/// A quote under a lot isn't worth a transaction: Phoenix's SOL base lot is
/// 0.001.
const SIZE_MIN: Size = match Size::new(1) {
    Ok(lot) => lot,
    Err(_) => panic!("one lot is in range"),
};

/// The strategy: its sizes, the mid's recent move and what it last quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BookMaker {
    sizing: Sizing,
    momentum: Momentum,
    requote: Requote,
}

impl Default for BookMaker {
    fn default() -> Self {
        BookMaker {
            sizing: sizing(Size::ZERO),
            momentum: Momentum::new(MOMENTUM_STEPS),
            requote: Requote::new(REQUOTE_SLOTS),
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

impl Strategy for BookMaker {
    type Watch = Perp;

    /// The perp it quotes: Phoenix's SOL, whose book leads its oracle.
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        let sol = session.perp(MARKET)?;
        self.sizing = sizing(sol.cap);
        log(&format!(
            "quoting off the book: cap {}, quote size {}",
            sol.show(self.sizing.cap),
            sol.show(self.sizing.size)
        ));
        Ok(sol.id)
    }

    fn step(&mut self, now: &Now, perp: &Perp, intents: &mut Intents) {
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
        let targets = touch_targets(&view, &TouchConfig::default());
        let quotes = quotes(targets, perp.position, self.sizing);
        if self.requote.due(now.slot, quotes) {
            place(intents, perp, quotes);
        }
    }

    fn holds(&self) -> bool {
        self.sizing.size <= self.sizing.cap
    }
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(BookMaker);
