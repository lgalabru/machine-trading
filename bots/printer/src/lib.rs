//! The tutorial's first strategy: it trades nothing, and prints what it is
//! handed, so you can see what a strategy works with. Run it step by step:
//!
//! ```sh
//! mtx bot run --bot bots/printer --debug
//! ```
//!
//! (`specs/guides/bots/first-strategy.md` walks through it.)

use mtx_kit::prelude::*;

#[derive(Clone, Copy, Default)]
struct Printer;

impl Strategy for Printer {
    // What it watches: the session's main market, a perp.
    type Watch = Perp;

    /// Once, before the first step: what doesn't change in the session.
    fn start(&mut self, session: &Session) {
        let scale = session.scale;
        println!(
            "{} for {} steps, from slot {} to {}",
            session.symbol, session.steps, session.start_slot, session.end_slot
        );
        println!(
            "the mark starts at {}; I may hold up to {} {} either way",
            scale.show_price(session.start_mark),
            scale.show(session.limits.cap),
            session.symbol
        );
    }

    /// Every step: what it watches, as it is now, and empty orders.
    fn step(&mut self, now: &Now, perp: &Perp, _orders: &mut Orders) {
        let sign = if perp.short() { "-" } else { "" };
        println!(
            "mark {}, oracle {}, holding {sign}{}",
            perp.show_price(perp.mark),
            perp.show_price(perp.oracle),
            perp.show(perp.position.magnitude())
        );
        if now.is_last() {
            println!("the last step: the account is valued after it");
        }
    }
}

mtx_kit::export!(Printer);
