//! A step's intents: at most [`LINES_MAX`] lines and [`RAW_MAX`] raw
//! transactions, each line placed on a market as its kind allows and cut to
//! the market's cap as it is added, in exact units. What a method returns ([`Placed`]) is what will be sent; a refused
//! line adds nothing, and is recorded for the host's log.
//!
//! ```
//! # use mtx_addon_kit::decide::*;
//! # fn decide(perp: &Perp, pool: PoolId, intents: &mut Intents) {
//! // On the perp: a post-only bid at its mark, with a client id.
//! intents.on(perp).post_only().client_id(7).bid(perp.mark, Size::new(10).unwrap());
//! // A route that lands whole or not at all: a refused line refuses it.
//! intents.atomic(None, |route| {
//!     route.on(pool).swap(Side::Ask, SwapAmount::Base(Size::new(1_000).unwrap()), Price::new(150).unwrap());
//! });
//! # }
//! ```

use super::{
    feeds::Address,
    market::{BookId, PerpId, PoolId, PriceRange, ReserveId, RfqId, Snapshot, VENUES_MAX, VenueId},
    raw::{RAW_MAX, RawTransaction},
    units::{Bps, Money, Position, Price, Size},
    window::Window,
};
use crate::{Side, TxOptions};

/// The most lines in a step's intents: a quote is three, an atomic route up to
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

/// One line of the intents: an order on a venue, as it will be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    pub venue: VenueId,
    pub intent: Intent,
    pub options: LineOptions,
}

/// What a line asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// Take from the book now, at no worse than `limit`.
    Take {
        side: Side,
        size: Size,
        limit: Price,
    },
    /// Rest on the book at `price`.
    Rest {
        side: Side,
        price: Price,
        size: Size,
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
        limit: Price,
    },
    /// Provide up to `base` and `quote`, over `range` or the whole curve,
    /// to the liquidity position at `position` or a new one.
    AddLiquidity {
        base: Size,
        quote: Money,
        range: Option<PriceRange>,
        position: Option<u8>,
        shape: Option<LiquidityShape>,
    },
    /// Take `share` of a liquidity position out and collect its fees.
    RemoveLiquidity {
        position: Option<u8>,
        share: Bps,
        min_base: Option<Size>,
        min_quote: Option<Money>,
    },
    /// Supply to a lending reserve (or stake); `None` is everything.
    Deposit {
        amount: Option<Size>,
    },
    Withdraw {
        amount: Option<Size>,
    },
    Borrow {
        amount: Option<Size>,
    },
    Repay {
        amount: Option<Size>,
    },
    /// Repay `repay` of `obligation`'s debt here, and take its collateral
    /// at the reserve `collateral`.
    Liquidate {
        obligation: Address,
        collateral: VenueId,
        repay: Size,
        min_received: Option<Size>,
    },
    /// Borrow for the atomic group, repaid with its fee after the group.
    Flash {
        amount: Size,
    },
    /// Refresh the reserve's oracle prices at the head of the transaction.
    PushPrice,
    /// Answer a request for a quote.
    Respond {
        rfq: RfqId,
        bid: Option<Price>,
        ask: Option<Price>,
        size: Option<Size>,
    },
    /// Execute a host-simulated cycle, by its digest.
    Cycle {
        quote: [u8; 32],
    },
}

/// A swap's amount: of the base asset, or of the quote asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapAmount {
    Base(Size),
    Quote(Money),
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

/// How [`OnBook::target_with`] trades toward a position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Pace {
    /// The most to trade in one step.
    pub per_step_max: Size,
    /// Differences smaller than this are left alone.
    pub min_trade: Size,
    /// How far from the mark the orders may fill.
    pub slippage: Bps,
    /// The most each order takes: a larger trade is split into orders of
    /// this size, so none crosses more of the book than a transaction's
    /// compute budget allows. `None` is one order.
    pub slice: Option<Size>,
    /// The most of the venue's traded volume on this step's tape to take.
    pub participation: Option<Bps>,
}

/// The kit's pacing: all of it in one order, any whole lot, and 2% of
/// slippage, as the hosts' targets have defaulted to.
impl Default for Pace {
    fn default() -> Self {
        Pace {
            per_step_max: Size::MAX,
            min_trade: Size::new(1).expect("one lot is in range"),
            slippage: Bps::of(200),
            slice: None,
            participation: None,
        }
    }
}

/// Why a line wasn't added. Nothing was added to the intents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The intents already hold [`LINES_MAX`] lines (or raw transactions).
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

/// What a line came to: what will be sent (a size, or nothing to size), or
/// why nothing was. A refusal is also recorded in the intents, and the host logs
/// it, so a strategy can ignore the value; [`Placed::checked`] gives it back
/// as a `Result` for one that wants to act on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed<T = Size>(Result<T, Refusal>);

impl<T> Placed<T> {
    /// The line's outcome, to use with `?` or `match`.
    pub fn checked(self) -> Result<T, Refusal> {
        self.0
    }

    /// Why nothing was added, if nothing was.
    pub fn refused(&self) -> Option<Refusal> {
        self.0.as_ref().err().copied()
    }

    pub fn is_placed(&self) -> bool {
        self.0.is_ok()
    }
}

/// A line's outcome compares with the `Result` it stands for.
impl<T: PartialEq> PartialEq<Result<T, Refusal>> for Placed<T> {
    fn eq(&self, other: &Result<T, Refusal>) -> bool {
        self.0 == *other
    }
}

impl Placed<Size> {
    /// The size that will be sent: zero if the line was refused.
    pub fn size(&self) -> Size {
        self.0.unwrap_or(Size::ZERO)
    }
}

/// A line the intents refused, and where: what the host logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    pub venue: VenueId,
    pub refusal: Refusal,
}

/// What an atomic group's builder returns: nothing (a refused line refuses
/// the group), or a `Result` for a builder that uses `?`.
pub trait GroupEnd {
    fn into_result(self) -> Result<(), Refusal>;
}

impl GroupEnd for () {
    fn into_result(self) -> Result<(), Refusal> {
        Ok(())
    }
}

impl GroupEnd for Placed<()> {
    fn into_result(self) -> Result<(), Refusal> {
        self.0
    }
}

impl GroupEnd for Result<(), Refusal> {
    fn into_result(self) -> Result<(), Refusal> {
        self
    }
}

/// A step's intents. Only the host makes them, for the market the step
/// reads, so their counts of positions and resting orders are the market's.
#[derive(Debug, Clone, Copy)]
pub struct Intents {
    lines: [Option<Line>; LINES_MAX],
    len: usize,
    raws: [Option<RawTransaction>; RAW_MAX],
    raws_len: usize,
    ledgers: [Option<Ledger>; VENUES_MAX],
    /// Each venue's mark, or its mid, for a target's limits.
    marks: [Option<Price>; VENUES_MAX],
    /// Each venue's traded volume on this step's tape, for participation.
    volumes: [u128; VENUES_MAX],
    /// Whether each venue is in the pools' units, where a quote swap
    /// converts to lots.
    pool_units: [bool; VENUES_MAX],
    /// The next atomic group's id, and the group being built.
    next_group: u32,
    group: Option<Group>,
    /// The lines refused this step, for the host's log.
    refusals: Window<Attempt, LINES_MAX>,
}

/// Two sets of intents are equal when they send the same thing and count the same
/// positions: the log of refused lines, which sends nothing, isn't compared.
/// "A refused line leaves the intents as they were" means this.
impl PartialEq for Intents {
    fn eq(&self, other: &Self) -> bool {
        // Only the lines and raw transactions in use: a reused sheet keeps
        // stale ones past them ([`Intents::reset`]).
        self.len == other.len
            && self.lines[..self.len] == other.lines[..other.len]
            && self.raws_len == other.raws_len
            && self.raws[..self.raws_len] == other.raws[..other.raws_len]
            && self.ledgers == other.ledgers
            && self.marks == other.marks
            && self.volumes == other.volumes
            && self.pool_units == other.pool_units
            && self.next_group == other.next_group
            && self.group == other.group
    }
}

impl Eq for Intents {}

/// An atomic group being built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Group {
    id: u32,
    tx: Option<TxOptions>,
    lines: usize,
    flashes: usize,
    /// The first line the group refused: it refuses the group.
    refused: Option<Refusal>,
}

impl Intents {
    /// An empty sheet for `market`.
    pub fn for_snapshot(market: &Snapshot) -> Intents {
        let mut intents = Intents {
            lines: [None; LINES_MAX],
            len: 0,
            raws: [None; RAW_MAX],
            raws_len: 0,
            ledgers: [None; VENUES_MAX],
            marks: [None; VENUES_MAX],
            volumes: [0; VENUES_MAX],
            pool_units: [false; VENUES_MAX],
            next_group: 1,
            group: None,
            refusals: Window::new(),
        };
        intents.reset(market);
        intents
    }

    /// Empty the intents for `market`, in place: what a driver does every
    /// step instead of building a new one, which would write every line's
    /// and raw transaction's slot again. Lines past those in use are left
    /// as they were and never read.
    pub(crate) fn reset(&mut self, market: &Snapshot) {
        self.len = 0;
        self.raws_len = 0;
        self.next_group = 1;
        self.group = None;
        self.refusals.clear();
        self.ledgers = [None; VENUES_MAX];
        self.marks = [None; VENUES_MAX];
        self.volumes = [0; VENUES_MAX];
        self.pool_units = [false; VENUES_MAX];
        for view in market.venues.iter() {
            self.pool_units[view.id.index()] = view.pool_units;
        }
        self.ledgers[0] = Some(Ledger::new(
            market.limits.cap,
            market.account.position,
            market.account.resting_bids,
            market.account.resting_asks,
        ));
        self.marks[0] = Some(market.prices.mark);
        for view in market.venues.iter().filter(|view| view.id != VenueId::OWN) {
            let position = view.position.unwrap_or_default();
            self.ledgers[view.id.index()] =
                Some(Ledger::new(view.cap, position, Size::ZERO, Size::ZERO));
            self.marks[view.id.index()] = mid(view.best_bid, view.best_ask);
        }
        for trade in market.tape.iter() {
            self.volumes[trade.venue.index()] += trade.size.get() as u128;
        }
        assert!(self.is_empty(), "a reset sheet has no lines");
    }

    /// Intents on `market`, of what its kind allows: a [`PerpId`] or
    /// [`BookId`] (or the [`Perp`](super::Perp) read this step) takes
    /// [`OnBook`]'s orders, a [`PoolId`] (or a pool read this step)
    /// [`OnPool`]'s swaps and liquidity, a [`ReserveId`] (or a reserve read
    /// this step) [`OnReserve`]'s lending, and a request for a quote
    /// ([`Rfq`](super::Rfq)) an answer: any value a watch read that is
    /// [`Watched`] takes what its market's id takes.
    /// Placing on a market an intent its kind can't take doesn't compile.
    pub fn on<P: Place>(&mut self, market: P) -> P::On<'_> {
        market.on(self)
    }

    /// Lines on `venue`, whatever its kind: for the kit's own tests and
    /// proofs, which build their markets by hand.
    pub(crate) fn at(&mut self, venue: VenueId) -> Draft<'_> {
        Draft {
            sheet: self,
            venue,
            options: LineOptions::default(),
        }
    }

    /// Build an atomic group: every line `build` adds lands in one
    /// transaction, sent with `tx`, or none does. A line that would be cut
    /// is refused, and a refused line, an error from `build`, or a group
    /// that breaks a rule ([`Refusal::BadGroup`]) leaves the intents as they were
    /// before.
    pub fn atomic<E: GroupEnd>(
        &mut self,
        tx: Option<TxOptions>,
        build: impl FnOnce(&mut Intents) -> E,
    ) -> Placed<()> {
        assert!(self.group.is_none(), "atomic groups don't nest");
        let before = *self;
        self.group = Some(Group {
            id: self.next_group,
            tx,
            lines: 0,
            flashes: 0,
            refused: None,
        });
        let built = build(self).into_result().and_then(|()| {
            let group = self.group.expect("the group is open while it is built");
            if let Some(refusal) = group.refused {
                return Err(refusal);
            }
            if group.lines == 0 || group.lines > ATOMIC_LINES_MAX || group.flashes > 1 {
                return Err(Refusal::BadGroup);
            }
            Ok(())
        });
        match built {
            Ok(()) => {
                self.group = None;
                self.next_group += 1;
                Placed(Ok(()))
            }
            Err(refusal) => {
                *self = before;
                self.refusals.push(Attempt {
                    venue: VenueId::OWN,
                    refusal,
                });
                Placed(Err(refusal))
            }
        }
    }

    /// Send a raw transaction after the step's orders.
    pub fn raw(&mut self, transaction: RawTransaction) -> Placed<()> {
        let result = if transaction.fresh_signers > super::raw::RAW_FRESH_SIGNERS_MAX
            || self.raws_len == RAW_MAX
        {
            Err(Refusal::Full)
        } else {
            self.raws[self.raws_len] = Some(transaction);
            self.raws_len += 1;
            Ok(())
        };
        self.note(VenueId::OWN, result)
    }

    /// The lines refused this step.
    pub fn refusals(&self) -> impl Iterator<Item = &Attempt> + '_ {
        self.refusals.iter()
    }

    /// Record a line's outcome: a refusal is logged, and refuses the atomic
    /// group being built.
    fn note<T>(&mut self, venue: VenueId, result: Result<T, Refusal>) -> Placed<T> {
        if let Err(refusal) = &result {
            match self.group.as_mut() {
                Some(group) => {
                    group.refused.get_or_insert(*refusal);
                }
                None => self.refusals.push(Attempt {
                    venue,
                    refusal: *refusal,
                }),
            }
        }
        Placed(result)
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

    /// A venue's position if every taking order in the intents fills.
    pub fn position(&self, venue: impl Into<VenueId>) -> Option<i128> {
        let venue = venue.into();
        Some(self.ledgers.get(venue.index())?.as_ref()?.position)
    }

    /// The most a venue's position could be long, or short, if every
    /// resting order there fills too.
    pub fn worst_long(&self, venue: impl Into<VenueId>) -> Option<i128> {
        let venue = venue.into();
        let ledger = self.ledgers.get(venue.index())?.as_ref()?;
        Some(ledger.position + ledger.bids)
    }

    pub fn worst_short(&self, venue: impl Into<VenueId>) -> Option<i128> {
        let venue = venue.into();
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
            if matches!(line.intent, Intent::Flash { .. }) {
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
        size: Size,
        reduce_only: bool,
    ) -> Result<Size, Refusal> {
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
fn mid(bid: Option<Price>, ask: Option<Price>) -> Option<Price> {
    match (bid, ask) {
        (Some(bid), Some(ask)) => Price::new((bid.get() + ask.get()) / 2).ok(),
        (Some(price), None) | (None, Some(price)) => Some(price),
        (None, None) => None,
    }
}

/// Lines on one venue, with options: what the typed drafts ([`OnBook`],
/// [`OnPool`], [`OnReserve`], [`OnRfq`]) place through.
pub(crate) struct Draft<'a> {
    sheet: &'a mut Intents,
    venue: VenueId,
    options: LineOptions,
}

impl<'a> Draft<'a> {
    fn client_id(mut self, id: u64) -> Self {
        self.options.client_id = Some(id);
        self
    }

    fn post_only(mut self) -> Self {
        self.options.time_in_force = TimeInForce::PostOnly;
        self
    }

    fn ioc(mut self) -> Self {
        self.options.time_in_force = TimeInForce::Ioc;
        self
    }

    /// Only shrink the position, never grow or flip it.
    fn reduce_only(mut self) -> Self {
        self.options.reduce_only = true;
        self
    }

    fn expires(mut self, slot: u64) -> Self {
        self.options.expires_slot = Some(slot);
        self
    }

    /// How the line's transaction is sent.
    fn tx(mut self, tx: TxOptions) -> Self {
        self.options.tx = Some(tx);
        self
    }

    fn buy_inner(self, size: Size, limit: Price) -> Result<Size, Refusal> {
        self.take_inner(Side::Bid, size, limit)
    }

    fn sell_inner(self, size: Size, limit: Price) -> Result<Size, Refusal> {
        self.take_inner(Side::Ask, size, limit)
    }

    /// Take on `side` now, at no worse than `limit`.
    fn take_inner(self, side: Side, size: Size, limit: Price) -> Result<Size, Refusal> {
        if limit.is_zero() {
            return Err(Refusal::ZeroPrice);
        }
        let fitted = self
            .sheet
            .fit(self.venue, side, size, self.options.reduce_only)?;
        let venue = self.venue;
        let sheet = self.add(Intent::Take {
            side,
            size: fitted,
            limit,
        })?;
        sheet.ledger_mut(venue).took(side, fitted);
        sheet.assert_within_cap(venue, side);
        Ok(fitted)
    }

    fn bid_inner(self, price: Price, size: Size) -> Result<Size, Refusal> {
        self.rest_inner(Side::Bid, price, size)
    }

    fn ask_inner(self, price: Price, size: Size) -> Result<Size, Refusal> {
        self.rest_inner(Side::Ask, price, size)
    }

    /// Rest on `side` at `price` (or, immediate-or-cancel, take up to it).
    fn rest_inner(self, side: Side, price: Price, size: Size) -> Result<Size, Refusal> {
        if price.is_zero() {
            return Err(Refusal::ZeroPrice);
        }
        let fitted = self
            .sheet
            .fit(self.venue, side, size, self.options.reduce_only)?;
        let (venue, takes) = (self.venue, self.options.time_in_force == TimeInForce::Ioc);
        let sheet = self.add(Intent::Rest {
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
    fn quote_inner(self, bid: Price, ask: Price, size: Size) -> Result<(Size, Size), Refusal> {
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
        .cancel_all_inner()?;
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
        .rest_inner(Side::Bid, bid, size)
        .unwrap_or(Size::ZERO);
        let ask_size = Draft {
            sheet: &mut *sheet,
            venue,
            options: post_only,
        }
        .rest_inner(Side::Ask, ask, size)
        .unwrap_or(Size::ZERO);
        Ok((bid_size, ask_size))
    }

    /// Cancel every resting order on the venue.
    fn cancel_all_inner(self) -> Result<(), Refusal> {
        let venue = self.venue;
        let sheet = self.pass(Intent::CancelAll)?;
        let ledger = sheet.ledger_mut(venue);
        ledger.bids = 0;
        ledger.asks = 0;
        Ok(())
    }

    /// Cancel the resting order with this client id. Its size stays counted
    /// until a cancel-all: the market doesn't say how much of it is left.
    fn cancel_inner(self, client_id: u64) -> Result<(), Refusal> {
        self.pass(Intent::Cancel { client_id }).map(drop)
    }

    /// Trade toward `position`: at most `pace.per_step_max` (and the
    /// participation share of the venue's tape), in orders of at most
    /// `pace.slice`, at no worse than the venue's mark moved by
    /// `pace.slippage` (rounded tighter), cut to the cap. Never past the
    /// target. The size sent in all.
    fn target_inner(self, position: Position, pace: Pace) -> Result<Size, Refusal> {
        let (sheet, venue, options) = (self.sheet, self.venue, self.options);
        let missing = position.wide() - sheet.ledger(venue)?.position;
        let side = if missing > 0 { Side::Bid } else { Side::Ask };
        let missing_lots = Size::clamped(missing.abs());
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
            size = size.min(Size::clamped(allowed.min(i128::MAX as u128) as i128));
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
        let mut sent = Size::ZERO;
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
            match draft.take_inner(side, left.min(slice), limit) {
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
    fn swap_inner(self, side: Side, amount: SwapAmount, limit: Price) -> Result<Size, Refusal> {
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
                Size::clamped(lots.min(i128::MAX as u128) as i128)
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
                    Money::new(share as u64).expect("a share of an amount is in range"),
                )
            }
            SwapAmount::Quote(atoms) => SwapAmount::Quote(atoms),
        };
        let venue = self.venue;
        let sheet = self.add(Intent::Swap {
            side,
            amount: order_amount,
            limit,
        })?;
        sheet.ledger_mut(venue).took(side, fitted);
        sheet.assert_within_cap(venue, side);
        Ok(fitted)
    }

    fn add_liquidity_inner(
        self,
        base: Size,
        quote: Money,
        range: Option<PriceRange>,
        position: Option<u8>,
        shape: Option<LiquidityShape>,
    ) -> Result<(), Refusal> {
        if range.is_some_and(|range| range.lower >= range.upper) {
            return Err(Refusal::Crossed);
        }
        self.pass(Intent::AddLiquidity {
            base,
            quote,
            range,
            position,
            shape,
        })
        .map(drop)
    }

    fn remove_liquidity_inner(
        self,
        position: Option<u8>,
        share: Bps,
        min_base: Option<Size>,
        min_quote: Option<Money>,
    ) -> Result<(), Refusal> {
        self.pass(Intent::RemoveLiquidity {
            position,
            share,
            min_base,
            min_quote,
        })
        .map(drop)
    }

    fn deposit_inner(self, amount: Option<Size>) -> Result<(), Refusal> {
        self.pass(Intent::Deposit { amount }).map(drop)
    }

    fn withdraw_inner(self, amount: Option<Size>) -> Result<(), Refusal> {
        self.pass(Intent::Withdraw { amount }).map(drop)
    }

    fn borrow_inner(self, amount: Option<Size>) -> Result<(), Refusal> {
        self.pass(Intent::Borrow { amount }).map(drop)
    }

    fn repay_inner(self, amount: Option<Size>) -> Result<(), Refusal> {
        self.pass(Intent::Repay { amount }).map(drop)
    }

    fn liquidate_inner(
        self,
        obligation: Address,
        collateral: VenueId,
        repay: Size,
        min_received: Option<Size>,
    ) -> Result<(), Refusal> {
        if repay.is_zero() {
            return Err(Refusal::ZeroSize);
        }
        self.sheet.ledger(collateral)?;
        self.pass(Intent::Liquidate {
            obligation,
            collateral,
            repay,
            min_received,
        })
        .map(drop)
    }

    /// Borrow for the atomic group being built.
    fn flash_inner(self, amount: Size) -> Result<(), Refusal> {
        if self.sheet.group.is_none() {
            return Err(Refusal::FlashOutsideGroup);
        }
        if amount.is_zero() {
            return Err(Refusal::ZeroSize);
        }
        self.pass(Intent::Flash { amount }).map(drop)
    }

    fn push_price_inner(self) -> Result<(), Refusal> {
        self.pass(Intent::PushPrice).map(drop)
    }

    /// Answer a request for a quote.
    fn respond_inner(
        self,
        rfq: RfqId,
        bid: Option<Price>,
        ask: Option<Price>,
        size: Option<Size>,
    ) -> Result<(), Refusal> {
        if let (Some(bid), Some(ask)) = (bid, ask)
            && bid >= ask
        {
            return Err(Refusal::Crossed);
        }
        self.pass(Intent::Respond {
            rfq,
            bid,
            ask,
            size,
        })
        .map(drop)
    }

    fn cycle_inner(self, quote: [u8; 32]) -> Result<(), Refusal> {
        self.pass(Intent::Cycle { quote }).map(drop)
    }

    /// A line that moves no position the intents count, on a venue it knows.
    fn pass(self, order: Intent) -> Result<&'a mut Intents, Refusal> {
        self.sheet.ledger(self.venue)?;
        self.add(order)
    }

    /// Add the line: the intents, for the caller to count it.
    fn add(self, intent: Intent) -> Result<&'a mut Intents, Refusal> {
        self.sheet.push(Line {
            venue: self.venue,
            intent,
            options: self.options,
        })?;
        Ok(self.sheet)
    }

    /// Run `inner` on this draft and record its outcome: what it placed,
    /// or its refusal in the step's log.
    fn place<T>(self, inner: impl FnOnce(Draft<'_>) -> Result<T, Refusal>) -> Placed<T> {
        let Draft {
            sheet,
            venue,
            options,
        } = self;
        let result = inner(Draft {
            sheet: &mut *sheet,
            venue,
            options,
        });
        sheet.note(venue, result)
    }
}

/// Where intents can be placed, and what they can be: see [`Intents::on`].
/// Sealed: the kinds of market are the kit's, so every intent the host
/// receives is one it knows how to send and the mandate's audit knows how to
/// check.
pub trait Place: sealed::Sealed {
    /// What can be placed there.
    type On<'a>;

    fn on(self, intents: &mut Intents) -> Self::On<'_>;
}

mod sealed {
    pub trait Sealed {}
}

macro_rules! place {
    ($($at:ty => $on:ident, |$self:ident| $venue:expr;)*) => {$(
        impl sealed::Sealed for $at {}

        impl Place for $at {
            type On<'a> = $on<'a>;

            fn on($self, intents: &mut Intents) -> $on<'_> {
                $on(intents.at($venue))
            }
        }
    )*};
}

place! {
    PerpId => OnBook, |self| self.venue();
    BookId => OnBook, |self| self.venue();
    PoolId => OnPool, |self| self.venue();
    ReserveId => OnReserve, |self| self.venue();
}

/// A market's value as a watch read it (a [`Perp`](super::Perp), a pool, a
/// lending reserve), which names the market it was read from: intents are
/// placed on it as on its id, `intents.on(&pool)` as `intents.on(pool.venue)`.
/// Open, so a protocol's crate can watch its own markets; what can be placed
/// stays the kit's, since the id is a [`Place`].
pub trait Watched {
    /// The market's typed id, which takes its intents.
    type Id: Place + Copy;

    /// The market it was read from.
    fn market_id(&self) -> Self::Id;
}

impl Watched for super::Perp {
    type Id = PerpId;

    fn market_id(&self) -> PerpId {
        self.venue
    }
}

impl<T: Watched> sealed::Sealed for &T {}

impl<T: Watched> Place for &T {
    type On<'a> = <T::Id as Place>::On<'a>;

    fn on(self, intents: &mut Intents) -> Self::On<'_> {
        self.market_id().on(intents)
    }
}

impl sealed::Sealed for &super::Rfq {}

impl Place for &super::Rfq {
    type On<'a> = OnRfq<'a>;

    fn on(self, intents: &mut Intents) -> OnRfq<'_> {
        OnRfq(intents.at(self.venue), self.id)
    }
}

/// Orders on an order book, a perp's or a spot market's:
/// `intents.on(perp).post_only().bid(price, size)`.
pub struct OnBook<'a>(Draft<'a>);

impl<'a> OnBook<'a> {
    /// Names the order, for [`OnBook::cancel`].
    pub fn client_id(self, id: u64) -> Self {
        OnBook(self.0.client_id(id))
    }

    /// Rests without taking: an order that would cross isn't placed.
    pub fn post_only(self) -> Self {
        OnBook(self.0.post_only())
    }

    /// Takes what it can now and rests nothing.
    pub fn ioc(self) -> Self {
        OnBook(self.0.ioc())
    }

    /// Only brings the position back toward flat.
    pub fn reduce_only(self) -> Self {
        OnBook(self.0.reduce_only())
    }

    /// Rests until `slot`.
    pub fn expires(self, slot: u64) -> Self {
        OnBook(self.0.expires(slot))
    }

    /// How the line's transaction is sent.
    pub fn tx(self, tx: TxOptions) -> Self {
        OnBook(self.0.tx(tx))
    }

    /// Buy up to `size` now, at no more than `limit`.
    pub fn buy(self, size: Size, limit: Price) -> Placed<Size> {
        self.0.place(|draft| draft.buy_inner(size, limit))
    }

    /// Sell up to `size` now, at no less than `limit`.
    pub fn sell(self, size: Size, limit: Price) -> Placed<Size> {
        self.0.place(|draft| draft.sell_inner(size, limit))
    }

    /// Take on `side` now, at no worse than `limit`.
    pub fn take(self, side: Side, size: Size, limit: Price) -> Placed<Size> {
        self.0.place(|draft| draft.take_inner(side, size, limit))
    }

    /// Rest a bid.
    pub fn bid(self, price: Price, size: Size) -> Placed<Size> {
        self.0.place(|draft| draft.bid_inner(price, size))
    }

    /// Rest an ask.
    pub fn ask(self, price: Price, size: Size) -> Placed<Size> {
        self.0.place(|draft| draft.ask_inner(price, size))
    }

    /// Rest on `side` at `price`.
    pub fn rest(self, side: Side, price: Price, size: Size) -> Placed<Size> {
        self.0.place(|draft| draft.rest_inner(side, price, size))
    }

    /// Cancel what rests, then rest a post-only bid and ask of up to `size`
    /// each.
    pub fn quote(self, bid: Price, ask: Price, size: Size) -> Placed<(Size, Size)> {
        self.0.place(|draft| draft.quote_inner(bid, ask, size))
    }

    /// Cancel the resting order named `client_id`.
    pub fn cancel(self, client_id: u64) -> Placed<()> {
        self.0.place(|draft| draft.cancel_inner(client_id))
    }

    /// Cancel every resting order.
    pub fn cancel_all(self) -> Placed<()> {
        self.0.place(|draft| draft.cancel_all_inner())
    }

    /// Trade toward `position` at the kit's pacing ([`Pace::default`]).
    pub fn target(self, position: impl Into<Position>) -> Placed<Size> {
        self.target_with(position, Pace::default())
    }

    /// Trade toward `position` at `pace`.
    pub fn target_with(self, position: impl Into<Position>, pace: Pace) -> Placed<Size> {
        let position = position.into();
        self.0.place(|draft| draft.target_inner(position, pace))
    }
}

/// Swaps and liquidity on a pool: `intents.on(pool).swap(side, amount, limit)`.
pub struct OnPool<'a>(Draft<'a>);

impl<'a> OnPool<'a> {
    /// How the line's transaction is sent.
    pub fn tx(self, tx: TxOptions) -> Self {
        OnPool(self.0.tx(tx))
    }

    /// Swap, at an average price no worse than `limit`.
    pub fn swap(self, side: Side, amount: SwapAmount, limit: Price) -> Placed<Size> {
        self.0.place(|draft| draft.swap_inner(side, amount, limit))
    }

    /// Provide up to `base` and `quote`, over `range` or the whole curve, to
    /// the liquidity position at `position` or a new one.
    pub fn add_liquidity(
        self,
        base: Size,
        quote: Money,
        range: Option<PriceRange>,
        position: Option<u8>,
        shape: Option<LiquidityShape>,
    ) -> Placed<()> {
        self.0
            .place(|draft| draft.add_liquidity_inner(base, quote, range, position, shape))
    }

    /// Take `share` of a liquidity position out and collect its fees.
    pub fn remove_liquidity(
        self,
        position: Option<u8>,
        share: Bps,
        min_base: Option<Size>,
        min_quote: Option<Money>,
    ) -> Placed<()> {
        self.0
            .place(|draft| draft.remove_liquidity_inner(position, share, min_base, min_quote))
    }

    /// Execute a cycle the host simulated, by its quote's digest.
    pub fn cycle(self, quote: [u8; 32]) -> Placed<()> {
        self.0.place(|draft| draft.cycle_inner(quote))
    }
}

/// Lending on a reserve: `intents.on(usdc).repay(None)`.
pub struct OnReserve<'a>(Draft<'a>);

impl<'a> OnReserve<'a> {
    /// How the line's transaction is sent.
    pub fn tx(self, tx: TxOptions) -> Self {
        OnReserve(self.0.tx(tx))
    }

    /// Supply `amount` (or stake it); `None` is everything held.
    pub fn deposit(self, amount: Option<Size>) -> Placed<()> {
        self.0.place(|draft| draft.deposit_inner(amount))
    }

    pub fn withdraw(self, amount: Option<Size>) -> Placed<()> {
        self.0.place(|draft| draft.withdraw_inner(amount))
    }

    pub fn borrow(self, amount: Option<Size>) -> Placed<()> {
        self.0.place(|draft| draft.borrow_inner(amount))
    }

    pub fn repay(self, amount: Option<Size>) -> Placed<()> {
        self.0.place(|draft| draft.repay_inner(amount))
    }

    /// Repay `repay` of `obligation`'s debt here and take its collateral at
    /// the reserve `collateral`, at least `min_received` of it if given.
    pub fn liquidate(
        self,
        obligation: Address,
        collateral: ReserveId,
        repay: Size,
        min_received: Option<Size>,
    ) -> Placed<()> {
        self.0.place(|draft| {
            draft.liquidate_inner(obligation, collateral.venue(), repay, min_received)
        })
    }

    /// Borrow `amount` for the atomic group being built, repaid with its fee
    /// after the group's last line. Outside a group it is refused.
    pub fn flash(self, amount: Size) -> Placed<()> {
        self.0.place(|draft| draft.flash_inner(amount))
    }

    /// Refresh the reserve's oracle prices at the head of the transaction.
    pub fn push_price(self) -> Placed<()> {
        self.0.place(|draft| draft.push_price_inner())
    }
}

/// An answer to a request for a quote: `intents.on(rfq).respond(..)`.
pub struct OnRfq<'a>(Draft<'a>, RfqId);

impl<'a> OnRfq<'a> {
    /// The last slot the answer can be taken at.
    pub fn expires(self, slot: u64) -> Self {
        OnRfq(self.0.expires(slot), self.1)
    }

    /// How the line's transaction is sent.
    pub fn tx(self, tx: TxOptions) -> Self {
        OnRfq(self.0.tx(tx), self.1)
    }

    /// Answer with a bid, an ask, or both, for up to `size`.
    pub fn respond(self, bid: Option<Price>, ask: Option<Price>, size: Option<Size>) -> Placed<()> {
        let rfq = self.1;
        self.0
            .place(|draft| draft.respond_inner(rfq, bid, ask, size))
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
    /// The position before the intents, and what its taking orders bought and
    /// sold: what a reduce-only line is measured against.
    start: i128,
    bought: i128,
    sold: i128,
}

impl Ledger {
    fn new(cap: Size, position: Position, bids: Size, asks: Size) -> Ledger {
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
    fn room(&self, side: Side) -> Size {
        match side {
            Side::Bid => Size::clamped(self.cap - self.position - self.bids),
            Side::Ask => Size::clamped(self.cap + self.position - self.asks),
        }
    }

    /// How much a reduce-only order on `side` may trade before it could pass
    /// flat: earlier orders and resting ones on its side filled, none that
    /// grows the position.
    fn reduce_room(&self, side: Side) -> Size {
        match side {
            Side::Bid => Size::clamped(-(self.start + self.bought + self.bids)),
            Side::Ask => Size::clamped(self.start - self.sold - self.asks),
        }
    }

    fn fit(&self, side: Side, size: Size, reduce_only: bool) -> Size {
        let capped = size.min(self.room(side));
        let fitted = if reduce_only {
            capped.min(self.reduce_room(side))
        } else {
            capped
        };
        assert!(fitted <= size, "an order is cut, never grown");
        fitted
    }

    fn took(&mut self, side: Side, size: Size) {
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
