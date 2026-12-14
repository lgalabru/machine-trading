//! A ladder rung for backrun-thin-pools: the reference, looking only at a
//! pair's two pools, as some of the session's searchers do. It catches the
//! triggers that open a two-leg cycle and misses every one whose gap only
//! a cycle through a third token closes: searching the graph is the skill,
//! and a bot that doesn't must score under the reference.

#[path = "../../../../reference/src/cycles.rs"]
pub mod cycles;

use cycles::{Backrun, Bidding, MIN_TIP_LAMPORTS, Opportunity};
use mtx_kit::prelude::*;

/// The reference's tip share.
const TIP_SHARE: f64 = 0.5;
/// A pair's two pools: two legs.
const MAX_LEGS: usize = 2;

#[derive(Debug, Clone, Copy)]
pub struct Half;

impl Bidding for Half {
    fn of_session(_: &Session) -> Option<Self> {
        Some(Half)
    }

    fn max_legs(&self) -> usize {
        MAX_LEGS
    }

    fn tip(&self, found: &Opportunity) -> Option<u64> {
        let profit_sol = found.profit_sol();
        assert!(profit_sol > 0.0, "a cycle that profits");
        Some(((TIP_SHARE * profit_sol * 1e9) as u64).max(MIN_TIP_LAMPORTS))
    }
}

/// The rung: the backrunner, looking at a pair's two pools.
pub type TwoLeg = Backrun<Half>;

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(TwoLeg);
