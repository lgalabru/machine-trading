//! The tutorial's second strategy: buy a dip, sell the recovery.
//!
//! When the mark falls 1% below where the session started, it buys half the
//! cap; when the mark is back where it started, it sells it all. A
//! flash-crash session is made of such dips, and some of them don't come
//! back: watch what that costs.
//!
//! ```sh
//! mtx bot run --bot bots/first-strategy --debug
//! ```
//!
//! (`specs/guides/bots/first-strategy.md` walks through it.)

use mtx_kit::prelude::*;

/// Buys a 1% dip below where the session started, sells the recovery.
#[derive(Clone, Copy, Default)]
struct BuyTheDip {
    /// The mark the session started at.
    start: Price,
}

impl Strategy for BuyTheDip {
    type Watch = Perp;

    fn start(&mut self, session: &Session) {
        self.start = session.start_mark;
    }

    fn step(&mut self, _now: &Now, perp: &Perp, orders: &mut Orders) {
        if perp.flat() && perp.mark.below(self.start, pct(1)) {
            log(&format!(
                "mark {}, 1% under the start: buying",
                perp.show_price(perp.mark)
            ));
            orders.target(perp.cap.half());
        } else if perp.long() && perp.mark >= self.start {
            log("back to the start: selling");
            orders.target(Position::FLAT);
        }
    }
}

mtx_kit::export!(BuyTheDip);
