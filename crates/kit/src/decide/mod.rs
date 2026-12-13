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

pub use edge::{EdgeError, Rounding, Scale};
pub use feeds::{
    AccountData, Accounts, AccountsSource, Address, ChainClock, Decode, FEEDS_MAX,
    FILTER_BYTES_MAX, FILTERS_MAX, Feed, FeedError, Feeds, Filter, Holdings, HoldingsSource,
    ProgramQuery, RAW_BYTES_MAX, READ_ACCOUNTS_MAX, RawAccount, Read, Reading, Reads, Request,
    Scan, ScanSource, SignatureInfo, Signatures, SignaturesSource, Source, TRANSACTION_KEYS_MAX,
    TokenBalance, TransactionInfo, Transactions, TransactionsSource,
};
pub use market::{
    Account, Book, Clock, DEPTH_MAX, FILLS_MAX, Fees, Fill, LIQUIDITY_MAX, LendingPosition, Level,
    Limits, LiquidityPosition, Market, ORDERS_MAX, OpenOrder, PENDING_MAX, PriceRange, Prices,
    REASON_BYTES_MAX, RFQS_MAX, Reason, Rfq, RfqId, Role, SENDS_MAX, SendSource, SendState,
    SendStatus, Session, Signature, TAPE_MAX, Trade, Trigger, VENUES_MAX, VenueId, VenueInfo,
    VenueKind, VenueView,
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
    Bps, Fraction, Lots, OutOfRange, PreciseTicks, QuoteAtoms, SignedLots, SignedQuoteAtoms, Ticks,
    TokenAtoms,
};
pub use window::Window;

use crate::{BotResult, Orders};
pub use crate::{Route, Side, TxOptions};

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

    /// Before each step's reads, move the sources the state says to watch
    /// now: the tick arrays around a pool's price, the obligations found
    /// last step. Pure, like `decide`; the default keeps them as they are.
    fn resubscribe(
        &self,
        state: &Self::State,
        market: &Market,
        sources: &mut <Self::Feeds as Feeds>::Sources,
    ) {
        let _ = (state, market, sources);
    }

    /// After a round of reads, point the sources at what those reads say to
    /// read next (a pool's tick arrays from the tick just read), and return
    /// whether they changed: if they did, the host reads again, up to
    /// [`READ_ROUNDS_MAX`] rounds in a step. Pure; the default reads once.
    fn follow(
        &self,
        state: &Self::State,
        market: &Market,
        feeds: &Self::Feeds,
        sources: &mut <Self::Feeds as Feeds>::Sources,
    ) -> bool {
        let _ = (state, market, feeds, sources);
        false
    }

    /// After the last step, when the session is over: the last market, if
    /// there was one, to report on. Nothing is sent any more.
    fn end(&self, state: &Self::State, last: Option<&Market>) {
        let _ = (state, last);
    }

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
        S::Feeds::requests(&sources, &mut |_| count += 1);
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

    /// The strategy's end, with the last market in exact units if it
    /// converts; a last market that doesn't is no market to report on.
    fn end(&mut self, last: Option<&crate::Market>) {
        let Some(started) = self.started.as_ref() else {
            return;
        };
        let last = last
            .and_then(|market| started.edge.market(market).ok())
            .map(|(market, _)| market);
        self.strategy.end(&started.state, last.as_ref());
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
        let mut sources = started.sources;
        self.strategy
            .resubscribe(&started.state, &market, &mut sources);
        let mut feeds = read_feeds::<S::Feeds>(&sources, market.clock.slot);
        for _ in 1..READ_ROUNDS_MAX {
            if !self
                .strategy
                .follow(&started.state, &market, &feeds, &mut sources)
            {
                break;
            }
            feeds = read_feeds::<S::Feeds>(&sources, market.clock.slot);
        }
        let mut sheet = Sheet::for_market(&market);
        let next = self
            .strategy
            .decide(&started.state, &market, &feeds, &mut sheet);
        assert!(next.holds(), "a strategy's state keeps its invariant");
        let started = self.started.as_mut().expect("started above");
        started.state = next;
        started.sources = sources;
        started.edge.write(&sheet, &names, orders);
        Ok(())
    }
}

/// The most list reads (program scans, an owner's token accounts) one
/// round reads: each is its own RPC call, the slowest reads there are.
pub const SCANS_MAX: usize = 4;

/// The most accounts one list may answer with before it is refused as too
/// broad: a lending market's obligations number in the hundreds.
pub const SCAN_ACCOUNTS_MAX: usize = 1_024;

/// The most transactions one round reads: each is its own
/// `getTransaction` call.
pub const TRANSACTIONS_MAX: usize = 32;

/// The most signatures an address's list returns: the RPC's own limit.
const SIGNATURES_LIMIT_MAX: u16 = 1_000;

/// The most rounds of reads one step makes: the declared feeds, then what
/// they point at (a pool's tick arrays from its current tick), then once
/// more for what those point at.
pub const READ_ROUNDS_MAX: usize = 3;

/// The most accounts one batch of the host's reads carries
/// (`rpc_account_snapshot`).
const BATCH_ACCOUNTS_MAX: usize = 100;

/// The most bytes a host's answer may carry, as for an account snapshot.
const ANSWER_BYTES_MAX: usize = 8 * 1024 * 1024;

/// Accounts as the host read them: `(address, owner, data)`.
type Listed = Vec<(Address, Address, Vec<u8>)>;

/// What one round read for its requests, owned, before it is lent out.
struct Round {
    /// The oldest slot any batch was read at: a feed is as fresh as that.
    slot: u64,
    /// Per request: an account (with its owner) or a list.
    reads: Vec<Result<Owned, FeedError>>,
}

enum Owned {
    Account(Option<(Address, Vec<u8>)>),
    List(Listed),
    Signatures(Vec<SignatureInfo>),
    Transaction(Option<Box<TransactionInfo>>),
}

/// Every feed: the accounts in batches, each list in its own call.
fn read_feeds<F: Feeds>(sources: &F::Sources, slot: u64) -> F {
    let mut requests: Vec<Request> = Vec::with_capacity(FEEDS_MAX);
    F::requests(sources, &mut |request| requests.push(request));
    let round = read_round(&requests, slot);
    let lists: Vec<Vec<(Address, AccountData<'_>)>> = round
        .reads
        .iter()
        .map(|read| match read {
            Ok(Owned::List(found)) => found
                .iter()
                .map(|(address, owner, data)| {
                    (
                        *address,
                        AccountData {
                            owner: *owner,
                            data,
                        },
                    )
                })
                .collect(),
            _ => Vec::new(),
        })
        .collect();
    let reads: Vec<Result<Read<'_>, FeedError>> = round
        .reads
        .iter()
        .zip(&lists)
        .map(|(read, list)| match read {
            Err(error) => Err(*error),
            Ok(Owned::Account(None)) => Ok(Read::Account(None)),
            Ok(Owned::Account(Some((owner, data)))) => Ok(Read::Account(Some(AccountData {
                owner: *owner,
                data,
            }))),
            Ok(Owned::List(_)) => Ok(Read::List(list)),
            Ok(Owned::Signatures(found)) => Ok(Read::Signatures(found)),
            Ok(Owned::Transaction(info)) => Ok(Read::Transaction(info.as_deref())),
        })
        .collect();
    F::read(sources, &mut Reads::new(round.slot, &reads))
}

/// One round: every account request in batches of the host's hundred, up
/// to [`READ_ACCOUNTS_MAX`]; every list in its own call, up to
/// [`SCANS_MAX`]. What is past a bound, or whose batch failed, is
/// [`FeedError::Unavailable`].
fn read_round(requests: &[Request], slot: u64) -> Round {
    let mut reads: Vec<Result<Owned, FeedError>> = requests
        .iter()
        .map(|_| Err(FeedError::Unavailable))
        .collect();
    let accounts: Vec<(usize, Address)> = requests
        .iter()
        .enumerate()
        .filter_map(|(index, request)| match request {
            Request::Account(address) => Some((index, *address)),
            _ => None,
        })
        .take(READ_ACCOUNTS_MAX)
        .collect();
    let mut oldest = None::<u64>;
    for batch in accounts.chunks(BATCH_ACCOUNTS_MAX) {
        let names: Vec<String> = batch
            .iter()
            .map(|(_, address)| address.to_base58())
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let Ok(snapshot) = crate::rpc_account_snapshot(&names) else {
            continue;
        };
        if snapshot.accounts.len() != batch.len() {
            continue;
        }
        oldest = Some(oldest.map_or(snapshot.slot, |slot| slot.min(snapshot.slot)));
        for ((index, _), account) in batch.iter().zip(snapshot.accounts) {
            reads[*index] = match account {
                None => Ok(Owned::Account(None)),
                Some(account) => Address::from_base58(&account.owner)
                    .map(|owner| Owned::Account(Some((owner, account.data)))),
            };
        }
    }
    let lists = requests.iter().enumerate().filter(|(_, request)| {
        matches!(
            request,
            Request::Program(_) | Request::TokenAccounts { .. } | Request::Signatures { .. }
        )
    });
    for (index, request) in lists.take(SCANS_MAX) {
        reads[index] = match request {
            Request::Program(query) => scan(query).map(Owned::List),
            Request::TokenAccounts { owner, mint } => token_accounts(owner, mint).map(Owned::List),
            Request::Signatures { address, limit } => {
                signatures(address, *limit).map(Owned::Signatures)
            }
            Request::Account(_) | Request::Transaction(_) => unreachable!("filtered out above"),
        };
    }
    let transactions = requests
        .iter()
        .enumerate()
        .filter_map(|(index, request)| match request {
            Request::Transaction(signature) => Some((index, signature)),
            _ => None,
        });
    for (index, signature) in transactions.take(TRANSACTIONS_MAX) {
        reads[index] = transaction(signature).map(|info| Owned::Transaction(info.map(Box::new)));
    }
    Round {
        slot: oldest.unwrap_or(slot),
        reads,
    }
}

/// One program scan through the host's RPC, in address order.
fn scan(query: &ProgramQuery) -> Result<Listed, FeedError> {
    let filters: Vec<serde_json::Value> = query
        .filters
        .iter()
        .flatten()
        .map(|filter| match filter {
            Filter::DataSize(size) => serde_json::json!({ "dataSize": size }),
            Filter::Memcmp { offset, bytes } => serde_json::json!({
                "memcmp": { "offset": offset, "bytes": bs58::encode(bytes.as_slice()).into_string() }
            }),
        })
        .collect();
    let params = serde_json::json!([query.program.to_base58(), { "encoding": "base64", "filters": filters }]);
    listed("getProgramAccounts", &params)
}

/// An address's newest transactions, newest first, at `confirmed`.
fn signatures(address: &Address, limit: u16) -> Result<Vec<SignatureInfo>, FeedError> {
    let limit = limit.min(SIGNATURES_LIMIT_MAX);
    let params =
        serde_json::json!([address.to_base58(), { "limit": limit, "commitment": "confirmed" }]);
    let answer = crate::rpc("getSignaturesForAddress", &params.to_string())
        .map_err(|_| FeedError::Unavailable)?;
    if answer.len() > ANSWER_BYTES_MAX {
        return Err(FeedError::Unavailable);
    }
    let answer: serde_json::Value =
        serde_json::from_str(&answer).map_err(|_| FeedError::Undecodable)?;
    let entries = answer.as_array().ok_or(FeedError::Undecodable)?;
    let mut found = Vec::with_capacity(entries.len().min(usize::from(limit)));
    for entry in entries.iter().take(usize::from(limit)) {
        let signature = host::signature_of(entry["signature"].as_str().unwrap_or_default())
            .ok_or(FeedError::Undecodable)?;
        let slot = entry["slot"].as_u64().ok_or(FeedError::Undecodable)?;
        found.push(SignatureInfo {
            signature,
            slot,
            failed: !entry["err"].is_null(),
        });
    }
    Ok(found)
}

/// One transaction, at `confirmed`: its slot, whether it failed, and its
/// message's account keys; `None` if the host doesn't have it.
fn transaction(signature: &Signature) -> Result<Option<TransactionInfo>, FeedError> {
    let text = bs58::encode(signature.0).into_string();
    let params = serde_json::json!([text, { "encoding": "json", "commitment": "confirmed", "maxSupportedTransactionVersion": 0 }]);
    let answer =
        crate::rpc("getTransaction", &params.to_string()).map_err(|_| FeedError::Unavailable)?;
    if answer.len() > ANSWER_BYTES_MAX {
        return Err(FeedError::Unavailable);
    }
    let answer: serde_json::Value =
        serde_json::from_str(&answer).map_err(|_| FeedError::Undecodable)?;
    if answer.is_null() {
        return Ok(None);
    }
    let slot = answer["slot"].as_u64().ok_or(FeedError::Undecodable)?;
    let keys = answer["transaction"]["message"]["accountKeys"]
        .as_array()
        .ok_or(FeedError::Undecodable)?;
    let keys = keys
        .iter()
        .map(|key| Address::from_base58(key.as_str().unwrap_or_default()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(TransactionInfo {
        slot,
        failed: !answer["meta"]["err"].is_null(),
        keys: Window::of(keys),
    }))
}

/// The token accounts `owner` holds of `mint`, in address order.
fn token_accounts(owner: &Address, mint: &Address) -> Result<Listed, FeedError> {
    let params = serde_json::json!([owner.to_base58(), { "mint": mint.to_base58() }, { "encoding": "base64" }]);
    listed("getTokenAccountsByOwner", &params)
}

/// A list the host answers as `[{ pubkey, account: { owner, data } }]`,
/// bare or in `value`, sorted by address so the same chain reads the same
/// way every time.
fn listed(method: &str, params: &serde_json::Value) -> Result<Listed, FeedError> {
    let answer = crate::rpc(method, &params.to_string()).map_err(|_| FeedError::Unavailable)?;
    if answer.len() > ANSWER_BYTES_MAX {
        return Err(FeedError::Unavailable);
    }
    let answer: serde_json::Value =
        serde_json::from_str(&answer).map_err(|_| FeedError::Undecodable)?;
    let entries = answer
        .as_array()
        .or_else(|| answer["value"].as_array())
        .ok_or(FeedError::Undecodable)?;
    if entries.len() > SCAN_ACCOUNTS_MAX {
        return Err(FeedError::Unavailable);
    }
    let mut found = Vec::with_capacity(entries.len());
    for entry in entries {
        let address = Address::from_base58(entry["pubkey"].as_str().unwrap_or_default())?;
        let owner = Address::from_base58(entry["account"]["owner"].as_str().unwrap_or_default())?;
        let encoded = entry["account"]["data"][0]
            .as_str()
            .ok_or(FeedError::Undecodable)?;
        let data = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
            .map_err(|_| FeedError::Undecodable)?;
        found.push((address, owner, data));
    }
    found.sort_by_key(|(address, _, _)| *address);
    Ok(found)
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
