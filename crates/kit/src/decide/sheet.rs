//! The order sheet: at most [`LINES_MAX`] lines and [`RAW_MAX`] raw
//! transactions, each line cut to its venue's cap as it is added, in exact
//! units. What a method returns is what will be sent.
//!
//! ```
//! # use mtx_kit::decide::*;
//! # fn decide(market: &Market, pool: VenueId, sheet: &mut Sheet) -> Result<(), Refusal> {
//! // On the own market: a post-only bid with a client id.
//! sheet.on(VenueId::OWN).post_only().client_id(7).bid(market.prices.mark, Lots::new(10).unwrap())?;
//! // A route that lands whole or not at all.
//! sheet.atomic(None, |route| {
//!     route.on(pool).swap(Side::Ask, SwapAmount::Base(Lots::new(1_000).unwrap()), Ticks::new(150).unwrap())?;
//!     Ok(())
//! })?;
//! # Ok(()) }
//! ```

use super::{
    feeds::Address,
    market::{Market, PriceRange, RfqId, VENUES_MAX, VenueId},
    raw::{RAW_MAX, RawTransaction},
    units::{Bps, Lots, QuoteAtoms, SignedLots, Ticks},
};
use crate::{Side, TxOptions};

/// The most lines on a sheet: a quote is three, an atomic route up to
/// [`ATOMIC_LINES_MAX`], and a step on several venues a few of each.
pub const LINES_MAX: usize = 32;

/// The most lines in one atomic group: the host's limit
/// (`crate::MAX_ATOMIC_LINES`), a transaction's size.
pub const ATOMIC_LINES_MAX: usize = 8;

/// A swap counted in the quote asset converts to base lots at its limit:
/// lots = atoms · this / ticks. In the pools' units ([`Scale::POOL`]: a
/// billionth of a token per lot and per atom, a billionth of the quote asset
/// per tick) it is a billion.
///
/// [`Scale::POOL`]: super::Scale::POOL
pub const QUOTE_ATOMS_TO_LOTS_AT_ONE_TICK: u128 = 1_000_000_000;

/// One line of the sheet: an order on a venue, as it will be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    pub venue: VenueId,
    pub order: Order,
    pub options: LineOptions,
}

/// What a line asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Take from the book now, at no worse than `limit`.
    Take {
        side: Side,
        size: Lots,
        limit: Ticks,
    },
    /// Rest on the book at `price`.
    Rest {
        side: Side,
        price: Ticks,
        size: Lots,
    },
    /// Cancel every resting order.
    CancelAll,
    /// Cancel the resting order with this client id.
    Cancel {
        client_id: u64,
    },
    /// Swap against a pool, at no worse than `limit`.
    Swap {
        side: Side,
        amount: SwapAmount,
        limit: Ticks,
    },
    /// Provide up to `base` and `quote`, over `range` or the whole curve,
    /// to the liquidity position at `position` or a new one.
    AddLiquidity {
        base: Lots,
        quote: QuoteAtoms,
        range: Option<PriceRange>,
        position: Option<u8>,
        shape: Option<LiquidityShape>,
    },
    /// Take `share` of a liquidity position out and collect its fees.
    RemoveLiquidity {
        position: Option<u8>,
        share: Bps,
        min_base: Option<Lots>,
        min_quote: Option<QuoteAtoms>,
    },
    /// Supply to a lending reserve (or stake); `None` is everything.
    Deposit {
        amount: Option<Lots>,
    },
    Withdraw {
        amount: Option<Lots>,
    },
    Borrow {
        amount: Option<Lots>,
    },
    Repay {
        amount: Option<Lots>,
    },
    /// Repay `repay` of `obligation`'s debt here, and take its collateral
    /// at the reserve `collateral`.
    Liquidate {
        obligation: Address,
        collateral: VenueId,
        repay: Lots,
        min_received: Option<Lots>,
    },
    /// Borrow for the atomic group, repaid with its fee after the group.
    Flash {
        amount: Lots,
    },
    /// Refresh the reserve's oracle prices at the head of the transaction.
    PushPrice,
    /// Answer a request for a quote.
    Respond {
        rfq: RfqId,
        bid: Option<Ticks>,
        ask: Option<Ticks>,
        size: Option<Lots>,
    },
    /// Execute a host-simulated cycle, by its digest.
    Cycle {
        quote: [u8; 32],
    },
}

/// A swap's amount: of the base asset, or of the quote asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapAmount {
    Base(Lots),
    Quote(QuoteAtoms),
}

/// How liquidity spreads over a range of bins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiquidityShape {
    Spot,
    Curve,
    BidAsk,
}

/// How a line is placed and sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LineOptions {
    pub client_id: Option<u64>,
    pub time_in_force: TimeInForce,
    pub reduce_only: bool,
    /// For a limit order, the last slot it rests in; for a response, the
    /// last slot it can be taken at.
    pub expires_slot: Option<u64>,
    pub tx: Option<TxOptions>,
}

/// How a resting order lives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TimeInForce {
    /// Rests until filled or cancelled, taking first whatever it crosses.
    #[default]
    Gtc,
    /// Rests without taking: one that would cross isn't placed.
    PostOnly,
    /// Fills what it can now at no worse than its price, and rests nothing.
    Ioc,
}

/// How [`Draft::target`] trades toward a position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Pace {
    /// The most to trade in one step.
    pub per_step_max: Lots,
    /// Differences smaller than this are left alone.
    pub min_trade: Lots,
    /// How far from the mark the orders may fill.
    pub slippage: Bps,
    /// The most each order takes: a larger trade is split into orders of
    /// this size, so none crosses more of the book than a transaction's
    /// compute budget allows. `None` is one order.
    pub slice: Option<Lots>,
    /// The most of the venue's traded volume on this step's tape to take.
    pub participation: Option<Bps>,
}

/// The kit's pacing: all of it in one order, any whole lot, and 2% of
/// slippage, as the hosts' targets have defaulted to.
impl Default for Pace {
    fn default() -> Self {
        Pace {
            per_step_max: Lots::MAX,
            min_trade: Lots::new(1).expect("one lot is in range"),
            slippage: Bps::of(200),
            slice: None,
            participation: None,
        }
    }
}

/// Why a line wasn't added. Nothing was added to the sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The sheet already holds [`LINES_MAX`] lines (or raw transactions).
    Full,
    /// The cap (or, for a reduce-only line, flat) leaves no room.
    NoRoom,
    ZeroSize,
    ZeroPrice,
    /// A quote or a range whose low end isn't below its high end.
    Crossed,
    /// A target already within its `min_trade`.
    AtTarget,
    /// A venue the market doesn't have.
    UnknownVenue,
    /// In an atomic group, a line that would be cut: a route needs exact
    /// amounts.
    WouldCut,
    /// An atomic group past [`ATOMIC_LINES_MAX`] lines, with more than one
    /// flash loan, or empty.
    BadGroup,
    /// A flash loan outside an atomic group.
    FlashOutsideGroup,
    /// A swap counted in the quote asset on a venue not in the pools'
    /// units, where its lots can't be counted exactly.
    Unsupported,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for Refusal {}

/// The step's order sheet. Only the host makes one, for the market the step
/// reads, so its counts of positions and resting orders are the market's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sheet {
    lines: [Option<Line>; LINES_MAX],
    len: usize,
    raws: [Option<RawTransaction>; RAW_MAX],
    raws_len: usize,
    ledgers: [Option<Ledger>; VENUES_MAX],
    /// Each venue's mark, or its mid, for a target's limits.
    marks: [Option<Ticks>; VENUES_MAX],
    /// Each venue's traded volume on this step's tape, for participation.
    volumes: [u128; VENUES_MAX],
    /// Whether each venue is in the pools' units, where a quote swap
    /// converts to lots.
    pool_units: [bool; VENUES_MAX],
    /// The next atomic group's id, and the group being built.
    next_group: u32,
    group: Option<Group>,
}

/// An atomic group being built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Group {
    id: u32,
    tx: Option<TxOptions>,
    lines: usize,
    flashes: usize,
}

impl Sheet {
    /// An empty sheet for `market`.
    pub fn for_market(market: &Market) -> Sheet {
        let mut ledgers = [None; VENUES_MAX];
        let mut marks = [None; VENUES_MAX];
        let mut volumes = [0u128; VENUES_MAX];
        let mut pool_units = [false; VENUES_MAX];
        for view in market.venues.iter() {
            pool_units[view.id.index()] = view.pool_units;
        }
        ledgers[0] = Some(Ledger::new(
            market.limits.cap,
            market.account.position,
            market.account.resting_bids,
            market.account.resting_asks,
        ));
        marks[0] = Some(market.prices.mark);
        for view in market.venues.iter().filter(|view| view.id != VenueId::OWN) {
            let position = view.position.unwrap_or_default();
            ledgers[view.id.index()] =
                Some(Ledger::new(view.cap, position, Lots::ZERO, Lots::ZERO));
            marks[view.id.index()] = mid(view.best_bid, view.best_ask);
        }
        for trade in market.tape.iter() {
            volumes[trade.venue.index()] += trade.size.get() as u128;
        }
        Sheet {
            lines: [None; LINES_MAX],
            len: 0,
            raws: [None; RAW_MAX],
            raws_len: 0,
            ledgers,
            marks,
            volumes,
            pool_units,
            next_group: 1,
            group: None,
        }
    }

    /// Lines on `venue`, with the options set on the draft.
    pub fn on(&mut self, venue: VenueId) -> Draft<'_> {
        Draft {
            sheet: self,
            venue,
            options: LineOptions::default(),
        }
    }

    /// Buy up to `size` now on the own market, at no more than `limit`.
    pub fn buy(&mut self, size: Lots, limit: Ticks) -> Result<Lots, Refusal> {
        self.on(VenueId::OWN).buy(size, limit)
    }

    /// Sell up to `size` now on the own market, at no less than `limit`.
    pub fn sell(&mut self, size: Lots, limit: Ticks) -> Result<Lots, Refusal> {
        self.on(VenueId::OWN).sell(size, limit)
    }

    /// Take on the own market only what brings the position back toward
    /// flat.
    pub fn reduce(&mut self, side: Side, size: Lots, limit: Ticks) -> Result<Lots, Refusal> {
        self.on(VenueId::OWN).reduce_only().take(side, size, limit)
    }

    /// Rest a bid on the own market.
    pub fn bid(&mut self, price: Ticks, size: Lots) -> Result<Lots, Refusal> {
        self.on(VenueId::OWN).bid(price, size)
    }

    /// Rest an ask on the own market.
    pub fn ask(&mut self, price: Ticks, size: Lots) -> Result<Lots, Refusal> {
        self.on(VenueId::OWN).ask(price, size)
    }

    /// Cancel the own market's resting orders, then rest a post-only bid and
    /// ask of up to `size` each.
    pub fn quote(&mut self, bid: Ticks, ask: Ticks, size: Lots) -> Result<(Lots, Lots), Refusal> {
        self.on(VenueId::OWN).quote(bid, ask, size)
    }

    /// Cancel every resting order on the own market.
    pub fn cancel_all(&mut self) -> Result<(), Refusal> {
        self.on(VenueId::OWN).cancel_all()
    }

    /// Trade toward `position` on the own market.
    pub fn target(&mut self, position: SignedLots, pace: Pace) -> Result<Lots, Refusal> {
        self.on(VenueId::OWN).target(position, pace)
    }

    /// Build an atomic group: every line `build` adds lands in one
    /// transaction, sent with `tx`, or none does. A line that would be cut
    /// is refused, and if `build` returns an error, or the group breaks a
    /// rule ([`Refusal::BadGroup`]), the sheet is as it was before.
    pub fn atomic(
        &mut self,
        tx: Option<TxOptions>,
        build: impl FnOnce(&mut Sheet) -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        assert!(self.group.is_none(), "atomic groups don't nest");
        let before = *self;
        self.group = Some(Group {
            id: self.next_group,
            tx,
            lines: 0,
            flashes: 0,
        });
        let built = build(self).and_then(|()| {
            let group = self.group.expect("the group is open while it is built");
            if group.lines == 0 || group.lines > ATOMIC_LINES_MAX || group.flashes > 1 {
                return Err(Refusal::BadGroup);
            }
            Ok(())
        });
        match built {
            Ok(()) => {
                self.group = None;
                self.next_group += 1;
                Ok(())
            }
            Err(refusal) => {
                *self = before;
                Err(refusal)
            }
        }
    }

    /// Send a raw transaction after the sheet's orders.
    pub fn raw(&mut self, transaction: RawTransaction) -> Result<(), Refusal> {
        if transaction.fresh_signers > super::raw::RAW_FRESH_SIGNERS_MAX {
            return Err(Refusal::Full);
        }
        if self.raws_len == RAW_MAX {
            return Err(Refusal::Full);
        }
        self.raws[self.raws_len] = Some(transaction);
        self.raws_len += 1;
        Ok(())
    }

    /// The lines, in the order they will be sent.
    pub fn lines(&self) -> impl Iterator<Item = Line> + '_ {
        self.lines[..self.len]
            .iter()
            .map(|line| line.expect("lines below len are set"))
    }

    /// The raw transactions, in order.
    pub fn raws(&self) -> impl Iterator<Item = &RawTransaction> + '_ {
        self.raws[..self.raws_len]
            .iter()
            .map(|raw| raw.as_ref().expect("raws below len are set"))
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0 && self.raws_len == 0
    }

    /// A venue's position if every taking order on the sheet fills.
    pub fn position(&self, venue: VenueId) -> Option<i128> {
        Some(self.ledgers.get(venue.index())?.as_ref()?.position)
    }

    /// The most a venue's position could be long, or short, if every
    /// resting order there fills too.
    pub fn worst_long(&self, venue: VenueId) -> Option<i128> {
        let ledger = self.ledgers.get(venue.index())?.as_ref()?;
        Some(ledger.position + ledger.bids)
    }

    pub fn worst_short(&self, venue: VenueId) -> Option<i128> {
        let ledger = self.ledgers.get(venue.index())?.as_ref()?;
        Some(-ledger.position + ledger.asks)
    }

    /// The venue's ledger, or why there is none.
    fn ledger(&self, venue: VenueId) -> Result<&Ledger, Refusal> {
        self.ledgers
            .get(venue.index())
            .and_then(Option::as_ref)
            .ok_or(Refusal::UnknownVenue)
    }

    fn ledger_mut(&mut self, venue: VenueId) -> &mut Ledger {
        self.ledgers[venue.index()]
            .as_mut()
            .expect("a venue's ledger was checked before")
    }

    /// Add `line`, its options carrying the open group's id.
    fn push(&mut self, mut line: Line) -> Result<(), Refusal> {
        if self.len == LINES_MAX {
            return Err(Refusal::Full);
        }
        if let Some(group) = self.group.as_mut() {
            group.lines += 1;
            if matches!(line.order, Order::Flash { .. }) {
                group.flashes += 1;
            }
            let tx = line.options.tx.or(group.tx).unwrap_or_default();
            line.options.tx = Some(TxOptions {
                atomic: Some(group.id),
                ..tx
            });
        }
        self.lines[self.len] = Some(line);
        self.len += 1;
        Ok(())
    }

    /// The size to send for an order that adds to a venue's position: cut
    /// to the cap (and flat), or refused in an atomic group if it would be.
    fn fit(
        &self,
        venue: VenueId,
        side: Side,
        size: Lots,
        reduce_only: bool,
    ) -> Result<Lots, Refusal> {
        if size.is_zero() {
            return Err(Refusal::ZeroSize);
        }
        if self.len == LINES_MAX {
            return Err(Refusal::Full);
        }
        let fitted = self.ledger(venue)?.fit(side, size, reduce_only);
        if fitted.is_zero() {
            return Err(Refusal::NoRoom);
        }
        if self.group.is_some() && fitted < size {
            return Err(Refusal::WouldCut);
        }
        Ok(fitted)
    }

    fn assert_within_cap(&self, venue: VenueId, side: Side) {
        let ledger = self.ledger(venue).expect("a line's venue has a ledger");
        let worst = match side {
            Side::Bid => ledger.position + ledger.bids,
            Side::Ask => -ledger.position + ledger.asks,
        };
        assert!(
            worst <= ledger.cap,
            "an admitted line keeps its side within the cap"
        );
    }
}

/// The mid of a book, rounded down, or whichever side there is.
fn mid(bid: Option<Ticks>, ask: Option<Ticks>) -> Option<Ticks> {
    match (bid, ask) {
        (Some(bid), Some(ask)) => Ticks::new((bid.get() + ask.get()) / 2).ok(),
        (Some(price), None) | (None, Some(price)) => Some(price),
        (None, None) => None,
    }
}

/// Lines on one venue, with options: `sheet.on(venue).post_only().bid(..)`.
pub struct Draft<'a> {
    sheet: &'a mut Sheet,
    venue: VenueId,
    options: LineOptions,
}

impl<'a> Draft<'a> {
    pub fn client_id(mut self, id: u64) -> Self {
        self.options.client_id = Some(id);
        self
    }

    pub fn post_only(mut self) -> Self {
        self.options.time_in_force = TimeInForce::PostOnly;
        self
    }

    pub fn ioc(mut self) -> Self {
        self.options.time_in_force = TimeInForce::Ioc;
        self
    }

    /// Only shrink the position, never grow or flip it.
    pub fn reduce_only(mut self) -> Self {
        self.options.reduce_only = true;
        self
    }

    pub fn expires(mut self, slot: u64) -> Self {
        self.options.expires_slot = Some(slot);
        self
    }

    /// How the line's transaction is sent.
    pub fn tx(mut self, tx: TxOptions) -> Self {
        self.options.tx = Some(tx);
        self
    }

    pub fn buy(self, size: Lots, limit: Ticks) -> Result<Lots, Refusal> {
        self.take(Side::Bid, size, limit)
    }

    pub fn sell(self, size: Lots, limit: Ticks) -> Result<Lots, Refusal> {
        self.take(Side::Ask, size, limit)
    }

    /// Take on `side` now, at no worse than `limit`.
    pub fn take(self, side: Side, size: Lots, limit: Ticks) -> Result<Lots, Refusal> {
        if limit.is_zero() {
            return Err(Refusal::ZeroPrice);
        }
        let fitted = self
            .sheet
            .fit(self.venue, side, size, self.options.reduce_only)?;
        let venue = self.venue;
        let sheet = self.add(Order::Take {
            side,
            size: fitted,
            limit,
        })?;
        sheet.ledger_mut(venue).took(side, fitted);
        sheet.assert_within_cap(venue, side);
        Ok(fitted)
    }

    pub fn bid(self, price: Ticks, size: Lots) -> Result<Lots, Refusal> {
        self.rest(Side::Bid, price, size)
    }

    pub fn ask(self, price: Ticks, size: Lots) -> Result<Lots, Refusal> {
        self.rest(Side::Ask, price, size)
    }

    /// Rest on `side` at `price` (or, immediate-or-cancel, take up to it).
    pub fn rest(self, side: Side, price: Ticks, size: Lots) -> Result<Lots, Refusal> {
        if price.is_zero() {
            return Err(Refusal::ZeroPrice);
        }
        let fitted = self
            .sheet
            .fit(self.venue, side, size, self.options.reduce_only)?;
        let (venue, takes) = (self.venue, self.options.time_in_force == TimeInForce::Ioc);
        let sheet = self.add(Order::Rest {
            side,
            price,
            size: fitted,
        })?;
        let ledger = sheet.ledger_mut(venue);
        match (takes, side) {
            (true, _) => ledger.took(side, fitted),
            (false, Side::Bid) => ledger.bids += fitted.wide(),
            (false, Side::Ask) => ledger.asks += fitted.wide(),
        }
        sheet.assert_within_cap(venue, side);
        Ok(fitted)
    }

    /// Cancel the venue's resting orders, then rest a post-only bid and ask
    /// of up to `size` each: the sizes admitted. Three lines; a side with no
    /// room is quoted on the other alone.
    pub fn quote(self, bid: Ticks, ask: Ticks, size: Lots) -> Result<(Lots, Lots), Refusal> {
        if bid >= ask {
            return Err(Refusal::Crossed);
        }
        if bid.is_zero() {
            return Err(Refusal::ZeroPrice);
        }
        if size.is_zero() {
            return Err(Refusal::ZeroSize);
        }
        if self.sheet.len + 3 > LINES_MAX {
            return Err(Refusal::Full);
        }
        let (sheet, venue, options) = (self.sheet, self.venue, self.options);
        Draft {
            sheet: &mut *sheet,
            venue,
            options,
        }
        .cancel_all()?;
        let post_only = LineOptions {
            time_in_force: TimeInForce::PostOnly,
            ..options
        };
        // A side with no room is a quote on the other side alone.
        let bid_size = Draft {
            sheet: &mut *sheet,
            venue,
            options: post_only,
        }
        .rest(Side::Bid, bid, size)
        .unwrap_or(Lots::ZERO);
        let ask_size = Draft {
            sheet: &mut *sheet,
            venue,
            options: post_only,
        }
        .rest(Side::Ask, ask, size)
        .unwrap_or(Lots::ZERO);
        Ok((bid_size, ask_size))
    }

    /// Cancel every resting order on the venue.
    pub fn cancel_all(self) -> Result<(), Refusal> {
        let venue = self.venue;
        let sheet = self.pass(Order::CancelAll)?;
        let ledger = sheet.ledger_mut(venue);
        ledger.bids = 0;
        ledger.asks = 0;
        Ok(())
    }

    /// Cancel the resting order with this client id. Its size stays counted
    /// until a cancel-all: the market doesn't say how much of it is left.
    pub fn cancel(self, client_id: u64) -> Result<(), Refusal> {
        self.pass(Order::Cancel { client_id }).map(drop)
    }

    /// Trade toward `position`: at most `pace.per_step_max` (and the
    /// participation share of the venue's tape), in orders of at most
    /// `pace.slice`, at no worse than the venue's mark moved by
    /// `pace.slippage` (rounded tighter), cut to the cap. Never past the
    /// target. The size sent in all.
    pub fn target(self, position: SignedLots, pace: Pace) -> Result<Lots, Refusal> {
        let (sheet, venue, options) = (self.sheet, self.venue, self.options);
        let missing = position.wide() - sheet.ledger(venue)?.position;
        let side = if missing > 0 { Side::Bid } else { Side::Ask };
        let missing_lots = Lots::clamped(missing.abs());
        if missing_lots.is_zero() || missing_lots < pace.min_trade {
            return Err(Refusal::AtTarget);
        }
        let mut size = missing_lots.min(pace.per_step_max);
        // A pace that allows nothing this step sends nothing: a refusal, not
        // a success of zero lots (Kani found the success).
        if size.is_zero() {
            return Err(Refusal::ZeroSize);
        }
        if let Some(share) = pace.participation {
            let volume = sheet.volumes[venue.index()];
            let allowed = volume * share.get() as u128 / super::units::BPS_MAX as u128;
            size = size.min(Lots::clamped(allowed.min(i128::MAX as u128) as i128));
            if size.is_zero() {
                return Err(Refusal::NoRoom);
            }
        }
        let mark = sheet.marks[venue.index()].ok_or(Refusal::ZeroPrice)?;
        let limit = match side {
            Side::Bid => mark.up_by_floor(pace.slippage),
            Side::Ask => mark.down_by_ceil(pace.slippage),
        };
        let slice = pace.slice.filter(|slice| !slice.is_zero()).unwrap_or(size);
        let mut sent = Lots::ZERO;
        // At most LINES_MAX orders: a sheet holds no more.
        for _ in 0..LINES_MAX {
            let left = size.saturating_sub(sent);
            if left.is_zero() {
                break;
            }
            let draft = Draft {
                sheet: &mut *sheet,
                venue,
                options,
            };
            match draft.take(side, left.min(slice), limit) {
                Ok(taken) => {
                    sent = sent
                        .checked_add(taken)
                        .expect("a target's orders sum within its size")
                }
                Err(refusal) if sent.is_zero() => return Err(refusal),
                // The cap or the sheet is full: what was sent stands.
                Err(_) => break,
            }
        }
        assert!(sent <= missing_lots, "a target never trades past itself");
        Ok(sent)
    }

    /// Swap against a pool: counted as a take, a quote amount in base lots
    /// at its limit.
    pub fn swap(self, side: Side, amount: SwapAmount, limit: Ticks) -> Result<Lots, Refusal> {
        if limit.is_zero() {
            return Err(Refusal::ZeroPrice);
        }
        let base = match amount {
            SwapAmount::Base(lots) => lots,
            SwapAmount::Quote(_) if !self.sheet.pool_units[self.venue.index()] => {
                return Err(Refusal::Unsupported);
            }
            SwapAmount::Quote(atoms) => {
                let lots =
                    atoms.get() as u128 * QUOTE_ATOMS_TO_LOTS_AT_ONE_TICK / limit.get() as u128;
                Lots::clamped(lots.min(i128::MAX as u128) as i128)
            }
        };
        let fitted = self
            .sheet
            .fit(self.venue, side, base, self.options.reduce_only)?;
        let order_amount = match amount {
            SwapAmount::Base(_) => SwapAmount::Base(fitted),
            // A quote amount cut to the cap is cut in proportion, rounded down.
            SwapAmount::Quote(atoms) if fitted < base => {
                let share = atoms.get() as u128 * fitted.get() as u128 / base.get() as u128;
                SwapAmount::Quote(
                    QuoteAtoms::new(share as u64).expect("a share of an amount is in range"),
                )
            }
            SwapAmount::Quote(atoms) => SwapAmount::Quote(atoms),
        };
        let venue = self.venue;
        let sheet = self.add(Order::Swap {
            side,
            amount: order_amount,
            limit,
        })?;
        sheet.ledger_mut(venue).took(side, fitted);
        sheet.assert_within_cap(venue, side);
        Ok(fitted)
    }

    pub fn add_liquidity(
        self,
        base: Lots,
        quote: QuoteAtoms,
        range: Option<PriceRange>,
        position: Option<u8>,
        shape: Option<LiquidityShape>,
    ) -> Result<(), Refusal> {
        if range.is_some_and(|range| range.lower >= range.upper) {
            return Err(Refusal::Crossed);
        }
        self.pass(Order::AddLiquidity {
            base,
            quote,
            range,
            position,
            shape,
        })
        .map(drop)
    }

    pub fn remove_liquidity(
        self,
        position: Option<u8>,
        share: Bps,
        min_base: Option<Lots>,
        min_quote: Option<QuoteAtoms>,
    ) -> Result<(), Refusal> {
        self.pass(Order::RemoveLiquidity {
            position,
            share,
            min_base,
            min_quote,
        })
        .map(drop)
    }

    pub fn deposit(self, amount: Option<Lots>) -> Result<(), Refusal> {
        self.pass(Order::Deposit { amount }).map(drop)
    }

    pub fn withdraw(self, amount: Option<Lots>) -> Result<(), Refusal> {
        self.pass(Order::Withdraw { amount }).map(drop)
    }

    pub fn borrow(self, amount: Option<Lots>) -> Result<(), Refusal> {
        self.pass(Order::Borrow { amount }).map(drop)
    }

    pub fn repay(self, amount: Option<Lots>) -> Result<(), Refusal> {
        self.pass(Order::Repay { amount }).map(drop)
    }

    pub fn liquidate(
        self,
        obligation: Address,
        collateral: VenueId,
        repay: Lots,
        min_received: Option<Lots>,
    ) -> Result<(), Refusal> {
        if repay.is_zero() {
            return Err(Refusal::ZeroSize);
        }
        self.sheet.ledger(collateral)?;
        self.pass(Order::Liquidate {
            obligation,
            collateral,
            repay,
            min_received,
        })
        .map(drop)
    }

    /// Borrow for the atomic group being built.
    pub fn flash(self, amount: Lots) -> Result<(), Refusal> {
        if self.sheet.group.is_none() {
            return Err(Refusal::FlashOutsideGroup);
        }
        if amount.is_zero() {
            return Err(Refusal::ZeroSize);
        }
        self.pass(Order::Flash { amount }).map(drop)
    }

    pub fn push_price(self) -> Result<(), Refusal> {
        self.pass(Order::PushPrice).map(drop)
    }

    /// Answer a request for a quote.
    pub fn respond(
        self,
        rfq: RfqId,
        bid: Option<Ticks>,
        ask: Option<Ticks>,
        size: Option<Lots>,
    ) -> Result<(), Refusal> {
        if let (Some(bid), Some(ask)) = (bid, ask)
            && bid >= ask
        {
            return Err(Refusal::Crossed);
        }
        self.pass(Order::Respond {
            rfq,
            bid,
            ask,
            size,
        })
        .map(drop)
    }

    pub fn cycle(self, quote: [u8; 32]) -> Result<(), Refusal> {
        self.pass(Order::Cycle { quote }).map(drop)
    }

    /// A line that moves no position the sheet counts, on a venue it knows.
    fn pass(self, order: Order) -> Result<&'a mut Sheet, Refusal> {
        self.sheet.ledger(self.venue)?;
        self.add(order)
    }

    /// Add the line: the sheet, for the caller to count it.
    fn add(self, order: Order) -> Result<&'a mut Sheet, Refusal> {
        self.sheet.push(Line {
            venue: self.venue,
            order,
            options: self.options,
        })?;
        Ok(self.sheet)
    }
}

/// A venue's count, in `i128` so no sum of [`LINES_MAX`] bounded lines can
/// overflow.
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
    fn new(cap: Lots, position: SignedLots, bids: Lots, asks: Lots) -> Ledger {
        Ledger {
            cap: cap.wide(),
            position: position.wide(),
            bids: bids.wide(),
            asks: asks.wide(),
            start: position.wide(),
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
        let fitted = if reduce_only {
            capped.min(self.reduce_room(side))
        } else {
            capped
        };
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
