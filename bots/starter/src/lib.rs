//! A strategy that watches the market and never trades.
//!
//! Start from here: the plumbing works, the strategy is yours. `start` names
//! the market it trades and returns it as where its watch is. A starter runs
//! on any task (a perp, a pool, a lending reserve), so it watches the task's
//! own market as a `Venue`, which any kind of market is; a strategy written
//! for one market names it with its kind, `session.perp("phoenix:perp:SPCX")?`,
//! and watches a `Perp` (`type Watch = Perp;`). Before every step the host
//! reads what the strategy watches, in exact units: sizes in the market's
//! lots, prices in its ticks. `step` fills in the intents, each placed on its
//! market; each is cut to the mandate's cap as you add it, and a refusal is
//! logged. What a market offers depends on its kind: on a perp,
//! `intents.on(perp).target(position)` to be long or short and
//! `intents.on(perp).quote(bid, ask, size)` to make a market; on a pool,
//! `intents.on(pool).swap(..)`. How it bids to land a trade others race
//! for is its submission, in `submission.rs`. `just build` builds it into
//! `bot.wasm`.

mod submission;

use mtx_kit::prelude::*;

/// The strategy: it remembers nothing yet but how it bids.
#[derive(Clone, Copy, Default)]
struct Watcher {
    /// How it bids to land a contested trade (`submission.rs`).
    submission: submission::Bidding,
}

impl Strategy for Watcher {
    /// It watches one market, of any kind.
    type Watch = Venue;

    /// Before the first step: name the market and say what the session is.
    fn start(&mut self, session: &Session) -> Result<VenueId, Unresolved> {
        // The task's own market, whatever its kind: a starter runs on any
        // task. A strategy written for one market names it with
        // `session.perp(..)?`, `session.pool(..)?` or `session.reserve(..)?`.
        let market = session.task_market();
        log(&format!(
            "started: {} for {} steps, cap {}",
            market.symbol,
            session.steps,
            market.show(market.cap)
        ));
        Ok(market.id)
    }

    /// Every step: log the market, and send nothing.
    fn step(&mut self, now: &Now, venue: &Venue, _intents: &mut Intents) {
        // Its submission learns from what became of its sends first.
        self.submission.observe(now);
        // What the market reads this step: its best prices each way, `None`
        // for a side it has none on.
        let Venue(market) = venue;
        let show = |price: Option<Price>| {
            price.map_or("none".to_string(), |price| {
                market.scale.show_price(price).to_string()
            })
        };
        // The position held there, zero when the session doesn't read one.
        let position = market.position.unwrap_or(Position::FLAT);
        // Signs in front: a position or a PnL below zero is short or a loss.
        let held = if position < Position::FLAT { "-" } else { "" };
        let lost = if now.pnl.get() < 0 { "-" } else { "" };
        log(&format!(
            "step {}: bid {}, ask {}, position {held}{}, pnl {lost}{}",
            now.step,
            show(market.best_bid),
            show(market.best_ask),
            market.scale.show(position.magnitude()),
            now.scale.show_money(now.pnl.magnitude())
        ));
    }
}

mtx_kit::export!(Watcher);
