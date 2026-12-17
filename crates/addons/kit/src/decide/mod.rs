//! The strategy interface: a [`Strategy`] is a struct that watches the
//! venues it trades and fills in the step's [`Intents`].
//!
//! ```
//! use mtx_addon_kit::prelude::*;
//!
//! /// Buys a 1% dip below where the session started, sells the recovery.
//! #[derive(Clone, Copy, Default)]
//! struct BuyTheDip {
//!     start: Price,
//! }
//!
//! impl Strategy for BuyTheDip {
//!     // What it watches: one perp.
//!     type Watch = Perp;
//!
//!     // Which perp: named in the mandate's universe. A session without it
//!     // is refused before the first step.
//!     fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
//!         let sol = session.perp("phoenix:perp:SOL")?;
//!         self.start = sol.mark_at_start()?;
//!         Ok(sol.id)
//!     }
//!
//!     fn step(&mut self, _now: &Now, perp: &Perp, intents: &mut Intents) {
//!         if perp.flat() && perp.mark.below(self.start, pct(1)) {
//!             intents.on(perp).target(perp.cap.half());
//!         } else if perp.long() && perp.mark >= self.start {
//!             intents.on(perp).target(Position::FLAT);
//!         }
//!     }
//! }
//!
//! // In a bot crate (the kit's `component` feature): mtx_kit::export!(BuyTheDip);
//! ```
//!
//! - **The struct is the state.** The host keeps it between steps, copies it
//!   in, and keeps what `step` leaves: a plain value, so a session replays
//!   exactly and a proof ranges over it.
//! - **A strategy names its markets.** `start` finds each by its name in
//!   the mandate's universe ([`Session::perp`], [`Session::pool`], …), which
//!   gives a typed id ([`PerpId`], [`PoolId`], …), and returns where its
//!   watch is. Nothing is implied by the task, so a strategy on several
//!   markets reads like one on one.
//! - **Everything about a market is watched.** `type Watch` names what the
//!   strategy reads: a [`Perp`], any [`Venue`], a pool, a lending reserve, a
//!   market's traders, or several in a [`watches!`](crate::watches) struct.
//!   The kit reads it before each step, with every follow-up read it needs.
//! - **Exact units.** [`Size`] and [`Position`] in the venue's lots, [`Price`]
//!   in its ticks, [`Money`] in the quote asset's smallest unit: whole
//!   numbers, never floats, printed in human units ([`Perp::show_price`]).
//! - **Intents fit their market.** `intents.on(market)` offers what that
//!   kind of market takes: orders on a book or perp ([`OnBook`]), swaps and
//!   liquidity on a pool ([`OnPool`]), lending on a reserve ([`OnReserve`]),
//!   an answer to a request for a quote ([`OnRfq`]). A swap on a perp doesn't
//!   compile. What crosses to the host stays one closed set ([`Intent`]),
//!   which the mandate's audit and the proofs reason over.
//! - **Intents keep the mandate.** Each line is cut to its venue's cap as it
//!   is added; what a method returns is what will be sent, and a refused line
//!   is logged ([`Placed`]).
//!
//! [`watches!`]: crate::watches

mod edge;
mod feeds;
mod host;
mod market;
mod raw;
mod rpc;
pub mod rules;
mod sheet;
pub mod submission;
pub mod units;
pub mod watch;
mod window;

#[cfg(kani)]
mod proofs;

pub use edge::{EdgeError, Rounding, Scale};
pub use feeds::{
    Accounts, AccountsSource, Address, AddressSource, BATCH_ACCOUNTS_MAX, ChainAccount, ChainClock,
    Decode, FEEDS_MAX, FILTER_BYTES_MAX, FILTERS_MAX, FakeHost, Feed, FeedError, Filter, Holdings,
    HoldingsSource, Host, LIST_ACCOUNTS_MAX, ProgramQuery, RAW_BYTES_MAX, READ_ACCOUNTS_MAX,
    READ_CALLS_MAX, RawAccount, Reader, Reading, Scan, ScanSource, SignatureInfo, Signatures,
    Signers, Source, TRANSACTION_KEYS_MAX, TokenBalance, TransactionInfo, Watch,
};
pub use market::{
    Account, Book, BookId, Clock, DEPTH_MAX, FILLS_MAX, Fees, Fill, LIQUIDITY_MAX, LendingPosition,
    Level, Limits, LiquidityPosition, Listed, Now, ORDERS_MAX, OpenOrder, PENDING_MAX, PerpId,
    PoolId, PriceRange, Prices, REASON_BYTES_MAX, RFQS_MAX, Reason, ReserveId, Rfq, RfqId, Role,
    SENDS_MAX, SendSource, SendState, SendStatus, Session, Signature, Snapshot, TAPE_MAX, Trade,
    Trigger, Unresolved, VENUES_MAX, VenueId, VenueInfo, VenueKind, VenueView,
};
pub use raw::{
    Bytes, Full, List, RAW_ACCOUNTS_MAX, RAW_DATA_MAX, RAW_FRESH_SIGNERS_MAX, RAW_INSTRUCTIONS_MAX,
    RAW_MAX, RawDerivation, RawInstruction, RawKey, RawMeta, RawSeed, RawTransaction,
};
pub use rules::Rules;
pub use sheet::{
    ATOMIC_LINES_MAX, Attempt, GroupEnd, Intent, Intents, LINES_MAX, Line, LineOptions,
    LiquidityShape, OnBook, OnPool, OnReserve, OnRfq, Pace, Place, Placed, Refusal, SwapAmount,
    TimeInForce, Watched,
};
pub use submission::{OutbidFloor, ShareOfEdge, Submission};
pub use units::{
    Bps, FinePrice, Fraction, Money, OutOfRange, Pnl, Position, Price, Size, TokenAmount, bps, pct,
};
pub use watch::{
    tape::Tape,
    venue::{Perp, Reference, Venue},
};
pub use window::Window;

use crate::{BotResult, Orders as HostOrders};
pub use crate::{Route, Side, TxOptions};

/// A trading strategy: a struct that is its own state.
pub trait Strategy: Copy {
    /// What it watches: [`Perp`] for one perp, [`Venue`] for any venue, a
    /// pool or lending watch from [`watch`], several in a
    /// [`watches!`](crate::watches) struct, or `()`.
    type Watch: Watch;

    /// Once, before the first step: name the markets it trades in the
    /// session's universe, keep what it needs of them, and return where its
    /// watch is. A market the session doesn't have ([`Unresolved`]) refuses
    /// the session before its first step.
    fn start(&mut self, session: &Session) -> Result<<Self::Watch as Watch>::Sources, Unresolved>;

    /// Every step: read what it watches, say what it intends, change what it
    /// keeps.
    fn step(&mut self, now: &Now, watched: &Self::Watch, intents: &mut Intents);

    /// After the last step: the last step's `Now`, if there was one.
    fn end(&mut self, last: Option<&Now>) {
        let _ = last;
    }

    /// What must hold of the struct between steps: a moving average stays
    /// finite, a window stays within its capacity. Checked after every step;
    /// what a proof of one step assumes and proves.
    fn holds(&self) -> bool {
        true
    }
}

/// Where a perp's units come from when the host doesn't give them: the
/// session's venue metadata ([`Session::metadata`]), read by the crate that
/// knows its venue's shape. The kit knows no venue's: with [`PoolUnits`],
/// every venue is in the pools' units ([`Scale::POOL`]). `mtx-kit` reads
/// Phoenix's.
pub trait VenueUnits {
    /// The units of each perp in `symbols`, in order, from the session's
    /// venue metadata: `None` where it names none for that perp, or where
    /// the metadata isn't this venue's. One entry a symbol.
    fn perps(metadata: &str, symbols: &[&str]) -> Vec<Option<Scale>>;
}

/// No venue's metadata: every venue in the pools' units ([`Scale::POOL`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct PoolUnits;

impl VenueUnits for PoolUnits {
    fn perps(_metadata: &str, symbols: &[&str]) -> Vec<Option<Scale>> {
        vec![None; symbols.len()]
    }
}

/// A [`Strategy`] in a host's session: the host's market is converted to
/// exact units at each step, the watch is read, the strategy steps, and its
/// orders become the host's. A perp's units come from the session's
/// metadata as `U` reads it ([`VenueUnits`]).
pub struct Driver<S: Strategy, U: VenueUnits = PoolUnits> {
    strategy: S,
    /// The main market's units, if given rather than read from the session.
    scale: Option<Scale>,
    started: Option<Started<S>>,
    units: std::marker::PhantomData<fn() -> U>,
}

/// What a session that started carries.
struct Started<S: Strategy> {
    edge: host::Edge,
    /// The session as `start` saw it: what watches resolve venues against.
    session: Session,
    sources: <S::Watch as Watch>::Sources,
    /// The step's market, refilled in place every step rather than built
    /// anew ([`host::Edge::fill`]), and the host's names for it. Boxed: it
    /// is tens of kilobytes.
    snapshot: Box<Snapshot>,
    names: host::Names,
    /// The step's intents, emptied in place every step for the same reason.
    intents: Box<Intents>,
    /// The chain the watch reads, and the accounts it read on earlier
    /// steps: an account unchanged since is not sent again.
    host: rpc::RpcHost,
}

impl<S: Strategy, U: VenueUnits> Driver<S, U> {
    /// `strategy`, in the units the session gives its venues: a perp's
    /// from the venue's metadata as `U` reads it, anything else in the
    /// pools' units ([`Scale::POOL`]).
    pub fn new(strategy: S) -> Self {
        Driver {
            strategy,
            scale: None,
            started: None,
            units: std::marker::PhantomData,
        }
    }

    /// `strategy`, with the task's own market in the units given.
    pub fn with_scale(strategy: S, scale: Scale) -> Self {
        Driver {
            strategy,
            scale: Some(scale),
            started: None,
            units: std::marker::PhantomData,
        }
    }

    /// The strategy as the last step left it.
    pub fn strategy(&self) -> &S {
        &self.strategy
    }

    /// Once, before the first step: the session in exact units, and the
    /// strategy's start, which names its markets and where its watch is.
    pub fn start(&mut self, session: &crate::Session) -> BotResult {
        let (edge, session) = host::Edge::session::<U>(session, self.scale)?;
        let mut strategy = self.strategy;
        let sources = strategy
            .start(&session)
            .map_err(|why| format!("the strategy's markets aren't in this session: {why}"))?;
        assert!(
            strategy.holds(),
            "a strategy keeps what must hold from its start"
        );
        self.strategy = strategy;
        self.started = Some(Started {
            edge,
            session,
            sources,
            snapshot: Box::default(),
            names: host::Names::default(),
            intents: Box::new(Intents::for_snapshot(&Snapshot::default())),
            host: rpc::RpcHost::default(),
        });
        Ok(())
    }

    /// Every step: the host's market in, the host's orders out. A market
    /// with no exact units (a price that isn't a number) or a watch that
    /// can't be read skips the step, as any step error does.
    pub fn step(&mut self, market: &crate::Market, orders: &mut HostOrders) -> BotResult {
        let started = self
            .started
            .as_mut()
            .ok_or("a step before the session started")?;
        started
            .edge
            .fill(market, &mut started.snapshot, &mut started.names)?;
        let (snapshot, names, sheet) = (&*started.snapshot, &started.names, &mut *started.intents);
        let mut reader = Reader::new(&mut started.host, &started.session, snapshot.clock.slot)
            .with_snapshot(snapshot);
        let watched = <S::Watch as Watch>::read(&started.sources, &mut reader)
            .map_err(|why| format!("the strategy's watch wasn't read: {why}"))?;
        sheet.reset(snapshot);
        let mut strategy = self.strategy;
        strategy.step(&snapshot.now(), &watched, sheet);
        assert!(
            strategy.holds(),
            "a strategy keeps what must hold after every step"
        );
        self.strategy = strategy;
        started.edge.write(sheet, names, orders);
        Ok(())
    }

    /// After the last step.
    pub fn end(&mut self, last: Option<&crate::Market>) {
        let Some(started) = self.started.as_ref() else {
            return;
        };
        let now = last
            .and_then(|market| started.edge.market(market).ok())
            .map(|(snapshot, _)| snapshot.now());
        self.strategy.end(now.as_ref());
    }
}

/// A component builds its strategy with `Default` (`export!(MyStrategy)`).
impl<S: Strategy + Default, U: VenueUnits> Default for Driver<S, U> {
    fn default() -> Self {
        Driver::new(S::default())
    }
}

/// The session a strategy's `start` sees for a host's session: its venues
/// in exact units, the own market's in `own` if given and a perp's otherwise
/// from the metadata as `U` reads it. For tests of a watch, which resolves
/// its venues against this session.
pub fn exact_session<U: VenueUnits>(
    session: &crate::Session,
    own: Option<Scale>,
) -> Result<Session, EdgeError> {
    host::Edge::session::<U>(session, own).map(|(_, exact)| exact)
}

/// Call a strategy's step on a host market you built, without a chain, and
/// return what it sent as the host's intents: for tests.
pub fn step_offline<S: Strategy, U: VenueUnits>(
    driver: &mut Driver<S, U>,
    market: &crate::Market,
) -> BotResult<Vec<crate::Intent>> {
    let mut orders = HostOrders::new();
    driver.step(market, &mut orders)?;
    Ok(orders.into_intents())
}

#[cfg(test)]
mod tests;
