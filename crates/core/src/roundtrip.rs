//! Integer bounds for a funded, atomic two-swap round trip.
//!
//! The first leg buys an exact intermediate amount for at most the input
//! ceiling. The second sells exactly that amount for at least the return
//! floor. Both instructions must be in one transaction, against standard
//! tokens, with the same wallet as source and destination.
pub mod receipt;

use serde::{Deserialize, Serialize};

/// Caller-supplied limits. Amounts are atoms of the settlement token.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Caller-supplied lookup tables, verified before the strategy starts.
    #[serde(default)]
    pub lookup_tables: Vec<String>,
    pub submissions_max: u32,
    /// How long a run may last, from the wallet's first admitted setup or
    /// trading transaction, at most a day. None: the run has no time
    /// window, and ends only at `submissions_max` or when its operator ends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms_max: Option<u64>,
    pub input_atoms_max: u64,
    /// Conservative settlement-token equivalent of the separately capped fee.
    pub cost_atoms_max: u64,
    pub profit_atoms_min: u64,
    /// Quote validity, bounded below the ordinary recent-blockhash lifetime.
    pub quote_age_ms_max: u64,
    /// The token the route starts and ends in, base58. With
    /// `intermediate_mint`, it names the route's pair; both absent is the
    /// first profile, USDC through WSOL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_mint: Option<String>,
    /// The token the route holds between its two swaps, base58.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intermediate_mint: Option<String>,
    /// Which recent blockhash a round trip is signed on (`crate::blockhash`).
    /// Latest when absent.
    #[serde(
        default,
        skip_serializing_if = "crate::blockhash::BlockhashLifetime::is_latest"
    )]
    pub blockhash: crate::blockhash::BlockhashLifetime,
}

/// Exact amounts encoded in the two on-chain swap instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    pub input_atoms_max: u64,
    pub intermediate_atoms: u64,
    pub return_atoms_min: u64,
}

/// Settlement bounds for a router that passes its actual intermediate output
/// between hops and enforces the final return on chain. No fixed intermediate
/// amount is invented for this execution profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettlementBounds {
    pub input_units: u64,
    pub return_units_min: u64,
}

/// Host-derived fee bound for a specific transaction compute ceiling.
/// This quote is advisory; admission independently enforces the final signed fee.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Cost {
    pub compute_unit_limit: u32,
    pub compute_unit_price: u64,
    pub fee_lamports_max: u64,
    pub settlement_units_max: u64,
}

/// Lamports per SOL: settlement prices are per whole native token.
const LAMPORTS_PER_SOL: u128 = 1_000_000_000;

/// How a round trip travels when it may tip, per auction its leaders run
/// ([`crate::tip`]): a one-transaction bundle whose tip is paid only if it
/// lands (a Jito tip account's transfer as its last instruction, or, for a
/// Harmonic leader, its priority fee), and what it does where no leader
/// takes bundles. A bundle lands whole or not at all, so a race lost to
/// another searcher costs nothing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, try_from = "BundleDeliveryShapes")]
pub struct BundleDelivery {
    /// Bundle for Jito leaders (and BAM ones, with a whitelisted block
    /// engine key), tipping by this policy. Not to Jito when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jito: Option<crate::tip::TipPolicy>,
    /// Bundle for Harmonic leaders through Harmonic's block engine
    /// (`tpu.harmonic_bundle_url`), tipping by this policy as priority fee:
    /// the bundle is dropped, unpaid, if its transaction reverts. Not to
    /// Harmonic when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harmonic: Option<crate::tip::TipPolicy>,
    /// What a candidate does when neither the current nor the next leader
    /// takes its bundles.
    #[serde(default)]
    pub otherwise: NonBundleLeader,
    /// The blockhash a bundled cycle is signed on, in place of the
    /// strategy's own. A block engine holds a bundle for the next leader
    /// that takes it, which may be several slots away, and refuses one whose
    /// blockhash expires first; a bundle that lands late and reverts costs
    /// nothing, so it can afford a longer life than a plain send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blockhash: Option<crate::blockhash::BlockhashLifetime>,
    /// The inclusion policy that plans each send, by the label an operator
    /// registered it under (`docs/rfd/0013-inclusion-policies.md`), held to
    /// the bounds above. mtx's own ([`crate::inclusion::default_plan`])
    /// when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inclusion: Option<String>,
}

/// The shapes a bundle delivery is read from: today's, or the single share
/// of profit every auction tipped by before 2026-12-15, which a runtime's
/// stored specs still hold.
#[derive(Deserialize)]
#[serde(untagged)]
enum BundleDeliveryShapes {
    Current(CurrentShape),
    Shared(SharedShape),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentShape {
    #[serde(default)]
    jito: Option<crate::tip::TipPolicy>,
    #[serde(default)]
    harmonic: Option<crate::tip::TipPolicy>,
    #[serde(default)]
    otherwise: NonBundleLeader,
    #[serde(default)]
    blockhash: Option<crate::blockhash::BlockhashLifetime>,
    #[serde(default)]
    inclusion: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedShape {
    tip_bps_of_profit: u16,
    tip_lamports_min: u64,
    tip_lamports_max: u64,
    #[serde(default)]
    otherwise: SharedOtherwise,
    #[serde(default)]
    harmonic: bool,
    #[serde(default)]
    blockhash: Option<crate::blockhash::BlockhashLifetime>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SharedOtherwise {
    #[default]
    Skip,
    Plain,
    Priority,
}

impl TryFrom<BundleDeliveryShapes> for BundleDelivery {
    type Error = &'static str;

    fn try_from(shape: BundleDeliveryShapes) -> Result<Self, Self::Error> {
        let delivery = match shape {
            BundleDeliveryShapes::Current(current) => BundleDelivery {
                jito: current.jito,
                harmonic: current.harmonic,
                otherwise: current.otherwise,
                blockhash: current.blockhash,
                inclusion: current.inclusion,
            },
            // The same share in every auction it entered: Jito always,
            // Harmonic when asked, priority fee when asked.
            BundleDeliveryShapes::Shared(shared) => {
                let policy = crate::tip::TipPolicy::share_of_profit(
                    shared.tip_bps_of_profit,
                    shared.tip_lamports_min,
                    shared.tip_lamports_max,
                );
                BundleDelivery {
                    jito: Some(policy),
                    harmonic: shared.harmonic.then_some(policy),
                    otherwise: match shared.otherwise {
                        SharedOtherwise::Skip => NonBundleLeader::Skip,
                        SharedOtherwise::Plain => NonBundleLeader::Plain,
                        SharedOtherwise::Priority => NonBundleLeader::Priority(policy),
                    },
                    blockhash: shared.blockhash,
                    inclusion: None,
                }
            }
        };
        Ok(delivery)
    }
}

/// A candidate's delivery when no leader in reach takes its bundles.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NonBundleLeader {
    /// Don't send: keep the revert protection, give up the candidate.
    #[default]
    Skip,
    /// Send it untipped over the strategy's usual routes, where a lost race
    /// lands and fails for its fee.
    Plain,
    /// Send it over the strategy's usual routes with a tip by this policy
    /// paid as priority fee, and the exit's minimum return raised by it: a
    /// lost race reverts and still pays the tip, a win pays it from profit.
    Priority(crate::tip::TipPolicy),
}

/// A tip, in both units it is checked in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tip {
    pub lamports: u64,
    /// What it costs at the conservative native price, rounded up.
    pub settlement_units: u64,
}

impl BundleDelivery {
    pub fn validate(&self) -> Result<(), &'static str> {
        use crate::tip::Auction;
        if let Some(policy) = &self.jito {
            policy.validate(Auction::Jito)?;
        }
        if let Some(policy) = &self.harmonic {
            policy.validate(Auction::Harmonic)?;
        }
        if let NonBundleLeader::Priority(policy) = &self.otherwise {
            policy.validate(Auction::Priority)?;
        }
        if let Some(blockhash) = self.blockhash
            && blockhash.validate().is_err()
        {
            return Err("bundle blockhash.expires_within must be 2 to 150 blocks");
        }
        if let Some(label) = &self.inclusion
            && (label.is_empty() || label.len() > crate::inclusion::LABEL_BYTES_MAX)
        {
            return Err("bundle inclusion must name a policy in 1 to 64 bytes");
        }
        Ok(())
    }

    /// The policy `auction`'s tips are sized by, if the delivery enters it.
    pub fn policy(&self, auction: crate::tip::Auction) -> Option<&crate::tip::TipPolicy> {
        use crate::tip::Auction;
        match auction {
            Auction::Jito => self.jito.as_ref(),
            Auction::Harmonic => self.harmonic.as_ref(),
            Auction::Priority => match &self.otherwise {
                NonBundleLeader::Priority(policy) => Some(policy),
                NonBundleLeader::Skip | NonBundleLeader::Plain => None,
            },
        }
    }

    /// The tip in `auction` for a round trip whose quote clears its fees by
    /// `surplus_units` (settlement units: the quoted return less the input
    /// ceiling and the fee cost): the auction's policy applied to what the
    /// surplus holds above `profit_units_min`, converted at
    /// `native_price_units_max` settlement units per SOL. Refused when the
    /// delivery doesn't enter the auction, or paying would leave less than
    /// `profit_units_min`.
    ///
    /// The surplus is the quote's, not the guaranteed one: a strategy sets
    /// its minimum return at the floor, so the guaranteed surplus is the
    /// floor and leaves nothing to tip. The caller keeps the tip safe by
    /// raising the exit's minimum return by the tip's `settlement_units`.
    pub fn tip(
        &self,
        auction: crate::tip::Auction,
        surplus_units: u64,
        native_price_units_max: u64,
        profit_units_min: u64,
        market: &crate::tip::TipMarket,
    ) -> Result<Tip, &'static str> {
        self.validate()?;
        let policy = self
            .policy(auction)
            .ok_or("the delivery doesn't enter this auction")?;
        if native_price_units_max == 0 {
            return Err("bundle tip requires a native price");
        }
        let excess_lamports =
            excess_lamports(surplus_units, profit_units_min, native_price_units_max)?;
        let lamports = policy.lamports(auction, excess_lamports, market)?;
        settle(
            lamports,
            surplus_units,
            profit_units_min,
            native_price_units_max,
        )
    }
}

/// What a surplus of `surplus_units` holds above `profit_units_min`, in
/// lamports at `native_price_units_max` units per SOL: converting at the
/// price ceiling buys the fewest lamports a unit can, so a tip never
/// exceeds its share at the true price.
pub(crate) fn excess_lamports(
    surplus_units: u64,
    profit_units_min: u64,
    native_price_units_max: u64,
) -> Result<u64, &'static str> {
    if native_price_units_max == 0 {
        return Err("bundle tip requires a native price");
    }
    let excess_units = surplus_units
        .checked_sub(profit_units_min)
        .ok_or("bundle tip leaves the round trip below its profit floor")?;
    Ok(u64::try_from(
        u128::from(excess_units) * LAMPORTS_PER_SOL / u128::from(native_price_units_max),
    )
    .unwrap_or(u64::MAX))
}

/// A tip of `lamports` in settlement units at `native_price_units_max`,
/// rounded up, refused unless the surplus keeps `profit_units_min` after.
pub(crate) fn settle(
    lamports: u64,
    surplus_units: u64,
    profit_units_min: u64,
    native_price_units_max: u64,
) -> Result<Tip, &'static str> {
    let settlement_units = u64::try_from(
        (u128::from(lamports) * u128::from(native_price_units_max)).div_ceil(LAMPORTS_PER_SOL),
    )
    .map_err(|_| "bundle tip cost overflow")?;
    let kept = surplus_units
        .checked_sub(settlement_units)
        .ok_or("bundle tip exceeds the round trip's profit")?;
    if kept < profit_units_min {
        return Err("bundle tip leaves the round trip below its profit floor");
    }
    assert!(settlement_units + profit_units_min <= surplus_units);
    Ok(Tip {
        lamports,
        settlement_units,
    })
}

impl Policy {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.lookup_tables.len() > 4 {
            return Err("round trip lookup tables exceed the four-table bound");
        }
        if self.blockhash.validate().is_err() {
            return Err("round trip blockhash lifetime is out of bounds");
        }
        // The durable admission journal holds at most 4096 active records;
        // a run given a time window ends within one day, including recovery.
        if self.submissions_max == 0
            || self.submissions_max > 4096
            || self
                .duration_ms_max
                .is_some_and(|duration| duration == 0 || duration > RENEWAL_DURATION_MS_MAX)
        {
            return Err("round trip run exceeds submission or duration bounds");
        }
        if self.input_atoms_max == 0 || self.profit_atoms_min == 0 {
            return Err("round trip requires positive capital and profit bounds");
        }
        // One second is the largest supported quote age, not an RPC timeout.
        if self.quote_age_ms_max == 0 || self.quote_age_ms_max > 1_000 {
            return Err("round trip quote age must be within 1..1000 ms");
        }
        self.input_atoms_max
            .checked_add(self.cost_atoms_max)
            .and_then(|value| value.checked_add(self.profit_atoms_min))
            .ok_or("round trip limits overflow")?;
        match (&self.settlement_mint, &self.intermediate_mint) {
            (None, None) => {}
            (Some(settlement), Some(intermediate)) => {
                if !is_address(settlement) || !is_address(intermediate) {
                    return Err("round trip pair mints must be base58 addresses");
                }
                if settlement == intermediate {
                    return Err("round trip settlement and intermediate must differ");
                }
            }
            _ => return Err("round trip pair needs both its settlement and intermediate mint"),
        }
        Ok(())
    }

    /// Check immediately before signing. The inventory and quote timestamps
    /// are independent: a fresh quote cannot refresh stale wallet evidence.
    pub fn check(
        &self,
        bounds: Bounds,
        available_atoms: u64,
        quoted_ms: u64,
        now_ms: u64,
    ) -> Result<(), &'static str> {
        if bounds.intermediate_atoms == 0 {
            return Err("round trip amounts must be positive");
        }
        self.check_settlement(
            SettlementBounds {
                input_units: bounds.input_atoms_max,
                return_units_min: bounds.return_atoms_min,
            },
            available_atoms,
            quoted_ms,
            now_ms,
        )
    }

    /// Shared capital, profit and freshness policy. The caller must separately
    /// prove that its admitted on-chain execution profile enforces these bounds.
    pub fn check_settlement(
        &self,
        bounds: SettlementBounds,
        available_units: u64,
        quoted_ms: u64,
        now_ms: u64,
    ) -> Result<(), &'static str> {
        self.validate()?;
        if bounds.input_units == 0 {
            return Err("round trip amounts must be positive");
        }
        if bounds.input_units > self.input_atoms_max {
            return Err("round trip exceeds capital limit");
        }
        if bounds.input_units > available_units {
            return Err("round trip exceeds available inventory");
        }
        let age_ms = now_ms
            .checked_sub(quoted_ms)
            .ok_or("future round trip quote")?;
        if age_ms > self.quote_age_ms_max {
            return Err("stale round trip quote");
        }
        let required = bounds
            .input_units
            .checked_add(self.cost_atoms_max)
            .and_then(|value| value.checked_add(self.profit_atoms_min))
            .ok_or("round trip return overflows")?;
        if bounds.return_units_min < required {
            return Err("round trip does not cover bounded costs and profit");
        }
        assert!(bounds.input_units <= available_units);
        assert!(bounds.return_units_min > bounds.input_units);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        Policy {
            lookup_tables: Vec::new(),
            submissions_max: 40,
            duration_ms_max: Some(300_000),
            input_atoms_max: 100,
            cost_atoms_max: 2,
            profit_atoms_min: 1,
            quote_age_ms_max: 100,
            settlement_mint: None,
            intermediate_mint: None,
            blockhash: Default::default(),
        }
    }

    #[test]
    fn exact_limits_and_quote_boundary_are_accepted() {
        let bounds = Bounds {
            input_atoms_max: 100,
            intermediate_atoms: 50,
            return_atoms_min: 103,
        };
        assert_eq!(policy().check(bounds, 100, 10, 110), Ok(()));
        assert!(policy().check(bounds, 99, 10, 110).is_err());
        assert!(policy().check(bounds, 100, 10, 111).is_err());
        assert!(policy().check(bounds, 100, 111, 110).is_err());
        assert!(
            policy()
                .check(
                    Bounds {
                        return_atoms_min: 102,
                        ..bounds
                    },
                    100,
                    10,
                    10
                )
                .is_err()
        );
        assert!(
            policy()
                .check(
                    Bounds {
                        input_atoms_max: 101,
                        ..bounds
                    },
                    101,
                    10,
                    10
                )
                .is_err()
        );
        assert!(
            policy()
                .check(
                    Bounds {
                        intermediate_atoms: 0,
                        ..bounds
                    },
                    100,
                    10,
                    10
                )
                .is_err()
        );
    }

    #[test]
    fn routed_settlement_bounds_keep_capital_profit_and_freshness_checks() {
        let bounds = SettlementBounds {
            input_units: 100,
            return_units_min: 103,
        };
        assert_eq!(policy().check_settlement(bounds, 100, 10, 110), Ok(()));
        for (input, returned, available, quoted, now) in [
            (0, 103, 100, 10, 10),
            (101, 104, 101, 10, 10),
            (100, 103, 99, 10, 10),
            (100, 102, 100, 10, 10),
            (100, 103, 100, 10, 111),
            (100, 103, 100, 11, 10),
        ] {
            assert!(
                policy()
                    .check_settlement(
                        SettlementBounds {
                            input_units: input,
                            return_units_min: returned
                        },
                        available,
                        quoted,
                        now
                    )
                    .is_err()
            );
        }
        let invalid = Policy {
            cost_atoms_max: u64::MAX,
            ..policy()
        };
        assert!(invalid.check_settlement(bounds, 100, 0, 0).is_err());
    }

    #[test]
    fn invalid_limits_cannot_gain_authority() {
        // A run window is optional, and at most a day when given.
        for (duration, valid) in [
            (None, true),
            (Some(1), true),
            (Some(RENEWAL_DURATION_MS_MAX), true),
            (Some(0), false),
            (Some(RENEWAL_DURATION_MS_MAX + 1), false),
        ] {
            let policy = Policy {
                duration_ms_max: duration,
                ..policy()
            };
            assert_eq!(policy.validate().is_ok(), valid, "{duration:?}");
        }
        let without: Policy = serde_json::from_value(serde_json::json!({
            "submissions_max": 10, "input_atoms_max": 100, "cost_atoms_max": 5,
            "profit_atoms_min": 1, "quote_age_ms_max": 1000
        }))
        .unwrap();
        assert_eq!(without.duration_ms_max, None, "absent: no window");
        assert!(
            Policy {
                input_atoms_max: 0,
                ..policy()
            }
            .validate()
            .is_err()
        );
        assert!(
            Policy {
                profit_atoms_min: 0,
                ..policy()
            }
            .validate()
            .is_err()
        );
        assert!(
            Policy {
                input_atoms_max: u64::MAX,
                ..policy()
            }
            .validate()
            .is_err()
        );
        assert!(
            Policy {
                quote_age_ms_max: 1001,
                ..policy()
            }
            .validate()
            .is_err()
        );
        assert!(
            Policy {
                quote_age_ms_max: 0,
                ..policy()
            }
            .validate()
            .is_err()
        );
    }

    fn bundle() -> BundleDelivery {
        BundleDelivery {
            jito: Some(crate::tip::TipPolicy {
                strategy: crate::tip::TipStrategy::ShareOfProfit { bps: 5_000 },
                lamports_min: 1_000,
                lamports_max: 100_000,
                profit_bps_max: 10_000,
                past_cap: crate::tip::PastCap::Cap,
            }),
            harmonic: None,
            otherwise: NonBundleLeader::Skip,
            blockhash: None,
            inclusion: None,
        }
    }

    fn jito_tip(
        delivery: BundleDelivery,
        surplus: u64,
        price: u64,
        floor: u64,
    ) -> Result<Tip, &'static str> {
        delivery.tip(
            crate::tip::Auction::Jito,
            surplus,
            price,
            floor,
            &crate::tip::TipMarket::default(),
        )
    }

    #[test]
    fn a_tip_is_a_share_of_profit_within_its_bounds() {
        // 200 SOL at 6 decimals: 1 settlement unit buys 5 lamports.
        let price = 200_000_000;
        let tip = jito_tip(bundle(), 20_000, price, 0).unwrap();
        assert_eq!(
            tip.lamports, 50_000,
            "half of 20,000 units at 5 lamports each"
        );
        assert_eq!(tip.settlement_units, 10_000);
        let above_floor = jito_tip(bundle(), 30_000, price, 10_000).unwrap();
        assert_eq!(
            above_floor.lamports, 50_000,
            "the share is of what clears the floor"
        );
        let capped = jito_tip(bundle(), 1_000_000, price, 1).unwrap();
        assert_eq!(capped.lamports, 100_000, "the ceiling holds");
        let floored = jito_tip(bundle(), 400, price, 1).unwrap();
        assert_eq!(floored.lamports, 1_000, "the floor holds");
        assert_eq!(floored.settlement_units, 200);
    }

    #[test]
    fn a_tip_that_breaks_the_profit_floor_is_refused() {
        let price = 200_000_000;
        // The minimum tip costs 200 units at this price.
        assert!(
            jito_tip(bundle(), 10_200, price, 10_000).is_ok(),
            "the minimum tip exactly fits above the floor"
        );
        assert!(jito_tip(bundle(), 10_199, price, 10_000).is_err());
        assert!(
            jito_tip(bundle(), 9_999, price, 10_000).is_err(),
            "below the floor before any tip"
        );
        assert!(
            jito_tip(bundle(), 150, price, 1).is_err(),
            "the floor tip exceeds the profit"
        );
        assert!(jito_tip(bundle(), 20_000, 0, 1).is_err());
    }

    #[test]
    fn bundle_bounds_are_validated() {
        let mut bad = bundle();
        bad.jito.as_mut().unwrap().lamports_min = 999;
        assert!(bad.validate().is_err(), "a Jito tip is at least 1,000");
        bad = bundle();
        bad.harmonic = Some(crate::tip::TipPolicy {
            strategy: crate::tip::TipStrategy::TipFloor {
                percentile: crate::tip::FloorPercentile::P50,
                outbid_bps: 0,
            },
            ..bundle().jito.unwrap()
        });
        assert!(bad.validate().is_err(), "Harmonic publishes no tip floor");
        let parsed: BundleDelivery = serde_json::from_value(serde_json::json!({
            "jito": {"strategy": {"kind": "share_of_profit", "bps": 5000},
                     "lamports_min": 1000, "lamports_max": 100000, "profit_bps_max": 9000},
            "otherwise": {"priority": {"strategy": {"kind": "rivals", "outbid_bps": 1000, "unseen_bps": 0},
                     "lamports_min": 0, "lamports_max": 100000, "profit_bps_max": 9000}}
        }))
        .unwrap();
        assert!(parsed.harmonic.is_none(), "no Harmonic unless asked");
        assert!(matches!(parsed.otherwise, NonBundleLeader::Priority(_)));
        // A stored spec of the shared shape reads as the same tips.
        let shared: BundleDelivery = serde_json::from_value(serde_json::json!({
            "tip_bps_of_profit": 4000, "tip_lamports_min": 1000, "tip_lamports_max": 2500000,
            "otherwise": "priority", "harmonic": true
        }))
        .unwrap();
        let policy = crate::tip::TipPolicy::share_of_profit(4_000, 1_000, 2_500_000);
        assert_eq!(shared.jito, Some(policy));
        assert_eq!(shared.harmonic, Some(policy));
        assert_eq!(shared.otherwise, NonBundleLeader::Priority(policy));
        let round = serde_json::to_value(&shared).unwrap();
        assert_eq!(
            serde_json::from_value::<BundleDelivery>(round).unwrap(),
            shared
        );
        assert!(
            serde_json::from_value::<BundleDelivery>(serde_json::json!({"tip_bps": 1})).is_err(),
            "neither shape"
        );
        let skip: BundleDelivery = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(skip.otherwise, NonBundleLeader::Skip, "skip unless asked");
        assert!(
            jito_tip(skip, 20_000, 200_000_000, 0).is_err(),
            "no policy for the auction, no tip"
        );
    }
}

/// A renewal is explicitly bounded to one day, just like initial run windows.
pub const RENEWAL_DURATION_MS_MAX: u64 = 86_400_000;

/// Window state is not execution readiness: fee, inventory and mandate gates remain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPhase {
    WindowOpen,
    Expired,
    SubmissionLimit,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStatus {
    pub started_ms: u64,
    /// When the run's time window closes; None for a run without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    pub submissions: u32,
    pub submissions_max: u32,
    pub phase: RunPhase,
}

/// Whether `text` is shaped like a base58 address: 32 to 44 characters of
/// the base58 alphabet. Decoding is the runtime's; this is the policy's
/// syntax check.
fn is_address(text: &str) -> bool {
    const ADDRESS_CHARS_MIN: usize = 32;
    const ADDRESS_CHARS_MAX: usize = 44;
    (ADDRESS_CHARS_MIN..=ADDRESS_CHARS_MAX).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() && !matches!(byte, b'0' | b'O' | b'I' | b'l'))
}
