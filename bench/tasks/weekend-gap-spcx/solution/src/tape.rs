//! Who trades SPCX, since when, and how big each is: every signer of the
//! market's transactions the kit's [`PhoenixTraders`] watch reports, the
//! slot it was first seen trading at, and its position as last read. Its
//! own key is left out.
//!
//! The watch reads the market's newest transactions each step; the
//! register keeps what the session has seen, so a signer's first slot is
//! its first trade of the session, not of the last few. A position changes
//! only when its owner trades, which brings it back into the watch.

use mtx_kit::{decide::watch::phoenix::PhoenixTraders, prelude::*};

/// The newest transactions the watch reads a step: on practice-1, the
/// legacy tape read at most 4 new ones in a step (46 in the session's 198
/// steps), so 16 is four times that, at 16 of a step's 96 host calls.
pub const TRADERS_READ: usize = 16;

/// The most signers it keeps: the family's takers are about ten wallets.
const SIGNERS_MAX: usize = 64;

/// One signer: who, the slot it was first seen trading at, and its
/// position in lots, if one was read.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Signer {
    authority: Address,
    first_slot: u64,
    position: Option<SignedLots>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tape {
    own: Option<Address>,
    signers: [Option<Signer>; SIGNERS_MAX],
    len: usize,
}

impl Default for Tape {
    fn default() -> Self {
        Tape {
            own: None,
            signers: [None; SIGNERS_MAX],
            len: 0,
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

    /// Add what the watch read this step: new signers with the slot they
    /// were first seen at, and every position read.
    pub fn observe(&mut self, traders: &PhoenixTraders<TRADERS_READ>) {
        for trader in traders.iter() {
            if Some(trader.authority) == self.own {
                continue;
            }
            let position = trader.position.map(|p| p.size);
            match self.signers[..self.len]
                .iter_mut()
                .flatten()
                .find(|s| s.authority == trader.authority)
            {
                Some(known) => {
                    known.first_slot = known.first_slot.min(trader.first_slot);
                    if position.is_some() {
                        known.position = position;
                    }
                }
                None if self.len < SIGNERS_MAX => {
                    self.signers[self.len] = Some(Signer {
                        authority: trader.authority,
                        first_slot: trader.first_slot,
                        position,
                    });
                    self.len += 1;
                }
                // Past SIGNERS_MAX: later signers aren't kept, as before.
                None => {}
            }
        }
    }

    /// The signers whose first trade came at `from_slot` or later, at most
    /// `most` of them, earliest first, with their positions (`None` for one
    /// never read: it holds nothing as far as is known).
    pub fn late(&self, from_slot: u64, most: usize) -> Vec<(Address, Option<SignedLots>)> {
        let mut late: Vec<&Signer> = self.signers[..self.len]
            .iter()
            .flatten()
            .filter(|s| s.first_slot >= from_slot)
            .collect();
        late.sort_by_key(|s| (s.first_slot, s.authority));
        late.into_iter()
            .take(most)
            .map(|s| (s.authority, s.position))
            .collect()
    }

    pub fn holds(&self) -> bool {
        self.len <= SIGNERS_MAX
    }
}

#[cfg(test)]
mod tests {
    use mtx_kit::decide::watch::phoenix::{PhoenixTrader, PositionSource, TraderPosition};

    use super::*;

    fn trader(byte: u8, first_slot: u64, lots: Option<i64>) -> PhoenixTrader {
        PhoenixTrader {
            authority: Address([byte; 32]),
            first_slot,
            trader: None,
            position: lots.map(|lots| TraderPosition {
                size: SignedLots::new(lots).unwrap(),
                entry: None,
                source: PositionSource::Live,
            }),
        }
    }

    fn seen(traders: &[PhoenixTrader]) -> PhoenixTraders<TRADERS_READ> {
        PhoenixTraders {
            list: Window::of(traders.iter().copied()),
        }
    }

    #[test]
    fn late_signers_are_the_ones_first_seen_late_with_their_last_position() {
        let mut tape = Tape::new(Some(Address([9; 32])));
        tape.observe(&seen(&[
            trader(1, 100, Some(5_000)),
            trader(9, 100, Some(1)),
        ]));
        tape.observe(&seen(&[
            trader(2, 560, Some(-3_000)),
            trader(1, 570, Some(7_000)),
        ]));
        tape.observe(&seen(&[trader(2, 580, None)]));
        assert_eq!(
            tape.late(550, 8),
            vec![(Address([2; 32]), Some(SignedLots::new(-3_000).unwrap()))]
        );
        assert_eq!(tape.late(0, 8).len(), 2, "its own key is left out");
        assert_eq!(
            tape.late(0, 8)[0].1,
            Some(SignedLots::new(7_000).unwrap()),
            "the last position read"
        );
        assert!(tape.late(600, 8).is_empty());
    }
}
