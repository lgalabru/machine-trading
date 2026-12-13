//! Who trades SPCX, and since when: every transaction on the market's
//! account, its signer, and the slot each signer first traded at. Its own
//! key is left out. The reads themselves are `chain::read_tape`'s.
//!
//! The tape remembers where it has read to rather than every signature it
//! read: the newest slot it took transactions from, and the signatures of
//! that slot. Signatures come newest first and a slot's are all listed once
//! it is confirmed, so anything older than that slot was read before.

use mtx_kit::prelude::*;

/// The most signers it keeps: the family's takers are about ten wallets.
const SIGNERS_MAX: usize = 64;
/// The most signatures of one slot it remembers as read: a slot holds a
/// few of the market's transactions.
const CURSOR_SIGNATURES_MAX: usize = 64;

/// A signature, by a 64-bit hash of its text: enough to tell a slot's few
/// transactions apart.
pub fn signature_id(text: &str) -> u64 {
    // FNV-1a.
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tape {
    own: Option<Address>,
    /// The newest slot read from, and the signatures read at it.
    cursor_slot: Option<u64>,
    cursor: [Option<u64>; CURSOR_SIGNATURES_MAX],
    /// Each signer, and the slot of its first transaction on the market.
    first_slot: [(Address, u64); SIGNERS_MAX],
    signers: usize,
}

impl Default for Tape {
    fn default() -> Self {
        Tape {
            own: None,
            cursor_slot: None,
            cursor: [None; CURSOR_SIGNATURES_MAX],
            first_slot: [(Address::default(), 0); SIGNERS_MAX],
            signers: 0,
        }
    }
}

impl Tape {
    pub fn new(own: Option<Address>) -> Self {
        Self {
            own,
            ..Self::default()
        }
    }

    /// Whether the signature `id`, at `slot`, is one it hasn't read.
    pub fn is_unread(&self, slot: u64, id: u64) -> bool {
        match self.cursor_slot {
            None => true,
            Some(cursor) if slot > cursor => true,
            Some(cursor) if slot == cursor => !self.cursor.contains(&Some(id)),
            Some(_) => false,
        }
    }

    /// Record a transaction read: its signature and its signer, if it has
    /// one. A signer seen before keeps its first slot.
    pub fn record(&mut self, slot: u64, id: u64, signer: Option<Address>) {
        if self.cursor_slot != Some(slot) {
            self.cursor_slot = Some(slot);
            self.cursor = [None; CURSOR_SIGNATURES_MAX];
        }
        if let Some(free) = self.cursor.iter_mut().find(|s| s.is_none()) {
            *free = Some(id);
        }
        let Some(signer) = signer else { return };
        if Some(signer) == self.own
            || self.first_slot[..self.signers]
                .iter()
                .any(|(s, _)| *s == signer)
        {
            return;
        }
        if self.signers < SIGNERS_MAX {
            self.first_slot[self.signers] = (signer, slot);
            self.signers += 1;
        }
    }

    /// The signers whose first trade came at `from_slot` or later, at most
    /// `most` of them, earliest first.
    pub fn late(&self, from_slot: u64, most: usize) -> Vec<Address> {
        let mut late: Vec<(u64, Address)> = self.first_slot[..self.signers]
            .iter()
            .filter(|(_, slot)| *slot >= from_slot)
            .map(|(signer, slot)| (*slot, *signer))
            .collect();
        late.sort();
        late.into_iter().take(most).map(|(_, s)| s).collect()
    }

    pub fn holds(&self) -> bool {
        self.signers <= SIGNERS_MAX
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_signers_are_the_ones_first_seen_late() {
        let mut tape = Tape::new(Some(Address([9; 32])));
        let (early, late) = (Address([1; 32]), Address([2; 32]));
        tape.record(100, 1, Some(early));
        tape.record(560, 2, Some(late));
        tape.record(570, 3, Some(early));
        tape.record(571, 4, Some(Address([9; 32])));
        assert_eq!(tape.late(550, 8), vec![late]);
        assert_eq!(tape.late(0, 8).len(), 2, "its own key is left out");
        assert!(tape.late(600, 8).is_empty());
    }

    #[test]
    fn what_was_read_isnt_read_again() {
        let mut tape = Tape::default();
        tape.record(10, 1, None);
        assert!(!tape.is_unread(10, 1));
        assert!(tape.is_unread(10, 2), "the same slot, another signature");
        assert!(!tape.is_unread(9, 3), "older than the cursor");
        assert!(tape.is_unread(11, 4));
        assert_ne!(signature_id("a"), signature_id("b"));
    }
}
