//! Data sets from data shreds arriving in any order.
//!
//! A data set runs from the shred after the previous `DATA_COMPLETE` shred
//! (or the slot's first) to the next `DATA_COMPLETE` shred. Each shred keeps
//! its arrival time, so a transaction in a set is known as soon as every
//! shred from the set's start through the one holding its last byte has
//! arrived: what a decoder reading the set as it streams in would see.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::{shred::DataShred, wire};

/// Slots kept at once: a few seconds of ~210 ms slots, longer than a slot's
/// shreds keep arriving after its leader moves on.
pub const SLOTS_MAX: usize = 32;

/// One transaction of a complete data set, with when it could be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub slot: u64,
    pub transaction: wire::Transaction,
    /// Its bytes, as its signature signs them: `transaction`'s ranges index
    /// the data set, `raw` starts at `transaction.start`.
    pub raw: Vec<u8>,
    /// When every shred through the one holding its last byte had arrived.
    pub readable_ns: u64,
    /// When its whole data set had arrived: what a validator waits for.
    pub set_complete_ns: u64,
    /// When the slot's first data shred seen arrived.
    pub slot_first_ns: u64,
}

#[derive(Debug, Default)]
struct Slot {
    shreds: BTreeMap<u32, (u64, Vec<u8>, bool)>,
    /// The end indexes of the sets already handed out.
    emitted: BTreeSet<u32>,
    first_ns: u64,
}

/// The slots being reassembled.
#[derive(Debug, Default)]
pub struct Assembler {
    slots: BTreeMap<u64, Slot>,
    order: VecDeque<u64>,
    /// Data sets whose bytes didn't read.
    pub malformed: u64,
    /// Data sets complete and handed out.
    pub sets_complete: u64,
    /// Transactions decoded from them.
    pub transactions: u64,
}

impl Assembler {
    /// Take one data shred, its data and when it arrived, and return the
    /// transactions of every data set it completed.
    pub fn push(&mut self, shred: DataShred, data: &[u8], arrived_ns: u64) -> Vec<Decoded> {
        if !self.slots.contains_key(&shred.slot) {
            if self.order.len() == SLOTS_MAX {
                let oldest = self.order.pop_front().expect("a full queue has an oldest");
                self.slots.remove(&oldest);
            }
            self.order.push_back(shred.slot);
            self.slots.insert(
                shred.slot,
                Slot {
                    first_ns: arrived_ns,
                    ..Slot::default()
                },
            );
        }
        assert!(self.slots.len() <= SLOTS_MAX, "slots are bounded");
        let slot = self.slots.get_mut(&shred.slot).expect("inserted above");
        slot.first_ns = slot.first_ns.min(arrived_ns);
        // A duplicate keeps its first arrival.
        slot.shreds
            .entry(shred.index)
            .or_insert_with(|| (arrived_ns, data.to_vec(), shred.completes_set));
        let mut decoded = Vec::new();
        for (start, end) in complete_sets(slot) {
            slot.emitted.insert(end);
            self.sets_complete += 1;
            match read_set(shred.slot, slot, start, end) {
                Some(found) => {
                    self.transactions += found.len() as u64;
                    decoded.extend(found);
                }
                None => self.malformed += 1,
            }
        }
        decoded
    }
}

impl Assembler {
    /// The data of `index` and its neighbours that have arrived, joined
    /// into `out` (cleared first, its allocation reused): up to `around`
    /// shreds each side, stopping at the first gap. A transaction crossing
    /// a shred boundary is readable from it as soon as the shreds it spans
    /// are in, before its batch completes. `false`, `out` empty, when
    /// `index` itself isn't in.
    pub fn window_into(&self, slot: u64, index: u32, around: u32, out: &mut Vec<u8>) -> bool {
        out.clear();
        let Some(slot) = self.slots.get(&slot) else {
            return false;
        };
        if !slot.shreds.contains_key(&index) {
            return false;
        }
        let mut first = index;
        while first > index.saturating_sub(around) && slot.shreds.contains_key(&(first - 1)) {
            first -= 1;
        }
        let mut last = index;
        while last < index.saturating_add(around) && slot.shreds.contains_key(&(last + 1)) {
            last += 1;
        }
        assert!(last - first <= 2 * around, "a window is bounded");
        for i in first..=last {
            out.extend_from_slice(&slot.shreds[&i].1);
        }
        true
    }
}

/// The sets of `slot` whose shreds have all arrived and weren't handed out.
fn complete_sets(slot: &Slot) -> Vec<(u32, u32)> {
    let mut sets = Vec::new();
    let mut start = Some(0u32);
    let mut expected = 0u32;
    for (&index, &(_, _, completes)) in &slot.shreds {
        if index != expected {
            // A gap: the next set starts after a later complete shred.
            start = None;
        }
        expected = index + 1;
        if completes {
            if let Some(start) = start.filter(|_| !slot.emitted.contains(&index)) {
                sets.push((start, index));
            }
            start = Some(index + 1);
        }
    }
    sets
}

fn read_set(slot_number: u64, slot: &Slot, start: u32, end: u32) -> Option<Vec<Decoded>> {
    let mut bytes = Vec::new();
    // Each shred's last byte offset in the set, and the latest arrival
    // through it.
    let mut through = Vec::with_capacity(usize::try_from(end - start + 1).ok()?);
    let mut latest = 0u64;
    for index in start..=end {
        let (arrived, data, _) = slot.shreds.get(&index)?;
        bytes.extend_from_slice(data);
        latest = latest.max(*arrived);
        through.push((bytes.len(), latest));
    }
    let set_complete_ns = latest;
    let transactions = wire::transactions(&bytes).ok()?;
    Some(
        transactions
            .into_iter()
            .map(|transaction| {
                let at = through.partition_point(|(ends, _)| *ends < transaction.end);
                let readable_ns = through.get(at).map_or(set_complete_ns, |(_, ns)| *ns);
                assert!(
                    readable_ns <= set_complete_ns,
                    "a part arrives by the whole"
                );
                Decoded {
                    slot: slot_number,
                    raw: bytes[transaction.start..transaction.end].to_vec(),
                    transaction,
                    readable_ns,
                    set_complete_ns,
                    slot_first_ns: slot.first_ns,
                }
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        shred::{parse, synthetic},
        wire::tests::{data_set, transaction_bytes},
    };

    fn push(assembler: &mut Assembler, packet: &[u8], at: u64) -> Vec<Decoded> {
        let shred = parse(packet).unwrap();
        assembler.push(shred, &packet[shred.data_start..shred.data_end], at)
    }

    #[test]
    fn a_set_split_over_shreds_out_of_order_tells_each_transaction_when_readable() {
        let first = transaction_bytes(1, &[[4; 32]], false);
        let second = transaction_bytes(2, &[[5; 32]], false);
        let bytes = data_set(&[first.clone(), second]);
        // Cut after the first transaction's last byte: two shreds.
        let cut = 8 + 8 + 32 + 8 + first.len();
        let (a, b) = bytes.split_at(cut);
        let mut assembler = Assembler::default();
        // The second shred arrives first; nothing is complete yet.
        assert!(push(&mut assembler, &synthetic(9, 1, true, b), 300).is_empty());
        let decoded = push(&mut assembler, &synthetic(9, 0, false, a), 100);
        assert_eq!(decoded.len(), 2);
        assert_eq!(
            decoded[0].readable_ns, 100,
            "its bytes were all in the first shred"
        );
        assert_eq!(decoded[1].readable_ns, 300);
        assert!(
            decoded
                .iter()
                .all(|d| d.set_complete_ns == 300 && d.slot_first_ns == 100)
        );
        // A duplicate completes nothing again.
        assert!(push(&mut assembler, &synthetic(9, 0, false, a), 400).is_empty());
    }

    #[test]
    fn a_set_waits_for_its_start_and_old_slots_are_dropped() {
        let bytes = data_set(&[transaction_bytes(1, &[[4; 32]], false)]);
        let (head, tail) = bytes.split_at(40);
        let mut assembler = Assembler::default();
        // 5 ends a set that starts after 3: unknown until 3 arrives.
        assert!(push(&mut assembler, &synthetic(9, 5, true, tail), 10).is_empty());
        assert!(push(&mut assembler, &synthetic(9, 4, false, head), 11).is_empty());
        // 3 ends a set whose start (0..=2) never came: only 4..=5 completes.
        let decoded = push(&mut assembler, &synthetic(9, 3, true, &bytes), 12);
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            (decoded[0].readable_ns, decoded[0].set_complete_ns),
            (11, 11)
        );
        assert_eq!(decoded[0].slot_first_ns, 10);
        for slot in 100..100 + SLOTS_MAX as u64 + 5 {
            push(&mut assembler, &synthetic(slot, 0, true, &bytes), slot);
        }
        assert_eq!(assembler.slots.len(), SLOTS_MAX);
        assert!(!assembler.slots.contains_key(&9), "the oldest slots leave");
    }
}
