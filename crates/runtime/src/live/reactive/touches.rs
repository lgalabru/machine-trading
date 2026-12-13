//! Which scanned pools the bank wrote, and in which slot: what a scanning
//! desk re-prices. Offered every account write from the validator's
//! thread, so it never waits: a pool outside the scanned set returns after
//! one hash lookup under a read lock taken with `try_read`, and a contended
//! lock drops the write (counted) rather than block replay.
//!
//! Unlike [`super::sightings`], which keeps a pool once per
//! [`super::sightings::REPEAT_SLOTS`] for discovery, this keeps every
//! slot's newest write of each scanned pool: a scan must see each move.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

use mtx_core::feed::Address;

/// Pools scanned at once at most: every watched token's pools (256 tokens of
/// at most 6 pools, `mtx_core::reactive`) and the bridge pools, with room.
pub const SCANNED_MAX: usize = 2_048;
const _: () = assert!(
    (mtx_core::reactive::TOKENS_MAX * mtx_core::reactive::POOLS_PER_TOKEN_MAX) as usize
        + mtx_core::reactive::BRIDGES_MAX
        <= SCANNED_MAX,
    "every watched token's pools and the bridges fit the scan"
);

/// The scanned pools, and each one's newest unread write.
#[derive(Debug, Default)]
pub struct Touches {
    scanned: RwLock<HashSet<Address>>,
    touched: Mutex<HashMap<Address, u64>>,
    /// Bumped on every kept write: a scan waits on it.
    version: AtomicU64,
    dropped: AtomicU64,
    notify: tokio::sync::Notify,
}

impl Touches {
    /// Scan exactly `pools` from now on, at most [`SCANNED_MAX`] (the rest
    /// refused). Unread writes of pools no longer scanned are forgotten.
    pub fn scan(&self, pools: impl IntoIterator<Item = Address>) -> Result<(), String> {
        let pools: HashSet<Address> = pools.into_iter().collect();
        if pools.len() > SCANNED_MAX {
            return Err(format!("a scan covers {SCANNED_MAX} pools at most"));
        }
        let mut touched = self.touched.lock().expect("touches lock never poisoned");
        touched.retain(|address, _| pools.contains(address));
        *self.scanned.write().expect("touches lock never poisoned") = pools;
        Ok(())
    }

    /// Offered from the validator's thread for every account write.
    pub fn offer(&self, address: &[u8], slot: u64) {
        let Ok(address) = <Address>::try_from(address) else {
            return;
        };
        let Ok(scanned) = self.scanned.try_read() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if !scanned.contains(&address) {
            return;
        }
        drop(scanned);
        let Ok(mut touched) = self.touched.try_lock() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        assert!(touched.len() <= SCANNED_MAX, "only scanned pools are kept");
        let newest = touched.entry(address).or_insert(slot);
        *newest = (*newest).max(slot);
        drop(touched);
        self.version.fetch_add(1, Ordering::Release);
        self.notify.notify_one();
    }

    /// The pools written since the last take, with each one's newest slot.
    pub fn take(&self) -> Vec<(Address, u64)> {
        let mut touched = self.touched.lock().expect("touches lock never poisoned");
        let taken: Vec<(Address, u64)> = touched.drain().collect();
        assert!(taken.len() <= SCANNED_MAX, "only scanned pools are kept");
        taken
    }

    /// Wait for a write, at most `within`.
    pub async fn changed(&self, within: std::time::Duration) {
        let _ = tokio::time::timeout(within, self.notify.notified()).await;
    }

    /// Writes dropped because a lock was busy.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(n: u8) -> Address {
        [n; 32]
    }

    #[test]
    fn only_scanned_pools_are_kept_with_their_newest_slot() {
        let touches = Touches::default();
        touches.scan([address(1), address(2)]).unwrap();
        touches.offer(&address(1), 10);
        touches.offer(&address(1), 12);
        touches.offer(&address(1), 11);
        touches.offer(&address(3), 12);
        let mut taken = touches.take();
        taken.sort();
        assert_eq!(taken, vec![(address(1), 12)]);
        assert!(touches.take().is_empty(), "a take empties it");
        assert_eq!(touches.version(), 3, "three kept writes");
    }

    #[test]
    fn a_scan_is_bounded_and_forgets_dropped_pools() {
        let touches = Touches::default();
        let too_many = (0..=SCANNED_MAX).map(|n| {
            let mut bytes = [0u8; 32];
            bytes[..8].copy_from_slice(&(n as u64).to_le_bytes());
            bytes
        });
        assert!(touches.scan(too_many).is_err());
        touches.scan([address(1), address(2)]).unwrap();
        touches.offer(&address(1), 5);
        touches.offer(&address(2), 5);
        touches.scan([address(2)]).unwrap();
        assert_eq!(touches.take(), vec![(address(2), 5)]);
    }
}
