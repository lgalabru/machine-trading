//! How this strategy bids to land a contested trade: its submission.
//!
//! Two strategies that find the same opportunity win or lose it on what they
//! offer the leader: a tip in a Jito bundle, or a priority fee. When `step`
//! sends a trade that others race for (an arbitrage, a backrun), it asks
//! `self.submission.offer(edge_lamports, now.fees.as_ref())` for the options
//! to send it with, and stays out on `None`. In the execution arena, seats
//! that differ only here are ranked against each other; live, the host holds
//! whatever this offers to the operator's bounds, so it bids on mainnet as it
//! was graded.

use mtx_kit::prelude::*;

/// This strategy's submission. It starts as mtx's default share of the edge;
/// change `offer` to bid your way, and `observe` to learn from what landed.
#[derive(Clone, Copy, Default)]
pub struct Bidding {
    /// The default this starts from: half the edge, at least Jito's least tip.
    share: ShareOfEdge,
}

impl Submission for Bidding {
    /// The options to send a trade that makes `edge_lamports` above its fees
    /// with, or `None` to stay out of it.
    fn offer(&mut self, edge_lamports: u64, fees: Option<&Fees>) -> Option<TxOptions> {
        // mtx's default: tip half the edge in a Jito bundle.
        self.share.offer(edge_lamports, fees)
    }

    /// Each step: what became of the strategy's sends, and the fee market.
    fn observe(&mut self, now: &Now) {
        // The default learns nothing; a bidder that adapts reads
        // `now.sends` (each send's state, slot and tip) here.
        self.share.observe(now);
    }
}
