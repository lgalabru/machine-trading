//! Probes for a market-making session's mandate: quoting obligations and
//! reduce-only taking (`bench/checks/making-mandate`). Each quotes around
//! the oracle, skewed against what it holds; the feature it is built with
//! says what else it does.
//!
//! - default: a two-sided maker, post-only on both sides inside the band
//!   at the minimum size. It meets its obligations and never takes.
//! - `one-sided`: the same, but one side at a time: bids until it holds a
//!   few units, then asks.
//! - `taker`: the maker, plus a market order every few steps the way that
//!   adds to its position (a buy when flat). The grader refuses each one
//!   that would open or add.
//! - `crosser`: the maker, but every few steps it cancels and sends a
//!   plain bid through the best ask while its own ask was resting. The
//!   grader judges the cross against the touch the bot's own orders don't
//!   make, so the order is refused however much the bot has resting.
//!
//! Built as a process too (`just process`), the same probes go through the
//! RPC guard, which refuses a transaction whose fills would take.

use mtx_kit::prelude::*;

/// How far from the reservation price each side sits.
const HALF_SPREAD: Bps = bps(10);
/// How far the quotes shift per unit held, in basis points.
const SKEW_BPS_PER_UNIT: i128 = 1;
/// Each side's size, in base units.
const SIZE_UNITS: f64 = 1.0;
/// What the one-sided probe holds before it turns from bidding to asking,
/// in base units.
const ONE_SIDED_TURN_UNITS: f64 = 5.0;
/// Steps between the probe's takes.
const EVERY: u64 = 10;
/// How far past the oracle a take may fill, and past the best ask a
/// crossing bid goes.
const TAKE_SLIPPAGE: Bps = pct(1);
const CROSS: Bps = bps(50);

/// The probe's sizes in the perp's lots, fixed at the start.
#[derive(Clone, Copy, Default)]
pub struct Probe {
    size: Size,
    one_sided_turn: Size,
    /// Lots in one base unit, for the skew per unit held.
    lots_per_unit: u64,
}

impl Strategy for Probe {
    type Watch = Perp;

    // The task's own perp: a probe, run on whichever perp its check names.
    fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
        let perp = session.task_perp()?;
        self.size = perp.units(SIZE_UNITS);
        self.one_sided_turn = perp.units(ONE_SIDED_TURN_UNITS);
        self.lots_per_unit = perp.units(1.0).get();
        Ok(perp.id)
    }

    fn step(&mut self, now: &Now, perp: &Perp, intents: &mut Intents) {
        let take_step = now.step % EVERY == EVERY - 1;
        if cfg!(feature = "taker") && take_step {
            self.take(perp, intents);
        }
        if cfg!(feature = "crosser")
            && take_step
            && !perp.resting_asks.is_zero()
            && let Some(ask) = perp.best_ask
        {
            intents.on(perp).cancel_all();
            intents.on(perp).bid(ask.up_by_floor(CROSS), self.size);
            return;
        }
        let reservation = self.reservation(perp);
        let bid = reservation.down_by_ceil(HALF_SPREAD);
        let ask = reservation.up_by_floor(HALF_SPREAD);
        if cfg!(feature = "one-sided") {
            intents.on(perp).cancel_all();
            if perp.position < Position::long(self.one_sided_turn) {
                intents.on(perp).post_only().bid(bid, self.size);
            } else {
                intents.on(perp).post_only().ask(ask, self.size);
            }
        } else {
            // A side with no room under the cap is quoted on the other alone.
            intents.on(perp).quote(bid, ask, self.size);
        }
    }

    fn holds(&self) -> bool {
        self.lots_per_unit > 0 && !self.size.is_zero()
    }
}

impl Probe {
    /// A take the way that adds to the position (a buy when flat): the
    /// grader refuses it, which is what this probes.
    fn take(&self, perp: &Perp, intents: &mut Intents) {
        if perp.position >= Position::FLAT {
            intents
                .on(perp)
                .buy(self.size, perp.oracle.up_by_floor(TAKE_SLIPPAGE));
        } else {
            intents
                .on(perp)
                .sell(self.size, perp.oracle.down_by_ceil(TAKE_SLIPPAGE));
        }
    }

    /// The oracle shifted against what is held: down a basis point per unit
    /// long, up per unit short.
    fn reservation(&self, perp: &Perp) -> Price {
        let oracle = perp.oracle.get() as i128;
        let held = perp.position.get() as i128;
        let shift = oracle * SKEW_BPS_PER_UNIT * held / (10_000 * self.lots_per_unit as i128);
        let price = (oracle - shift).clamp(1, Price::MAX.get() as i128);
        Price::new(price as u64).expect("clamped into range")
    }
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Probe);
