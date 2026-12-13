//! The order sheet: at most [`LINES_MAX`] lines, each cut to the mandate's
//! cap as it is added, in exact lots. What a strategy reads back from a
//! method is what will be sent: there is no later planner that cuts it.

use super::market::Market;
use super::units::{Bps, Lots, SignedLots, Ticks};
use crate::Side;

/// The most lines on a sheet: a quote is three (a cancel and two sides),
/// and a step that also takes or reduces needs a few more. A fixed bound
/// keeps a sheet a plain value, with no heap, which a proof can range over.
pub const LINES_MAX: usize = 8;

/// One line of the sheet: an order as it will be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Line {
    /// Take from the book now, at no worse than `limit`.
    Take {
        side: Side,
        size: Lots,
        limit: Ticks,
        reduce_only: bool,
    },
    /// Rest on the book at `price`.
    Rest {
        side: Side,
        price: Ticks,
        size: Lots,
        placement: Placement,
    },
    /// Cancel every resting order.
    CancelAll,
}

/// How a resting order is placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Placement {
    /// Rests until filled or cancelled, taking first whatever it crosses.
    Gtc,
    /// Rests without taking: one that would cross isn't placed.
    PostOnly,
}

/// How [`Sheet::target`] trades toward a position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Pace {
    /// The most to trade in one step.
    pub per_step_max: Lots,
    /// Differences smaller than this are left alone.
    pub min_trade: Lots,
    /// How far from the mark the order may fill.
    pub slippage: Bps,
}

/// The kit's pacing: all of it in one step, any whole lot, and 2% of
/// slippage, as the hosts' targets have defaulted to.
impl Default for Pace {
    fn default() -> Self {
        Pace {
            per_step_max: Lots::MAX,
            min_trade: Lots::new(1).expect("one lot is in range"),
            slippage: Bps::of(200),
        }
    }
}

/// Why a line wasn't added. Nothing was added to the sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The sheet already holds [`LINES_MAX`] lines, or too many for this.
    Full,
    /// The cap (or, for a reduce-only line, flat) leaves no room on that side.
    NoRoom,
    ZeroSize,
    ZeroPrice,
    /// A quote whose bid isn't below its ask.
    Crossed,
    /// A target already within its `min_trade`.
    AtTarget,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for Refusal {}

/// The step's order sheet. Only the host makes one, for the market the step
/// reads, so its count of position and resting orders is the market's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sheet {
    lines: [Option<Line>; LINES_MAX],
    len: usize,
    ledger: Ledger,
    mark: Ticks,
}

impl Sheet {
    /// An empty sheet for `market`.
    pub fn for_market(market: &Market) -> Sheet {
        Sheet {
            lines: [None; LINES_MAX],
            len: 0,
            ledger: Ledger::of(market),
            mark: market.prices.mark,
        }
    }

    /// Buy up to `size` now, at no more than `limit`: the size admitted,
    /// cut to the cap's room.
    pub fn buy(&mut self, size: Lots, limit: Ticks) -> Result<Lots, Refusal> {
        self.take(Side::Bid, size, limit, false)
    }

    /// Sell up to `size` now, at no less than `limit`.
    pub fn sell(&mut self, size: Lots, limit: Ticks) -> Result<Lots, Refusal> {
        self.take(Side::Ask, size, limit, false)
    }

    /// Take on `side` only what brings the position back toward flat, even
    /// if every earlier order on that side and every resting one fills.
    pub fn reduce(&mut self, side: Side, size: Lots, limit: Ticks) -> Result<Lots, Refusal> {
        self.take(side, size, limit, true)
    }

    /// Rest a bid of up to `size` at `price`.
    pub fn bid(&mut self, price: Ticks, size: Lots, placement: Placement) -> Result<Lots, Refusal> {
        self.rest(Side::Bid, price, size, placement)
    }

    /// Rest an ask of up to `size` at `price`.
    pub fn ask(&mut self, price: Ticks, size: Lots, placement: Placement) -> Result<Lots, Refusal> {
        self.rest(Side::Ask, price, size, placement)
    }

    /// Cancel every resting order, then rest a post-only bid and ask of up
    /// to `size` each: the sizes admitted on each side. Three lines.
    pub fn quote(&mut self, bid: Ticks, ask: Ticks, size: Lots) -> Result<(Lots, Lots), Refusal> {
        if bid >= ask {
            return Err(Refusal::Crossed);
        }
        if bid.is_zero() {
            return Err(Refusal::ZeroPrice);
        }
        if size.is_zero() {
            return Err(Refusal::ZeroSize);
        }
        if self.len + 3 > LINES_MAX {
            return Err(Refusal::Full);
        }
        self.cancel_all()?;
        // A side with no room is quoted on the other alone.
        let bid_size = self.rest(Side::Bid, bid, size, Placement::PostOnly).unwrap_or(Lots::ZERO);
        let ask_size = self.rest(Side::Ask, ask, size, Placement::PostOnly).unwrap_or(Lots::ZERO);
        Ok((bid_size, ask_size))
    }

    /// Cancel every resting order: after it, nothing counts as resting.
    pub fn cancel_all(&mut self) -> Result<(), Refusal> {
        self.push(Line::CancelAll)?;
        self.ledger.bids = 0;
        self.ledger.asks = 0;
        Ok(())
    }

    /// Trade toward `position` this step: at most `pace.per_step_max`, at no
    /// worse than the mark moved by `pace.slippage` (rounded tighter), cut to
    /// the cap. Never past the target.
    pub fn target(&mut self, position: SignedLots, pace: Pace) -> Result<Lots, Refusal> {
        let missing = position.wide() - self.ledger.position;
        let side = if missing > 0 { Side::Bid } else { Side::Ask };
        let missing_lots = Lots::clamped(missing.abs());
        if missing_lots.is_zero() || missing_lots < pace.min_trade {
            return Err(Refusal::AtTarget);
        }
        let size = missing_lots.min(pace.per_step_max);
        let limit = match side {
            Side::Bid => self.mark.up_by_floor(pace.slippage),
            Side::Ask => self.mark.down_by_ceil(pace.slippage),
        };
        let sent = self.take(side, size, limit, false)?;
        assert!(sent <= missing_lots, "a target never trades past itself");
        Ok(sent)
    }

    /// The lines, in the order they will be sent.
    pub fn lines(&self) -> impl Iterator<Item = Line> + '_ {
        self.lines[..self.len].iter().map(|line| line.expect("lines below len are set"))
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The position if every taking order on the sheet fills.
    pub fn position(&self) -> i128 {
        self.ledger.position
    }

    /// The most the position could be long, or short, if every resting
    /// order fills too.
    pub fn worst_long(&self) -> i128 {
        self.ledger.position + self.ledger.bids
    }

    pub fn worst_short(&self) -> i128 {
        -self.ledger.position + self.ledger.asks
    }

    fn take(&mut self, side: Side, size: Lots, limit: Ticks, reduce_only: bool) -> Result<Lots, Refusal> {
        if limit.is_zero() {
            return Err(Refusal::ZeroPrice);
        }
        let fitted = self.fit(side, size, reduce_only)?;
        self.push(Line::Take { side, size: fitted, limit, reduce_only })?;
        self.ledger.took(side, fitted);
        self.assert_within_cap(side);
        Ok(fitted)
    }

    fn rest(&mut self, side: Side, price: Ticks, size: Lots, placement: Placement) -> Result<Lots, Refusal> {
        if price.is_zero() {
            return Err(Refusal::ZeroPrice);
        }
        let fitted = self.fit(side, size, false)?;
        self.push(Line::Rest { side, price, size: fitted, placement })?;
        match side {
            Side::Bid => self.ledger.bids += fitted.wide(),
            Side::Ask => self.ledger.asks += fitted.wide(),
        }
        self.assert_within_cap(side);
        Ok(fitted)
    }

    /// The size to send, or why none: checked before the line is pushed, so
    /// a refusal leaves the sheet as it was.
    fn fit(&self, side: Side, size: Lots, reduce_only: bool) -> Result<Lots, Refusal> {
        if size.is_zero() {
            return Err(Refusal::ZeroSize);
        }
        if self.len == LINES_MAX {
            return Err(Refusal::Full);
        }
        let fitted = self.ledger.fit(side, size, reduce_only);
        if fitted.is_zero() {
            return Err(Refusal::NoRoom);
        }
        Ok(fitted)
    }

    fn push(&mut self, line: Line) -> Result<(), Refusal> {
        if self.len == LINES_MAX {
            return Err(Refusal::Full);
        }
        self.lines[self.len] = Some(line);
        self.len += 1;
        Ok(())
    }

    fn assert_within_cap(&self, side: Side) {
        let worst = match side {
            Side::Bid => self.worst_long(),
            Side::Ask => self.worst_short(),
        };
        assert!(worst <= self.ledger.cap, "an admitted line keeps its side within the cap");
    }
}

/// The sheet's count, in `i128` so no sum of [`LINES_MAX`] bounded lines
/// can overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ledger {
    cap: i128,
    /// The position if every taking order so far fills, and what rests
    /// each way.
    position: i128,
    bids: i128,
    asks: i128,
    /// The position before the sheet, and what its taking orders bought and
    /// sold: what a reduce-only line is measured against.
    start: i128,
    bought: i128,
    sold: i128,
}

impl Ledger {
    fn of(market: &Market) -> Ledger {
        let position = market.account.position.wide();
        Ledger {
            cap: market.limits.cap.wide(),
            position,
            bids: market.account.resting_bids.wide(),
            asks: market.account.resting_asks.wide(),
            start: position,
            bought: 0,
            sold: 0,
        }
    }

    /// How much `side` may still add, every resting order on it filled.
    fn room(&self, side: Side) -> Lots {
        match side {
            Side::Bid => Lots::clamped(self.cap - self.position - self.bids),
            Side::Ask => Lots::clamped(self.cap + self.position - self.asks),
        }
    }

    /// How much a reduce-only order on `side` may trade before it could pass
    /// flat: earlier orders and resting ones on its side filled, none that
    /// grows the position.
    fn reduce_room(&self, side: Side) -> Lots {
        match side {
            Side::Bid => Lots::clamped(-(self.start + self.bought + self.bids)),
            Side::Ask => Lots::clamped(self.start - self.sold - self.asks),
        }
    }

    fn fit(&self, side: Side, size: Lots, reduce_only: bool) -> Lots {
        let capped = size.min(self.room(side));
        let fitted = if reduce_only { capped.min(self.reduce_room(side)) } else { capped };
        assert!(fitted <= size, "an order is cut, never grown");
        fitted
    }

    fn took(&mut self, side: Side, size: Lots) {
        match side {
            Side::Bid => {
                self.position += size.wide();
                self.bought += size.wide();
            }
            Side::Ask => {
                self.position -= size.wide();
                self.sold += size.wide();
            }
        }
    }
}
