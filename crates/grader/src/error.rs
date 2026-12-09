use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("session checkpoint: {0}")]
    Checkpoint(String),
    #[error("session worker: {0}")]
    SessionWorker(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Kit(#[from] mtx_kit::Error),
    #[error(transparent)]
    Core(#[from] mtx_core::Error),
    #[error("surfnet: {0}")]
    Surfnet(#[from] surfpool_sdk::SurfnetError),
    #[error("rpc: {0}")]
    Rpc(#[from] Box<solana_rpc_client_api::client_error::Error>),
    #[error("phoenix api: {0}")]
    PhoenixApi(#[from] phoenix_rise::api::PhoenixHttpError),
    #[error("phoenix instruction: {0}")]
    Ix(#[from] phoenix_rise::ix::PhoenixIxError),
    #[error("phoenix tx builder: {0}")]
    TxBuilder(#[from] phoenix_rise::core::PhoenixTxBuilderError),
    #[error("hawkeye: {0}")]
    Hawkeye(#[from] phoenix_rise::core::PhoenixHawkeyeClientError),
    #[error("wasm strategy {0}")]
    Wasm(String),
    #[error("meter: {0}")]
    Meter(#[from] mtx_core::MeterError),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid pubkey in exchange metadata: {0}")]
    InvalidExchangeKey(String),
    #[error("unknown market {0}")]
    UnknownMarket(String),
    /// The snapshot has the market's address but not its makers and oracles:
    /// a scenario's moves wouldn't reach it.
    #[error(
        "snapshot {snapshot} can't move {symbol}: its warm-up traded {held} only. Play the scenario on a snapshot whose recipe warms {symbol} up"
    )]
    NotWarmed {
        snapshot: String,
        symbol: String,
        held: String,
    },
    /// A prediction scenario that couldn't run, or whose evidence fails.
    #[error("prediction: {0}")]
    Prediction(String),
    #[error("transaction {label} failed: {reason}")]
    Transaction { label: String, reason: String },
    /// A market read some other way than through Hawkeye's views.
    #[error("market read: {0}")]
    MarketRead(String),
    #[error("spline collection {account}: {reason}")]
    Splines { account: String, reason: String },
    #[error("stop-out: {0}")]
    StopOut(String),
    #[error("timed out waiting for {0}")]
    Timeout(String),
    /// The transaction layer couldn't start or read the chain.
    #[error("transaction layer: {0}")]
    TxLayer(String),
    /// A session failed before its bot started.
    #[error(transparent)]
    Setup(Box<Error>),
    /// A perp scenario's starting position didn't take: Phoenix refused it,
    /// or the bot doesn't hold it, or holding it is past what the
    /// collateral margins. The scenario's, not the machine's: not retried.
    #[error("the starting position: {0}")]
    StartPosition(String),
    /// The latent state a hidden set told the informed bot couldn't be
    /// filled in for the session (see [`crate::latent`]). The grade's, not
    /// the machine's.
    #[error("the informed bot's latent state: {0}")]
    Latent(String),
    /// A session variable the scenario can't be written as: a value that
    /// isn't a finite number. The scenario's, not the machine's.
    #[error("session variable {0}")]
    SessionVar(#[from] mtx_kit::SessionVarError),
    /// A session's setup produced more slots than its scenario leaves it: a
    /// setup that changed, not a slow machine (setup runs on no clock).
    #[error("{scenario}'s setup took {used} slots, past the {budget} its scenario leaves it")]
    SetupSlots {
        scenario: String,
        used: u64,
        budget: u64,
    },
    /// Two runs of the same grade disagreed (see [`crate::replay`]).
    #[error("the grade didn't replay: {0}")]
    Replay(String),
    /// Saved anchor sessions that can't be saved, or can't stand in for this
    /// grade's own (see [`crate::saved_anchors`]).
    #[error("saved anchors: {0}")]
    SavedAnchors(String),
    /// A grader running as root was asked to run a bot as a bot user the
    /// machine doesn't have: the bot would run as root.
    #[error(
        "bot user {0} doesn't exist: a grader running as root runs each session's bot as its own user (bench/ci/setup.sh creates them)"
    )]
    MissingBotUser(String),
    /// Scoring couldn't score a grade's sessions (see [`crate::scoring`]).
    #[error("scoring: {0}")]
    Scoring(String),
    #[error("invalid scenario {}: {reason}", path.display())]
    InvalidScenario { path: PathBuf, reason: String },
    #[error("invalid market calibration {}: {reason}", path.display())]
    InvalidCalibration { path: PathBuf, reason: String },
    #[error("oracle {name}: {reason}")]
    Oracle { name: String, reason: String },
    #[error("no bot at {}: a bot is a directory with a bot.wasm, or a Justfile whose `run` starts it", .0.display())]
    MissingBot(PathBuf),
    #[error("no bot.wasm in {}: this grade takes strategy components only, built into bot.wasm (`just build`)", .0.display())]
    NotAComponent(PathBuf),
    #[error("the bot has a Justfile, and `just` isn't on the grader's PATH")]
    NoJust,
    #[error(
        "--jobs must be between 1 and {1} (a process bot's sessions take one bot user each); got {0}"
    )]
    Jobs(usize, usize),
    #[error("a process bot's session needs one of the bot users to run as")]
    NoBotUser,
    #[error(
        "bot users {first} to {} don't exist: there are {users}; lower --first-bot-user or --jobs",
        first + jobs - 1
    )]
    BotUsers {
        first: usize,
        jobs: usize,
        users: usize,
    },
    #[error(
        "the machine was too loaded to run these sessions on time, so they can't be scored: {0}; rerun on an idle machine"
    )]
    Degraded(String),
    /// An anchor (the reference or the informed bot) crashed, breached or
    /// overran turns: the bot can't be scored against it. Not the machine's
    /// load: sessions run on no clock.
    #[error(
        "{0}: the anchor didn't run cleanly, so the bot can't be scored against it; its session logs say why"
    )]
    AnchorBroken(String),
    #[error(
        "{0} is not calibrated: run `mtx calibrate`, and keep the set's total reference PnL positive"
    )]
    Uncalibrated(String),
}

impl From<solana_rpc_client_api::client_error::Error> for Error {
    fn from(error: solana_rpc_client_api::client_error::Error) -> Self {
        Self::Rpc(Box::new(error))
    }
}

/// The runtime's errors are the grader's own, variant for variant: a seat's
/// failure reads and matches as it did when the seats were the grader's.
impl From<mtx_runtime::Error> for Error {
    fn from(error: mtx_runtime::Error) -> Self {
        use mtx_runtime::Error as Runtime;
        match error {
            Runtime::Kit(e) => Self::Kit(e),
            Runtime::Core(e) => Self::Core(e),
            Runtime::Rpc(e) => Self::Rpc(e),
            Runtime::Ix(e) => Self::Ix(e),
            Runtime::TxBuilder(e) => Self::TxBuilder(e),
            Runtime::Hawkeye(e) => Self::Hawkeye(e),
            Runtime::Meter(e) => Self::Meter(e),
            Runtime::Wasm(e) => Self::Wasm(e),
            Runtime::InvalidExchangeKey(e) => Self::InvalidExchangeKey(e),
            Runtime::UnknownMarket(e) => Self::UnknownMarket(e),
            Runtime::Transaction { label, reason } => Self::Transaction { label, reason },
            Runtime::Live(reason) => Self::MarketRead(reason),
        }
    }
}

pub(crate) fn io_error(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> Error {
    let path = path.into();
    move |source| Error::Io { path, source }
}
