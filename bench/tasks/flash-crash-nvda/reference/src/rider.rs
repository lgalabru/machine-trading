//! What the reference and the informed bot share: following the account's
//! value to halt past a drawdown, moving the position toward a target in
//! market orders a transaction can hold, and the session's units as floats
//! for a model that thinks in dollars and shares. The informed bot includes
//! this file (`#[path]`), so the two trade with the same mechanics and
//! differ only in what sets the target.

use mtx_kit::prelude::*;

/// Shares one market order carries: one that crosses much of the book
/// doesn't fit a transaction's compute budget.
pub const SLICE: f64 = 10.0;
/// The most the position moves in one step: half the cap, so a full turn
/// takes two steps and one step's mistake costs half as much.
pub const MAX_STEP_TRADE: f64 = 35.0;
/// How far past the mark a market order may fill: wide enough to fill
/// through a fast move, the mandate's cap bounds what it can cost.
const LIMIT_SHARE: f64 = 0.02;
/// The most market orders one step sends: [`MAX_STEP_TRADE`] in slices.
const SLICES_MAX: u32 = 4;

/// The session's units as floats: the model reads dollars and shares, the
/// sheet takes lots and ticks. A size rounds down to whole lots and a limit
/// to the nearest tick, as the venue would.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Units {
    base_per_lot: f64,
    quote_per_tick: f64,
}

impl Units {
    pub fn of(scale: &Scale) -> Units {
        let one_lot = Lots::new(1).expect("one lot is in range");
        let one_tick = Ticks::new(1).expect("one tick is in range");
        Units {
            base_per_lot: scale.base(one_lot),
            quote_per_tick: scale.price(one_tick),
        }
    }

    /// A price in dollars.
    pub fn usd(&self, price: Ticks) -> f64 {
        price.get() as f64 * self.quote_per_tick
    }

    /// A position in shares.
    pub fn shares(&self, position: SignedLots) -> f64 {
        position.get() as f64 * self.base_per_lot
    }

    /// Shares as whole lots, rounded down; nothing for what isn't a size.
    pub fn lots(&self, shares: f64) -> Lots {
        let lots = (shares / self.base_per_lot + LOTS_ROUNDING).floor();
        if !(lots.is_finite() && lots >= 0.0) {
            return Lots::ZERO;
        }
        Lots::new(lots as u64).unwrap_or(Lots::MAX)
    }

    /// A price in dollars to the nearest tick.
    pub fn ticks(&self, usd: f64) -> Ticks {
        let ticks = (usd / self.quote_per_tick).round();
        if !(ticks.is_finite() && ticks >= 0.0) {
            return Ticks::ZERO;
        }
        Ticks::new(ticks as u64).unwrap_or(Ticks::MAX)
    }

    pub fn holds(&self) -> bool {
        self.base_per_lot > 0.0 && self.quote_per_tick > 0.0
    }
}

/// How far below a whole lot a size divided by the lot's size may land and
/// still be that lot: the division of two decimal floats.
const LOTS_ROUNDING: f64 = 1e-9;

/// The account's value as the strategy follows it, from the mark and the
/// position: a halt once it has fallen `halt_usd` below its peak.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Account {
    value_usd: f64,
    peak_usd: f64,
    last_mark: Option<f64>,
    halted: bool,
}

impl Account {
    /// Follow one step: the position held through the move to `mark`.
    /// Returns whether the strategy is halted.
    pub fn step(&mut self, mark: f64, held: f64, halt_usd: f64) -> bool {
        assert!(mark > 0.0, "a mark is a price");
        assert!(halt_usd > 0.0);
        if let Some(last) = self.last_mark {
            self.value_usd += held * (mark - last);
        }
        self.last_mark = Some(mark);
        self.peak_usd = self.peak_usd.max(self.value_usd);
        assert!(self.peak_usd >= self.value_usd);
        if !self.halted && self.peak_usd - self.value_usd > halt_usd {
            mtx_kit::log("drawdown past the halt; closing and stopping");
            self.halted = true;
        }
        self.halted
    }

    pub fn holds(&self) -> bool {
        self.value_usd.is_finite() && self.peak_usd >= self.value_usd
    }
}

/// Market orders moving the position from `held` toward `target`, by up to
/// [`MAX_STEP_TRADE`] this step, in slices of [`SLICE`].
pub fn toward(sheet: &mut Sheet, units: &Units, held: f64, target: f64, mark: f64) {
    assert!(mark > 0.0);
    let mut missing = (target - held).clamp(-MAX_STEP_TRADE, MAX_STEP_TRADE);
    let mut slices = 0;
    while missing.abs() >= 1.0 {
        let size = missing.abs().floor().min(SLICE);
        let lots = units.lots(size);
        // A refusal (no room under the cap) is a step with less to do.
        let _ = if missing > 0.0 {
            sheet.buy(lots, units.ticks(round_cents(mark * (1.0 + LIMIT_SHARE))))
        } else {
            sheet.sell(lots, units.ticks(round_cents(mark * (1.0 - LIMIT_SHARE))))
        };
        missing -= size.copysign(missing);
        slices += 1;
        assert!(slices <= SLICES_MAX);
    }
}

fn round_cents(usd: f64) -> f64 {
    (usd * 100.0).round() / 100.0
}
