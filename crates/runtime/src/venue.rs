//! Venues and their markets, behind one interface.
//!
//! A [`Venue`] is a protocol, as `mtx_core`'s [`VenueId`] names one
//! (`phoenix`, `openbook`, `kamino`): it offers markets, each named by
//! the mandate's reference `<venue>:<kind>:<symbol>` ([`MarketRef`]).
//! Phoenix offers perpetuals and spot books; OpenBook, spot books. A
//! [`Market`] is one of those endpoints as a session trades it: its top,
//! its depth, the matches it recorded, and what an account holds there, as
//! a core [`Holding`]. A [`Seat`] is one account trading a market, signed by
//! its host: a strategy component's, or, in a grade, one of the grader's
//! actors'.
//!
//! The interaction profile chooses execution; the position profile chooses
//! accounting. A perpetual holds signed exposure. Both spot order books and
//! AMM swaps change spot inventory. Lending keeps supplied assets and debt.
//! The component boundary preserves its existing flat tags:
//!
//! | WIT `market-kind` | Position profile | Holding |
//! |---|---|---|
//! | `perp` | perpetual | [`Holding::Perp`] |
//! | `spot` | spot inventory | [`Holding::Spot`] |
//! | `lending` | lending balance | [`Holding::Lending`] |
//! | `amm` | spot inventory for swaps | [`Holding::Spot`] |
//! | `stake-pool` | proposed claims | unsupported |
//!
//! A market answers what it can and leaves the rest at the defaults. Its
//! seat says which of the sheet's actions it executes ([`Seat::executes`]);
//! a line it doesn't comes back [`SendState::NotSent`](mtx_kit::SendState).
//! A new venue (Meteora, Raydium's constant-product pools) is one more
//! [`Venue`] offering its markets: a pool's top is the price of a small
//! trade each way, its fills come from its vaults, and its seat executes
//! only the actions for which construction and enforcement are implemented.
//!
//! A seat that can say what it would send without sending it
//! ([`Seat::instructions`], a [`Built`]) can have its line joined with
//! others into one transaction: an atomic route
//! (`docs/adr/0002-shared-trading-contracts.md`, "Atomic groups in the
//! sheet"). Its own [`Seat::send`] sends the same [`Built`] alone, through
//! [`send_built`], so a line has one path to the chain either way.
//!
//! - [`phoenix`]: Phoenix, its Eternal perpetuals ([`perps`]) and its v1
//!   spot books ([`books`]).
//! - [`openbook`]: OpenBook v2 and its spot books ([`books`]).
//! - [`kamino`]: Kamino Lending and its reserves, money markets.
//! - [`amm`]: Orca Whirlpool and Raydium CLMM pools.

pub mod amm;
pub mod books;
pub mod kamino;
pub mod openbook;
pub mod perps;
pub mod phoenix;

use std::collections::BTreeMap;

use async_trait::async_trait;
use mtx_core::{
    Decimal, Holding, MeterError, VenueId,
    mandate::{MarketKind, MarketRef},
    turns::BookLevels,
};
pub use mtx_kit::InterfaceKind;
use mtx_kit::{
    Action, Planned, SendState, Sent, Side, Signature, VenueInfo,
    chain::{AddressLookupTableAccount, ChainClient, InstructionGroup, TransactionPlan},
    protocols::{USDC_MINT, pyth, spot::MarketFill},
};
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_transaction::{Instruction, versioned::VersionedTransaction};

use crate::{Error, Result};

/// What a seat's own orders come to: the venue's error, as text.
pub type SeatResult<T = ()> = std::result::Result<T, String>;

/// A protocol, and the markets it offers.
#[async_trait]
pub trait Venue: Send + Sync {
    fn id(&self) -> &VenueId;

    /// Every market it offers that a session can trade, by the
    /// mandate's reference.
    fn markets(&self) -> Vec<MarketRef>;

    /// The market for a permitted endpoint.
    async fn market(&self, instrument: &MarketRef) -> Result<Box<dyn Market>>;
}

/// The venue `name` names, for spot sessions: its books read through
/// `rpc_url`.
pub fn spot_venue(name: &str, rpc_url: &str) -> Result<Box<dyn Venue>> {
    Ok(match books::Book::parse(name)? {
        books::Book::Phoenix => Box::new(phoenix::Phoenix::new(rpc_url)),
        books::Book::OpenBook => Box::new(openbook::OpenBook::new(rpc_url)),
    })
}

/// A market a venue does not offer.
fn not_offered(venue: &VenueId, instrument: &MarketRef) -> Error {
    Error::UnknownMarket(format!("{venue} offers no {instrument}"))
}

/// One market of a venue, as a session trades it.
#[async_trait]
pub trait Market: Send + Sync {
    /// The market reference, as the mandate universe names it.
    fn market_ref(&self) -> &MarketRef;

    /// The market's account: the perp's or the book's market, the pool.
    fn address(&self) -> Pubkey;

    /// The interaction profile, including the product for an order book.
    fn kind(&self) -> MarketKind {
        self.market_ref().kind
    }

    /// The market as a strategy's session lists it.
    fn info(&self, tradable: bool) -> VenueInfo {
        VenueInfo {
            id: self.market_ref().to_string(),
            kind: self.kind().into(),
            address: Some(self.address().to_string()),
            tradable,
        }
    }

    /// The best bid and ask, in quote per base unit; a pool's prices for a
    /// small trade each way.
    async fn top(&self) -> Result<(Option<f64>, Option<f64>)>;

    /// The top `levels` price levels per side at `slot`, where the market
    /// has a book.
    async fn depth(
        &self,
        levels: usize,
        slot: u64,
        unix_timestamp: i64,
    ) -> Result<Option<BookLevels>> {
        let _ = (levels, slot, unix_timestamp);
        Ok(None)
    }

    /// What `owner` holds in this market, as its position profile
    /// counts it: the market's own holding first (a perp's position, a spot
    /// market's base asset), then any other asset the account's value
    /// counts there (a spot market's quote, also a [`Holding::Spot`]).
    /// [`value_usd`] values them.
    async fn holdings(&self, owner: &Pubkey) -> Result<Vec<Holding>>;

    /// Every match the market recorded in slots after `after_slot`, each
    /// with the ids `owner` trades under there (its wallet, and an account
    /// of the venue's of its): a fill naming one of them is its own.
    async fn fills(
        &self,
        after_slot: u64,
        owner: &Pubkey,
    ) -> Result<Vec<(MarketFill, Vec<Pubkey>)>> {
        let _ = (after_slot, owner);
        Ok(Vec::new())
    }

    /// What `holdings`, this market's, are worth in USD, where the market
    /// values its own (a money market's supply and debt, a pool position);
    /// `None` leaves them to the reference prices ([`value_usd`]).
    async fn value_usd(
        &self,
        chain: &dyn ChainClient,
        holdings: &[Holding],
    ) -> Result<Option<Decimal>> {
        let _ = (chain, holdings);
        Ok(None)
    }

    /// An account on this market, signed with `signer`, trading through
    /// `rpc_url`. It must already hold what it trades (setup funds it).
    async fn seat(&self, signer: Keypair, rpc_url: &str) -> Result<Box<dyn Seat>>;

    /// An account on this market, signed with `signer`, reading and sending
    /// through the chain `on` injects: a transaction layer's pool, say. A
    /// market whose seats can't take one refuses.
    async fn seat_on(&self, signer: Keypair, on: SeatChain) -> Result<Box<dyn Seat>> {
        let _ = (signer, on);
        Err(Error::Transaction {
            label: self.market_ref().to_string(),
            reason: "this market's seats send through their own client only".into(),
        })
    }
}

/// The chain a seat reads and sends through, when its host injects one
/// ([`Market::seat_on`]).
#[derive(Clone)]
pub struct SeatChain {
    pub chain: std::sync::Arc<dyn ChainClient>,
    /// The chain pools sends rather than landing them: a send reports
    /// [`SendState::Submitted`] with its signature at once, which the desk
    /// then follows to its fate, as a perp seat's under the transaction
    /// layer does.
    pub pooled: bool,
    /// Lookup tables every transaction the seat builds may use, besides its
    /// venue's own: a session's table of the accounts its routes name.
    pub lookup_tables: Vec<AddressLookupTableAccount>,
}

/// What a seat answers for a book's method on a market with no book.
pub const NOT_A_BOOK: &str = "unsupported: not an order book";

/// What a seat that sends whole transactions only answers
/// [`Seat::instructions`].
pub const NOT_BUILT: &str = "unsupported: this seat sends whole transactions only";

/// Program log lines a failed simulation's reason keeps, from its end:
/// enough for the failing program's own message and the frames above it.
const FAILURE_LOG_LINES_MAX: usize = 14;

/// One line of a sheet as instructions, not yet a transaction: what
/// [`Seat::instructions`] returns. An atomic group joins several, in sheet
/// order, into one transaction, and adds their compute and lookup tables
/// up; a seat's own send sends one alone ([`send_built`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    /// The line's instructions, in order, without a compute budget: setup
    /// (token accounts, refreshes) first, then the action.
    pub instructions: Vec<Instruction>,
    /// Lookup tables the instructions' accounts may come from.
    pub lookup_tables: Vec<AddressLookupTableAccount>,
    /// Compute units the instructions may use, at most.
    pub compute_unit_limit: u32,
    /// What the line is, for errors and logs.
    pub label: String,
}

impl Built {
    /// The line as one transaction: a version 0 transaction if it has
    /// lookup tables, else legacy.
    pub fn plan(&self) -> TransactionPlan {
        TransactionPlan::from_group(
            &InstructionGroup::new(&self.label, self.instructions.clone()),
            self.compute_unit_limit,
        )
        .with_lookup_tables(&self.lookup_tables)
    }
}

/// A flash loan for an atomic group, as a lending seat builds it
/// ([`Seat::flash`]): what goes before the group's lines, the borrow last,
/// and the repay that goes after them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flash {
    /// The setup the borrow needs (the account it lends into), then the
    /// borrow; its lookup tables and compute.
    pub borrow: Built,
    /// The repay, which names the borrow by its index in the transaction.
    pub repay: Vec<Instruction>,
}

/// Sign and send `built` alone as `signer`: simulated first, so a refusal
/// comes back with the program's reason and never reaches the chain.
pub async fn send_built(
    chain: &dyn ChainClient,
    signer: &Keypair,
    built: &Built,
) -> SeatResult<Signature> {
    send_plan(chain, signer, &built.plan()).await
}

/// Sign and send the transaction `plan` as `signer`, simulated first: a
/// line alone ([`send_built`]), or an atomic group's lines joined.
pub async fn send_plan(
    chain: &dyn ChainClient,
    signer: &Keypair,
    plan: &TransactionPlan,
) -> SeatResult<Signature> {
    send_plan_stamped(chain, signer, plan, &mut None).await
}

/// [`send_plan`], telling `signed` when the transaction was signed: a
/// caller timing its path splits signing from the send that follows.
pub async fn send_plan_stamped(
    chain: &dyn ChainClient,
    signer: &Keypair,
    plan: &TransactionPlan,
    signed: &mut Option<std::time::Instant>,
) -> SeatResult<Signature> {
    send_plan_compiled(chain, signer, plan, None, signed).await
}

/// [`send_plan_stamped`] with `plan`'s message already compiled for
/// `signer` (at any blockhash, as `TransactionPlan::versioned_message`
/// compiles it): a send whose compute budget the caps leave as planned
/// signs it at its blockhash without compiling it again.
pub async fn send_plan_compiled(
    chain: &dyn ChainClient,
    signer: &Keypair,
    plan: &TransactionPlan,
    compiled: Option<solana_transaction::VersionedMessage>,
    signed: &mut Option<std::time::Instant>,
) -> SeatResult<Signature> {
    assert!(
        !plan.instructions.is_empty(),
        "{}: a transaction with nothing to send",
        plan.label()
    );
    let lifetime = plan
        .submission_context
        .map_or(mtx_core::blockhash::BlockhashLifetime::Latest, |context| {
            context.blockhash
        });
    let blockhash_started = std::time::Instant::now();
    let chosen = chain
        .blockhash_for(lifetime)
        .await
        .map_err(|e| e.to_string())?;
    let blockhash_us = u64::try_from(blockhash_started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let simulation_started = std::time::Instant::now();
    let simulates = plan
        .submission_context
        .is_none_or(|context| context.simulation == mtx_kit::chain::tx::Simulation::Required);
    // Only what a send changes is copied: the compute budget, set by the
    // simulation and the caps, and the blockhash's lifetime. The plan's
    // message is compiled once more only when they changed it.
    let mut compute_unit_limit = plan.compute_unit_limit;
    let mut compute_unit_price = plan.compute_unit_price;
    let context = plan.submission_context.map(|mut context| {
        context.last_valid_block_height = chosen.last_valid_block_height;
        context
    });
    let mut simulated = None;
    if simulates {
        let unsigned = plan
            .versioned(&signer.pubkey(), chosen.hash)
            .map_err(|e| e.to_string())?;
        let simulation = chain
            .simulate(&unsigned, &[])
            .await
            .map_err(|e| e.to_string())?;
        if let Some(error) = simulation.error {
            return Err(format!("{error}: {}", tail(&simulation.logs)));
        }
        if context.is_some() {
            let used = simulation
                .units_consumed
                .ok_or("simulation omitted compute consumption")?;
            compute_unit_limit =
                mtx_kit::chain::tx::bounded_compute_limit(used, plan.compute_unit_limit)
                    .map_err(str::to_string)?;
        }
        simulated = Some(unsigned);
    } else {
        // Built on a predicted state the bank doesn't hold: its final
        // minimum return is what refuses it, on chain.
        assert!(
            context.is_some(),
            "only a host-bounded send skips simulation"
        );
    }
    if let (Some(price), Some(cap)) = (
        compute_unit_price,
        context.and_then(|context| context.priority_fee_lamports_max),
    ) {
        // A tip paid as priority fee raises the bid to cover it over the
        // limit simulation set; the cap already includes the tip.
        let price = match context.and_then(|context| context.priority_tip_lamports) {
            Some(tip) => mtx_kit::chain::tx::price_for_priority_fee(price, compute_unit_limit, tip)
                .map_err(str::to_string)?,
            None => price,
        };
        compute_unit_price = Some(
            mtx_kit::chain::tx::cap_compute_unit_price(price, compute_unit_limit, cap)
                .map_err(str::to_string)?,
        );
    }
    if let Some(tip) = context.and_then(|context| context.bundle_tip_lamports) {
        // Engines rank by reward per compute unit: the tip over the limit
        // the signed transaction carries.
        tracing::info!(tip_lamports = tip, compute_unit_limit,
            tip_lamports_per_cu = tip as f64 / f64::from(compute_unit_limit.max(1)),
            route = ?context.and_then(|context| context.only_route),
            "bundle tip per compute unit");
    }
    let is_changed = compute_unit_limit != plan.compute_unit_limit
        || compute_unit_price != plan.compute_unit_price;
    let final_transaction = match simulated {
        // Simulated as it is: that exact message is signed.
        Some(unsigned) if !is_changed => unsigned,
        _ if !is_changed => match compiled {
            Some(mut message) => {
                message.set_recent_blockhash(chosen.hash);
                debug_assert_eq!(
                    Ok(&message),
                    plan.versioned_message(&signer.pubkey(), chosen.hash)
                        .as_ref(),
                    "the precompiled message is the plan's"
                );
                VersionedTransaction {
                    signatures: vec![
                        Signature::default();
                        usize::from(message.header().num_required_signatures)
                    ],
                    message,
                }
            }
            None => plan
                .versioned(&signer.pubkey(), chosen.hash)
                .map_err(|e| e.to_string())?,
        },
        _ => {
            let mut adjusted = plan.clone();
            adjusted.compute_unit_limit = compute_unit_limit;
            adjusted.compute_unit_price = compute_unit_price;
            adjusted
                .versioned(&signer.pubkey(), chosen.hash)
                .map_err(|e| e.to_string())?
        }
    };
    if simulates && is_changed {
        // The exact message that will be signed must pass too. A changed compute
        // budget is observable to programs and must not inherit a different simulation.
        let checked = chain
            .simulate(&final_transaction, &[])
            .await
            .map_err(|e| e.to_string())?;
        if let Some(error) = checked.error {
            return Err(format!("{error}: {}", tail(&checked.logs)));
        }
    }
    let final_message = final_transaction.message;
    let simulation_us = u64::try_from(simulation_started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let signing_started = std::time::Instant::now();
    let tx = VersionedTransaction::try_new(final_message, &[signer]).map_err(|e| e.to_string())?;
    *signed = Some(std::time::Instant::now());
    let signing_us = u64::try_from(signing_started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let context = context.map(|mut context| {
        context.timing.simulation_us = Some(simulation_us);
        context.timing.signing_us = Some(signing_us);
        context
    });
    tracing::info!(signature = %tx.signatures[0],
        signing_us = u64::try_from(signing_started.elapsed().as_micros()).unwrap_or(u64::MAX),
        simulation_us, blockhash_us,
        compute_units = compute_unit_limit, "transaction signing timing");
    assert_eq!(tx.signatures.len(), 1, "{}: one signer", plan.label());
    chain
        .send_with_context(&tx, context)
        .await
        .map_err(|e| e.to_string())
}

/// Sign and send `plan` as `signer` ([`send_plan`]), and say what became
/// of it: a seat's send, alone or a group's.
pub async fn sent_plan(chain: &dyn ChainClient, signer: &Keypair, plan: &TransactionPlan) -> Sent {
    match send_plan(chain, signer, plan).await {
        Ok(signature) => Sent {
            state: landed(chain, signature).await,
            sent: true,
        },
        Err(reason) => Sent {
            state: SendState::failed(reason),
            sent: false,
        },
    }
}

/// Sign and send `plan` as `signer` ([`send_plan`]) into a pool that lands
/// it later: its signature as [`SendState::Submitted`], which the desk follows
/// to its fate, or why it wasn't sent.
pub async fn pooled_plan(
    chain: &dyn ChainClient,
    signer: &Keypair,
    plan: &TransactionPlan,
) -> Sent {
    match send_plan(chain, signer, plan).await {
        Ok(signature) => Sent {
            state: SendState::Submitted(signature.to_string()),
            sent: true,
        },
        Err(reason) => Sent {
            state: SendState::failed(reason),
            sent: false,
        },
    }
}

/// [`sent_plan`], or [`pooled_plan`] where `pooled`: a seat's one path to
/// its chain.
pub async fn sent_on(
    chain: &dyn ChainClient,
    signer: &Keypair,
    plan: &TransactionPlan,
    pooled: bool,
) -> Sent {
    if pooled {
        pooled_plan(chain, signer, plan).await
    } else {
        sent_plan(chain, signer, plan).await
    }
}

/// What became of a send the world will land in its next block: landed or
/// failed if the chain already has it, else delayed.
pub async fn landed(chain: &dyn ChainClient, signature: Signature) -> SendState {
    match chain.get_transaction(&signature).await {
        Ok(Some(summary)) => match summary.error {
            None => SendState::Landed(signature.to_string()),
            Some(error) => SendState::Failed {
                reason: error.to_string(),
                signature: Some(signature.to_string()),
            },
        },
        // Not yet in a block, or not readable yet: the step after says.
        Ok(None) | Err(_) => SendState::Submitted(signature.to_string()),
    }
}

/// The last lines of a failed simulation's logs, joined.
fn tail(logs: &[String]) -> String {
    logs[logs.len().saturating_sub(FAILURE_LOG_LINES_MAX)..].join(" | ")
}

/// One account trading on one market.
#[async_trait]
pub trait Seat: Send + Sync {
    /// The market, as [`Market::info`] names it.
    fn market(&self) -> &str;

    /// Whether [`Seat::send`] executes `action`.
    fn executes(&self, action: &Action) -> bool;

    /// Send one order a sheet planned for this market, and say what became
    /// of it: the bot's, for a component. Its line's options go on it where
    /// the venue has them.
    async fn send(&self, planned: &Planned) -> Sent;

    /// The instructions [`Seat::send`] would send for `planned`, unsent, so
    /// a host can join several lines into one transaction; `Err` says why
    /// the line can't be built. A seat that sends whole transactions only
    /// answers [`NOT_BUILT`].
    async fn instructions(&self, planned: &Planned) -> SeatResult<Built> {
        let _ = planned;
        Err(NOT_BUILT.into())
    }

    /// The flash loan `planned` (an [`LendingAction::Flash`]) asks for, for an
    /// atomic group whose transaction will hold [`Flash::borrow`]'s first
    /// instruction at index `at`, so the repay can name the borrow. A seat
    /// that lends nothing answers [`NOT_BUILT`].
    async fn flash(&self, planned: &Planned, at: u8) -> SeatResult<Flash> {
        let _ = (planned, at);
        Err(NOT_BUILT.into())
    }

    /// Sign and send `plan`, an atomic group's lines joined into one
    /// transaction, through the seat's chain with its key, and say what
    /// became of it. A seat that builds lines ([`Seat::instructions`])
    /// sends them; every seat of a component's session signs with the same
    /// key, so any of the group's seats can.
    async fn send_plan(&self, plan: &TransactionPlan) -> Sent {
        let _ = plan;
        Sent {
            state: SendState::NotSent(NOT_BUILT.into()),
            sent: false,
        }
    }

    /// Take up to `size` base units on `side`, at no worse than `limit`.
    async fn take(&self, side: Side, size: f64, limit: f64) -> SeatResult {
        let _ = (side, size, limit);
        Err(NOT_A_BOOK.into())
    }

    /// Reduce exposure with venue enforcement and confirmed execution. A
    /// stale position must never turn this into a new position in the other
    /// direction. Unsupported venues refuse instead of using an ordinary take.
    /// Establish flat and order-free state from finalized venue evidence after
    /// the last host exit. Unsupported venues must not infer proof from a float.
    async fn verify_flat(&self) -> SeatResult {
        Err("finalized venue recovery evidence unsupported".into())
    }

    async fn reduce_position(&self, side: Side, size: f64, limit: f64) -> SeatResult {
        let _ = (side, size, limit);
        Err("venue-enforced position reduction unsupported".into())
    }

    /// Rest `size` base units on `side` at `price`.
    async fn rest(&self, side: Side, price: f64, size: f64) -> SeatResult {
        let _ = (side, price, size);
        Err(NOT_A_BOOK.into())
    }

    /// Cancel every order the seat has resting.
    async fn cancel_all(&self) -> SeatResult {
        Err(NOT_A_BOOK.into())
    }

    /// The best bid and ask, as the seat reads them.
    async fn top(&self) -> SeatResult<(Option<f64>, Option<f64>)> {
        Err(NOT_A_BOOK.into())
    }

    /// The best bid and ask among resting orders of at least `min_size` base
    /// units at their price: a quote smaller than that is an odd lot and
    /// sets no touch. A seat that can't read sizes says what [`Seat::top`]
    /// does.
    async fn top_sized(&self, min_size: f64) -> SeatResult<(Option<f64>, Option<f64>)> {
        let _ = min_size;
        self.top().await
    }

    /// The account's position here, in base units: a perp's, the base asset
    /// a spot account holds, or a money market's supply less its debt.
    async fn position(&self) -> SeatResult<f64>;

    /// The market's tick, in quote units; 0 without a book.
    fn tick(&self) -> f64 {
        0.0
    }

    /// The market's lot, in base units: the smallest size an order can
    /// have; 0 where the seat has none.
    fn lot(&self) -> f64 {
        0.0
    }

    /// The price the market itself refers to, where it has one: a perp's
    /// index.
    async fn index(&self) -> SeatResult<Option<f64>> {
        Ok(None)
    }

    /// The signature of the last transaction it landed, where it keeps it.
    fn last_signature(&self) -> Option<String> {
        None
    }
}

/// An asset's reference price in USD, as the spot profile values it: USDC
/// at 1, any other mint at its Pyth feed.
pub async fn price_usd(chain: &dyn ChainClient, mint: &Pubkey) -> Result<Decimal> {
    if *mint == USDC_MINT {
        return Ok(Decimal::ONE);
    }
    let feed = pyth::feed_for_mint(mint)
        .ok_or_else(|| MeterError::Unsupported(format!("no reference price for {mint}")))?;
    pyth::read_price(chain, &feed)
        .await
        .map_err(|e| Error::Transaction {
            label: format!("the price of {mint}"),
            reason: e.to_string(),
        })
}

/// What each market's holdings are worth in USD: the market's own value
/// where it has one ([`Market::value_usd`]), the reference prices
/// ([`value_usd`]) for the rest.
pub async fn value_of_markets(
    chain: &dyn ChainClient,
    held: &[(&dyn Market, Vec<Holding>)],
) -> Result<Decimal> {
    let mut value = Decimal::ZERO;
    let mut rest = Vec::new();
    for (market, holdings) in held {
        match market.value_usd(chain, holdings).await? {
            Some(own) => value += own,
            None => rest.extend(holdings.iter().cloned()),
        }
    }
    Ok(value + value_usd(chain, &rest).await?)
}

/// What `holdings`, read across a session's markets, are worth in USD at
/// the reference prices ([`price_usd`]). A spot asset counts its wallet
/// once, however many markets report it, and what it has on each venue.
/// Holdings that need their own valuation (a perp's, which the session
/// meters; a money market's) are refused.
pub async fn value_usd(chain: &dyn ChainClient, holdings: &[Holding]) -> Result<Decimal> {
    let mut held: BTreeMap<String, (Decimal, Decimal)> = BTreeMap::new();
    for holding in holdings {
        let Holding::Spot(asset) = holding else {
            return Err(MeterError::Unsupported(format!(
                "valuing {holding:?} in a wallet's account"
            ))
            .into());
        };
        let (wallet, on_venue) = held.entry(asset.base.id.0.clone()).or_default();
        *wallet = asset.wallet;
        *on_venue += asset.free + asset.locked;
    }
    let mut value = Decimal::ZERO;
    for (id, (wallet, on_venue)) in held {
        let mint: Pubkey = id.parse().map_err(|_| {
            MeterError::Unsupported(format!(
                "asset {id} is not a mint, so it has no reference price"
            ))
        })?;
        value += (wallet + on_venue) * price_usd(chain, &mint).await?;
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use mtx_core::{Asset, Holdings, Position};
    use mtx_kit::chain::RpcChainClient;

    use super::*;

    /// The compute limit and unit price a signed transaction's budget sets.
    /// A v1 transaction's compute limit and priority fee in lamports, from
    /// its config.
    fn budget(transaction: &VersionedTransaction) -> (Option<u32>, Option<u64>) {
        let solana_transaction::VersionedMessage::V1(message) = &transaction.message else {
            panic!("the kit sends v1")
        };
        (
            message.config.compute_unit_limit,
            message.config.priority_fee,
        )
    }

    #[tokio::test]
    async fn a_bid_is_capped_against_the_simulated_limit_not_the_placeholder() {
        use mtx_kit::chain::{SimulationOutcome, mock::MockChainClient, tx::SubmissionContext};
        let signer = Keypair::new();
        let transfer = solana_system_interface::instruction::transfer(
            &signer.pubkey(),
            &Pubkey::new_unique(),
            1,
        );
        let plan_for = |cap: u64| {
            let mut plan = TransactionPlan::from_group(
                &mtx_kit::chain::tx::InstructionGroup {
                    label: "test".into(),
                    instructions: vec![transfer.clone()],
                },
                1_200_000,
            )
            .with_compute_unit_price(100_000);
            let now = std::time::Instant::now();
            plan.submission_context = Some(SubmissionContext {
                returns_at_dispatch: false,
                inclusion: None,
                fee_lamports_max: Some(5_000 + cap),
                priority_fee_lamports_max: Some(cap),
                quote_started: now,
                timing: Default::default(),
                broadcast_until: now + std::time::Duration::from_secs(5),
                only_route: None,
                priority_tip_lamports: None,
                bundle_tip_lamports: None,
                simulation: mtx_kit::chain::tx::Simulation::Required,
                blockhash: mtx_core::blockhash::BlockhashLifetime::Latest,
                last_valid_block_height: None,
            });
            plan
        };
        for (cap, price) in [(20_000_u64, 100_000_u64), (5_000, 43_478)] {
            let chain = MockChainClient::new();
            chain.push_simulation(SimulationOutcome {
                units_consumed: Some(95_000),
                ..Default::default()
            });
            // The mock refuses a send with a quote deadline; the second
            // simulation is of the exact message that would have been signed.
            let refused = send_plan(&chain, &signer, &plan_for(cap))
                .await
                .unwrap_err();
            assert!(refused.contains("quote expiry"), "{refused}");
            let simulated = chain.simulated();
            assert_eq!(
                simulated.len(),
                2,
                "the exact signed budget is simulated again"
            );
            let (limit, fee) = budget(&simulated[1]);
            assert_eq!(limit, Some(115_000), "the simulated limit, with its margin");
            let priced = (u128::from(price) * 115_000).div_ceil(1_000_000);
            assert_eq!(
                fee.map(u128::from),
                Some(priced),
                "cap {cap}: the floor survives unless the lamport cap binds"
            );
            assert!(fee.unwrap() <= cap);
            assert_eq!(
                chain.simulated().len(),
                2,
                "the exact signed budget is simulated again"
            );
        }
    }

    #[tokio::test]
    async fn a_tip_paid_as_priority_fee_is_priced_over_the_simulated_limit() {
        use mtx_kit::chain::{SimulationOutcome, mock::MockChainClient, tx::SubmissionContext};
        let signer = Keypair::new();
        let transfer = solana_system_interface::instruction::transfer(
            &signer.pubkey(),
            &Pubkey::new_unique(),
            1,
        );
        let tip = 60_000;
        let cap = 20_000;
        let mut plan = TransactionPlan::from_group(
            &mtx_kit::chain::tx::InstructionGroup {
                label: "test".into(),
                instructions: vec![transfer],
            },
            1_200_000,
        )
        .with_compute_unit_price(100_000);
        let now = std::time::Instant::now();
        plan.submission_context = Some(SubmissionContext {
            returns_at_dispatch: false,
            inclusion: None,
            fee_lamports_max: Some(5_000 + cap + tip),
            priority_fee_lamports_max: Some(cap + tip),
            quote_started: now,
            timing: Default::default(),
            broadcast_until: now + std::time::Duration::from_secs(5),
            only_route: None,
            priority_tip_lamports: Some(tip),
            bundle_tip_lamports: Some(tip),
            simulation: mtx_kit::chain::tx::Simulation::Required,
            blockhash: mtx_core::blockhash::BlockhashLifetime::Latest,
            last_valid_block_height: None,
        });
        let chain = MockChainClient::new();
        chain.push_simulation(SimulationOutcome {
            units_consumed: Some(95_000),
            ..Default::default()
        });
        let refused = send_plan(&chain, &signer, &plan).await.unwrap_err();
        assert!(refused.contains("quote expiry"), "{refused}");
        let (limit, fee) = budget(&chain.simulated()[1]);
        assert!(limit.is_some());
        let priority = u128::from(fee.unwrap());
        assert!(
            priority >= u128::from(tip),
            "the priority fee pays the tip: {priority}"
        );
        assert!(
            priority <= u128::from(cap + tip),
            "within the cap that includes it"
        );
    }

    #[tokio::test]
    async fn a_send_on_a_predicted_state_skips_simulation_and_keeps_its_limit() {
        use mtx_kit::chain::{
            mock::MockChainClient,
            tx::{Simulation, SubmissionContext},
        };
        let signer = Keypair::new();
        let transfer = solana_system_interface::instruction::transfer(
            &signer.pubkey(),
            &Pubkey::new_unique(),
            1,
        );
        let mut plan = TransactionPlan::from_group(
            &mtx_kit::chain::tx::InstructionGroup {
                label: "test".into(),
                instructions: vec![transfer],
            },
            200_000,
        )
        .with_compute_unit_price(50);
        let now = std::time::Instant::now();
        plan.submission_context = Some(SubmissionContext {
            returns_at_dispatch: false,
            inclusion: None,
            fee_lamports_max: Some(5_000 + 10),
            priority_fee_lamports_max: Some(10),
            quote_started: now,
            timing: Default::default(),
            broadcast_until: now + std::time::Duration::from_secs(5),
            only_route: None,
            priority_tip_lamports: None,
            bundle_tip_lamports: None,
            simulation: Simulation::SkippedForPredictedState,
            blockhash: mtx_core::blockhash::BlockhashLifetime::Latest,
            last_valid_block_height: None,
        });
        let chain = MockChainClient::new();
        let _ = send_plan(&chain, &signer, &plan).await;
        assert!(chain.simulated().is_empty(), "nothing simulated");
        for sent in chain.sent() {
            let (limit, _) = budget(&sent);
            assert_eq!(limit, Some(200_000), "the plan's limit, untightened");
        }
    }

    fn spot(symbol: &str) -> MarketRef {
        MarketRef {
            venue: "phoenix".into(),
            kind: MarketKind::OrderBook(mtx_core::InstrumentKind::Spot),
            symbol: symbol.into(),
        }
    }

    #[tokio::test]
    async fn a_venue_offers_instruments_by_kind() {
        let phoenix = spot_venue("phoenix", "http://127.0.0.1:1").unwrap();
        assert_eq!(phoenix.id(), &VenueId::new("phoenix"));
        assert!(phoenix.markets().contains(&spot("SOL-USDC")));
        // Without the snapshot's exchange, no perps.
        assert!(
            phoenix
                .markets()
                .iter()
                .all(|i| i.kind == MarketKind::OrderBook(mtx_core::InstrumentKind::Spot))
        );
        let perp = MarketRef {
            kind: MarketKind::OrderBook(mtx_core::InstrumentKind::Perpetual),
            ..spot("SPCX")
        };
        assert!(phoenix.market(&perp).await.is_err());
        let openbook = spot_venue("openbook", "http://127.0.0.1:1").unwrap();
        assert!(openbook.markets().iter().all(|i| i.venue == "openbook"
            && i.kind == MarketKind::OrderBook(mtx_core::InstrumentKind::Spot)));
        assert!(
            openbook.market(&spot("SOL-USDC")).await.is_err(),
            "Phoenix's"
        );
        assert!(spot_venue("raydium", "http://127.0.0.1:1").is_err());
    }

    #[tokio::test]
    async fn a_wallet_counts_each_asset_once_and_values_it() {
        let usdc = Asset::new(USDC_MINT.to_string(), "USDC", 6).unwrap();
        let held = |wallet, free, locked| {
            Holding::Spot(Holdings {
                wallet,
                free,
                locked,
                ..Holdings::empty(usdc.clone())
            })
        };
        // No read for USDC: nothing answers at this address.
        let chain = RpcChainClient::new("http://127.0.0.1:1");
        let value = value_usd(
            &chain,
            &[
                held(Decimal::from(100), Decimal::from(5), Decimal::from(1)),
                held(Decimal::from(100), Decimal::from(2), Decimal::from(0)),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            value,
            Decimal::from(108),
            "the wallet once, each venue's own"
        );
        let perp = Holding::Perp(Position::flat(
            mtx_core::InstrumentId::new("phoenix:perp:SPCX"),
            VenueId::new("phoenix"),
        ));
        assert!(value_usd(&chain, &[perp]).await.is_err());
    }
}
