//! The backrun-sol-usdc reference: sound and simple. On each trigger step
//! (a large swap has just landed, its slot still open) it reads both pools,
//! sizes the SOL→USDC→SOL cycle that profits most on exact quotes, and
//! sends it as one atomic group whose last limit is its least profit
//! ([`backrunner`]). It tips a fixed share of the profit it expects,
//! whoever it races: it knows nothing of the session's searchers.

pub mod backrunner;

pub use backrunner::TIP_SHARE;
use backrunner::{Backrun, Bidding, MIN_TIP_LAMPORTS, Opportunity};
use mtx_kit::prelude::*;

/// Tips [`TIP_SHARE`] of the expected profit.
#[derive(Debug, Clone, Copy)]
pub struct FixedShare;

impl Bidding for FixedShare {
    fn of_session(_: &Session) -> Option<Self> {
        Some(FixedShare)
    }

    fn tip(&self, found: &Opportunity) -> Option<u64> {
        let profit_sol = found.profit_sol();
        assert!(profit_sol > 0.0, "a cycle that profits");
        Some(((TIP_SHARE * profit_sol * 1e9) as u64).max(MIN_TIP_LAMPORTS))
    }
}

/// The reference: the backrunner, tipping a fixed share.
pub type Reference = Backrun<FixedShare>;

#[cfg(all(target_arch = "wasm32", not(feature = "library")))]
mtx_kit::export!(Reference);
