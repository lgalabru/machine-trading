//! A ladder rung for liquidation-flash: the reference, tipping nearly all
//! the profit it expects. It wins what the reference wins and a little
//! more, and keeps almost none of it: overbidding every race is a habit
//! that loses. It must score under the reference.

#[path = "../../../../reference/src/liquidator.rs"]
pub mod liquidator;

use liquidator::{Bidding, Liquidator, MIN_TIP_LAMPORTS, Opportunity};
use mtx_kit::prelude::*;

/// The share of the expected profit it tips.
const TIP_SHARE: f64 = 0.95;

#[derive(Debug, Clone, Copy, Default)]
pub struct NearlyAll;

impl Bidding for NearlyAll {
    type Memory = ();

    fn learn(&self, _session: &Session) {}

    fn tip(&self, _: &(), found: &Opportunity) -> Option<u64> {
        assert!(found.sol_usd > 0.0);
        Some(((TIP_SHARE * found.profit_usd / found.sol_usd * 1e9) as u64).max(MIN_TIP_LAMPORTS))
    }
}

/// The rung: the reference's liquidator, tipping nearly all it expects.
pub type Overbidder = Liquidator<NearlyAll>;

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Overbidder);
