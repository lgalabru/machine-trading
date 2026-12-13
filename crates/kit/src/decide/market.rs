//! What a decision reads: the session once, and the market at every step.
//!
//! [`Market`] is small `Copy` values in exact units with fixed capacities,
//! so a step is a pure function of plain data and a proof can range over
//! it. [`Session`] is read once, by `init`, and carries the names and text
//! a strategy resolves there into the indices its state keeps
//! ([`Session::venue`]).

use super::{
    edge::Scale,
    feeds::Address,
    units::{Fraction, Lots, PreciseTicks, QuoteAtoms, SignedLots, SignedQuoteAtoms, Ticks},
    window::Window,
};
use crate::Side;

/// The most venues a session has: the largest benchmark universe has
/// twelve (`backrun-thin-pools`).
pub const VENUES_MAX: usize = 16;

/// The most book levels each way a venue reports: the hosts report twenty
/// (`grader::spot::MAX_DEPTH_LEVELS`).
pub const DEPTH_MAX: usize = 20;

/// The most trades a step reports across its venues: a busy perp step has a
/// few dozen; more are counted as dropped.
pub const TAPE_MAX: usize = 64;

/// The most of the strategy's own fills a step reports.
pub const FILLS_MAX: usize = 32;

/// The most of its orders resting on one venue a step reports.
pub const ORDERS_MAX: usize = 32;

/// The most liquidity positions in one pool.
pub const LIQUIDITY_MAX: usize = 4;

/// The most requests for quotes open at one step.
pub const RFQS_MAX: usize = 8;

/// The most pending intents that wake one step.
pub const PENDING_MAX: usize = 16;

/// The most order statuses a step reports: one per line and raw
/// transaction of the previous sheet.
pub const SENDS_MAX: usize = super::sheet::LINES_MAX + super::raw::RAW_MAX;

/// A venue of the session: its place in [`Session::venues`]. The session's
/// own market is [`VenueId::OWN`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VenueId(u8);

impl VenueId {
    pub const OWN: VenueId = VenueId(0);

    /// The venue at `index` of the session's venues, if a session can have
    /// one there.
    pub const fn new(index: usize) -> Option<VenueId> {
        if index < VENUES_MAX {
            Some(VenueId(index as u8))
        } else {
            None
        }
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

#[cfg(kani)]
impl kani::Arbitrary for VenueId {
    fn any() -> Self {
        let index: u8 = kani::any();
        kani::assume((index as usize) < VENUES_MAX);
        VenueId(index)
    }
}

/// What a venue trades.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VenueKind {
    /// A perpetual future on an order book.
    Perp,
    /// A spot order book.
    Book,
    /// A pool: constant product, concentrated liquidity or bins.
    Pool,
    /// A lending reserve.
    Lending,
    /// A stake pool.
    StakePool,
}

/// The market at one step.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Market {
    pub clock: Clock,
    /// The session's own market: its prices, the account there and the
    /// mandate's limits on it. [`Market::venues`] holds it too, first.
    pub prices: Prices,
    pub account: Account,
    pub limits: Limits,
    /// Every venue of the session, in [`Session::venues`]' order.
    pub venues: Window<VenueView, VENUES_MAX>,
    /// Every trade since the previous step, on every venue, oldest first:
    /// empty where the session reports no tape.
    pub tape: Window<Trade, TAPE_MAX>,
    /// The strategy's own trades since the previous step.
    pub fills: Window<Fill, FILLS_MAX>,
    /// What became of every order the previous sheet planned.
    pub sends: Window<SendStatus, SENDS_MAX>,
    /// Requests for quotes open now.
    pub rfqs: Window<Rfq, RFQS_MAX>,
    /// The fee market, where the session reports it.
    pub fees: Option<Fees>,
    /// On a trigger step, the transaction the step ended right behind.
    pub trigger: Option<Trigger>,
    /// On a step woken by pending intents (`docs/rfd/0007`), the intents.
    pub pending: Window<mtx_core::pending::Pending, PENDING_MAX>,
    /// The world's clock, in Unix seconds, where the session reports it.
    pub unix_timestamp: Option<i64>,
}

impl Market {
    /// How much further the account may draw down before the mandate's
    /// limit: zero once it is used up.
    pub fn drawdown_room(&self) -> QuoteAtoms {
        self.limits
            .drawdown_max
            .saturating_sub(self.account.drawdown)
    }

    /// A venue's view this step, if the host read it: found by its id, as
    /// a step lists only the venues it has a view of.
    pub fn venue(&self, id: VenueId) -> Option<&VenueView> {
        self.venues.iter().find(|view| view.id == id)
    }
}

/// Where the session is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Clock {
    /// The step, from zero, and how many are left after it.
    pub step: u64,
    pub steps_left: u64,
    /// The slot the chain is at.
    pub slot: u64,
}

impl Clock {
    /// Whether this is the session's last step: what is sent now is the last
    /// chance to change the position.
    pub fn is_last(&self) -> bool {
        self.steps_left == 0
    }
}

/// The own venue's prices.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Prices {
    /// The mark, which values the account; the oracle; and the venue's
    /// index price.
    pub mark: Ticks,
    pub oracle: Ticks,
    pub index: Ticks,
    /// The book's best bid and ask: `None` for an empty side.
    pub best_bid: Option<Ticks>,
    pub best_ask: Option<Ticks>,
    /// The mark, oracle and index as the venue states them, finer than a
    /// tick: what a strategy measures moves against. The whole-tick fields
    /// above are these rounded to the nearest tick.
    pub mark_precise: PreciseTicks,
    pub oracle_precise: PreciseTicks,
    pub index_precise: PreciseTicks,
}

/// The strategy's account on the own venue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Account {
    pub position: SignedLots,
    /// What rests on the book each way: every order placed since the last
    /// cancel, counted as if it all fills.
    pub resting_bids: Lots,
    pub resting_asks: Lots,
    /// The profit and loss since the session started, marked to market;
    /// its peak; and how far it is below it.
    pub pnl: SignedQuoteAtoms,
    pub peak_pnl: SignedQuoteAtoms,
    pub drawdown: QuoteAtoms,
}

/// The mandate's limits on the own venue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Limits {
    /// The position cap, either way.
    pub cap: Lots,
    /// The drawdown the mandate allows.
    pub drawdown_max: QuoteAtoms,
}

/// A venue at one step, in its own units ([`VenueInfo::scale`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VenueView {
    pub id: VenueId,
    /// The book's best bid and ask, or a pool's prices for a small trade
    /// each way.
    pub best_bid: Option<Ticks>,
    pub best_ask: Option<Ticks>,
    /// The top of the book, best first, where the session reports depth.
    pub depth: Option<Book>,
    /// The strategy's position there, if the session reads it.
    pub position: Option<SignedLots>,
    /// The mandate's cap there, either way.
    pub cap: Lots,
    /// Its orders resting there.
    pub orders: Window<OpenOrder, ORDERS_MAX>,
    /// Its liquidity positions there (a pool).
    pub liquidity: Window<LiquidityPosition, LIQUIDITY_MAX>,
    /// Its supply and debt there (a lending reserve).
    pub lending: Option<LendingPosition>,
    /// Whether the venue is in the pools' units ([`Scale::POOL`]), where a
    /// swap counted in the quote asset converts to lots exactly.
    pub pool_units: bool,
}

/// The top of a book, best first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Book {
    pub bids: Window<Level, DEPTH_MAX>,
    pub asks: Window<Level, DEPTH_MAX>,
}

/// A price level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub price: Ticks,
    pub size: Lots,
}

/// One of the strategy's orders resting on a book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenOrder {
    pub client_id: Option<u64>,
    pub side: Side,
    pub price: Ticks,
    /// Lots left.
    pub size: Lots,
}

/// A price range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct PriceRange {
    pub lower: Ticks,
    pub upper: Ticks,
}

/// One of the strategy's liquidity positions in a pool: what it holds and
/// its uncollected fees, base in lots and quote in atoms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiquidityPosition {
    /// Where it provides liquidity; `None` for the whole curve.
    pub range: Option<PriceRange>,
    pub base: Lots,
    pub quote: QuoteAtoms,
    pub fees_base: Lots,
    pub fees_quote: QuoteAtoms,
}

/// The strategy's account at a lending reserve, in the reserve's asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LendingPosition {
    pub supplied: Lots,
    pub borrowed: Lots,
    /// The obligation's liquidation threshold over its debt: liquidatable
    /// below one. `None` without debt.
    pub health: Option<Fraction>,
}

/// Which side of a trade the strategy was on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Taker,
    Maker,
}

/// A trade on a venue's tape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trade {
    pub venue: VenueId,
    pub slot: u64,
    /// The taker's side.
    pub taker_side: Side,
    pub price: Ticks,
    pub size: Lots,
    /// The strategy's part in it, if it had one.
    pub own: Option<Role>,
}

/// One of the strategy's own fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fill {
    pub venue: VenueId,
    pub slot: u64,
    /// The strategy's side: [`Side::Bid`] bought.
    pub side: Side,
    pub price: Ticks,
    pub size: Lots,
    pub role: Role,
}

/// A request for a quote, which [`Sheet::respond`](super::Sheet::respond)
/// answers by its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rfq {
    pub id: RfqId,
    pub venue: VenueId,
    /// The requester's side: [`Side::Bid`] wants to buy. `None` asks both.
    pub side: Option<Side>,
    pub size: Lots,
    /// The last slot a response is taken at.
    pub deadline_slot: u64,
}

/// A request for a quote: its place in [`Market::rfqs`] at this step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct RfqId(pub(crate) u8);

/// A transaction signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signature(pub [u8; 64]);

/// The most bytes of a send's reason a strategy reads: enough for the
/// host's short reasons ("cut to the cap", "blockhash expired").
pub const REASON_BYTES_MAX: usize = 96;

/// A send's reason, as text.
pub type Reason = super::raw::Bytes<REASON_BYTES_MAX>;

/// What became of an order the previous sheet planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendStatus {
    /// The step that planned it.
    pub step: u64,
    pub source: SendSource,
    /// The venue it went to; `None` for a raw transaction.
    pub venue: Option<VenueId>,
    pub client_id: Option<u64>,
    pub expires_slot: Option<u64>,
    pub state: SendState,
    /// Why it failed or wasn't sent, as the host says it, cut to
    /// [`REASON_BYTES_MAX`] bytes; the host's log keeps the whole text.
    pub reason: Option<Reason>,
    /// The slot it landed in, its fee in lamports, and its tip.
    pub slot: Option<u64>,
    pub fee: Option<u64>,
    pub tip: Option<u64>,
}

/// Where an order came from: a line of the sheet, or a raw transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendSource {
    Line(u8),
    Raw(u8),
}

/// What became of an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendState {
    /// Accepted for submission; execution not observed yet.
    Submitted,
    /// An answer to a request for a quote was accepted.
    Responded,
    /// It executed.
    Landed(Option<Signature>),
    /// It was sent, or checked, and failed; its signature if it ran.
    Failed(Option<Signature>),
    /// It wasn't sent.
    NotSent,
    /// It is held, and may land later.
    Delayed,
    /// Its blockhash expired before it landed.
    Expired,
}

impl SendState {
    pub fn landed(&self) -> bool {
        matches!(self, SendState::Landed(_))
    }
}

/// The fee market.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fees {
    /// Recent priority fees, micro-lamports per compute unit, as
    /// `(percentile, price)`.
    pub cu_prices: Window<(u8, u64), 8>,
    /// The tip floor for a bundle, in lamports.
    pub tip_floor: Option<u64>,
    /// The next slots' leaders, in order.
    pub leaders: Window<Address, 4>,
}

/// The transaction a trigger step ended right behind: it has landed, or
/// (`predicted`) has only been seen before replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trigger {
    pub signature: Signature,
    pub slot: u64,
    /// Where it traded, if the session knows the venue.
    pub venue: Option<VenueId>,
    /// The trader's side: [`Side::Ask`] sold the base.
    pub side: Side,
    /// Its size, in the venue's lots.
    pub size: Lots,
    pub predicted: bool,
}

/// The session, as [`Strategy::init`](super::Strategy::init) sees it: read
/// once, so it may hold names and text.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    /// Steps in the session, slots per step, and the slots it starts and
    /// ends at.
    pub steps: u64,
    pub slots_per_step: u64,
    pub start_slot: u64,
    pub end_slot: u64,
    /// What the steps report beyond prices: the tape, depth, the world's
    /// clock, the fee market.
    pub reports: crate::Reports,
    /// The market traded, as the venue names it (`SPCX`).
    pub symbol: String,
    /// The mark and the oracle when the session starts.
    pub start_mark: Ticks,
    pub start_oracle: Ticks,
    pub limits: Limits,
    /// The same in every run of the session: for a strategy that wants
    /// randomness.
    pub seed: u64,
    /// The own venue's units.
    pub scale: Scale,
    /// Every venue, the own one first: a [`VenueId`] is a place here.
    pub venues: Vec<VenueInfo>,
    /// The mandate, as the grader audits it.
    pub mandate: crate::Mandate,
    /// The key the strategy's orders are signed with.
    pub authority: Option<Address>,
    /// The venues' metadata, as the session publishes it: for Phoenix its
    /// `/exchange` response; for a pool session, each pool's program,
    /// mints and lookup table. Read it in `init`.
    pub metadata: String,
    /// The task's variables ([`crate::SESSION_VARS`]).
    pub vars: Vec<(String, String)>,
    /// Whether the session applies the sheet's transaction options.
    pub applies_tx_options: bool,
}

impl Session {
    /// The venue the session names `name` (`kamino:money-market:SOL`).
    pub fn venue(&self, name: &str) -> Option<VenueId> {
        self.venues
            .iter()
            .find(|venue| venue.name == name)
            .map(|venue| venue.id)
    }

    /// A task variable, if the session set it.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, value)| value.as_str())
    }
}

/// A venue the session knows.
#[derive(Debug, Clone, PartialEq)]
pub struct VenueInfo {
    pub id: VenueId,
    /// As the mandate's universe writes it (`phoenix:perp:SPCX`).
    pub name: String,
    pub kind: VenueKind,
    pub address: Option<Address>,
    /// Whether the session can send orders there.
    pub tradable: bool,
    /// Its units.
    pub scale: Scale,
    /// The mandate's cap there, either way.
    pub cap: Lots,
}
