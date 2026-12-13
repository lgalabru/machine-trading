//! A strategy that watches the market and never trades.
//!
//! Start from here: the plumbing works, the strategy is yours. Before every
//! step the host reads the market, in exact units (lots, ticks, atoms), and
//! the feeds the strategy declared; `decide` fills in the sheet. Each line
//! is cut to the mandate's cap as you add it, and what a method returns is
//! what will be sent: `sheet.target(position, Pace::default())` to be long
//! or short, `sheet.quote(bid, ask, size)` to make a market. `just build`
//! builds it into `bot.wasm`.

use mtx_kit::{decide::*, log};

#[derive(Default)]
struct Watcher;

impl Strategy for Watcher {
    type State = ();
    type Feeds = ();

    fn init(&self, session: &Session) -> ((), ()) {
        log(&format!("started: {} steps, cap {} lots", session.steps, session.limits.cap.get()));
        ((), ())
    }

    fn decide(&self, _: &(), market: &Market, _: &(), _sheet: &mut Sheet) {
        log(&format!(
            "step {}: mark {} ticks, position {} lots, pnl {} atoms",
            market.clock.step,
            market.prices.mark.get(),
            market.account.position.get(),
            market.account.pnl.get()
        ));
    }
}

mtx_kit::export!(Decided<Watcher>);
