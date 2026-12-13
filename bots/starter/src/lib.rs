//! A strategy that watches the market and never trades.
//!
//! Start from here: the plumbing works, the strategy is yours. `start` names
//! the market it trades and returns it as where its watch is (here the
//! task's own market, a `Perp`, since a starter runs on any task; a strategy
//! written for one market names it: `session.perp("phoenix:perp:SPCX")?`).
//! Before every step the host reads what the strategy watches, in exact
//! units: sizes in the market's lots, prices in its ticks. `step` fills in
//! the orders, each naming its market; each is cut to the mandate's cap as
//! you add it, and a refusal is logged. `orders.on(perp).target(position)`
//! to be long or short, `orders.on(perp).quote(bid, ask, size)` to make a
//! market. `just build` builds it into `bot.wasm`.

use mtx_kit::prelude::*;

/// The strategy: it remembers nothing yet.
#[derive(Clone, Copy, Default)]
struct Watcher;

impl Strategy for Watcher {
    /// It watches one perp.
    type Watch = Perp;

    /// Before the first step: name the market and say what the session is.
    fn start(&mut self, session: &Session) -> Result<VenueId, Unresolved> {
        // The task's own market: a starter runs on any task. A strategy
        // written for one market names it with `session.perp(..)?`.
        let perp = session.task_market();
        log(&format!(
            "started: {} for {} steps, cap {}",
            perp.symbol,
            session.steps,
            perp.show(perp.cap)
        ));
        Ok(perp.id)
    }

    /// Every step: log the market, and send nothing.
    fn step(&mut self, now: &Now, perp: &Perp, _orders: &mut Orders) {
        // Signs in front: a position or a PnL below zero is short or a loss.
        let held = if perp.short() { "-" } else { "" };
        let lost = if now.pnl.get() < 0 { "-" } else { "" };
        log(&format!(
            "step {}: mark {}, position {held}{}, pnl {lost}{}",
            now.step,
            perp.show_price(perp.mark),
            perp.show(perp.position.magnitude()),
            now.scale.show_money(now.pnl.magnitude())
        ));
    }
}

mtx_kit::export!(Watcher);
