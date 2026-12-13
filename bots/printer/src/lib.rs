//! The tutorial's first strategy: it trades nothing, and prints what it is
//! handed, so you can see what a strategy works with. Run it step by step:
//!
//! ```sh
//! mtx bot run --bot bots/printer --debug
//! ```
//!
//! (`specs/guides/bots/first-strategy.md` walks through it.)

use mtx_kit::prelude::*;

#[derive(Default)]
struct Printer;

/// The session's units, kept to print the market in dollars and base units.
#[derive(Clone, Copy)]
struct Units(Scale);

impl Invariant for Units {}

impl Strategy for Printer {
    type State = Units;
    type Feeds = ();

    /// Once, before the first step: what doesn't change in the session.
    fn init(&self, session: &Session) -> (Units, ()) {
        let scale = session.scale;
        println!(
            "{} for {} steps, from slot {} to {}",
            session.symbol, session.steps, session.start_slot, session.end_slot
        );
        println!(
            "the mark starts at {:.2}; I may hold up to {} {} either way",
            scale.price(session.start_mark),
            scale.base(session.limits.cap),
            session.symbol
        );
        (Units(scale), ())
    }

    /// Every step: the market as it is now, and an empty order sheet.
    fn decide(&self, units: &Units, market: &Market, _: &(), _sheet: &mut Sheet) -> Units {
        let scale = units.0;
        let held = market.account.position;
        let sign = if held.get() < 0 { -1.0 } else { 1.0 };
        println!(
            "mark {:.2}, oracle {:.2}, holding {}",
            scale.price(market.prices.mark),
            scale.price(market.prices.oracle),
            sign * scale.base(held.magnitude())
        );
        if market.clock.is_last() {
            println!("the last step: the account is valued after it");
        }
        *units
    }
}

mtx_kit::export!(Printer);
