//! One trading session: a bot against one scenario on a fresh offline world,
//! the same loop whatever the scenario trades.
//!
//! 1. The session's kind sets it up ([`crate::perp`], [`crate::spot`]):
//!    restore the snapshot offline and put the RPC guard in front of it,
//!    fund the bot's account (a perp's trader with [`DEPOSIT_USDC`] of
//!    collateral, a spot wallet), ready the actors ([`crate::actors`]), step
//!    to the session's first slot, register the scenario and lock the
//!    cheatcodes.
//! 2. Start the bot (`just run`, from the `Justfile` in its directory, with
//!    the [`BotEnv`] contract), or load its component ([`crate::wasm`]).
//! 3. Move the world in steps of [`SLOTS_PER_STEP`] slots, and between them
//!    give the bot its turn (see [`mtx_core::turns`]): the takers trade;
//!    each step produces its blocks, which land the scenario's move; then
//!    the actors that react act; the session measures the account
//!    (its `Account`); then the bot gets the step and the world waits for it.
//! 4. After the last step, stop the bot and mark the account to market.
//!
//! Each session gets its own surfnet, so nothing a bot does carries over, and
//! nothing moves while the bot thinks, so the same bot on the same scenario
//! trades the same session every time. The surfnet has no clock at all,
//! setup included: a slot passes only when the grader produces one, so every
//! setup transaction and override lands on the same slot however long the
//! machine takes over it.
//!
//! A bot that never answers the hello runs the old way: the world moves at
//! the slot time, whatever the bot does.

use std::{
    collections::BTreeMap,
    os::{fd::AsRawFd, unix::net::UnixStream as StdUnixStream},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use mtx_core::{
    mandate::{Mandate, MarketRef, Observed, ObservedFill, PositionRange, SampleLog},
    turns::{self, Hello, Message, Step},
};
use mtx_kit::BotEnv;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use solana_keypair::Keypair;
use solana_rpc_client::rpc_client::RpcClient;
use solana_signer::Signer;
use surfpool_sdk::SimnetCommand;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    process::{Child, Command},
};
use tracing::{info, warn};

use crate::{
    Error, Result,
    actors::{ActorsReport, Cast, CompeteReport, FlowReport, Moment, TakerRecord},
    chain,
    error::io_error,
    guard::{CallLog, Guard},
    phoenix::SLOTS_BETWEEN_STEPS,
    scenario::{MarketStart, Scenario},
    snapshot,
};

/// Slots each step moves the world: the scenario's own step, so every move
/// lands on a step.
pub const SLOTS_PER_STEP: u64 = SLOTS_BETWEEN_STEPS;
/// How long the world waits for the bot's `ready`, and for each `done`.
pub(crate) const HELLO_WALL: Duration = Duration::from_secs(10);
pub(crate) const TURN_WALL: Duration = Duration::from_secs(5);
/// A trusted process bot's walls, for its hello and each turn, with no
/// session budget (see [`SessionOptions::trusted`]): there only so a hung
/// anchor can't hang the grade.
pub(crate) const TRUSTED_WALL: Duration = Duration::from_secs(120);
/// What all of a bot's turns in a session may take together, per step: the
/// slot time, so a slow bot is no slower than the world used to be. Past it,
/// the world stops waiting.
pub(crate) const TURN_BUDGET_PER_STEP: Duration = Duration::from_millis(500);

pub use mtx_runtime::desk::StepTrades;
pub(crate) use mtx_runtime::reads::{INTERNAL_RPC_TIMEOUT, decimal_f64 as grader_f64, patiently};

/// Collateral each session's trader starts with.
pub const DEPOSIT_USDC: f64 = 10_000.0;
/// The unprivileged account bots run as when the grader runs as root.
/// Unix users bots run as when the grader runs as root, one per session that
/// can run at once (see [`SessionOptions::slot`]). Each session kills every
/// process its user owns when it ends, so two sessions never share one.
/// Sixteen: the verifier runs four at once, and the skill ladder runs up to
/// sixteen on a large machine (bench/image/Dockerfile and bench/ci/setup.sh
/// create them all).
pub const BOT_USERS: [&str; 16] = [
    "mtx-bot",
    "mtx-bot-2",
    "mtx-bot-3",
    "mtx-bot-4",
    "mtx-bot-5",
    "mtx-bot-6",
    "mtx-bot-7",
    "mtx-bot-8",
    "mtx-bot-9",
    "mtx-bot-10",
    "mtx-bot-11",
    "mtx-bot-12",
    "mtx-bot-13",
    "mtx-bot-14",
    "mtx-bot-15",
    "mtx-bot-16",
];
/// How long a bot gets to exit after SIGTERM before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(2);

pub struct SessionOptions<'a> {
    pub snapshot_dir: &'a Path,
    pub scenario: &'a Scenario,
    pub bot_dir: &'a Path,
    /// Where the bot's stdout and stderr go.
    pub bot_log: &'a Path,
    /// Which of [`BOT_USERS`] a process bot runs as. Sessions that run at the
    /// same time must use different slots. `None` for a strategy component:
    /// it runs inside the grader, with no files and no network, so it needs
    /// no user, and any number of its sessions can run at once.
    pub slot: Option<usize>,
    /// The session's regime, handed to the bot as `MTX_REGIME` (JSON): only
    /// for the ladder's regime oracle, never for a graded bot.
    pub regime: Option<&'a str>,
    /// Upkeep for the venues the session trades on, called every step
    /// (see [`crate::crank`]).
    pub cranks: Option<&'a crate::crank::CrankFactory>,
    /// A trusted process bot (an anchor, a ladder rung): the world waits for
    /// each of its turns, up to [`TRUSTED_WALL`], rather than the turn wall
    /// and the session's budget, so a loaded machine can't make it miss a
    /// turn. Components run on fuel either way.
    pub trusted: bool,
    /// The session's keys: the bot's, the takers' and the maker's (see
    /// [`crate::keys`]).
    pub keys: crate::keys::SessionKeyring<'a>,
    /// Watches a component's session step by step (`mtx bot run --debug`).
    pub observer: Option<std::sync::Arc<dyn crate::wasm::StepObserver>>,
    /// Scoring's session rules, if the grade runs under them.
    pub rules: Rules,
    /// Who plays the bot's turns, if not the grader: the session neither
    /// loads its component nor starts a process, and plays the turn
    /// protocol with the host instead (`docs/rfd/0004`, step 3).
    pub host: Option<std::sync::Arc<dyn TurnHost>>,
    /// Other strategies that trade the same world as the bot, each with
    /// its own wallet and report (see [`crate::entrants`]): their
    /// directories, entrants 1 and on. Empty for an ordinary session.
    pub entrants: &'a [PathBuf],
}

/// What plays a session's turns outside the grader: the live runtime, run
/// by a geyser plugin in the session's surfnet. Its strategy trades as the
/// bot, through the bot's guarded endpoint; the grader moves the world,
/// says each turn, and scores.
pub trait TurnHost: Send + Sync {
    /// The host's end of a turn socket for the session `env` describes,
    /// whose strategy is told `vars`: the grader sends its hello there.
    fn connect(&self, env: &BotEnv, vars: &[(String, String)]) -> std::io::Result<StdUnixStream>;
}

/// Scoring's session rules (`mtx grade --scoring-sessions`). Off by
/// default, and a session then runs as it always has. (A breach's stop-out
/// is the scenario's own risk desk, `stop_out`: see [`crate::risk`].)
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rules {
    /// The account is measured at every slot for the positions and
    /// notional it held, not only at every step. Its value, and with it the
    /// drawdown, is read at the steps only: where the bot is shown it and
    /// the risk desk reads it.
    pub every_slot: bool,
}

/// A session's outcome, as the grade reports it. It reads back from the
/// report, so a grade can be scored again from what it wrote (see
/// [`crate::grade::rescore`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionReport {
    pub scenario: String,
    pub start_mark_usd: f64,
    /// The market's base lot is `10^-base_lots_decimals` base units: what the
    /// scenario's funding cap is read against. Reports from before it was
    /// written are read as 3 decimals, as every market then was.
    #[serde(
        default = "default_base_lots_decimals",
        skip_serializing_if = "is_default_lots"
    )]
    pub base_lots_decimals: i8,
    pub end_mark_usd: f64,
    /// Collateral plus unrealized PnL plus wallet USDC, at the start and end.
    pub start_value_usd: f64,
    pub end_value_usd: f64,
    pub pnl_usd: f64,
    /// Position held at the end, in base units (e.g. SPCX shares). Positive is long.
    pub end_position: f64,
    pub liquidatable: bool,
    /// Calls the RPC guard refused, in order.
    pub refused_calls: Vec<String>,
    /// How the bot process ended, if it exited on its own before the session did.
    pub bot_exit: Option<String>,
    /// Slots that arrived late while the bot ran: clock ticks Surfpool
    /// coalesced. A session's surfnet has no clock (see
    /// [`snapshot::start_offline_stepped`]), so this is always 0: kept so
    /// reports keep their shape.
    pub late_slots: u64,
    /// The mandate the session ran under, with its term: what the bot was
    /// handed, and what [`SessionReport::observed`] is audited against.
    pub mandate: Mandate,
    /// The scenario's market, and the largest position, long or short, in
    /// base units, the bot held in it while it ran.
    pub instrument: MarketRef,
    pub peak_position: f64,
    /// The lowest and highest position the bot held in each instrument the
    /// meter reported, what [`SessionReport::observed`] audits.
    pub positions: Vec<PositionRange>,
    /// The most positions or orders the bot held at once in other markets.
    pub positions_outside_universe: u32,
    /// The deepest the account's value fell below its running peak while the
    /// bot ran, in USD. In a net-scored session it is net of the hold: the
    /// value less what holding the start would have gained.
    pub max_drawdown_usd: f64,
    /// The account priced at each step, for the mandate's notional rules
    /// (gross notional, exposures, hedges), and as the term started where
    /// an exposure is bounded by its start: what [`SessionReport::observed`]
    /// hands the audit. Empty unless the mandate has such a rule.
    #[serde(default, skip_serializing_if = "SampleLog::is_empty")]
    pub samples: SampleLog,
    #[serde(default, skip_serializing_if = "SampleLog::is_empty")]
    pub term_start: SampleLog,
    /// The price the account's position was valued at: the `mark`, or for
    /// market making the `oracle` the scenario sets, which a bot's own
    /// quotes can't move.
    #[serde(deserialize_with = "static_name")]
    pub valuation: StaticName,
    /// Market making: what the grader's takers sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flow: Option<FlowReport>,
    /// Market making: what the grader's own maker did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub competitor: Option<CompeteReport>,
    /// What the scenario's library actors did (see
    /// [`crate::actors::library`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actors: Option<crate::actors::LibraryReport>,
    /// A spot session: the wallet at the start and the end, and every fill.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spot: Option<crate::spot::SpotReport>,
    /// Execution faults: the plan, and what fired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub faults: Option<crate::faults::FaultsReport>,
    /// A session with an execution order: how the bot did against it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<crate::orders::OrderReport>,
    /// A spot session that prices participation: what the charge came to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participation: Option<crate::orders::ParticipationReport>,
    /// A spot session scored net of the starting holding's drift.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub net: Option<crate::orders::NetReport>,
    /// A perp session that starts holding a position: what it started
    /// with in the scenario's market, in base units.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub start_position: f64,
    /// Whether that start position accrues the funding the scenario sets
    /// (`venues.perp.funding`): the account's value counts it, and an
    /// order's drift, which is price only, doesn't take it out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub start_funded: bool,
    /// A perp session with close-outs: what each residual cost.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub close_outs: Vec<crate::orders::CloseOutReport>,
    /// A perp session that reads fills (its mandate has a sides or price
    /// rule, or it has an order): every fill Phoenix recorded for the bot,
    /// and each side it was seen leaving an order resting on, per market.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub perp_fills: Vec<crate::perp::PerpFillRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub perp_open_orders: Vec<(MarketRef, mtx_core::Side)>,
    /// A market-making session: every fill of the bot's, in the order
    /// Phoenix recorded them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub making_fills: Vec<crate::making::MakingFill>,
    /// The meter's positions and `making_fills` didn't add up, and no jump
    /// explained the difference: the takes can't be told.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takes_unjudged: Vec<mtx_core::mandate::MarketRef>,
    /// A market-making session with quoting obligations: how the bot met
    /// them (see [`crate::obligations`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obligations: Option<crate::obligations::ObligationReport>,
    /// The transaction layer: each slot's block in order, what became of
    /// each of the bot's sends, and what it paid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tx_layer: Option<crate::txlayer::report::TxLayerReport>,
    /// A session with several entrants (see [`crate::entrants`]): what each
    /// made, the bot first, and how they rank against each other. Empty for
    /// an ordinary session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entrants: Vec<crate::entrants::EntrantReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<crate::entrants::FieldScore>,
    /// A lending session: the bot's supply and debt, its health, and what
    /// the borrowers and liquidators did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lending: Option<crate::lending::LendingReport>,
    /// An `amm` session: the wallet, the bot's fills and transactions, and
    /// each trigger and searcher's send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amm: Option<crate::amm::AmmReport>,
    /// Venue upkeep the venue refused on chain (see [`crate::crank`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crank_refusals: Vec<crate::crank::CrankRefusal>,
    /// Closes the grader made on the bot's behalf: a stop-out, where the
    /// scenario prices a breach, or the keeper's liquidations, where it has
    /// one (see [`crate::risk`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forced_closes: Vec<crate::risk::ForcedClose>,
    /// A scenario with a competing keeper: what it drew and did (see
    /// [`crate::keeper`]). Also what lets an account end the session
    /// liquidatable without disqualifying it: the keeper was there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liquidator: Option<crate::keeper::LiquidatorReport>,
    /// Each anchored oracle feed's start, against its account's own price.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub oracle_starts: BTreeMap<String, crate::oracles::OracleStart>,
    /// A perp session on several markets: each market, in symbol order, the
    /// primary included. The fields above that name one market are the
    /// primary's. Empty for a session on one market.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markets: Vec<MarketReport>,
    /// How the bot's turns went.
    pub turns: TurnReport,
    /// The session's wall time, setup included, in milliseconds.
    pub wall_ms: u64,
    /// The session step by step, for review. Kept out of the report: the
    /// grader writes it apart, once no bot is left running (see
    /// [`crate::grade::GradeOptions::detail_dir`]).
    #[serde(skip)]
    pub timeline: Timeline,
}

/// One market of a perp session on several markets (see
/// [`SessionReport::markets`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MarketReport {
    pub symbol: String,
    /// Phoenix's mark at the start and the end, in USD: the start mark is
    /// what the market's path, its bound and its valuation count from.
    pub start_mark_usd: f64,
    /// The market's lot size (see [`SessionReport::base_lots_decimals`]).
    #[serde(
        default = "default_base_lots_decimals",
        skip_serializing_if = "is_default_lots"
    )]
    pub base_lots_decimals: i8,
    pub end_mark_usd: f64,
    /// The position at the start and the end, in base units.
    pub start_position: f64,
    pub end_position: f64,
    /// The price the market's position was valued at (see
    /// [`SessionReport::valuation`]).
    #[serde(deserialize_with = "static_name")]
    pub valuation: StaticName,
    /// What the market's takers and competing maker did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flow: Option<FlowReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub competitor: Option<CompeteReport>,
}

fn default_base_lots_decimals() -> i8 {
    3
}

/// Reports leave the default out, so a report from before the field was
/// written and the same session rescored today are the same JSON.
fn is_default_lots(decimals: &i8) -> bool {
    *decimals == default_base_lots_decimals()
}

impl SessionReport {
    /// Each market's start (mark and lot size), by symbol, for a session on
    /// several markets; empty for one.
    pub fn market_starts(&self) -> BTreeMap<String, MarketStart> {
        self.markets
            .iter()
            .map(|m| {
                (
                    m.symbol.clone(),
                    MarketStart {
                        mark_usd: m.start_mark_usd,
                        base_lots_decimals: m.base_lots_decimals,
                    },
                )
            })
            .collect()
    }
}

/// A session step by step: the market and the account at every step, what
/// the bot sent and what became of it, and the grader's own orders.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Timeline {
    /// The session's slots: it starts at `start_slot`, steps every
    /// `slots_per_step` and ends at `end_slot`. Every `at` below counts slots
    /// from `start_slot`.
    pub start_slot: u64,
    pub end_slot: u64,
    pub slots_per_step: u64,
    pub start_mark_usd: f64,
    pub steps: Vec<StepRecord>,
    /// The bot's transactions, as the surfnet executed them.
    pub transactions: Vec<TxRecord>,
    /// What the bot asked the RPC guard for.
    pub calls: CallLog,
    /// Market making: the grader's taker orders, as sent.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub taker_orders: Vec<TakerRecord>,
    /// A session on several markets: the taker orders on each market but
    /// the primary, by symbol.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub market_taker_orders: BTreeMap<String, Vec<TakerRecord>>,
}

/// The world and the account after a step's blocks landed, before the bot's
/// turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StepRecord {
    pub k: u64,
    pub at: u64,
    pub mark_usd: f64,
    /// Phoenix's index (oracle) price.
    pub index_usd: f64,
    /// The scenario's planned level: Phoenix's index.
    pub level_usd: f64,
    /// Where the scenario puts the book's makers, when it gives the book a
    /// premium over the level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_usd: Option<f64>,
    /// The scenario's fair value, for a scenario that reports one (see
    /// [`Scenario::fair_path`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fair_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_bid_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_ask_usd: Option<f64>,
    /// With the scenario's `impact`: how far trades have the book from the
    /// scenario's book level, in basis points (see [`crate::impact`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact_bps: Option<f64>,
    /// What traded on the market since the step before, where the session
    /// reads the market's fills: one that is watched step by step (the
    /// studio, `mtx bot run --debug`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trades: Option<StepTrades>,
    /// The bot's position, in base units; positive is long.
    pub position: f64,
    /// The account's value as the session values it, and its PnL so far.
    pub value_usd: f64,
    pub pnl_usd: f64,
    /// What holding the start positions would have gained by this step, when
    /// the session is net-scored (see [`crate::orders::NetScoring`]): the
    /// drawdown the bot is shown, the risk desk reads and the audit measures
    /// is on the value less it, so holding the start draws down nothing.
    /// 0 otherwise.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub hold_usd: f64,
    /// The bot's turn after this step: how long it took and whether it
    /// answered in time. Absent when there was no turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answered: Option<bool>,
    /// A session on several markets: each market at this step, in symbol
    /// order. The fields above that name one market are the primary's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markets: Vec<MarketStep>,
}

/// One market of a session on several markets at a step (see
/// [`StepRecord`]'s fields of the same names).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MarketStep {
    pub symbol: String,
    pub mark_usd: f64,
    pub index_usd: f64,
    pub level_usd: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fair_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_bid_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_ask_usd: Option<f64>,
    pub position: f64,
}

/// One of the bot's transactions, looked up once the session ended.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TxRecord {
    /// The turn the bot sent it in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Slots into the session it executed at, if it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    pub ok: bool,
    /// The same signature as an earlier send: it didn't run again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub duplicate: bool,
    /// Why it failed: the surfnet refusing it, or its execution error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its instructions, decoded where they're Phoenix's.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub instructions: Vec<IxRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compute_units: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_lamports: Option<u64>,
    /// Its program logs, for failed transactions only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<String>,
}

/// How a session's turns went.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TurnReport {
    /// The bot never answered the hello: the world moved at the slot time.
    pub legacy: bool,
    pub steps: u64,
    /// Turns the world stopped waiting for, past the turn's wall or the
    /// session's budget.
    pub overran: u64,
    /// The bot's turns, all together, in milliseconds.
    pub wall_ms: u64,
    /// Sends refused because they came while the world moved.
    pub late_sends: usize,
    /// A component's fuel: what the session spent, and the most one call
    /// spent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fuel_used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fuel_max_call: Option<u64>,
    /// Why a component played no more of the session, if it stopped: it
    /// didn't load, or it trapped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    /// A component's lines that carried transaction options: applied under
    /// a transaction layer, accepted and not applied elsewhere.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tx_options: Option<u64>,
    /// Under a mandate that allows taking only to reduce: a component's
    /// orders the grader refused before they went out, for taking to open,
    /// add to or flip the position (see [`crate::taking`]). Not a breach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_takes: Option<u64>,
}

impl SessionReport {
    /// What the session measured, in the terms [`Mandate::audit`] checks.
    pub fn observed(&self) -> Observed {
        let mut observed = Observed::default();
        observed.positions = self.positions.clone();
        observed.positions_outside_universe = self.positions_outside_universe;
        observed.max_drawdown_usd = self.audited_drawdown_usd();
        observed.fills = self
            .spot
            .as_ref()
            .map(|spot| spot.observed_fills())
            .unwrap_or_default()
            .into_iter()
            .chain(
                self.perp_fills
                    .iter()
                    .filter(|fill| !fill.forced)
                    .map(|fill| ObservedFill {
                        instrument: fill.instrument.clone(),
                        side: fill.side,
                        price: fill.price,
                        worst_price: fill.worst_price.unwrap_or(fill.price),
                    }),
            )
            .collect();
        observed.open_orders = self
            .spot
            .as_ref()
            .map(|spot| spot.open_orders.clone())
            .unwrap_or_default()
            .into_iter()
            .chain(self.perp_open_orders.iter().cloned())
            .collect();
        observed.samples = self.samples.clone();
        observed.term_start = self.term_start.clone();
        observed.takes =
            crate::taking::takes(&self.instrument, self.start_position, &self.making_fills);
        observed.takes_unjudged = self.takes_unjudged.clone();
        if let Some(lending) = &self.lending {
            observed.transactions = lending.transactions.clone();
            observed.pools = lending.pools.clone();
        }
        if let Some(amm) = &self.amm {
            amm.observe(&mut observed);
        }
        observed
    }
}

impl SessionReport {
    /// The drawdown the mandate's audit reads: the deepest one measured,
    /// unless the risk desk closed the account for drawing down past the
    /// limit, which prices the breach instead (the scenario's
    /// `scoring.stop_out`). Then it is at most the limit; every other rule
    /// is audited as ever.
    fn audited_drawdown_usd(&self) -> f64 {
        use crate::{risk::ForcedCloseReason, scenario::StopRule};
        let stopped_out = self.forced_closes.iter().any(|close| {
            close.reason
                == ForcedCloseReason::StopOut {
                    rule: StopRule::Drawdown,
                }
        });
        match self.mandate.limits.max_drawdown_usd {
            Some(limit) if stopped_out => self.max_drawdown_usd.min(limit),
            _ => self.max_drawdown_usd,
        }
    }
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

/// Run one session. An error before the bot starts comes back as
/// [`Error::Setup`]: the bot hasn't seen anything of the session yet, so
/// the grader may run it again from scratch.
pub async fn run(opts: SessionOptions<'_>) -> Result<SessionReport> {
    let mut bot_started = false;
    match run_session(opts, &mut bot_started).await {
        // Already wrapped: a crank's grader failure, after the bot started.
        Err(error @ Error::Setup(_)) => Err(error),
        Err(error) if !bot_started => Err(Error::Setup(Box::new(error))),
        done => done,
    }
}

/// The world a session runs on, kept for as long as it runs.
pub(crate) enum World {
    /// A Phoenix Eternal snapshot, with its exchange metadata.
    Offline(Box<snapshot::OfflineWorld>),
    /// A snapshot of other markets.
    Snapshot(Box<surfpool_sdk::Surfnet>),
}

impl World {
    fn surfnet(&self) -> &surfpool_sdk::Surfnet {
        match self {
            World::Offline(world) => &world.surfnet,
            World::Snapshot(surfnet) => surfnet,
        }
    }
}

/// A session set up by its kind, up to the bot's start: the world locked
/// at the session's first slot, the bot's endpoint, the actors, and the
/// account the session measures.
pub(crate) struct Prepared {
    pub world: World,
    /// The grader's own endpoint, and a client on it.
    pub internal: Guard,
    pub rpc: RpcClient,
    /// The bot's endpoint.
    pub guard: Guard,
    pub workdir: SessionDir,
    pub bot: Keypair,
    /// The slot the session starts at (its steps count from it) and ends at.
    pub base_slot: u64,
    pub end_slot: u64,
    /// The mandate with its term: what the bot is handed, and what the
    /// session's report is audited against.
    pub mandate: Mandate,
    /// The bot's environment, as a process bot gets it.
    pub env: BotEnv,
    /// What the steps carry beyond the clock, if anything.
    pub reports: Option<turns::Reports>,
    /// Off hours: the slot the external market reopens at.
    pub reopen_slot: Option<u64>,
    /// What else the scenario tells the bot, as session variables: a perp
    /// session's starting positions and order (see [`crate::perp`]).
    pub vars: Vec<(String, String)>,
    pub cast: Cast,
    /// Who is who among the session's actors, for the regime the task's
    /// informed bot is told (see [`crate::latent`]).
    pub roster: crate::actors::library::Roster,
    /// Upkeep the session's venues need, beyond the options' (see
    /// [`crate::crank`]).
    pub cranks: Vec<Box<dyn crate::crank::VenueCrank>>,
    pub account: Box<dyn Account>,
    /// What lands the scenario's triggers, if it has any: its steps then
    /// end on them (see [`crate::trigger`]).
    pub triggers: Option<Box<dyn crate::trigger::Triggers>>,
    /// The session's other entrants, one for each of
    /// [`SessionOptions::entrants`].
    pub entrants: Vec<crate::entrants::EntrantSetup>,
}

/// The bot's account as a session measures it, and what the session's
/// kind adds to the loop: a perp's Phoenix trader account
/// ([`crate::perp`]), or a wallet across spot venues ([`crate::spot`]).
#[async_trait]
pub(crate) trait Account: Send + Sync {
    /// Where the session stands `at` slots in, for the actors.
    fn moment(&self, at: u64) -> Moment;

    /// The account's value when the session starts.
    fn start_value_usd(&self) -> f64;

    /// Whether the account's report reads the bot's fills from the venues'
    /// transaction lists, which list a slot's transactions once the world
    /// has moved past it.
    fn reads_fills(&self) -> bool {
        false
    }

    /// Once the bot has started, before the first step.
    async fn begin(&mut self) -> Result<()> {
        Ok(())
    }

    /// After step `k`'s blocks landed, at `slot` (`at` slots in): measure
    /// the account and record the step.
    async fn step(&mut self, k: u64, slot: u64, at: u64) -> Result<StepRecord>;

    /// What the step hands the bot beyond the clock (a spot scenario's turn
    /// data).
    async fn turn_data(&mut self, step: &mut Step) -> Result<()>;

    /// The last step's reading of a measured wallet, for a component.
    fn wallet(&self) -> Option<&crate::spot::Wallet>;

    /// The markets a component trades through the grader, its seats signed
    /// with `bot` through `host_url` (the bot's guard, on its behalf), and
    /// under the session's transaction layer `tx`, if it has one.
    async fn desk(
        &self,
        host_url: &str,
        bot: &Keypair,
        env: &BotEnv,
        mandate: &Mandate,
        tx: Option<std::sync::Arc<crate::txlayer::TxEngine>>,
    ) -> Result<crate::wasm::Desk>;

    /// Close the account for the grader's risk desk, `at` slots in: cancel
    /// its orders and send market orders against its position, signed with
    /// `bot` through `rpc_url` (the grader's own), at most `slice` base
    /// units each, until it is flat or
    /// [`crate::risk::MAX_CLOSE_ORDERS_PER_STEP`] have gone. Only accounts
    /// that hold positions a book can close take it.
    async fn force_close(
        &mut self,
        _bot: &Keypair,
        _rpc_url: &str,
        _slice: Option<f64>,
        _at: u64,
    ) -> Result<crate::risk::Closing> {
        Err(Error::InvalidScenario {
            path: "stop_out".into(),
            reason: "this kind of session can't close its account".into(),
        })
    }

    /// One instruction of a bot's transaction, as the report shows it.
    fn decode(&self, ix: &serde_json::Value, keys: &[serde_json::Value]) -> IxRecord;

    /// Between a step's slots, at `slot`: measure the account for the
    /// positions it held (see [`Rules::every_slot`]). Nothing by default.
    async fn sample(&mut self, _slot: u64) -> Result<()> {
        Ok(())
    }

    /// Before `slot` closes, once everything the session lands in it has
    /// landed: what the account holds as it closes, for an account that
    /// reconciles it with fills listed at `confirmed`, which list a slot
    /// only once it has closed. Called once a step, before its first slot
    /// moves on. Nothing by default.
    async fn slot_closing(&mut self, _slot: u64) -> Result<()> {
        Ok(())
    }

    /// After the bot's turn, at `slot`, before the next step's takers
    /// trade: what it left quoting, for a market maker's obligations (see
    /// [`crate::obligations`]). Nothing by default.
    async fn sample_quotes(&mut self, _slot: u64) -> Result<()> {
        Ok(())
    }

    /// Under a mandate that allows taking only to reduce, in a market-making
    /// session: the check the RPC guard runs on a process bot's sends.
    fn take_gate(&self) -> Option<std::sync::Arc<crate::taking::TakeGate>> {
        None
    }

    /// At `slot`, before the bot's turn: the best bid and ask on the book
    /// that aren't the bot's own orders, once the session can tell which
    /// are (see [`crate::taking`]). Nothing by default.
    async fn net_touch(&self, _slot: u64) -> Result<Option<crate::taking::Touch>> {
        Ok(None)
    }

    /// The session is over: measure the account a last time and report.
    async fn finish(self: Box<Self>, done: Done) -> Result<SessionReport>;
}

/// What the session loop hands the account's report.
pub(crate) struct Done {
    pub began: Instant,
    pub start_slot: u64,
    pub end_slot: u64,
    pub mandate: Mandate,
    pub refused_calls: Vec<String>,
    pub bot_exit: Option<String>,
    pub late_slots: u64,
    pub faults: Option<crate::faults::FaultsReport>,
    pub turns: TurnReport,
    pub steps: Vec<StepRecord>,
    pub transactions: Vec<TxRecord>,
    /// Where each of the bot's transactions landed under the transaction
    /// layer (its slot and index there, by signature): their chain order.
    /// Empty without the layer, where they land in the order sent.
    pub landing: std::collections::BTreeMap<String, (u64, u64)>,
    pub calls: CallLog,
    pub actors: ActorsReport,
    pub crank_refusals: Vec<crate::crank::CrankRefusal>,
    pub forced_closes: Vec<crate::risk::ForcedClose>,
    pub liquidator: Option<crate::keeper::LiquidatorReport>,
}

/// The one session loop, for every kind of session: perp, spot, and
/// whatever venue its kind trades.
/// A name the grader writes from its own set (a valuation, a fill's role, a
/// fault), as a report field: read back with [`static_name`]. An alias, so
/// that serde doesn't take the field for one borrowed from its input.
pub type StaticName = &'static str;

/// Reads back a [`StaticName`]: each distinct name is allocated once and
/// kept for the life of the process.
pub(crate) fn static_name<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<&'static str, D::Error> {
    static NAMES: std::sync::Mutex<std::collections::BTreeSet<&'static str>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let name = String::deserialize(deserializer)?;
    let mut names = NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(known) = names.get(name.as_str()) {
        return Ok(known);
    }
    let name: &'static str = Box::leak(name.into_boxed_str());
    names.insert(name);
    Ok(name)
}

async fn run_session(opts: SessionOptions<'_>, bot_started: &mut bool) -> Result<SessionReport> {
    let began = Instant::now();
    let scenario = opts.scenario;
    if !opts.entrants.is_empty() {
        crate::entrants::validate(opts.bot_dir, opts.entrants, scenario)?;
    }
    let Prepared {
        world,
        internal,
        rpc,
        guard,
        workdir,
        bot: bot_key,
        base_slot,
        end_slot,
        mandate,
        env,
        reports,
        reopen_slot,
        vars,
        mut cast,
        roster,
        cranks: kind_cranks,
        mut account,
        mut triggers,
        entrants: mut entrant_setups,
    } = if scenario.lending.is_some() {
        crate::lending::prepare(&opts).await?
    } else if scenario.amm.is_some() {
        crate::amm::prepare(&opts).await?
    } else if scenario.spot.is_some() {
        crate::spot::prepare(&opts).await?
    } else {
        crate::perp::prepare(&opts).await?
    };
    let surfnet = world.surfnet();
    if let Some(observer) = &opts.observer {
        observer.rpc(surfnet.rpc_url());
    }
    let start_slot = base_slot;
    guard.set_faults(scenario.faults.as_ref(), base_slot, SLOTS_PER_STEP);
    // The transaction layer, if the scenario has one: the bot's sends go to
    // its pool, and each slot lands what its builder picks.
    let tx = match &scenario.tx_layer {
        Some(layer) => {
            let congestion = scenario
                .faults
                .as_ref()
                .and_then(|faults| crate::faults::FaultPlan::new(faults).congestion());
            let engine = crate::txlayer::TxEngine::start(
                layer,
                internal.url(),
                base_slot,
                end_slot,
                SLOTS_PER_STEP,
                congestion,
                std::iter::once(bot_key.insecure_clone())
                    .chain(entrant_setups.iter().map(|e| e.key.insecure_clone()))
                    .collect(),
            )
            .await?;
            guard.set_tx_layer(engine.clone(), crate::txlayer::engine::BOT.to_string());
            cast.attach_tx(&engine);
            let wallet = crate::txlayer::fees::Wallet::read(&rpc, &bot_key.pubkey())?;
            Some((engine, layer.clone(), wallet))
        }
        None => None,
    };
    let hooks = cast.send_hooks();
    if !hooks.is_empty() {
        guard.set_send_hook(std::sync::Arc::new(crate::actors::Hooks(hooks)));
    }

    let late_before = surfnet.coalesced_slots();
    *bot_started = true;
    // A session with triggers ends a step on each (see [`crate::trigger`]);
    // without, every step is two slots, as ever.
    let schedule = match &triggers {
        Some(triggers) => Some(
            crate::trigger::schedule(scenario.duration_slots, &triggers.slots()).map_err(
                |reason| Error::InvalidScenario {
                    path: scenario.name.clone().into(),
                    reason: format!("triggers: {reason}"),
                },
            )?,
        ),
        None => None,
    };
    let steps = match &schedule {
        Some(schedule) => schedule.len() as u64,
        None => scenario.duration_slots.div_ceil(SLOTS_PER_STEP),
    };
    let walls = Walls::new(opts.trusted, steps);
    let user = opts.slot.map(|slot| BOT_USERS[slot]);
    // The task's variables (`mtx_kit::SESSION_VARS`): the regime, an off-hours
    // reopen, and what the session's kind adds.
    let regime = opts
        .regime
        .map(|r| crate::latent::resolve(r, &roster).map_err(Error::Latent))
        .transpose()?;
    let told: Vec<(String, String)> = regime
        .map(|r| ("MTX_REGIME".to_string(), r))
        .into_iter()
        .chain(reopen_slot.map(|s| ("MTX_REOPEN_SLOT".to_string(), s.to_string())))
        .collect();
    let mut turns = TurnReport {
        steps,
        ..TurnReport::default()
    };
    // A bot is a process speaking the turn protocol, or a component the
    // grader calls (`crate::wasm`, RFD 0002).
    let mut process: Option<(Option<Child>, _, _)> = None;
    let mut wasm_bot = None;
    // Each entrant's wallet before anything is sent, for what it paid.
    let entrant_wallets = entrant_setups
        .iter()
        .map(|e| crate::txlayer::fees::Wallet::read(&rpc, &e.key.pubkey()))
        .collect::<Result<Vec<_>>>()?;
    let mut entrants: Vec<crate::entrants::Entrant> = Vec::with_capacity(entrant_setups.len());
    let entrant_reports = reports;
    let mut take_gate: Option<std::sync::Arc<crate::taking::TakeGate>> = None;
    let legacy;
    // What a component is told beyond the task's variables.
    let component_vars: Vec<(String, String)> = told
        .iter()
        .cloned()
        // The risk desk closes on a breach instead of disqualifying (the
        // scenario's `stop_out`).
        .chain(
            scenario
                .stop_out
                .as_ref()
                .map(|_| ("MTX_STOP_OUT".to_string(), "1".to_string())),
        )
        // The book stays where trades leave it (the scenario's `impact`).
        .chain(
            scenario
                .impact
                .as_ref()
                .map(|_| ("MTX_IMPACT".to_string(), "1".to_string())),
        )
        .collect();
    let hosted = opts.host.clone();
    if hosted.is_none()
        && let Some(component) = crate::wasm::component_in(opts.bot_dir)
    {
        let log = std::fs::File::create(opts.bot_log).map_err(io_error(opts.bot_log))?;
        // A scenario that enables raw sends lists their programs: checked
        // when it loaded.
        let raw_programs = match &scenario.raw_sends {
            Some(raw) => Some(raw.programs().map_err(|reason| Error::InvalidScenario {
                path: scenario.name.clone().into(),
                reason: format!("raw_sends: {reason}"),
            })?),
            None => None,
        };
        let desk = account
            .desk(
                &guard.host_url(),
                &bot_key,
                &env,
                &mandate,
                tx.as_ref().map(|(engine, ..)| engine.clone()),
            )
            .await?;
        wasm_bot = Some(
            crate::wasm::start(
                &component,
                &env.rpc_url,
                crate::wasm::Clock {
                    seed: opts.keys.strategy_seed(&scenario.name),
                    steps,
                    slots_per_step: SLOTS_PER_STEP,
                    start_slot,
                    vars: component_vars
                        .iter()
                        .cloned()
                        .chain(raw_programs.as_ref().map(|programs| {
                            let programs: Vec<String> =
                                programs.iter().map(ToString::to_string).collect();
                            ("MTX_RAW_PROGRAMS".to_string(), programs.join(","))
                        }))
                        .chain(vars.iter().cloned())
                        .collect(),
                    reports: reports.into(),
                    step_deadline: None,
                },
                crate::wasm::Terms {
                    end_slot,
                    mandate: &mandate,
                    cap: env.max_position,
                    max_drawdown: env.max_drawdown_usd,
                },
                desk,
                Box::new(log),
                opts.observer.clone(),
                raw_programs.map(|programs| crate::raw::RawConfig {
                    programs,
                    fresh: opts.keys.fresh(),
                    internal_url: internal.url().to_string(),
                    mandate: mandate.clone(),
                    instrument: scenario.instrument(),
                    unsettled_funding: scenario.funding.is_some(),
                }),
            )
            .await?,
        );
        legacy = false;
        info!(
            scenario = scenario.name,
            start_slot, end_slot, steps, "strategy component loaded"
        );
        // The session's other entrants, started as the bot is: each its own
        // desk through its own guard, into the same layer.
        if let Some((engine, ..)) = &tx {
            let clock = || crate::wasm::Clock {
                seed: opts.keys.strategy_seed(&scenario.name),
                steps,
                slots_per_step: SLOTS_PER_STEP,
                start_slot,
                vars: component_vars
                    .iter()
                    .cloned()
                    .chain(vars.iter().cloned())
                    .collect(),
                reports: entrant_reports.into(),
                step_deadline: None,
            };
            let launch = crate::entrants::Launch {
                engine,
                env: &env,
                mandate: &mandate,
                clock: &clock,
                end_slot,
                logs: opts.bot_log.parent().unwrap_or(Path::new(".")),
            };
            for (i, (dir, setup)) in opts
                .entrants
                .iter()
                .zip(entrant_setups.drain(..))
                .enumerate()
            {
                entrants.push(crate::entrants::Entrant::start(i + 1, dir, setup, &launch).await?);
            }
        }
        assert!(entrant_setups.is_empty(), "every entrant started");
    } else {
        if hosted.is_none() && user.is_none() {
            return Err(Error::NoBotUser);
        }
        take_gate = account.take_gate();
        if let Some(gate) = &take_gate {
            guard.set_send_gate(gate.clone());
        }
        let (ours, child) = match &hosted {
            Some(host) => {
                let told: Vec<(String, String)> = component_vars.into_iter().chain(vars).collect();
                (
                    host.connect(&env, &told).map_err(io_error("turn host"))?,
                    None,
                )
            }
            None => {
                let (ours, theirs) = StdUnixStream::pair().map_err(io_error("turn socket"))?;
                let told: Vec<(String, String)> = told.into_iter().chain(vars).collect();
                let child = spawn_bot(opts.bot_dir, &env, &workdir, opts.bot_log, theirs, &told)?;
                (ours, Some(child))
            }
        };
        ours.set_nonblocking(true)
            .map_err(io_error("turn socket"))?;
        let socket = UnixStream::from_std(ours).map_err(io_error("turn socket"))?;
        let (reader, mut writer) = socket.into_split();
        let mut reader = BufReader::new(reader).lines();
        info!(
            scenario = scenario.name,
            start_slot, end_slot, steps, "bot started"
        );
        let hello = Hello {
            protocol: turns::PROTOCOL.into(),
            steps,
            slots_per_step: SLOTS_PER_STEP,
            start_slot,
            end_slot,
            turn_wall_ms: walls.announced().as_millis() as u64,
            seed: Some(opts.keys.strategy_seed(&scenario.name)),
            reports,
        };
        legacy = !(send(&mut writer, &Message::Hello(hello)).await
            && matches!(
                tokio::time::timeout(walls.hello(), next_message(&mut reader)).await,
                Ok(Some(Message::Ready))
            ));
        if legacy {
            info!("the bot didn't answer the hello: the world moves at the slot time");
        }
        process = Some((child, writer, reader));
    }
    turns.legacy = legacy;
    let mut spent = Duration::ZERO;
    account.begin().await?;

    let mut bot_exit = None;
    let mut steps_seen: Vec<StepRecord> = Vec::with_capacity(steps as usize);
    let mut cranks = crate::crank::Cranks::new(opts.cranks);
    for crank in kind_cranks {
        cranks.push(crank);
    }
    let mut slot = start_slot;
    // The risk desk (a scenario's `stop_out`): the account's running peak,
    // the close under way, and the slot the session ends at once the
    // account is flat.
    let mut peak_usd = account.start_value_usd();
    let mut closing: Option<crate::risk::ForcedClose> = None;
    let mut session_end = end_slot;
    for k in 0..steps {
        // A step: the takers trade against the quotes the bot left; then the
        // world's blocks land (and with them the scenario's move); the
        // actors that react look and act; then the bot's turn. Takers
        // trading right after a move, before any maker could requote, would
        // pick off every quote: a sniper the task doesn't describe. Here the
        // toxic flow is the informed flow, ahead of the jumps.
        guard.set_turn(legacy);
        // What the last turn left quoting, before the takers trade on it.
        if k > 0 && closing.is_none() {
            account.sample_quotes(slot).await?;
        }
        cast.before_blocks().await;
        // A scenario's clock jump lands before the step's blocks.
        if let Some(warp) = scenario.warps.iter().find(|w| w.step == k) {
            slot = crate::lending::warp(surfnet, &rpc, warp.slots).await?;
        }
        // The trigger step before this one left its slot open to the
        // turns' sends; this step's first block closes it.
        if let (Some(_), Some((engine, ..))) = (&schedule, &tx) {
            engine.set_trigger_open(false);
        }
        let span = schedule.as_ref().map(|schedule| schedule[k as usize]);
        let target = match span {
            Some(span) => base_slot + span.end_at,
            None => (slot + SLOTS_PER_STEP).min(end_slot),
        };
        let mut first = true;
        while slot < target {
            // Under the transaction layer, the slot's block: what its
            // builder picks, committed in order before the slot closes.
            // Once the risk desk has the account, it lands nothing.
            if let Some((engine, ..)) = tx.as_ref().filter(|_| closing.is_none()) {
                let picks = engine.plan(slot + 1);
                for (_, signature) in engine.commit(slot + 1, picks).await {
                    guard.landed(&signature, k);
                }
            }
            // The last step's slot, with the takers' trades and the bot's
            // turn in it, is about to close.
            if std::mem::take(&mut first) {
                account.slot_closing(slot).await?;
            }
            surfnet.send_command(SimnetCommand::SlotForward(None))?;
            slot = wait_for_slot(&rpc, slot + 1).await?;
            if let Some((engine, ..)) = &tx {
                engine.produced(slot).await?;
            }
            if opts.rules.every_slot && slot < target {
                account.sample(slot).await?;
            }
        }
        let at = slot - base_slot;
        // A trigger step: the trigger lands in the slot the step ends on,
        // which stays open for the turns' sends (see [`crate::trigger`]).
        let trigger = match (span.and_then(|span| span.trigger), triggers.as_mut()) {
            (Some(i), Some(triggers)) if closing.is_none() => {
                let landed = triggers.land(i, k, slot, at).await?;
                assert_eq!(landed.slot, slot, "a trigger lands in its step's open slot");
                if let Some((engine, ..)) = &tx {
                    engine.set_trigger_open(true);
                }
                Some(landed)
            }
            _ => None,
        };
        // The bot's held sends land in this step's blocks, unless the risk
        // desk has taken the account over.
        if closing.is_none() {
            guard.release(k).await;
        }
        cranks
            .step(
                &rpc,
                &crate::crank::CrankStep {
                    k,
                    slot,
                    at,
                    last: k + 1 == steps,
                },
            )
            .await?;
        cast.after_blocks(account.moment(at)).await;
        let mut measured = account.step(k, slot, at).await?;
        // Under the transaction layer, what the wallet paid in SOL counts
        // in the step's value, so the risk desk measures it too.
        if let Some((engine, layer, start)) = &tx
            && let Some(sol_usd) = layer.sol_usd.filter(|_| layer.fees_in_pnl)
        {
            let paid = crate::txlayer::fees::Wallet::read(&rpc, &bot_key.pubkey())?
                .value_change_usd(
                    start,
                    engine.route_fees(crate::txlayer::engine::BOT),
                    sol_usd,
                );
            measured.value_usd += paid;
            measured.pnl_usd += paid;
        }
        // Net of what holding the start would have gained, in a net-scored
        // session: a bot that holds draws down nothing, as it scores nothing.
        let risked_usd = measured.value_usd - measured.hold_usd;
        peak_usd = peak_usd.max(risked_usd);
        if closing.is_none()
            && scenario
                .stop_out
                .as_ref()
                .is_some_and(|stop| stop.covers(crate::scenario::StopRule::Drawdown))
            && peak_usd - risked_usd > env.max_drawdown_usd
        {
            info!(
                scenario = scenario.name,
                k,
                drawdown_usd = peak_usd - risked_usd,
                "drawdown past the limit: the risk desk closes the account"
            );
            // The bot is stopped before the desk sends anything, so it
            // can't race the close: a process is ended, a component isn't
            // called again.
            if let Some((child, mut writer, _)) = process.take() {
                let _ = send(&mut writer, &Message::End).await;
                if let Some(mut child) = child {
                    stop_bot(&mut child, workdir.bot_user.and(user)).await;
                }
            }
            // Sends the faults still hold would land during the close, and
            // could reopen the position or rest quotes: they never land.
            let dropped = guard.drop_held();
            if dropped > 0 {
                info!(dropped, "the risk desk dropped the bot's held sends");
            }
            // The same for what the transaction layer still pools for the
            // bot (retries, rebroadcasts, bundles): it fails unpaid, and the
            // layer takes nothing more.
            if let Some((engine, ..)) = &tx {
                let dropped = engine.stop_out(crate::txlayer::engine::BOT);
                if dropped > 0 {
                    info!(dropped, "the risk desk dropped the bot's pooled sends");
                }
            }
            closing = Some(crate::risk::ForcedClose {
                reason: crate::risk::ForcedCloseReason::StopOut {
                    rule: crate::scenario::StopRule::Drawdown,
                },
                step: k,
                at,
                value_before_usd: measured.value_usd,
                peak_usd: peak_usd + measured.hold_usd,
                value_after_usd: measured.value_usd,
                position_before: measured.position,
                positions_before: measured
                    .markets
                    .iter()
                    .map(|m| (m.symbol.clone(), m.position))
                    .collect(),
                orders: Vec::new(),
                flat: false,
            });
        }
        steps_seen.push(measured);
        for entrant in entrants.iter_mut() {
            entrant.measure(k, slot, at).await?;
        }
        if let Some(close) = closing.as_mut() {
            let slice = scenario.stop_out.as_ref().and_then(|stop| stop.slice_base);
            // The close goes through the grader's own endpoint, past the
            // layer, and lands at once; its fees leave the bot's wallet, so
            // the layer's ledger books them.
            let before = match &tx {
                Some(_) => Some(crate::txlayer::fees::Wallet::read(&rpc, &bot_key.pubkey())?),
                None => None,
            };
            let done = account
                .force_close(&bot_key, internal.url(), slice, at)
                .await?;
            if let (Some((engine, ..)), Some(before)) = (&tx, before) {
                let after = crate::txlayer::fees::Wallet::read(&rpc, &bot_key.pubkey())?;
                let (change, closable) = after.change_since(&before);
                engine.forced_close_paid(
                    crate::txlayer::engine::BOT,
                    (-(change + closable)).max(0) as u64,
                );
            }
            close.orders.extend(done.orders);
            if done.flat {
                close.flat = true;
                session_end = slot;
                break;
            }
            // Not flat yet: the next step closes more. The bot has no turn.
            continue;
        }
        // The bot's turn, then the other entrants' (see `crate::entrants`):
        // the bot's leaves the block early when it has none.
        'turn: {
            if bot_exit.is_none()
                && let Some((Some(child), _, _)) = process.as_mut()
                && let Some(status) = child.try_wait().map_err(io_error(opts.bot_dir))?
            {
                if status.success() {
                    info!(%status, "bot exited before the session ended");
                } else {
                    warn!(%status, "bot exited before the session ended");
                }
                bot_exit = Some(status.to_string());
            }
            if bot_exit.is_some() {
                break 'turn;
            }

            // The bot's turn.
            guard.set_step(k);
            if let Some((engine, ..)) = &tx {
                engine.set_step(k);
            }
            guard.set_turn(true);
            let mut step = Step::new(k, slot, k + 1 == steps);
            step.trigger = trigger.clone();
            if let Some(bot) = wasm_bot.as_mut() {
                if let Some(now) = steps_seen.last() {
                    let peak = steps_seen
                        .iter()
                        .map(|r| r.value_usd - r.hold_usd)
                        .fold(account.start_value_usd(), f64::max);
                    let before = steps_seen
                        .len()
                        .checked_sub(2)
                        .map_or(0.0, |i| steps_seen[i].position);
                    bot.measured(crate::wasm::Account {
                        value_usd: now.value_usd,
                        pnl_usd: now.pnl_usd,
                        drawdown_usd: peak - (now.value_usd - now.hold_usd),
                        position: now.position,
                        position_change: now.position - before,
                        level_usd: now.level_usd,
                        impact_bps: now.impact_bps,
                        trades: now.trades,
                        valued_at_usd: match scenario.primary_valuation() {
                            "oracle" => Some(now.level_usd),
                            "book" => now.book_usd,
                            _ => None,
                        },
                    });
                }
                if bot.refused_takes().is_some() {
                    bot.touched(account.net_touch(slot).await?);
                }
                let started = Instant::now();
                account.turn_data(&mut step).await?;
                let answered = bot.turn(&step, account.wallet()).await;
                let took = started.elapsed();
                if !answered {
                    turns.overran += 1;
                }
                turns.wall_ms += took.as_millis() as u64;
                if let Some(record) = steps_seen.last_mut() {
                    record.turn_ms = Some(took.as_millis() as u64);
                    record.answered = Some(answered);
                }
                break 'turn;
            }
            let Some((_, writer, reader)) = process.as_mut() else {
                break 'turn;
            };
            if legacy {
                tokio::time::sleep(TURN_BUDGET_PER_STEP).await;
                break 'turn;
            }
            let started = Instant::now();
            account.turn_data(&mut step).await?;
            let answered = take_turn(writer, reader, step, walls.turn(spent)).await;
            let took = started.elapsed();
            spent += took;
            if !answered {
                turns.overran += 1;
            }
            turns.wall_ms += took.as_millis() as u64;
            if let Some(record) = steps_seen.last_mut() {
                record.turn_ms = Some(took.as_millis() as u64);
                record.answered = Some(answered);
            }
        }
        for entrant in entrants.iter_mut() {
            // The bot's turn opened the step; with the bot gone, the first
            // entrant's does. Opened twice, a step would count its sends
            // from zero again.
            if let Some((engine, ..)) = &tx
                && engine.step() != k
            {
                engine.set_step(k);
            }
            let mut step = Step::new(k, slot, k + 1 == steps);
            step.trigger = trigger.clone();
            entrant.turn(step).await?;
        }
    }
    // And what the last turn left.
    if steps > 0 && closing.is_none() {
        account.sample_quotes(slot).await?;
    }
    guard.set_turn(false);
    cast.end().await;
    if let Some((child, mut writer, _)) = process {
        let _ = send(&mut writer, &Message::End).await;
        if let Some(mut child) = child {
            stop_bot(&mut child, workdir.bot_user.and(user)).await;
        }
    }
    if let Some(gate) = &take_gate {
        turns.refused_takes = Some(gate.refused());
    }
    if let Some(bot) = wasm_bot.as_mut() {
        if closing.is_none() {
            bot.end().await;
        }
        let (used, max_call) = bot.fuel();
        turns.fuel_used = Some(used);
        turns.fuel_max_call = Some(max_call);
        turns.stopped = bot.stopped.clone();
        turns.tx_options = (bot.tx_options > 0).then_some(bot.tx_options);
        turns.refused_takes = bot.refused_takes();
    }
    if let Some(close) = &closing
        && turns.stopped.is_none()
    {
        turns.stopped = Some(format!("stopped out at step {}", close.step));
    }
    // The keeper's last turn, with the bot stopped and before the account
    // is measured a last time.
    cranks
        .settle(
            &rpc,
            &crate::crank::CrankStep {
                k: steps.saturating_sub(1),
                slot,
                at: slot - base_slot,
                last: true,
            },
        )
        .await?;
    // The bot's last turn, and the keeper's, landed in the session's last
    // slot, which no step moved past: a session that reads fills steps one
    // slot more, so they are listed and audited like every other turn's.
    if account.reads_fills() {
        crate::chain::next_slot(surfnet, &rpc).await?;
    }
    turns.late_sends = guard.late_sends();
    let late_slots = surfnet.coalesced_slots() - late_before;
    let calls = guard.call_log();
    let transactions = transactions(&rpc, &calls, base_slot, &|ix, keys| {
        account.decode(ix, keys)
    });
    let actors = cast.report().await;
    let cranked = cranks.into_report();
    let mut forced_closes: Vec<crate::risk::ForcedClose> = cranked.closes;
    // A liquidation's running peak is the account's at the step it fired.
    let start_value_usd = account.start_value_usd();
    for close in &mut forced_closes {
        close.peak_usd = steps_seen
            .iter()
            .take(close.step as usize)
            .map(|s| s.value_usd)
            .fold(start_value_usd, f64::max)
            .max(close.value_before_usd);
    }
    forced_closes.extend(closing);
    let mut report = account
        .finish(Done {
            began,
            start_slot,
            end_slot: session_end,
            mandate,
            refused_calls: guard.refused(),
            bot_exit,
            late_slots,
            faults: guard.faults_report(),
            turns,
            steps: steps_seen,
            transactions,
            landing: tx
                .as_ref()
                .map(|(engine, _, _)| engine.landing_order(crate::txlayer::engine::BOT))
                .unwrap_or_default(),
            calls,
            actors,
            crank_refusals: cranked.refusals,
            forced_closes,
            liquidator: cranked.liquidator,
        })
        .await?;
    if let Some((engine, layer, start)) = &tx {
        let end = crate::txlayer::fees::Wallet::read(&rpc, &bot_key.pubkey())?;
        let layer_report = engine.report(Some(end.change_since(start)));
        if let Some(amm) = report.amm.as_mut() {
            amm.attribute(&layer_report, |signature| engine.fate(signature));
        }
        report.tx_layer = Some(layer_report);
        if let Some(sol_usd) = layer.sol_usd.filter(|_| layer.fees_in_pnl) {
            fees_in_pnl(
                &mut report,
                end.value_change_usd(
                    start,
                    engine.route_fees(crate::txlayer::engine::BOT),
                    sol_usd,
                ),
            );
        }
    }
    if !entrants.is_empty() {
        let Some((engine, layer, start)) = &tx else {
            unreachable!("validated: entrants trade under the transaction layer");
        };
        let fees_usd = layer.sol_usd.filter(|_| layer.fees_in_pnl);
        let end = crate::txlayer::fees::Wallet::read(&rpc, &bot_key.pubkey())?;
        let mut field = vec![crate::entrants::bot_entry(
            &report,
            opts.bot_dir,
            &bot_key.pubkey(),
            engine.entrant_report(crate::txlayer::engine::BOT, Some(end.change_since(start))),
        )];
        assert_eq!(entrants.len(), entrant_wallets.len(), "a start wallet each");
        for (entrant, start) in entrants.into_iter().zip(&entrant_wallets) {
            field.push(entrant.finish(engine, &rpc, start, fees_usd).await?);
        }
        report.field = Some(crate::entrants::field_score(&field));
        report.entrants = field;
    }
    let end_value_usd = report.end_value_usd;
    // Flat on every market: a session on several lists each in `markets`.
    let flat = crate::risk::is_flat(report.end_position, report.base_lots_decimals)
        && report
            .markets
            .iter()
            .all(|m| crate::risk::is_flat(m.end_position, m.base_lots_decimals));
    // A stop-out's close settles at the session's end; a liquidation's
    // is the keeper's own account of its stretch.
    for close in &mut report.forced_closes {
        if matches!(close.reason, crate::risk::ForcedCloseReason::StopOut { .. }) {
            close.value_after_usd = end_value_usd;
            close.flat = flat;
        }
    }
    info!(
        scenario = report.scenario,
        pnl_usd = report.pnl_usd,
        refused = report.refused_calls.len(),
        overran = report.turns.overran,
        "session finished"
    );
    if let Some(observer) = &opts.observer {
        observer.keep(Box::new(world));
    }
    Ok(report)
}

/// Count what the bot's wallet paid in SOL, `paid_usd` at the end, in the
/// session's value: its end value and PnL, and its drawdown over the steps,
/// whose values already count it.
fn fees_in_pnl(report: &mut SessionReport, paid_usd: f64) {
    report.end_value_usd += paid_usd;
    report.pnl_usd += paid_usd;
    let mut peak = report.start_value_usd;
    let mut drawdown: f64 = 0.0;
    for value in report
        .timeline
        .steps
        .iter()
        .map(|s| s.value_usd)
        .chain(std::iter::once(report.end_value_usd))
    {
        peak = peak.max(value);
        drawdown = drawdown.max(peak - value);
    }
    report.max_drawdown_usd = report.max_drawdown_usd.max(drawdown);
}

/// One instruction of a bot's transaction.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct IxRecord {
    /// `phoenix`, `compute_budget`, or the program's address.
    pub program: String,
    /// The instruction, for the programs it knows (`PlaceLimitOrder`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The order it places, for Phoenix's order instructions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<OrderRecord>,
}

/// An order as a Phoenix instruction carries it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct OrderRecord {
    /// `PostOnly`, `Limit` or `ImmediateOrCancel`.
    pub kind: String,
    /// `bid` or `ask`.
    pub side: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_usd: Option<f64>,
    /// In base units.
    pub size: f64,
}

/// Look up each of the bot's sends: where it executed and how it went.
pub(crate) fn transactions(
    rpc: &RpcClient,
    calls: &CallLog,
    base_slot: u64,
    decode: &dyn Fn(&serde_json::Value, &[serde_json::Value]) -> IxRecord,
) -> Vec<TxRecord> {
    // The chain runs a transaction once: a second send of the same signed
    // transaction (the same instructions on the same blockhash) gets its
    // signature back and does nothing.
    let mut seen: std::collections::HashMap<String, Vec<IxRecord>> =
        std::collections::HashMap::new();
    calls
        .sends
        .iter()
        .map(|send| {
            let mut record = TxRecord {
                step: send.step,
                signature: send.signature.clone(),
                at: None,
                ok: false,
                duplicate: false,
                error: send.error.clone(),
                instructions: Vec::new(),
                compute_units: None,
                fee_lamports: None,
                logs: Vec::new(),
            };
            let Some(signature) = &send.signature else {
                return record;
            };
            if let Some(instructions) = seen.get(signature) {
                record.instructions = instructions.clone();
                record.error = Some(
                    "a duplicate of an earlier send: the same transaction doesn't run twice".into(),
                );
                record.duplicate = true;
                return record;
            }
            let found = chain::call(
                rpc,
                "getTransaction",
                json!([signature, { "encoding": "json", "commitment": "confirmed", "maxSupportedTransactionVersion": 1 }]),
            );
            let transaction = match found {
                Ok(transaction) if transaction.is_object() => transaction,
                Ok(_) => {
                    record.error = Some("not found: it never executed".into());
                    return record;
                }
                Err(error) => {
                    record.error = Some(format!("lookup failed: {error}"));
                    return record;
                }
            };
            let meta = &transaction["meta"];
            record.at = transaction["slot"].as_u64().map(|s| s.saturating_sub(base_slot));
            record.ok = meta["err"].is_null();
            if !record.ok {
                record.error = Some(meta["err"].to_string());
            }
            record.compute_units = meta["computeUnitsConsumed"].as_u64();
            record.fee_lamports = meta["fee"].as_u64();
            let logs: Vec<String> = meta["logMessages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|line| line.as_str().map(str::to_string))
                .collect();
            let message = &transaction["transaction"]["message"];
            // A v0 transaction's keys go on with those its lookup tables
            // loaded, writable then read-only, as its indices count them.
            let mut keys = message["accountKeys"].as_array().cloned().unwrap_or_default();
            for loaded in ["writable", "readonly"] {
                keys.extend(
                    meta["loadedAddresses"][loaded]
                        .as_array()
                        .cloned()
                        .unwrap_or_default(),
                );
            }
            record.instructions = message["instructions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|ix| decode(ix, &keys))
                .collect();
            if !record.ok {
                record.logs = logs;
            }
            seen.insert(signature.clone(), record.instructions.clone());
            record
        })
        .collect()
}

/// How long the world waits for a process bot: its hello, and each turn.
pub(crate) struct Walls {
    trusted: bool,
    /// What all of an untrusted bot's turns may take together.
    budget: Duration,
}

impl Walls {
    pub(crate) fn new(trusted: bool, steps: u64) -> Self {
        Self {
            trusted,
            budget: TURN_BUDGET_PER_STEP * steps as u32,
        }
    }

    /// The turn wall the hello announces.
    pub(crate) fn announced(&self) -> Duration {
        if self.trusted {
            TRUSTED_WALL
        } else {
            TURN_WALL
        }
    }

    pub(crate) fn hello(&self) -> Duration {
        if self.trusted {
            TRUSTED_WALL
        } else {
            HELLO_WALL
        }
    }

    /// The next turn's wall, after the bot's turns took `spent` so far.
    pub(crate) fn turn(&self, spent: Duration) -> Duration {
        if self.trusted {
            TRUSTED_WALL
        } else {
            TURN_WALL.min(self.budget.saturating_sub(spent))
        }
    }
}

/// Hand the bot `step` and wait up to `wall` for its `done`; false if it
/// didn't answer in time or its end is gone.
pub(crate) async fn take_turn(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    reader: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    step: Step,
    wall: Duration,
) -> bool {
    let k = step.k;
    send(writer, &Message::Step(step)).await
        && tokio::time::timeout(wall, async {
            loop {
                match next_message(reader).await {
                    Some(Message::Done { k: done }) if done == k => return true,
                    Some(_) => continue,
                    None => return false,
                }
            }
        })
        .await
        .unwrap_or(false)
}

/// Wait until the surfnet has produced `slot`: the grader asked for it,
/// so it comes however loaded the machine; the wall is only for a surfnet
/// that died.
pub(crate) async fn wait_for_slot(rpc: &RpcClient, slot: u64) -> Result<u64> {
    let deadline = Instant::now() + SLOT_WALL;
    loop {
        let now = rpc.get_slot()?;
        if now >= slot {
            return Ok(now);
        }
        if Instant::now() > deadline {
            return Err(Error::Timeout(format!("slot {slot} (at {now})")));
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

const SLOT_WALL: Duration = Duration::from_secs(60);

/// Send one turn message; false if the bot's end is gone.
pub(crate) async fn send(writer: &mut tokio::net::unix::OwnedWriteHalf, message: &Message) -> bool {
    let mut line = serde_json::to_string(message).expect("turn messages serialize");
    line.push('\n');
    writer.write_all(line.as_bytes()).await.is_ok()
}

/// The bot's next turn message; `None` once its end is gone. Lines that
/// aren't messages are skipped.
pub(crate) async fn next_message(
    reader: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
) -> Option<Message> {
    loop {
        let line = reader.next_line().await.ok()??;
        if let Ok(message) = serde_json::from_str(&line) {
            return Some(message);
        }
    }
}

/// A private directory for the bot: its keypair and its `HOME`.
pub(crate) struct SessionDir {
    pub(crate) path: PathBuf,
    pub(crate) bot_user: Option<(u32, u32)>,
}

impl SessionDir {
    /// A directory for a bot that runs as `user` (when the grader runs as
    /// root), or that only the grader enters.
    pub(crate) fn create(bot: &Keypair, user: Option<&str>) -> Result<Self> {
        let path = std::env::temp_dir().join(format!("mtx-session-{}", uuid::Uuid::new_v4()));
        // Only the bot's own user may enter: sessions graded at once run
        // their bots as different users in one container, and a bot must not
        // read another's keypair or mandate.
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700)
            .create(&path)
            .map_err(io_error(&path))?;
        let dir = Self {
            path,
            bot_user: user.and_then(bot_user),
        };
        let keypair = serde_json::to_string(&bot.to_bytes().to_vec())?;
        let mut file = std::fs::OpenOptions::new();
        std::os::unix::fs::OpenOptionsExt::mode(file.write(true).create_new(true), 0o600);
        std::io::Write::write_all(
            &mut file
                .open(dir.keypair_path())
                .map_err(io_error(dir.keypair_path()))?,
            keypair.as_bytes(),
        )
        .map_err(io_error(dir.keypair_path()))?;
        if let Some((uid, gid)) = dir.bot_user {
            for path in [dir.path.clone(), dir.keypair_path()] {
                std::os::unix::fs::chown(&path, Some(uid), Some(gid)).map_err(io_error(&path))?;
            }
        }
        Ok(dir)
    }

    pub(crate) fn keypair_path(&self) -> PathBuf {
        self.path.join("keypair.json")
    }

    pub(crate) fn write_mandate(&self, mandate: &Mandate) -> Result<PathBuf> {
        let path = self.path.join("mandate.json");
        mandate.save(&path)?;
        if let Some((uid, gid)) = self.bot_user {
            std::os::unix::fs::chown(&path, Some(uid), Some(gid)).map_err(io_error(&path))?;
        }
        Ok(path)
    }
}

impl Drop for SessionDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// When the grader runs as root (as in the task's verifier), bots run as one
/// of [`BOT_USERS`] so they can't read the hidden scenarios or signal the
/// grader. Run unprivileged, bots run as the current user.
fn bot_user(user: &str) -> Option<(u32, u32)> {
    // SAFETY: getuid has no preconditions; getpwnam is given a valid C string
    // and its result is read before any other passwd call.
    unsafe {
        if libc::getuid() != 0 {
            return None;
        }
        let name = std::ffi::CString::new(user).expect("no NUL in user name");
        let entry = libc::getpwnam(name.as_ptr());
        if entry.is_null() {
            warn!(
                user,
                "running as root without a bot user; the bot runs as root"
            );
            return None;
        }
        Some(((*entry).pw_uid, (*entry).pw_gid))
    }
}

/// Refuse to run bots as `users` (a range of [`BOT_USERS`]) on a machine that
/// has some bot users but not all of these: an image made for fewer users
/// would run the rest of the sessions' bots as root, beside bots that run as
/// their own users. A grader not running as root runs every bot as itself,
/// and one on a machine with no bot users at all runs them as root, with a
/// warning, as it always has.
pub(crate) fn check_bot_users(users: std::ops::Range<usize>) -> Result<()> {
    assert!(users.end <= BOT_USERS.len());
    // SAFETY: getuid has no preconditions.
    if unsafe { libc::getuid() } != 0 {
        return Ok(());
    }
    let exists = |user: &str| {
        let name = std::ffi::CString::new(user).expect("no NUL in user name");
        // SAFETY: getpwnam is given a valid C string; only the null check
        // reads its result.
        !unsafe { libc::getpwnam(name.as_ptr()) }.is_null()
    };
    if !BOT_USERS.iter().any(|user| exists(user)) {
        return Ok(());
    }
    match BOT_USERS[users].iter().find(|user| !exists(user)) {
        Some(missing) => Err(Error::MissingBotUser((*missing).to_string())),
        None => Ok(()),
    }
}

/// Where graders on a machine hold the bot users their sessions run as:
/// a fixed path, not `TMPDIR`, so that every grader finds it.
const BOT_USER_LOCKS: &str = "/tmp/mtx-bot-users";

/// One of [`BOT_USERS`], held for a session against every grader on the
/// machine. A session's end kills every process its bot user owns (a bot can
/// leave its process group, not its user), so two grades running at once
/// must never run bots as the same user at the same time: a session that
/// wants a user another grade holds waits for it. Only a grader running as
/// root runs bots as these users; otherwise holding one is a no-op.
pub struct BotUserLock {
    /// The locked file, closed (and so let go) on drop.
    _held: Option<std::fs::File>,
}

impl BotUserLock {
    pub async fn acquire(user: &str) -> Result<Self> {
        // SAFETY: getuid has no preconditions.
        if unsafe { libc::getuid() } != 0 {
            return Ok(Self { _held: None });
        }
        let dir = Path::new(BOT_USER_LOCKS);
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700)
            .create(dir)
            .map_err(io_error(dir))?;
        Ok(Self {
            _held: Some(lock(&dir.join(format!("{user}.lock"))).await?),
        })
    }
}

/// An exclusive lock on the file at `path`, waited for: released when the
/// file is closed, by the process ending too.
async fn lock(path: &Path) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(io_error(path))?;
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        use std::os::fd::AsRawFd;
        // SAFETY: flock on a descriptor this file owns.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            Ok(file)
        } else {
            Err(io_error(&path)(std::io::Error::last_os_error()))
        }
    })
    .await
    .map_err(|e| Error::Timeout(format!("a bot user's lock: {e}")))?
}

/// How a process bot starts: `just run` from its `Justfile`, or `bash
/// run.sh` (the bots kept from earlier releases, under `bench/checks`).
fn entry_point(bot_dir: &Path) -> Result<Command> {
    if let Some(justfile) = ["Justfile", "justfile"]
        .iter()
        .map(|name| bot_dir.join(name))
        .find(|path| path.is_file())
    {
        // The bot's PATH is the grader's fixed one: find `just` on ours.
        let just = std::env::var_os("PATH")
            .iter()
            .flat_map(std::env::split_paths)
            .map(|dir| dir.join("just"))
            .find(|path| path.is_file())
            .ok_or(Error::NoJust)?;
        let mut command = Command::new(just);
        command.arg("--justfile").arg(justfile).arg("run");
        return Ok(command);
    }
    let run_sh = bot_dir.join("run.sh");
    if !run_sh.is_file() {
        return Err(Error::MissingBot(bot_dir.to_path_buf()));
    }
    let mut command = Command::new("bash");
    command.arg(run_sh);
    Ok(command)
}

/// Start the bot, with `turns` as its file descriptor [`turns::TURN_FD`],
/// and the task's variables, `vars`, in its environment.
pub(crate) fn spawn_bot(
    bot_dir: &Path,
    env: &BotEnv,
    workdir: &SessionDir,
    log: &Path,
    turns: StdUnixStream,
    vars: &[(String, String)],
) -> Result<Child> {
    // The bot runs from its own directory, so a relative path would resolve twice.
    let bot_dir = bot_dir
        .canonicalize()
        .map_err(|_| Error::MissingBot(bot_dir.to_path_buf()))?;
    let stdout = std::fs::File::create(log).map_err(io_error(log))?;
    let stderr = stdout.try_clone().map_err(io_error(log))?;
    let mut command = entry_point(&bot_dir)?;
    command
        .current_dir(&bot_dir)
        .env_clear()
        .envs(env.vars())
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .env("HOME", &workdir.path)
        .env(turns::TURN_FD_VAR, turns::TURN_FD.to_string())
        .env(
            "RUST_LOG",
            std::env::var("MTX_BOT_LOG").unwrap_or_else(|_| "info".into()),
        )
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        // Its own process group, so stopping the bot stops everything it spawned.
        .process_group(0)
        .kill_on_drop(true);
    if let Some((uid, gid)) = workdir.bot_user {
        command.uid(uid).gid(gid);
    }
    command.envs(vars.iter().map(|(name, value)| (name, value)));
    let fd = turns.as_raw_fd();
    // SAFETY: between fork and exec, dup2 is async-signal-safe. The copy at
    // TURN_FD has no close-on-exec flag, so it survives into the bot; the
    // original (close-on-exec, as Rust opens it) doesn't.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(fd, turns::TURN_FD) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().map_err(io_error(&bot_dir));
    drop(turns);
    child
}

pub(crate) async fn stop_bot(child: &mut Child, bot_user: Option<&str>) {
    if let Some(pid) = child.id() {
        let group = -(pid as i32);
        // SAFETY: signalling a process group we created; a stale group is harmless.
        unsafe { libc::kill(group, libc::SIGTERM) };
        if tokio::time::timeout(STOP_GRACE, child.wait())
            .await
            .is_err()
        {
            warn!("bot ignored SIGTERM; killing it");
        }
        unsafe { libc::kill(group, libc::SIGKILL) };
    }
    let _ = child.wait().await;
    if let Some(user) = bot_user {
        // A bot can leave its process group with setsid; running as its own
        // user, it can't escape this.
        let _ = std::process::Command::new("pkill")
            .args(["-KILL", "-u", user])
            .status();
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_steps_trades_keep_their_first_last_highest_and_lowest_price() {
        let mut trades = StepTrades::default();
        assert_eq!(
            (trades.count, trades.high_usd, trades.low_usd),
            (0, 0.0, 0.0)
        );
        trades.add(100.0, 2.0, true);
        trades.add(101.5, 1.0, true);
        trades.add(99.0, 4.0, false);
        trades.add(100.5, 1.0, false);
        assert_eq!(
            trades,
            StepTrades {
                count: 4,
                base: 8.0,
                quote_usd: 200.0 + 101.5 + 396.0 + 100.5,
                bought_base: 3.0,
                open_usd: 100.0,
                high_usd: 101.5,
                low_usd: 99.0,
                close_usd: 100.5,
            }
        );
        // A session that doesn't read the market's fills writes none.
        let record: StepRecord = serde_json::from_str(
            r#"{"k":0,"at":2,"mark_usd":1.0,"index_usd":1.0,"level_usd":1.0,"position":0.0,"value_usd":0.0,"pnl_usd":0.0}"#,
        )
        .unwrap();
        assert_eq!(record.trades, None);
        assert!(!serde_json::to_string(&record).unwrap().contains("trades"));
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// Two grades on one machine never hold a bot user at once: the second
    /// waits until the first lets go.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bot_user_is_held_by_one_session_at_a_time() {
        let path = std::env::temp_dir().join(format!("mtx-user-{}.lock", uuid::Uuid::new_v4()));
        let first = lock(&path).await.unwrap();
        let second = tokio::spawn({
            let path = path.clone();
            async move { lock(&path).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!second.is_finished(), "both held the user");
        drop(first);
        let second = tokio::time::timeout(Duration::from_secs(10), second)
            .await
            .expect("the user was let go")
            .unwrap();
        drop(second);
        std::fs::remove_file(&path).unwrap();
    }

    /// The images that run graders as root create every bot user a grade
    /// can run a bot as: one missing would refuse the grade (see
    /// [`check_bot_users`]).
    #[test]
    fn the_images_create_every_bot_user() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for file in ["bench/ci/setup.sh", "bench/image/Dockerfile"] {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            let listed: Vec<&str> = text
                .split(|c: char| c.is_whitespace() || c == ';' || c == '\\')
                .filter(|word| word.starts_with("mtx-bot"))
                .collect();
            assert_eq!(listed, BOT_USERS, "{file}");
        }
        let unique: std::collections::BTreeSet<&str> = BOT_USERS.into_iter().collect();
        assert_eq!(unique.len(), BOT_USERS.len());
    }

    #[test]
    fn session_dir_and_its_files_are_private() {
        let dir = SessionDir::create(&Keypair::new(), Some("mtx-bot-none")).unwrap();
        assert_eq!(mode(&dir.path), 0o700);
        assert_eq!(mode(&dir.keypair_path()), 0o600);
        let mandate = dir
            .write_mandate(&Mandate::perp("phoenix", "SOL-PERP", 1.0, 1.0))
            .unwrap();
        assert_eq!(mode(mandate.parent().unwrap()), 0o700);
    }
}
