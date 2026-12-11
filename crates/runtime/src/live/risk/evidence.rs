//! Fresh evidence, refreshed off the submission path. A cache is never credit.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use mtx_kit::chain::ChainError;
use solana_transaction::{Hash, Message, Signature, versioned::VersionedTransaction};

use super::transport::{GuardedChain, bounded, refused};

/// Refresh four times per second; refuse data older than one second.
/// This bounds exposure to external wallet changes without blocking submission.
pub(super) const REFRESH_INTERVAL: Duration = Duration::from_millis(250);
const FRESH_FOR: Duration = Duration::from_secs(1);
/// Eight recent refreshes cover transactions built across a refresh boundary.
const QUOTES_MAX: usize = 8;
const QUOTE_FRESH_FOR: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct FeeQuote {
    blockhash: Hash,
    last_valid_block_height: Option<u64>,
    base_fee_lamports: u64,
    observed: Instant,
}

#[derive(Clone, Copy)]
pub(super) struct Snapshot {
    pub blockhash: Hash,
    pub last_valid_block_height: Option<u64>,
    base_fee_lamports: u64,
    balance_lamports: u64,
    paid_lamports: u64,
    observed: Instant,
    previous: [Option<FeeQuote>; QUOTES_MAX],
}

impl Snapshot {
    pub fn expiry(&self, hash: Hash) -> Result<u64, ChainError> {
        self.fresh(Instant::now())?;
        let height = if hash == self.blockhash {
            self.last_valid_block_height
        } else {
            self.previous
                .iter()
                .flatten()
                .find(|quote| quote.blockhash == hash && quote.observed.elapsed() < QUOTE_FRESH_FOR)
                .and_then(|quote| quote.last_valid_block_height)
        };
        height
            .filter(|height| *height > 0)
            .ok_or_else(|| refused("inventory blockhash expiry unavailable"))
    }
    pub fn fresh(&self, now: Instant) -> Result<(), ChainError> {
        if now.saturating_duration_since(self.observed) >= FRESH_FOR {
            return Err(refused("risk evidence stale"));
        }
        Ok(())
    }
    /// The last block height that can include a transaction signed on a
    /// quoted `hash`, by the processing rule (`mtx_core::blockhash`): RPC
    /// reports one block fewer, computed on a frozen bank.
    pub fn last_valid(&self, hash: Hash) -> Option<u64> {
        let reported = if hash == self.blockhash {
            self.last_valid_block_height
        } else {
            self.previous
                .iter()
                .flatten()
                .find(|quote| quote.blockhash == hash)
                .and_then(|quote| quote.last_valid_block_height)
        };
        reported
            .filter(|height| *height > 0)
            .map(|height| height + 1)
    }

    /// The fee and the balance left for `transaction`. Its blockhash must be
    /// one quoted here, or `ring_known`: a rooted blockhash the runtime's own
    /// ring holds and still valid, priced at the quoted base fee (the fee
    /// doesn't depend on the blockhash).
    pub fn admission(
        &self,
        transaction: &VersionedTransaction,
        paid: u64,
        ring_known: bool,
    ) -> Result<(u64, u64), ChainError> {
        self.fresh(Instant::now())?;
        let hash = *transaction.message.recent_blockhash();
        let base = if hash == self.blockhash || ring_known {
            self.base_fee_lamports
        } else {
            self.previous
                .iter()
                .flatten()
                .find(|quote| quote.blockhash == hash && quote.observed.elapsed() < QUOTE_FRESH_FOR)
                .ok_or_else(|| refused("transaction blockhash differs from quoted risk evidence"))?
                .base_fee_lamports
        };
        let spent = paid
            .checked_sub(self.paid_lamports)
            .ok_or_else(|| refused("risk paid total regressed"))?;
        let balance = self.balance_lamports.saturating_sub(spent);
        let fee = super::fees::calculate(transaction, base).map_err(refused)?;
        Ok((fee, balance))
    }
}

impl GuardedChain {
    pub(super) async fn admission_balance(&self) -> Result<(u64, u64, Instant), ChainError> {
        if !self.is_host_exit() {
            return self.balance_evidence().await;
        }
        // An exit can follow settlement before the shared poller observes its
        // bank. Wait on that worker, never replace it with per-strategy scans.
        // One hundred checks at 100 ms fit the control path's ten-second bound.
        const CHECKS_MAX: u32 = 100;
        const CHECK_INTERVAL: Duration = Duration::from_millis(100);
        bounded(async {
            for attempt in 0..CHECKS_MAX {
                match self.balance_evidence().await {
                    Ok(balance) => return Ok(balance),
                    Err(error) => {
                        let shared = self
                            .authority
                            .lock()
                            .expect("risk authority poisoned")
                            .balances
                            .is_some();
                        if !shared || attempt == CHECKS_MAX - 1 {
                            return Err(error);
                        }
                    }
                }
                tokio::time::sleep(CHECK_INTERVAL).await;
            }
            unreachable!("the last balance check returns its error")
        })
        .await
    }

    pub(super) fn cached_snapshot(&self) -> Result<Snapshot, ChainError> {
        let snapshot = self
            .evidence
            .as_ref()
            .expect("cached transport")
            .lock()
            .expect("risk evidence poisoned")
            .ok_or_else(|| refused("risk evidence warming or unavailable"))?;
        snapshot.fresh(Instant::now())?;
        Ok(snapshot)
    }

    pub(super) async fn refresh_evidence(&self) -> Result<(), ChainError> {
        let started = Instant::now();
        let (
            (blockhash, last_valid_block_height),
            (balance_lamports, paid_lamports, balance_observed),
        ) = tokio::try_join!(
            bounded(self.reader.latest_blockhash_context()),
            self.balance_evidence(),
        )?;
        let observed = started.min(balance_observed);
        // getFeeForMessage reads this unsigned probe's message, never submits it.
        // Exactly one required signature and no priority fee establish the base.
        let message = Message::new_with_blockhash(&[], Some(&self.wallet), &blockhash);
        assert_eq!(message.header.num_required_signatures, 1);
        let probe = VersionedTransaction {
            signatures: vec![Signature::default()],
            message: solana_transaction::VersionedMessage::Legacy(message),
        };
        let base_fee_lamports = bounded(self.reader.transaction_fee(&probe)).await?;
        if base_fee_lamports == 0 {
            return Err(refused("zero base-fee evidence"));
        }
        let mut previous = [None; QUOTES_MAX];
        if let Some(old) = *self
            .evidence
            .as_ref()
            .expect("cached transport")
            .lock()
            .expect("risk evidence poisoned")
        {
            previous[0] = Some(FeeQuote {
                blockhash: old.blockhash,
                last_valid_block_height: old.last_valid_block_height,
                base_fee_lamports: old.base_fee_lamports,
                observed: old.observed,
            });
            previous[1..].copy_from_slice(&old.previous[..QUOTES_MAX - 1]);
        }
        let snapshot = Snapshot {
            blockhash,
            last_valid_block_height,
            base_fee_lamports,
            balance_lamports,
            paid_lamports,
            observed,
            previous,
        };
        snapshot.fresh(Instant::now())?;
        *self
            .evidence
            .as_ref()
            .expect("cached transport")
            .lock()
            .expect("risk evidence poisoned") = Some(snapshot);
        Ok(())
    }

    pub(super) async fn balance_evidence(&self) -> Result<(u64, u64, Instant), ChainError> {
        let observed = Instant::now();
        let paid = {
            let authority = self.authority.lock().expect("risk authority poisoned");
            if authority.balances.is_some() {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| refused("system clock precedes epoch"))?
                    .as_millis();
                let now_ms = u64::try_from(now_ms).map_err(|_| refused("system clock overflow"))?;
                let (balance, paid, age_ms) = authority
                    .native_inventory(self.wallet, now_ms)
                    .map_err(refused)?;
                let observed = observed
                    .checked_sub(Duration::from_millis(age_ms))
                    .ok_or_else(|| refused("native balance timestamp invalid"))?;
                return Ok((balance, paid, observed));
            }
            // Standalone callers without a runtime balance worker retain direct reads.
            authority
                .state
                .wallets
                .get(&self.wallet.to_string())
                .expect("configured risk wallet")
                .budget()
                .committed
        };
        let balance = bounded(self.reader.get_balance(&self.wallet)).await?;
        Ok((balance, paid, observed))
    }
}

pub(super) type Cache = std::sync::Arc<Mutex<Option<Snapshot>>>;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expiry_and_settled_fees_cannot_replenish_a_cached_balance() {
        let now = Instant::now();
        let wallet = solana_pubkey::Pubkey::new_unique();
        let snapshot = Snapshot {
            blockhash: Hash::new_unique(),
            last_valid_block_height: None,
            base_fee_lamports: 5000,
            balance_lamports: 10000,
            paid_lamports: 10,
            observed: now,
            previous: [None; QUOTES_MAX],
        };
        let transaction = VersionedTransaction {
            signatures: vec![],
            message: solana_transaction::VersionedMessage::Legacy(Message::new_with_blockhash(
                &[],
                Some(&wallet),
                &snapshot.blockhash,
            )),
        };
        assert_eq!(
            snapshot.admission(&transaction, 5010, false).unwrap(),
            (5000, 5000)
        );
        assert!(snapshot.admission(&transaction, 9, false).is_err());
        assert!(snapshot.fresh(now + FRESH_FOR).is_err());
        assert!(
            snapshot
                .fresh(now + FRESH_FOR - Duration::from_nanos(1))
                .is_ok()
        );
        let mut changed = transaction;
        changed.message.set_recent_blockhash(Hash::new_unique());
        assert!(snapshot.admission(&changed, 10, false).is_err());
        // A rooted blockhash from the runtime's ring is priced at the quoted
        // base fee: the fee doesn't depend on the blockhash.
        assert_eq!(
            snapshot.admission(&changed, 10, true).unwrap(),
            (5000, 10000)
        );
    }

    #[test]
    fn a_quoted_blockhash_is_valid_one_block_past_what_rpc_reports() {
        let snapshot = Snapshot {
            blockhash: Hash::new_from_array([1; 32]),
            last_valid_block_height: Some(1_150),
            base_fee_lamports: 5000,
            balance_lamports: 0,
            paid_lamports: 0,
            observed: Instant::now(),
            previous: [None; QUOTES_MAX],
        };
        assert_eq!(snapshot.last_valid(snapshot.blockhash), Some(1_151));
        assert_eq!(snapshot.last_valid(Hash::new_unique()), None);
    }
}
