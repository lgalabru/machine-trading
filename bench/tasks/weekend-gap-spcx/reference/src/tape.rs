//! Who trades SPCX, and since when: every transaction on the market's
//! account (its signatures, read as a feed), its signer (the transaction,
//! read in the next round), and the slot each signer first traded at. Its
//! own key is left out.
//!
//! The tape remembers where it has read to rather than every signature it
//! read: the newest slot it took transactions from, and the signatures of
//! that slot. Signatures come newest first and a slot's are all listed once
//! it is confirmed, so anything older than that slot was read before.

use mtx_kit::prelude::*;

/// The most signatures one read lists: more than a step's transactions.
pub const SIGNATURES_PER_READ: usize = 100;
/// The most signers it keeps: the family's takers are about ten wallets.
const SIGNERS_MAX: usize = 64;
/// The most signatures of one slot it remembers as read: a slot holds a
/// few of the market's transactions.
const CURSOR_SIGNATURES_MAX: usize = 64;

/// A market's signatures, and the transactions they name.
pub type MarketSignatures = Signatures<SIGNATURES_PER_READ>;
pub type MarketTransactions = Transactions<SIGNATURES_PER_READ>;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tape {
    own: Option<Address>,
    /// The newest slot read from, and the signatures read at it.
    cursor_slot: Option<u64>,
    cursor: [Option<Signature>; CURSOR_SIGNATURES_MAX],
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

    /// The signatures listed that it hasn't read, oldest first, ties by
    /// signature: what the next round reads.
    pub fn unread(&self, listed: &MarketSignatures) -> Vec<SignatureInfo> {
        let mut fresh: Vec<SignatureInfo> = listed
            .list
            .iter()
            .filter(|s| !s.failed && self.is_unread(s))
            .copied()
            .collect();
        fresh.sort_by_key(|s| (s.slot, s.signature.0));
        fresh
    }

    fn is_unread(&self, info: &SignatureInfo) -> bool {
        match self.cursor_slot {
            None => true,
            Some(cursor) if info.slot > cursor => true,
            Some(cursor) if info.slot == cursor => !self.cursor.contains(&Some(info.signature)),
            Some(_) => false,
        }
    }

    /// The tape with this step's transactions read: `unread` in order, the
    /// transactions by the same places (`None` if none were read). A
    /// transaction that couldn't be read leaves the tape as it was, as a
    /// failed read always has.
    pub fn with(
        &self,
        unread: &[SignatureInfo],
        transactions: Option<&MarketTransactions>,
    ) -> Result<Tape, String> {
        let mut tape = *self;
        if unread.is_empty() {
            return Ok(tape);
        }
        let transactions = transactions.ok_or("the market's transactions weren't read")?;
        for (place, info) in unread.iter().enumerate() {
            let transaction = transactions
                .get(place)
                .ok_or("a transaction the round didn't read")?
                .as_ref()
                .map_err(|e| format!("a transaction: {e}"))?;
            tape.mark_read(info);
            let Some(signer) = transaction.payer() else {
                continue;
            };
            if Some(signer) == tape.own
                || tape.first_slot[..tape.signers]
                    .iter()
                    .any(|(s, _)| *s == signer)
            {
                continue;
            }
            if tape.signers < SIGNERS_MAX {
                tape.first_slot[tape.signers] = (signer, info.slot);
                tape.signers += 1;
            }
        }
        Ok(tape)
    }

    fn mark_read(&mut self, info: &SignatureInfo) {
        if self.cursor_slot != Some(info.slot) {
            self.cursor_slot = Some(info.slot);
            self.cursor = [None; CURSOR_SIGNATURES_MAX];
        }
        if let Some(free) = self.cursor.iter_mut().find(|s| s.is_none()) {
            *free = Some(info.signature);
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

    fn info(slot: u64, byte: u8) -> SignatureInfo {
        SignatureInfo {
            signature: Signature([byte; 64]),
            slot,
            failed: false,
        }
    }

    #[test]
    fn late_signers_are_the_ones_first_seen_late() {
        let mut tape = Tape::new(Some(Address([9; 32])));
        let (early, late) = (Address([1; 32]), Address([2; 32]));
        tape.first_slot[0] = (early, 100);
        tape.first_slot[1] = (late, 560);
        tape.signers = 2;
        assert_eq!(tape.late(550, 8), vec![late]);
        assert_eq!(tape.late(0, 8).len(), 2);
        assert!(tape.late(600, 8).is_empty());
    }

    #[test]
    fn what_was_read_isnt_read_again() {
        let mut tape = Tape::default();
        tape.mark_read(&info(10, 1));
        assert!(!tape.is_unread(&info(10, 1)));
        assert!(
            tape.is_unread(&info(10, 2)),
            "the same slot, another signature"
        );
        assert!(!tape.is_unread(&info(9, 3)), "older than the cursor");
        assert!(tape.is_unread(&info(11, 4)));
    }
}
