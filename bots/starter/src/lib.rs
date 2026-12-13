//! A strategy that watches the market and never trades.
//!
//! Start from here: the plumbing works, the strategy is yours. Before every
//! step the host reads what the strategy watches (here the session's main
//! market, a `Perp`), in exact units: sizes in the market's lots, prices in
//! its ticks. `step` fills in the orders; each is cut to the mandate's cap as
//! you add it, and a refusal is logged. `orders.target(position)` to be long
//! or short, `orders.quote(bid, ask, size)` to make a market. `just build`
//! builds it into `bot.wasm`.

use mtx_kit::prelude::*;

/// The strategy: it remembers nothing yet.
#[derive(Clone, Copy, Default)]
struct Watcher;

impl Strategy for Watcher {
    /// It watches the session's main market, a perp.
    type Watch = Perp;

    /// Before the first step: say what the session is.
    fn start(&mut self, session: &Session) {
        log(&format!(
            "started: {} for {} steps, cap {}",
            session.symbol,
            session.steps,
            session.scale.show(session.limits.cap)
        ));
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
