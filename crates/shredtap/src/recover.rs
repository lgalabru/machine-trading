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
    pub fn push(&mut self, packet: &[u8]) -> Rebuild {
        let Some(shard) = shard(packet) else {
            return Rebuild::none();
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
            return Rebuild::none();
        }
        if let Some(counts) = shard.counts {
            if batch.counts.is_some_and(|known| known != counts) {
                return Rebuild::none();
            }
            batch.counts = Some(counts);
        }
        if batch
            .shards
            .values()
            .next()
            .is_some_and(|first| first.len() != shard.bytes.len())
        {
            return Rebuild::none();
        }
        batch
            .shards
            .entry(shard.position)
            .or_insert_with(|| shard.bytes.to_vec());
        let Some((data, parity)) = batch.counts else {
            return Rebuild::none();
        };
        let held = batch.shards.keys().filter(|p| **p < data + parity).count();
        let missing: Vec<usize> = (0..data)
            .filter(|p| !batch.shards.contains_key(p))
            .collect();
        if missing.is_empty() {
            batch.done = true;
            batch.shards.clear();
            return Rebuild::none();
        }
        if held < data {
            return Rebuild::none();
        }
        let codec = match self.codecs.entry((data, parity)) {
            std::collections::hash_map::Entry::Occupied(codec) => codec.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => match ReedSolomon::new(data, parity)
            {
                Ok(codec) => slot.insert(codec),
                Err(_) => {
                    self.failed += 1;
                    return Rebuild::none();
                }
            },
        };
        // The codec rebuilds from the first `data` shards present, in place
        // order: those are the sources, the rest unused.
        let sources: Vec<(usize, Vec<u8>)> = (0..data + parity)
            .filter_map(|p| batch.shards.remove(&p).map(|bytes| (p, bytes)))
            .take(data)
            .collect();
        batch.done = true;
        batch.shards.clear();
        assert_eq!(sources.len(), data, "enough shards were held");
        let Some(coefficients) = decode_rows(codec, data, parity, &sources, &missing) else {
            self.failed += 1;
            return Rebuild::none();
        };
        Rebuild {
            slot: key.0,
            fec_set_index: key.1,
            missing,
            coefficients,
            sources: sources.into_iter().map(|(_, bytes)| bytes).collect(),
            next: 0,
            rebuilt: 0,
            inconsistent: 0,
        }
    }

    /// Count what `rebuild` produced, once it is done: rebuilt shreds and
    /// those dropped as inconsistent.
    pub fn tally(&mut self, rebuild: &Rebuild) {
        self.rebuilt += rebuild.rebuilt;
        self.inconsistent += rebuild.inconsistent;
    }
}

/// Each missing data shard as a combination of the source shards: row `r`
/// holds, for the `r`-th of `missing`, one GF(2^8) coefficient per source.
/// Reed-Solomon recovery is linear in the shards, so the codec rebuilding
/// one-byte "shards" that are unit vectors (source `j` is 1 at byte `j`,
/// 0 elsewhere) returns exactly those coefficients: the same decode matrix
/// it would apply to the whole batch, from the same sources, without
/// rebuilding any shard yet. `None` when the codec refuses the pattern.
fn decode_rows(
    codec: &ReedSolomon,
    data: usize,
    parity: usize,
    sources: &[(usize, Vec<u8>)],
    missing: &[usize],
) -> Option<Vec<Vec<u8>>> {
    assert_eq!(sources.len(), data, "one source per data shard");
    let mut probes: Vec<Option<Vec<u8>>> = vec![None; data + parity];
    for (j, (position, _)) in sources.iter().enumerate() {
        let mut unit = vec![0_u8; data];
        unit[j] = 1;
        probes[*position] = Some(unit);
    }
    codec.reconstruct_data(&mut probes).ok()?;
    missing
        .iter()
        .map(|&p| probes[p].take())
        .collect::<Option<Vec<_>>>()
}

/// A batch's missing data shreds, rebuilt one at a time in index order,
/// each from the batch's sources and its own decode row: a reader searches
/// each as it comes, rather than waiting for the whole batch.
#[derive(Debug, Default)]
pub struct Rebuild {
    slot: u64,
    fec_set_index: u32,
    /// The missing data positions, ascending.
    missing: Vec<usize>,
    /// One decode row per missing position.
    coefficients: Vec<Vec<u8>>,
    /// The shards rebuilt from, as many as the batch's data shards.
    sources: Vec<Vec<u8>>,
    next: usize,
    rebuilt: u64,
    inconsistent: u64,
}

impl Rebuild {
    fn none() -> Self {
        Self::default()
    }

    /// Data shreds still to rebuild.
    pub fn remaining(&self) -> usize {
        self.missing.len() - self.next
    }

    /// The next missing data shred, as a packet the shred parser reads (its
    /// signature zeroed); `None` once all are rebuilt. A rebuilt shred that
    /// doesn't name the slot and index it was rebuilt for is dropped,
    /// counted: the shards weren't one batch's.
    pub fn next_shred(&mut self) -> Option<Vec<u8>> {
        assert_eq!(self.missing.len(), self.coefficients.len(), "a row a shard");
        while self.next < self.missing.len() {
            let at = self.next;
            self.next += 1;
            let len = self.sources[0].len();
            let mut packet = vec![0u8; SIGNATURE_BYTES + len];
            let shard = &mut packet[SIGNATURE_BYTES..];
            for (coefficient, source) in self.coefficients[at].iter().zip(&self.sources) {
                reed_solomon_erasure::galois_8::mul_slice_xor(*coefficient, source, shard);
            }
            let expected_index = u64::from(self.fec_set_index) + self.missing[at] as u64;
            match crate::shred::parse(&packet) {
                Ok(shred)
                    if shred.slot == self.slot && u64::from(shred.index) == expected_index =>
                {
                    self.rebuilt += 1;
                    return Some(packet);
                }
                _ => self.inconsistent += 1,
            }
        }
        None
    }

    /// Every remaining shred at once: for a caller that searches the whole
    /// batch together.
    pub fn all(&mut self) -> Vec<Vec<u8>> {
        let mut rebuilt = Vec::with_capacity(self.remaining());
        while let Some(packet) = self.next_shred() {
            rebuilt.push(packet);
        }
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
            assert!(recovery.push(packet).all().is_empty());
        }
        // The fourth shard rebuilds data shreds 1 and 3, byte for byte.
        let mut rebuild = recovery.push(&parity[3]);
        assert_eq!(rebuild.remaining(), 2);
        let rebuilt = rebuild.all();
        recovery.tally(&rebuild);
        assert_eq!(rebuilt.len(), 2);
        assert_eq!(rebuilt[0][..], data[1][..rebuilt[0].len()]);
        assert_eq!(rebuilt[1][..], data[3][..rebuilt[1].len()]);
        let parsed = crate::shred::parse(&rebuilt[0]).unwrap();
        assert_eq!((parsed.slot, parsed.index), (9, 33));
        assert_eq!(&rebuilt[0][parsed.data_start..parsed.data_end], &[1, 7, 7]);
        // The batch is done: late shards rebuild nothing again.
        assert!(recovery.push(&parity[0]).all().is_empty());
        assert_eq!(recovery.rebuilt, 2);
    }

    /// A fixed-seed generator: the same patterns every run.
    fn rng(seed: u64) -> impl FnMut() -> u64 {
        let mut state = seed | 1;
        move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        }
    }

    #[test]
    fn each_shard_decoded_alone_is_the_codecs_byte_for_byte() {
        let mut next = rng(0x5EED);
        for round in 0..300 {
            let data = 1 + (next() % 48) as usize;
            let parity = 1 + (next() % 48) as usize;
            let len = 1 + (next() % 300) as usize;
            let codec = ReedSolomon::new(data, parity).unwrap();
            let mut shards: Vec<Vec<u8>> = (0..data + parity)
                .map(|_| (0..len).map(|_| next() as u8).collect())
                .collect();
            codec.encode(&mut shards).unwrap();
            // Drop each shard with a probability of a third to two thirds.
            let keep_one_in = 2 + next() % 2;
            let present: Vec<bool> = (0..data + parity)
                .map(|_| !next().is_multiple_of(keep_one_in))
                .collect();
            let held = present.iter().filter(|p| **p).count();
            let missing: Vec<usize> = (0..data).filter(|p| !present[*p]).collect();
            let sources: Vec<(usize, Vec<u8>)> = (0..data + parity)
                .filter(|p| present[*p])
                .map(|p| (p, shards[p].clone()))
                .take(data)
                .collect();
            if held < data {
                // Not recoverable: the codec refuses, and so does a decode.
                let mut partial: Vec<Option<Vec<u8>>> = (0..data + parity)
                    .map(|p| present[p].then(|| shards[p].clone()))
                    .collect();
                assert!(
                    codec.reconstruct_data(&mut partial).is_err(),
                    "round {round}"
                );
                continue;
            }
            let rows = decode_rows(&codec, data, parity, &sources, &missing).expect("recoverable");
            for (row, &position) in rows.iter().zip(&missing) {
                let mut shard = vec![0_u8; len];
                for (coefficient, (_, source)) in row.iter().zip(&sources) {
                    reed_solomon_erasure::galois_8::mul_slice_xor(*coefficient, source, &mut shard);
                }
                assert_eq!(shard, shards[position], "round {round}: shard {position}");
            }
        }
    }

    #[test]
    fn a_batch_is_rebuilt_shred_by_shred_in_index_order() {
        let mut next = rng(0xBA7C4);
        for _ in 0..50 {
            // As much parity as data, or more: any half of the data rebuilds.
            let data_count = 2 + (next() % 30) as usize;
            let parity_count = data_count + (next() % 4) as usize;
            let (data, parity) = batch(11, 64, data_count, parity_count);
            let mut recovery = Recovery::default();
            // Every parity shred, and each data shred with probability one
            // half: enough to rebuild the rest.
            let arrived: Vec<bool> = (0..data_count).map(|_| next().is_multiple_of(2)).collect();
            for (packet, _) in data.iter().zip(&arrived).filter(|(_, a)| **a) {
                assert_eq!(recovery.push(packet).remaining(), 0);
            }
            let mut rebuild = Rebuild::none();
            for packet in &parity {
                let pushed = recovery.push(packet);
                if pushed.remaining() > 0 {
                    rebuild = pushed;
                }
            }
            let expected: Vec<usize> = (0..data_count).filter(|p| !arrived[*p]).collect();
            assert_eq!(rebuild.remaining(), expected.len());
            for position in expected {
                let packet = rebuild.next_shred().expect("the next missing shred");
                assert_eq!(
                    packet[..],
                    data[position][..packet.len()],
                    "in order, byte for byte"
                );
            }
            assert!(rebuild.next_shred().is_none());
            recovery.tally(&rebuild);
        }
    }

    #[test]
    fn a_rebuilt_shred_naming_another_place_is_dropped_and_counted() {
        let (data, parity) = batch(9, 32, 3, 3);
        let mut recovery = Recovery::default();
        recovery.push(&data[0]);
        // A parity shard of another batch's shape claims this one: the
        // rebuilt shreds won't name their places.
        let mut forged = parity[1].clone();
        let at = CODING_HEADERS_BYTES + 20;
        forged[at] ^= 0xFF;
        recovery.push(&forged);
        let mut rebuild = recovery.push(&parity[2]);
        let rebuilt = rebuild.all();
        recovery.tally(&rebuild);
        assert_eq!(
            rebuilt.len() as u64 + recovery.inconsistent,
            2,
            "every shred rebuilt or dropped"
        );
    }

    #[test]
    fn a_batch_whose_data_all_arrived_needs_no_rebuild_and_batches_are_bounded() {
        let (data, parity) = batch(9, 0, 4, 4);
        let mut recovery = Recovery::default();
        // Every data shred comes, then parity: nothing to rebuild.
        for packet in data.iter().chain(&parity) {
            assert!(recovery.push(packet).all().is_empty());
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
                rebuilt.extend(recovery.push(packet).all());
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

#[cfg(test)]
mod cost {
    use super::*;

    #[test]
    #[ignore = "a benchmark: run it in release"]
    fn decoding_shard_by_shard_against_the_whole_batch() {
        const ROUNDS: u32 = 2_000;
        let (data, parity, len) = (32, 32, 1_100);
        let codec = ReedSolomon::new(data, parity).unwrap();
        let mut shards: Vec<Vec<u8>> = (0..data + parity).map(|i| vec![i as u8; len]).collect();
        codec.encode(&mut shards).unwrap();
        for missing_count in [1, 4, 10, 20] {
            let missing: Vec<usize> = (0..missing_count).map(|i| i * 3 % data).collect();
            let started = std::time::Instant::now();
            for _ in 0..ROUNDS {
                let mut partial: Vec<Option<Vec<u8>>> = shards
                    .iter()
                    .enumerate()
                    .map(|(p, s)| (!missing.contains(&p)).then(|| s.clone()))
                    .collect();
                codec.reconstruct_data(&mut partial).unwrap();
                std::hint::black_box(partial);
            }
            let whole = started.elapsed() / ROUNDS;
            let (mut rows_time, mut first_time) =
                (std::time::Duration::ZERO, std::time::Duration::ZERO);
            for _ in 0..ROUNDS {
                let sources: Vec<(usize, Vec<u8>)> = (0..data + parity)
                    .filter(|p| !missing.contains(p))
                    .map(|p| (p, shards[p].clone()))
                    .take(data)
                    .collect();
                let mut sorted = missing.clone();
                sorted.sort_unstable();
                let started = std::time::Instant::now();
                let rows = decode_rows(&codec, data, parity, &sources, &sorted).unwrap();
                let mut first = None;
                for row in &rows {
                    let mut shard = vec![0_u8; len];
                    for (c, (_, source)) in row.iter().zip(&sources) {
                        reed_solomon_erasure::galois_8::mul_slice_xor(*c, source, &mut shard);
                    }
                    first.get_or_insert(started.elapsed());
                    std::hint::black_box(shard);
                }
                first_time += first.unwrap();
                rows_time += started.elapsed();
            }
            eprintln!(
                "RS missing {missing_count}: whole batch {whole:?}, shard by shard {:?}, first shard {:?}",
                rows_time / ROUNDS,
                first_time / ROUNDS
            );
        }
    }
}
