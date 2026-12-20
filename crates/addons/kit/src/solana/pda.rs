//! Program-derived addresses, remembered.
//!
//! `find_program_address` searches for a bump whose hash is off the curve:
//! each try is a SHA-256 and an Edwards point decompression, tens of
//! microseconds in all. A trading path derives the same few addresses again
//! and again (a pool's tick or bin arrays, a program's authorities, a
//! wallet's token accounts): profiled, those derivations were 93 to 98% of
//! reading a concentrated-liquidity pool and over half of building a swap.
//! An address never changes for the same seeds and program, so each is
//! derived once and served from memory after.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use solana_pubkey::Pubkey;

/// Addresses remembered at most. A trading process watches thousands of
/// pools with a handful of arrays each; 65,536 entries of under 400 bytes
/// bound the memory to about 25 MiB. Past it, the cache is emptied and
/// refills with what is in use: a rare, cheap reset rather than per-entry
/// eviction bookkeeping on every lookup.
pub const ENTRIES_MAX: usize = 65_536;

/// Seeds a derivation takes at most, and the bytes each holds at most:
/// Solana's own limits (`MAX_SEEDS`, `MAX_SEED_LEN`).
const SEEDS_MAX: usize = 16;
const SEED_BYTES_MAX: usize = 32;

/// The program, then each seed after its length: distinct seed lists never
/// share a key.
type Key = Vec<u8>;

fn cache() -> &'static Mutex<HashMap<Key, (Pubkey, u8)>> {
    static CACHE: OnceLock<Mutex<HashMap<Key, (Pubkey, u8)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(1_024)))
}

/// [`Pubkey::find_program_address`], remembered: the same address and
/// bump, derived once per seeds and program.
pub fn find_program_address(seeds: &[&[u8]], program: &Pubkey) -> (Pubkey, u8) {
    assert!(
        seeds.len() <= SEEDS_MAX,
        "Solana takes at most {SEEDS_MAX} seeds"
    );
    assert!(
        seeds.iter().all(|seed| seed.len() <= SEED_BYTES_MAX),
        "Solana takes seeds of at most {SEED_BYTES_MAX} bytes"
    );
    let mut key = Vec::with_capacity(32 + seeds.iter().map(|seed| 1 + seed.len()).sum::<usize>());
    key.extend_from_slice(program.as_ref());
    for seed in seeds {
        key.push(u8::try_from(seed.len()).expect("a seed is at most 32 bytes"));
        key.extend_from_slice(seed);
    }
    // A poisoned lock only means a panic elsewhere held it: the map holds
    // whole entries, so it is still sound to read and write.
    if let Some(found) = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
    {
        return *found;
    }
    let found = Pubkey::find_program_address(seeds, program);
    remember(
        &mut cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        key,
        found,
        ENTRIES_MAX,
    );
    found
}

/// Keep `found` under `key`, emptying `cache` first when it holds
/// `entries_max` already.
fn remember(
    cache: &mut HashMap<Key, (Pubkey, u8)>,
    key: Key,
    found: (Pubkey, u8),
    entries_max: usize,
) {
    assert!(entries_max > 0);
    if cache.len() >= entries_max {
        cache.clear();
    }
    cache.insert(key, found);
    assert!(cache.len() <= entries_max);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remembered_address_is_the_derived_one() {
        let program = Pubkey::new_unique();
        for start in [-443_520_i32, -88, 0, 88, 443_520] {
            let pool = Pubkey::new_unique();
            let seeds: [&[u8]; 3] = [b"tick_array", pool.as_ref(), &start.to_le_bytes()];
            let derived = Pubkey::find_program_address(&seeds, &program);
            assert_eq!(find_program_address(&seeds, &program), derived);
            assert_eq!(
                find_program_address(&seeds, &program),
                derived,
                "again, from memory"
            );
        }
    }

    /// Seeds split differently are different cache keys, and each is
    /// answered with what Solana derives for it (which concatenates seeds,
    /// so these two derive the same address on chain).
    #[test]
    fn each_split_of_the_seeds_is_answered_as_derived() {
        let program = Pubkey::new_unique();
        let split: [&[u8]; 2] = [b"ab", b"c"];
        let other: [&[u8]; 2] = [b"a", b"bc"];
        for seeds in [split, other] {
            assert_eq!(
                find_program_address(&seeds, &program),
                Pubkey::find_program_address(&seeds, &program)
            );
        }
    }

    #[test]
    fn the_cache_stays_bounded() {
        const SMALL: usize = 4;
        let mut cache = HashMap::new();
        let found = (Pubkey::new_unique(), 255);
        for n in 0..(SMALL as u8 * 3) {
            remember(&mut cache, vec![n], found, SMALL);
            assert!(cache.len() <= SMALL);
            assert_eq!(
                cache.get(&vec![n]),
                Some(&found),
                "the newest is always kept"
            );
        }
    }
}
