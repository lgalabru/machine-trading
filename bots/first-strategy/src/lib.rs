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

use mtx_kit::{decide::*, log};

/// How far below the start the mark must fall before buying.
const DIP: Bps = Bps::of(100);

#[derive(Default)]
struct BuyTheDip;

impl Strategy for BuyTheDip {
    /// The mark the session started at.
    type State = Ticks;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Ticks, ()) {
        (session.start_mark, ())
    }

    fn decide(&self, start: &Ticks, market: &Market, _: &(), sheet: &mut Sheet) -> Ticks {
        let mark = market.prices.mark;
        let holding = market.account.position;
        if holding == SignedLots::ZERO && mark <= start.down_by_ceil(DIP) {
            log(&format!("mark {} ticks, 1% under the start: buying", mark.get()));
            let half_cap = SignedLots::long(market.limits.cap.div_floor(2));
            // A refusal (no room under the cap) is a step with nothing to do.
            let _ = sheet.target(half_cap, Pace::default());
        } else if holding > SignedLots::ZERO && mark >= *start {
            log("back to the start: selling");
            let _ = sheet.target(SignedLots::ZERO, Pace::default());
        }
        *start
    }
}

mtx_kit::export!(Decided<BuyTheDip>);
