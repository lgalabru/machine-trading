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
    recent_set: std::collections::HashSet<[u8; 64]>,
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
        if !ring.recent_set.insert(transaction.signature) {
            return;
        }
        ring.recent.push_back(transaction.signature);
        if ring.recent.len() > RECENT_SIGNATURES_MAX {
            let oldest = ring.recent.pop_front().expect("a non-empty queue");
            ring.recent_set.remove(&oldest);
        }
        assert!(
            ring.recent.len() <= RECENT_SIGNATURES_MAX,
            "repeats are bounded"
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
