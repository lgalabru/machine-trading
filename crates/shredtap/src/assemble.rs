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
    /// transactions of every data set it completed: [`Assembler::insert`]
    /// then [`Assembler::completed`].
    pub fn push(&mut self, shred: DataShred, data: &[u8], arrived_ns: u64) -> Vec<Decoded> {
        if !self.insert(shred, data, arrived_ns) {
            return Vec::new();
        }
        self.completed(shred.slot, shred.index)
    }

    /// Keep one data shred, its data and when it arrived; whether it was
    /// new. A duplicate keeps its first arrival, and completes nothing. A
    /// reader can search the shreds it just kept before it decodes the
    /// sets they complete.
    pub fn insert(&mut self, shred: DataShred, data: &[u8], arrived_ns: u64) -> bool {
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
        if slot.shreds.contains_key(&shred.index) {
            return false;
        }
        slot.shreds.insert(
            shred.index,
            (arrived_ns, data.to_vec(), shred.completes_set),
        );
        true
    }

    /// The transactions of every data set the shred at `index` of `slot`
    /// completed, each set once.
    pub fn completed(&mut self, slot_number: u64, index: u32) -> Vec<Decoded> {
        let Some(slot) = self.slots.get_mut(&slot_number) else {
            return Vec::new();
        };
        let mut decoded = Vec::new();
        for (start, end) in completed_by(slot, index) {
            slot.emitted.insert(end);
            self.sets_complete += 1;
            match read_set(slot_number, slot, start, end) {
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
    /// The data of shred `index` of `slot`, if it arrived.
    pub fn data(&self, slot: u64, index: u32) -> Option<&[u8]> {
        self.slots
            .get(&slot)?
            .shreds
            .get(&index)
            .map(|(_, data, _)| data.as_slice())
    }

    /// The window around shred `index` ([`Assembler::span_into`] of it
    /// alone) joined into `out`, and where `index`'s own data starts in it.
    pub fn window_at(
        &self,
        slot: u64,
        index: u32,
        around: u32,
        out: &mut Vec<u8>,
    ) -> Option<usize> {
        self.span_into(slot, index, index, around, out)?;
        let shreds = &self.slots.get(&slot)?.shreds;
        let mut from = index;
        while from > index.saturating_sub(around) && shreds.contains_key(&(from - 1)) {
            from -= 1;
        }
        let before: usize = (from..index).map(|i| shreds[&i].1.len()).sum();
        assert!(before <= out.len(), "the shred lies inside its window");
        Some(before)
    }

    /// The data of the shreds from `first` through `last` and up to
    /// `around` more each side, as far as they have arrived without a gap,
    /// joined into `out` (cleared first, its allocation reused). A
    /// transaction crossing a shred boundary is readable from it as soon as
    /// the shreds it spans are in, before its batch completes. Returns the
    /// last index joined, short of `last` at a gap; `None`, `out` empty,
    /// when `first` itself isn't in.
    pub fn span_into(
        &self,
        slot: u64,
        first: u32,
        last: u32,
        around: u32,
        out: &mut Vec<u8>,
    ) -> Option<u32> {
        assert!(first <= last, "a span runs forward");
        out.clear();
        let slot = self.slots.get(&slot)?;
        slot.shreds.get(&first)?;
        let mut from = first;
        while from > first.saturating_sub(around) && slot.shreds.contains_key(&(from - 1)) {
            from -= 1;
        }
        let mut through = first;
        while through < last.saturating_add(around) && slot.shreds.contains_key(&(through + 1)) {
            through += 1;
        }
        assert!(
            through - from <= last - first + 2 * around,
            "a span is bounded"
        );
        for i in from..=through {
            out.extend_from_slice(&slot.shreds[&i].1);
        }
        Some(through)
    }
}

/// The sets of `slot` the arrival of `index` completed, not handed out
/// yet: the one holding it, and the one after it when it ends a set (that
/// set's start was unknown until it came). Only those can change, so this
/// reads the shreds of two sets, not the slot's.
fn completed_by(slot: &Slot, index: u32) -> Vec<(u32, u32)> {
    let ends_set = slot
        .shreds
        .get(&index)
        .is_some_and(|(_, _, completes)| *completes);
    let mut sets = Vec::with_capacity(2);
    for member in [
        Some(index),
        ends_set.then(|| index.checked_add(1)).flatten(),
    ]
    .into_iter()
    .flatten()
    {
        if let Some((start, end)) = set_holding(slot, member)
            && !slot.emitted.contains(&end)
        {
            sets.push((start, end));
        }
    }
    sets
}

/// The whole set holding `index`, if all its shreds have arrived: from
/// after the previous set's end (or the slot's first shred) to the next
/// shred that ends a set. Each step reads an arrived shred, so it takes at
/// most the slot's shreds.
fn set_holding(slot: &Slot, index: u32) -> Option<(u32, u32)> {
    let mut start = index;
    while start > 0 {
        let (_, _, ends_previous) = slot.shreds.get(&(start - 1))?;
        if *ends_previous {
            break;
        }
        start -= 1;
    }
    let mut end = index;
    loop {
        let (_, _, completes) = slot.shreds.get(&end)?;
        if *completes {
            break;
        }
        end = end.checked_add(1)?;
    }
    assert!(start <= index && index <= end, "the set holds its member");
    Some((start, end))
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

    /// Every complete set not handed out, reading the whole slot: what the
    /// assembler did before it read only the sets an arrival can change.
    fn complete_sets(slot: &Slot) -> Vec<(u32, u32)> {
        let mut sets = Vec::new();
        let mut start = Some(0u32);
        let mut expected = 0u32;
        for (&index, &(_, _, completes)) in &slot.shreds {
            if index != expected {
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

    #[test]
    fn an_arrival_completes_what_reading_the_whole_slot_would() {
        // A fixed-seed generator: shuffled arrivals over random set ends.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..200 {
            let count = 1 + (next() % 64) as u32;
            let ends: Vec<bool> = (0..count)
                .map(|i| i + 1 == count || next() % 5 == 0)
                .collect();
            let mut order: Vec<u32> = (0..count).collect();
            for i in (1..order.len()).rev() {
                order.swap(i, (next() % (i as u64 + 1)) as usize);
            }
            // Some shreds never come.
            order.retain(|_| next() % 10 != 0);
            let mut slot = Slot::default();
            for index in order {
                slot.shreds
                    .insert(index, (0, Vec::new(), ends[index as usize]));
                let mut expected = complete_sets(&slot);
                let mut got = completed_by(&slot, index);
                expected.sort_unstable();
                got.sort_unstable();
                assert_eq!(got, expected, "after {index} of {count}");
                slot.emitted.extend(got.iter().map(|(_, end)| *end));
            }
        }
    }

    #[test]
    fn a_span_joins_its_run_and_its_neighbours_up_to_a_gap() {
        let mut assembler = Assembler::default();
        for index in (0..10u32).filter(|index| *index != 6) {
            push(
                &mut assembler,
                &synthetic(9, index, false, &[index as u8; 3]),
                1,
            );
        }
        let mut out = vec![0xEE; 7];
        // 2 through 4, one more each side: 1 through 5.
        assert_eq!(assembler.span_into(9, 2, 4, 1, &mut out), Some(5));
        assert_eq!(out, [1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 5]);
        // The gap at 6 ends a span short of its last, and starts none.
        assert_eq!(assembler.span_into(9, 5, 9, 4, &mut out), Some(5));
        assert_eq!(assembler.span_into(9, 7, 9, 1, &mut out), Some(9));
        assert_eq!(out.first(), Some(&7), "nothing before the gap");
        assert_eq!(assembler.span_into(9, 6, 9, 1, &mut out), None);
        assert!(out.is_empty());
        assert_eq!(
            assembler.span_into(8, 0, 0, 1, &mut out),
            None,
            "no such slot"
        );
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
