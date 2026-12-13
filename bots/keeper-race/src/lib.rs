//! The liquidation keeper's smoke bot: it buys the dip like `first-strategy`
//! and holds, but cuts to a quarter of its size once the mark is 3% under
//! the start, before a leveraged account reaches maintenance margin. Beside
//! a bot that holds, it shows what a keeper's liquidation cost and what
//! reading the margin early saves.

use mtx_kit::prelude::*;

/// How far below the start the mark must fall before buying.
const DIP: Bps = pct(1);
/// How far below the start the mark must fall before cutting.
const CUT: Bps = pct(3);

/// Where the session started, and whether it has cut: it cuts once and then
/// holds what is left.
#[derive(Clone, Copy, Default)]
struct BuyAndCut {
    start: Price,
    cut: bool,
}

impl Strategy for BuyAndCut {
    type Watch = Perp;

    // The task's own perp: a smoke bot, run on whichever perp its check
    // names.
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        let perp = session.task_perp()?;
        self.start = perp.mark_at_start()?;
        Ok(perp.id)
    }

    fn step(&mut self, _now: &Now, perp: &Perp, intents: &mut Intents) {
        if self.cut {
            return;
        }
        if perp.flat() && perp.mark.below(self.start, DIP) {
            intents.on(perp).target(perp.cap.half());
        } else if perp.long() && perp.mark.below(self.start, CUT) {
            intents.on(perp).target(perp.cap.div_floor(8));
            self.cut = true;
        }
    }
}

mtx_kit::export!(BuyAndCut);
