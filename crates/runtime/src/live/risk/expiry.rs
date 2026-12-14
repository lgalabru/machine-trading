//! Explicit recovery of proven nonlanding, without inventing an accounting receipt.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use mtx_kit::chain::expiry::{Proof, Reader};
use solana_transaction::{Hash, Signature};

use super::{Authority, Event, Record, State};

/// A 512-block scan at five requests per second leaves time for bounded RPC latency.
const RECOVERY_TIMEOUT_SECONDS: u64 = 180;

impl Authority {
    /// Network evidence is collected without holding the authority mutex. The
    /// exact sequence is checked again before the durable mutation.
    pub async fn reconcile_expired(
        authority: &Arc<Mutex<Self>>,
        reader: &dyn Reader,
        signature: Signature,
        end_slot: u64,
        expected_sequence: u64,
    ) -> Result<(), String> {
        let blockhash = authority
            .lock()
            .expect("risk authority poisoned")
            .expiry_candidate(signature, expected_sequence)?;
        let proof = tokio::time::timeout(
            Duration::from_secs(RECOVERY_TIMEOUT_SECONDS),
            mtx_kit::chain::expiry::prove(reader, signature, blockhash, end_slot),
        )
        .await
        .map_err(|_| "expiry evidence deadline exceeded")??;
        let mut authority = authority.lock().expect("risk authority poisoned");
        let current = authority.expiry_candidate(signature, expected_sequence)?;
        assert_eq!(
            current, blockhash,
            "unchanged sequence preserves transaction identity"
        );
        authority.persist(Event::Expired {
            proof,
            at_ms: super::super::roundtrip::now_ms()?,
        })
    }

    /// The recent blockhash an unresolved order reservation was signed
    /// against, for the runtime's own expiry watch: no hold needed, because
    /// only a complete finalized proof ([`Authority::expire_proven`]) releases it.
    pub(super) fn unresolved_blockhash(&self, signature: &Signature) -> Option<Hash> {
        self.state.expiry_candidate(&signature.to_string()).ok()
    }

    /// The last block height that can include an unresolved reservation's
    /// transaction, when it was recorded (`mtx_core::blockhash`).
    pub(super) fn unresolved_last_valid(&self, signature: &Signature) -> Option<u64> {
        self.state
            .records
            .get(&signature.to_string())
            .and_then(|record| record.last_valid_block_height)
    }

    /// Release a reservation the runtime proved can no longer land. The proof
    /// is the same complete finalized-ancestry scan an operator's recovery
    /// uses, so the authority needn't be held: nothing else can be concluded
    /// about a transaction whose blockhash expired with it absent.
    pub(super) fn expire_proven(&mut self, proof: Proof) -> Result<(), String> {
        let blockhash = self.state.expiry_candidate(&proof.signature.to_string())?;
        if blockhash != proof.recent_blockhash {
            return Err("expiry evidence blockhash mismatch".into());
        }
        self.persist(Event::Expired {
            proof,
            at_ms: super::super::roundtrip::now_ms()?,
        })
    }

    fn expiry_candidate(&self, signature: Signature, sequence: u64) -> Result<Hash, String> {
        if sequence != self.state.sequence || !self.state.portfolio.is_held() {
            return Err("expiry recovery requires held authority and exact sequence".into());
        }
        self.state.expiry_candidate(&signature.to_string())
    }
}
impl State {
    fn expiry_candidate(&self, signature: &str) -> Result<Hash, String> {
        let record = self
            .records
            .get(signature)
            .ok_or("unknown expiry reservation")?;
        if record.fee_paid_lamports.is_some()
            || record.settlement_digest.is_some()
            || self.cycles.contains_key(&record.wallet)
            || !matches!(record.purpose, super::exits::Purpose::Orders)
        {
            return Err("expiry recovery requires an unresolved ordinary order reservation".into());
        }
        record
            .blockhash
            .ok_or_else(|| "reservation lacks recent blockhash evidence".into())
    }
    pub(super) fn apply_expiry(&mut self, proof: Proof) -> Result<(), String> {
        // An operator's recovery is held at the command ([`Authority::reconcile_expired`]);
        // the runtime's own watch isn't. Either way the proof is complete.
        proof.validate()?;
        let signature = proof.signature.to_string();
        if self.expiry_candidate(&signature)? != proof.recent_blockhash {
            return Err("expiry evidence blockhash mismatch".into());
        }
        let receipts = self.accounting.clone();
        self.apply_receipt(&signature, 0)?;
        self.records
            .get_mut(&signature)
            .expect("validated expiry reservation")
            .expiry_proof = Some(proof);
        // Nonlanding releases a reservation; it is not a successful transaction.
        assert_eq!(self.accounting, receipts);
        Ok(())
    }
    pub(super) fn validate_expiry(&self, signature: &str, record: &Record) -> Result<(), String> {
        if let Some(proof) = &record.expiry_proof {
            proof.validate()?;
            if proof.signature.to_string() != signature
                || Some(proof.recent_blockhash) != record.blockhash
                || record.fee_paid_lamports != Some(0)
                || record.settlement_digest.is_some()
            {
                return Err("expiry evidence disagrees with reservation".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{TransactionIdentity, tests::config},
        *,
    };
    fn proof(signature: Signature, blockhash: Hash) -> Proof {
        Proof {
            signature,
            recent_blockhash: blockhash,
            origin_slot: 100,
            origin_height: 80,
            end_slot: 450,
            end_height: 380,
            end_blockhash: Hash::new_from_array([9; 32]),
            blocks_checked: 301,
        }
    }
    #[test]
    fn expiry_is_durable_preserves_accounting_and_rejects_duplicate_mutation() {
        let config = config();
        let authority = Authority::open(config.clone()).unwrap();
        let signature = Signature::default();
        let blockhash = Hash::new_from_array([3; 32]);
        {
            let mut authority = authority.lock().unwrap();
            authority
                .reserve(
                    "first",
                    &solana_pubkey::Pubkey::default(),
                    signature,
                    TransactionIdentity {
                        legs: vec![],
                        digest: [4; 32],
                        blockhash: Some(blockhash),
                        purpose: super::super::exits::Purpose::Orders,
                        role: mtx_core::execution::Role::Trade,
                        last_valid_block_height: None,
                    },
                    7,
                    100,
                )
                .unwrap();
            assert!(
                authority
                    .expiry_candidate(signature, authority.state.sequence)
                    .is_err()
            );
            authority.hold(true).unwrap();
            assert!(
                authority
                    .expiry_candidate(signature, authority.state.sequence - 1)
                    .is_err()
            );
            let evidence = proof(signature, blockhash);
            assert!(
                authority
                    .state
                    .clone()
                    .apply_expiry(proof(signature, Hash::default()))
                    .is_err()
            );
            authority
                .persist(Event::Expired {
                    proof: evidence.clone(),
                    at_ms: 123,
                })
                .unwrap();
            assert_eq!(authority.state.portfolio.pending_count(), 0);
            assert_eq!(authority.state.portfolio.budget().committed, 0);
            assert!(
                authority
                    .expiry_candidate(signature, authority.state.sequence)
                    .is_err()
            );
            assert_eq!(
                authority
                    .state
                    .accounting
                    .summary()
                    .totals
                    .network_fee_lamports,
                0
            );
            authority.checkpoint().unwrap();
        }
        drop(authority);
        let authority = Authority::open(config).unwrap();
        let authority = authority.lock().unwrap();
        assert_eq!(authority.state.portfolio.pending_count(), 0);
        assert!(
            authority.state.records[&signature.to_string()]
                .expiry_proof
                .is_some()
        );
        authority.state.validate(&authority.state.config).unwrap();
    }
    #[derive(Clone, Copy)]
    enum Change {
        None,
        Sequence,
        Storage,
    }
    struct ChangingReader {
        authority: Arc<Mutex<Authority>>,
        change: Change,
    }
    fn hash(height: u64) -> Hash {
        let mut bytes = [1; 32];
        bytes[..8].copy_from_slice(&height.to_le_bytes());
        Hash::new_from_array(bytes)
    }
    #[async_trait::async_trait]
    impl Reader for ChangingReader {
        async fn finalized_block(
            &self,
            slot: u64,
        ) -> Result<mtx_kit::chain::expiry::Block, String> {
            if slot == 400 {
                let mut authority = self.authority.lock().unwrap();
                match self.change {
                    Change::Storage => {
                        std::fs::remove_file(authority.state.config.state.with_extension("wal"))
                            .unwrap()
                    }
                    Change::Sequence => authority.hold(true).unwrap(),
                    Change::None => {}
                }
            }
            Ok(mtx_kit::chain::expiry::Block {
                blockhash: hash(slot),
                previous_blockhash: hash(slot - 1),
                parent_slot: slot - 1,
                block_height: slot,
                signatures: vec![],
            })
        }
    }
    #[tokio::test]
    async fn concurrent_change_and_storage_failure_preserve_reservation() {
        for change in [Change::None, Change::Sequence, Change::Storage] {
            let authority = Authority::open(config()).unwrap();
            let signature = Signature::default();
            let sequence = {
                let mut ledger = authority.lock().unwrap();
                ledger
                    .reserve(
                        "first",
                        &solana_pubkey::Pubkey::default(),
                        signature,
                        TransactionIdentity {
                            legs: vec![],
                            digest: [4; 32],
                            blockhash: Some(hash(100)),
                            purpose: super::super::exits::Purpose::Orders,
                            role: mtx_core::execution::Role::Trade,
                            last_valid_block_height: None,
                        },
                        7,
                        100,
                    )
                    .unwrap();
                ledger.hold(true).unwrap();
                ledger.state.sequence
            };
            let reader = ChangingReader {
                authority: authority.clone(),
                change,
            };
            let result =
                Authority::reconcile_expired(&authority, &reader, signature, 400, sequence).await;
            let ledger = authority.lock().unwrap();
            let succeeded = matches!(change, Change::None);
            assert_eq!(result.is_ok(), succeeded);
            assert_eq!(
                ledger.state.portfolio.pending_count(),
                if succeeded { 0 } else { 1 }
            );
            assert_eq!(ledger.state.portfolio.budget().committed, 0);
            assert_eq!(
                ledger.status().unwrap().portfolio.reserved_lamports,
                if succeeded { 0 } else { 7 }
            );
            assert_eq!(
                ledger.state.records[&signature.to_string()]
                    .expiry_proof
                    .is_some(),
                succeeded
            );
        }
    }

    #[test]
    fn an_expired_tipped_send_releases_its_fee_and_tip() {
        let config = config();
        let authority = Authority::open(config).unwrap();
        let signature = Signature::from([8; 64]);
        let blockhash = Hash::new_from_array([3; 32]);
        let mut authority = authority.lock().unwrap();
        authority
            .reserve_tipped(
                "first",
                &solana_pubkey::Pubkey::default(),
                signature,
                TransactionIdentity {
                    legs: vec![],
                    digest: [4; 32],
                    blockhash: Some(blockhash),
                    purpose: super::super::exits::Purpose::Orders,
                    role: mtx_core::execution::Role::Trade,
                    last_valid_block_height: None,
                },
                2,
                5,
                100,
            )
            .unwrap();
        assert_eq!(authority.status().unwrap().portfolio.reserved_lamports, 7);
        authority.hold(true).unwrap();
        authority
            .persist(Event::Expired {
                proof: proof(signature, blockhash),
                at_ms: 1,
            })
            .unwrap();
        assert_eq!(authority.state.portfolio.pending_count(), 0);
        assert_eq!(
            authority.state.portfolio.budget().committed,
            0,
            "nothing landed, nothing paid"
        );
        assert_eq!(authority.status().unwrap().portfolio.reserved_lamports, 0);
    }

    #[test]
    fn one_overlapping_send_expires_while_another_lands() {
        use mtx_core::risk::accounting::{InventorySnapshot, TokenHolding};
        use mtx_kit::{
            protocols::USDC_MINT,
            token::{TOKEN_PROGRAM_ID, associated_token_address},
        };
        let wallet = solana_pubkey::Pubkey::default();
        let mut config = config();
        config.portfolio_fee_lamports = 100;
        config.wallets = [(wallet.to_string(), 100)].into();
        config.strategies = [("first".into(), 100)].into();
        config.wallet_pending_max = [(wallet.to_string(), 2)].into();
        let authority = Authority::open(config).unwrap();
        let mut authority = authority.lock().unwrap();
        authority
            .serialize_wallet(
                wallet,
                mtx_core::roundtrip::Policy {
                    lookup_tables: vec![],
                    submissions_max: 10,
                    duration_ms_max: Some(60_000),
                    input_atoms_max: 100,
                    cost_atoms_max: 2,
                    profit_atoms_min: 1,
                    quote_age_ms_max: 1000,
                    settlement_mint: None,
                    intermediate_mint: None,
                    blockhash: Default::default(),
                },
            )
            .unwrap();
        let tokens = [super::super::super::roundtrip::WRAPPED_SOL_MINT, USDC_MINT]
            .map(|mint| TokenHolding {
                account: associated_token_address(&wallet, &mint, &TOKEN_PROGRAM_ID).to_string(),
                mint: mint.to_string(),
                atoms: 500,
                frozen: false,
                native_backing_and_rent_lamports: 0,
            })
            .to_vec();
        authority.record_inventory(
            wallet,
            Ok(InventorySnapshot {
                owner: wallet.to_string(),
                slot: 10,
                native_lamports: 1_000,
                tokens,
            }),
        );
        let blockhash = Hash::new_from_array([9; 32]);
        let [lost, landed] = [Signature::from([1; 64]), Signature::from([2; 64])];
        for (signature, digest) in [(lost, 1), (landed, 2)] {
            authority
                .reserve(
                    "first",
                    &wallet,
                    signature,
                    TransactionIdentity {
                        legs: vec![],
                        digest: [digest; 32],
                        blockhash: Some(blockhash),
                        purpose: super::super::exits::Purpose::Orders,
                        role: mtx_core::execution::Role::Trade,
                        last_valid_block_height: None,
                    },
                    7,
                    1_000,
                )
                .unwrap();
        }
        assert_eq!(authority.state.portfolio.pending_count(), 2);
        authority.expire_proven(proof(lost, blockhash)).unwrap();
        assert_eq!(authority.state.portfolio.pending_count(), 1);
        authority.reconcile(landed, 5).unwrap();
        assert_eq!(authority.state.portfolio.pending_count(), 0);
        // Only the landed send paid; the lost one released its whole fee.
        assert_eq!(authority.state.portfolio.budget().committed, 5);
        assert_eq!(
            authority.state.records[&lost.to_string()].fee_paid_lamports,
            Some(0)
        );
        authority.state.validate(&authority.state.config).unwrap();
    }
}
