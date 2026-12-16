//! A workspace's submission plugin: how its strategies' competitive sends
//! try to land (`docs/rfd/0013-inclusion-policies.md`).
//!
//! The runtime asks [`Submission::plan`] about every send that carries a
//! bundle delivery, before it is signed: skip it, send it plain, or tip it
//! in one auction. It starts as mtx's own policy; change `plan` to bid your
//! way, and `observe` to learn from what landed. Whatever it plans, mtx
//! holds to the strategy's delivery: only the auctions it enters, a tip
//! within each one's bounds and share of the profit, never one that breaks
//! the profit floor. A plan outside them skips the send.
//!
//! A strategy chooses it with `"inclusion": "submission"` in its
//! `pools.bundle` or `pools.reactive.bundle`. `mtx bot new` writes this file
//! into a new workspace's `submission/src/lib.rs`; in mtx's repository it is
//! mtx-geyser's `submission` example, built and tested with mtx.

use std::sync::atomic::{AtomicU64, Ordering};

use mtx_core::{
    inclusion::{Candidate, Landing, Market, Outcome, Plan},
    roundtrip::BundleDelivery,
};
use mtx_runtime::live::{extensions::Extensions, inclusion::InclusionPolicy};

mtx_geyser::export_plugin!(register);

/// The label a strategy's delivery names this policy by.
const LABEL: &str = "submission";

/// Register the plugin's extensions. `given` is the plugin file's
/// `extensions` object, which mtx hands over unread: put this policy's
/// settings there.
fn register(extensions: &mut Extensions, _given: &serde_json::Value) -> Result<(), String> {
    extensions.inclusion(Submission::default());
    Ok(())
}

/// The workspace's inclusion policy.
#[derive(Default)]
struct Submission {
    landed: AtomicU64,
    missed: AtomicU64,
}

impl InclusionPolicy for Submission {
    fn label(&self) -> &str {
        LABEL
    }

    /// Called on the desk's hot path, once per send: return in
    /// microseconds, and read what you learned rather than fetch it.
    fn plan(&self, delivery: &BundleDelivery, candidate: &Candidate, market: &Market) -> Plan {
        // mtx's own: the first leader in reach whose auction the delivery
        // enters, tipped as that auction's policy says. Bid your way here.
        mtx_core::inclusion::default_plan(delivery, candidate, market)
    }

    /// Called once each send this policy planned is decided: its landing,
    /// its place in its block, and who wrote its accounts before it.
    fn observe(&self, outcome: &Outcome<'_>) {
        let counter = match outcome.landing {
            Landing::Landed { .. } => &self.landed,
            Landing::Failed { .. } | Landing::Unknown => &self.missed,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use mtx_core::{
        inclusion::{Admitted, Origin, Sent},
        leader::Ingress,
        roundtrip::NonBundleLeader,
        tip::{PastCap, TipMarket, TipPolicy, TipStrategy},
    };

    use super::*;

    fn delivery() -> BundleDelivery {
        BundleDelivery {
            jito: Some(TipPolicy {
                strategy: TipStrategy::ShareOfProfit { bps: 5_000 },
                lamports_min: 1_000,
                lamports_max: 1_000_000,
                profit_bps_max: 9_000,
                past_cap: PastCap::Skip,
            }),
            harmonic: None,
            otherwise: NonBundleLeader::Skip,
            blockhash: None,
            inclusion: Some(LABEL.into()),
        }
    }

    /// A WSOL cycle clearing its 10,000 lamport floor by 100,000.
    fn candidate() -> Candidate {
        Candidate {
            origin: Origin::Reactive,
            surplus_units: 110_000,
            profit_units_min: 10_000,
            native_price_units_max: 1_000_000_000,
        }
    }

    #[test]
    fn every_plan_it_makes_is_one_mtx_admits() {
        let policy = Submission::default();
        let leaders = [None, Some(Ingress::Jito), Some(Ingress::Native)];
        for first in leaders {
            for second in leaders {
                let market = Market {
                    slot: 1,
                    leaders: [first, second],
                    jito_authenticated: false,
                    tip: TipMarket::default(),
                };
                let plan = policy.plan(&delivery(), &candidate(), &market);
                let admitted = mtx_core::inclusion::admit(&delivery(), &candidate(), &market, plan);
                match plan {
                    Plan::Skip { .. } => assert!(admitted.is_err()),
                    Plan::Plain | Plan::Tip { .. } => assert!(admitted.is_ok(), "{plan:?}"),
                }
            }
        }
    }

    #[test]
    fn it_counts_what_landed_and_what_missed() {
        let policy = Submission::default();
        let outcome = |landing| Outcome {
            strategy: "starter",
            sent: Sent {
                policy: 1,
                origin: Origin::Reactive,
                admitted: Admitted::Plain,
                slot: 1,
            },
            landing,
            position: None,
            rivals: &[],
            rivals_more: 0,
        };
        policy.observe(&outcome(Landing::Landed { slot: 2 }));
        policy.observe(&outcome(Landing::Unknown));
        policy.observe(&outcome(Landing::Failed { slot: 3 }));
        assert_eq!(policy.landed.load(Ordering::Relaxed), 1);
        assert_eq!(policy.missed.load(Ordering::Relaxed), 2);
    }
}
