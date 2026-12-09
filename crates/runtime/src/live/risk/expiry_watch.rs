//! The runtime's own recovery of transactions that never land.
//!
//! A sent transaction that never lands has no receipt, so its reservation
//! would stay pending, and its wallet leased, until an operator proved it
//! expired. A revert-protected bundle that loses its auction is exactly that,
//! and it's the common case. This watch proves it instead, with the same
//! complete finalized-ancestry scan an operator's recovery uses
//! ([`mtx_kit::chain::expiry::prove`]):
//!
//! 1. At most every [`CHECK_EVERY`], ask the finalized bank whether a pending
//!    reservation's recent blockhash is still valid. While it is, the
//!    transaction may land: wait.
//! 2. Once it isn't, note the finalized slot. The blockhash is then at least
//!    150 blocks old, and at most `CHECK_EVERY` older than that.
//! 3. After [`PROOF_DELAY_SLOTS`] more finalized slots, scan from the newest
//!    finalized block back to the blockhash's block. A complete chain without
//!    the signature releases the reservation; the signature anywhere leaves it
//!    to the receipt path; anything else (an incomplete chain, a blockhash out
//!    of reach) is tried again [`PROOF_RETRY_SLOTS`] later, and after
//!    `PROOF_ATTEMPTS_MAX` tries left to an operator, logged once.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use mtx_kit::chain::{ChainClient, expiry::Reader};
use solana_transaction::{Hash, Signature};

// Tokio's clock, so a paused test clock paces the watch too.
use tokio::time::Instant;

use super::Authority;

/// How often a pending reservation's blockhash is checked: one cheap RPC
/// call each, and a few seconds is small against the 60 s a blockhash lives.
pub(super) const CHECK_EVERY: Duration = Duration::from_secs(2);
/// Finalized slots between seeing a blockhash expire and proving it: the
/// proof needs 300 blocks from the blockhash's own (`EXPIRY_AGE_MIN` in
/// `mtx_kit::chain::expiry`), and it was at least 150 old when seen. 200
/// slots cover the 150 blocks left even if a quarter of the slots are skipped,
/// and the scan, at most `150 + 200 +` one check's slots, stays under its
/// 512-block bound.
pub(super) const PROOF_DELAY_SLOTS: u64 = 200;
/// The most reservations one strategy's watch follows: a wallet holds one
/// pending order at a time (its lease), so a few is generous.
const WATCHED_MAX: usize = 8;
/// Proof attempts before an operator must look: a history endpoint's
/// transient failure (a rate limit, a timeout) shouldn't lease a wallet
/// until someone notices.
const PROOF_ATTEMPTS_MAX: u8 = 3;
/// Finalized slots between attempts. The last attempt's scan, at most
/// `150 + PROOF_DELAY_SLOTS + 2 * PROOF_RETRY_SLOTS` plus one check's slots,
/// about 460 blocks, still fits the proof's 512-block bound.
const PROOF_RETRY_SLOTS: u64 = 50;
/// A scan of at most 512 blocks at the watch's pace, with RPC latency.
const PROOF_TIMEOUT: Duration = Duration::from_secs(120);
/// The watch's pace between block reads: ten a second, within what a
/// shared, rate-limited history endpoint allows, so a 460-block scan takes
/// under a minute.
pub const PROOF_PACE: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The blockhash was still valid when last checked.
    Valid,
    /// Expired, first seen at this finalized slot, with the proofs tried.
    Expired { seen_slot: u64, attempts: u8 },
    /// A proof is running.
    Proving,
    /// No proof could be made; an operator must look. Logged once.
    Operator,
}

/// One strategy's watch over its unresolved reservations.
#[derive(Default)]
pub struct Watch {
    stages: Mutex<BTreeMap<Signature, Stage>>,
    /// When the last pass ran: passes run at most every [`CHECK_EVERY`],
    /// however often the refresher ticks.
    passed: Mutex<Option<Instant>>,
}

impl Watch {
    /// One pass: check, note or prove each unresolved reservation, at most
    /// [`WATCHED_MAX`]. Proofs run on their own tasks; a pass never waits on one.
    pub(super) async fn pass(
        self: &Arc<Self>,
        authority: &Arc<Mutex<Authority>>,
        bank: &dyn ChainClient,
        reader: &Arc<dyn Reader>,
    ) {
        {
            let mut passed = self.passed.lock().expect("expiry watch poisoned");
            if passed.is_some_and(|at| at.elapsed() < CHECK_EVERY) {
                return;
            }
            *passed = Some(Instant::now());
        }
        let pending: Vec<(Signature, Hash)> = {
            let authority = authority.lock().expect("risk authority poisoned");
            authority
                .pending()
                .into_iter()
                .filter_map(|signature| {
                    authority
                        .unresolved_blockhash(&signature)
                        .map(|blockhash| (signature, blockhash))
                })
                .take(WATCHED_MAX)
                .collect()
        };
        self.forget_resolved(&pending);
        for (signature, blockhash) in pending {
            let stage = self.stage(&signature);
            match stage {
                None | Some(Stage::Valid) => {
                    self.check(signature, blockhash, bank, reader).await;
                }
                Some(Stage::Expired {
                    seen_slot,
                    attempts,
                }) => {
                    let Ok(slot) = reader.finalized_slot().await else {
                        continue;
                    };
                    let due = seen_slot
                        .saturating_add(PROOF_DELAY_SLOTS)
                        .saturating_add(u64::from(attempts) * PROOF_RETRY_SLOTS);
                    if slot >= due {
                        self.prove(
                            signature,
                            blockhash,
                            slot,
                            (seen_slot, attempts),
                            authority,
                            reader,
                        );
                    }
                }
                Some(Stage::Proving | Stage::Operator) => {}
            }
        }
    }

    fn stage(&self, signature: &Signature) -> Option<Stage> {
        self.stages
            .lock()
            .expect("expiry watch poisoned")
            .get(signature)
            .copied()
    }

    fn set(&self, signature: Signature, stage: Stage) {
        let mut stages = self.stages.lock().expect("expiry watch poisoned");
        stages.insert(signature, stage);
        assert!(
            stages.len() <= WATCHED_MAX,
            "the watch follows a bounded set"
        );
    }

    /// Drop what settled, expired or retired since the last pass.
    fn forget_resolved(&self, pending: &[(Signature, Hash)]) {
        self.stages
            .lock()
            .expect("expiry watch poisoned")
            .retain(|signature, _| pending.iter().any(|(kept, _)| kept == signature));
    }

    async fn check(
        &self,
        signature: Signature,
        blockhash: Hash,
        bank: &dyn ChainClient,
        reader: &Arc<dyn Reader>,
    ) {
        match bank.finalized_blockhash_valid(&blockhash).await {
            Ok(true) => self.set(signature, Stage::Valid),
            Ok(false) => match reader.finalized_slot().await {
                Ok(seen_slot) => {
                    tracing::info!(%signature, seen_slot, "a pending transaction's blockhash expired; proving it never landed");
                    self.set(
                        signature,
                        Stage::Expired {
                            seen_slot,
                            attempts: 0,
                        },
                    );
                }
                Err(error) => {
                    tracing::warn!(%signature, %error, "the expiry watch can't read the finalized slot")
                }
            },
            // The bank can't say: ask again next pass, after `CHECK_EVERY`.
            Err(error) => {
                tracing::warn!(%signature, %error, "the expiry watch can't check a blockhash");
                self.set(signature, Stage::Valid);
            }
        }
    }

    fn prove(
        self: &Arc<Self>,
        signature: Signature,
        blockhash: Hash,
        end_slot: u64,
        (seen_slot, attempts): (u64, u8),
        authority: &Arc<Mutex<Authority>>,
        reader: &Arc<dyn Reader>,
    ) {
        assert!(
            attempts < PROOF_ATTEMPTS_MAX,
            "a proof is tried a bounded number of times"
        );
        self.set(signature, Stage::Proving);
        let (watch, authority, reader) = (self.clone(), authority.clone(), reader.clone());
        tokio::spawn(async move {
            let proof = tokio::time::timeout(
                PROOF_TIMEOUT,
                mtx_kit::chain::expiry::prove(reader.as_ref(), signature, blockhash, end_slot),
            )
            .await
            .unwrap_or_else(|_| Err("expiry proof deadline exceeded".into()));
            let outcome = proof.and_then(|proof| {
                authority
                    .lock()
                    .expect("risk authority poisoned")
                    .expire_proven(proof)
            });
            match outcome {
                Ok(()) => {
                    tracing::info!(%signature, end_slot, "a transaction that never landed expired; its reservation is released");
                    watch
                        .stages
                        .lock()
                        .expect("expiry watch poisoned")
                        .remove(&signature);
                }
                Err(error) if error.contains("landed") => {
                    // Its receipt settles it.
                    tracing::info!(%signature, "an expiring transaction landed after all");
                    watch
                        .stages
                        .lock()
                        .expect("expiry watch poisoned")
                        .remove(&signature);
                }
                Err(error) if attempts + 1 < PROOF_ATTEMPTS_MAX => {
                    tracing::warn!(%signature, end_slot, %error, attempt = attempts + 1, "a transaction's expiry proof failed; trying again");
                    watch.set(
                        signature,
                        Stage::Expired {
                            seen_slot,
                            attempts: attempts + 1,
                        },
                    );
                }
                Err(error) => {
                    tracing::warn!(%signature, end_slot, %error, "a transaction's expiry can't be proven: an operator must reconcile it (risk_reconcile_expired)");
                    watch.set(signature, Stage::Operator);
                }
            }
        });
    }
}
