//! Kept identical to the reference's `tape.rs`: the informed bot is the
//! reference plus what it is told.
//!
//! The market's tape, as anyone reading the chain sees it: Phoenix keeps
//! the market's recent trades in its orderbook account (`trade_list`),
//! each with its slot, sequence number and the maker's signed fill. The
//! taker's side is the other way. The orderbook is a feed, read every step.

use mtx_kit::venue::phoenix_rise::accounts::owned::OrderbookHeader;

/// The most trades the window keeps: the window is forty slots, and a slot
/// brings a handful of trades; more are dropped oldest first, as before.
const TRADES_MAX: usize = 1_024;

/// Signed taker volume over the last `window_slots`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tape {
    lot_scale: f64,
    window_slots: u64,
    last_sequence: Option<u64>,
    /// (slot, signed taker size in base units: + bought, - sold), oldest at
    /// `head`.
    trades: [(u64, f64); TRADES_MAX],
    head: usize,
    len: usize,
    /// The volume and the sum of squared sizes of every trade seen this
    /// session: their ratio is the typical trade's size, weighted by volume,
    /// so a run is judged against the market's own sizes and a few-dollar
    /// pinger's prints barely move it.
    volume: f64,
    volume_squared: f64,
}

impl Tape {
    /// A tape for a market whose lots are `10^-base_lots_decimals` base
    /// units.
    pub fn new(base_lots_decimals: i8, window_slots: u64) -> Self {
        assert!(window_slots > 0);
        Self {
            lot_scale: 10f64.powi(i32::from(base_lots_decimals)),
            window_slots,
            last_sequence: None,
            trades: [(0, 0.0); TRADES_MAX],
            head: 0,
            len: 0,
            volume: 0.0,
            volume_squared: 0.0,
        }
    }

    /// The takers' net buying, base units, over the window to `slot`, from
    /// the orderbook's bytes if they were read. A read that failed leaves
    /// the window as it was.
    pub fn read(&mut self, orderbook: Option<&[u8]>, slot: u64) -> f64 {
        if let Some(data) = orderbook
            && let Ok(header) = OrderbookHeader::try_from_account_bytes(data)
        {
            let first = self.last_sequence.is_none();
            let since = self.last_sequence.unwrap_or(0);
            let mut newest = since;
            for trade in &header.trade_list {
                newest = newest.max(trade.trade_sequence_number);
                // The first read only marks where the tape starts.
                if !first && trade.trade_sequence_number > since {
                    let taker = -(trade.maker_fill.quantity as f64) / self.lot_scale;
                    self.push(trade.slot, taker);
                    self.volume += taker.abs();
                    self.volume_squared += taker * taker;
                }
            }
            self.last_sequence = Some(newest);
        }
        while self.len > 0 && self.trades[self.head].0 + self.window_slots < slot {
            self.head = (self.head + 1) % TRADES_MAX;
            self.len -= 1;
        }
        (0..self.len)
            .map(|i| self.trades[(self.head + i) % TRADES_MAX].1)
            .sum()
    }

    /// Keep a trade, dropping the oldest once full.
    fn push(&mut self, slot: u64, size: f64) {
        if self.len == TRADES_MAX {
            self.head = (self.head + 1) % TRADES_MAX;
            self.len -= 1;
        }
        self.trades[(self.head + self.len) % TRADES_MAX] = (slot, size);
        self.len += 1;
    }

    /// The typical trade's size so far, base units, if a trade was seen.
    pub fn typical(&self) -> Option<f64> {
        (self.volume > 0.0).then(|| self.volume_squared / self.volume)
    }

    pub fn holds(&self) -> bool {
        self.len <= TRADES_MAX && self.head < TRADES_MAX && self.volume >= 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_forgets_and_a_full_one_drops_its_oldest() {
        let mut tape = Tape::new(3, 40);
        for slot in 0..(TRADES_MAX as u64 + 5) {
            tape.push(slot, 1.0);
        }
        assert_eq!(tape.len, TRADES_MAX);
        assert_eq!(
            tape.read(None, TRADES_MAX as u64 + 4),
            41.0,
            "forty slots back and this one"
        );
        assert_eq!(tape.typical(), None, "pushed by hand, not seen on a read");
    }
}
