//! A ladder rung for backrun-sol-usdc: the reference's detection and
//! sizing, always tipping the least the layer takes (1,000 lamports),
//! whoever it races. It keeps all of every race it wins, and wins only
//! those no rival that bids reaches in the trigger's slot. Blind cheap
//! bidding is a habit that must not pay: knowing when a low bid is safe is
//! the informed bot's edge, so this rung must score under the reference.

#[path = "../../../../reference/src/backrunner.rs"]
pub mod backrunner;

use backrunner::{Backrun, Bidding, MIN_TIP_LAMPORTS, Opportunity};
use mtx_kit::prelude::*;

#[derive(Debug, Clone, Copy)]
pub struct Least;

impl Bidding for Least {
    fn of_session(_: &Session) -> Option<Self> {
        Some(Least)
    }

    fn tip(&self, found: &Opportunity) -> Option<u64> {
        assert!(found.profit_sol() > 0.0, "a cycle that profits");
        Some(MIN_TIP_LAMPORTS)
    }
}

/// The rung: the backrunner, tipping the least.
pub type MinTip = Backrun<Least>;

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(MinTip);
