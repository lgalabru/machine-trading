//! What a strategy is given: the session once, in `start`, and the step's
//! [`Now`] at every step.
//!
//! [`Session`] carries the names and text a strategy resolves in `start`
//! into the typed ids its state keeps ([`Session::perp`], [`Session::pool`],
//! …). [`Snapshot`], the market a step is converted from, is `Copy` values
//! in exact units with fixed capacities, so a step is a pure function of
//! plain data and a proof can range over it.

use super::{
    edge::Scale,
    feeds::Address,
    units::{FinePrice, Fraction, Money, Pnl, Position, Price, Size},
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
/// transaction of the previous step's intents.
pub const SENDS_MAX: usize = super::sheet::LINES_MAX + super::raw::RAW_MAX;

/// A venue of the session: its place in [`Session::venues`]. Placing
/// intents takes a typed id instead ([`PerpId`], [`BookId`], [`PoolId`],
/// [`ReserveId`]); a plain one is what [`Venue`](super::Venue) and
/// [`Tape`](super::Tape) watch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VenueId(u8);

impl VenueId {
    /// The task's own market, first in the universe: the host's, not a
    /// strategy's, which names its markets ([`Session::market`]).
    #[doc(hidden)]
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

/// A market's id with its kind: what [`Session::perp`], [`Session::book`],
/// [`Session::pool`] and [`Session::reserve`] give, so the kind of market an
/// intent is placed on, and the watch that reads it, is checked when the
/// strategy is compiled. Each converts to the plain [`VenueId`] a
/// [`Venue`](super::Venue) or [`Tape`](super::Tape) watch takes.
macro_rules! market_ids {
    ($($(#[$doc:meta])* $name:ident => $kind:ident,)*) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(VenueId);

        impl $name {
            /// The kind every market of this id is.
            pub const KIND: VenueKind = VenueKind::$kind;

            /// `venue`, taken to be of this kind without the session's
            /// word: for a test that builds its own snapshot. A strategy
            /// gets its ids from [`Session`].
            pub const fn unchecked(venue: VenueId) -> $name {
                $name(venue)
            }

            pub const fn venue(self) -> VenueId {
                self.0
            }
        }

        impl From<$name> for VenueId {
            fn from(id: $name) -> VenueId {
                id.0
            }
        }

        #[cfg(kani)]
        impl kani::Arbitrary for $name {
            fn any() -> Self {
                $name(kani::any())
            }
        }
    )*};
}

market_ids! {
    /// A perpetual future's id.
    PerpId => Perp,
    /// A spot order book's id.
    BookId => Book,
    /// A pool's id.
    PoolId => Pool,
    /// A lending reserve's id.
    ReserveId => Lending,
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
pub struct Snapshot {
    pub clock: Clock,
    /// The session's own market: its prices, the account there and the
    /// mandate's limits on it. [`Snapshot::venues`] holds it too, first.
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
    /// What became of every order the previous step's intents planned.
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
    /// The own market's units: what [`Snapshot::show`] and
    /// [`Snapshot::show_price`] print through.
    pub scale: Scale,
}

/// The step a strategy decides in: where the session is, how the account
/// stands, what became of the last orders, and what happened since. Nothing
/// venue-specific: a strategy watches the venues it trades ([`Strategy::Watch`](super::Strategy::Watch)).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Now {
    /// The step, from zero; how many are left after it; the slot the chain
    /// is at; and the world's clock, in Unix seconds, where the session
    /// reports it.
    pub step: u64,
    pub steps_left: u64,
    pub slot: u64,
    pub unix_timestamp: Option<i64>,
    /// The account's profit and loss since the session started, marked to
    /// market; its peak; how far it is below it; and the drawdown the
    /// mandate allows.
    pub pnl: Pnl,
    pub peak_pnl: Pnl,
    pub drawdown: Money,
    pub drawdown_max: Money,
    /// What became of every order the previous step sent, and the
    /// strategy's own fills since.
    pub sends: Window<SendStatus, SENDS_MAX>,
    pub fills: Window<Fill, FILLS_MAX>,
    /// Requests for quotes open now.
    pub rfqs: Window<Rfq, RFQS_MAX>,
    /// The fee market, where the session reports it.
    pub fees: Option<Fees>,
    /// On a trigger step, the transaction the step ended right behind.
    pub trigger: Option<Trigger>,
    /// On a step woken by pending intents, the intents.
    pub pending: Window<mtx_core::pending::Pending, PENDING_MAX>,
    /// The main market's units: what money prints through.
    pub scale: Scale,
}

impl Now {
    /// Whether this is the session's last step: what is sent now is the
    /// last chance to change a position.
    pub fn is_last(&self) -> bool {
        self.steps_left == 0
    }

    /// How much further the account may draw down before the mandate's
    /// limit: zero once it is used up.
    pub fn drawdown_room(&self) -> Money {
        self.drawdown_max.saturating_sub(self.drawdown)
    }

    /// Money as the quote asset writes it, for a log line: `$12.50`.
    pub fn show_money(&self, money: Money) -> impl std::fmt::Display {
        self.scale.show_money(money)
    }
}

impl Snapshot {
    /// The step as a strategy sees it: what the driver hands `step`, and
    /// what a test that builds its own snapshot steps a strategy with.
    pub fn now(&self) -> Now {
        Now {
            step: self.clock.step,
            steps_left: self.clock.steps_left,
            slot: self.clock.slot,
            unix_timestamp: self.unix_timestamp,
            pnl: self.account.pnl,
            peak_pnl: self.account.peak_pnl,
            drawdown: self.account.drawdown,
            drawdown_max: self.limits.drawdown_max,
            sends: self.sends,
            fills: self.fills,
            rfqs: self.rfqs,
            fees: self.fees,
            trigger: self.trigger,
            pending: self.pending,
            scale: self.scale,
        }
    }

    /// The own market's mark.
    pub fn mark(&self) -> Price {
        self.prices.mark
    }

    /// The position on the own market.
    pub fn position(&self) -> Position {
        self.account.position
    }

    /// The mandate's cap on the own market, either way.
    pub fn cap(&self) -> Size {
        self.limits.cap
    }

    /// Whether the account holds nothing on the own market.
    pub fn flat(&self) -> bool {
        self.account.position == Position::ZERO
    }

    /// Whether it is long.
    pub fn long(&self) -> bool {
        self.account.position > Position::ZERO
    }

    /// Whether it is short.
    pub fn short(&self) -> bool {
        self.account.position < Position::ZERO
    }

    /// Size as the venue writes them, for a log line: `0.500`.
    pub fn show(&self, lots: Size) -> impl std::fmt::Display {
        self.scale.show(lots)
    }

    /// A price as the venue writes it, for a log line: `$143.11`.
    pub fn show_price(&self, ticks: Price) -> impl std::fmt::Display {
        self.scale.show_price(ticks)
    }

    /// How much further the account may draw down before the mandate's
    /// limit: zero once it is used up.
    pub fn drawdown_room(&self) -> Money {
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
    pub mark: Price,
    pub oracle: Price,
    pub index: Price,
    /// The book's best bid and ask: `None` for an empty side.
    pub best_bid: Option<Price>,
    pub best_ask: Option<Price>,
    /// The mark, oracle and index as the venue states them, finer than a
    /// tick: what a strategy measures moves against. The whole-tick fields
    /// above are these rounded to the nearest tick.
    pub mark_precise: FinePrice,
    pub oracle_precise: FinePrice,
    pub index_precise: FinePrice,
}

/// The strategy's account on the own venue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Account {
    pub position: Position,
    /// What rests on the book each way: every order placed since the last
    /// cancel, counted as if it all fills.
    pub resting_bids: Size,
    pub resting_asks: Size,
    /// The profit and loss since the session started, marked to market;
    /// its peak; and how far it is below it.
    pub pnl: Pnl,
    pub peak_pnl: Pnl,
    pub drawdown: Money,
}

/// The mandate's limits on the own venue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Limits {
    /// The position cap, either way.
    pub cap: Size,
    /// The drawdown the mandate allows.
    pub drawdown_max: Money,
}

/// A venue at one step, in its own units ([`VenueInfo::scale`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VenueView {
    pub id: VenueId,
    /// The book's best bid and ask, or a pool's prices for a small trade
    /// each way.
    pub best_bid: Option<Price>,
    pub best_ask: Option<Price>,
    /// The top of the book, best first, where the session reports depth.
    pub depth: Option<Book>,
    /// The strategy's position there, if the session reads it.
    pub position: Option<Position>,
    /// The mandate's cap there, either way.
    pub cap: Size,
    /// Its orders resting there.
    pub orders: Window<OpenOrder, ORDERS_MAX>,
    /// Its liquidity positions there (a pool).
    pub liquidity: Window<LiquidityPosition, LIQUIDITY_MAX>,
    /// Its supply and debt there (a lending reserve).
    pub lending: Option<LendingPosition>,
    /// Whether the venue is in the pools' units ([`Scale::POOL`]), where a
    /// swap counted in the quote asset converts to lots exactly.
    pub pool_units: bool,
    /// The venue's units: what its sizes and prices print through.
    pub scale: Scale,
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
    pub price: Price,
    pub size: Size,
}

/// One of the strategy's orders resting on a book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenOrder {
    pub client_id: Option<u64>,
    pub side: Side,
    pub price: Price,
    /// Size left.
    pub size: Size,
}

/// A price range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct PriceRange {
    pub lower: Price,
    pub upper: Price,
}

/// One of the strategy's liquidity positions in a pool: what it holds and
/// its uncollected fees, base in lots and quote in atoms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiquidityPosition {
    /// Where it provides liquidity; `None` for the whole curve.
    pub range: Option<PriceRange>,
    pub base: Size,
    pub quote: Money,
    pub fees_base: Size,
    pub fees_quote: Money,
}

/// The strategy's account at a lending reserve, in the reserve's asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LendingPosition {
    pub supplied: Size,
    pub borrowed: Size,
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
    pub price: Price,
    pub size: Size,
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
    pub price: Price,
    pub size: Size,
    pub role: Role,
}

/// A request for a quote, which [`Intents::on`](super::Intents::on)
/// answers by its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rfq {
    pub id: RfqId,
    pub venue: VenueId,
    /// The requester's side: [`Side::Bid`] wants to buy. `None` asks both.
    pub side: Option<Side>,
    pub size: Size,
    /// The last slot a response is taken at.
    pub deadline_slot: u64,
}

/// A request for a quote: its place in [`Snapshot::rfqs`] at this step.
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

/// What became of an order the previous step's intents planned.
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

/// Where an order came from: a line of the intents, or a raw transaction.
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

impl Trigger {
    /// Whether it traded on `market`: `now.trigger` on one of the pools a
    /// strategy watches (`trigger.is_on(pool.venue)`).
    pub fn is_on(&self, market: impl Into<VenueId>) -> bool {
        self.venue == Some(market.into())
    }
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
    pub size: Size,
    pub predicted: bool,
}

/// The session, as [`Strategy::start`](super::Strategy::start) sees it:
/// read once, so it may hold names and text. What is about one market (its
/// symbol, units, starting prices and cap) is on that market's
/// [`VenueInfo`], not here: a session may span several.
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
    /// The drawdown the mandate allows the whole account, in the units the
    /// account's profit and loss is reported in ([`Now::scale`]).
    pub drawdown_max: Money,
    /// The same in every run of the session: for a strategy that wants
    /// randomness.
    pub seed: u64,
    /// The mandate's universe: every market the session may watch or
    /// trade, the task's own first. A [`VenueId`] is a place here.
    pub venues: Vec<VenueInfo>,
    /// The mandate, as the grader audits it.
    pub mandate: crate::Mandate,
    /// The key the strategy's orders are signed with.
    pub authority: Option<Address>,
    /// The venues' metadata, as the session publishes it: for Phoenix its
    /// `/exchange` response; for a pool session, each pool's program,
    /// mints and lookup table.
    pub metadata: String,
    /// The task's variables ([`crate::SESSION_VARS`]).
    pub vars: Vec<(String, String)>,
    /// Whether the session applies the orders' transaction options.
    pub applies_tx_options: bool,
}

impl Session {
    /// The market named `name` (`phoenix:perp:SOL`,
    /// `kamino:money-market:SOL`, `orca:amm:<pool address>`), as the session
    /// lists the universe's markets: the universe's own id, or, where it
    /// admits several with a wildcard (`orca:amm:*`), each one's id with its
    /// address. Or why the session has none: a strategy names what it trades, and a session without it
    /// is refused before the first step.
    pub fn market(&self, name: &str) -> Result<&VenueInfo, Unresolved> {
        self.venues
            .iter()
            .find(|venue| venue.name == name)
            .ok_or_else(|| Unresolved::NotInUniverse(name.to_string()))
    }

    /// The market named `name`, which must be a perpetual future.
    pub fn perp(&self, name: &str) -> Result<Listed<'_, PerpId>, Unresolved> {
        self.of_kind(name, VenueKind::Perp).map(|info| Listed {
            id: PerpId(info.id),
            info,
        })
    }

    /// The market named `name`, which must be a spot order book.
    pub fn book(&self, name: &str) -> Result<Listed<'_, BookId>, Unresolved> {
        self.of_kind(name, VenueKind::Book).map(|info| Listed {
            id: BookId(info.id),
            info,
        })
    }

    /// The market named `name`, which must be a pool.
    pub fn pool(&self, name: &str) -> Result<Listed<'_, PoolId>, Unresolved> {
        self.of_kind(name, VenueKind::Pool).map(|info| Listed {
            id: PoolId(info.id),
            info,
        })
    }

    /// The market named `name`, which must be a lending reserve.
    pub fn reserve(&self, name: &str) -> Result<Listed<'_, ReserveId>, Unresolved> {
        self.of_kind(name, VenueKind::Lending).map(|info| Listed {
            id: ReserveId(info.id),
            info,
        })
    }

    fn of_kind(&self, name: &str, kind: VenueKind) -> Result<&VenueInfo, Unresolved> {
        let venue = self.market(name)?;
        if venue.kind == kind {
            Ok(venue)
        } else {
            Err(Unresolved::WrongKind {
                name: name.to_string(),
                expected: kind,
                found: venue.kind,
            })
        }
    }

    /// The task's own market, first in the universe: for a strategy written
    /// to run on any task (a starter, a probe). A strategy written for one
    /// market names it with [`Session::market`] instead.
    pub fn task_market(&self) -> &VenueInfo {
        assert!(
            !self.venues.is_empty(),
            "a session always has the task's market"
        );
        &self.venues[0]
    }

    /// The task's own market, which must be a perpetual future: for a
    /// strategy written to run on any perp task.
    pub fn task_perp(&self) -> Result<Listed<'_, PerpId>, Unresolved> {
        let name = self.task_market().name.clone();
        self.perp(&name)
    }

    /// The market at `id`. Every [`VenueId`] a strategy holds came from
    /// this session, so it is always here.
    pub fn at(&self, id: VenueId) -> &VenueInfo {
        let venue = &self.venues[id.index()];
        assert_eq!(venue.id, id, "venues are kept in id order");
        venue
    }

    /// A task variable, if the session set it.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Why a strategy's market isn't in the session: the session is refused
/// before its first step, with this as the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unresolved {
    /// The mandate's universe has no market of that name.
    NotInUniverse(String),
    /// It has one, of another kind.
    WrongKind {
        name: String,
        expected: VenueKind,
        found: VenueKind,
    },
    /// The market's mark or oracle when the session started isn't
    /// reported: the host reports them for the task's own market.
    NoStartPrice(String),
    /// The strategy's own reason, for a market it finds some other way
    /// (from the metadata, or a task variable).
    Other(String),
}

impl std::fmt::Display for Unresolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unresolved::NotInUniverse(name) => {
                write!(f, "`{name}` isn't in the mandate's universe")
            }
            Unresolved::WrongKind {
                name,
                expected,
                found,
            } => write!(f, "`{name}` is a {found:?} market, not a {expected:?}"),
            Unresolved::NoStartPrice(name) => {
                write!(f, "the session reports no starting price for `{name}`")
            }
            Unresolved::Other(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Unresolved {}

/// A market the session lists, found by its name and kind: its typed `id`,
/// and everything else about it ([`VenueInfo`]) through `Deref`.
#[derive(Debug, Clone, Copy)]
pub struct Listed<'s, Id> {
    pub id: Id,
    pub info: &'s VenueInfo,
}

impl<Id> std::ops::Deref for Listed<'_, Id> {
    type Target = VenueInfo;

    fn deref(&self) -> &VenueInfo {
        self.info
    }
}

/// A market in the session's universe, and what is known about it before
/// the first step.
#[derive(Debug, Clone, PartialEq)]
pub struct VenueInfo {
    pub id: VenueId,
    /// As the session lists it: the universe's id (`phoenix:perp:SPCX`),
    /// or a wildcard's match with its address (`orca:amm:<address>`).
    pub name: String,
    pub kind: VenueKind,
    /// What it trades, as the venue names it (`SPCX`): the third part of
    /// its name, before any `@address`.
    pub symbol: String,
    pub address: Option<Address>,
    /// Whether the session can send orders there.
    pub tradable: bool,
    /// Its units.
    pub scale: Scale,
    /// The mandate's cap there, either way.
    pub cap: Size,
    /// Its mark and oracle when the session starts, where the session
    /// reports them (the task's own perp does).
    pub start_mark: Option<Price>,
    pub start_oracle: Option<Price>,
}

impl VenueInfo {
    /// Its mark when the session started, or why there is none: for a
    /// strategy that measures from where the session began.
    pub fn mark_at_start(&self) -> Result<Price, Unresolved> {
        self.start_mark
            .ok_or_else(|| Unresolved::NoStartPrice(self.name.clone()))
    }

    /// Its oracle when the session started, or why there is none.
    pub fn oracle_at_start(&self) -> Result<Price, Unresolved> {
        self.start_oracle
            .ok_or_else(|| Unresolved::NoStartPrice(self.name.clone()))
    }

    /// Size for a size written in base units (`sol.units(0.5)`), rounded
    /// down: for a strategy's own parameters, once, in `start`.
    pub fn units(&self, base: f64) -> Size {
        self.scale.units(base)
    }

    /// Price for a price written in quote units (`sol.at_price(143.11)`).
    pub fn at_price(&self, price: f64) -> Price {
        self.scale.at_price(price)
    }

    /// A size, in base units, for a log line (`70.000`).
    pub fn show(&self, size: Size) -> impl std::fmt::Display {
        self.scale.show(size)
    }

    /// A price, in quote units, for a log line (`$138.21`).
    pub fn show_price(&self, price: Price) -> impl std::fmt::Display {
        self.scale.show_price(price)
    }
}
