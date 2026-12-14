//! Inventory and fee reservations share the same write-ahead event and wallet lease.
use mtx_core::{
    inventory_cycle::{Intent, OpeningPosition, Policy, State as CycleState},
    risk::accounting::Settlement,
};
use serde::{Deserialize, Serialize};
use solana_pubkey::Pubkey;
use solana_transaction::Signature;

use super::{Authority, Event, State, TransactionIdentity};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cycle {
    strategy: String,
    policy: Policy,
    checkpoint: Vec<u8>,
    pending_signature: Option<String>,
    #[serde(default)]
    registered_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Admission {
    pub wallet: [u8; 32],
    pub intent: Intent,
    pub available_input_units: u64,
    pub now_ms: u64,
}

impl Cycle {
    fn state(&self) -> Result<CycleState, String> {
        CycleState::restore(&self.checkpoint, &self.policy).map_err(|error| error.to_string())
    }
}

impl Authority {
    /// Register before exposing a sender. Ownership and limits cannot change on restart.
    /// This API does not authorize routes or adopt preexisting inventory.
    pub fn register_inventory_cycle(
        &mut self,
        strategy: &str,
        policy: Policy,
    ) -> Result<(), String> {
        self.register_inventory_position(strategy, policy, None)
    }

    /// Only explicit, evidenced opening balances may become managed inventory.
    /// Register once, then reject changes to quantity, basis or provenance.
    pub fn register_inventory_position(
        &mut self,
        strategy: &str,
        policy: Policy,
        opening: Option<OpeningPosition>,
    ) -> Result<(), String> {
        let wallet = Pubkey::new_from_array(policy.wallet);
        self.check_scope(strategy, wallet)?;
        if self.serial_wallets.contains_key(&wallet) {
            return Err("inventory wallet already belongs to a round trip".into());
        }
        if let Some(previous) = self.state.cycles.get(&wallet.to_string()) {
            return if previous.strategy == strategy
                && previous.policy == policy
                && previous.state()?.opening() == opening
            {
                Ok(())
            } else {
                Err("inventory wallet ownership or limits changed".into())
            };
        }
        if let Some(position) = opening {
            position.validate().map_err(|error| error.to_string())?;
            let now = super::super::roundtrip::now_ms()?;
            let units =
                self.inventory_balance(wallet, Pubkey::new_from_array(policy.inventory_mint), now)?;
            let status = self
                .inventory_status
                .get(&wallet.to_string())
                .ok_or("opening inventory unavailable")?;
            if units != position.inventory_units || status.slot < position.finalized_slot {
                return Err("opening position differs from finalized custody inventory".into());
            }
        }
        let registered_ms = super::super::roundtrip::now_ms()?;
        let mut next = self.state.clone();
        next.register_cycle(strategy.to_owned(), policy.clone(), opening, registered_ms)?;
        self.persist(Event::RegisterCycle {
            strategy: strategy.to_owned(),
            policy,
            opening,
            registered_ms,
        })
    }

    pub(super) fn inventory_cycle_status(
        &self,
    ) -> Result<std::collections::BTreeMap<String, mtx_core::inventory_cycle::Status>, String> {
        self.state
            .cycles
            .values()
            .map(|cycle| Ok((cycle.strategy.clone(), cycle.state()?.status())))
            .collect()
    }

    pub(super) fn inventory_registration_times(&self) -> std::collections::BTreeMap<String, u64> {
        self.state
            .cycles
            .values()
            .map(|cycle| (cycle.strategy.clone(), cycle.registered_ms))
            .collect()
    }

    pub fn inventory_registered_ms(&self, wallet: Pubkey) -> Result<u64, String> {
        self.state
            .cycles
            .get(&wallet.to_string())
            .map(|cycle| cycle.registered_ms)
            .ok_or_else(|| "unregistered inventory wallet".into())
    }

    pub fn inventory_cycle(&self, wallet: Pubkey) -> Result<CycleState, String> {
        self.state
            .cycles
            .get(&wallet.to_string())
            .ok_or("unregistered inventory wallet")?
            .state()
    }

    /// Host-only admission after verifying the signed transaction and its route.
    /// The caller supplies fresh coherent token inventory; ordinary sends cannot use this wallet.
    pub(super) fn reserve_cycle(
        &mut self,
        strategy: &str,
        signature: Signature,
        identity: TransactionIdentity,
        admission: Admission,
        fee: u64,
        balance_lamports: u64,
    ) -> Result<(), String> {
        let wallet = Pubkey::new_from_array(admission.wallet).to_string();
        if matches!(identity.purpose, super::exits::Purpose::HostExit)
            && admission.intent.side != mtx_core::inventory_cycle::Side::Sell
        {
            return Err("exit reserve cannot fund inventory buys".into());
        }
        if identity.digest != admission.intent.transaction_digest || identity.blockhash.is_none() {
            return Err("inventory transaction identity missing or mismatched".into());
        }
        // Validate only this bounded cycle and the three fee scopes, not a copy
        // of the entire portfolio on the submission path.
        self.state.preflight(
            strategy,
            &Pubkey::new_from_array(admission.wallet),
            signature,
            fee,
            balance_lamports,
            identity.purpose,
        )?;
        self.state.reserved_cycle(
            &wallet,
            strategy,
            &signature.to_string(),
            identity.digest,
            Some(&admission),
        )?;
        let event = Event::Reserve {
            atomic: None,
            at_ms: super::super::roundtrip::now_ms()?,
            roundtrip: None,
            inventory: Some(Box::new(admission)),
            strategy: strategy.into(),
            wallet,
            signature: signature.to_string(),
            digest: identity.digest,
            blockhash: identity.blockhash,
            last_valid_block_height: identity.last_valid_block_height,
            purpose: identity.purpose,
            role: identity.role,
            fee,
            balance_lamports,
            tip_lamports: 0,
            legs: identity.legs,
        };
        self.persist(event)
    }
}

impl State {
    pub(super) fn register_cycle(
        &mut self,
        strategy: String,
        policy: Policy,
        opening: Option<OpeningPosition>,
        registered_ms: u64,
    ) -> Result<(), String> {
        if opening.is_some() && registered_ms == 0 {
            return Err("opening registration time missing".into());
        }
        let state = match opening {
            Some(position) => CycleState::adopted(policy.clone(), position),
            None => CycleState::new(policy.clone()),
        }
        .map_err(|error| error.to_string())?;
        let wallet = Pubkey::new_from_array(policy.wallet).to_string();
        if !self.wallets.contains_key(&wallet)
            || !self.strategies.contains_key(&strategy)
            || self.cycles.len() >= super::SCOPES_MAX
            || self.cycles.contains_key(&wallet)
            || self.cycles.values().any(|cycle| cycle.strategy == strategy)
            || self.roundtrip_runs.contains_key(&wallet)
            || self
                .records
                .values()
                .any(|record| record.wallet == wallet && record.fee_paid_lamports.is_none())
        {
            return Err("inventory cycle scope is unavailable".into());
        }
        let checkpoint = state.checkpoint().map_err(|error| error.to_string())?;
        self.cycles.insert(
            wallet,
            Cycle {
                strategy,
                policy,
                checkpoint,
                pending_signature: None,
                registered_ms,
            },
        );
        assert!(self.cycles.len() <= super::SCOPES_MAX);
        Ok(())
    }

    pub(super) fn reserved_cycle(
        &self,
        wallet: &str,
        strategy: &str,
        signature: &str,
        digest: [u8; 32],
        admission: Option<&Admission>,
    ) -> Result<Option<Cycle>, String> {
        let Some(cycle) = self.cycles.get(wallet) else {
            return if admission.is_none() {
                Ok(None)
            } else {
                Err("unregistered inventory admission".into())
            };
        };
        let admission = admission.ok_or("inventory wallet requires inventory admission")?;
        if Pubkey::new_from_array(admission.wallet).to_string() != wallet
            || cycle.strategy != strategy
            || admission.intent.transaction_digest != digest
            || cycle.pending_signature.is_some()
            || self
                .records
                .values()
                .any(|record| record.wallet == wallet && record.fee_paid_lamports.is_none())
        {
            return Err("inventory wallet is reserved or identity differs".into());
        }
        let state = cycle
            .state()?
            .reserved(
                admission.intent,
                admission.available_input_units,
                admission.now_ms,
            )
            .map_err(|error| error.to_string())?;
        let mut next = cycle.clone();
        next.checkpoint = state.checkpoint().map_err(|error| error.to_string())?;
        next.pending_signature = Some(signature.into());
        assert!(state.pending().is_some());
        Ok(Some(next))
    }

    pub(super) fn settled_cycle(
        &self,
        signature: &str,
        receipt: &Settlement,
    ) -> Result<Option<Cycle>, String> {
        let record = self
            .records
            .get(signature)
            .ok_or("unreserved inventory receipt")?;
        let Some(cycle) = self.cycles.get(&record.wallet) else {
            return Ok(None);
        };
        if cycle.pending_signature.as_deref() != Some(signature)
            || cycle.strategy != record.strategy
        {
            return Err("inventory receipt signature does not own wallet lease".into());
        }
        let state = cycle.state()?;
        let intent = state.pending().ok_or("inventory intent missing")?;
        let receipt = super::inventory_cycle::receipt::convert(
            &cycle.policy,
            intent,
            record.digest,
            receipt,
        )?;
        let settled = state.settled(receipt).map_err(|error| error.to_string())?;
        let mut next = cycle.clone();
        next.checkpoint = settled.checkpoint().map_err(|error| error.to_string())?;
        next.pending_signature = None;
        assert!(settled.pending().is_none());
        Ok(Some(next))
    }

    pub(super) fn validate_cycles(&self) -> Result<(), String> {
        if self.cycles.len() > super::SCOPES_MAX {
            return Err("inventory cycle bound exceeded".into());
        }
        let mut strategies = std::collections::BTreeSet::new();
        for (wallet, cycle) in &self.cycles {
            let state = cycle.state()?;
            if state.opening().is_some() && cycle.registered_ms == 0 {
                return Err("opening registration time missing".into());
            }
            if Pubkey::new_from_array(cycle.policy.wallet).to_string() != *wallet
                || !self.wallets.contains_key(wallet)
                || !self.strategies.contains_key(&cycle.strategy)
                || !strategies.insert(&cycle.strategy)
                || self.roundtrip_runs.contains_key(wallet)
            {
                return Err("invalid inventory ownership".into());
            }
            let pending_count = self
                .records
                .iter()
                .filter(|(_, record)| {
                    record.wallet == *wallet && record.fee_paid_lamports.is_none()
                })
                .count();
            if pending_count != usize::from(cycle.pending_signature.is_some()) {
                return Err("inventory wallet lease count mismatch".into());
            }
            match (state.pending(), &cycle.pending_signature) {
                (None, None) => {}
                (Some(intent), Some(signature)) => {
                    let record = self
                        .records
                        .get(signature)
                        .ok_or("inventory signature missing")?;
                    if record.wallet != *wallet
                        || record.strategy != cycle.strategy
                        || record.digest != intent.transaction_digest
                        || record.fee_paid_lamports.is_some()
                        || record.blockhash.is_none()
                    {
                        return Err("inventory pending identity mismatch".into());
                    }
                }
                _ => return Err("inventory pending state mismatch".into()),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use mtx_core::inventory_cycle::Side;
    use solana_transaction::Hash;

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
    fn admission() -> Admission {
        Admission {
            wallet: policy().wallet,
            available_input_units: 100,
            now_ms: 1000,
            intent: Intent {
                sequence: 1,
                transaction_digest: [4; 32],
                side: Side::Buy,
                input_units: 100,
                input_mode: mtx_core::inventory_cycle::InputMode::Exact,
                output_units_min: 3,
                quoted_ms: 1000,
                last_valid_block_height: 10,
            },
        }
    }
    fn identity() -> TransactionIdentity {
        TransactionIdentity {
            legs: vec![],
            digest: [4; 32],
            blockhash: Some(Hash::new_from_array([5; 32])),
            purpose: super::super::exits::Purpose::Orders,
            role: mtx_core::execution::Role::Trade,
            last_valid_block_height: None,
        }
    }
    fn configured() -> super::super::Config {
        let mut config = super::super::tests::config();
        config.wallets = [(Pubkey::new_from_array(policy().wallet).to_string(), 10)].into();
        config
    }
    #[test]
    fn adoption_requires_matching_finalized_custody_and_is_immutable_after_restart() {
        use mtx_core::{
            inventory_cycle::BasisKind,
            risk::accounting::{InventorySnapshot, TokenHolding},
        };
        let config = configured();
        let wallet = Pubkey::new_from_array(policy().wallet);
        let opening = OpeningPosition {
            inventory_units: 9,
            basis_settlement_units: 900,
            basis_kind: BasisKind::AdoptionValue,
            evidence_digest: [8; 32],
            finalized_slot: 10,
        };
        let authority = Authority::open(config.clone()).unwrap();
        {
            let mut ledger = authority.lock().unwrap();
            assert!(
                ledger
                    .register_inventory_position("first", policy(), Some(opening))
                    .is_err()
            );
            let snapshot = |slot, units| InventorySnapshot {
                owner: wallet.to_string(),
                slot,
                native_lamports: 100,
                tokens: vec![TokenHolding {
                    account: Pubkey::new_from_array([7; 32]).to_string(),
                    mint: Pubkey::new_from_array(policy().inventory_mint).to_string(),
                    atoms: units,
                    frozen: false,
                    native_backing_and_rent_lamports: 0,
                }],
            };
            ledger.record_inventory(wallet, Ok(snapshot(9, 9)));
            assert!(
                ledger
                    .register_inventory_position("first", policy(), Some(opening))
                    .is_err()
            );
            ledger.record_inventory(wallet, Ok(snapshot(10, 8)));
            assert!(
                ledger
                    .register_inventory_position("first", policy(), Some(opening))
                    .is_err()
            );
            ledger.record_inventory(wallet, Ok(snapshot(11, 9)));
            ledger
                .register_inventory_position("first", policy(), Some(opening))
                .unwrap();
            assert_eq!(ledger.inventory_cycle(wallet).unwrap().buy_attempts(), 0);
            assert_eq!(
                ledger.inventory_cycle_status().unwrap()["first"].opening,
                Some(opening)
            );
        }
        drop(authority);
        let reopened = Authority::open(config).unwrap();
        let mut ledger = reopened.lock().unwrap();
        ledger
            .register_inventory_position("first", policy(), Some(opening))
            .unwrap();
        assert!(
            ledger
                .register_inventory_position("first", policy(), None)
                .is_err()
        );
        assert!(
            ledger
                .register_inventory_position(
                    "first",
                    policy(),
                    Some(OpeningPosition {
                        basis_kind: BasisKind::AcquisitionCost,
                        ..opening
                    })
                )
                .is_err()
        );
        assert_eq!(ledger.inventory_cycle(wallet).unwrap().inventory_units(), 9);
        assert_eq!(ledger.state.portfolio.reserved().unwrap(), 0);
        assert!(ledger.inventory_registered_ms(wallet).unwrap() > 0);
        ledger.state.validate_cycles().unwrap();
        ledger
            .state
            .cycles
            .get_mut(&wallet.to_string())
            .unwrap()
            .registered_ms = 0;
        assert!(ledger.state.validate_cycles().is_err());
    }

    struct LocalOnlyReads;

    #[async_trait::async_trait]
    impl crate::host::Reads for LocalOnlyReads {
        async fn rpc(
            &mut self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            assert_eq!(method, "getSlot");
            assert_eq!(params, serde_json::json!([]));
            Ok(serde_json::json!(42))
        }
    }

    #[tokio::test]
    async fn guest_position_is_scoped_local_and_preserves_unknown_funding() {
        use crate::host::Reads;
        let authority = Authority::open(configured()).unwrap();
        let wallet = Pubkey::new_from_array(policy().wallet);
        let mut reads = super::super::super::inventory_route::PositionReads {
            inner: Box::new(LocalOnlyReads),
            strategy: "first".into(),
            context_path: None,
            risk: authority.clone(),
            wallet,
        };
        assert!(
            reads
                .rpc("mtxInventoryPosition", serde_json::json!([]))
                .await
                .is_err()
        );
        authority
            .lock()
            .unwrap()
            .register_inventory_cycle("first", policy())
            .unwrap();
        assert!(
            reads
                .rpc(
                    "mtxInventoryPosition",
                    serde_json::json!([wallet.to_string()])
                )
                .await
                .is_err()
        );
        let view = reads
            .rpc("mtxInventoryPosition", serde_json::json!([]))
            .await
            .unwrap();
        assert_eq!(
            view["position"]["policy"]["wallet"],
            serde_json::json!(policy().wallet)
        );
        assert_eq!(view["position"]["inventory_units"], 0);
        assert!(view["available_settlement_units"].is_null());
        assert!(view["funding_error"].is_string());
        assert!(view["registered_ms"].as_u64().unwrap() > 0);
        assert_eq!(
            reads.rpc("getSlot", serde_json::json!([])).await.unwrap(),
            42
        );
    }

    #[test]
    fn fee_failure_and_wrong_identity_consume_neither_reservation() {
        let authority = Authority::open(configured()).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger.register_inventory_cycle("first", policy()).unwrap();
        let wallet = Pubkey::new_from_array(policy().wallet);
        let signature = Signature::from([8; 64]);
        let sequence = ledger.state.sequence;
        for (request, fee) in [
            (admission(), 11),
            (
                Admission {
                    available_input_units: 99,
                    ..admission()
                },
                1,
            ),
            (
                Admission {
                    wallet: [9; 32],
                    ..admission()
                },
                1,
            ),
        ] {
            assert!(
                ledger
                    .reserve_cycle("first", signature, identity(), request, fee, 100)
                    .is_err()
            );
            assert_eq!(ledger.state.sequence, sequence);
            assert_eq!(ledger.inventory_cycle(wallet).unwrap().buy_attempts(), 0);
            assert_eq!(ledger.state.portfolio.reserved().unwrap(), 0);
        }
        assert!(
            ledger
                .reserve("first", &wallet, signature, [4; 32], 1, 100)
                .is_err()
        );
        assert_eq!(ledger.state.sequence, sequence);
    }
    #[test]
    fn restart_preserves_exact_signature_and_excludes_other_senders() {
        let config = configured();
        let wallet = Pubkey::new_from_array(policy().wallet);
        let signature = Signature::from([8; 64]);
        let authority = Authority::open(config.clone()).unwrap();
        {
            let mut ledger = authority.lock().unwrap();
            ledger.register_inventory_cycle("first", policy()).unwrap();
            ledger
                .reserve_cycle("first", signature, identity(), admission(), 2, 100)
                .unwrap();
        }
        drop(authority);
        let authority = Authority::open(config).unwrap();
        let mut ledger = authority.lock().unwrap();
        assert_eq!(ledger.pending(), vec![signature]);
        assert_eq!(
            ledger.inventory_cycle(wallet).unwrap().pending(),
            Some(admission().intent)
        );
        assert_eq!(ledger.state.portfolio.reserved().unwrap(), 2);
        assert!(
            ledger
                .reserve_cycle(
                    "first",
                    Signature::from([9; 64]),
                    identity(),
                    admission(),
                    1,
                    100
                )
                .is_err()
        );
        assert!(
            ledger
                .reserve("second", &wallet, Signature::from([9; 64]), [9; 32], 1, 100)
                .is_err()
        );
        assert!(ledger.register_inventory_cycle("second", policy()).is_err());
        ledger.register_inventory_cycle("first", policy()).unwrap();
        ledger.state.validate(&ledger.state.config).unwrap();
    }
    #[test]
    fn finalized_failure_settles_both_and_is_idempotent() {
        let config = configured();
        let wallet = Pubkey::new_from_array(policy().wallet);
        let signature = Signature::from([8; 64]);
        let authority = Authority::open(config.clone()).unwrap();
        {
            let mut ledger = authority.lock().unwrap();
            ledger.register_inventory_cycle("first", policy()).unwrap();
            ledger
                .reserve_cycle("first", signature, identity(), admission(), 2, 100)
                .unwrap();
            let receipt = Settlement {
                slot: 100,
                network_fee_lamports: 1,
                succeeded: false,
                changes: vec![mtx_core::risk::accounting::BalanceChange {
                    account: wallet.to_string(),
                    asset: mtx_core::risk::accounting::Asset::Native,
                    before: 100,
                    after: 99,
                }],
            };
            ledger.settle(signature, receipt.clone()).unwrap();
            ledger.settle(signature, receipt).unwrap();
            assert!(ledger.inventory_cycle(wallet).unwrap().pending().is_none());
            assert_eq!(ledger.inventory_cycle(wallet).unwrap().buy_attempts(), 1);
            assert_eq!(ledger.state.portfolio.budget().committed, 1);
            assert_eq!(ledger.state.portfolio.reserved().unwrap(), 0);
        }
        drop(authority);
        let authority = Authority::open(config).unwrap();
        let ledger = authority.lock().unwrap();
        assert!(ledger.inventory_cycle(wallet).unwrap().pending().is_none());
        assert_eq!(
            ledger.inventory_cycle(wallet).unwrap().buy_reserved_units(),
            100
        );
    }
    #[test]
    fn fills_settle_cost_basis_and_residuals_keep_the_lease() {
        use mtx_core::risk::accounting::{Asset, BalanceChange};
        for residual in [false, true] {
            let authority = Authority::open(configured()).unwrap();
            let mut ledger = authority.lock().unwrap();
            let wallet = Pubkey::new_from_array(policy().wallet);
            let signature = Signature::from([8; 64]);
            ledger.register_inventory_cycle("first", policy()).unwrap();
            ledger
                .reserve_cycle("first", signature, identity(), admission(), 2, 100)
                .unwrap();
            let mut receipt = Settlement {
                slot: 100,
                network_fee_lamports: 1,
                succeeded: true,
                changes: vec![
                    BalanceChange {
                        account: wallet.to_string(),
                        asset: Asset::Native,
                        before: 100,
                        after: 99,
                    },
                    BalanceChange {
                        account: "inventory".into(),
                        asset: Asset::Token {
                            mint: Pubkey::new_from_array(policy().inventory_mint).to_string(),
                        },
                        before: 0,
                        after: 3,
                    },
                    BalanceChange {
                        account: "settlement".into(),
                        asset: Asset::Token {
                            mint: Pubkey::new_from_array(policy().settlement_mint).to_string(),
                        },
                        before: 100,
                        after: 0,
                    },
                ],
            };
            if residual {
                receipt.changes.push(BalanceChange {
                    account: "bridge".into(),
                    asset: Asset::Token {
                        mint: Pubkey::new_from_array([9; 32]).to_string(),
                    },
                    before: 0,
                    after: 1,
                });
                assert!(ledger.settle(signature, receipt).is_err());
                assert!(ledger.inventory_cycle(wallet).unwrap().pending().is_some());
                assert_eq!(ledger.state.portfolio.reserved().unwrap(), 2);
                assert!(ledger.state.portfolio.is_held());
            } else {
                ledger.settle(signature, receipt).unwrap();
                let state = ledger.inventory_cycle(wallet).unwrap();
                assert_eq!(state.inventory_units(), 3);
                assert_eq!(state.cost_basis_settlement_units(), 100);
                assert_eq!(ledger.state.portfolio.budget().committed, 1);
                ledger.state.validate(&ledger.state.config).unwrap();
            }
        }
    }
    #[test]
    fn storage_failure_cannot_publish_half_an_admission() {
        let config = configured();
        let wallet = Pubkey::new_from_array(policy().wallet);
        let authority = Authority::open(config.clone()).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger.register_inventory_cycle("first", policy()).unwrap();
        let wal = config.state.with_extension("wal");
        let backup = config.state.with_extension("backup");
        std::fs::rename(&wal, &backup).unwrap();
        std::fs::create_dir(&wal).unwrap();
        assert!(
            ledger
                .reserve_cycle(
                    "first",
                    Signature::from([8; 64]),
                    identity(),
                    admission(),
                    1,
                    100
                )
                .is_err()
        );
        assert!(ledger.store.is_failed());
        assert!(ledger.inventory_cycle(wallet).unwrap().pending().is_none());
        assert_eq!(ledger.state.portfolio.reserved().unwrap(), 0);
        std::fs::remove_dir(&wal).unwrap();
        std::fs::rename(&backup, &wal).unwrap();
        assert!(
            ledger
                .reserve_cycle(
                    "first",
                    Signature::from([8; 64]),
                    identity(),
                    admission(),
                    1,
                    100
                )
                .is_err()
        );
        drop(ledger);
        drop(authority);
        let reopened = Authority::open(config).unwrap();
        let ledger = reopened.lock().unwrap();
        assert!(ledger.inventory_cycle(wallet).unwrap().pending().is_none());
        assert_eq!(ledger.state.portfolio.reserved().unwrap(), 0);
    }
}
