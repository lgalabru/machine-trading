//! Transactions as the validator rebuilt them from shreds, before replay
//! (`docs/adr/0003-strategy-lifecycle.md`, the deshred feed): the earliest
//! a node can know what a slot will do.
//!
//! The plugin keeps those that touch a watched account and hands them over
//! from the validator's shred-insertion threads, so this is a short ring
//! behind a mutex, as the tape is: a push never waits and never panics, a
//! reader keeps a cursor, and one that falls more than
//! [`DESHRED_TRANSACTIONS_MAX`] behind is told how many it missed. It is a
//! separate path from the account feed on purpose: a dropped deshredded
//! transaction costs an early signal, never a lossy feed that pauses
//! strategies.
//!
//! A shred reader may send a transaction before checking its signature
//! (`mtx_core::feed::datagram::Kind::Candidate`), so a desk can start on it
//! at once; its verdict follows. The ring keeps each recent signature's
//! [`Verdict`]: a verified copy that follows a candidate is kept as a
//! transaction of its own, for the readers that act only on verified ones,
//! and a forged one only marks the candidate. Nothing may be signed on a
//! candidate until [`Deshreds::verdict`] says it was verified.
//!
//! A deshredded transaction has not run. It may fail, and its slot may be
//! skipped: it is a prediction's input, never an observation of state.

use std::{collections::VecDeque, sync::Mutex};

use mtx_core::feed::DeshredTransaction;

/// Transactions kept: the watched pools see a few hundred a second at the
/// busiest, so this is several seconds, longer than a strategy's step.
pub const DESHRED_TRANSACTIONS_MAX: usize = 4096;
/// Keys one transaction may carry and still be kept: Solana caps a
/// transaction's account locks at 128 (`MAX_TX_ACCOUNT_LOCKS`), and loaded
/// addresses add at most 256 more.
pub const DESHRED_KEYS_MAX: usize = 384;
/// Instructions one transaction may carry and still be kept: a 1,232-byte
/// packet holds fewer than this.
pub const DESHRED_INSTRUCTIONS_MAX: usize = 256;

#[derive(Debug)]
pub struct Deshreds {
    ring: Mutex<Ring>,
    /// Told on each push, for the one reader that wakes strategies on
    /// pending intents (`live::pending`). A permit is kept while nobody
    /// waits, so a push between two waits is never missed.
    arrived: tokio::sync::Notify,
    /// The ring's next sequence number after each push, for any number of
    /// readers ([`Deshreds::subscribe`]): unlike `arrived`, one reader never
    /// takes another's wake.
    pushed: tokio::sync::watch::Sender<u64>,
}

impl Default for Deshreds {
    fn default() -> Self {
        Self {
            ring: Mutex::default(),
            arrived: tokio::sync::Notify::new(),
            pushed: tokio::sync::watch::Sender::new(0),
        }
    }
}

#[derive(Debug, Default)]
struct Ring {
    next: u64,
    /// Each transaction with when it reached the ring.
    transactions: VecDeque<(std::time::Instant, DeshredTransaction)>,
    /// The signatures pushed lately, oldest first: a transaction the shred
    /// reader told of comes again from the validator, and a desk must act on
    /// it once.
    recent: VecDeque<[u8; 64]>,
    /// Each of `recent`'s verdicts: the two hold the same signatures.
    verdicts: std::collections::HashMap<[u8; 64], Verdict>,
}

/// What is known of a recent transaction's signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A candidate whose check hasn't come back yet.
    Pending,
    Verified,
    /// Its check failed: it must never be acted on.
    Forged,
}

/// Signatures remembered to drop a repeat: twice the ring, longer than a
/// validator's copy trails the shred reader's.
const RECENT_SIGNATURES_MAX: usize = 2 * DESHRED_TRANSACTIONS_MAX;

/// What a reader got since its cursor.
#[derive(Debug, Default)]
pub struct Read {
    pub transactions: Vec<DeshredTransaction>,
    /// When each of `transactions` reached the ring, in the same order.
    pub received: Vec<std::time::Instant>,
    /// Transactions it fell too far behind to see.
    pub missed: u64,
}

impl Deshreds {
    /// Add a transaction, dropping the oldest when full.
    pub fn push(&self, transaction: DeshredTransaction) {
        assert!(
            transaction.account_keys.len() <= DESHRED_KEYS_MAX
                && transaction.instructions.len() <= DESHRED_INSTRUCTIONS_MAX,
            "the plugin bounds what it keeps"
        );
        // Poisoned: a reader panicked holding it. These are early signals
        // only, so one is dropped rather than trust it, and the validator's
        // thread never panics.
        let Ok(mut ring) = self.ring.lock() else {
            return;
        };
        let verified = transaction.is_verified();
        match ring.verdicts.get(&transaction.signature).copied() {
            // A repeat: kept again only as the verified copy of a candidate,
            // for the readers that skip candidates.
            Some(Verdict::Pending) if verified => {
                ring.verdicts
                    .insert(transaction.signature, Verdict::Verified);
            }
            Some(_) => return,
            None => {
                let verdict = if verified {
                    Verdict::Verified
                } else {
                    Verdict::Pending
                };
                ring.verdicts.insert(transaction.signature, verdict);
                ring.recent.push_back(transaction.signature);
                if ring.recent.len() > RECENT_SIGNATURES_MAX {
                    let oldest = ring.recent.pop_front().expect("a non-empty queue");
                    ring.verdicts.remove(&oldest);
                }
            }
        }
        assert!(
            ring.recent.len() <= RECENT_SIGNATURES_MAX && ring.verdicts.len() == ring.recent.len(),
            "repeats are bounded, one verdict each"
        );
        if ring.transactions.len() == DESHRED_TRANSACTIONS_MAX {
            ring.transactions.pop_front();
        }
        ring.transactions
            .push_back((std::time::Instant::now(), transaction));
        ring.next += 1;
        let next = ring.next;
        assert!(
            ring.transactions.len() <= DESHRED_TRANSACTIONS_MAX,
            "the ring is bounded"
        );
        drop(ring);
        // Never blocks: the validator's thread only stores a permit, and
        // replaces the watched number.
        self.arrived.notify_one();
        self.pushed.send_replace(next);
    }

    /// Mark a candidate forged: its check failed. Wakes every reader, so a
    /// desk waiting on its verdict stops at once. A signature never seen,
    /// or already verified, is left as it is: a verdict never changes once
    /// given.
    pub fn forged(&self, signature: &[u8; 64]) {
        // Poisoned: as in `push`.
        let Ok(mut ring) = self.ring.lock() else {
            return;
        };
        let Some(verdict) = ring.verdicts.get_mut(signature) else {
            return;
        };
        if *verdict != Verdict::Pending {
            return;
        }
        *verdict = Verdict::Forged;
        let next = ring.next;
        drop(ring);
        self.pushed.send_replace(next);
    }

    /// What is known of `signature`'s check, or `None` if it isn't recent.
    pub fn verdict(&self, signature: &[u8; 64]) -> Option<Verdict> {
        let ring = self.ring.lock().ok()?;
        ring.verdicts.get(signature).copied()
    }

    /// A receiver told of every push: each reader its own, so none takes
    /// another's wake.
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.pushed.subscribe()
    }

    /// Until a transaction is pushed after the last return, or now if one
    /// already was. One waiter: a second would share the permits.
    pub async fn arrival(&self) {
        self.arrived.notified().await;
    }

    /// The transactions after `cursor`, and the cursor to read from next. A
    /// cursor of `None` starts at the end: nothing before now.
    pub fn since(&self, cursor: Option<u64>) -> (Read, u64) {
        // Poisoned: as in `push`, nothing is read from it.
        let Ok(ring) = self.ring.lock() else {
            return (Read::default(), cursor.unwrap_or(0));
        };
        let Some(cursor) = cursor else {
            return (Read::default(), ring.next);
        };
        assert!(cursor <= ring.next, "a cursor the ring handed out");
        let first = ring.next - ring.transactions.len() as u64;
        let missed = first.saturating_sub(cursor);
        let skip = usize::try_from(cursor.saturating_sub(first)).unwrap_or(usize::MAX);
        let (received, transactions) = ring.transactions.iter().skip(skip).cloned().unzip();
        (
            Read {
                transactions,
                received,
                missed,
            },
            ring.next,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transaction(slot: u64) -> DeshredTransaction {
        DeshredTransaction {
            slot,
            // Each its own: a repeat is dropped.
            signature: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let mut signature = [0u8; 64];
                let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                signature[..8].copy_from_slice(&n.to_le_bytes());
                signature
            },
            account_keys: vec![[1; 32]],
            instructions: Vec::new(),
            shreds: None,
            stamps: None,
        }
    }

    #[tokio::test]
    async fn every_subscriber_is_woken_and_each_read_carries_its_receipt_time() {
        let ring = Deshreds::default();
        let (mut first, mut second) = (ring.subscribe(), ring.subscribe());
        let before = std::time::Instant::now();
        ring.push(transaction(7));
        first.changed().await.unwrap();
        second.changed().await.unwrap();
        assert_eq!(
            *first.borrow(),
            1,
            "both see the push, neither takes the other's"
        );
        let (read, _) = ring.since(Some(0));
        assert_eq!(read.transactions.len(), read.received.len());
        assert!(read.received[0] >= before);
    }

    #[test]
    fn a_reader_sees_what_came_after_its_cursor_and_what_it_missed() {
        let ring = Deshreds::default();
        let (read, cursor) = ring.since(None);
        assert!(read.transactions.is_empty());
        ring.push(transaction(1));
        ring.push(transaction(2));
        let (read, next) = ring.since(Some(cursor));
        assert_eq!(
            read.transactions.iter().map(|t| t.slot).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(read.missed, 0);
        for slot in 0..(DESHRED_TRANSACTIONS_MAX as u64 + 10) {
            ring.push(transaction(slot));
        }
        let (read, _) = ring.since(Some(next));
        assert_eq!(
            read.missed, 10,
            "the oldest went: the reader is told how many"
        );
        assert_eq!(read.transactions.len(), DESHRED_TRANSACTIONS_MAX);
    }

    #[tokio::test]
    async fn a_push_before_the_wait_is_not_missed() {
        let ring = Deshreds::default();
        ring.push(transaction(1));
        ring.push(transaction(2));
        // Both pushes left one permit: the first wait returns at once.
        tokio::time::timeout(std::time::Duration::from_secs(1), ring.arrival())
            .await
            .expect("the permit was kept");
        let waited =
            tokio::time::timeout(std::time::Duration::from_millis(20), ring.arrival()).await;
        assert!(waited.is_err(), "no push since: nothing to wake for");
    }

    fn candidate(slot: u64) -> DeshredTransaction {
        DeshredTransaction {
            stamps: Some(mtx_core::feed::ShredStamps::default()),
            ..transaction(slot)
        }
    }

    #[test]
    fn a_candidate_is_kept_again_once_verified_and_a_forged_one_never() {
        let deshreds = Deshreds::default();
        let first = candidate(3);
        deshreds.push(first.clone());
        assert_eq!(deshreds.verdict(&first.signature), Some(Verdict::Pending));
        // A second unverified copy is a repeat.
        deshreds.push(first.clone());
        let mut verified = first.clone();
        verified.stamps.as_mut().unwrap().verified_ns = 1;
        deshreds.push(verified.clone());
        assert_eq!(deshreds.verdict(&first.signature), Some(Verdict::Verified));
        let (read, _) = deshreds.since(Some(0));
        assert_eq!(read.transactions, [first.clone(), verified.clone()]);
        // A verdict never changes once given: neither a late forgery nor
        // the validator's copy moves it.
        deshreds.forged(&first.signature);
        deshreds.push(DeshredTransaction {
            stamps: None,
            ..first.clone()
        });
        assert_eq!(deshreds.verdict(&first.signature), Some(Verdict::Verified));
        assert_eq!(deshreds.since(Some(0)).0.transactions.len(), 2);

        let second = candidate(4);
        let mut pushed = deshreds.subscribe();
        deshreds.push(second.clone());
        pushed.mark_unchanged();
        deshreds.forged(&second.signature);
        assert!(pushed.has_changed().unwrap(), "a forgery wakes the readers");
        assert_eq!(deshreds.verdict(&second.signature), Some(Verdict::Forged));
        let mut late = second.clone();
        late.stamps.as_mut().unwrap().verified_ns = 1;
        deshreds.push(late);
        assert_eq!(deshreds.verdict(&second.signature), Some(Verdict::Forged));
        assert_eq!(deshreds.since(Some(0)).0.transactions.len(), 3);
        assert_eq!(deshreds.verdict(&[0xEE; 64]), None, "never seen");
        deshreds.forged(&[0xEE; 64]);
        assert_eq!(deshreds.verdict(&[0xEE; 64]), None);
    }

    #[test]
    fn a_transaction_told_twice_is_kept_once() {
        let deshreds = Deshreds::default();
        let first = transaction(9);
        deshreds.push(first.clone());
        deshreds.push(first.clone());
        let (read, next) = deshreds.since(Some(0));
        assert_eq!(
            (read.transactions.len(), next),
            (1, 1),
            "the shred reader's, then the validator's"
        );
        deshreds.push(transaction(9));
        assert_eq!(deshreds.since(Some(0)).0.transactions.len(), 2);
    }
}
