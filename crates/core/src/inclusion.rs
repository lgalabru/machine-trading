//! How a competitive send tries to land: the inclusion step between a
//! decided trade and its signature (`docs/rfd/0013-inclusion-policies.md`).
//!
//! A reactive cycle or a round trip that races other searchers wins or
//! loses on what it offers the leader, and leaders run different auctions
//! ([`crate::tip::Auction`]). An inclusion policy reads a [`Candidate`] (what
//! the send is worth) and the [`Market`] (who leads, what the auctions show)
//! and returns a [`Plan`]: skip it, send it plain, or tip in one auction.
//!
//! The policy only proposes. [`admit`] holds every plan to the strategy's
//! delivery, the bounds its operator wrote, before anything is signed: an
//! auction the delivery doesn't enter, a leader in reach that doesn't run
//! it, a tip outside the auction's bounds or past its share of the profit
//! is refused. A bad policy loses races; it can't spend past the mandate.
//!
//! [`default_plan`] is mtx's own policy: the first leader in reach whose
//! auction the delivery enters, tipped as that auction's [`TipPolicy`]
//! aims, else what [`BundleDelivery::otherwise`] says.
//!
//! What became of a send a policy planned comes back as an [`Outcome`], so
//! a policy can learn from its wins and losses.
//!
//! [`TipPolicy`]: crate::tip::TipPolicy

use crate::{
    leader::Ingress,
    roundtrip::{BundleDelivery, NonBundleLeader, Tip},
    tip::{Auction, TipMarket},
};

/// Inclusion policies a runtime holds at most, mtx's default among them:
/// an operator registers one per way it bids, a handful at most.
pub const POLICIES_MAX: usize = 8;
/// The longest label a policy is chosen by.
pub const LABEL_BYTES_MAX: usize = 64;
/// The label of mtx's own policy, [`default_plan`].
pub const DEFAULT_LABEL: &str = "default";

/// Which desk a send comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Origin {
    /// A same-slot cycle of the reactive desk.
    Reactive,
    /// A component's round trip through a pool desk.
    RoundTrip,
}

/// What a send is worth, in its settlement token's units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub origin: Origin,
    /// What the quoted return clears above the input ceiling and the fees.
    pub surplus_units: u64,
    /// What the send must keep of it: the strategy's profit floor.
    pub profit_units_min: u64,
    /// The most settlement units a SOL may cost, which tips convert at:
    /// the fewest lamports a unit buys, so a tip never takes more than its
    /// share at the true price.
    pub native_price_units_max: u64,
}

/// What the market shows when the send is decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Market {
    /// The newest slot the feed saw.
    pub slot: u64,
    /// The ingress of that slot's leader, then the next slot's: the
    /// leaders a send can still reach. `None` where the schedule or the
    /// client is unknown.
    pub leaders: [Option<Ingress>; 2],
    /// Whether our Jito bundles carry a whitelisted key, without which a
    /// BAM leader takes none.
    pub jito_authenticated: bool,
    /// Jito's landed tips, the strongest recent rival on the send's pools,
    /// and the compute it asks for.
    pub tip: TipMarket,
}

impl Market {
    /// Whether a leader in reach runs `auction`. Every leader orders plain
    /// sends by priority, even one whose client is unknown.
    pub fn reaches(&self, auction: Auction) -> bool {
        let mut leaders = self.leaders.into_iter().flatten();
        match auction {
            Auction::Jito => {
                leaders.any(|ingress| ingress.takes_jito_bundles(self.jito_authenticated))
            }
            Auction::Harmonic => leaders.any(Ingress::takes_harmonic_bundles),
            Auction::Priority => true,
        }
    }
}

/// What a policy proposes for a send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Don't send it, and why.
    Skip { reason: &'static str },
    /// Send it untipped over the strategy's usual routes.
    Plain,
    /// Offer `lamports` in `auction`: a Jito bundle's transfer, a Harmonic
    /// bundle's priority fee, or a plain send's priority fee.
    Tip { auction: Auction, lamports: u64 },
}

/// A plan the delivery admits, with its tip in both units it is paid in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admitted {
    Plain,
    Tipped { auction: Auction, tip: Tip },
}

impl Admitted {
    pub fn auction(&self) -> Option<Auction> {
        match self {
            Self::Plain => None,
            Self::Tipped { auction, .. } => Some(*auction),
        }
    }

    pub fn tip_lamports(&self) -> u64 {
        match self {
            Self::Plain => 0,
            Self::Tipped { tip, .. } => tip.lamports,
        }
    }
}

/// Hold `plan` to `delivery`: refused when it skips, when it sends plain
/// where the delivery sends nothing untipped, or when it tips in an auction
/// the delivery doesn't enter or no leader in reach runs, or outside that
/// auction's bounds, or past its share of what the send keeps above its
/// floor.
pub fn admit(
    delivery: &BundleDelivery,
    candidate: &Candidate,
    market: &Market,
    plan: Plan,
) -> Result<Admitted, &'static str> {
    match plan {
        Plan::Skip { reason } => Err(reason),
        Plan::Plain => match delivery.otherwise {
            NonBundleLeader::Skip => Err("the delivery sends nothing untipped"),
            NonBundleLeader::Plain | NonBundleLeader::Priority(_) => Ok(Admitted::Plain),
        },
        Plan::Tip { auction, lamports } => {
            let policy = delivery
                .policy(auction)
                .ok_or("the delivery doesn't enter this auction")?;
            if !market.reaches(auction) {
                return Err("no leader in reach runs this auction");
            }
            if !(policy.lamports_min..=policy.lamports_max).contains(&lamports) {
                return Err("the tip is outside its auction's bounds");
            }
            let excess = crate::roundtrip::excess_lamports(
                candidate.surplus_units,
                candidate.profit_units_min,
                candidate.native_price_units_max,
            )?;
            let cap = crate::tip::share(excess, policy.profit_bps_max);
            if lamports > cap {
                return Err("the tip is past its share of the profit");
            }
            let tip = crate::roundtrip::settle(
                lamports,
                candidate.surplus_units,
                candidate.profit_units_min,
                candidate.native_price_units_max,
            )?;
            assert!(tip.settlement_units + candidate.profit_units_min <= candidate.surplus_units);
            Ok(Admitted::Tipped { auction, tip })
        }
    }
}

/// mtx's own policy: a tip in the auction of the first reachable leader
/// whose engine the delivery enters (the newest slot's, then the next's),
/// sized by that auction's [`crate::tip::TipPolicy`], else what
/// `delivery.otherwise` says. An unknown leader takes no bundle.
pub fn default_plan(delivery: &BundleDelivery, candidate: &Candidate, market: &Market) -> Plan {
    let tipped = |auction: Auction| match delivery.tip(
        auction,
        candidate.surplus_units,
        candidate.native_price_units_max,
        candidate.profit_units_min,
        &market.tip,
    ) {
        Ok(tip) => Plan::Tip {
            auction,
            lamports: tip.lamports,
        },
        Err(reason) => Plan::Skip { reason },
    };
    for ingress in market.leaders.into_iter().flatten() {
        if delivery.jito.is_some() && ingress.takes_jito_bundles(market.jito_authenticated) {
            return tipped(Auction::Jito);
        }
        if delivery.harmonic.is_some() && ingress.takes_harmonic_bundles() {
            return tipped(Auction::Harmonic);
        }
    }
    match delivery.otherwise {
        NonBundleLeader::Skip => Plan::Skip {
            reason: "no leader in reach takes bundles",
        },
        NonBundleLeader::Plain => Plan::Plain,
        NonBundleLeader::Priority(_) => tipped(Auction::Priority),
    }
}

/// The plan a strategy's own transaction options ask for: a tip, which is
/// a Jito bundle's (the only auction a strategy's route names), else a
/// priority fee of `compute_unit_price` micro-lamports a unit over
/// `compute_unit_limit` units, rounded up, else nothing to ask (`None`):
/// the delivery's policy plans it.
pub fn requested(
    tip_lamports: Option<u64>,
    compute_unit_price: Option<u64>,
    compute_unit_limit: u32,
) -> Option<Plan> {
    if let Some(lamports) = tip_lamports {
        return Some(Plan::Tip {
            auction: Auction::Jito,
            lamports,
        });
    }
    let price = compute_unit_price.filter(|price| *price > 0)?;
    let lamports =
        (u128::from(price) * u128::from(compute_unit_limit)).div_ceil(MICRO_LAMPORTS_PER_LAMPORT);
    Some(Plan::Tip {
        auction: Auction::Priority,
        lamports: u64::try_from(lamports).unwrap_or(u64::MAX),
    })
}

/// Micro-lamports in a lamport, as a compute-unit price counts them.
const MICRO_LAMPORTS_PER_LAMPORT: u128 = 1_000_000;

/// What a send carries of the plan it was admitted on, so its outcome
/// reaches the policy that planned it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sent {
    /// The planning policy's place in the runtime's list; `None` when the
    /// strategy asked for the plan itself ([`requested`]), and learns from
    /// its own sends' fates.
    pub policy: Option<u8>,
    pub origin: Origin,
    pub admitted: Admitted,
    /// The newest slot the feed saw when it was planned.
    pub slot: u64,
}

/// How a send ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Landing {
    /// It ran in `slot` and succeeded.
    Landed { slot: u64 },
    /// It ran in `slot` and failed: it paid its fee, and a plain send's tip.
    Failed { slot: u64 },
    /// It wasn't seen landing before delivery gave up on it.
    Unknown,
}

/// What became of a send a policy planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome<'a> {
    /// The strategy that sent it.
    pub strategy: &'a str,
    pub sent: Sent,
    pub landing: Landing,
    /// Its own slot and place in its block, when the host saw it run.
    pub position: Option<(u64, u32)>,
    /// The transactions that wrote its accounts before it, first first,
    /// when the runtime watched for rivals: who beat it, and what they paid.
    pub rivals: &'a [crate::delivery::Rival],
    /// Rivals beyond those kept, counted only.
    pub rivals_more: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tip::{PastCap, TipPolicy, TipStrategy};

    fn policy(lamports_min: u64) -> TipPolicy {
        TipPolicy {
            strategy: TipStrategy::ShareOfProfit { bps: 5_000 },
            lamports_min,
            lamports_max: 1_000_000,
            profit_bps_max: 9_000,
            past_cap: PastCap::Skip,
        }
    }

    fn delivery(otherwise: NonBundleLeader) -> BundleDelivery {
        BundleDelivery {
            jito: Some(policy(1_000)),
            harmonic: Some(policy(1)),
            otherwise,
            blockhash: None,
            inclusion: None,
        }
    }

    /// A WSOL settlement: a unit is a lamport.
    fn candidate(surplus_units: u64) -> Candidate {
        Candidate {
            origin: Origin::Reactive,
            surplus_units,
            profit_units_min: 10_000,
            native_price_units_max: 1_000_000_000,
        }
    }

    fn market(leaders: [Option<Ingress>; 2]) -> Market {
        Market {
            slot: 7,
            leaders,
            jito_authenticated: false,
            tip: TipMarket::default(),
        }
    }

    #[test]
    fn the_default_tips_the_first_leader_in_reach_whose_auction_it_enters() {
        let delivery = delivery(NonBundleLeader::Skip);
        let candidate = candidate(110_000);
        // 50% of the 100,000 above the floor.
        let jito = Plan::Tip {
            auction: Auction::Jito,
            lamports: 50_000,
        };
        let harmonic = Plan::Tip {
            auction: Auction::Harmonic,
            lamports: 50_000,
        };
        let plan = |leaders| default_plan(&delivery, &candidate, &market(leaders));
        assert_eq!(plan([Some(Ingress::Jito), Some(Ingress::Harmonic)]), jito);
        assert_eq!(
            plan([Some(Ingress::Harmonic), Some(Ingress::Jito)]),
            harmonic
        );
        assert_eq!(plan([Some(Ingress::Native), Some(Ingress::Jito)]), jito);
        // An unauthenticated BAM leader takes no Jito bundle.
        assert!(matches!(
            plan([Some(Ingress::Bam), None]),
            Plan::Skip { .. }
        ));
        assert!(matches!(plan([None, None]), Plan::Skip { .. }));
    }

    #[test]
    fn the_default_falls_back_to_what_the_delivery_says_otherwise() {
        let candidate = candidate(110_000);
        let native = market([Some(Ingress::Native), None]);
        assert_eq!(
            default_plan(&delivery(NonBundleLeader::Plain), &candidate, &native),
            Plan::Plain
        );
        assert_eq!(
            default_plan(
                &delivery(NonBundleLeader::Priority(policy(1))),
                &candidate,
                &native
            ),
            Plan::Tip {
                auction: Auction::Priority,
                lamports: 50_000
            }
        );
    }

    #[test]
    fn every_plan_the_default_makes_is_admitted() {
        let leaders = [
            None,
            Some(Ingress::Native),
            Some(Ingress::Jito),
            Some(Ingress::Bam),
            Some(Ingress::Harmonic),
            Some(Ingress::Unknown),
        ];
        let otherwise = [
            NonBundleLeader::Skip,
            NonBundleLeader::Plain,
            NonBundleLeader::Priority(policy(1)),
        ];
        for surplus in [0, 10_000, 10_001, 12_000, 110_000, 50_000_000] {
            for first in leaders {
                for second in leaders {
                    for rule in otherwise {
                        let delivery = delivery(rule);
                        let candidate = candidate(surplus);
                        let market = market([first, second]);
                        let plan = default_plan(&delivery, &candidate, &market);
                        let admitted = admit(&delivery, &candidate, &market, plan);
                        match plan {
                            Plan::Skip { .. } => assert!(admitted.is_err()),
                            Plan::Plain | Plan::Tip { .. } => {
                                assert!(admitted.is_ok(), "{plan:?}: {admitted:?}")
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn admission_refuses_what_the_delivery_does_not_allow() {
        let candidate = candidate(110_000);
        let jito = market([Some(Ingress::Jito), None]);
        let tip = |auction, lamports| Plan::Tip { auction, lamports };
        let skip = delivery(NonBundleLeader::Skip);
        assert_eq!(
            admit(&skip, &candidate, &jito, Plan::Plain),
            Err("the delivery sends nothing untipped")
        );
        assert_eq!(
            admit(&skip, &candidate, &jito, tip(Auction::Priority, 5_000)),
            Err("the delivery doesn't enter this auction")
        );
        assert_eq!(
            admit(&skip, &candidate, &jito, tip(Auction::Harmonic, 5_000)),
            Err("no leader in reach runs this auction")
        );
        assert_eq!(
            admit(&skip, &candidate, &jito, tip(Auction::Jito, 999)),
            Err("the tip is outside its auction's bounds")
        );
        // 90% of the 100,000 above the floor.
        assert_eq!(
            admit(&skip, &candidate, &jito, tip(Auction::Jito, 90_001)),
            Err("the tip is past its share of the profit")
        );
        assert_eq!(
            admit(&skip, &candidate, &jito, tip(Auction::Jito, 90_000)),
            Ok(Admitted::Tipped {
                auction: Auction::Jito,
                tip: Tip {
                    lamports: 90_000,
                    settlement_units: 90_000
                }
            })
        );
        assert_eq!(
            admit(
                &skip,
                &candidate,
                &jito,
                Plan::Skip {
                    reason: "not this one"
                }
            ),
            Err("not this one")
        );
    }

    #[test]
    fn a_strategy_s_options_ask_for_a_tip_else_a_priority_fee() {
        assert_eq!(
            requested(Some(5_000), Some(1_000_000), 200_000),
            Some(Plan::Tip {
                auction: Auction::Jito,
                lamports: 5_000
            })
        );
        // 150,000 µlamports a unit over 100,001 units: 15,000.15, rounded up.
        assert_eq!(
            requested(None, Some(150_000), 100_001),
            Some(Plan::Tip {
                auction: Auction::Priority,
                lamports: 15_001
            })
        );
        assert_eq!(requested(None, Some(0), 100_000), None);
        assert_eq!(requested(None, None, 100_000), None);
    }

    #[test]
    fn admission_never_lets_a_tip_break_the_profit_floor() {
        let delivery = delivery(NonBundleLeader::Skip);
        let jito = market([Some(Ingress::Jito), None]);
        let plan = Plan::Tip {
            auction: Auction::Jito,
            lamports: 1_000,
        };
        // Nothing above the floor: no tip fits.
        assert!(admit(&delivery, &candidate(10_000), &jito, plan).is_err());
        assert!(admit(&delivery, &candidate(5_000), &jito, plan).is_err());
        // At 3 units a lamport, 1,000 lamports cost 3,000 units: 3,400
        // above the floor caps a tip at 90% of 1,133 lamports, 3,300 at 990.
        let dear = |surplus_units| Candidate {
            native_price_units_max: 3_000_000_000,
            ..candidate(surplus_units)
        };
        assert_eq!(
            admit(&delivery, &dear(13_400), &jito, plan),
            Ok(Admitted::Tipped {
                auction: Auction::Jito,
                tip: Tip {
                    lamports: 1_000,
                    settlement_units: 3_000
                }
            })
        );
        assert!(admit(&delivery, &dear(13_300), &jito, plan).is_err());
    }
}
