//! Transactions found inside one data shred, before their batch completes.
//!
//! A transaction calling a watched program names it among its own account
//! keys: programs can't be loaded from lookup tables. So a shred whose bytes
//! hold a watched key may hold a whole transaction calling it, readable the
//! moment that shred arrives, while its batch still waits for shreds that
//! turbine delivers tens of milliseconds later.
//!
//! [`Keys::hits`] finds the watched keys in a shred's data; [`locate`] works
//! back from a hit to where its transaction must start, for each layout a
//! key could sit in, and keeps the candidates the full parser reads whole
//! with the key exactly where the candidate put it.

use std::collections::HashMap;

use crate::wire::{self, Transaction};

/// Keys a scan may watch: a desk's watched pools and its programs.
pub const KEYS_MAX: usize = 4_096;
/// Signatures a legacy or v0 candidate may carry: real transactions carry
/// one to a handful.
const SIGNATURES_MAX: usize = 8;
/// Account keys before the hit a candidate may assume: a 1,232-byte packet
/// holds 34 at most.
const KEYS_BEFORE_MAX: usize = 40;

/// The watched keys, found by their first 8 bytes and confirmed whole.
///
/// A position is first tested against a bitmap of the keys' first two
/// bytes: one load and one bit test, which rejects all but about
/// `keys / 65_536` of random positions before any hashing.
#[derive(Debug)]
pub struct Keys {
    first_two: Box<[u64; 1_024]>,
    by_prefix: HashMap<u64, Vec<[u8; 32]>>,
    count: usize,
}

impl Keys {
    pub fn new(keys: &[[u8; 32]]) -> Self {
        assert!(keys.len() <= KEYS_MAX, "watched keys are bounded");
        let mut by_prefix: HashMap<u64, Vec<[u8; 32]>> = HashMap::with_capacity(keys.len());
        for key in keys {
            let entry = by_prefix.entry(prefix(key)).or_default();
            if !entry.contains(key) {
                entry.push(*key);
            }
        }
        let mut first_two = Box::new([0u64; 1_024]);
        for key in keys {
            let bit = usize::from(u16::from_le_bytes([key[0], key[1]]));
            first_two[bit / 64] |= 1 << (bit % 64);
        }
        Self {
            first_two,
            count: by_prefix.values().map(Vec::len).sum(),
            by_prefix,
        }
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Every offset in `data` where a watched key starts.
    pub fn hits(&self, data: &[u8]) -> Vec<usize> {
        let mut found = Vec::new();
        if data.len() < 32 || self.is_empty() {
            return found;
        }
        for at in 0..=data.len() - 32 {
            let bit = usize::from(u16::from_le_bytes([data[at], data[at + 1]]));
            if self.first_two[bit / 64] & (1 << (bit % 64)) == 0 {
                continue;
            }
            let head = u64::from_le_bytes(data[at..at + 8].try_into().expect("8 bytes"));
            let Some(keys) = self.by_prefix.get(&head) else {
                continue;
            };
            if keys.iter().any(|key| data[at..at + 32] == key[..]) {
                found.push(at);
            }
        }
        found
    }
}

fn prefix(key: &[u8; 32]) -> u64 {
    u64::from_le_bytes(key[..8].try_into().expect("8 bytes"))
}

/// The transactions that may hold the key found at `hit` in `data`, read
/// whole from `data`. A candidate is kept only if it parses to its end inside
/// `data`, its signature count agrees with its header, and its key list puts
/// a key at exactly `hit`.
pub fn locate(data: &[u8], hit: usize) -> Vec<Transaction> {
    let mut found: Vec<Transaction> = Vec::new();
    let mut keep = |start: usize, keys_at: usize| {
        let Ok(transaction) = wire::transaction_at(data, start) else {
            return;
        };
        let index = (hit - keys_at) / 32;
        let holds_hit = (hit - keys_at).is_multiple_of(32)
            && transaction
                .keys
                .get(index)
                .is_some_and(|key| key[..] == data[hit..hit + 32]);
        if holds_hit && !found.iter().any(|f| f.signature == transaction.signature) {
            found.push(transaction);
        }
    };
    // Legacy and v0: count, signatures, [0x80], 3 header bytes, key count
    // (one byte: fewer than 128 keys), keys.
    for signatures in 1..=SIGNATURES_MAX {
        for versioned in [false, true] {
            let keys_offset = 1 + 64 * signatures + usize::from(versioned) + 3 + 1;
            for before in 0..KEYS_BEFORE_MAX {
                let Some(start) = hit.checked_sub(keys_offset + 32 * before) else {
                    break;
                };
                if usize::from(data[start]) != signatures {
                    continue;
                }
                let message = start + 1 + 64 * signatures;
                let header = message + usize::from(versioned);
                if versioned && data[message] != 0x80 {
                    continue;
                }
                if usize::from(data[header]) != signatures || data[header + 3] as usize <= before {
                    continue;
                }
                keep(start, header + 4);
            }
        }
    }
    // v1: 0x81, 3 header bytes, config mask, blockhash, two counts, keys.
    const V1_KEYS_OFFSET: usize = 1 + 3 + 4 + 32 + 1 + 1;
    for before in 0..KEYS_BEFORE_MAX {
        let Some(start) = hit.checked_sub(V1_KEYS_OFFSET + 32 * before) else {
            break;
        };
        if data[start] == 0x81 && data[start + V1_KEYS_OFFSET - 1] as usize > before {
            keep(start, start + V1_KEYS_OFFSET);
        }
    }
    found
}

/// Whether `transaction`, read from `bytes`, carries its fee payer's valid
/// signature over its message: what makes a candidate found inside shreds a
/// transaction someone signed, not bytes that happened to parse.
pub fn verified(bytes: &[u8], transaction: &Transaction) -> bool {
    verified_at(bytes, 0, transaction)
}

/// [`verified`] for `bytes` that start at `offset` of what `transaction`
/// was read from: a transaction's own bytes, kept apart from its data set.
pub fn verified_at(bytes: &[u8], offset: usize, transaction: &Transaction) -> bool {
    let Some(payer) = transaction.keys.first() else {
        return false;
    };
    let Some(message) = message_at(bytes, offset, transaction) else {
        return false;
    };
    signed(payer, &transaction.signature, message)
}

/// The bytes `transaction`'s signature covers, read from `bytes` that start
/// at `offset` of what it was read from; `None` if they aren't all there.
pub fn message_at<'b>(
    bytes: &'b [u8],
    offset: usize,
    transaction: &Transaction,
) -> Option<&'b [u8]> {
    let start = transaction.message.start.checked_sub(offset)?;
    let end = transaction.message.end.checked_sub(offset)?;
    bytes.get(start..end)
}

/// Whether `signature` is `payer`'s over `message`, by the strict rules
/// the runtime's own signature checks use.
pub fn signed(payer: &[u8; 32], signature: &[u8; 64], message: &[u8]) -> bool {
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(payer) else {
        return false;
    };
    let signature = ed25519_dalek::Signature::from_bytes(signature);
    key.verify_strict(message, &signature).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::tests::{transaction_bytes, transaction_v1_bytes};

    #[test]
    fn a_whole_transaction_is_found_from_its_key_amid_other_bytes() {
        let program = [42u8; 32];
        let keys = Keys::new(&[program]);
        for transaction in [
            transaction_bytes(0xA1, &[[4; 32], program, [5; 32]], false),
            transaction_bytes(0xA2, &[program], true),
            transaction_v1_bytes(0xA3, &[[8; 32], [9; 32], program]),
        ] {
            // Noise before and after, as other transactions would be.
            let mut data = vec![0xEEu8; 37];
            let start = data.len();
            data.extend(&transaction);
            data.extend(vec![0x11u8; 50]);
            let hits = keys.hits(&data);
            assert_eq!(hits.len(), 1);
            let found = locate(&data, hits[0]);
            assert_eq!(found.len(), 1, "one candidate survives");
            assert_eq!(found[0].end, start + transaction.len());
        }
    }

    /// Scans a shred's worth of random bytes holding one key, for 5 and for
    /// 500 watched keys. Run with `cargo test --release -p mtx-shredtap
    /// scan_cost -- --ignored --nocapture`: debug timings mean nothing.
    #[test]
    #[ignore = "a benchmark: run it in release"]
    fn scan_cost() {
        const ROUNDS: u32 = 20_000;
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut data: Vec<u8> = (0..963).map(|_| next() as u8).collect();
        for watched in [5usize, 500] {
            let keys: Vec<[u8; 32]> = (0..watched)
                .map(|_| std::array::from_fn(|_| next() as u8))
                .collect();
            data[400..432].copy_from_slice(&keys[watched / 2]);
            let keys = Keys::new(&keys);
            let started = std::time::Instant::now();
            let mut found = 0;
            for _ in 0..ROUNDS {
                found += std::hint::black_box(keys.hits(std::hint::black_box(&data))).len();
            }
            assert_eq!(found, ROUNDS as usize, "the one key, every round");
            println!(
                "{watched} keys: one 963-byte shred scanned in {:?}",
                started.elapsed() / ROUNDS
            );
        }
    }

    #[test]
    fn a_transaction_cut_by_the_shred_end_or_a_bare_key_finds_nothing() {
        let program = [42u8; 32];
        let keys = Keys::new(&[program]);
        let transaction = transaction_bytes(0xA1, &[program], false);
        let cut = &transaction[..transaction.len() - 1];
        assert!(locate(cut, keys.hits(cut)[0]).is_empty(), "cut at the end");
        let mut bare = vec![0u8; 200];
        bare[100..132].copy_from_slice(&program);
        assert!(
            locate(&bare, keys.hits(&bare)[0]).is_empty(),
            "a key alone isn't a transaction"
        );
    }
}
