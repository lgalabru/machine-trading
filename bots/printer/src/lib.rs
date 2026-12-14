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
    // What it watches: one perp.
    type Watch = Perp;

    /// Once, before the first step: which market it watches, and what
    /// doesn't change in the session.
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        // The task's own market: the printer runs on any perp task, to show what
        // it is. A strategy written for one market names it instead
        // (`session.perp("phoenix:perp:SPCX")?`).
        let perp = session.task_perp()?;
        println!(
            "{} for {} steps, from slot {} to {}",
            perp.symbol, session.steps, session.start_slot, session.end_slot
        );
        println!(
            "the mark starts at {}; I may hold up to {} {} either way",
            perp.show_price(perp.mark_at_start()?),
            perp.show(perp.cap),
            perp.symbol
        );
        Ok(perp.id)
    }

    /// Every step: what it watches, as it is now, and no intents.
    fn step(&mut self, now: &Now, perp: &Perp, _intents: &mut Intents) {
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
