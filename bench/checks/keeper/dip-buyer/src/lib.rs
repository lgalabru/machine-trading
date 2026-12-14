//! The keeper check's dip buyer: the tutorial's strategy (bots/first-strategy)
//! on NVDA, the market the check's scenarios crash. It buys half the cap 1%
//! under the start and holds through a fall past maintenance margin, so the
//! keeper has an account to liquidate.

use mtx_kit::prelude::*;

/// Buys a 1% dip below where the session started, sells the recovery.
#[derive(Clone, Copy, Default)]
struct BuyTheDip {
    /// The mark the session started at.
    start: Price,
}

impl Strategy for BuyTheDip {
    type Watch = Perp;

    // The perp the check's scenarios crash.
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        let nvda = session.perp("phoenix:perp:NVDA")?;
        self.start = nvda.mark_at_start()?;
        Ok(nvda.id)
    }

    fn step(&mut self, _now: &Now, perp: &Perp, intents: &mut Intents) {
        if perp.flat() && perp.mark.below(self.start, pct(1)) {
            log(&format!(
                "mark {}, 1% under the start: buying",
                perp.show_price(perp.mark)
            ));
            intents.on(perp).target(perp.cap.half());
        } else if perp.long() && perp.mark >= self.start {
            log("back to the start: selling");
            intents.on(perp).target(Position::FLAT);
        }
    }
}

mtx_kit::export!(BuyTheDip);
