//! How much a send offers to land first, per auction it enters.
//!
//! A leader orders what it is given by what each transaction pays it, but
//! each auction is paid differently: Jito's by a transfer to a tip account
//! in a revert-protected bundle, Harmonic's by the bundle's priority fee,
//! and a leader that takes no bundles by priority fee per compute unit on a
//! plain send, which pays even when it loses. A [`TipPolicy`] sizes one of
//! those payments: a [`TipStrategy`] says what it aims for, and the policy's
//! bounds say what it may never pass. A strategy chooses a policy per
//! auction ([`crate::roundtrip::BundleDelivery`]), so the same cycle can tip
//! by the tip floor where Jito leads and by its rivals' bids elsewhere.
//!
//! The strategies, from the simplest:
//! - [`TipStrategy::Static`]: a fixed amount.
//! - [`TipStrategy::ShareOfProfit`]: a share of the profit above the floor.
//! - [`TipStrategy::TipFloor`]: a percentile of the tips Jito's recent
//!   bundles landed with ([`TipFloor`], Jito's `tip_floor` feed), outbid.
//! - [`TipStrategy::Rivals`]: what the rivals that took the same pools'
//!   recent opportunities paid ([`RivalBid`]), outbid; a share of the
//!   profit where none were seen.
//!
//! Every policy caps its tip at a share of the profit above the floor
//! ([`TipPolicy::profit_bps_max`]): an aim past it is either paid at the
//! cap or skipped ([`PastCap`]), so a send never trades for a loss.

use serde::{Deserialize, Serialize};

/// The least tip a Jito bundle may carry: the block engine refuses bundles
/// tipping under 1,000 lamports (Jito's low-latency sending docs,
/// `docs.jito.wtf/lowlatencytxnsend`).
pub const TIP_LAMPORTS_MIN: u64 = 1_000;
/// The most one send may tip: 0.01 SOL, far above what a send behind a
/// small trade needs, so a misconfigured policy can't drain the wallet's
/// fee budget in one send.
pub const TIP_LAMPORTS_MAX: u64 = 10_000_000;
/// Basis points in a whole.
pub const BPS: u64 = 10_000;
/// How far above its aim a strategy may outbid at most: double.
pub const OUTBID_BPS_MAX: u16 = 10_000;
/// Micro-lamports in a lamport, as a compute-unit price counts them.
const MICRO_LAMPORTS_PER_LAMPORT: u128 = 1_000_000;

/// `bps` of `amount`, rounded down.
pub fn share(amount: u64, bps: u16) -> u64 {
    assert!(u64::from(bps) <= BPS, "a share is at most the whole");
    u64::try_from(u128::from(amount) * u128::from(bps) / u128::from(BPS))
        .expect("a share of a u64 fits a u64")
}

/// The auction a tip is offered in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Auction {
    /// A Jito bundle: a transfer to a tip account, paid only if it lands.
    Jito,
    /// A Harmonic bundle: its priority fee, paid only if it lands.
    Harmonic,
    /// A plain send to a leader that takes no bundles: its priority fee,
    /// paid whether it wins or not.
    Priority,
}

/// What a tip aims for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TipStrategy {
    /// A fixed tip.
    Static { lamports: u64 },
    /// `bps` of the profit above the floor.
    ShareOfProfit { bps: u16 },
    /// The `percentile` of the tips Jito's recent bundles landed with,
    /// raised by `outbid_bps`. Jito only: it is the only auction that
    /// publishes its landed tips.
    TipFloor {
        percentile: FloorPercentile,
        outbid_bps: u16,
    },
    /// The strongest bid among the rivals that took the same pools' recent
    /// opportunities, raised by `outbid_bps`: in a bundle, what they paid in
    /// all; on a plain send, their priority per compute unit at the send's
    /// own compute limit. Where none were seen, `unseen_bps` of the profit
    /// above the floor.
    Rivals { outbid_bps: u16, unseen_bps: u16 },
}

/// A point of Jito's landed-tip distribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloorPercentile {
    P25,
    P50,
    P75,
    P95,
    P99,
    /// The exponential moving average of the median.
    Ema50,
}

/// What a tip does when its aim passes its cap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PastCap {
    /// Don't send: the aim says the cap won't win.
    #[default]
    Skip,
    /// Send at the cap.
    Cap,
}

/// How one auction's tip is sized, and its bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TipPolicy {
    pub strategy: TipStrategy,
    /// The least tip, from [`TIP_LAMPORTS_MIN`] for a Jito bundle.
    pub lamports_min: u64,
    /// The most tip, up to [`TIP_LAMPORTS_MAX`].
    pub lamports_max: u64,
    /// The most of the profit above the floor the tip may take, in bps.
    pub profit_bps_max: u16,
    #[serde(default)]
    pub past_cap: PastCap,
}

/// Jito's landed-tip distribution, in lamports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TipFloor {
    pub p25: u64,
    pub p50: u64,
    pub p75: u64,
    pub p95: u64,
    pub p99: u64,
    pub ema50: u64,
}

impl TipFloor {
    pub fn at(&self, percentile: FloorPercentile) -> u64 {
        match percentile {
            FloorPercentile::P25 => self.p25,
            FloorPercentile::P50 => self.p50,
            FloorPercentile::P75 => self.p75,
            FloorPercentile::P95 => self.p95,
            FloorPercentile::P99 => self.p99,
            FloorPercentile::Ema50 => self.ema50,
        }
    }
}

/// The strongest bid seen from the rivals of a send's pools.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RivalBid {
    /// The most one paid to land: its priority fee and its tip.
    pub paid_lamports: u64,
    /// The highest priority per compute unit one paid.
    pub priority_micro_lamports_per_cu: u64,
}

/// What a tip is sized from besides the profit: what the market shows now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TipMarket {
    /// Jito's landed tips, when the runtime reads them.
    pub floor: Option<TipFloor>,
    /// The strongest recent rival on the send's pools, if one was seen.
    pub rival: Option<RivalBid>,
    /// The compute the send asks for: a plain send's tip buys priority per
    /// unit of it.
    pub compute_unit_limit: u32,
}

impl TipPolicy {
    /// `bps` of the profit above the floor, within `lamports_min..=
    /// lamports_max`, and never more than that profit: the single share a
    /// bundle tipped by before tips had strategies.
    pub fn share_of_profit(bps: u16, lamports_min: u64, lamports_max: u64) -> TipPolicy {
        TipPolicy {
            strategy: TipStrategy::ShareOfProfit { bps },
            lamports_min,
            lamports_max,
            profit_bps_max: 10_000,
            past_cap: PastCap::Cap,
        }
    }

    /// Whether the policy can price `auction`'s tips.
    pub fn validate(&self, auction: Auction) -> Result<(), &'static str> {
        if self.lamports_min > self.lamports_max || self.lamports_max > TIP_LAMPORTS_MAX {
            return Err("tip bounds must be min <= max <= 10000000 lamports");
        }
        if auction == Auction::Jito && self.lamports_min < TIP_LAMPORTS_MIN {
            return Err("a Jito tip is at least 1000 lamports");
        }
        if self.profit_bps_max == 0 || u64::from(self.profit_bps_max) > BPS {
            return Err("a tip's profit share must be within 1..=10000 bps");
        }
        match self.strategy {
            TipStrategy::Static { lamports } => {
                if !(self.lamports_min..=self.lamports_max).contains(&lamports) {
                    return Err("a static tip must be within its bounds");
                }
            }
            TipStrategy::ShareOfProfit { bps } => {
                if bps == 0 || u64::from(bps) > BPS {
                    return Err("a tip's share of profit must be within 1..=10000 bps");
                }
            }
            TipStrategy::TipFloor { outbid_bps, .. } => {
                if auction != Auction::Jito {
                    return Err("only Jito publishes a tip floor");
                }
                if outbid_bps > OUTBID_BPS_MAX {
                    return Err("a tip outbids by at most 10000 bps");
                }
            }
            TipStrategy::Rivals {
                outbid_bps,
                unseen_bps,
            } => {
                if outbid_bps > OUTBID_BPS_MAX {
                    return Err("a tip outbids by at most 10000 bps");
                }
                if u64::from(unseen_bps) > BPS {
                    return Err("an unseen pool's tip share must be at most 10000 bps");
                }
            }
        }
        Ok(())
    }

    /// The tip, in lamports, for a send in `auction` whose profit above its
    /// floor is `excess_lamports`, given what `market` shows. Refused when
    /// the strategy has nothing to aim from (no tip floor yet), when its aim
    /// passes the cap and the policy skips, or when even the least tip
    /// would take more than the cap allows.
    pub fn lamports(
        &self,
        auction: Auction,
        excess_lamports: u64,
        market: &TipMarket,
    ) -> Result<u64, &'static str> {
        self.validate(auction)?;
        let share = |bps: u16| share(excess_lamports, bps);
        let outbid = |amount: u64, bps: u16| {
            u64::try_from(
                u128::from(amount) * (u128::from(BPS) + u128::from(bps)) / u128::from(BPS),
            )
            .unwrap_or(u64::MAX)
        };
        let aim = match self.strategy {
            TipStrategy::Static { lamports } => lamports,
            TipStrategy::ShareOfProfit { bps } => share(bps),
            TipStrategy::TipFloor {
                percentile,
                outbid_bps,
            } => {
                let floor = market.floor.ok_or("no tip floor read yet")?;
                outbid(floor.at(percentile), outbid_bps)
            }
            TipStrategy::Rivals {
                outbid_bps,
                unseen_bps,
            } => match (market.rival, auction) {
                (None, _) => share(unseen_bps),
                (Some(rival), Auction::Jito | Auction::Harmonic) => {
                    outbid(rival.paid_lamports, outbid_bps)
                }
                (Some(rival), Auction::Priority) => {
                    let lamports = u128::from(rival.priority_micro_lamports_per_cu)
                        * u128::from(market.compute_unit_limit)
                        / MICRO_LAMPORTS_PER_LAMPORT;
                    outbid(u64::try_from(lamports).unwrap_or(u64::MAX), outbid_bps)
                }
            },
        };
        let cap = share(self.profit_bps_max).min(self.lamports_max);
        let aimed = match (aim > cap, self.past_cap) {
            (false, _) => aim,
            (true, PastCap::Cap) => cap,
            (true, PastCap::Skip) => return Err("the tip it takes to win is past its cap"),
        };
        let lamports = aimed.max(self.lamports_min);
        if lamports > cap {
            return Err("the least tip is past its share of the profit");
        }
        assert!((self.lamports_min..=self.lamports_max).contains(&lamports));
        assert!(
            lamports <= excess_lamports,
            "a tip never exceeds the profit"
        );
        Ok(lamports)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(strategy: TipStrategy) -> TipPolicy {
        TipPolicy {
            strategy,
            lamports_min: 1_000,
            lamports_max: 1_000_000,
            profit_bps_max: 9_000,
            past_cap: PastCap::Skip,
        }
    }

    fn market() -> TipMarket {
        TipMarket {
            floor: Some(TipFloor {
                p25: 1_000,
                p50: 2_000,
                p75: 7_000,
                p95: 800_000,
                p99: 1_000_000,
                ema50: 1_600,
            }),
            rival: Some(RivalBid {
                paid_lamports: 20_000,
                priority_micro_lamports_per_cu: 150_000,
            }),
            compute_unit_limit: 100_000,
        }
    }

    #[test]
    fn each_strategy_aims_where_it_says() {
        let excess = 100_000;
        let lamports = |strategy, auction| policy(strategy).lamports(auction, excess, &market());
        assert_eq!(
            lamports(TipStrategy::Static { lamports: 5_000 }, Auction::Jito),
            Ok(5_000)
        );
        assert_eq!(
            lamports(TipStrategy::ShareOfProfit { bps: 4_000 }, Auction::Jito),
            Ok(40_000)
        );
        let floor = TipStrategy::TipFloor {
            percentile: FloorPercentile::P75,
            outbid_bps: 1_000,
        };
        assert_eq!(
            lamports(floor, Auction::Jito),
            Ok(7_700),
            "the p75, a tenth more"
        );
        let rivals = TipStrategy::Rivals {
            outbid_bps: 1_000,
            unseen_bps: 4_000,
        };
        assert_eq!(
            lamports(rivals, Auction::Jito),
            Ok(22_000),
            "what they paid, a tenth more"
        );
        assert_eq!(
            lamports(rivals, Auction::Priority),
            Ok(16_500),
            "150,000 µlamports a unit over our 100,000 units, a tenth more"
        );
        let unseen = TipMarket {
            rival: None,
            ..market()
        };
        assert_eq!(
            policy(rivals).lamports(Auction::Harmonic, excess, &unseen),
            Ok(40_000)
        );
    }

    #[test]
    fn a_tip_keeps_to_its_cap_and_bounds() {
        let floor = TipStrategy::TipFloor {
            percentile: FloorPercentile::P95,
            outbid_bps: 0,
        };
        // The p95, 800,000, is past 90% of a 100,000 profit.
        assert!(
            policy(floor)
                .lamports(Auction::Jito, 100_000, &market())
                .is_err()
        );
        let capped = TipPolicy {
            past_cap: PastCap::Cap,
            ..policy(floor)
        };
        assert_eq!(
            capped.lamports(Auction::Jito, 100_000, &market()),
            Ok(90_000)
        );
        // The least tip, 1,000, is past 90% of a 1,000 profit.
        let share = policy(TipStrategy::ShareOfProfit { bps: 1 });
        assert!(share.lamports(Auction::Jito, 1_000, &market()).is_err());
        assert_eq!(
            share.lamports(Auction::Jito, 100_000, &market()),
            Ok(1_000),
            "the floor"
        );
        let no_floor = TipMarket {
            floor: None,
            ..market()
        };
        assert!(
            policy(floor)
                .lamports(Auction::Jito, 1_000_000, &no_floor)
                .is_err()
        );
    }

    #[test]
    fn policies_are_validated_for_their_auction() {
        let floor = policy(TipStrategy::TipFloor {
            percentile: FloorPercentile::P50,
            outbid_bps: 0,
        });
        assert!(floor.validate(Auction::Jito).is_ok());
        assert!(
            floor.validate(Auction::Harmonic).is_err(),
            "Harmonic has no tip floor"
        );
        let low = TipPolicy {
            lamports_min: 999,
            ..policy(TipStrategy::ShareOfProfit { bps: 100 })
        };
        assert!(low.validate(Auction::Jito).is_err());
        assert!(
            low.validate(Auction::Priority).is_ok(),
            "a priority tip has no 1,000 floor"
        );
        let static_out = policy(TipStrategy::Static {
            lamports: 2_000_000,
        });
        assert!(static_out.validate(Auction::Jito).is_err());
        let parsed: TipPolicy = serde_json::from_value(serde_json::json!({
            "strategy": {"kind": "rivals", "outbid_bps": 1000, "unseen_bps": 4000},
            "lamports_min": 1000, "lamports_max": 2500000, "profit_bps_max": 9000
        }))
        .unwrap();
        assert_eq!(parsed.past_cap, PastCap::Skip, "skip unless asked");
    }
}
