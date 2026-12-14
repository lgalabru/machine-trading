//! What the reference and the informed bot share: following the account's
//! value to halt past a drawdown, moving the position toward a target in
//! market orders a transaction can hold, and reading the session's exact
//! units as dollars and shares for a model that thinks in them. The
//! informed bot includes this file (`#[path]`), so the two trade with the
//! same mechanics and differ only in what sets the target.

use mtx_kit::{decide::units::FINE_BITS, prelude::*};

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

/// A position in shares.
pub fn shares(scale: &Scale, position: Position) -> f64 {
    let magnitude = scale.base(position.magnitude());
    if position.get() < 0 {
        -magnitude
    } else {
        magnitude
    }
}

/// A precise price in dollars: the mark, the oracle or the index between
/// ticks, as the venue reads them.
pub fn usd(scale: &Scale, price: FinePrice) -> f64 {
    let one_tick = Price::new(1).expect("one tick is in range");
    price.bits() as f64 / (1u128 << FINE_BITS) as f64 * scale.price(one_tick)
}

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
/// [`MAX_STEP_TRADE`] this step, in slices of [`SLICE`]: whole shares, so
/// whole lots, at a limit to the nearest tick.
pub fn toward(
    intents: &mut Intents,
    perp: PerpId,
    scale: &Scale,
    held: f64,
    target: f64,
    mark: f64,
) {
    assert!(mark > 0.0);
    let mut missing = (target - held).clamp(-MAX_STEP_TRADE, MAX_STEP_TRADE);
    let mut slices = 0;
    while missing.abs() >= 1.0 {
        let size = missing.abs().floor().min(SLICE);
        let share = if missing > 0.0 {
            1.0 + LIMIT_SHARE
        } else {
            1.0 - LIMIT_SHARE
        };
        // A whole number of shares at a positive price always converts; a
        // session whose units can't hold them trades nothing.
        let (Ok(lots), Ok(limit)) = (
            scale.lots(size, Rounding::Down),
            scale.ticks(round_cents(mark * share)),
        ) else {
            return;
        };
        // A refusal (no room under the cap) is a step with less to do.
        let _ = if missing > 0.0 {
            intents.on(perp).buy(lots, limit)
        } else {
            intents.on(perp).sell(lots, limit)
        };
        missing -= size.copysign(missing);
        slices += 1;
        assert!(slices <= SLICES_MAX);
    }
}

fn round_cents(usd: f64) -> f64 {
    (usd * 100.0).round() / 100.0
}
