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

#[derive(Debug, Default)]
pub struct Deshreds {
    ring: Mutex<Ring>,
    /// Told on each push, for the one reader that wakes strategies on
    /// pending intents (`live::pending`). A permit is kept while nobody
    /// waits, so a push between two waits is never missed.
    arrived: tokio::sync::Notify,
}

#[derive(Debug, Default)]
struct Ring {
    next: u64,
    transactions: VecDeque<DeshredTransaction>,
}

/// What a reader got since its cursor.
#[derive(Debug, Default)]
pub struct Read {
    pub transactions: Vec<DeshredTransaction>,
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
        if ring.transactions.len() == DESHRED_TRANSACTIONS_MAX {
            ring.transactions.pop_front();
        }
        ring.transactions.push_back(transaction);
        ring.next += 1;
        assert!(
            ring.transactions.len() <= DESHRED_TRANSACTIONS_MAX,
            "the ring is bounded"
        );
        drop(ring);
        // Never blocks: the validator's thread only stores a permit.
        self.arrived.notify_one();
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
        let transactions = ring.transactions.iter().skip(skip).cloned().collect();
        (
            Read {
                transactions,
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
            signature: [0; 64],
            account_keys: vec![[1; 32]],
            instructions: Vec::new(),
            shreds: None,
        }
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
}
