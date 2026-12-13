//! Reference: read the tape, and ride the move it calls, with a trailing
//! stop.
//!
//! On mainnet's Phoenix tape (`phoenix-tape.20261125.fc443f1e`) a jump of
//! 1.5% or more went on by half of itself again or more 45% of the time,
//! fifteen minutes on, and gave half of itself back 31% of the time; most
//! small moves (0.5 to 1.5%) didn't give theirs back either; and NVDA's
//! takers were the most informed measured. The family plays those odds, so
//! a shock is more often a move to ride than one to fade, and the takers
//! ahead of it say which way. The reference reads two things each step:
//! the mark, against a running mean of the calm before, and the tape, read
//! off the book.
//!
//! - **The tape.** Phoenix's makers re-centre on the index as the price
//!   moves, so only taking walks the book's mid off the index. The walk
//!   over the last ten steps is the net taking: 8 bp of it is a lean. It
//!   doesn't read it for twelve steps after its own trade, which walked the
//!   book too. It can't tell who took: informed traders, chasers and noise
//!   all count.
//! - **Calm.** A displacement of 1.2% from the calm mean, or a single step
//!   of 1.9%, is a move: above the wobble and most small moves. A lean,
//!   with no move yet, is a move the tape says is coming.
//! - **Leaning.** The full cap the tape's way. A move its way confirms it;
//!   a move the other way, the tape turning, or thirty steps with no move
//!   close it.
//! - **Riding.** The full cap the move's way, held while it holds. Once the
//!   mark gives back 1.5% or 30% of the move from its extreme, whichever is
//!   more, or the tape leans 8 bp against it, it closes and is calm again.
//!
//! It never carries a session past a $600 drawdown: past that it closes and
//! stops. It holds to the session's end, which says nothing of the path.
//!
//! The mark-only rules were tuned offline on 600 draws of the family (on
//! SPCX, then checked on NVDA's); the tape's thresholds were read off 24
//! graded NVDA sessions, where net taking walked the book 10 to 20 bp the
//! move's way in the ten seconds before most jumps, and set once. Without
//! the tape it made 0.15 of the informed bot. It doesn't know who is
//! informed: the informed bot, told their wallets, reads them alone.
//!
//! It builds two ways: a strategy component (`bot.wasm`, the task's oracle
//! solution), and a process (`src/main.rs`), the anchor hidden sets are
//! scored against.

pub mod rider;

use mtx_kit::prelude::*;
use rider::{Account, shares, toward, usd};

/// A displacement from the calm mean, in percent of the start, that starts
/// a move.
const ENTER_PCT: f64 = 1.2;
/// A single step's move, in percent of the start, that starts one.
const STEP_PCT: f64 = 1.9;
/// The stop: the least retrace from the extreme, in percent of the start,
/// and the share of the move's size it grows to.
const STOP_PCT: f64 = 1.5;
const STOP_SHARE: f64 = 0.3;
/// Past this drawdown, in USD, it closes and stops: 60% of the mandate's
/// $1,000, so the stop's slippage through a gap can't take it past.
const HALT_DRAWDOWN_USD: f64 = 600.0;
/// Steps the calm mean averages over: a minute's half.
const CALM_STEPS: usize = 30;
/// The tape: how far, in bp, net taking walked the book from Phoenix's
/// index over the last [`FLOW_STEPS`] steps, before a move to lean into
/// it, or against a ride to close it.
const LEAN_BPS: f64 = 8.0;
const FLOW_STEPS: usize = 10;
/// A lean the price doesn't follow is closed after this many steps.
const LEAN_STEPS: u32 = 30;
/// After its own trade it doesn't read the tape for this many steps: its
/// own orders walked the book.
const OWN_QUIET_STEPS: u32 = FLOW_STEPS as u32 + 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Calm,
    /// In ahead of a move the tape says is coming, not yet confirmed.
    Leaning,
    Riding,
}

/// The last `N` values, oldest first: a window that forgets what slides
/// out of it, fixed in size so the state is a plain value.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ring<const N: usize> {
    values: [f64; N],
    /// Where the oldest is, and how many there are.
    head: usize,
    len: usize,
}

impl<const N: usize> Default for Ring<N> {
    fn default() -> Self {
        Ring {
            values: [0.0; N],
            head: 0,
            len: 0,
        }
    }
}

impl<const N: usize> Ring<N> {
    /// Add `value`, dropping the oldest once full.
    fn push(&mut self, value: f64) {
        if self.len == N {
            self.values[self.head] = value;
            self.head = (self.head + 1) % N;
        } else {
            self.values[(self.head + self.len) % N] = value;
            self.len += 1;
        }
    }

    fn clear(&mut self) {
        self.len = 0;
        self.head = 0;
    }

    fn first(&self) -> Option<f64> {
        (self.len > 0).then(|| self.values[self.head])
    }

    fn last(&self) -> Option<f64> {
        (self.len > 0).then(|| self.values[(self.head + self.len - 1) % N])
    }

    fn mean(&self) -> f64 {
        assert!(self.len > 0, "a mean of something");
        let sum: f64 = (0..self.len)
            .map(|i| self.values[(self.head + i) % N])
            .sum();
        sum / self.len as f64
    }

    fn holds(&self) -> bool {
        self.len <= N && self.head < N.max(1)
    }
}

/// The strategy: its parameters are the constants above.
#[derive(Default)]
pub struct Reference;

/// What it carries from step to step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rider {
    scale: Scale,
    cap: f64,
    start_mark: f64,
    calm: Ring<CALM_STEPS>,
    phase: Phase,
    /// The calm mean the move started from, its extreme, both in percent
    /// of the start, and its direction (+1 up, -1 down).
    origin_pct: f64,
    extreme_pct: f64,
    direction: f64,
    last_pct: Option<f64>,
    account: Account,
    /// The book's premium over the index, in bp, each step (the last
    /// [`FLOW_STEPS`] + 1), the steps since its own last trade, and how long
    /// it has leaned.
    premium_bps: Ring<{ FLOW_STEPS + 1 }>,
    since_own_trade: u32,
    leaned_steps: u32,
}

impl Invariant for Rider {
    fn holds(&self) -> bool {
        self.scale.price(Ticks::new(1).expect("one tick")) > 0.0
            && self.cap >= 0.0
            && self.start_mark > 0.0
            && [-1.0, 0.0, 1.0].contains(&self.direction)
            && self.calm.holds()
            && self.premium_bps.holds()
            && self.account.holds()
    }
}

impl Strategy for Reference {
    type State = Rider;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Rider, ()) {
        let scale = session.scale;
        let rider = Rider {
            scale,
            cap: shares(&scale, SignedLots::long(session.limits.cap)),
            start_mark: scale.price(session.start_mark),
            calm: Ring::default(),
            phase: Phase::Calm,
            origin_pct: 0.0,
            extreme_pct: 0.0,
            direction: 0.0,
            last_pct: None,
            account: Account::default(),
            premium_bps: Ring::default(),
            since_own_trade: 0,
            leaned_steps: 0,
        };
        assert!(
            rider.cap > 0.0 && rider.start_mark > 0.0,
            "a session has a cap and a price"
        );
        (rider, ())
    }

    fn decide(&self, rider: &Rider, market: &Market, _: &(), sheet: &mut Sheet) -> Rider {
        let mut rider = *rider;
        rider.step(market, sheet);
        rider
    }
}

impl Rider {
    fn step(&mut self, market: &Market, sheet: &mut Sheet) {
        let scale = self.scale;
        let (mark, held) = (
            usd(&scale, market.prices.mark_precise),
            shares(&scale, market.account.position),
        );
        if mark <= 0.0 {
            return;
        }
        let halted = self.account.step(mark, held, HALT_DRAWDOWN_USD);
        let level_pct = (mark / self.start_mark - 1.0) * 100.0;
        let step_pct = self.last_pct.map_or(0.0, |last| level_pct - last);
        self.last_pct = Some(level_pct);
        let flow_bps = self.read_tape(market);

        if self.phase == Phase::Calm {
            self.watch(level_pct, step_pct, flow_bps);
        }
        if self.phase == Phase::Leaning {
            self.lean(level_pct, step_pct, flow_bps);
        }
        if self.phase == Phase::Riding {
            self.ride(level_pct, flow_bps);
        }
        let target = match (halted, self.phase) {
            (true, _) | (false, Phase::Calm) => 0.0,
            (false, Phase::Leaning | Phase::Riding) => self.direction * self.cap,
        };
        assert!(target.abs() <= self.cap);
        if (target - held).abs() >= 1.0 {
            self.since_own_trade = 0;
        }
        toward(sheet, &scale, held, target, mark);
    }

    /// The tape, read off the book: how far net taking walked the book's
    /// mid from Phoenix's index over the last [`FLOW_STEPS`] steps, in bp
    /// (positive: buyers took). The makers re-centre on the index as the
    /// price moves, so only taking walks the book off it. `None` while its
    /// own orders are in the window, or the book is one-sided.
    fn read_tape(&mut self, market: &Market) -> Option<f64> {
        self.since_own_trade = self.since_own_trade.saturating_add(1);
        let (Some(bid), Some(ask)) = (market.prices.best_bid, market.prices.best_ask) else {
            self.premium_bps.clear();
            return None;
        };
        let scale = self.scale;
        let (bid, ask, index) = (
            scale.price(bid),
            scale.price(ask),
            usd(&scale, market.prices.index_precise),
        );
        if index <= 0.0 || ask < bid {
            self.premium_bps.clear();
            return None;
        }
        self.premium_bps
            .push(((bid + ask) / 2.0 / index - 1.0) * 10_000.0);
        if self.premium_bps.len <= FLOW_STEPS || self.since_own_trade <= OWN_QUIET_STEPS {
            return None;
        }
        let first = self.premium_bps.first().expect("a full window");
        let last = self.premium_bps.last().expect("a full window");
        Some(last - first)
    }

    /// Calm: keep the mean, and start riding a move past it, or lean into
    /// one the tape says is coming.
    fn watch(&mut self, level_pct: f64, step_pct: f64, flow_bps: Option<f64>) {
        self.calm.push(level_pct);
        let mean = self.calm.mean();
        let displacement = level_pct - mean;
        let direction = if displacement.abs() >= ENTER_PCT {
            displacement.signum()
        } else if step_pct.abs() >= STEP_PCT {
            step_pct.signum()
        } else {
            if let Some(flow) = flow_bps.filter(|f| f.abs() >= LEAN_BPS) {
                self.phase = Phase::Leaning;
                self.leaned_steps = 0;
                (self.origin_pct, self.extreme_pct, self.direction) =
                    (mean, level_pct, flow.signum());
            }
            return;
        };
        self.phase = Phase::Riding;
        (self.origin_pct, self.extreme_pct, self.direction) = (mean, level_pct, direction);
    }

    /// Leaning: a move the lean's way confirms it; one the other way, the
    /// tape turning, or a move that doesn't come, closes it.
    fn lean(&mut self, level_pct: f64, step_pct: f64, flow_bps: Option<f64>) {
        assert!(self.direction == 1.0 || self.direction == -1.0);
        self.leaned_steps += 1;
        let moved = level_pct - self.origin_pct;
        if self.direction * moved >= ENTER_PCT || self.direction * step_pct >= STEP_PCT {
            self.phase = Phase::Riding;
            self.extreme_pct = level_pct;
            return;
        }
        let against = -self.direction * moved >= ENTER_PCT
            || flow_bps.is_some_and(|f| self.direction * f <= -LEAN_BPS);
        if against || self.leaned_steps >= LEAN_STEPS {
            self.calm_again(level_pct);
        }
    }

    /// Riding: follow the extreme, and stop out on a retrace from it, or
    /// when the tape turns against it.
    fn ride(&mut self, level_pct: f64, flow_bps: Option<f64>) {
        assert!(self.direction == 1.0 || self.direction == -1.0);
        if self.direction * (level_pct - self.extreme_pct) > 0.0 {
            self.extreme_pct = level_pct;
        }
        let size = (self.extreme_pct - self.origin_pct).abs();
        let retrace = self.direction * (self.extreme_pct - level_pct);
        assert!(retrace >= 0.0, "the extreme is the furthest the move went");
        let turned = flow_bps.is_some_and(|f| self.direction * f <= -LEAN_BPS);
        if retrace >= STOP_PCT.max(STOP_SHARE * size) || turned {
            self.calm_again(level_pct);
        }
    }

    fn calm_again(&mut self, level_pct: f64) {
        self.phase = Phase::Calm;
        self.calm.clear();
        self.calm.push(level_pct);
    }
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Reference);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_keeps_the_last_values() {
        let mut ring: Ring<3> = Ring::default();
        for value in [1.0, 2.0, 3.0, 4.0] {
            ring.push(value);
        }
        assert_eq!((ring.first(), ring.last()), (Some(2.0), Some(4.0)));
        assert_eq!(ring.mean(), 3.0);
        ring.clear();
        assert_eq!(ring.first(), None);
    }

    #[test]
    fn the_model_reads_shares_and_precise_dollars() {
        let scale = Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap();
        assert_eq!(shares(&scale, SignedLots::new(-1_500).unwrap()), -1.5);
        let index = scale.precise_ticks(143.1137).unwrap();
        assert!(
            (usd(&scale, index) - 143.1137).abs() < 1e-9,
            "between ticks, as read"
        );
    }

    #[test]
    fn a_step_toward_the_target_is_whole_shares_in_slices() {
        let scale = Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap();
        let market = Market {
            limits: Limits {
                cap: Lots::new(70_000).unwrap(),
                ..Limits::default()
            },
            ..Market::default()
        };
        let mut sheet = Sheet::for_market(&market);
        toward(&mut sheet, &scale, 0.0, 70.0, 160.0);
        let sizes: Vec<Order> = sheet.lines().map(|line| line.order).collect();
        let take = |lots| Order::Take {
            side: Side::Bid,
            size: Lots::new(lots).unwrap(),
            limit: Ticks::new(16_320).unwrap(),
        };
        assert_eq!(
            sizes,
            vec![take(10_000), take(10_000), take(10_000), take(5_000)]
        );
    }
}
