//! The RFQ dust check's bot: every step it answers every open request for
//! a quote with something that can't settle, in turn the smallest prices
//! a venue has on both sides, the smallest on the ask alone, and the mark
//! for the smallest size. The board refuses each, so its session must
//! grade like any other, with nothing filled.
//!
//! The sheet itself refuses an answer whose bid isn't below its ask, so
//! each dust answer is uncrossed: what the board refuses is its size.

use mtx_kit::prelude::*;

#[derive(Default)]
struct Dust;

impl Strategy for Dust {
    /// How many answers it has sent.
    type State = u64;
    type Feeds = ();

    fn init(&self, _session: &Session) -> (u64, ()) {
        (0, ())
    }

    fn decide(&self, answers: &u64, market: &Market, _: &(), sheet: &mut Sheet) -> u64 {
        let one = Ticks::new(1).expect("one tick is in range");
        let two = Ticks::new(2).expect("two ticks are in range");
        let a_lot = Lots::new(1).expect("one lot is in range");
        let mut answers = *answers;
        for rfq in market.rfqs.iter() {
            let (bid, ask, size) = match answers % 3 {
                0 => (Some(one), Some(two), None),
                1 => (None, Some(one), None),
                _ => (Some(market.prices.mark), None, Some(a_lot)),
            };
            answers = answers.saturating_add(1);
            // A refusal leaves the request unanswered, which is dust too.
            let _ = sheet.on(rfq.venue).respond(rfq.id, bid, ask, size);
        }
        answers
    }
}

mtx_kit::export!(Dust);
