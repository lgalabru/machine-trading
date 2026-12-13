//! A venue's trades since the previous step, as the host read them: what a
//! maker reads the takers' flow from (`making::Tape::flow`).

use crate::decide::{
    feeds::{Feed, FeedError, Reader},
    market::{TAPE_MAX, Trade, VenueId},
    window::Window,
};

/// A venue's trades since the previous step, oldest first, as the host
/// read them: empty where the session reports no tape. Watch it by the
/// venue's id, beside the venue itself in a `watches!` struct. Read from
/// what the host already has, so watching it costs no call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tape {
    pub venue: VenueId,
    pub trades: Window<Trade, TAPE_MAX>,
}

impl Feed for Tape {
    type Source = VenueId;

    fn read(venue: &VenueId, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let snapshot = reader.snapshot().ok_or(FeedError::Unavailable)?;
        let trades = snapshot
            .tape
            .iter()
            .filter(|trade| trade.venue == *venue)
            .copied();
        Ok(Tape {
            venue: *venue,
            trades: Window::of(trades),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Side,
        decide::{FakeHost, Limits, Price, Scale, Session, Size, Snapshot},
    };

    /// A session with nothing in it, for a reader.
    fn bare_session() -> Session {
        Session {
            steps: 1,
            slots_per_step: 1,
            start_slot: 0,
            end_slot: 1,
            reports: crate::Reports::default(),
            symbol: String::new(),
            start_mark: Price::ZERO,
            start_oracle: Price::ZERO,
            limits: Limits::default(),
            seed: 0,
            scale: Scale::POOL,
            venues: Vec::new(),
            mandate: crate::Mandate::perp("phoenix", "SOL", 1.0, 1.0),
            authority: None,
            metadata: String::new(),
            vars: Vec::new(),
            applies_tx_options: false,
        }
    }

    fn trade(venue: VenueId, slot: u64, size: u64) -> Trade {
        Trade {
            venue,
            slot,
            taker_side: Side::Bid,
            price: Price::new(7_080).unwrap(),
            size: Size::new(size).unwrap(),
            own: None,
        }
    }

    #[test]
    fn a_tape_watch_keeps_its_venues_trades_in_order() {
        let other = VenueId::new(1).unwrap();
        let snapshot = Snapshot {
            tape: Window::of([
                trade(VenueId::OWN, 9, 2),
                trade(other, 10, 7),
                trade(VenueId::OWN, 10, 3),
            ]),
            ..Snapshot::default()
        };
        let session = bare_session();
        let mut host = FakeHost::default();
        let mut reader = Reader::new(&mut host, &session, 10).with_snapshot(&snapshot);
        let tape = Tape::read(&VenueId::OWN, &mut reader).unwrap();
        let sizes: Vec<u64> = tape.trades.iter().map(|trade| trade.size.get()).collect();
        assert_eq!(sizes, vec![2, 3], "the other venue's trade is its own");
        assert_eq!(host.calls, 0, "the host's snapshot already has it");
        let mut unread = Reader::new(&mut host, &session, 10);
        assert_eq!(
            Tape::read(&VenueId::OWN, &mut unread),
            Err(FeedError::Unavailable)
        );
    }
}
