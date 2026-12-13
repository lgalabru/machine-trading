//! The strategy interface, built to be proved: [`Strategy`]. Exact units, plain values, a
//! pure step, and a sheet that keeps the mandate as each line is added
//! (`docs/rfd/0009-proving-strategy-invariants.md`).
//!
//! ```
//! use mtx_kit::decide::*;
//!
//! /// Buys a dip of `dip` below the highest mark seen, sells back at it.
//! struct FadeTheDip {
//!     dip: Bps,
//!     pace: Pace,
//! }
//!
//! #[derive(Clone, Copy)]
//! struct Peak(Ticks);
//!
//! impl Invariant for Peak {}
//!
//! impl Strategy for FadeTheDip {
//!     type State = Peak;
//!     type Feeds = ();
//!
//!     fn init(&self, _session: &Session) -> (Peak, ()) {
//!         (Peak(Ticks::ZERO), ())
//!     }
//!
//!     fn decide(&self, peak: &Peak, market: &Market, _feeds: &(), sheet: &mut Sheet) -> Peak {
//!         let mark = market.prices.mark;
//!         let peak = Peak(peak.0.max(mark));
//!         let cap = SignedLots::new(market.limits.cap.get() as i64).expect("a cap is in range");
//!         // A refusal (already there, no room) is a step with nothing to do.
//!         if mark <= peak.0.down_by_ceil(self.dip) {
//!             let _ = sheet.target(cap, self.pace);
//!         } else if mark >= peak.0 {
//!             let _ = sheet.target(SignedLots::ZERO, self.pace);
//!         }
//!         peak
//!     }
//! }
//!
//! // The hosts drive it: a component exports it with `mtx_kit::export!(FadeTheDip)`.
//! let scale = Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap();
//! let pace = Pace {
//!     per_step_max: Lots::new(5_000).unwrap(),
//!     min_trade: Lots::new(1).unwrap(),
//!     slippage: Bps::new(50).unwrap(),
//!     ..Pace::default()
//! };
//! let mut driver = Driver::with_scale(FadeTheDip { dip: Bps::new(300).unwrap(), pace }, scale);
//! ```
//!
//! - **Exact units** ([`units`]): [`Lots`], [`SignedLots`], [`Ticks`],
//!   [`QuoteAtoms`], [`Bps`], each bounded and a type of its own. Floats
//!   stay at the edge ([`Scale`]), which rounds toward the mandate.
//! - **Plain values**: [`Market`] and [`Sheet`] are small `Copy` structs
//!   with no heap, so Kani ranges over every one of them.
//! - **Feeds** ([`feeds!`](crate::feeds)): what a strategy reads beyond the
//!   market, declared once in [`Strategy::init`] and read for every step
//!   in one batch, typed by field.
//! - **A pure step**: [`Strategy::decide`] reads the state and the market and
//!   returns the next state; parameters live in `&self` and don't change.
//!   It can't fail: a line the sheet refuses is a step with less to do.
//! - **A sheet that keeps the mandate**: each line is cut to the cap (and a
//!   reduce-only one to flat) as it is added, and what the method returns
//!   is what will be sent.
//! - **An invariant on the state** ([`Invariant`]): checked after every
//!   step, and what an inductive proof assumes and proves.

mod edge;
mod feeds;
mod host;
mod market;
mod raw;
mod sheet;
pub mod units;
mod window;

#[cfg(kani)]
mod proofs;

pub use edge::{EdgeError, Scale};
pub use feeds::{
    AccountData, Address, Decode, FEEDS_MAX, FeedError, Feeds, RAW_BYTES_MAX, RawAccount, Reading,
    Reads, Source, TokenBalance,
};
pub use market::{
    Account, Book, Clock, DEPTH_MAX, FILLS_MAX, Fees, Fill, LIQUIDITY_MAX, LendingPosition, Level,
    Limits, LiquidityPosition, Market, ORDERS_MAX, OpenOrder, PENDING_MAX, PriceRange, Prices,
    RFQS_MAX, Rfq, RfqId, Role, SENDS_MAX, SendSource, SendState, SendStatus, Session, Signature,
    TAPE_MAX, Trade, Trigger, VENUES_MAX, VenueId, VenueInfo, VenueKind, VenueView,
};
pub use raw::{
    Bytes, Full, List, RAW_ACCOUNTS_MAX, RAW_DATA_MAX, RAW_FRESH_SIGNERS_MAX, RAW_INSTRUCTIONS_MAX,
    RAW_MAX, RawDerivation, RawInstruction, RawKey, RawMeta, RawSeed, RawTransaction,
};
pub use sheet::{
    ATOMIC_LINES_MAX, Draft, LINES_MAX, Line, LineOptions, LiquidityShape, Order, Pace, Refusal,
    Sheet, SwapAmount, TimeInForce,
};
pub use units::{
    Bps, Fraction, Lots, OutOfRange, QuoteAtoms, SignedLots, SignedQuoteAtoms, Ticks, TokenAtoms,
};
pub use window::Window;

use crate::{BotResult, Orders};
pub use crate::{Side, TxOptions};

/// What must hold of a strategy's state between steps. The default says
/// nothing; a strategy that keeps a moving average, a window or a counter
/// says what bounds it, and a proof can then start from any state that
/// holds rather than only from the first.
pub trait Invariant {
    fn holds(&self) -> bool {
        true
    }
}

/// Values with nothing more to hold than their type already does.
macro_rules! holds_by_type {
    ($($type:ty),*) => { $(impl Invariant for $type {})* };
}

holds_by_type!(
    (),
    bool,
    u8,
    u16,
    u32,
    u64,
    i64,
    Lots,
    SignedLots,
    Ticks,
    QuoteAtoms,
    SignedQuoteAtoms,
    TokenAtoms,
    Bps
);

impl<T: Invariant> Invariant for Option<T> {
    fn holds(&self) -> bool {
        self.as_ref().is_none_or(Invariant::holds)
    }
}

/// A trading strategy: a pure function of its state, the market and its
/// feeds, which fills in the step's sheet and returns its next state.
pub trait Strategy {
    /// Everything the strategy carries from one step to the next: fixed
    /// size, no heap.
    type State: Copy + Invariant;

    /// What it reads beyond the market ([`feeds!`](crate::feeds)); `()` for
    /// nothing.
    type Feeds: Feeds;

    /// The state before the first step, and where each feed comes from.
    fn init(&self, session: &Session) -> (Self::State, <Self::Feeds as Feeds>::Sources);

    /// Decide from the market and the feeds as they are now: fill in the
    /// sheet, and return the state for the next step.
    fn decide(
        &self,
        state: &Self::State,
        market: &Market,
        feeds: &Self::Feeds,
        sheet: &mut Sheet,
    ) -> Self::State;
}

/// How a host drives a strategy through a session: what the component, the
/// run loop and the benchmark's probes call. A strategy implements
/// [`Strategy`]; [`Driver`] implements this for it.
pub trait Drive {
    /// Once, before the first step.
    fn start(&mut self, session: &crate::Session) -> BotResult;

    /// Every step: the host's market in, the host's orders out. An error
    /// skips the step's orders, and the session goes on.
    fn step(&mut self, market: &crate::Market, orders: &mut Orders) -> BotResult;

    /// After the last step.
    fn end(&mut self, last: Option<&crate::Market>) {
        let _ = last;
    }
}

/// A [`Strategy`] in a host's session: the host's market is converted to
/// exact units at each step, the feeds are read in one batch, the strategy
/// decides, and its sheet becomes the host's orders.
pub struct Driver<S: Strategy> {
    strategy: S,
    /// The own market's units, if given rather than read from the session.
    scale: Option<Scale>,
    started: Option<Started<S>>,
}

/// What a session that started carries.
struct Started<S: Strategy> {
    edge: host::Edge,
    state: S::State,
    sources: <S::Feeds as Feeds>::Sources,
}

impl<S: Strategy> Driver<S> {
    /// `strategy`, in the units the session gives its venues: a Phoenix
    /// perp's from the venue's metadata, anything else in the pools' units
    /// ([`Scale::POOL`]).
    pub fn new(strategy: S) -> Self {
        Driver {
            strategy,
            scale: None,
            started: None,
        }
    }

    /// `strategy`, with the own market in the units given.
    pub fn with_scale(strategy: S, scale: Scale) -> Self {
        Driver {
            strategy,
            scale: Some(scale),
            started: None,
        }
    }

    /// The state after the last step, if the session started.
    pub fn state(&self) -> Option<&S::State> {
        self.started.as_ref().map(|started| &started.state)
    }

    pub fn strategy(&self) -> &S {
        &self.strategy
    }
}

/// A component builds its strategy with `Default` (`export!(MyStrategy)`).
impl<S: Strategy + Default> Default for Driver<S> {
    fn default() -> Self {
        Driver::new(S::default())
    }
}

impl<S: Strategy> Drive for Driver<S> {
    fn start(&mut self, session: &crate::Session) -> BotResult {
        let (edge, session) = host::Edge::session(session, self.scale)?;
        let (state, sources) = self.strategy.init(&session);
        assert!(
            state.holds(),
            "a strategy's first state keeps its invariant"
        );
        let mut count = 0;
        S::Feeds::addresses(&sources, &mut |_| count += 1);
        assert!(
            count <= FEEDS_MAX,
            "a strategy declares at most FEEDS_MAX feeds"
        );
        self.started = Some(Started {
            edge,
            state,
            sources,
        });
        Ok(())
    }

    /// A market with no exact units (a price that isn't a number, a cap out
    /// of range) skips the step, as any step error does. A failed read of
    /// the feeds doesn't: each feed says so, and the strategy decides.
    fn step(&mut self, market: &crate::Market, orders: &mut Orders) -> BotResult {
        let started = self
            .started
            .as_ref()
            .ok_or("a step before the session started")?;
        let (market, names) = started.edge.market(market)?;
        let feeds = read_feeds::<S::Feeds>(&started.sources, market.clock.slot);
        let mut sheet = Sheet::for_market(&market);
        let next = self
            .strategy
            .decide(&started.state, &market, &feeds, &mut sheet);
        assert!(next.holds(), "a strategy's state keeps its invariant");
        let started = self.started.as_mut().expect("started above");
        started.state = next;
        started.edge.write(&sheet, &names, orders);
        Ok(())
    }
}

/// Every feed, read in one batch through the host's RPC.
fn read_feeds<F: Feeds>(sources: &F::Sources, slot: u64) -> F {
    let mut addresses: Vec<String> = Vec::with_capacity(FEEDS_MAX);
    F::addresses(sources, &mut |address| addresses.push(address.to_base58()));
    if addresses.is_empty() {
        return F::read(&mut Reads::new(slot, &[]));
    }
    let names: Vec<&str> = addresses.iter().map(String::as_str).collect();
    let snapshot = match crate::rpc_account_snapshot(&names) {
        Ok(snapshot) => snapshot,
        // The read failed as a whole: every feed says so.
        Err(_) => return F::read(&mut Reads::unavailable(slot)),
    };
    let accounts: Vec<Result<Option<AccountData<'_>>, FeedError>> = snapshot
        .accounts
        .iter()
        .map(|account| match account {
            None => Ok(None),
            Some(account) => Address::from_base58(&account.owner).map(|owner| {
                Some(AccountData {
                    owner,
                    data: &account.data,
                })
            }),
        })
        .collect();
    if accounts.len() != names.len() {
        return F::read(&mut Reads::unavailable(slot));
    }
    F::read(&mut Reads::new(snapshot.slot, &accounts))
}

/// Call a strategy's step on a host market you built, without a chain, and
/// return what it put on the sheet as the host's intents: for tests.
pub fn step_offline(
    driver: &mut dyn Drive,
    market: &crate::Market,
) -> BotResult<Vec<crate::Intent>> {
    let mut orders = Orders::new();
    driver.step(market, &mut orders)?;
    Ok(orders.into_intents())
}

#[cfg(test)]
mod tests;
