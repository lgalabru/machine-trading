//! One bounded inventory worker per configured wallet, shared by all strategies.
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mtx_core::risk::accounting::{InventorySnapshot, InventoryStatus};
use solana_pubkey::Pubkey;

use super::{Authority, Event, State};

impl Authority {
    /// A held authority may reconcile setup, but must not start an acquisition.
    pub fn check_setup_admission(&self, strategy: &str, wallet: Pubkey) -> Result<(), String> {
        self.check_scope(strategy, wallet)?;
        if self.store.is_failed()
            || self.state.portfolio.is_held()
            || self.state.wallets[&wallet.to_string()].is_held()
            || self.state.strategies[strategy].is_held()
        {
            return Err("setup is held by risk authority".into());
        }
        Ok(())
    }

    /// A setup wallet cannot have unrelated unresolved spending.
    pub fn check_setup_pending(&self, wallet: &str, allowed: Option<&str>) -> Result<(), String> {
        if self.state.records.iter().any(|(signature, record)| {
            record.wallet == wallet
                && record.fee_paid_lamports.is_none()
                && Some(signature.as_str()) != allowed
        }) {
            return Err("setup wallet has another unresolved transaction".into());
        }
        Ok(())
    }

    /// Setup is a control-plane read, never an RPC on the trading path.
    pub fn setup_status(
        &self,
        policy: &mtx_core::setup::Policy,
        wallet: &str,
        now_ms: u64,
    ) -> mtx_core::setup::Status {
        use mtx_core::setup::Status;
        let Some(status) = self.inventory_status.get(wallet) else {
            return Status::Blocked {
                why: "setup inventory has not been observed".into(),
            };
        };
        if let Some(error) = &status.error {
            return Status::Blocked { why: error.clone() };
        }
        let Some(snapshot) = self.state.inventory.get(wallet) else {
            return Status::Blocked {
                why: "setup inventory has not been persisted".into(),
            };
        };
        let snapshot = match super::super::setup::associated_inventory(snapshot) {
            Ok(snapshot) => snapshot,
            Err(why) => return Status::Blocked { why },
        };
        match mtx_core::setup::assess(policy, wallet, &snapshot, status.observed_ms, now_ms) {
            Status::Ready { observed_ms, .. } => Status::Ready {
                slot: status.slot,
                observed_ms,
            },
            other => other,
        }
    }

    pub fn start_inventory(authority: &Arc<Mutex<Self>>, rpc_url: &str) -> Result<(), String> {
        let runtime =
            tokio::runtime::Handle::try_current().map_err(|_| "inventory requires runtime")?;
        let wallets: Vec<Pubkey> = authority
            .lock()
            .expect("risk poisoned")
            .state
            .config
            .wallets
            .keys()
            .map(|key| key.parse().expect("validated wallet"))
            .collect();
        assert!(wallets.len() <= super::SCOPES_MAX);
        for wallet in wallets {
            let weak = Arc::downgrade(authority);
            let url = rpc_url.to_string();
            runtime.spawn(async move {
                // Inventory scans are slower than fee evidence; separate tasks
                // prevent a 10-second scan from stalling 250-ms fee refreshes.
                let mut interval = tokio::time::interval(Duration::from_secs(5));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    if weak.strong_count() == 0 {
                        return;
                    }
                    let result = mtx_kit::chain::inventory::inspect(&url, wallet).await;
                    let Some(authority) = weak.upgrade() else {
                        return;
                    };
                    authority
                        .lock()
                        .expect("risk poisoned")
                        .record_inventory(wallet, result);
                }
            });
        }
        Ok(())
    }
    fn record_inventory(&mut self, wallet: Pubkey, result: Result<InventorySnapshot, String>) {
        let key = wallet.to_string();
        let result = result.and_then(|snapshot| {
            if snapshot.owner != key {
                return Err("inventory wallet mismatch".into());
            }
            if self
                .inventory_status
                .get(&key)
                .is_some_and(|previous| snapshot.slot < previous.slot)
            {
                return Err("inventory observation regressed".into());
            }
            self.state.check_inventory(&snapshot)?;
            let changed = self.state.inventory.get(&key).is_none_or(|previous| {
                previous.native_lamports != snapshot.native_lamports
                    || previous.tokens != snapshot.tokens
            });
            if changed {
                self.persist(Event::Inventory {
                    snapshot: snapshot.clone(),
                })?;
            }
            Ok(snapshot)
        });
        match result {
            Ok(snapshot) => {
                self.inventory_status.insert(
                    key,
                    InventoryStatus {
                        observed_ms: SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                        slot: snapshot.slot,
                        native_lamports: snapshot.native_lamports,
                        token_accounts: snapshot.tokens.len() as u32,
                        error: None,
                    },
                );
            }
            Err(error) => {
                self.inventory_status.entry(key).or_default().error =
                    Some(error.chars().take(512).collect());
            }
        }
    }
}
impl State {
    fn check_inventory(&self, snapshot: &InventorySnapshot) -> Result<(), String> {
        if !self.config.wallets.contains_key(&snapshot.owner)
            || snapshot.slot == 0
            || snapshot.tokens.len() > mtx_kit::chain::inventory::TOKEN_ACCOUNTS_MAX
        {
            return Err("inventory scope or bounds".into());
        }
        if let Some(previous) = self.inventory.get(&snapshot.owner) {
            if snapshot.slot < previous.slot {
                return Err("inventory bank regressed".into());
            }
            if snapshot.slot == previous.slot && snapshot != previous {
                return Err("conflicting inventory at finalized bank".into());
            }
        }
        let mut accounts = BTreeSet::new();
        for token in &snapshot.tokens {
            token
                .account
                .parse::<Pubkey>()
                .map_err(|_| "invalid inventory address")?;
            token
                .mint
                .parse::<Pubkey>()
                .map_err(|_| "invalid inventory mint")?;
            if !accounts.insert(&token.account) {
                return Err("duplicate inventory account".into());
            }
        }
        Ok(())
    }
    pub(super) fn apply_inventory(&mut self, snapshot: InventorySnapshot) -> Result<(), String> {
        self.check_inventory(&snapshot)?;
        self.inventory.insert(snapshot.owner.clone(), snapshot);
        assert!(self.inventory.len() <= self.config.wallets.len());
        Ok(())
    }
    pub(super) fn validate_inventory(&self) -> Result<(), String> {
        if self.inventory.len() > self.config.wallets.len() {
            return Err("inventory scope count".into());
        }
        for (wallet, snapshot) in &self.inventory {
            if wallet != &snapshot.owner {
                return Err("inventory owner key mismatch".into());
            }
            self.check_inventory(snapshot)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{super::tests::config, *};
    #[test]
    fn inventory_changes_are_durable_shared_and_never_clear_holds() {
        let config = config();
        let owner: Pubkey = config.wallets.keys().next().unwrap().parse().unwrap();
        let authority = Authority::open(config.clone()).unwrap();
        {
            let mut authority = authority.lock().unwrap();
            authority.hold(true).unwrap();
            authority.record_inventory(
                owner,
                Ok(InventorySnapshot {
                    owner: owner.to_string(),
                    slot: 100,
                    native_lamports: 42,
                    tokens: vec![],
                }),
            );
            let sequence = authority.state.sequence;
            authority.record_inventory(
                owner,
                Ok(InventorySnapshot {
                    owner: owner.to_string(),
                    slot: 101,
                    native_lamports: 42,
                    tokens: vec![],
                }),
            );
            assert_eq!(
                authority.state.sequence, sequence,
                "unchanged balances do not write another heartbeat"
            );
            assert_eq!(authority.inventory_status[&owner.to_string()].slot, 101);
            assert!(authority.state.portfolio.is_held());
            authority.record_inventory(owner, Err("reader failed".into()));
            assert!(
                authority.inventory_status[&owner.to_string()]
                    .error
                    .is_some()
            );
            assert_eq!(
                authority.state.inventory[&owner.to_string()].native_lamports,
                42
            );
        }
        drop(authority);
        let restored = Authority::open(config).unwrap();
        let restored = restored.lock().unwrap();
        assert_eq!(
            restored.state.inventory[&owner.to_string()].native_lamports,
            42
        );
        assert!(
            restored.inventory_status.is_empty(),
            "restart cannot present stale inventory as fresh"
        );
        assert!(restored.state.portfolio.is_held());
    }
}
