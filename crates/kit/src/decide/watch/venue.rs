//! A venue as the host reads it each step: its prices, its book, and the
//! account's position, orders and cap there. Read from what the host
//! already has, so watching one costs no call.

use crate::decide::{
    Scale,
    feeds::{Feed, FeedError, Reader},
    market::{Book, ORDERS_MAX, OpenOrder, PerpId, Snapshot, VenueId, VenueView},
    units::{FinePrice, Position, Price, Size},
    window::Window,
};

/// Any venue of the session, as the host reads it: its best prices, its
/// book where reported, and the account's position, orders, liquidity and
/// lending there. Watch it by its [`VenueId`]; the default is the main
/// market.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Venue(pub VenueView);

impl Feed for Venue {
    type Source = VenueId;

    fn read(source: &VenueId, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let snapshot = reader.snapshot().ok_or(FeedError::Unavailable)?;
        snapshot
            .venue(*source)
            .copied()
            .map(Venue)
            .ok_or(FeedError::Missing)
    }
}

/// A perpetual future: its mark, oracle and index, its book, and the
/// account's position, resting orders and cap there. What a strategy on a
/// Phoenix perp watches.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Perp {
    pub venue: PerpId,
    /// The mark, which values the account; the oracle; the index. Whole
    /// ticks, for orders.
    pub mark: Price,
    pub oracle: Price,
    pub index: Price,
    /// The same, finer than a tick: for signals measured in basis points.
    pub mark_fine: FinePrice,
    pub oracle_fine: FinePrice,
    pub index_fine: FinePrice,
    /// The book's best bid and ask: `None` for an empty side.
    pub best_bid: Option<Price>,
    pub best_ask: Option<Price>,
    /// The top of the book, where the session reports depth.
    pub depth: Option<Book>,
    /// The account's position, what rests each way (every order placed
    /// since the last cancel, counted as if it all fills), and its orders.
    pub position: Position,
    pub resting_bids: Size,
    pub resting_asks: Size,
    pub orders: Window<OpenOrder, ORDERS_MAX>,
    /// The mandate's cap there, either way.
    pub cap: Size,
    /// The venue's units: what [`Perp::show`] and [`Perp::show_price`]
    /// print through.
    pub scale: Scale,
}

impl Perp {
    /// Whether the account holds nothing there.
    pub fn flat(&self) -> bool {
        self.position == Position::ZERO
    }

    pub fn long(&self) -> bool {
        self.position > Position::ZERO
    }

    pub fn short(&self) -> bool {
        self.position < Position::ZERO
    }

    /// The book's mid, rounded down, or whichever side there is.
    pub fn mid(&self) -> Option<Price> {
        mid(self.best_bid, self.best_ask)
    }

    /// A size as the venue writes it, for a log line: `0.500`.
    pub fn show(&self, size: Size) -> impl std::fmt::Display {
        self.scale.show(size)
    }

    /// A price as the venue writes it, for a log line: `$143.11`.
    pub fn show_price(&self, price: Price) -> impl std::fmt::Display {
        self.scale.show_price(price)
    }
}

impl Feed for Perp {
    type Source = PerpId;

    fn read(source: &PerpId, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let snapshot = reader.snapshot().ok_or(FeedError::Unavailable)?;
        if source.venue() == VenueId::OWN {
            return Ok(own(snapshot));
        }
        let view = snapshot.venue(source.venue()).ok_or(FeedError::Missing)?;
        other(*source, view)
    }
}

/// The main market: the host reads its mark, oracle and index itself.
fn own(snapshot: &Snapshot) -> Perp {
    let view = snapshot.venue(VenueId::OWN);
    Perp {
        venue: PerpId::unchecked(VenueId::OWN),
        mark: snapshot.prices.mark,
        oracle: snapshot.prices.oracle,
        index: snapshot.prices.index,
        mark_fine: snapshot.prices.mark_precise,
        oracle_fine: snapshot.prices.oracle_precise,
        index_fine: snapshot.prices.index_precise,
        best_bid: snapshot.prices.best_bid,
        best_ask: snapshot.prices.best_ask,
        depth: view.and_then(|view| view.depth),
        position: snapshot.account.position,
        resting_bids: snapshot.account.resting_bids,
        resting_asks: snapshot.account.resting_asks,
        orders: view.map(|view| view.orders).unwrap_or_default(),
        cap: snapshot.limits.cap,
        scale: snapshot.scale,
    }
}

/// Another perp: the host reads its book, not its mark, so the mark, oracle
/// and index are the book's mid.
fn other(id: PerpId, view: &VenueView) -> Result<Perp, FeedError> {
    let mid = mid(view.best_bid, view.best_ask).ok_or(FeedError::Missing)?;
    let resting = |side: crate::Side| {
        view.orders
            .iter()
            .filter(|order| order.side == side)
            .fold(Size::ZERO, |sum, order| {
                sum.checked_add(order.size).unwrap_or(Size::MAX)
            })
    };
    Ok(Perp {
        venue: id,
        mark: mid,
        oracle: mid,
        index: mid,
        mark_fine: FinePrice::from(mid),
        oracle_fine: FinePrice::from(mid),
        index_fine: FinePrice::from(mid),
        best_bid: view.best_bid,
        best_ask: view.best_ask,
        depth: view.depth,
        position: view.position.unwrap_or_default(),
        resting_bids: resting(crate::Side::Bid),
        resting_asks: resting(crate::Side::Ask),
        orders: view.orders,
        cap: view.cap,
        scale: view.scale,
    })
}

fn mid(bid: Option<Price>, ask: Option<Price>) -> Option<Price> {
    match (bid, ask) {
        (Some(bid), Some(ask)) => Price::new((bid.get() + ask.get()) / 2).ok(),
        (Some(price), None) | (None, Some(price)) => Some(price),
        (None, None) => None,
    }
}

impl From<&Perp> for VenueId {
    fn from(perp: &Perp) -> VenueId {
        perp.venue.venue()
    }
}

impl From<&Venue> for VenueId {
    fn from(venue: &Venue) -> VenueId {
        venue.0.id
    }
}

/// The session's reference price for its own asset: the price its world
/// moves around. On a perp session it is the task's perp's mark; on a pool
/// session, the walk the pools' searchers trade back to, which is no pool's
/// price. In the task's own market's units. Read from what the host already
/// has, so it costs no call.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reference {
    pub price: Price,
    /// The same, finer than a tick: for signals measured in basis points.
    pub fine: FinePrice,
    pub scale: Scale,
}

impl Feed for Reference {
    /// The session has one.
    type Source = ();

    fn read(_: &(), reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let snapshot = reader.snapshot().ok_or(FeedError::Unavailable)?;
        Ok(Reference {
            price: snapshot.prices.mark,
            fine: snapshot.prices.mark_precise,
            scale: snapshot.scale,
        })
    }
}
