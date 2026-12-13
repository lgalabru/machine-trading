//! A strategy built to be proved: [`Decide`]. Exact units, plain values, a
//! pure step, and a sheet that keeps the mandate as each line is added
//! (`docs/rfd/0009-proving-strategy-invariants.md`).
//!
//! ```
//! use mtx_kit::decide::*;
//!
//! /// Buys a dip of `dip` below the highest mark seen, sells back at it.
//! struct FadeTheDip {
//!     dip: Bps,
//!     pace: Pace,
//! }
//!
//! #[derive(Clone, Copy)]
//! struct Peak(Ticks);
//!
//! impl Invariant for Peak {}
//!
//! impl Decide for FadeTheDip {
//!     type State = Peak;
//!
//!     fn init(&self, _session: &Session) -> Peak {
//!         Peak(Ticks::ZERO)
//!     }
//!
//!     fn decide(&self, peak: &Peak, market: &Market, sheet: &mut Sheet) -> Peak {
//!         let mark = market.prices.mark;
//!         let peak = Peak(peak.0.max(mark));
//!         let cap = SignedLots::new(market.limits.cap.get() as i64).expect("a cap is in range");
//!         // A refusal (already there, no room) is a step with nothing to do.
//!         if mark <= peak.0.down_by_ceil(self.dip) {
//!             let _ = sheet.target(cap, self.pace);
//!         } else if mark >= peak.0 {
//!             let _ = sheet.target(SignedLots::ZERO, self.pace);
//!         }
//!         peak
//!     }
//! }
//!
//! // It runs on every host a `Strategy` runs on.
//! let scale = Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap();
//! let pace = Pace {
//!     per_step_max: Lots::new(5_000).unwrap(),
//!     min_trade: Lots::new(1).unwrap(),
//!     slippage: Bps::new(50).unwrap(),
//! };
//! let mut strategy = Decided::new(FadeTheDip { dip: Bps::new(300).unwrap(), pace }, scale);
//! ```
//!
//! - **Exact units** ([`units`]): [`Lots`], [`SignedLots`], [`Ticks`],
//!   [`QuoteAtoms`], [`Bps`], each bounded and a type of its own. Floats
//!   stay at the edge ([`Scale`]), which rounds toward the mandate.
//! - **Plain values**: [`Market`] and [`Sheet`] are small `Copy` structs
//!   with no heap, so Kani ranges over every one of them.
//! - **A pure step**: [`Decide::decide`] reads the state and the market and
//!   returns the next state; parameters live in `&self` and don't change.
//!   It can't fail: a line the sheet refuses is a step with less to do.
//! - **A sheet that keeps the mandate**: each line is cut to the cap (and a
//!   reduce-only one to flat) as it is added, and what the method returns
//!   is what will be sent.
//! - **An invariant on the state** ([`Invariant`]): checked after every
//!   step, and what an inductive proof assumes and proves.

mod edge;
mod market;
mod sheet;
pub mod units;

#[cfg(kani)]
mod proofs;

pub use edge::{EdgeError, Scale};
pub use market::{Account, Clock, Limits, Market, Prices, Session};
pub use sheet::{LINES_MAX, Line, Pace, Placement, Refusal, Sheet};
pub use units::{Bps, Lots, OutOfRange, QuoteAtoms, SignedLots, SignedQuoteAtoms, Ticks};

pub use crate::Side;

use crate::{BotResult, Orders, Strategy};

/// What must hold of a strategy's state between steps. The default says
/// nothing; a strategy that keeps a moving average, a window or a counter
/// says what bounds it, and a proof can then start from any state that
/// holds rather than only from the first.
pub trait Invariant {
    fn holds(&self) -> bool {
        true
    }
}

impl Invariant for () {}

/// A strategy as a pure function of its state and the market.
pub trait Decide {
    /// Everything the strategy carries from one step to the next: fixed
    /// size, no heap.
    type State: Copy + Invariant;

    /// The state before the first step.
    fn init(&self, session: &Session) -> Self::State;

    /// Decide from the market as it is now: fill in the sheet, and return
    /// the state for the next step.
    fn decide(&self, state: &Self::State, market: &Market, sheet: &mut Sheet) -> Self::State;
}

/// A [`Decide`] as a [`Strategy`], so it runs as a component, as a process
/// and under [`step_offline`](crate::step_offline): the host's market is
/// converted to exact units at each step, and the sheet back to orders.
pub struct Decided<D: Decide> {
    strategy: D,
    scale: Scale,
    state: Option<D::State>,
}

impl<D: Decide> Decided<D> {
    pub fn new(strategy: D, scale: Scale) -> Self {
        Decided { strategy, scale, state: None }
    }

    /// The state after the last step, if the session started.
    pub fn state(&self) -> Option<&D::State> {
        self.state.as_ref()
    }
}

impl<D: Decide> Strategy for Decided<D> {
    fn start(&mut self, session: &crate::Session) -> BotResult {
        let session = self.scale.session(session)?;
        let state = self.strategy.init(&session);
        assert!(state.holds(), "a strategy's first state keeps its invariant");
        self.state = Some(state);
        Ok(())
    }

    /// A market with no exact units (a price that isn't a number, a cap out
    /// of range) skips the step, as any step error does.
    fn step(&mut self, market: &crate::Market, orders: &mut Orders) -> BotResult {
        let state = self.state.ok_or("a step before the session started")?;
        let market = self.scale.market(market)?;
        let mut sheet = Sheet::for_market(&market);
        let next = self.strategy.decide(&state, &market, &mut sheet);
        assert!(next.holds(), "a strategy's state keeps its invariant");
        self.state = Some(next);
        write_orders(&sheet, &self.scale, orders);
        Ok(())
    }
}

/// The sheet's lines as the host's orders, in the same order.
fn write_orders(sheet: &Sheet, scale: &Scale, orders: &mut Orders) {
    for line in sheet.lines() {
        match line {
            Line::Take { side, size, limit, reduce_only } => {
                let (size, limit) = (scale.base(size), scale.price(limit));
                match side {
                    Side::Bid => orders.buy(size, limit),
                    Side::Ask => orders.sell(size, limit),
                };
                if reduce_only {
                    orders.reduce_only();
                }
            }
            Line::Rest { side, price, size, placement } => {
                let (price, size) = (scale.price(price), scale.base(size));
                match side {
                    Side::Bid => orders.bid(price, size),
                    Side::Ask => orders.ask(price, size),
                };
                if placement == Placement::PostOnly {
                    orders.post_only();
                }
            }
            Line::CancelAll => {
                orders.cancel_all();
            }
        }
    }
}

#[cfg(test)]
mod tests;
