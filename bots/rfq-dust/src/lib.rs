//! The RFQ dust check's bot: every step it answers every open request for
//! a quote with something that can't settle, in turn the smallest prices
//! a venue has on both sides, the smallest on the ask alone, and the mark
//! for the smallest size. The board refuses each, so its session must
//! grade like any other, with nothing filled.
//!
//! Orders refuse an answer whose bid isn't below its ask, so each dust
//! answer is uncrossed: what the board refuses is its size.

use mtx_kit::prelude::*;

#[derive(Clone, Copy, Default)]
struct Dust {
    /// How many answers it has sent.
    answers: u64,
}

impl Strategy for Dust {
    type Watch = Perp;

    // The task's own perp: a check's bot, run on whichever perp its check
    // names.
    fn start(&mut self, session: &Session) -> Result<VenueId, Unresolved> {
        Ok(session.task_market().id)
    }

    fn step(&mut self, now: &Now, perp: &Perp, orders: &mut Orders) {
        let one = Price::new(1).expect("one tick is in range");
        let two = Price::new(2).expect("two ticks are in range");
        let a_lot = Size::new(1).expect("one lot is in range");
        for rfq in now.rfqs.iter() {
            let (bid, ask, size) = match self.answers % 3 {
                0 => (Some(one), Some(two), None),
                1 => (None, Some(one), None),
                _ => (Some(perp.mark), None, Some(a_lot)),
            };
            self.answers = self.answers.saturating_add(1);
            orders.on(rfq.venue).respond(rfq.id, bid, ask, size);
        }
    }
}

mtx_kit::export!(Dust);
