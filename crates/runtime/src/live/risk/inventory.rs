//! One bounded balance thread for all configured wallets and strategy subscriptions.
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use mtx_core::risk::accounting::{InventorySnapshot, InventoryStatus};
use solana_pubkey::Pubkey;

use super::{Authority, Event, State};

impl Authority {
    /// Native fee evidence must be fresh and include every settled receipt.
    pub(super) fn native_inventory(
        &self,
        wallet: Pubkey,
        now_ms: u64,
    ) -> Result<(u64, u64, u64), String> {
        let key = wallet.to_string();
        let status = self
            .inventory_status
            .get(&key)
            .ok_or("native balance warming")?;
        let age_ms = now_ms
            .checked_sub(status.observed_ms)
            .ok_or("native balance from future")?;
        if status.error.is_some() || age_ms >= 1_000 {
            return Err("native balance stale or failed".into());
        }
        let receipt_slot = self
            .state
            .accounting
            .wallets
            .get(&key)
            .and_then(|wallet| wallet.accounts.get(&key))
            .map_or(0, |account| account.slot);
        if status.slot < receipt_slot {
            return Err("native balance predates settlement".into());
        }
        let paid = self
            .state
            .wallets
            .get(&key)
            .ok_or("unknown balance wallet")?
            .budget()
            .committed;
        Ok((status.native_lamports, paid, age_ms))
    }

    /// Setup consumes the same evidence as trading, without another RPC scan.
    pub fn setup_inventory(&self, wallet: Pubkey) -> Option<(InventorySnapshot, u64)> {
        let key = wallet.to_string();
        let status = self.inventory_status.get(&key)?;
        if status.error.is_some() {
            return None;
        }
        let mut snapshot = self.state.inventory.get(&key)?.clone();
        snapshot.slot = status.slot;
        Some((snapshot, status.observed_ms))
    }

    /// Cached finalized ATA holdings. No RPC or durable writes in this read.
    pub fn pool_inventory(&self, wallet: Pubkey, now_ms: u64) -> Result<[u64; 2], String> {
        use mtx_kit::{
            protocols::USDC_MINT,
            token::{TOKEN_PROGRAM_ID, associated_token_address},
        };
        let key = wallet.to_string();
        self.check_reading_pending(&key)?;
        let status = self
            .inventory_status
            .get(&key)
            .ok_or("round trip inventory unavailable")?;
        // Three inventory intervals permit ordinary finalized-bank latency.
        const INVENTORY_AGE_MS_MAX: u64 = 15_000;
        let age = now_ms
            .checked_sub(status.observed_ms)
            .ok_or("future wallet inventory")?;
        if status.error.is_some() || age > INVENTORY_AGE_MS_MAX {
            return Err("round trip inventory stale or failed".into());
        }
        let snapshot = self
            .state
            .inventory
            .get(&key)
            .ok_or("round trip inventory unpersisted")?;
        let mints = [super::super::roundtrip::WRAPPED_SOL_MINT, USDC_MINT];
        let mut amounts = [0; 2];
        for (index, mint) in mints.iter().enumerate() {
            let address = associated_token_address(&wallet, mint, &TOKEN_PROGRAM_ID).to_string();
            let token = snapshot
                .tokens
                .iter()
                .find(|token| token.account == address)
                .ok_or("round trip requires both associated token accounts from setup")?;
            if token.mint != mint.to_string() || token.frozen {
                return Err("round trip inventory mint or frozen state invalid".into());
            }
            amounts[index] = token.atoms;
        }
        if let Some((reserved_mint, reserved)) = self.reserved_input(wallet)? {
            for (index, mint) in mints.iter().enumerate() {
                if *mint == reserved_mint {
                    amounts[index] = amounts[index].saturating_sub(reserved);
                }
            }
        }
        Ok(amounts)
    }

    /// Read a registered mint from the shared finalized wallet index. Token-account
    /// ownership was checked by the subscriber; this read never treats a quote as funding.
    pub fn inventory_balance(
        &self,
        wallet: Pubkey,
        mint: Pubkey,
        now_ms: u64,
    ) -> Result<u64, String> {
        self.check_reading_pending(&wallet.to_string())?;
        let amount = self.observed_balance(wallet, mint, now_ms)?;
        match self.reserved_input(wallet)? {
            Some((reserved_mint, reserved)) if reserved_mint == mint => {
                Ok(amount.saturating_sub(reserved))
            }
            _ => Ok(amount),
        }
    }

    /// A mint's finalized holding, before what unresolved sends may spend.
    fn observed_balance(&self, wallet: Pubkey, mint: Pubkey, now_ms: u64) -> Result<u64, String> {
        let key = wallet.to_string();
        let status = self
            .inventory_status
            .get(&key)
            .ok_or("inventory unavailable")?;
        let snapshot = self
            .state
            .inventory
            .get(&key)
            .ok_or("inventory unpersisted")?;
        // Three polling intervals tolerate finalized-bank delivery latency.
        const INVENTORY_AGE_MS_MAX: u64 = 15_000;
        if status.error.is_some()
            || now_ms
                .checked_sub(status.observed_ms)
                .is_none_or(|age| age > INVENTORY_AGE_MS_MAX)
        {
            return Err("inventory stale, failed or in the future".into());
        }
        let receipt_slot = self
            .state
            .accounting
            .wallets
            .get(&key)
            .and_then(|wallet| wallet.accounts.values().map(|account| account.slot).max())
            .unwrap_or(0);
        if status.slot < receipt_slot {
            return Err("inventory predates settlement".into());
        }
        let mint = mint.to_string();
        let mut amount = 0_u64;
        let mut found = false;
        for token in &snapshot.tokens {
            if token.mint == mint {
                if token.frozen {
                    return Err("inventory token account frozen".into());
                }
                amount = amount
                    .checked_add(token.atoms)
                    .ok_or("inventory quantity overflow")?;
                found = true;
            }
        }
        if !found {
            return Err("required inventory mint not observed".into());
        }
        Ok(amount)
    }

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

    /// How many unresolved transactions `wallet` may have at once. An
    /// inventory-cycle wallet keeps one: its receipts settle a cost basis in
    /// order.
    fn wallet_pending_bound(&self, wallet: &str) -> usize {
        if self.state.cycles.contains_key(wallet) {
            return 1;
        }
        let bound = self
            .state
            .config
            .wallet_pending_max
            .get(wallet)
            .copied()
            .unwrap_or(1);
        assert!((1..=mtx_core::risk::WALLET_PENDING_MAX).contains(&bound));
        bound as usize
    }

    /// The wallet's unresolved sends: its ledger's pending reservations,
    /// one per unresolved record of it (`State::validate_records` proves
    /// the two agree on every open and checkpoint), so admission needn't
    /// scan every record.
    pub(super) fn unresolved_count(&self, wallet: &str) -> usize {
        let pending = self
            .state
            .wallets
            .get(wallet)
            .map_or(0, mtx_core::risk::RiskEnforcer::pending_count);
        debug_assert_eq!(
            pending,
            self.state
                .records
                .values()
                .filter(|record| record.wallet == wallet && record.fee_paid_lamports.is_none())
                .count(),
            "a wallet's pending reservations are its unresolved records"
        );
        pending
    }

    /// Trading sends may overlap up to the wallet's pending bound: the count
    /// already unresolved, or why one more can't start.
    pub fn check_trading_pending(&self, wallet: &str) -> Result<usize, String> {
        let unresolved = self.unresolved_count(wallet);
        let bound = self.wallet_pending_bound(wallet);
        if unresolved < bound {
            return Ok(unresolved);
        }
        if bound == 1 {
            return Err("setup wallet has another unresolved transaction".into());
        }
        Err(format!(
            "wallet has {unresolved} unresolved transactions, its bound is {bound}"
        ))
    }

    /// A read of what a wallet can spend. With one send allowed, it waits
    /// for that send to resolve, as it always has; with more, it answers
    /// net of what the unresolved ones may still spend.
    fn check_reading_pending(&self, wallet: &str) -> Result<(), String> {
        if self.wallet_pending_bound(wallet) == 1 && self.unresolved_count(wallet) > 0 {
            return Err("setup wallet has another unresolved transaction".into());
        }
        Ok(())
    }

    /// What every unresolved send of a round-trip wallet may still spend,
    /// at worst: its policy's whole input each, in the settlement mint.
    fn reserved_input(&self, wallet: Pubkey) -> Result<Option<(Pubkey, u64)>, String> {
        let unresolved = self.unresolved_count(&wallet.to_string());
        if unresolved == 0 {
            return Ok(None);
        }
        let Some(policy) = self.roundtrip_policy(wallet) else {
            return Ok(None);
        };
        let reserved = policy
            .input_atoms_max
            .checked_mul(unresolved as u64)
            .ok_or("reserved input overflow")?;
        Ok(Some((settlement_mint(policy)?, reserved)))
    }

    /// The wallet's round-trip limits: registered by its strategy, or kept
    /// with its run across a restart.
    fn roundtrip_policy(&self, wallet: Pubkey) -> Option<&mtx_core::roundtrip::Policy> {
        self.serial_wallets.get(&wallet).or_else(|| {
            self.state
                .roundtrip_runs
                .get(&wallet.to_string())
                .map(super::roundtrip::Run::policy)
        })
    }

    /// A send that overlaps `unresolved` others must find its own worst-case
    /// input on top of theirs, so two sends never count the same tokens.
    pub(super) fn check_concurrent_input(
        &self,
        wallet: Pubkey,
        unresolved: usize,
    ) -> Result<(), String> {
        assert!(unresolved > 0);
        let policy = self
            .roundtrip_policy(wallet)
            .ok_or("overlapping sends need a round trip's input bound")?;
        let mint = settlement_mint(policy)?;
        let needed = policy
            .input_atoms_max
            .checked_mul(unresolved as u64 + 1)
            .ok_or("reserved input overflow")?;
        let observed = self.observed_balance(wallet, mint, super::super::roundtrip::now_ms()?)?;
        if observed < needed {
            return Err(format!(
                "overlapping sends need {needed} input atoms, the wallet holds {observed}"
            ));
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

    pub fn start_inventory(
        authority: &Arc<Mutex<Self>>,
        rpc_url: &str,
        config: mtx_kit::chain::inventory::service::Config,
    ) -> Result<(), String> {
        use mtx_kit::chain::inventory::{batch::Wallet, service::Service};
        let wallets = authority
            .lock()
            .expect("risk poisoned")
            .state
            .config
            .wallets
            .keys()
            .map(|key| Wallet {
                owner: key.parse().expect("validated wallet"),
                tokens: Vec::new(),
            })
            .collect();
        let weak = Arc::downgrade(authority);
        let observer = Arc::new(move |wallet, result| {
            if let Some(authority) = weak.upgrade() {
                authority
                    .lock()
                    .expect("risk poisoned")
                    .record_inventory(wallet, result);
            }
        });
        let service = Service::start(rpc_url.to_string(), wallets, config, observer)?;
        let mut authority = authority.lock().expect("risk poisoned");
        assert!(
            authority.balances.is_none(),
            "only one balance worker owns the endpoint"
        );
        authority.balances = Some(service);
        Ok(())
    }
    pub(super) fn record_inventory(
        &mut self,
        wallet: Pubkey,
        result: Result<InventorySnapshot, String>,
    ) {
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
                        native_lamports_exact: snapshot.native_lamports.to_string(),
                        observed_ms: SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                        slot: snapshot.slot,
                        native_lamports: snapshot.native_lamports,
                        token_accounts: snapshot.tokens.len() as u32,
                        tokens: snapshot
                            .tokens
                            .into_iter()
                            .map(|token| mtx_core::risk::accounting::InventoryTokenStatus {
                                account: token.account,
                                mint: token.mint,
                                atoms: token.atoms.to_string(),
                                frozen: token.frozen,
                            })
                            .collect(),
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
    fn native_fee_cache_preserves_freshness_and_settlement_ordering() {
        use mtx_core::risk::accounting::{AccountBalance, Asset};
        let config = config();
        let owner: Pubkey = config.wallets.keys().next().unwrap().parse().unwrap();
        let authority = Authority::open(config).unwrap();
        let mut authority = authority.lock().unwrap();
        assert!(authority.native_inventory(owner, 1).is_err());
        authority.record_inventory(
            owner,
            Ok(InventorySnapshot {
                owner: owner.to_string(),
                slot: 100,
                native_lamports: 42,
                tokens: vec![],
            }),
        );
        let observed = authority.inventory_status[&owner.to_string()].observed_ms;
        assert_eq!(
            authority.native_inventory(owner, observed).unwrap(),
            (42, 0, 0)
        );
        assert!(authority.native_inventory(owner, observed - 1).is_err());
        assert!(authority.native_inventory(owner, observed + 1_000).is_err());
        authority
            .state
            .accounting
            .wallets
            .entry(owner.to_string())
            .or_default()
            .accounts
            .insert(
                owner.to_string(),
                AccountBalance {
                    asset: Asset::Native,
                    slot: 101,
                    atoms: 40,
                    ambiguous: false,
                },
            );
        assert!(authority.native_inventory(owner, observed).is_err());
        authority.record_inventory(
            owner,
            Ok(InventorySnapshot {
                owner: owner.to_string(),
                slot: 101,
                native_lamports: 40,
                tokens: vec![],
            }),
        );
        let observed = authority.inventory_status[&owner.to_string()].observed_ms;
        assert_eq!(authority.native_inventory(owner, observed).unwrap().0, 40);
        authority.record_inventory(owner, Err("unavailable".into()));
        assert!(authority.native_inventory(owner, observed).is_err());
    }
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

#[cfg(test)]
mod pool_tests {
    use mtx_core::risk::accounting::TokenHolding;
    use mtx_kit::{chain::token, protocols::USDC_MINT};

    use super::*;

    #[test]
    fn live_pool_inventory_requires_fresh_unfrozen_associated_accounts() {
        let wallet = Pubkey::default();
        let authority = Authority::open(super::super::tests::config()).unwrap();
        let mut ledger = authority.lock().unwrap();
        assert!(ledger.pool_inventory(wallet, 1).is_err());
        let mut snapshot = InventorySnapshot {
            owner: wallet.to_string(),
            slot: 1,
            native_lamports: 100,
            tokens: [super::super::super::roundtrip::WRAPPED_SOL_MINT, USDC_MINT]
                .map(|mint| TokenHolding {
                    account: token::ata(&wallet, &mint).to_string(),
                    mint: mint.to_string(),
                    atoms: 100,
                    frozen: false,
                    native_backing_and_rent_lamports: 0,
                })
                .to_vec(),
        };
        ledger.record_inventory(wallet, Ok(snapshot.clone()));
        let observed = ledger.inventory_status[&wallet.to_string()].observed_ms;
        assert_eq!(ledger.pool_inventory(wallet, observed).unwrap(), [100, 100]);
        assert!(ledger.pool_inventory(wallet, observed - 1).is_err());
        assert!(ledger.pool_inventory(wallet, observed + 15_001).is_err());
        snapshot.slot += 1;
        snapshot.tokens[1].frozen = true;
        ledger.record_inventory(wallet, Ok(snapshot));
        assert!(ledger.pool_inventory(wallet, observed + 1).is_err());
        ledger.record_inventory(wallet, Err("RPC unavailable".into()));
        assert!(ledger.pool_inventory(wallet, observed + 1).is_err());
    }
}

#[cfg(test)]
mod cycle_tests {
    use mtx_core::{
        inventory_cycle::{Policy, Side},
        risk::accounting::TokenHolding,
    };
    use mtx_kit::chain::TransactionPlan;
    use solana_transaction::{Hash, Instruction, versioned::VersionedTransaction};

    use super::*;

    #[test]
    fn staged_proof_binds_message_and_uses_fresh_shared_funding() {
        let wallet = Pubkey::new_from_array([1; 32]);
        let mint = Pubkey::new_from_array([3; 32]);
        let policy = Policy {
            wallet: wallet.to_bytes(),
            inventory_mint: [2; 32],
            settlement_mint: mint.to_bytes(),
            buy_input_units_max: 100,
            buy_reserved_units_max: 300,
            buy_attempts_max: 3,
            quote_age_ms_max: 1000,
        };
        let mut config = super::super::tests::config();
        config.wallets = [(wallet.to_string(), 10)].into();
        let authority = Authority::open(config).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger.register_inventory_cycle("first", policy).unwrap();
        ledger.record_inventory(
            wallet,
            Ok(InventorySnapshot {
                owner: wallet.to_string(),
                slot: 10,
                native_lamports: 100,
                tokens: vec![
                    TokenHolding {
                        account: Pubkey::new_from_array([8; 32]).to_string(),
                        mint: mint.to_string(),
                        atoms: 100,
                        frozen: false,
                        native_backing_and_rent_lamports: 0,
                    },
                    TokenHolding {
                        account: Pubkey::new_from_array([7; 32]).to_string(),
                        mint: Pubkey::new_from_array([2; 32]).to_string(),
                        atoms: 0,
                        frozen: false,
                        native_backing_and_rent_lamports: 0,
                    },
                ],
            }),
        );
        let now = ledger.inventory_status[&wallet.to_string()].observed_ms;
        let instruction = Instruction {
            program_id: Pubkey::new_from_array([9; 32]),
            accounts: vec![],
            data: vec![1],
        };
        let plan = TransactionPlan {
            inclusion: None,
            submission_context: None,
            labels: vec![],
            instructions: vec![instruction; 2],
            compute_unit_limit: 100_000,
            compute_unit_price: None,
            lookup_tables: vec![],
        };
        let transaction = VersionedTransaction {
            signatures: vec![],
            message: plan.versioned_message(&wallet, Hash::new_unique()).unwrap(),
        };
        ledger
            .stage_inventory_plan(
                wallet,
                "first",
                super::super::InventoryPlan {
                    plan: plan.clone(),
                    side: Side::Buy,
                    input_units_max: 100,
                    output_units_min: 3,
                    quoted_ms: now,
                },
            )
            .unwrap();
        let admission = ledger
            .inventory_admission(wallet, "first", &transaction, [4; 32], 100, now)
            .unwrap();
        assert_eq!(admission.available_input_units, 100);
        assert_eq!(admission.intent.input_units, 100);
        assert!(
            ledger
                .inventory_admission(wallet, "second", &transaction, [4; 32], 100, now)
                .is_err()
        );
        let changed = TransactionPlan {
            submission_context: None,
            compute_unit_price: Some(99),
            ..plan
        };
        let forged = VersionedTransaction {
            signatures: vec![],
            message: changed
                .versioned_message(&wallet, *transaction.message.recent_blockhash())
                .unwrap(),
        };
        assert!(
            ledger
                .inventory_admission(wallet, "first", &forged, [4; 32], 100, now)
                .is_err()
        );
        assert!(
            ledger
                .inventory_admission(wallet, "first", &transaction, [4; 32], 100, now + 15_001)
                .is_err()
        );
        // Deposits are not silently adopted into the strategy's cost basis.
        let mut deposited = ledger.state.inventory[&wallet.to_string()].clone();
        deposited.slot += 1;
        deposited.tokens[1].atoms = 1;
        ledger.record_inventory(wallet, Ok(deposited));
        let now = ledger.inventory_status[&wallet.to_string()].observed_ms;
        assert!(
            ledger
                .inventory_admission(wallet, "first", &transaction, [4; 32], 100, now)
                .err()
                .unwrap()
                .contains("explicit reconciliation")
        );
        ledger.record_inventory(wallet, Err("unavailable".into()));
        assert!(
            ledger
                .inventory_admission(wallet, "first", &transaction, [4; 32], 100, now)
                .is_err()
        );
    }
}

/// The token a round trip starts and ends in: its pair's settlement mint,
/// or USDC for the first profile.
fn settlement_mint(policy: &mtx_core::roundtrip::Policy) -> Result<Pubkey, String> {
    match &policy.settlement_mint {
        Some(mint) => mint
            .parse()
            .map_err(|_| "round trip settlement mint is not an address".into()),
        None => Ok(mtx_kit::protocols::USDC_MINT),
    }
}
