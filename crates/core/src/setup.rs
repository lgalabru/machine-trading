//! Deployment prerequisites and bounded acquisition plans. No network I/O.
use serde::{Deserialize, Serialize};

use crate::{mandate::MarketRef, risk::accounting::InventorySnapshot};

/// Setup is a small installation task, not a portfolio rebalance.
pub const TARGETS_MAX: usize = 16;
/// Bound route comparison independently of an operator's routing service.
pub const QUOTES_MAX: usize = 32;
/// A finalized inventory worker refreshes every five seconds.
pub const INVENTORY_AGE_MS_MAX: u64 = 15_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub mint: String,
    /// Zero requires an initialized spendable account, without acquiring tokens.
    pub atoms: u64,
}

/// Explicit authority for installation. Amounts are token atoms or lamports.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub funding_mint: String,
    pub spend_atoms_max: u64,
    pub cost_lamports_max: u64,
    pub native_reserve_lamports: u64,
    pub slippage_bps_max: u16,
    pub venues: Vec<MarketRef>,
    pub targets: Vec<Target>,
}

impl Policy {
    pub fn validate(&self) -> Result<(), String> {
        valid_mint(&self.funding_mint)?;
        if self.targets.is_empty() || self.targets.len() > TARGETS_MAX {
            return Err("setup requires 1..=16 inventory targets".into());
        }
        if self.venues.len() > QUOTES_MAX || self.slippage_bps_max > 10_000 {
            return Err("setup route or slippage bounds".into());
        }
        if self.native_reserve_lamports == 0 || self.cost_lamports_max == 0 {
            return Err("setup requires an explicit native reserve and fee limit".into());
        }
        for (index, target) in self.targets.iter().enumerate() {
            valid_mint(&target.mint)?;
            if self.targets[..index].iter().any(|t| t.mint == target.mint) {
                return Err("setup targets must be unique".into());
            }
        }
        for (index, venue) in self.venues.iter().enumerate() {
            valid_mint(&venue.symbol)?;
            if venue.venue.len() > 64
                || venue.kind != crate::mandate::MarketKind::Amm
                || venue.is_wildcard()
                || self.venues[..index].contains(venue)
            {
                return Err("setup venues must be concrete and unique".into());
            }
        }
        Ok(())
    }

    /// Missing non-funding assets require acquisition fees and account rent
    /// in addition to the reserve that must remain after installation.
    pub fn native_required(&self, deficits: &[Target]) -> Result<u64, String> {
        if deficits
            .iter()
            .any(|target| target.mint != self.funding_mint || target.atoms == 0)
        {
            self.native_reserve_lamports
                .checked_add(self.cost_lamports_max)
                .ok_or_else(|| "setup native funding overflow".into())
        } else {
            Ok(self.native_reserve_lamports)
        }
    }

    /// Confirm spendable wallet inventory. Frozen balances never count.
    pub fn deficits(&self, inventory: &InventorySnapshot) -> Result<Vec<Target>, String> {
        self.validate()?;
        if inventory.slot == 0 || inventory.tokens.len() > crate::risk::accounting::HOLDINGS_MAX {
            return Err("invalid setup inventory bounds".into());
        }
        let mut accounts = std::collections::BTreeSet::new();
        for token in &inventory.tokens {
            if !accounts.insert(&token.account) {
                return Err("duplicate setup inventory account".into());
            }
        }
        let mut deficits = Vec::with_capacity(self.targets.len());
        for target in &self.targets {
            let balance = inventory
                .tokens
                .iter()
                .filter(|token| token.mint == target.mint && !token.frozen)
                .try_fold(0u64, |sum, token| sum.checked_add(token.atoms))
                .ok_or("setup inventory overflow")?;
            let has_account = inventory
                .tokens
                .iter()
                .any(|token| token.mint == target.mint && !token.frozen);
            if balance < target.atoms || !has_account {
                deficits.push(Target {
                    mint: target.mint.clone(),
                    atoms: target.atoms - balance,
                });
            }
        }
        assert!(deficits.len() <= self.targets.len());
        Ok(deficits)
    }
}

fn valid_mint(mint: &str) -> Result<(), String> {
    // Chain adapters additionally decode the address before any execution.
    if !(32..=44).contains(&mint.len())
        || !mint
            .bytes()
            .all(|b| b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz".contains(&b))
    {
        return Err("invalid setup mint".into());
    }
    Ok(())
}

/// The sub-step of an installed deployment. Absence means legacy/no setup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub enum Status {
    Checking,
    Reconciling {
        signature: String,
    },
    FundingRequired {
        deficits: Vec<Target>,
        native_deficit_lamports: u64,
    },
    Ready {
        slot: u64,
        observed_ms: u64,
    },
    Blocked {
        why: String,
    },
}

/// No cached success survives missing, future, stale or failed evidence.
pub fn assess(
    policy: &Policy,
    owner: &str,
    inventory: &InventorySnapshot,
    observed_ms: u64,
    now_ms: u64,
) -> Status {
    let age = now_ms.checked_sub(observed_ms);
    if inventory.owner != owner
        || observed_ms == 0
        || age.is_none_or(|age| age > INVENTORY_AGE_MS_MAX)
    {
        return Status::Blocked {
            why: "setup needs fresh finalized wallet inventory".into(),
        };
    }
    match policy.deficits(inventory) {
        Err(why) => Status::Blocked { why },
        Ok(deficits) => {
            let required = match policy.native_required(&deficits) {
                Ok(required) => required,
                Err(why) => return Status::Blocked { why },
            };
            let native_deficit_lamports = required.saturating_sub(inventory.native_lamports);
            if deficits.is_empty() && native_deficit_lamports == 0 {
                Status::Ready {
                    slot: inventory.slot,
                    observed_ms,
                }
            } else {
                Status::FundingRequired {
                    deficits,
                    native_deficit_lamports,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::accounting::TokenHolding;

    fn policy() -> Policy {
        Policy {
            funding_mint: "1".repeat(32),
            spend_atoms_max: 100,
            cost_lamports_max: 10,
            native_reserve_lamports: 5,
            slippage_bps_max: 100,
            venues: vec![],
            targets: vec![Target {
                mint: "2".repeat(32),
                atoms: 10,
            }],
        }
    }
    fn inventory() -> InventorySnapshot {
        InventorySnapshot {
            owner: "synthetic".into(),
            slot: 1,
            native_lamports: 5,
            tokens: vec![TokenHolding {
                account: "synthetic-token".into(),
                mint: "2".repeat(32),
                atoms: 10,
                frozen: false,
                native_backing_and_rent_lamports: 0,
            }],
        }
    }
    #[test]
    fn only_fresh_owned_inventory_is_ready() {
        let (policy, inventory) = (policy(), inventory());
        assert!(matches!(
            assess(&policy, "synthetic", &inventory, 1, 15_001),
            Status::Ready { .. }
        ));
        for (owner, observed, now) in [
            ("other", 1, 1),
            ("synthetic", 0, 1),
            ("synthetic", 2, 1),
            ("synthetic", 1, 15_002),
        ] {
            assert!(matches!(
                assess(&policy, owner, &inventory, observed, now),
                Status::Blocked { .. }
            ));
        }
    }
    #[test]
    fn frozen_tokens_and_native_reserve_remain_deficits() {
        let mut inventory = inventory();
        inventory.tokens[0].frozen = true;
        inventory.native_lamports = 4;
        assert_eq!(
            assess(&policy(), "synthetic", &inventory, 1, 1),
            Status::FundingRequired {
                deficits: vec![Target {
                    mint: "2".repeat(32),
                    atoms: 10
                }],
                native_deficit_lamports: 11,
            }
        );
    }
    #[test]
    fn duplicate_inventory_and_overflow_are_refused() {
        let mut inventory = inventory();
        inventory.tokens.push(inventory.tokens[0].clone());
        assert!(policy().deficits(&inventory).is_err());
        inventory.tokens[1].account = "another".into();
        inventory.tokens[1].atoms = u64::MAX;
        assert!(policy().deficits(&inventory).is_err());
    }
    #[test]
    fn invalid_and_unbounded_authority_is_refused() {
        let mut policy = policy();
        policy.targets.push(policy.targets[0].clone());
        assert!(policy.validate().is_err());
        policy.targets.pop();
        policy.slippage_bps_max = 10_001;
        assert!(policy.validate().is_err());
        policy.slippage_bps_max = 0;
        policy.targets[0].atoms = 0;
        assert!(policy.validate().is_ok());
    }
    #[test]
    fn empty_account_targets_require_a_spendable_account() {
        let mut policy = policy();
        policy.targets[0].atoms = 0;
        let mut snapshot = inventory();
        snapshot.tokens.clear();
        assert_eq!(policy.deficits(&snapshot).unwrap(), policy.targets);
        snapshot = inventory();
        snapshot.tokens[0].atoms = 0;
        snapshot.tokens[0].frozen = false;
        assert!(policy.deficits(&snapshot).unwrap().is_empty());
        snapshot.tokens[0].frozen = true;
        assert_eq!(policy.deficits(&snapshot).unwrap(), policy.targets);
    }

    #[test]
    fn old_mandate_version_cannot_silently_accept_setup() {
        let mut mandate = crate::Mandate::perp("synthetic", "X", 1.0, 1.0);
        mandate.setup = Some(policy());
        assert!(mandate.validate().unwrap_err().contains("v0.4.0"));
        mandate.version = crate::mandate::Version::V0_4_0;
        assert!(mandate.validate().is_ok());
        let roundtrip: crate::Mandate =
            serde_json::from_str(&serde_json::to_string(&mandate).unwrap()).unwrap();
        assert_eq!(roundtrip, mandate);
    }
}
