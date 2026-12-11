//! Operator policy contracts and deterministic budget enforcement.
//!
//! This coordinator must be owned by one admission authority. Serialized state
//! must be validated before use and durably committed before transmission.
//! It is not a durable journal, transaction validator or signing boundary.

pub mod accounting;
pub mod decision;

use serde::{Deserialize, Serialize};

/// Maximum outstanding reservations, bounding memory and admission work.
/// 4,096 covers bursts while refusing an indefinitely stalled transport.
pub const PENDING_MAX: u32 = 4_096;
/// The most unresolved transactions one wallet may have at once, whatever its
/// configuration. Each holds its worst-case input until a receipt or an
/// expiry proof settles it; a handful covers a desk sending a few times a
/// slot while lost sends take seconds to resolve.
pub const WALLET_PENDING_MAX: u32 = 8;

/// Private judgment over a caller-defined immutable snapshot.
///
/// Implementations must terminate promptly and perform no I/O. An approval
/// cannot override the enforcer's limits. Errors deny admission.
pub trait RiskPolicy<Context> {
    type Rejection;

    fn assess(&self, context: &Context) -> Result<(), Self::Rejection>;
}

/// Explicit operator fee budgets for one durable runtime epoch.
/// These are fee limits, not inventory allocations or loss limits. No defaults
/// are supplied. The runtime validates bounds and refuses configuration drift.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeeRiskConfig {
    pub state: std::path::PathBuf,
    pub portfolio_fee_lamports: u64,
    pub transaction_fee_lamports_max: u64,
    pub pending_max: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_reserve: Option<ExitReserve>,
    pub wallets: std::collections::BTreeMap<String, u64>,
    pub strategies: std::collections::BTreeMap<String, u64>,
    /// How many unresolved transactions a wallet may have at once, by
    /// wallet: 1..=[`WALLET_PENDING_MAX`]. A wallet absent here has one,
    /// so each send waits for the previous one's receipt or expiry.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub wallet_pending_max: std::collections::BTreeMap<String, u32>,
}

/// Headroom ordinary orders cannot consume. The same floor applies to each
/// scope; operators size it for their maximum simultaneous exit requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExitReserve {
    pub fee_lamports: u64,
    pub pending: u32,
}

/// Both quantities use caller-defined, consistent integer accounting units.
/// Separate enforcers are required for different currencies or budgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub limit: u64,
    pub committed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rejection {
    Held,
    Capacity,
    Budget,
    Overflow,
    UnknownReservation,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AdmissionError<PolicyError> {
    Enforcement(Rejection),
    Policy(PolicyError),
}

/// Opaque identity, meaningful only within the enforcer that issued it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Reservation {
    authority: uuid::Uuid,
    id: u64,
}

/// A bounded, single-authority budget ledger. No production limit defaults.
///
/// All pending outcomes retain their reservations until the caller supplies
/// definitive reconciliation. Dropping a reservation does not release it.
/// Sharing a wallet across processes requires an external durable authority.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskEnforcer {
    authority: uuid::Uuid,
    budget: Budget,
    pending: std::collections::BTreeMap<u64, u64>,
    pending_max: u32,
    reserved_total: u64,
    next_id: u64,
    held: bool,
    faulted: bool,
}

impl RiskEnforcer {
    /// The capacity bound prevents an unresponsive transport growing memory.
    pub fn new(budget: Budget, pending_max: u32) -> Result<Self, Rejection> {
        if pending_max == 0 || pending_max > PENDING_MAX {
            return Err(Rejection::Capacity);
        }
        if budget.committed > budget.limit {
            return Err(Rejection::Budget);
        }
        Ok(Self {
            authority: uuid::Uuid::new_v4(),
            budget,
            pending: Default::default(),
            pending_max,
            reserved_total: 0,
            next_id: 0,
            held: false,
            faulted: false,
        })
    }

    /// Validate a persisted ledger before admitting work. Deserialization alone
    /// is not validation and must never authorize submission.
    pub fn validate(&self) -> Result<(), Rejection> {
        if self.pending_max == 0
            || self.pending_max > PENDING_MAX
            || self.pending.len() > self.pending_max as usize
        {
            return Err(Rejection::Capacity);
        }
        if self.pending.keys().any(|id| *id >= self.next_id) {
            return Err(Rejection::UnknownReservation);
        }
        let reserved = self.pending.values().try_fold(0_u64, |total, amount| {
            total.checked_add(*amount).ok_or(Rejection::Overflow)
        })?;
        if reserved != self.reserved_total {
            return Err(Rejection::Budget);
        }
        if !self.faulted {
            let total = self
                .budget
                .committed
                .checked_add(reserved)
                .ok_or(Rejection::Overflow)?;
            if total > self.budget.limit {
                return Err(Rejection::Budget);
            }
        }
        Ok(())
    }

    /// Change capacity without resetting receipts, reservation identity or faults.
    /// The owning authority must authorize and durably journal this operation.
    pub fn reconfigure(&mut self, limit: u64, pending_max: u32) -> Result<(), Rejection> {
        if self.faulted {
            return Err(Rejection::Held);
        }
        if pending_max == 0
            || pending_max > PENDING_MAX
            || self.pending.len() > pending_max as usize
        {
            return Err(Rejection::Capacity);
        }
        let used = self
            .budget
            .committed
            .checked_add(self.reserved_total)
            .ok_or(Rejection::Overflow)?;
        if limit < used {
            return Err(Rejection::Budget);
        }
        self.budget.limit = limit;
        self.pending_max = pending_max;
        self.validate()?;
        assert_eq!(self.budget.limit, limit);
        Ok(())
    }

    /// Validate the journal's reference to an outstanding reservation.
    pub fn contains(&self, reservation: Reservation, amount: u64) -> bool {
        reservation.authority == self.authority
            && self.pending.get(&reservation.id) == Some(&amount)
    }

    /// Worst-case outstanding consumption, excluding already settled costs.
    pub fn reserved(&self) -> Result<u64, Rejection> {
        Ok(self.reserved_total)
    }

    /// Broken accounting evidence must not be cleared by an operator resume.
    pub fn latch_fault(&mut self) {
        self.faulted = true;
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub fn is_held(&self) -> bool {
        self.held || self.faulted
    }

    /// Holds affect new admission, never reconciliation of previous sends.
    pub fn set_held(&mut self, held: bool) {
        self.held = held;
    }

    pub fn budget(&self) -> Budget {
        self.budget
    }

    /// Check and reserve under exclusive access, with policy unable to mutate
    /// the ledger. `amount` includes the maximum possible cost, not an estimate.
    pub fn reserve<C, P: RiskPolicy<C>>(
        &mut self,
        policy: &P,
        context: &C,
        amount: u64,
    ) -> Result<Reservation, AdmissionError<P::Rejection>> {
        self.check(amount).map_err(AdmissionError::Enforcement)?;
        policy.assess(context).map_err(AdmissionError::Policy)?;
        self.allocate(amount)
    }

    /// Only a trusted authority with verified exit semantics may use this.
    /// Operator holds are bypassed; faults, budget and capacity are not.
    pub fn reserve_exit<C, P: RiskPolicy<C>>(
        &mut self,
        policy: &P,
        context: &C,
        amount: u64,
    ) -> Result<Reservation, AdmissionError<P::Rejection>> {
        self.check_exit(amount)
            .map_err(AdmissionError::Enforcement)?;
        policy.assess(context).map_err(AdmissionError::Policy)?;
        self.allocate(amount)
    }

    fn allocate<E>(&mut self, amount: u64) -> Result<Reservation, AdmissionError<E>> {
        let next = self
            .next_id
            .checked_add(1)
            .ok_or(AdmissionError::Enforcement(Rejection::Overflow))?;
        let id = self.next_id;
        assert!(!self.pending.contains_key(&id));
        self.reserved_total = self
            .reserved_total
            .checked_add(amount)
            .expect("preflight bounded reservation");
        self.pending.insert(id, amount);
        self.next_id = next;
        assert!(self.pending.len() <= self.pending_max as usize);
        Ok(Reservation {
            authority: self.authority,
            id,
        })
    }

    /// Preflight under the same exclusive authority used for reservation.
    pub fn check(&self, amount: u64) -> Result<(), Rejection> {
        if self.held {
            return Err(Rejection::Held);
        }
        self.check_exit(amount)
    }

    /// Preflight for verified host exits. This does not grant an exit capability.
    pub fn check_exit(&self, amount: u64) -> Result<(), Rejection> {
        self.next_id.checked_add(1).ok_or(Rejection::Overflow)?;
        if self.faulted {
            return Err(Rejection::Held);
        }
        if self.pending.len() >= self.pending_max as usize {
            return Err(Rejection::Capacity);
        }
        let total = self
            .budget
            .committed
            .checked_add(self.reserved_total)
            .ok_or(Rejection::Overflow)?
            .checked_add(amount)
            .ok_or(Rejection::Overflow)?;
        if total > self.budget.limit {
            return Err(Rejection::Budget);
        }
        Ok(())
    }

    /// Preflight settlement while holding the same exclusive ledger access.
    pub fn check_reconcile(
        &self,
        reservation: Reservation,
        consumed: u64,
    ) -> Result<(), Rejection> {
        if reservation.authority != self.authority || !self.pending.contains_key(&reservation.id) {
            return Err(Rejection::UnknownReservation);
        }
        self.budget
            .committed
            .checked_add(consumed)
            .ok_or(Rejection::Overflow)?;
        Ok(())
    }

    /// Resolve a definitive outcome, counting actual consumption once.
    /// Unknown outcomes must not call this method. Failed transactions may
    /// consume fees. Over-budget evidence is recorded and holds admission.
    /// Duplicate or foreign identities return an error without changing state.
    pub fn reconcile(&mut self, reservation: Reservation, consumed: u64) -> Result<(), Rejection> {
        if reservation.authority != self.authority {
            return Err(Rejection::UnknownReservation);
        }
        let reserved = *self
            .pending
            .get(&reservation.id)
            .ok_or(Rejection::UnknownReservation)?;
        let Some(committed) = self.budget.committed.checked_add(consumed) else {
            self.faulted = true;
            return Err(Rejection::Overflow);
        };
        self.reserved_total = self
            .reserved_total
            .checked_sub(reserved)
            .expect("reservation included in total");
        self.pending.remove(&reservation.id);
        self.budget.committed = committed;
        if consumed > reserved || committed > self.budget.limit {
            self.faulted = true;
        }
        assert!(!self.pending.contains_key(&reservation.id));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_reservation_total_is_independently_validated() {
        let mut ledger = RiskEnforcer::new(
            Budget {
                limit: 10,
                committed: 0,
            },
            2,
        )
        .unwrap();
        ledger.reserve(&Policy(true), &(), 4).unwrap();
        ledger.validate().unwrap();
        ledger.reserved_total = 0;
        assert_eq!(ledger.validate(), Err(Rejection::Budget));
    }

    struct Policy(bool);
    impl RiskPolicy<()> for Policy {
        type Rejection = ();
        fn assess(&self, _: &()) -> Result<(), ()> {
            if self.0 { Ok(()) } else { Err(()) }
        }
    }

    #[test]
    fn host_exit_reservations_keep_policy_fault_and_budget_checks() {
        let mut ledger = RiskEnforcer::new(
            Budget {
                limit: 10,
                committed: 0,
            },
            2,
        )
        .unwrap();
        ledger.set_held(true);
        assert!(ledger.reserve(&Policy(true), &(), 1).is_err());
        assert!(matches!(
            ledger.reserve_exit(&Policy(false), &(), 1),
            Err(AdmissionError::Policy(()))
        ));
        assert_eq!(ledger.reserved().unwrap(), 0);
        ledger.reserve_exit(&Policy(true), &(), 7).unwrap();
        assert!(ledger.reserve_exit(&Policy(true), &(), 4).is_err());
        ledger.latch_fault();
        ledger.set_held(false);
        assert!(ledger.reserve_exit(&Policy(true), &(), 1).is_err());
        assert_eq!(ledger.reserved().unwrap(), 7);
    }

    #[test]
    fn reservations_compete_and_receipts_count_once() {
        let mut ledger = RiskEnforcer::new(
            Budget {
                limit: 10,
                committed: 0,
            },
            2,
        )
        .unwrap();
        let first = ledger.reserve(&Policy(true), &(), 7).unwrap();
        assert_eq!(
            ledger.reserve(&Policy(true), &(), 4),
            Err(AdmissionError::Enforcement(Rejection::Budget))
        );
        assert!(ledger.reserve(&Policy(true), &(), 3).is_ok());
        ledger.reconcile(first, 2).unwrap();
        assert_eq!(
            ledger.reconcile(first, 2),
            Err(Rejection::UnknownReservation)
        );
        assert_eq!(ledger.budget().committed, 2);
        assert!(ledger.reserve(&Policy(true), &(), 5).is_ok());
    }

    #[test]
    fn foreign_receipts_cannot_release_another_budget() {
        let budget = Budget {
            limit: 10,
            committed: 0,
        };
        let mut first = RiskEnforcer::new(budget, 1).unwrap();
        let mut second = RiskEnforcer::new(budget, 1).unwrap();
        let id = first.reserve(&Policy(true), &(), 10).unwrap();
        let other = second.reserve(&Policy(true), &(), 10).unwrap();
        assert_eq!(second.reconcile(id, 0), Err(Rejection::UnknownReservation));
        second.reconcile(other, 0).unwrap();
        first.reconcile(id, 0).unwrap();
    }

    #[test]
    fn policy_denial_and_holds_do_not_spend() {
        let mut ledger = RiskEnforcer::new(
            Budget {
                limit: 10,
                committed: 0,
            },
            1,
        )
        .unwrap();
        assert_eq!(
            ledger.reserve(&Policy(false), &(), 10),
            Err(AdmissionError::Policy(()))
        );
        let id = ledger.reserve(&Policy(true), &(), 10).unwrap();
        ledger.set_held(true);
        ledger.reconcile(id, 1).unwrap();
        assert_eq!(
            ledger.reserve(&Policy(true), &(), 1),
            Err(AdmissionError::Enforcement(Rejection::Held))
        );
        assert_eq!(ledger.budget().committed, 1);
    }

    #[test]
    fn overflow_capacity_and_excess_consumption_fail_closed() {
        let mut ledger = RiskEnforcer::new(
            Budget {
                limit: u64::MAX,
                committed: 1,
            },
            1,
        )
        .unwrap();
        assert_eq!(
            ledger.reserve(&Policy(true), &(), u64::MAX),
            Err(AdmissionError::Enforcement(Rejection::Overflow))
        );
        let id = ledger.reserve(&Policy(true), &(), 1).unwrap();
        assert_eq!(
            ledger.reserve(&Policy(true), &(), 0),
            Err(AdmissionError::Enforcement(Rejection::Capacity))
        );
        ledger.reconcile(id, 2).unwrap();
        assert_eq!(
            ledger.reserve(&Policy(true), &(), 0),
            Err(AdmissionError::Enforcement(Rejection::Held))
        );
    }
}

/// Read-only operational accounting, with all amounts in lamports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeeScopeStatus {
    pub limit_lamports: u64,
    pub paid_lamports: u64,
    pub reserved_lamports: u64,
    pub held: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeeRiskStatus {
    /// Finalized receipt flows. Missing on older runtimes; not a wallet valuation.
    #[serde(default)]
    pub accounting: Option<Box<accounting::Summary>>,
    #[serde(default)]
    pub inventory: Option<Box<std::collections::BTreeMap<String, accounting::InventoryStatus>>>,
    pub portfolio: FeeScopeStatus,
    pub wallets: std::collections::BTreeMap<String, FeeScopeStatus>,
    pub strategies: std::collections::BTreeMap<String, FeeScopeStatus>,
    pub records: u32,
    pub records_max: u32,
    /// Absent on older runtimes. Counters reset when the authority opens.
    #[serde(default)]
    pub monitoring: Option<Box<FeeRiskMonitoring>>,
}

/// Operational evidence, separate from durable economic accounting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeeRiskMonitoring {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory_registered_ms: Option<std::collections::BTreeMap<String, u64>>,
    /// Durable inventory views keyed by strategy, absent on older runtimes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory_cycles:
        Option<std::collections::BTreeMap<String, crate::inventory_cycle::Status>>,
    /// Durable run windows. Older runtimes omit this map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roundtrip_runs: Option<std::collections::BTreeMap<String, crate::roundtrip::RunStatus>>,
    pub started_ms: u64,
    pub admission_calls: u64,
    pub admitted: u64,
    pub refused: u64,
    pub transport_errors: u64,
    pub evidence_errors: u64,
    pub last_refusal: Option<String>,
    pub pending: u32,
    pub pending_max: u32,
    pub transaction_fee_lamports_max: u64,
    pub storage_fault: bool,
    #[serde(default)]
    pub records_retired: Option<u64>,
    #[serde(default)]
    pub ledger_sequence: Option<u64>,
    #[serde(default)]
    pub exit_reserve: Option<ExitReserve>,
    #[serde(default)]
    pub host_exits_pending: Option<u32>,
    #[serde(default)]
    pub host_exits_admitted: Option<u64>,
}

#[cfg(test)]
mod monitoring_compatibility_tests {
    use super::*;
    #[test]
    fn legacy_status_has_unavailable_monitoring_instead_of_zero_counters() {
        let status: FeeRiskStatus = serde_json::from_str(
            r#"{
          "portfolio":{"limit_lamports":0,"paid_lamports":0,"reserved_lamports":0,"held":true},
          "wallets":{},"strategies":{},"records":0,"records_max":4096
        }"#,
        )
        .unwrap();
        assert!(status.monitoring.is_none());
        assert!(status.portfolio.held);
    }
}
