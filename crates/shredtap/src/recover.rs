//! Data shreds rebuilt from an erasure batch's parity shreds.
//!
//! Turbine spreads an erasure batch's data and parity shreds over different
//! paths; a node far down the tree receives a share of each and rebuilds the
//! missing data shreds once any `num_data` of the batch's shreds arrived.
//! This module keeps each batch's erasure shards as they arrive and, the
//! moment enough are in, rebuilds the missing data shreds with Reed-Solomon,
//! dating them by the arrival that made the rebuild possible.
//!
//! The shard layout follows Agave 4.4.1's chained Merkle shreds
//! (`ledger/src/shred/merkle.rs`, Apache-2.0, Copyright Anza Maintainers):
//! a data shred's shard runs from its signature's end to the end of its
//! data capacity, a parity shred's from its coding headers' end over the
//! same length. Rebuilt shreds aren't checked against the batch's Merkle
//! root: this is a measurement and a prediction source, never state.

use std::collections::{BTreeMap, HashMap, VecDeque};

use reed_solomon_erasure::galois_8::ReedSolomon;

/// Batches kept at once: about 30 a slot over a few seconds of slots.
pub const BATCHES_MAX: usize = 1_024;
/// Shards one batch may have, data and parity: the Reed-Solomon field's.
pub const SHARDS_MAX: usize = 256;

const SIGNATURE_BYTES: usize = 64;
const DATA_HEADERS_BYTES: usize = 88;
const CODING_HEADERS_BYTES: usize = 89;
const DATA_PAYLOAD_BYTES: usize = 1_203;
const CODING_PAYLOAD_BYTES: usize = 1_228;
const MERKLE_ROOT_BYTES: usize = 32;
const MERKLE_PROOF_ENTRY_BYTES: usize = 20;

/// What a shred holds for its batch's erasure coding.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shard<'a> {
    slot: u64,
    fec_set_index: u32,
    /// Its place among the batch's shards: data first, then parity.
    position: usize,
    /// The batch's data and parity shred counts, if a parity shred.
    counts: Option<(usize, usize)>,
    bytes: &'a [u8],
}

/// A chained Merkle shred's erasure shard; `None` for anything else.
fn shard(packet: &[u8]) -> Option<Shard<'_>> {
    let variant = *packet.get(64)?;
    let proof = usize::from(variant & 0x0F) * MERKLE_PROOF_ENTRY_BYTES;
    let slot = u64::from_le_bytes(packet.get(65..73)?.try_into().ok()?);
    let index = u32::from_le_bytes(packet.get(73..77)?.try_into().ok()?);
    let fec_set_index = u32::from_le_bytes(packet.get(79..83)?.try_into().ok()?);
    match variant & 0xF0 {
        // Chained Merkle data, plain (0x90) or resigned (0xB0).
        high @ (0x90 | 0xB0) => {
            let resigned = if high == 0xB0 { SIGNATURE_BYTES } else { 0 };
            let capacity = DATA_PAYLOAD_BYTES
                .checked_sub(DATA_HEADERS_BYTES + MERKLE_ROOT_BYTES + proof + resigned)?;
            Some(Shard {
                slot,
                fec_set_index,
                position: usize::try_from(index.checked_sub(fec_set_index)?).ok()?,
                counts: None,
                bytes: packet.get(SIGNATURE_BYTES..DATA_HEADERS_BYTES + capacity)?,
            })
        }
        // Chained Merkle parity, plain (0x60) or resigned (0x70).
        high @ (0x60 | 0x70) => {
            let resigned = if high == 0x70 { SIGNATURE_BYTES } else { 0 };
            let capacity = CODING_PAYLOAD_BYTES
                .checked_sub(CODING_HEADERS_BYTES + MERKLE_ROOT_BYTES + proof + resigned)?;
            let read = |at: usize| {
                Some(usize::from(u16::from_le_bytes(
                    packet.get(at..at + 2)?.try_into().ok()?,
                )))
            };
            let (data, parity, position) = (read(83)?, read(85)?, read(87)?);
            if data == 0 || parity == 0 || data + parity > SHARDS_MAX || position >= parity {
                return None;
            }
            Some(Shard {
                slot,
                fec_set_index,
                position: data + position,
                counts: Some((data, parity)),
                bytes: packet.get(CODING_HEADERS_BYTES..CODING_HEADERS_BYTES + capacity)?,
            })
        }
        _ => None,
    }
}

#[derive(Debug, Default)]
struct Batch {
    counts: Option<(usize, usize)>,
    shards: BTreeMap<usize, Vec<u8>>,
    /// Rebuilt, or every data shred arrived: nothing more to do.
    done: bool,
}

/// The erasure batches being collected.
#[derive(Debug, Default)]
pub struct Recovery {
    batches: HashMap<(u64, u32), Batch>,
    order: VecDeque<(u64, u32)>,
    codecs: HashMap<(usize, usize), ReedSolomon>,
    /// Data shreds rebuilt.
    pub rebuilt: u64,
    /// Rebuilds the shards didn't allow (inconsistent lengths or counts).
    pub failed: u64,
    /// Rebuilt shreds whose headers didn't match their place: dropped.
    pub inconsistent: u64,
}

impl Recovery {
    /// Take one shred, and return the data shreds it made available: itself
    /// if a data shred, and any its batch could now rebuild, each as a packet
    /// the shred parser reads (its signature zeroed).
    pub fn push(&mut self, packet: &[u8]) -> Vec<Vec<u8>> {
        let Some(shard) = shard(packet) else {
            return Vec::new();
        };
        let key = (shard.slot, shard.fec_set_index);
        if !self.batches.contains_key(&key) {
            if self.order.len() == BATCHES_MAX {
                let oldest = self.order.pop_front().expect("a full queue has an oldest");
                self.batches.remove(&oldest);
            }
            self.order.push_back(key);
        }
        let batch = self.batches.entry(key).or_default();
        assert!(self.order.len() <= BATCHES_MAX, "batches are bounded");
        if batch.done || shard.position >= SHARDS_MAX {
            return Vec::new();
        }
        if let Some(counts) = shard.counts {
            if batch.counts.is_some_and(|known| known != counts) {
                return Vec::new();
            }
            batch.counts = Some(counts);
        }
        if batch
            .shards
            .values()
            .next()
            .is_some_and(|first| first.len() != shard.bytes.len())
        {
            return Vec::new();
        }
        batch
            .shards
            .entry(shard.position)
            .or_insert_with(|| shard.bytes.to_vec());
        let Some((data, parity)) = batch.counts else {
            return Vec::new();
        };
        let held = batch.shards.keys().filter(|p| **p < data + parity).count();
        let missing: Vec<usize> = (0..data)
            .filter(|p| !batch.shards.contains_key(p))
            .collect();
        if missing.is_empty() {
            batch.done = true;
            batch.shards.clear();
            return Vec::new();
        }
        if held < data {
            return Vec::new();
        }
        let codec = match self.codecs.entry((data, parity)) {
            std::collections::hash_map::Entry::Occupied(codec) => codec.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => match ReedSolomon::new(data, parity)
            {
                Ok(codec) => slot.insert(codec),
                Err(_) => {
                    self.failed += 1;
                    return Vec::new();
                }
            },
        };
        let mut shards: Vec<Option<Vec<u8>>> = (0..data + parity)
            .map(|p| batch.shards.remove(&p))
            .collect();
        batch.done = true;
        batch.shards.clear();
        if codec.reconstruct_data(&mut shards).is_err() {
            self.failed += 1;
            return Vec::new();
        }
        let mut rebuilt = Vec::with_capacity(missing.len());
        for p in missing {
            let Some(bytes) = shards[p].take() else {
                continue;
            };
            let mut packet = vec![0u8; SIGNATURE_BYTES];
            packet.extend_from_slice(&bytes);
            // A rebuilt shred names the slot and index it was rebuilt for, or
            // the shards weren't one batch's: it is dropped, not trusted.
            let expected_index = u64::from(key.1) + p as u64;
            match crate::shred::parse(&packet) {
                Ok(shred) if shred.slot == key.0 && u64::from(shred.index) == expected_index => {
                    rebuilt.push(packet);
                }
                _ => self.inconsistent += 1,
            }
        }
        self.rebuilt += rebuilt.len() as u64;
        rebuilt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A batch of `data` data shreds and `parity` parity shreds, encoded with
    /// the same codec, laid out as chained Merkle shreds with no proof.
    fn batch(slot: u64, fec: u32, data: usize, parity: usize) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let shard_bytes = DATA_PAYLOAD_BYTES - DATA_HEADERS_BYTES - MERKLE_ROOT_BYTES
            + DATA_HEADERS_BYTES
            - SIGNATURE_BYTES;
        let mut shards: Vec<Vec<u8>> = (0..data)
            .map(|i| {
                // The shard starts at the variant byte: a data shred's headers.
                let mut shard = vec![0u8; shard_bytes];
                shard[0] = 0x90;
                shard[1..9].copy_from_slice(&slot.to_le_bytes());
                shard[9..13].copy_from_slice(&(fec + i as u32).to_le_bytes());
                shard[15..19].copy_from_slice(&fec.to_le_bytes());
                shard[22..24].copy_from_slice(&(88u16 + 3).to_le_bytes());
                shard[24..27].copy_from_slice(&[i as u8, 7, 7]);
                shard
            })
            .collect();
        shards.extend((0..parity).map(|_| vec![0u8; shard_bytes]));
        ReedSolomon::new(data, parity)
            .unwrap()
            .encode(&mut shards)
            .unwrap();
        let data_packets = shards[..data]
            .iter()
            .map(|shard| {
                let mut packet = vec![0u8; SIGNATURE_BYTES];
                packet.extend(shard);
                packet.resize(DATA_PAYLOAD_BYTES, 0);
                packet
            })
            .collect();
        let parity_packets = shards[data..]
            .iter()
            .enumerate()
            .map(|(position, shard)| {
                let mut packet = vec![0u8; CODING_HEADERS_BYTES];
                packet[64] = 0x60;
                packet[65..73].copy_from_slice(&slot.to_le_bytes());
                packet[73..77].copy_from_slice(&(fec + position as u32).to_le_bytes());
                packet[79..83].copy_from_slice(&fec.to_le_bytes());
                packet[83..85].copy_from_slice(&(data as u16).to_le_bytes());
                packet[85..87].copy_from_slice(&(parity as u16).to_le_bytes());
                packet[87..89].copy_from_slice(&(position as u16).to_le_bytes());
                packet.extend(shard);
                packet.resize(CODING_PAYLOAD_BYTES, 0);
                packet
            })
            .collect();
        (data_packets, parity_packets)
    }

    #[test]
    fn missing_data_shreds_are_rebuilt_once_enough_shards_arrived() {
        let (data, parity) = batch(9, 32, 4, 4);
        let mut recovery = Recovery::default();
        // Two data shreds and one parity shred: three of the four needed.
        for packet in [&data[0], &data[2], &parity[1]] {
            assert!(recovery.push(packet).is_empty());
        }
        // The fourth shard rebuilds data shreds 1 and 3, byte for byte.
        let rebuilt = recovery.push(&parity[3]);
        assert_eq!(rebuilt.len(), 2);
        assert_eq!(rebuilt[0][..], data[1][..rebuilt[0].len()]);
        assert_eq!(rebuilt[1][..], data[3][..rebuilt[1].len()]);
        let parsed = crate::shred::parse(&rebuilt[0]).unwrap();
        assert_eq!((parsed.slot, parsed.index), (9, 33));
        assert_eq!(&rebuilt[0][parsed.data_start..parsed.data_end], &[1, 7, 7]);
        // The batch is done: late shards rebuild nothing again.
        assert!(recovery.push(&parity[0]).is_empty());
        assert_eq!(recovery.rebuilt, 2);
    }

    #[test]
    fn a_batch_whose_data_all_arrived_needs_no_rebuild_and_batches_are_bounded() {
        let (data, parity) = batch(9, 0, 4, 4);
        let mut recovery = Recovery::default();
        // Every data shred comes, then parity: nothing to rebuild.
        for packet in data.iter().chain(&parity) {
            assert!(recovery.push(packet).is_empty());
        }
        assert_eq!(recovery.rebuilt, 0);
        for slot in 0..BATCHES_MAX as u64 + 3 {
            recovery.push(&batch(100 + slot, 0, 2, 2).1[0]);
        }
        assert_eq!(recovery.batches.len(), BATCHES_MAX);
    }
}

/// Real shreds: hide received data shreds, rebuild them, compare.
#[cfg(test)]
mod captured {
    use super::*;

    #[test]
    #[ignore = "needs a capture: MTX_SHREDTAP_DUMP=<dump file>"]
    fn rebuilt_shreds_match_the_ones_that_arrived() {
        let path = std::env::var("MTX_SHREDTAP_DUMP").expect("a dump");
        let bytes = std::fs::read(path).unwrap();
        let mut batches: HashMap<(u64, u32), Vec<Vec<u8>>> = HashMap::new();
        let mut at = 0;
        while at + 10 <= bytes.len() {
            let len = usize::from(u16::from_le_bytes([bytes[at + 8], bytes[at + 9]]));
            let packet = bytes[at + 10..at + 10 + len].to_vec();
            at += 10 + len;
            if let Some(shard) = shard(&packet) {
                batches
                    .entry((shard.slot, shard.fec_set_index))
                    .or_default()
                    .push(packet);
            }
        }
        let (mut checked, mut mismatched) = (0, 0);
        for packets in batches.values() {
            let shards: Vec<Shard<'_>> = packets.iter().filter_map(|p| shard(p)).collect();
            let Some((data, _)) = shards.iter().find_map(|s| s.counts) else {
                continue;
            };
            let datas: BTreeMap<usize, &[u8]> = shards
                .iter()
                .filter(|s| s.counts.is_none())
                .map(|s| (s.position, s.bytes))
                .collect();
            let held: std::collections::BTreeSet<usize> =
                shards.iter().map(|s| s.position).collect();
            let Some(&hidden) = datas.keys().next() else {
                continue;
            };
            if held.len() <= data {
                continue;
            }
            // Hide one data shred that arrived; feed everything else.
            let mut recovery = Recovery::default();
            let mut rebuilt = Vec::new();
            for packet in packets {
                let s = shard(packet).unwrap();
                if s.counts.is_none() && s.position == hidden {
                    continue;
                }
                rebuilt.extend(recovery.push(packet));
            }
            for packet in rebuilt.into_iter().filter(|p| {
                let parsed = crate::shred::parse(p).unwrap();
                datas.contains_key(&((parsed.index - shards[0].fec_set_index) as usize))
            }) {
                let parsed = crate::shred::parse(&packet).unwrap();
                let position = (parsed.index - shards[0].fec_set_index) as usize;
                checked += 1;
                if &packet[SIGNATURE_BYTES..] != datas[&position] {
                    mismatched += 1;
                }
            }
        }
        eprintln!("checked {checked}, mismatched {mismatched}");
        assert!(checked > 0);
        assert_eq!(mismatched, 0);
    }
}
