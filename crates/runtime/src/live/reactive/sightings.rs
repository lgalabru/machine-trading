//! Pool accounts of the discovery venues as the validator writes them:
//! the raw material of pool discovery (`docs/rfd/0008`).
//!
//! The plugin offers every account write it sees; on the validator's own
//! thread this only compares the account's owner against a short list and
//! its length against that program's pool size, then keeps the write if
//! the pool wasn't kept in the last [`REPEAT_SLOTS`] slots. Decoding and
//! judging the pool happen off that thread ([`super::discovery`]). It is a
//! short ring behind a mutex, as the deshred ring is, and a contended lock
//! drops the sighting rather than wait: a missed sighting delays a pool's
//! discovery by one swap, a waiting validator thread delays everything.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use mtx_core::feed::Address;

/// Sightings kept: the discovery venues write a few hundred pools a second
/// at the busiest, and the consumer drains the ring several times a second.
pub const SIGHTINGS_MAX: usize = 4096;
/// A pool is kept again only this many slots after its last sighting: an
/// active pool is written every slot, and discovery needs it once a few
/// seconds to know it is alive.
pub const REPEAT_SLOTS: u64 = 25;
/// Pools remembered for [`REPEAT_SLOTS`] at most; past it the memory is
/// cleared, which only costs a few repeated sightings.
pub const REMEMBERED_MAX: usize = 65_536;
/// The most bytes of a pool account kept: the largest discovery venue's
/// pool (a Raydium CLMM pool) is 1,544 bytes.
pub const POOL_BYTES_MAX: usize = 1_600;
/// Programs watched at most: the five discovery venues.
pub const PROGRAMS_MAX: usize = 5;

/// One write to a pool account of a watched program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sighting {
    pub slot: u64,
    pub program: Address,
    pub address: Address,
    pub data: Vec<u8>,
}

/// What a reader got: the sightings since its cursor, and how many it
/// missed because it fell behind.
#[derive(Debug, Default)]
pub struct Read {
    pub sightings: Vec<Sighting>,
    pub missed: u64,
}

#[derive(Debug, Default)]
struct Ring {
    next: u64,
    kept: VecDeque<Sighting>,
    /// The slot each recent pool was last kept at.
    remembered: HashMap<Address, u64>,
}

/// A watched program and the lengths of its pool accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Watched {
    pub program: Address,
    pub bytes_min: usize,
    pub bytes_max: usize,
}

/// The ring, and which programs' pools it keeps.
#[derive(Debug, Default)]
pub struct Sightings {
    enabled: AtomicBool,
    /// Each watched program with the lengths its pool accounts may have.
    programs: RwLock<Vec<Watched>>,
    ring: Mutex<Ring>,
    dropped: AtomicU64,
}

impl Sightings {
    /// Keep pools of `programs` from now on. Refused past [`PROGRAMS_MAX`]
    /// or for lengths past [`POOL_BYTES_MAX`].
    pub fn watch(&self, programs: &[Watched]) -> Result<(), String> {
        if programs.len() > PROGRAMS_MAX {
            return Err(format!("discovery watches {PROGRAMS_MAX} programs at most"));
        }
        if programs
            .iter()
            .any(|w| w.bytes_min == 0 || w.bytes_min > w.bytes_max || w.bytes_max > POOL_BYTES_MAX)
        {
            return Err(format!("a pool account is 1 to {POOL_BYTES_MAX} bytes"));
        }
        *self
            .programs
            .write()
            .expect("sightings lock never poisoned") = programs.to_vec();
        self.enabled.store(!programs.is_empty(), Ordering::Release);
        Ok(())
    }

    /// Offered from the validator's thread for every account write. Never
    /// waits: anything but a fresh pool of a watched program returns at once.
    pub fn offer(&self, owner: &[u8], address: &[u8], slot: u64, data: &[u8]) {
        if !self.enabled.load(Ordering::Acquire) {
            return;
        }
        let Ok(owner) = Address::try_from(owner) else {
            return;
        };
        let Ok(programs) = self.programs.try_read() else {
            return;
        };
        let Some(program) = programs
            .iter()
            .find(|w| w.program == owner && (w.bytes_min..=w.bytes_max).contains(&data.len()))
            .map(|w| w.program)
        else {
            return;
        };
        drop(programs);
        let Ok(address) = Address::try_from(address) else {
            return;
        };
        let Ok(mut ring) = self.ring.try_lock() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if ring
            .remembered
            .get(&address)
            .is_some_and(|last| slot < last.saturating_add(REPEAT_SLOTS))
        {
            return;
        }
        if ring.remembered.len() >= REMEMBERED_MAX {
            ring.remembered.clear();
        }
        ring.remembered.insert(address, slot);
        if ring.kept.len() == SIGHTINGS_MAX {
            ring.kept.pop_front();
        }
        ring.kept.push_back(Sighting {
            slot,
            program,
            address,
            data: data.to_vec(),
        });
        ring.next += 1;
        assert!(ring.kept.len() <= SIGHTINGS_MAX);
    }

    /// The sightings after `cursor` (all kept for `None`), and the cursor
    /// to read from next.
    pub fn since(&self, cursor: Option<u64>) -> (Read, u64) {
        let ring = self.ring.lock().expect("sightings lock never poisoned");
        let first = ring.next - ring.kept.len() as u64;
        let from = cursor.unwrap_or(first);
        let missed = first.saturating_sub(from);
        let skip = usize::try_from(from.saturating_sub(first)).unwrap_or(usize::MAX);
        let sightings: Vec<Sighting> = ring.kept.iter().skip(skip).cloned().collect();
        (Read { sightings, missed }, ring.next)
    }

    /// Writes dropped because the ring's lock was taken.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROGRAM: Address = [7; 32];

    fn exactly(bytes: usize) -> Watched {
        Watched {
            program: PROGRAM,
            bytes_min: bytes,
            bytes_max: bytes,
        }
    }

    #[test]
    fn only_watched_pool_writes_are_kept_and_repeats_are_spaced() {
        let sightings = Sightings::default();
        sightings.offer(&PROGRAM, &[1; 32], 10, &[0; 100]);
        assert!(
            sightings.since(None).0.sightings.is_empty(),
            "off until watched"
        );
        sightings.watch(&[exactly(100)]).unwrap();
        sightings.offer(&[8; 32], &[1; 32], 10, &[0; 100]);
        sightings.offer(&PROGRAM, &[1; 32], 10, &[0; 99]);
        assert!(
            sightings.since(None).0.sightings.is_empty(),
            "owner and length must match"
        );
        sightings.offer(&PROGRAM, &[1; 32], 10, &[0; 100]);
        sightings.offer(&PROGRAM, &[1; 32], 10 + REPEAT_SLOTS - 1, &[0; 100]);
        sightings.offer(&PROGRAM, &[1; 32], 10 + REPEAT_SLOTS, &[0; 100]);
        let (read, cursor) = sightings.since(None);
        assert_eq!(read.sightings.len(), 2, "kept, then again past the spacing");
        assert_eq!(sightings.since(Some(cursor)).0.sightings.len(), 0);
    }

    #[test]
    fn the_ring_is_bounded_and_a_slow_reader_is_told_what_it_missed() {
        let sightings = Sightings::default();
        sightings.watch(&[exactly(8)]).unwrap();
        for i in 0..(SIGHTINGS_MAX as u64 + 10) {
            let mut address = [0u8; 32];
            address[..8].copy_from_slice(&i.to_le_bytes());
            sightings.offer(&PROGRAM, &address, 1, &[0; 8]);
        }
        let (read, _) = sightings.since(Some(0));
        assert_eq!(read.sightings.len(), SIGHTINGS_MAX);
        assert_eq!(read.missed, 10);
        assert!(sightings.watch(&[exactly(POOL_BYTES_MAX + 1)]).is_err());
        assert!(sightings.watch(&[exactly(8); PROGRAMS_MAX + 1]).is_err());
    }
}
