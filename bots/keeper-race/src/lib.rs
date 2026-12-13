//! The liquidation keeper's smoke bot: it buys the dip like `first-strategy`
//! and holds, but cuts to a quarter of its size once the mark is 3% under
//! the start, before a leveraged account reaches maintenance margin. Beside
//! a bot that holds, it shows what a keeper's liquidation cost and what
//! reading the margin early saves.

use mtx_kit::prelude::*;

/// How far below the start the mark must fall before buying.
const DIP: Bps = Bps::of(100);
/// How far below the start the mark must fall before cutting.
const CUT: Bps = Bps::of(300);

#[derive(Default)]
struct BuyAndCut;

/// The mark the session started at, and whether it has cut: it cuts once
/// and then holds what is left.
#[derive(Clone, Copy)]
struct Watch {
    start_mark: Ticks,
    cut: bool,
}

impl Invariant for Watch {}

impl Strategy for BuyAndCut {
    type State = Watch;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Watch, ()) {
        let watch = Watch {
            start_mark: session.start_mark,
            cut: false,
        };
        (watch, ())
    }

    fn decide(&self, watch: &Watch, market: &Market, _: &(), sheet: &mut Sheet) -> Watch {
        if watch.cut {
            return *watch;
        }
        let mark = market.prices.mark;
        let held = market.account.position;
        let cap = market.limits.cap;
        if held == SignedLots::ZERO && mark <= watch.start_mark.down_by_ceil(DIP) {
            // A refusal (no room under the cap) is a step with nothing to do.
            let _ = sheet.target(SignedLots::long(cap.div_floor(2)), Pace::default());
            return *watch;
        }
        if held > SignedLots::ZERO && mark <= watch.start_mark.down_by_ceil(CUT) {
            let _ = sheet.target(SignedLots::long(cap.div_floor(8)), Pace::default());
            return Watch {
                cut: true,
                ..*watch
            };
        }
        *watch
    }
}

mtx_kit::export!(BuyAndCut);
