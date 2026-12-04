//! Crash-safe single-cycle checkpoints. This is not a trading admission profile.
//! Hosts still require fee authority, wallet exclusivity and verified route bounds.
use std::path::Path;

use mtx_core::inventory_cycle::{CHECKPOINT_BYTES_MAX, Intent, Policy, Receipt, State};

use super::store::Store;
pub(super) mod receipt;

pub struct InventoryCycle {
    state: State,
    store: Store,
}

impl InventoryCycle {
    /// A dedicated path belongs to one process. Missing state beside an existing
    /// lock fails closed instead of erasing prior reservations or cost basis.
    pub fn open(path: &Path, policy: Policy) -> Result<Self, String> {
        policy.validate().map_err(|error| error.to_string())?;
        let mut store = Store::open(path)?;
        let state = match store.read_bounded(CHECKPOINT_BYTES_MAX as u64)? {
            Some(bytes) => State::restore(&bytes, &policy).map_err(|error| error.to_string())?,
            None => {
                let state = State::new(policy).map_err(|error| error.to_string())?;
                store.write(&state.checkpoint().map_err(|error| error.to_string())?)?;
                state
            }
        };
        Ok(Self { state, store })
    }

    pub fn state(&self) -> &State {
        &self.state
    }
    pub fn is_failed(&self) -> bool {
        self.store.is_failed()
    }

    /// A successful return means the exact intent is durable. Only then may the
    /// host proceed through its independent fee admission and transaction transport.
    pub fn reserve(
        &mut self,
        intent: Intent,
        available_input_units: u64,
        now_ms: u64,
    ) -> Result<(), String> {
        self.ensure_healthy()?;
        let next = self
            .state
            .reserved(intent, available_input_units, now_ms)
            .map_err(|error| error.to_string())?;
        self.commit(next)
    }

    pub fn settle(&mut self, receipt: Receipt) -> Result<(), String> {
        self.ensure_healthy()?;
        let next = self
            .state
            .settled(receipt)
            .map_err(|error| error.to_string())?;
        self.commit(next)
    }

    /// Reuse the shared reader's complete finalized wallet deltas. It must bind
    /// `digest` to the exact signature and verify all account ownership first.
    pub fn settle_accounting(
        &mut self,
        digest: [u8; 32],
        settlement: &mtx_core::risk::accounting::Settlement,
    ) -> Result<(), String> {
        self.ensure_healthy()?;
        let pending = self
            .state
            .pending()
            .filter(|intent| intent.transaction_digest == digest)
            .or_else(|| {
                self.state
                    .last_intent()
                    .filter(|intent| intent.transaction_digest == digest)
            })
            .ok_or("inventory cycle has no matching receipt")?;
        let receipt = receipt::convert(self.state.policy(), pending, digest, settlement)?;
        self.settle(receipt)
    }

    fn ensure_healthy(&self) -> Result<(), String> {
        if self.store.is_failed() {
            return Err("inventory cycle storage fault requires recovery".into());
        }
        Ok(())
    }

    fn commit(&mut self, next: State) -> Result<(), String> {
        if next == self.state {
            return Ok(());
        }
        let bytes = next.checkpoint().map_err(|error| error.to_string())?;
        assert!(bytes.len() <= CHECKPOINT_BYTES_MAX);
        self.store.write(&bytes)?;
        self.state = next;
        assert!(!self.store.is_failed());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use mtx_core::inventory_cycle::{Outcome, Side};

    use super::*;

    fn policy() -> Policy {
        Policy {
            wallet: [1; 32],
            inventory_mint: [2; 32],
            settlement_mint: [3; 32],
            buy_input_units_max: 100,
            buy_reserved_units_max: 300,
            buy_attempts_max: 3,
            quote_age_ms_max: 100,
        }
    }

    fn intent() -> Intent {
        Intent {
            sequence: 1,
            transaction_digest: [4; 32],
            side: Side::Buy,
            input_units: 100,
            input_mode: mtx_core::inventory_cycle::InputMode::Exact,
            output_units_min: 3,
            quoted_ms: 1000,
            last_valid_block_height: 10,
        }
    }

    #[test]
    fn pending_and_settlement_are_durable_and_exclusive() {
        let path = super::super::tests::config().state;
        let mut cycle = InventoryCycle::open(&path, policy()).unwrap();
        assert!(InventoryCycle::open(&path, policy()).is_err());
        cycle.reserve(intent(), 100, 1000).unwrap();
        drop(cycle);
        let mut cycle = InventoryCycle::open(&path, policy()).unwrap();
        assert_eq!(cycle.state().pending(), Some(intent()));
        assert!(cycle.reserve(intent(), 100, 1000).is_err());
        let receipt = Receipt {
            sequence: 1,
            transaction_digest: [4; 32],
            finalized_slot: 100,
            outcome: Outcome::Filled {
                input_units: 100,
                output_units: 3,
            },
        };
        cycle.settle(receipt).unwrap();
        cycle.settle(receipt).unwrap();
        drop(cycle);
        let cycle = InventoryCycle::open(&path, policy()).unwrap();
        assert_eq!(cycle.state().inventory_units(), 3);
        assert_eq!(cycle.state().cost_basis_settlement_units(), 100);
        assert_eq!(cycle.state().buy_attempts(), 1);
        drop(cycle);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn storage_failure_latches_until_recovery() {
        let path = super::super::tests::config().state;
        let mut cycle = InventoryCycle::open(&path, policy()).unwrap();
        std::fs::create_dir(path.with_extension("pending")).unwrap();
        assert!(cycle.reserve(intent(), 100, 1000).is_err());
        assert!(cycle.is_failed());
        assert!(cycle.state().pending().is_none());
        std::fs::remove_dir(path.with_extension("pending")).unwrap();
        assert!(cycle.reserve(intent(), 100, 1000).is_err());
        drop(cycle);
        let mut cycle = InventoryCycle::open(&path, policy()).unwrap();
        cycle.reserve(intent(), 100, 1000).unwrap();
        drop(cycle);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn missing_corrupt_or_foreign_snapshot_cannot_reset_authority() {
        let path = super::super::tests::config().state;
        drop(InventoryCycle::open(&path, policy()).unwrap());
        let mut foreign = policy();
        foreign.wallet = [9; 32];
        assert!(InventoryCycle::open(&path, foreign).is_err());
        std::fs::write(&path, vec![0; CHECKPOINT_BYTES_MAX + 1]).unwrap();
        assert!(InventoryCycle::open(&path, policy()).is_err());
        std::fs::write(&path, b"{}").unwrap();
        assert!(InventoryCycle::open(&path, policy()).is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(InventoryCycle::open(&path, policy()).is_err());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
