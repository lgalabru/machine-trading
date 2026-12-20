//! Controlling a live runtime while it runs (`docs/rfd/0004`, step 4): the
//! commands `mtx live` and a sidecar send to the runtime's Unix socket, and
//! what the runtime answers (`specs/reference/sidecar.md`). One JSON object a line each
//! way: a connection may carry one command or many, each answered before
//! the next is read, in order. [`request`] sends one; a [`Client`] keeps the
//! connection for the next.
//!
//! A refusal says why twice: an [`ErrorCode`] a program branches on, and a
//! sentence a person reads.
//!
//! A command takes effect at the strategy's next step boundary: a step
//! under way finishes first.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use crate::lifecycle::{Hold, StopCause, StrategyState};
use crate::{Mandate, mandate::MarketRef};

/// What a strategy's resting orders become when it is paused.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnPause {
    /// Cancel them, keep the position.
    #[default]
    Cancel,
    /// Leave them resting.
    Keep,
    /// Cancel them and close the position.
    Flatten,
}

/// A strategy to run: its component, its mandate and its key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AddStrategy {
    /// What the strategy is called in every other command.
    pub name: String,
    /// The strategy component (`bot.wasm`).
    pub component: PathBuf,
    pub mandate: Mandate,
    /// The keypair file it trades with: its own account.
    pub keypair: PathBuf,
    /// A file holding Phoenix's `/exchange` response for its market. A
    /// strategy on pools has none.
    #[serde(default, skip_serializing_if = "is_no_path")]
    pub exchange: PathBuf,
    /// Its market, as Phoenix names it (`SOL`). For a strategy on pools,
    /// what it counts in.
    pub symbol: String,
    /// Slots between its steps.
    pub slots_per_step: u64,
    /// Start stepping at once, rather than paused.
    #[serde(default)]
    pub run: bool,
    /// When the enforcer finds the mandate broken, close the position too,
    /// not only cancel the orders: the mandate's owner's choice.
    #[serde(default)]
    pub close_on_breach: bool,
    /// Step, plan and sign, and send nothing: each transaction it would
    /// have sent is written to `<name>.shadow.jsonl` in the runtime's logs.
    #[serde(default)]
    pub shadow: bool,
    /// The pools it trades, for a strategy whose market is pools rather
    /// than a perp: an arbitrage across them. In a shadow run only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pools: Option<Box<PoolsSpec>>,
    /// The family of strategies it is a variant of (`book-maker`), as
    /// whoever adds it names it: what a sidecar groups strategies by. The
    /// runtime only carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// The pending intents that step it at once, outside its schedule
    /// (`docs/rfd/0007`). Off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Box<crate::pending::PendingSpec>>,
}

/// The most bytes of a family's name: a label a page shows.
pub const FAMILY_BYTES_MAX: usize = 64;

fn is_no_path(path: &std::path::Path) -> bool {
    path.as_os_str().is_empty()
}

/// Explicit bounded inventory hosting, separate from atomic round trips.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InventoryProfile {
    /// Optional operator-published context. This is input, never transaction authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening: Option<crate::inventory_cycle::OpeningPosition>,
    pub cycle: crate::inventory_cycle::Policy,
    pub bridge_mint: [u8; 32],
    #[serde(default)]
    pub lookup_tables: Vec<String>,
}

/// The pools a strategy trades, and what it is shown of them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PoolsSpec {
    /// Only this explicit profile permits live pool hosting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roundtrip: Option<Box<crate::roundtrip::Policy>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory: Option<Box<InventoryProfile>>,
    /// The pools, as mandates name them: `orca:amm:<address>`,
    /// `raydium:amm:<address>`.
    pub venues: Vec<MarketRef>,
    /// What a shadow run holds on paper, in the pools' common token (the
    /// strategy's `symbol`): a strategy sizes its routes on what it holds,
    /// and a shadow key holds nothing.
    pub paper_base: f64,
    /// A pool whose price moved this many bps since the strategy's last
    /// step is told to it as the step's trigger, as a session tells a
    /// large swap.
    #[serde(default = "default_trigger_bps")]
    pub trigger_bps: f64,
    /// Fire the trigger early, on a direct Orca Whirlpool or Raydium CLMM
    /// swap through one of the pools seen in the deshred feed before it
    /// has run: the move it would make, quoted on the pool's last observed
    /// state, marked [`Trigger::predicted`](crate::turns::Trigger). Off by
    /// default; needs the plugin's `deshred` feed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub predict_from_deshred: bool,
    /// Send each round trip as a tipped, revert-protected Jito bundle where
    /// a leader takes bundles (`roundtrip` profile only; needs the runtime's
    /// `tpu.jito_bundle_url` and `tpu.priority`). Off by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<crate::roundtrip::BundleDelivery>,
    /// Discover pools pairing the settlement token with long-tail tokens
    /// and send same-slot round trips through them (`roundtrip` profile
    /// only; needs the plugin's `deshred` feed). Off by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactive: Option<Box<crate::reactive::ReactiveSpec>>,
}

/// Ten: past the fee band of a pair's two 4 bp pools, under the 30 bp a
/// 500 SOL swap opened on Raydium's SOL/USDC pool (`ops/research/NOTES.md`).
fn default_trigger_bps() -> f64 {
    10.0
}

/// What `mtx live` asks of the runtime.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// Durable execution evidence, paginated independently of transient events.
    Executions { after_revision: u64, limit: u32 },
    /// Start sampling the runtime's CPU at `frequency_hz` for at most
    /// `seconds_max`: a flame graph and a pprof profile are written when it
    /// stops. Refused by a runtime built without profiling, or while one runs.
    ProfileStart { frequency_hz: u32, seconds_max: u32 },
    /// Stop the running profile and write it.
    ProfileStop,
    /// Prove nonlanding through bounded finalized ancestry before releasing a fee reservation.
    RiskReconcileExpired {
        signature: String,
        end_slot: u64,
        expected_sequence: u64,
    },
    /// Durably hold fee admission. Releasing cannot clear accounting faults.
    RiskHold { held: bool },
    /// Renew only an expired round-trip time window, preserving cumulative limits.
    RiskRenewRun {
        wallet: String,
        expected_sequence: u64,
        duration_ms: u64,
    },
    /// End a wallet's round-trip run, open or not, so its next admission
    /// starts a new run under the limits its strategy brings. Requires held, reconciled state and
    /// the exact sequence.
    RiskEndRun {
        wallet: String,
        expected_sequence: u64,
    },
    /// Shared fee budgets, reservations and holds.
    RiskStatus,
    /// Explicit fee limit migration. Requires held, reconciled state and exact sequence.
    RiskConfigure {
        expected_sequence: u64,
        config: Box<crate::risk::FeeRiskConfig>,
    },
    /// Every strategy and how it is doing.
    Status,
    /// The markets the runtime watches (`control.watch`), as a survey
    /// reads them.
    Markets,
    /// The spec `name` was added with, as the runtime keeps it: what a
    /// declarative apply ([`crate::reconcile`]) compares a committed
    /// definition against.
    Spec { name: String },
    /// Advance installation by at most one bounded acquisition or reconciliation.
    Setup { name: String },
    /// Stop stepping `name`, or every strategy.
    Pause {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        orders: OnPause,
    },
    /// Step `name` again, or every paused strategy.
    Resume {
        #[serde(default)]
        name: Option<String>,
    },
    /// Give `name` a new mandate: it restarts under it (`end`, then
    /// `start`), paused or running as it was.
    Mandate { name: String, mandate: Mandate },
    /// Compile, start and keep a strategy, paused unless it says `run`.
    Add(AddStrategy),
    /// Swap `name`'s component for another (a new build of it): it ends,
    /// and starts again on the new one under the same name, key and
    /// mandate, paused or running as it was. If the new one doesn't start,
    /// the old one starts again and the command is refused.
    Upgrade { name: String, component: PathBuf },
    /// Pause `name`, cancel its orders, `end` it and forget it.
    Remove { name: String },
    /// The kill switch: pause everything and cancel every order.
    Kill,
    /// Swap through the configured external router, as a strategy its
    /// policy allows (`crate::router`), through the same risk admission as
    /// every send. Answers [`Reply::RouterSent`] once sent, not landed.
    RouterSwap(Box<crate::router::RouterSwap>),
}

/// Which command a [`Command`] is, without its arguments: what the event
/// stream reports of a command (`crate::events::Event::Command`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CommandKind {
    Executions,
    ProfileStart,
    ProfileStop,
    RiskReconcileExpired,
    Setup,
    RiskHold,
    RiskStatus,
    RiskConfigure,
    RiskRenewRun,
    RiskEndRun,
    Status,
    Markets,
    Spec,
    Pause,
    Resume,
    Mandate,
    Add,
    Upgrade,
    Remove,
    Kill,
    RouterSwap,
}

impl Command {
    pub fn kind(&self) -> CommandKind {
        match self {
            Command::RiskReconcileExpired { .. } => CommandKind::RiskReconcileExpired,
            Command::Executions { .. } => CommandKind::Executions,
            Command::ProfileStart { .. } => CommandKind::ProfileStart,
            Command::ProfileStop => CommandKind::ProfileStop,
            Command::Setup { .. } => CommandKind::Setup,
            Command::RiskStatus => CommandKind::RiskStatus,
            Command::RiskConfigure { .. } => CommandKind::RiskConfigure,
            Command::RiskRenewRun { .. } => CommandKind::RiskRenewRun,
            Command::RiskEndRun { .. } => CommandKind::RiskEndRun,
            Command::RiskHold { .. } => CommandKind::RiskHold,
            Command::Status => CommandKind::Status,
            Command::Markets => CommandKind::Markets,
            Command::Spec { .. } => CommandKind::Spec,
            Command::Pause { .. } => CommandKind::Pause,
            Command::Resume { .. } => CommandKind::Resume,
            Command::Mandate { .. } => CommandKind::Mandate,
            Command::Add(_) => CommandKind::Add,
            Command::Upgrade { .. } => CommandKind::Upgrade,
            Command::Remove { .. } => CommandKind::Remove,
            Command::Kill => CommandKind::Kill,
            Command::RouterSwap(_) => CommandKind::RouterSwap,
        }
    }
}

impl CommandKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CommandKind::RiskReconcileExpired => "risk_reconcile_expired",
            CommandKind::Executions => "executions",
            CommandKind::ProfileStart => "profile_start",
            CommandKind::ProfileStop => "profile_stop",
            CommandKind::Setup => "setup",
            CommandKind::Status => "status",
            CommandKind::Markets => "markets",
            CommandKind::Spec => "spec",
            CommandKind::Pause => "pause",
            CommandKind::Resume => "resume",
            CommandKind::Mandate => "mandate",
            CommandKind::Add => "add",
            CommandKind::Upgrade => "upgrade",
            CommandKind::Remove => "remove",
            CommandKind::Kill => "kill",
            CommandKind::RiskStatus => "risk_status",
            CommandKind::RiskConfigure => "risk_configure",
            CommandKind::RiskRenewRun => "risk_renew_run",
            CommandKind::RiskEndRun => "risk_end_run",
            CommandKind::RiskHold => "risk_hold",
            CommandKind::RouterSwap => "router_swap",
        }
    }

    /// Whether it can mutate runtime or risk state.
    pub fn changes(self) -> bool {
        !matches!(
            self,
            CommandKind::Status
                | CommandKind::Markets
                | CommandKind::Spec
                | CommandKind::RiskStatus
                | CommandKind::Executions
                | CommandKind::ProfileStart
                | CommandKind::ProfileStop
        )
    }
}

/// Why the runtime refused a command. A new code may be added: a client
/// treats one it doesn't know as [`ErrorCode::Failed`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The line isn't a command this runtime reads.
    NotACommand,
    /// No strategy has that name.
    UnknownStrategy,
    /// A strategy already has that name.
    Exists,
    /// The runtime runs as many strategies as it may.
    TooMany,
    /// The command is malformed: a mandate that doesn't validate, or one
    /// that doesn't allow the strategy's market, or a step of no slots.
    Invalid,
    /// A file it names (component, keypair, exchange) can't be read.
    Unreadable,
    /// The strategy couldn't start: its component didn't load, its
    /// accounts couldn't be read from the node, or its `start` failed.
    StartFailed,
    /// A `resume` left it paused: the enforcer still holds it (a mandate
    /// still broken, a feed still stale), or it is stopped.
    Held,
    /// Its resting orders couldn't all be cancelled.
    OrdersNotCancelled,
    /// The runtime's desired state couldn't be written: the change is in
    /// force, and a restart won't remember it.
    NotPersisted,
    /// The runtime's strategies stopped (the plugin is unloading).
    Stopped,
    /// Any other failure; the message says what.
    #[serde(other)]
    Failed,
}

/// A refusal: what a program branches on, and what a person reads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControlError {
    pub code: ErrorCode,
    pub error: String,
}

impl ControlError {
    pub fn new(code: ErrorCode, error: impl Into<String>) -> Self {
        Self {
            code,
            error: error.into(),
        }
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({:?})", self.error, self.code)
    }
}

impl std::error::Error for ControlError {}

/// A failure the runtime has no closer code for.
impl From<String> for ControlError {
    fn from(error: String) -> Self {
        Self::new(ErrorCode::Failed, error)
    }
}

/// One strategy, as `mtx live status` shows it.
/// Which reader handed a reactive trigger to the desk, for its timings.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::EnumIter, strum::EnumCount,
)]
#[serde(rename_all = "snake_case")]
pub enum TriggerSource {
    /// A shred reader beside the validator (`mtx-shredtap`): every stage
    /// from the kernel's arrival of the shred that made it readable.
    ShredReader,
    /// The validator's deshred notification: stages from the desk's ring.
    Validator,
    /// A pool the replayed bank wrote, found by the scan: stages from the
    /// desk's ring.
    Replay,
}

/// One stage of a reactive trigger's path to its send, in the order it
/// runs; [`TriggerStage::Total`] is the whole path a source times.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::EnumIter, strum::EnumCount,
)]
#[serde(rename_all = "snake_case")]
pub enum TriggerStage {
    /// The kernel took in the shred to the reader receiving it.
    KernelToReader,
    /// The reader found, checked and resolved the transaction, and sent it.
    Reader,
    /// The reader's send to the runtime receiving it.
    Socket,
    /// The runtime decoding it.
    Decode,
    /// Decoded to in the desk's ring.
    ToRing,
    /// In the ring to the desk taking it.
    Wake,
    /// The pools' states and the wallet read.
    Read,
    /// The prediction and the route search.
    Search,
    /// The transaction built.
    Build,
    /// Built to the trigger's signature check known: nothing for a trigger
    /// checked before it reached the ring, the wait for its verdict for a
    /// shred reader's candidate.
    Verdict,
    /// The transaction signed.
    Sign,
    /// Signed to handed to its transport: admission and the first attempt.
    Send,
    /// The first stamp the source has to the send.
    Total,
}

/// One stage's timing for one source, over the desk's recent triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageTiming {
    pub source: TriggerSource,
    pub stage: TriggerStage,
    /// The triggers it is taken over: the most recent, at most a bound.
    pub count: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
}

/// One account a reactive desk's read of a trigger needed, by what it is
/// to the decision.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::EnumIter,
    strum::EnumCount,
)]
#[serde(rename_all = "snake_case")]
pub enum AccountRole {
    Pool,
    /// A pool's program or fee configuration.
    Config,
    /// A concentrated pool's tick or bin bitmap extension.
    Extension,
    Mint,
    Vault,
    Oracle,
    TickArray,
    BinArray,
    Clock,
    /// The wallet's settlement-token account: what a cycle may spend.
    SettlementBalance,
    /// The wallet's account for the traded token.
    TokenAccount,
}

/// Why a reactive desk's read of a trigger couldn't be answered from the
/// cache at once, and read through to the node instead.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::EnumIter,
    strum::EnumCount,
)]
#[serde(rename_all = "snake_case")]
pub enum ReadMiss {
    /// The feed dropped an event or fell behind, so the cache isn't served.
    FeedBehind,
    /// The processed slot moved between two rounds of one assembly.
    SlotMoved,
    /// The decision's accounts are more than one assembly looks up.
    KeysOverLimit,
    /// A pool assembles only from the node (Meteora DAMM v2), or its
    /// accounts didn't decode.
    Unassemblable,
    /// The account isn't watched: the cache doesn't keep it current.
    Unwatched,
    /// Watched, but nothing was written or read of it yet: a pool or an
    /// account it needs that isn't warm.
    NotHeld,
    /// Its latest write is in a slot still replaying, past the processed
    /// state the cache serves.
    WrittenPastProcessed,
}

/// How often one reason, for one kind of account where it names one, sent
/// a desk's read to the node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFallback {
    pub reason: ReadMiss,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<AccountRole>,
    pub count: u64,
}

/// A reactive desk's last minute of triggers the per-slot bound turned
/// away: over its cap, or from a slot it had already passed, by source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateCounts {
    pub over_budget: u64,
    pub passed_shred_reader: u64,
    pub passed_validator: u64,
    pub passed_replay: u64,
    /// Passed, from the slot just before the newest in the same leader's
    /// window.
    pub passed_previous: u64,
    /// Of those, decided to measure them, never acted on; and of those,
    /// how many had a cycle that paid.
    pub previous_probed: u64,
    pub previous_with_edge: u64,
}

/// A reactive desk's reads since it started: those the cache answered at
/// once, and why the others weren't, the pools' and the wallet's apart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotReads {
    /// Decisions whose pools all came from the cache.
    pub hot: u64,
    /// Decisions whose pools were read through, by the first miss found.
    pub fallbacks: Vec<ReadFallback>,
    /// Decisions whose wallet accounts came from the cache.
    pub wallet_hot: u64,
    /// Wallet accounts read through, by reason and account.
    pub wallet_fallbacks: Vec<ReadFallback>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StrategyStatus {
    /// Installation readiness inside the deployed lifecycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<crate::setup::Status>,
    /// Each stage of its reactive triggers' path to a send, by source:
    /// empty for a strategy with no reactive desk, or none yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trigger_timing: Vec<StageTiming>,
    /// How its reactive desk's reads were answered: `None` for a strategy
    /// with no reactive desk, or none yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot_reads: Option<HotReads>,
    /// Its reactive desk's last minute of triggers the per-slot bound
    /// turned away: `None` before a minute passed or with no desk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidates: Option<CandidateCounts>,
    pub name: String,
    #[serde(flatten)]
    pub state: StrategyState,
    pub symbol: String,
    /// Its account's key, base58.
    pub authority: String,
    /// The mandate's position cap and drawdown limit on its market.
    pub cap: f64,
    pub max_drawdown: f64,
    /// Steps taken, and steps skipped because the previous one was still
    /// running when its slot came.
    pub steps: u64,
    pub skipped: u64,
    /// Whether it sends nothing, only writes down what it would send.
    pub shadow: bool,
    /// How long its last step took, from its slot reaching the runtime to
    /// its sheet signed and sent, in milliseconds.
    pub last_step_ms: Option<u64>,
    /// Its orders so far: landed (in a shadow run, written down), and
    /// failed or not sent, with the latest reason.
    #[serde(default)]
    pub sends_landed: u64,
    #[serde(default)]
    pub sends_failed: u64,
    #[serde(default)]
    pub last_send_error: Option<String>,
    /// The slot of its last step, and what it read there.
    pub last_slot: Option<u64>,
    /// Marks from its desk, in USD: they value the whole wallet, so funding
    /// and the settlement asset's price move them. Kept for compatibility;
    /// `results` is what a strategy with a settlement asset made.
    pub position: Option<f64>,
    pub pnl: Option<f64>,
    pub drawdown: Option<f64>,
    /// What it made in its settlement asset, from its exact execution
    /// flows: capital, trading, failure costs, net and leftover
    /// ([`crate::results`]). Absent without a settlement asset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results: Option<crate::results::Results>,
    /// When its state last changed, by the runtime's clock, in
    /// milliseconds since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
    /// The family it was added as a variant of, if it was named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// Its component's SHA-256, in hex: two strategies with the same one
    /// run the same code, whatever they are called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
}

/// The feed the runtime reads the chain from, as `mtx live status` shows
/// it: a strategy only steps while the feed keeps up.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeedStatus {
    /// The newest slot the runtime has applied.
    pub slot: u64,
    /// The slots it is behind what the chain told of.
    pub behind: u64,
    /// The events it had no room for: above 0, every strategy is paused.
    pub dropped: u64,
}

/// The CPU profiler's state ([`Command::ProfileStart`]).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileStatus {
    /// Whether a profile is being sampled.
    pub running: bool,
    /// Its sampling rate, while one runs.
    pub frequency_hz: Option<u32>,
    /// When it stops by itself, in Unix milliseconds, while one runs.
    pub ends_ms: Option<u64>,
    /// The files the last stop wrote: a flame graph and a pprof profile.
    pub written: Vec<String>,
}

/// What the runtime answers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Executions {
        page: crate::execution::Page,
    },
    /// The CPU profiler's state, and the files a stop wrote.
    Profile {
        profile: ProfileStatus,
    },
    Risk {
        risk: crate::risk::FeeRiskStatus,
    },
    /// Done: the feed, and every strategy as it stands after the command.
    Ok {
        feed: FeedStatus,
        strategies: Vec<StrategyStatus>,
    },
    /// A router swap sent: its signature and the route's bounds.
    RouterSent {
        sent: crate::router::RouterSent,
    },
    /// The watched markets, for `markets`.
    Markets {
        markets: Vec<crate::market::MarketInfo>,
    },
    /// A strategy's spec, for `spec`: as added, with `run` saying whether
    /// the operator holds it, and the SHA-256 of the component it runs.
    Spec {
        strategy: Box<AddStrategy>,
        component_sha256: String,
    },
    /// Refused or incomplete. A hold may already be in force when an exit
    /// fails. With [`ErrorCode::NotPersisted`], a change may be in memory but
    /// not durable. Read status after an error rather than assuming no change.
    Error {
        #[serde(flatten)]
        error: ControlError,
    },
}

/// The most bytes of a command or a reply: a mandate inline and a few
/// hundred strategies' status.
pub const MESSAGE_BYTES_MAX: usize = 1 << 20;

/// Send `command` to the runtime listening at `socket`, and read its reply,
/// on a connection of its own.
#[cfg(unix)]
pub fn request(socket: &std::path::Path, command: &Command) -> std::io::Result<Reply> {
    Client::connect(socket)?.send(command)
}

/// A connection to the runtime's control socket, kept for command after
/// command: a sidecar pays for the connection once. Commands are answered
/// in order; a failed send leaves the connection unusable, and the caller
/// connects again.
#[cfg(unix)]
pub struct Client {
    writer: std::os::unix::net::UnixStream,
    reader: std::io::BufReader<std::os::unix::net::UnixStream>,
}

#[cfg(unix)]
impl Client {
    pub fn connect(socket: &std::path::Path) -> std::io::Result<Self> {
        let writer = std::os::unix::net::UnixStream::connect(socket)?;
        let reader = std::io::BufReader::new(writer.try_clone()?);
        Ok(Self { writer, reader })
    }

    /// Wait at most `timeout` for each reply (`None`: as long as it takes).
    pub fn set_timeout(&self, timeout: Option<std::time::Duration>) -> std::io::Result<()> {
        self.writer.set_read_timeout(timeout)?;
        self.writer.set_write_timeout(timeout)
    }

    /// Send `command` and read its reply.
    pub fn send(&mut self, command: &Command) -> std::io::Result<Reply> {
        use std::io::{BufRead, Read, Write};
        let mut line = serde_json::to_string(command).map_err(std::io::Error::other)?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        let mut reply = String::new();
        let read = (&mut self.reader)
            .take(MESSAGE_BYTES_MAX as u64)
            .read_line(&mut reply)?;
        if read == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        if !reply.ends_with('\n') {
            return Err(std::io::Error::other(format!(
                "a reply past {MESSAGE_BYTES_MAX} bytes"
            )));
        }
        serde_json::from_str(&reply).map_err(std::io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_commands_round_trip_without_implicit_resume() {
        assert!(!Command::RiskStatus.kind().changes());
        assert!(Command::RiskHold { held: true }.kind().changes());
        for command in [
            Command::RiskStatus,
            Command::RiskHold { held: true },
            Command::RiskHold { held: false },
        ] {
            let encoded = serde_json::to_string(&command).unwrap();
            assert_eq!(serde_json::from_str::<Command>(&encoded).unwrap(), command);
        }
        assert!(serde_json::from_str::<Command>(r#"{"command":"risk_hold"}"#).is_err());
    }

    #[test]
    fn an_add_on_pools_names_them_and_a_perp_s_add_reads_as_ever() {
        let add: Command = serde_json::from_str(
            r#"{"command":"add","name":"arb","component":"/b.wasm","mandate":{"version":"v0.3.0","universe":[],"limits":{}},
                "keypair":"/k.json","symbol":"SOL","slots_per_step":2,"shadow":true,
                "pools":{"venues":["orca:amm:Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE","raydium:amm:3ucNos4NbumPLZNWztqGHNFFgkHeRMBQAVemeeomsUxv"],"paper_base":100.0}}"#,
        )
        .unwrap();
        let Command::Add(spec) = &add else {
            panic!("an add");
        };
        let pools = spec.pools.as_ref().expect("its pools");
        assert_eq!(pools.venues.len(), 2);
        assert_eq!((pools.paper_base, pools.trigger_bps), (100.0, 10.0));
        assert!(spec.exchange.as_os_str().is_empty());
        // Written back, it names no exchange; a perp's add names no pools.
        let text = serde_json::to_string(&add).unwrap();
        assert!(!text.contains("exchange") && text.contains(r#""paper_base":100.0"#));
        let perp: Command = serde_json::from_str(
            r#"{"command":"add","name":"mm","component":"/b.wasm","mandate":{"version":"v0.3.0","universe":[],"limits":{}},
                "keypair":"/k.json","exchange":"/e.json","symbol":"SOL","slots_per_step":2}"#,
        )
        .unwrap();
        let text = serde_json::to_string(&perp).unwrap();
        assert!(text.contains(r#""exchange":"/e.json""#) && !text.contains("pools"));
        // A field it doesn't know is still refused.
        assert!(serde_json::from_str::<Command>(
            r#"{"command":"add","name":"mm","component":"/b.wasm","mandate":{"version":"v0.3.0","universe":[],"limits":{}},
                "keypair":"/k.json","symbol":"SOL","slots_per_step":2,"pools":{"venues":[],"paper_base":1.0,"size":3}}"#
        )
        .is_err());
    }

    #[test]
    fn commands_read_as_mtx_live_writes_them() {
        let pause: Command =
            serde_json::from_str(r#"{"command":"pause","name":"a","orders":"flatten"}"#).unwrap();
        assert_eq!(
            pause,
            Command::Pause {
                name: Some("a".into()),
                orders: OnPause::Flatten
            }
        );
        let all: Command = serde_json::from_str(r#"{"command":"pause"}"#).unwrap();
        assert_eq!(
            all,
            Command::Pause {
                name: None,
                orders: OnPause::Cancel
            }
        );
        assert!(serde_json::from_str::<Command>(r#"{"command":"pause","nmae":"a"}"#).is_err());
        let reply = Reply::Error {
            error: ControlError::new(ErrorCode::UnknownStrategy, "no strategy b"),
        };
        let text = serde_json::to_string(&reply).unwrap();
        assert_eq!(
            text,
            r#"{"reply":"error","code":"unknown_strategy","error":"no strategy b"}"#
        );
        assert_eq!(serde_json::from_str::<Reply>(&text).unwrap(), reply);
    }

    /// A code a newer runtime adds reads as `failed` here: a client never
    /// fails on a refusal it can't name.
    #[test]
    fn an_unknown_error_code_reads_as_failed() {
        let reply: Reply =
            serde_json::from_str(r#"{"reply":"error","code":"out_of_coffee","error":"no"}"#)
                .unwrap();
        assert_eq!(
            reply,
            Reply::Error {
                error: ControlError::new(ErrorCode::Failed, "no")
            }
        );
    }
}
