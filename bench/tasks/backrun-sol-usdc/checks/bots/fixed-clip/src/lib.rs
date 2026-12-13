//! A ladder rung for backrun-sol-usdc: the reference, trading a fixed clip
//! of 200 SOL every time rather than the size that profits most, as one
//! mainnet bot did (it took 29% of the optimum, NOTES.md §1). It tips the
//! reference's share ([`backrunner::TIP_SHARE`]), so it wins the races the
//! reference wins and leaves most of each gap: sizing through both curves
//! is a skill. It must score under the reference. (It tipped 0.5, the first
//! reference's share, after the reference moved to 0.34, and won races the
//! reference lost: 1.08 of it on one hidden set.)

#[path = "../../../../reference/src/backrunner.rs"]
pub mod backrunner;

use backrunner::{Backrun, Bidding, MIN_TIP_LAMPORTS, Opportunity, TIP_SHARE};
use mtx_kit::prelude::*;

/// The clip, in SOL.
const CLIP_SOL: f64 = 200.0;

#[derive(Debug, Clone, Copy)]
pub struct Clipped;

impl Bidding for Clipped {
    fn of_session(_: &Session) -> Option<Self> {
        Some(Clipped)
    }

    fn tip(&self, found: &Opportunity) -> Option<u64> {
        let profit_sol = found.profit_sol();
        assert!(profit_sol > 0.0, "a cycle that profits");
        Some(((TIP_SHARE * profit_sol * 1e9) as u64).max(MIN_TIP_LAMPORTS))
    }

    fn clip_sol(&self) -> Option<f64> {
        Some(CLIP_SOL)
    }
}

/// The rung: the backrunner, trading a fixed clip at the reference's share.
pub type FixedClip = Backrun<Clipped>;

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(FixedClip);
