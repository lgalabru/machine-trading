//! How a strategy offers to land a contested send: its submission approach
//! (`docs/rfd/0013-inclusion-policies.md`).
//!
//! Two strategies that find the same opportunity win or lose it on what
//! they offer the leader. A [`Submission`] turns what a send stands to make
//! into the transaction options it goes with: a tip in a Jito bundle, or a
//! priority fee, or nothing (stay out). Swapping one is how two seats of
//! the execution arena differ only in how they bid, and the same options
//! carry over live: a host with a bundle delivery admits them against the
//! operator's bounds, so a strategy bids on mainnet exactly as it was
//! graded.
//!
//! [`ShareOfEdge`] is the default: half the edge, as mtx's own inclusion
//! policy tips by default. [`OutbidFloor`] aims from the fee market's tip
//! floor instead. A strategy writes its own by implementing the trait, and
//! learns from its sends' fates in [`Submission::observe`].
//!
//! ```ignore
//! let options = self.submission.offer(edge_lamports, now.fees.as_ref())?;
//! intents.atomic(Some(options), |route| { /* the swaps */ });
//! ```

use super::{Fees, Now};
use crate::{Route, TxOptions};

/// Jito's least tip, in lamports: the block engine refuses a bundle that
/// tips less (`docs.jito.wtf/lowlatencytxnsend`).
pub const TIP_LAMPORTS_MIN: u64 = 1_000;
/// Basis points in a whole.
const BPS: u64 = 10_000;

/// How a strategy offers to land a contested send.
pub trait Submission {
    /// The options to send an opportunity making `edge_lamports` above its
    /// fees and floor with, given the fee market where the session shows
    /// one; `None` stays out. Whatever it returns, a host holds it to the
    /// mandate and, live, to the operator's delivery bounds.
    fn offer(&mut self, edge_lamports: u64, fees: Option<&Fees>) -> Option<TxOptions>;

    /// Each step, before the strategy decides: what became of its sends
    /// (`now.sends`, with their slot and tip once landed) and the fee market.
    fn observe(&mut self, _now: &Now) {}
}

/// A tip of `bps` of the edge, at least `lamports_min`, in a Jito bundle:
/// mtx's default share. Stays out when the tip would take the whole edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareOfEdge {
    pub bps: u16,
    pub lamports_min: u64,
}

impl Default for ShareOfEdge {
    fn default() -> Self {
        Self {
            bps: 5_000,
            lamports_min: TIP_LAMPORTS_MIN,
        }
    }
}

impl Submission for ShareOfEdge {
    fn offer(&mut self, edge_lamports: u64, _fees: Option<&Fees>) -> Option<TxOptions> {
        assert!(u64::from(self.bps) <= BPS, "a share is at most the whole");
        let tip = share(edge_lamports, self.bps).max(self.lamports_min);
        bundled(tip, edge_lamports)
    }
}

/// A tip of the fee market's tip floor raised by `outbid_bps`, at most
/// `edge_bps_max` of the edge: what landed lately, a little more. Stays out
/// where the session shows no tip floor, or the aim passes its cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutbidFloor {
    pub outbid_bps: u16,
    pub edge_bps_max: u16,
}

impl Submission for OutbidFloor {
    fn offer(&mut self, edge_lamports: u64, fees: Option<&Fees>) -> Option<TxOptions> {
        assert!(
            u64::from(self.edge_bps_max) <= BPS,
            "a cap is at most the whole"
        );
        let floor = fees?.tip_floor?;
        let aim = u64::try_from(
            u128::from(floor) * (u128::from(BPS) + u128::from(self.outbid_bps)) / u128::from(BPS),
        )
        .unwrap_or(u64::MAX)
        .max(TIP_LAMPORTS_MIN);
        if aim > share(edge_lamports, self.edge_bps_max) {
            return None;
        }
        bundled(aim, edge_lamports)
    }
}

/// `bps` of `amount`, rounded down.
fn share(amount: u64, bps: u16) -> u64 {
    u64::try_from(u128::from(amount) * u128::from(bps) / u128::from(BPS))
        .expect("a share of a u64 fits a u64")
}

/// `tip` in a Jito bundle, unless it takes the whole edge.
fn bundled(tip: u64, edge_lamports: u64) -> Option<TxOptions> {
    if tip >= edge_lamports {
        return None;
    }
    assert!(tip >= TIP_LAMPORTS_MIN, "a bundle's tip is one Jito takes");
    Some(TxOptions {
        tip: Some(tip),
        route: Some(Route::Jito {
            bundle_only: true,
            dont_front: false,
        }),
        ..TxOptions::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tip(options: Option<TxOptions>) -> Option<u64> {
        options.map(|options| {
            assert!(
                matches!(
                    options.route,
                    Some(Route::Jito {
                        bundle_only: true,
                        ..
                    })
                ),
                "a tip goes in a bundle"
            );
            options.tip.expect("a tip")
        })
    }

    fn fees(tip_floor: Option<u64>) -> Fees {
        Fees {
            tip_floor,
            ..Fees::default()
        }
    }

    #[test]
    fn the_default_tips_half_the_edge_and_stays_out_where_that_takes_it_all() {
        let mut default = ShareOfEdge::default();
        assert_eq!(tip(default.offer(100_000, None)), Some(50_000));
        // Jito's least tip, where half is less.
        assert_eq!(tip(default.offer(1_500, None)), Some(1_000));
        assert_eq!(tip(default.offer(1_000, None)), None);
        assert_eq!(tip(default.offer(0, None)), None);
    }

    #[test]
    fn outbidding_the_floor_needs_a_floor_and_keeps_to_its_cap() {
        let mut outbid = OutbidFloor {
            outbid_bps: 1_000,
            edge_bps_max: 9_000,
        };
        assert_eq!(tip(outbid.offer(100_000, None)), None, "no fee market");
        assert_eq!(tip(outbid.offer(100_000, Some(&fees(None)))), None);
        assert_eq!(
            tip(outbid.offer(100_000, Some(&fees(Some(20_000))))),
            Some(22_000)
        );
        // 90% of 24,000 is 21,600: the aim is past it.
        assert_eq!(tip(outbid.offer(24_000, Some(&fees(Some(20_000))))), None);
        // A floor under Jito's least tip still tips the least.
        assert_eq!(
            tip(outbid.offer(100_000, Some(&fees(Some(10))))),
            Some(1_000)
        );
    }

    #[test]
    fn seats_that_differ_only_in_submission_offer_differently() {
        let mut seats: [Box<dyn Submission>; 2] = [
            Box::new(ShareOfEdge::default()),
            Box::new(ShareOfEdge {
                bps: 9_000,
                lamports_min: TIP_LAMPORTS_MIN,
            }),
        ];
        let offers: Vec<Option<u64>> = seats
            .iter_mut()
            .map(|seat| tip(seat.offer(100_000, None)))
            .collect();
        assert_eq!(offers, [Some(50_000), Some(90_000)]);
    }
}
