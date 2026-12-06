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
    /// Starts with the wallet's first admitted setup or trading transaction.
    pub duration_ms_max: u64,
    pub input_atoms_max: u64,
    /// Conservative settlement-token equivalent of the separately capped fee.
    pub cost_atoms_max: u64,
    pub profit_atoms_min: u64,
    /// Quote validity, bounded below the ordinary recent-blockhash lifetime.
    pub quote_age_ms_max: u64,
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

impl Policy {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.lookup_tables.len() > 4 {
            return Err("round trip lookup tables exceed the four-table bound");
        }
        // The durable admission journal holds at most 4096 active records;
        // a bounded run must also end within one day, including recovery.
        if self.submissions_max == 0
            || self.submissions_max > 4096
            || self.duration_ms_max == 0
            || self.duration_ms_max > 86_400_000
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
            duration_ms_max: 300_000,
            input_atoms_max: 100,
            cost_atoms_max: 2,
            profit_atoms_min: 1,
            quote_age_ms_max: 100,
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
    pub expires_ms: u64,
    pub submissions: u32,
    pub submissions_max: u32,
    pub phase: RunPhase,
}
