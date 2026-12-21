//! The strategies a live runtime runs on its own (`docs/rfd/0004`, step 4):
//! each stepped on the chain's slots, controlled while it runs through a
//! Unix socket (`mtx live`, [`mtx_core::control`]), and kept on disk so a
//! restart brings the same set back.
//!
//! - **Steps.** A running strategy steps every `slots_per_step` slots, on
//!   the slot the feed reports. If its previous step is still under way
//!   when the next is due, that step is skipped and counted, never queued.
//! - **Control.** A command reaches a strategy at its step boundary: one
//!   that needs the strategy waits for its step to end.
//! - **The desired state** (each strategy's spec, its component's hash, and
//!   whether it runs) is rewritten on every change. At start the runtime
//!   restarts each strategy, and one whose component changed since is kept
//!   stopped.
//! - **The enforcer** pauses a strategy and cancels its orders when its
//!   drawdown passes the mandate's limit, and pauses every strategy when
//!   the feed has dropped events: nothing read from a lossy feed is traded
//!   on.

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::OpenOptionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use mtx_core::{
    Mandate,
    control::{
        AddStrategy, Command, CommandKind, ControlError, ErrorCode, FeedStatus, MESSAGE_BYTES_MAX,
        OnPause, Reply, StrategyState, StrategyStatus,
    },
    events::{Event, PauseReason, Side as EventSide, SlotArrival, StepTimings},
    feed::Address,
    lifecycle::{Cures, Hold, Lifecycle, StopCause},
    mandate::{MarketRef, Observed},
};
use mtx_kit::chain::RpcChainClient;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use tokio::sync::{mpsc, oneshot, watch};

use super::{
    bot::{self, BotSpec},
    feed::{AccountCache, FeedProgress, ShredTip, SlotClock, Watch},
    perp::PerpReader,
};
use crate::desk::{Clock, TurnTimings, WasmBot};

/// Where the runtime takes commands and keeps its strategies: the
/// `control` member of its configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlConfig {
    /// The Unix socket `mtx live` talks to. A file already there is
    /// removed first.
    pub socket: PathBuf,
    /// The desired state, rewritten on every change and read at start.
    pub state: PathBuf,
    /// Mandatory shared fee admission for live sends. Shadow runs need none.
    #[serde(default)]
    pub risk: Option<super::risk::Config>,
    /// The node strategies send through and read what the cache doesn't
    /// hold from, and new strategies' accounts are backfilled from.
    pub rpc_url: String,
    /// A directory for each strategy's prints, `<name>.log`.
    pub logs: PathBuf,
    /// How long one of a strategy's calls may run: past it the call is
    /// interrupted and the strategy stops. Under a slot by default.
    #[serde(default = "default_step_deadline_ms")]
    pub step_deadline_ms: u64,
    /// Send over the leaders' TPU rather than the node's RPC.
    #[serde(default)]
    pub tpu: Option<super::tpu::TpuConfig>,
    /// The strategies' worker threads: steps run on them, at once across
    /// strategies.
    #[serde(default = "default_workers")]
    pub workers: usize,
    /// Cores to pin the strategies' threads to, away from the validator's
    /// busiest: a step that never waits on a busy core. Unpinned without.
    #[serde(default)]
    pub cores: Option<Vec<usize>>,
    /// Cores to run reactive desks on, each on a thread of its own pinned
    /// to one, round the list: a trigger never waits behind the strategies'
    /// steps. On the strategies' runtime without.
    #[serde(default)]
    pub desk_cores: Option<Vec<usize>>,
    /// The Unix socket a sidecar reads the runtime's events on
    /// ([`super::events`], `specs/reference/sidecar.md`). A file already there is
    /// removed first.
    #[serde(default)]
    pub events: Option<PathBuf>,
    /// Exchanges' public prices, read as venues by every strategy
    /// (`live::reference`): none by default.
    #[serde(default)]
    pub references: Vec<super::reference::ReferenceConfig>,
    /// Markets watched without trading them, each told as a `quote` and
    /// its trades (`live::watching`): none by default.
    #[serde(default)]
    pub watch: Option<super::watching::WatchConfig>,
    /// Pools watched without trading them, each told as a `pool` when a
    /// write changes it (`live::pools`): none by default.
    #[serde(default)]
    pub pools: Option<super::pools::PoolsConfig>,
    /// Whether the node has an account index, so that a strategy's own
    /// reads may list accounts by owner (`live::bot::SCANS`). Without one
    /// each such read makes the node read every account: refused.
    #[serde(default)]
    pub rpc_scans: bool,
    /// Optional endpoint for declared balance accounts. Defaults to the main RPC.
    /// Batched address reads require no account index or owner-wide scans.
    #[serde(default)]
    pub inventory_rpc_url: Option<String>,
    /// Dedicated balance worker intervals, including idle portfolio refreshes.
    #[serde(default)]
    pub balance_polling: mtx_kit::chain::inventory::service::Config,
    /// Optional transaction-history reader, separate from the low-latency send node.
    #[serde(default)]
    pub receipt_rpc_url: Option<String>,
    /// Lending obligations watched without touching them, each told as an
    /// `obligation` and its reserves' prices as `reserve`
    /// (`live::lending`): none by default.
    #[serde(default)]
    pub lending: Option<super::lending::LendingConfig>,
    /// Swaps an external router builds, for the strategies its policy
    /// names (`mtx_core::router`, `live::router`): none by default.
    #[serde(default)]
    pub router: Option<mtx_core::router::RouterConfig>,
}

/// Four: a step is a fraction of a millisecond of one core, and four let
/// a handful of strategies step at once with room for their sends.
fn default_workers() -> usize {
    4
}

/// The most worker threads: a runtime beside a validator takes a few
/// cores, not the machine.
const WORKERS_MAX: usize = 16;

fn default_step_deadline_ms() -> u64 {
    DEFAULT_STEP_DEADLINE_MS
}

/// A step's deadline unless the configuration says otherwise: most of a
/// mainnet slot (about 210 ms, measured December 2026), leaving the rest to
/// plan, sign and send. Past a slot, the next step would be skipped.
const DEFAULT_STEP_DEADLINE_MS: u64 = 150;

/// The most strategies one runtime runs.
pub const STRATEGIES_MAX: usize = 32;

/// The most commands waiting for the runtime: `mtx live` sends one a
/// connection, and a person types them.
const COMMANDS_WAITING_MAX: usize = 16;

/// Control connections at once: a sidecar's, its UI's, and people's.
const CONTROL_CONNECTIONS_MAX: usize = 16;

/// How often the feed's metrics are recorded, in slots: every few seconds,
/// a Grafana panel's resolution.
const FEED_METRICS_EVERY_SLOTS: u64 = 10;

/// How often held strategies wait to ask whether the node has caught up,
/// in slots: a few seconds, so a starting node isn't asked every slot.
const HEALTH_EVERY_SLOTS: u64 = 10;
/// How long a restored strategy waits for fresh wallet inventory to show its
/// setup still holds, before it stays held for an operator: about five
/// minutes of slots, many finalized inventory refreshes.
const RESTORE_SETUP_SLOTS_MAX: u64 = 750;

/// How long the node may take to say whether it has caught up.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a step waits for the feed to apply what the chain wrote
/// before its slot: past it, the strategy steps on what the cache holds.
const SETTLE_WITHIN: Duration = Duration::from_secs(1);

/// How many slots the runtime may lag what the chain told of before every
/// strategy is paused: a little more than a step, so a busy slot doesn't
/// stop anything, and well under a second of a market moving on.
const FEED_SLOTS_BEHIND_MAX: u64 = 4;

/// How far past the touch a flattening market order may fill.
const FLATTEN_SLIPPAGE: f64 = 0.05;

/// How long the backfill of a new strategy's accounts may take.
const BACKFILL_TIMEOUT: Duration = Duration::from_secs(30);

/// Steps in a session whose mandate has no term: about 27 years of 400 ms
/// slots, which no strategy reaches, and which keeps its fuel arithmetic
/// far from overflow.
const NO_TERM_STEPS: u64 = u32::MAX as u64;

/// What the runtime keeps on disk.
#[derive(Debug, Default, Serialize, Deserialize)]
struct DesiredState {
    strategies: Vec<Stored>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    /// The strategy as it was added, with `run` saying whether it runs.
    spec: AddStrategy,
    /// The component's SHA-256 when it was added: one that changed since
    /// isn't restarted.
    component_sha256: String,
    /// Who held it paused, and why: a restart brings it back under the
    /// same holds, so a breach or the kill switch outlives the process.
    /// Absent from a state written before the holds: `spec.run` says then
    /// whether the operator held it.
    #[serde(default)]
    holds: BTreeMap<Hold, String>,
}

/// What the desired state kept of a strategy a restart brings back.
struct Restored {
    component_sha256: String,
    holds: BTreeMap<Hold, String>,
}

/// The parts of the runtime a strategy reads its market through.
#[derive(Clone)]
pub struct Shared {
    pub cache: Arc<Mutex<AccountCache>>,
    pub watch: Arc<Watch>,
    pub progress: FeedProgress,
    /// What a sidecar is told as it happens.
    pub events: super::events::Events,
    /// The newest blockhash, for the strategies' transactions.
    pub blockhash: Arc<super::blockhash::LatestBlockhash>,
    /// Market readings, shared across strategies.
    pub readings: Arc<super::bot::Readings>,
    /// The exchanges' latest prices (`control.references`), as every
    /// strategy reads them.
    pub references: Arc<super::reference::Latest>,
    /// The decoders, predictors and wake filters of pending intents.
    pub pending: Arc<super::pending::Registry>,
}

/// What the strategies' thread starts with besides the configuration.
pub struct Inputs {
    pub shared: Shared,
    /// The newest slot the feed reported.
    pub slots: watch::Receiver<u64>,
    /// The slots' starts and ends, for the TPU's leader tracker, when the
    /// configuration sends over the TPU.
    pub slot_events:
        Option<mpsc::Receiver<solana_tpu_client_next::node_address_service::SlotEvent>>,
    /// The operator's routes and senders, for the TPU client.
    pub delivery: super::tpu::DeliveryExtensions,
}

/// Start the strategies' thread: restore the desired state, then step the
/// running strategies on `slots`, and serve commands on the socket.
pub fn spawn(config: ControlConfig, inputs: Inputs) -> Result<std::thread::JoinHandle<()>, String> {
    if let Some(tpu) = &config.tpu {
        tpu.validate()?;
    }
    let Inputs {
        shared,
        slots,
        slot_events,
        delivery,
    } = inputs;
    std::fs::create_dir_all(&config.logs).map_err(|e| format!("{}: {e}", config.logs.display()))?;
    let (commands, received) = mpsc::channel(COMMANDS_WAITING_MAX);
    let connections = Arc::new(super::stopping::Connections::default());
    listen(&config.socket, commands.clone(), connections.clone())?;
    if let Some(socket) = &config.events {
        super::events::listen(
            socket,
            shared.events.clone(),
            commands.clone(),
            connections.clone(),
        )?;
    }
    super::reference::spawn(
        &config.references,
        shared.references.clone(),
        &config.logs,
        &connections,
    )?;
    let sockets = (config.socket.clone(), config.events.clone());
    let thread = std::thread::Builder::new()
        .name("mtx-live-strategies".into())
        .spawn(move || {
            let runtime = match strategies_runtime(&config) {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::error!(%error, "no async runtime for strategies; none will run");
                    return;
                }
            };
            runtime.block_on(async move {
                let tpu = match (&config.tpu, slot_events) {
                    (Some(tpu), Some(events)) => {
                        // A validator loads the plugin before its own RPC answers:
                        // starting delivery then would leave live strategies without it.
                        if let Err(error) =
                            wait_for_rpc(&config.rpc_url, RPC_READY_WITHIN, RPC_READY_POLL).await
                        {
                            tracing::error!(%error, "the node's RPC is not answering; starting TPU delivery anyway");
                        }
                        match super::tpu::Tpu::start_with(tpu, &config.rpc_url, events, delivery).await {
                            Ok(tpu) => Some(Arc::new(tpu.with_rivals(shared.watch.rivals.clone()))),
                            Err(error) => {
                                // Shadow work continues; live sends refuse missing transport.
                                tracing::error!(%error, "the TPU client did not start; live sends are refused");
                                None
                            }
                        }
                    }
                    _ => None,
                };
                let mut manager = Manager::new(config, shared, tpu);
                manager.restore().await;
                manager.start_watching().await;
                manager.start_pools().await;
                manager.start_lending().await;
                manager.serve(slots, received).await;
            });
            // The commands' receiver is gone with the manager: the
            // listeners see it once woken.
            wake(&sockets.0);
            if let Some(events) = &sockets.1 {
                wake(events);
            }
            // Every connection shut and every socket thread joined: a
            // sidecar's kept connection sees the runtime close it.
            let left = connections.stop();
            if left > 0 {
                tracing::error!(left, "socket threads still ran after the strategies stopped");
            }
        })
        .map_err(|e| format!("the strategies' thread: {e}"))?;
    Ok(thread)
}

/// The strategies' async runtime: its worker threads, pinned to the cores
/// the configuration names, one a thread, round the list.
fn strategies_runtime(config: &ControlConfig) -> std::io::Result<tokio::runtime::Runtime> {
    let workers = config.workers.clamp(1, WORKERS_MAX);
    let cores = config.cores.clone().unwrap_or_default();
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.worker_threads(workers).enable_all();
    if !cores.is_empty() {
        builder.on_thread_start(move || {
            let core = cores[next.fetch_add(1, Ordering::Relaxed) % cores.len()];
            if !pin_current_thread(core) {
                tracing::warn!(core, "a strategies' thread couldn't be pinned");
            }
        });
    }
    builder.build()
}

/// Pin the calling thread to one core, by its index. Whether it was pinned:
/// not when the machine has no such core, or the process may not run on it.
#[cfg(target_os = "linux")]
pub(in crate::live) fn pin_current_thread(core: usize) -> bool {
    // `CPU_SET` writes into a fixed bitmap: an index past it is no core.
    if core >= libc::CPU_SETSIZE as usize {
        return false;
    }
    // SAFETY: `cpu_set_t` is a plain bitmap, valid when zeroed; `core` is
    // inside it (checked above); and the kernel reads the size given from a
    // live value. Thread 0 is the calling thread.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(core, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) == 0
    }
}

/// Off Linux a thread is never pinned: the live runtime runs on Linux
/// nodes, and other kernels take a core only as a hint, if at all. The
/// caller warns, as for any pin that fails.
#[cfg(not(target_os = "linux"))]
pub(in crate::live) fn pin_current_thread(_core: usize) -> bool {
    false
}

/// A command and where its reply goes.
type Request = super::events::Request;

/// Take commands on `socket`, on threads of their own, and hand each to
/// the manager. A connection may carry many commands, each answered before
/// the next is read: a sidecar connects once.
fn listen(
    socket: &Path,
    commands: mpsc::Sender<Request>,
    connections: Arc<super::stopping::Connections>,
) -> Result<(), String> {
    match std::fs::remove_file(socket) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", socket.display())),
    }
    // Blocking: a connection is answered the moment it comes. When the
    // strategies stop, their thread connects once to wake this one, which
    // sees them gone and ends ([`wake`]).
    let listener = UnixListener::bind(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let kept = connections.clone();
    connections
        .spawn("mtx-live-control", move || {
            let connections = kept;
            loop {
                let accepted = listener.accept();
                if commands.is_closed() || connections.stopped() {
                    return;
                }
                match accepted {
                    Ok((stream, _)) => {
                        if open.load(Ordering::Acquire) >= CONTROL_CONNECTIONS_MAX {
                            tracing::warn!(
                                max = CONTROL_CONNECTIONS_MAX,
                                "a control connection refused: too many"
                            );
                            refuse_connection(stream);
                            continue;
                        }
                        let kept = match connections.keep(&stream) {
                            Ok(kept) => kept,
                            Err(error) => {
                                tracing::warn!(%error, "a control connection can't be kept");
                                continue;
                            }
                        };
                        open.fetch_add(1, Ordering::AcqRel);
                        let (commands, opened) = (commands.clone(), open.clone());
                        let spawned = connections.spawn("mtx-live-control-connection", move || {
                            if let Err(error) = answer(stream, &commands) {
                                tracing::warn!(%error, "a control connection failed");
                            }
                            // Shut for the peer too, whichever side ended it.
                            drop(kept);
                            opened.fetch_sub(1, Ordering::AcqRel);
                        });
                        if let Err(error) = spawned {
                            // The connection went with the thread that
                            // never ran: it no longer counts.
                            open.fetch_sub(1, Ordering::AcqRel);
                            tracing::warn!(%error, "a control connection's thread didn't start");
                        }
                    }
                    Err(error) => tracing::warn!(%error, "a control connection failed"),
                }
            }
        })
        .map_err(|e| format!("the control thread: {e}"))?;
    Ok(())
}

/// How long a refused connection may take to read its one-line refusal.
const REFUSAL_WRITE_TIMEOUT: Duration = Duration::from_millis(100);

/// Tell a connection over [`CONTROL_CONNECTIONS_MAX`] why it's closed, in
/// one line, instead of resetting it: its client can wait and retry.
fn refuse_connection(stream: UnixStream) {
    let reply = Reply::Error {
        error: ControlError::new(
            ErrorCode::TooMany,
            format!("{CONTROL_CONNECTIONS_MAX} control connections are open: retry shortly"),
        ),
    };
    let Ok(mut text) = serde_json::to_string(&reply) else {
        return;
    };
    text.push('\n');
    // Best effort and bounded: a peer that doesn't read loses only the reason.
    if stream
        .set_write_timeout(Some(REFUSAL_WRITE_TIMEOUT))
        .is_ok()
    {
        let _ = (&stream).write_all(text.as_bytes());
    }
}

/// Answer one connection's commands, in order, until it closes.
fn answer(stream: UnixStream, commands: &mpsc::Sender<Request>) -> Result<(), String> {
    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut writer = &stream;
    loop {
        let mut line = String::new();
        let read = (&mut reader)
            .take(MESSAGE_BYTES_MAX as u64)
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        if read == 0 {
            return Ok(());
        }
        let reply = match serde_json::from_str::<Command>(&line) {
            Ok(command) => {
                let (reply, replied) = oneshot::channel();
                match commands.blocking_send((command, reply)) {
                    Ok(()) => replied.blocking_recv().unwrap_or_else(|_| stopped()),
                    Err(_) => stopped(),
                }
            }
            Err(error) => Reply::Error {
                error: ControlError::new(ErrorCode::NotACommand, format!("not a command: {error}")),
            },
        };
        let mut text = serde_json::to_string(&reply).map_err(|e| e.to_string())?;
        text.push('\n');
        writer
            .write_all(text.as_bytes())
            .map_err(|e| e.to_string())?;
        // A line past the bound was cut, and the rest of it is no command.
        if !line.ends_with('\n') {
            return Err(format!("a command past {MESSAGE_BYTES_MAX} bytes"));
        }
    }
}

/// Wake a listener blocked on `socket` so it sees the strategies gone. A
/// listener already gone has nothing to wake.
fn wake(socket: &Path) {
    drop(UnixStream::connect(socket));
}

fn stopped() -> Reply {
    Reply::Error {
        error: ControlError::new(ErrorCode::Stopped, "the runtime's strategies stopped"),
    }
}

/// One strategy the runtime runs.
struct Strategy {
    _balances: Option<watch::Receiver<Option<mtx_kit::chain::inventory::service::Update>>>,
    setup_cancelled: Arc<AtomicBool>,
    setup_interrupt: watch::Sender<bool>,
    spec: AddStrategy,
    component_sha256: String,
    authority: Pubkey,
    keypair: Arc<Keypair>,
    /// How its perp market is read. `None` for a strategy on pools.
    reader: Option<PerpReader>,
    /// The pools it trades, read once, for a strategy on pools.
    pools: Option<Arc<Vec<crate::venue::amm::Pool>>>,
    /// The floor a strategy on pools reads its pools behind: its desk's,
    /// its component's and its seats' reads share it.
    fresh: Option<mtx_kit::chain::FreshReads>,
    /// The slot its market is read at: its step's.
    slot: Arc<AtomicU64>,
    cap: f64,
    max_drawdown: f64,
    /// The component, behind the lock its steps and commands take.
    inner: Arc<tokio::sync::Mutex<Inner>>,
    /// What status reports, readable while a step runs.
    stats: Arc<Mutex<Stats>>,
    /// Its opt-in to pending intents (`AddStrategy::pending`).
    wake: Option<Wake>,
    /// The slot setup's last acquisition finalized in, 0 for none: tells
    /// executions recorded before roles apart as funding. Refreshed by
    /// status, read by steps.
    funding_slot: Arc<AtomicU64>,
}

/// A strategy's opt-in to pending intents, as the runtime holds it
/// (`live::pending`).
struct Wake {
    spec: super::pending::WakeSpec,
    filter: Arc<dyn super::pending::WakeFilter>,
    /// The newest slot it was woken for, and how many times.
    budget: Mutex<(u64, u32)>,
}

impl Wake {
    /// Whether one more wake for an intent of `slot` fits
    /// [`super::pending::PENDING_WAKES_PER_SLOT_MAX`]: counted if so. An
    /// intent of a slot older than the newest woken for is stale.
    fn take(&self, slot: u64) -> bool {
        let mut budget = lock(&self.budget);
        if slot < budget.0 {
            return false;
        }
        if slot > budget.0 {
            *budget = (slot, 0);
        }
        if budget.1 >= super::pending::PENDING_WAKES_PER_SLOT_MAX {
            return false;
        }
        budget.1 += 1;
        assert!(budget.1 <= super::pending::PENDING_WAKES_PER_SLOT_MAX);
        true
    }
}

impl Strategy {
    fn interrupt_setup(&self) {
        self.setup_cancelled.store(true, Ordering::Release);
        self.setup_interrupt.send_replace(true);
    }

    fn invalidate_setup_result(&self) -> Done {
        let mut stats = lock(&self.stats);
        stats.setup_generation = stats
            .setup_generation
            .checked_add(1)
            .ok_or_else(|| invalid("setup generation exhausted".into()))?;
        stats.setup_running = false;
        stats.setup_result = None;
        Ok(())
    }
}

struct Inner {
    /// `None` if it couldn't start: a component that changed or didn't
    /// load. It is kept so that the desired state still holds it.
    bot: Option<WasmBot>,
    /// Its next step's number.
    k: u64,
    /// What the enforcer has seen of it under its current mandate.
    observed: Observed,
    /// Its market's trades, read each step into `market.tape`. `None` if
    /// the exchange file couldn't be read for them: it steps on, blind to
    /// the tape.
    tape: Option<super::journal::TapeReader>,
    /// A strategy on pools: its pools, read each step for its paper
    /// wallet and its trigger.
    pool_reads: Option<super::pooldesk::PoolReads>,
}

#[derive(Debug, Clone)]
struct Stats {
    setup_generation: u64,
    setup_running: bool,
    /// Restored with its setup complete: the slot until which the runtime
    /// re-verifies it on fresh inventory and lifts its setup hold itself.
    reverify_setup_until: Option<u64>,
    setup_result: Option<mtx_core::setup::Status>,
    /// Who holds it and whether it stopped: its state is derived.
    life: Lifecycle,
    steps: u64,
    skipped: u64,
    /// The slot its next step is due at.
    due: u64,
    last_step_ms: Option<u64>,
    sends_landed: u64,
    sends_failed: u64,
    last_send_error: Option<String>,
    last_slot: Option<u64>,
    position: Option<f64>,
    pnl: Option<f64>,
    drawdown: Option<f64>,
    /// Its last step's mark, in USD: what values a SOL settlement asset.
    mark: Option<f64>,
}

impl Stats {
    /// A strategy just added: paused until its component starts, nothing
    /// stepped or sent yet.
    fn added() -> Self {
        Self {
            setup_generation: 0,
            setup_running: false,
            reverify_setup_until: None,
            setup_result: None,
            life: Lifecycle::added(false, now_ms()),
            steps: 0,
            skipped: 0,
            due: 0,
            last_step_ms: None,
            sends_landed: 0,
            sends_failed: 0,
            last_send_error: None,
            last_slot: None,
            position: None,
            pnl: None,
            mark: None,
            drawdown: None,
        }
    }
}

/// Keep trusted host exits separate from guest order transport.
struct HostedTransports {
    orders: Option<Arc<dyn mtx_kit::chain::ChainClient>>,
    exits: Option<Arc<dyn mtx_kit::chain::ChainClient>>,
}

/// Startup context keeps slow account reads outside other strategies' steps.
#[derive(Clone)]
struct Ctx {
    risk: Result<Option<Arc<std::sync::Mutex<super::risk::Authority>>>, String>,
    config: ControlConfig,
    shared: Shared,
    tpu: Option<Arc<super::tpu::Tpu>>,
}

impl Ctx {
    /// Read `spec`'s files and accounts, and start its component: the
    /// strategy, paused unless it runs, or stopped if its component didn't
    /// start (kept, so the desired state still holds it). `restored` is
    /// what the desired state kept of it, when a restart brings it back.
    async fn prepare(
        &self,
        spec: AddStrategy,
        restored: Option<Restored>,
        slot: u64,
    ) -> Result<Strategy, ControlError> {
        // Before any file is read.
        spec_limits(&spec).map_err(invalid)?;
        let component =
            std::fs::read(&spec.component).map_err(|e| unreadable(&spec.component, e))?;
        let component_sha256 = format!("{:x}", Sha256::digest(&component));
        let keypair = super::read_keypair(&spec.keypair)
            .map_err(|e| ControlError::new(ErrorCode::Unreadable, e))?;
        let authority = solana_signer::Signer::pubkey(&keypair);
        let market = match &spec.pools {
            Some(pools) => self.prepare_pools(&spec, pools, authority).await?,
            None => self.prepare_perp(&spec, &authority).await?,
        };
        let balances = self
            .subscribe_balances(&spec, authority)
            .await
            .map_err(invalid)?;
        let wake = self.prepare_wake(&spec)?;
        let strategy = Strategy {
            _balances: balances,
            component_sha256: component_sha256.clone(),
            setup_cancelled: Arc::new(AtomicBool::new(false)),
            setup_interrupt: watch::channel(false).0,
            authority,
            keypair: Arc::new(keypair),
            reader: market.reader,
            pools: market.pools,
            fresh: market
                .pool_reads
                .as_ref()
                .and_then(super::pooldesk::PoolReads::fresh)
                .cloned(),
            slot: Arc::new(AtomicU64::new(slot)),
            cap: market.cap,
            max_drawdown: market.max_drawdown,
            inner: Arc::new(tokio::sync::Mutex::new(Inner {
                bot: None,
                k: 0,
                observed: Observed::default(),
                tape: market.tape,
                pool_reads: market.pool_reads,
            })),
            stats: Arc::new(Mutex::new(Stats::added())),
            spec: spec.clone(),
            wake,
            funding_slot: Arc::new(AtomicU64::new(0)),
        };
        let is_restored = restored.is_some();
        let (kept_hash, kept_holds) = match restored {
            Some(restored) => (Some(restored.component_sha256), restored.holds),
            None => (None, BTreeMap::new()),
        };
        let reverify = is_restored && !kept_holds.contains_key(&Hold::Setup);
        let started = match kept_hash {
            Some(hash) if hash != component_sha256 => Err((
                StopCause::Changed,
                format!(
                    "its component changed since it was added (sha256 {hash}, now {component_sha256})"
                ),
            )),
            _ => self
                .start_bot(&spec, &strategy, slot)
                .await
                .map_err(|why| (StopCause::Start, why)),
        };
        // It comes back under the holds a restart kept. With none kept
        // (a new add, or a state written before the holds), `run` says
        // whether the operator holds it.
        let now = now_ms();
        let mut life = match kept_holds.is_empty() {
            true => Lifecycle::added(spec.run, now),
            false => Lifecycle::restored(kept_holds, now),
        };
        // Restored with its setup done, it is re-verified on fresh inventory
        // and resumes by itself ([`Manager::reverify_restored_setups`]);
        // restored mid-setup, or new, it waits for an operator's `setup`.
        if spec.mandate.setup.is_some() && !spec.shadow {
            let why = match reverify {
                true => "verifying deployment inventory after a restart",
                false => "deployment inventory must be verified",
            };
            life.hold(Hold::Setup, why, now);
        }
        match started {
            Ok(bot) => {
                strategy.inner.lock().await.bot = Some(bot);
                let mut stats = lock(&strategy.stats);
                stats.due = slot;
                stats.life = life;
                if reverify && spec.mandate.setup.is_some() && !spec.shadow {
                    stats.reverify_setup_until = Some(slot.saturating_add(RESTORE_SETUP_SLOTS_MAX));
                }
            }
            Err((cause, why)) => {
                // Kept, stopped, so the desired state still holds it: the
                // add is done, and the event says it can't step.
                self.shared.events.emit(Event::Stopped {
                    strategy: spec.name.clone(),
                    why: why.clone(),
                });
                life.stop(cause, why, now);
                lock(&strategy.stats).life = life;
            }
        }
        Ok(strategy)
    }

    /// `spec`'s opt-in to pending intents: its accounts parsed and watched,
    /// so the plugin keeps the transactions that name them, and its filter
    /// found.
    fn prepare_wake(&self, spec: &AddStrategy) -> Result<Option<Wake>, ControlError> {
        let Some(pending) = &spec.pending else {
            return Ok(None);
        };
        let wake_spec = super::pending::WakeSpec::parse(pending).map_err(invalid)?;
        let filter = self
            .shared
            .pending
            .filter(pending.filter.as_deref())
            .map_err(invalid)?;
        for account in &wake_spec.accounts {
            self.shared
                .watch
                .add(*account, super::feed::Holder::Strategy)
                .map_err(|e| ControlError::new(ErrorCode::StartFailed, e))?;
        }
        Ok(Some(Wake {
            spec: wake_spec,
            filter,
            budget: Mutex::new((0, 0)),
        }))
    }

    /// A perp strategy's market: its limits under the mandate, its reader
    /// with its accounts watched and read, and its tape.
    async fn prepare_perp(
        &self,
        spec: &AddStrategy,
        authority: &Pubkey,
    ) -> Result<PreparedMarket, ControlError> {
        let (cap, max_drawdown) = limits(&spec.mandate, &spec.symbol).map_err(invalid)?;
        let exchange =
            std::fs::read_to_string(&spec.exchange).map_err(|e| unreadable(&spec.exchange, e))?;
        let exchange =
            serde_json::from_str(&exchange).map_err(|e| unreadable(&spec.exchange, e))?;
        let reader = PerpReader::new(exchange, &spec.symbol, authority).map_err(invalid)?;
        // A shadow run's key may have no account on the venue: flat, since
        // it sends nothing.
        let reader = match spec.shadow {
            true => reader.flat_without_account(),
            false => reader,
        };
        self.backfill(&reader)
            .await
            .map_err(|e| ControlError::new(ErrorCode::StartFailed, e))?;
        let tape = match self.tape_reader(spec) {
            Ok(reader) => Some(reader),
            Err(error) => {
                tracing::warn!(strategy = spec.name, %error, "its market's tape can't be read; it steps without it");
                None
            }
        };
        Ok(PreparedMarket {
            cap,
            max_drawdown,
            reader: Some(reader),
            pools: None,
            tape,
            pool_reads: None,
        })
    }

    /// What a desk that tips bundles needs from the runtime: its TPU's
    /// leader tracker, a configured `jito_bundle` route to send on, a
    /// `harmonic_bundle` one too when it bundles for Harmonic leaders, and
    /// the inclusion policy its delivery names.
    fn bundles(
        &self,
        delivery: mtx_core::roundtrip::BundleDelivery,
    ) -> Result<super::roundtrip::Bundles, String> {
        let tpu = self
            .tpu
            .clone()
            .ok_or("bundle delivery needs the runtime's TPU")?;
        if !tpu.has_route(mtx_core::delivery::Transport::JitoBundle) {
            return Err("bundle delivery needs `tpu.jito_bundle_url`".into());
        }
        if delivery.harmonic.is_some()
            && !tpu.has_route(mtx_core::delivery::Transport::HarmonicBundle)
        {
            return Err("Harmonic bundle delivery needs `tpu.harmonic_bundle_url`".into());
        }
        let inclusion = tpu.inclusion().choose(delivery.inclusion.as_deref())?;
        let floors = tpu.clone();
        Ok(super::roundtrip::Bundles {
            inclusion,
            delivery,
            jito_authenticated: tpu.jito_bundle_authenticated(),
            leaders: Arc::new(move || tpu.leader_context()),
            tip_floor: Arc::new(move || floors.tip_floor()),
        })
    }

    fn risk_authority(&self) -> Result<Arc<Mutex<super::risk::Authority>>, ControlError> {
        self.risk
            .as_ref()
            .map_err(|error| invalid(error.clone()))?
            .clone()
            .ok_or_else(|| invalid("live pools require risk authority".into()))
    }

    /// A pool strategy's market: its pools, read once from the node, and
    /// what reads them each step. It holds `paper_base` on paper.
    async fn prepare_pools(
        &self,
        spec: &AddStrategy,
        pools_spec: &mtx_core::control::PoolsSpec,
        wallet: Pubkey,
    ) -> Result<PreparedMarket, ControlError> {
        // Its steps quote at `processed`, each read no older than the last:
        // the desk's trigger, the component's routes and the seats' checks
        // see one bank, not `confirmed`'s two slots behind it.
        let fresh = mtx_kit::chain::FreshReads::new();
        let chain: Arc<dyn mtx_kit::chain::ChainClient> = Arc::new(
            RpcChainClient::with_timeout(&self.config.rpc_url, BACKFILL_TIMEOUT)
                .with_fresh_reads(fresh.clone()),
        );
        let pools = super::pooldesk::pools(&*chain, &pools_spec.venues)
            .await
            .map_err(|e| ControlError::new(ErrorCode::StartFailed, e))?;
        if !spec.shadow {
            match (&pools_spec.roundtrip, &pools_spec.inventory) {
                (Some(policy), None) => {
                    super::roundtrip::validate_pools(&pools, policy).map_err(invalid)?;
                }
                (None, Some(profile)) => {
                    if profile.cycle.wallet != wallet.to_bytes() {
                        return Err(invalid(
                            "inventory profile wallet differs from signer".into(),
                        ));
                    }
                    super::inventory_route::validate_pools(
                        &pools,
                        &profile.cycle,
                        Pubkey::new_from_array(profile.bridge_mint),
                    )
                    .map_err(invalid)?;
                }
                _ => {
                    return Err(invalid(
                        "live pools require exactly one execution profile".into(),
                    ));
                }
            }
        }
        let pools = Arc::new(pools);
        // The desk reads its pools each step through the runtime's chain
        // client: the plugin's account cache when it holds them, the node
        // otherwise. Over the node's RPC alone it was several sequential
        // round trips a step, most of a step's time.
        let desk_chain: Arc<dyn mtx_kit::chain::ChainClient> =
            Arc::new(super::cached_reads::CachedReads::new(
                self.shared.cache.clone(),
                self.shared.watch.clone(),
                self.shared.progress.clone(),
                chain,
                fresh.clone(),
            ));
        let mut reads =
            super::pooldesk::PoolReads::new(pools.clone(), desk_chain, pools_spec.clone())
                .reading_fresh(fresh);
        if !spec.shadow {
            reads = reads.funded(wallet, self.risk_authority()?);
        }
        if pools_spec.predict_from_deshred {
            // The plugin keeps a deshredded transaction only if it touches
            // a watched account.
            for pool in pools.iter() {
                self.shared
                    .watch
                    .add(pool.address.to_bytes(), super::feed::Holder::Strategy)
                    .map_err(|e| ControlError::new(ErrorCode::StartFailed, e))?;
            }
            reads = reads.predicting(self.shared.watch.clone(), self.shared.pending.clone());
        }
        let (cap, max_drawdown) = spec_limits(spec).map_err(invalid)?;
        Ok(PreparedMarket {
            cap,
            max_drawdown,
            reader: None,
            pools: Some(pools.clone()),
            tape: None,
            pool_reads: Some(reads),
        })
    }

    /// Start a pool strategy's component: a seat on each pool through the
    /// shadow chain, and the paper wallet at the pools' prices now.
    async fn start_pool_bot(
        &self,
        spec: &AddStrategy,
        strategy: &Strategy,
        pools: &[crate::venue::amm::Pool],
        log: std::fs::File,
        clock: Clock,
        end_slot: u64,
    ) -> Result<WasmBot, String> {
        let pools_spec = spec
            .pools
            .as_ref()
            .expect("a pool strategy has its pools' spec");
        let sends = self
            .sends(spec, solana_signer::Signer::pubkey(&strategy.keypair))?
            .orders
            .ok_or("a strategy on pools sends through a shadow chain")?;
        // The wallet it starts with, from a reading of its own: the
        // strategy's lock may be held by whoever starts it.
        let chain: Arc<dyn mtx_kit::chain::ChainClient> = Arc::new(RpcChainClient::with_timeout(
            &self.config.rpc_url,
            BACKFILL_TIMEOUT,
        ));
        let shared = strategy
            .pools
            .clone()
            .expect("a pool strategy has its pools");
        let fresh = strategy
            .fresh
            .clone()
            .ok_or("a pool strategy's desk reads fresh")?;
        // The seats check and build what the component decided on the bank
        // it read, behind the floor the desk and the component share.
        let state_reads: Arc<dyn mtx_kit::chain::ChainClient> = Arc::new(
            RpcChainClient::with_timeout(&self.config.rpc_url, BACKFILL_TIMEOUT)
                .with_fresh_reads(fresh.clone()),
        );
        let table_addresses = pools_spec
            .roundtrip
            .as_ref()
            .map(|policy| policy.lookup_tables.as_slice())
            .or_else(|| {
                pools_spec
                    .inventory
                    .as_ref()
                    .map(|profile| profile.lookup_tables.as_slice())
            })
            .unwrap_or_default();
        let mut lookup_tables = Vec::with_capacity(table_addresses.len());
        for address in table_addresses {
            let address = address
                .parse::<Pubkey>()
                .map_err(|_| "invalid pool lookup table")?;
            lookup_tables.push(
                mtx_kit::chain::lookup::lookup_table(&*chain, &address)
                    .await
                    .map_err(|e| e.to_string())?,
            );
        }
        let mut reads = super::pooldesk::PoolReads::new(shared, chain, (**pools_spec).clone());
        let (mut wallet, _) = reads.step(strategy.slot.load(Ordering::Acquire)).await?;
        let guard = if spec.shadow {
            None
        } else {
            // Startup occurs before setup. Zero spendable inventory prevents
            // treating the paper allocation as live funding during initialization.
            wallet.base = 0.0;
            wallet.quote = 0.0;
            wallet.value_usd = 0.0;
            let risk = self.risk_authority().map_err(|e| e.error)?;
            let guard: Arc<dyn crate::venue::amm::ExecutionGuard> =
                match (&pools_spec.roundtrip, &pools_spec.inventory) {
                    (Some(policy), None) => {
                        let priority = self.tpu.as_ref().and_then(|tpu| tpu.priority.clone());
                        match pools_spec.bundle.clone() {
                            None => super::roundtrip::Guard::with_priority(
                                *policy.clone(),
                                pools,
                                strategy.authority,
                                risk,
                                priority,
                            )?,
                            Some(delivery) => super::roundtrip::Guard::with_bundles(
                                *policy.clone(),
                                pools,
                                strategy.authority,
                                risk,
                                priority,
                                self.bundles(delivery)?,
                            )?,
                        }
                    }
                    (None, Some(profile)) => super::inventory_route::Guard::new(
                        profile.cycle.clone(),
                        profile.opening,
                        Pubkey::new_from_array(profile.bridge_mint),
                        pools,
                        spec.name.clone(),
                        risk,
                    )?,
                    _ => return Err("live pools require exactly one execution profile".into()),
                };
            // An evidence-only reactive desk makes the whole strategy
            // evidence-only: its component's orders are refused too.
            let evidence_only = pools_spec
                .reactive
                .as_ref()
                .is_some_and(|reactive| reactive.evidence_only);
            if evidence_only {
                tracing::info!(strategy = %spec.name, "evidence only: the strategy's orders are refused before signing");
                Some(Arc::new(super::roundtrip::EvidenceOnly)
                    as Arc<dyn crate::venue::amm::ExecutionGuard>)
            } else {
                Some(guard)
            }
        };
        if let (false, Some(reactive), Some(policy)) =
            (spec.shadow, &pools_spec.reactive, &pools_spec.roundtrip)
        {
            let settlement = super::roundtrip::Pair::of(policy)?.settlement;
            let stats = Arc::downgrade(&strategy.stats);
            let leaders = self
                .tpu
                .clone()
                .map(|tpu| -> super::roundtrip::LeaderSource {
                    Arc::new(move || tpu.leader_context())
                });
            let bundles = reactive
                .bundle
                .clone()
                .map(|delivery| self.bundles(delivery))
                .transpose()?;
            if bundles.is_some() && settlement.to_string() != mtx_core::results::WRAPPED_SOL {
                return Err("reactive bundles tip in SOL: they need a WSOL settlement".into());
            }
            // Pools, vaults and arrays from the feed's cache, not an RPC
            // round trip per account at every trigger.
            let cached = Arc::new(super::cached_reads::CachedReads::new(
                self.shared.cache.clone(),
                self.shared.watch.clone(),
                self.shared.progress.clone(),
                state_reads.clone(),
                fresh.clone(),
            ));
            let core = self
                .config
                .desk_cores
                .as_ref()
                .filter(|cores| !cores.is_empty())
                // By its name: a strategy started again keeps its core.
                .map(|cores| {
                    let at = spec.name.bytes().fold(0_usize, |hash, byte| {
                        hash.wrapping_mul(31).wrapping_add(usize::from(byte))
                    });
                    cores[at % cores.len()]
                });
            super::reactive::desk::spawn(super::reactive::desk::Config {
                name: spec.name.clone(),
                spec: (**reactive).clone(),
                policy: (**policy).clone(),
                settlement,
                sends: sends.clone(),
                reads: cached.clone(),
                hot: Some(cached),
                core,
                fresh: fresh.clone(),
                progress: self.shared.progress.clone(),
                keypair: strategy.keypair.clone(),
                watch: self.shared.watch.clone(),
                registry: self.shared.pending.clone(),
                leaders,
                running: Arc::new(move || {
                    stats
                        .upgrade()
                        .map(|stats| lock(&stats).life.state() == StrategyState::Running)
                }),
                lookup_tables: lookup_tables.clone(),
                bundles,
                watchlist: Some(
                    self.config
                        .logs
                        .join(format!("{}.watchlist.json", spec.name)),
                ),
                risk: self.risk_authority().map_err(|e| e.error)?,
                writes: Default::default(),
                routes: Default::default(),
                drift: Default::default(),
                bids: Default::default(),
                compute: super::reactive::desk::cycle_compute(),
                estimator: if reactive.estimate_compute {
                    Some(super::reactive::estimate::Estimator::new(
                        self.config.rpc_url.clone(),
                        Some(
                            self.config
                                .logs
                                .join(format!("{}.simulator.json", spec.name)),
                        ),
                    )?)
                } else {
                    None
                },
            });
        }
        bot::start_pools(bot::PoolBotSpec {
            guard,
            lookup_tables,
            component: &spec.component,
            rpc_url: &self.config.rpc_url,
            keypair: &strategy.keypair,
            symbol: &spec.symbol,
            mandate: &spec.mandate,
            clock,
            end_slot,
            cap: strategy.cap,
            max_drawdown: strategy.max_drawdown,
            pools,
            wallet,
            log: Box::new(log),
            sends,
            state_reads: Some(state_reads.clone()),
            reads: Box::new(super::pooldesk::FreshComponentReads {
                fresh: fresh.clone(),
                // Its watches' account reads are the chain client's: the
                // plugin's cache when it holds them all, the node otherwise.
                inner: Box::new(super::chain_reads::ChainReads {
                    chain: Arc::new(super::cached_reads::CachedReads::new(
                        self.shared.cache.clone(),
                        self.shared.watch.clone(),
                        self.shared.progress.clone(),
                        state_reads,
                        fresh,
                    )),
                    fallback: if !spec.shadow && pools_spec.inventory.is_some() {
                        Box::new(super::inventory_route::PositionReads {
                            inner: self.reads(),
                            risk: self.risk_authority().map_err(|error| error.error)?,
                            wallet: strategy.authority,
                            strategy: spec.name.clone(),
                            context_path: pools_spec
                                .inventory
                                .as_ref()
                                .and_then(|profile| profile.context_path.clone()),
                        })
                    } else {
                        self.reads()
                    },
                }),
            }),
            references: (!self.config.references.is_empty())
                .then(|| self.shared.references.clone()),
            // Its steps are journaled; a pool has no book to fill on
            // paper.
            observer: Some(Arc::new(
                super::journal::Journal::open(
                    &self.config.logs,
                    &spec.name,
                    false,
                    None,
                    self.shared.events.clone(),
                )?
                .behind()?,
            )),
            fee_market: self.fee_market(spec, pools_spec),
        })
        .await
    }

    /// Where a pool strategy's own tips and priority fees are admitted: its
    /// round trips' bundle delivery, on a runtime with a TPU, unless it is
    /// a shadow or only gathers evidence. Elsewhere its transaction options
    /// stay unapplied, as before.
    fn fee_market(
        &self,
        spec: &AddStrategy,
        pools_spec: &mtx_core::control::PoolsSpec,
    ) -> Option<Arc<dyn crate::desk::FeeMarket>> {
        let evidence_only = pools_spec
            .reactive
            .as_ref()
            .is_some_and(|reactive| reactive.evidence_only);
        if spec.shadow || evidence_only || pools_spec.bundle.is_none() {
            return None;
        }
        let tpu = self.tpu.clone()?;
        Some(tpu as Arc<dyn crate::desk::FeeMarket>)
    }

    async fn start_bot(
        &self,
        spec: &AddStrategy,
        strategy: &Strategy,
        start_slot: u64,
    ) -> Result<WasmBot, String> {
        let log_path = self.config.logs.join(format!("{}.log", spec.name));
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| format!("{}: {e}", log_path.display()))?;
        let end_slot = spec
            .mandate
            .term
            .as_ref()
            .map_or(u64::MAX, |t| t.until_slot);
        let steps = match spec.mandate.term {
            Some(_) => end_slot.saturating_sub(start_slot) / spec.slots_per_step,
            None => NO_TERM_STEPS,
        };
        if let Some(pools) = &strategy.pools {
            let clock = Clock {
                seed: mtx_core::turns::scenario_seed(&spec.name),
                steps,
                slots_per_step: spec.slots_per_step,
                start_slot,
                vars: Vec::new(),
                reports: mtx_kit::Reports::default(),
                step_deadline: Some(Duration::from_millis(self.config.step_deadline_ms)),
            };
            return self
                .start_pool_bot(spec, strategy, pools, log, clock, end_slot)
                .await;
        }
        let reader = strategy
            .reader
            .clone()
            .ok_or("a perp strategy reads its market")?;
        // A shadow reads its strict paper book's position as its own.
        let paper_position = spec
            .shadow
            .then(|| Arc::new(super::journal::PaperPosition::default()));
        let transports = self.sends(spec, solana_signer::Signer::pubkey(&strategy.keypair))?;
        bot::start(BotSpec {
            component: &spec.component,
            rpc_url: &self.config.rpc_url,
            keypair: &strategy.keypair,
            exchange_path: &spec.exchange,
            symbol: &spec.symbol,
            mandate: &spec.mandate,
            clock: Clock {
                seed: mtx_core::turns::scenario_seed(&spec.name),
                steps,
                slots_per_step: spec.slots_per_step,
                start_slot,
                vars: Vec::new(),
                // The tape: its market's trades since its last step.
                reports: mtx_kit::Reports {
                    tape: true,
                    ..mtx_kit::Reports::default()
                },
                step_deadline: Some(Duration::from_millis(self.config.step_deadline_ms)),
            },
            end_slot,
            cap: strategy.cap,
            max_drawdown: strategy.max_drawdown,
            reader,
            cache: self.shared.cache.clone(),
            slot: strategy.slot.clone(),
            readings: self.shared.readings.clone(),
            log: Box::new(log),
            sends: transports.orders,
            exit_sends: transports.exits,
            paper_position: paper_position.clone(),
            references: (!self.config.references.is_empty())
                .then(|| self.shared.references.clone()),
            dispatch: self.dispatch(spec),
            reads: self.reads(),
            observer: Some(Arc::new(
                super::journal::Journal::open(
                    &self.config.logs,
                    &spec.name,
                    spec.shadow,
                    Some(self.tape_reader(spec)?),
                    self.shared.events.clone(),
                )?
                .sharing_position_if(paper_position.clone())
                .behind()?,
            )),
        })
        .await
    }

    /// What answers a strategy's own reads of the node: within its step's
    /// deadline, and never one that would scan the node's accounts unless
    /// the configuration says it has an index.
    fn reads(&self) -> Box<dyn crate::host::Reads> {
        bot::LiveReads::boxed(
            &self.config.rpc_url,
            Some(Duration::from_millis(self.config.step_deadline_ms)),
            self.config.rpc_scans,
        )
    }

    /// Where a strategy's journal reads its market's trades.
    fn tape_reader(&self, spec: &AddStrategy) -> Result<super::journal::TapeReader, String> {
        self.tape_reader_for(&spec.exchange, &spec.symbol)
    }

    /// Where `symbol`'s trades are read, from the `/exchange` at `exchange`.
    fn tape_reader_for(
        &self,
        exchange: &Path,
        symbol: &str,
    ) -> Result<super::journal::TapeReader, String> {
        let json = std::fs::read_to_string(exchange)
            .map_err(|e| format!("{}: {e}", exchange.display()))?;
        let venue = mtx_kit::venue::PhoenixVenue::from_json(&json)?;
        let market =
            mtx_kit::protocols::phoenix::eternal::PhoenixExchange::new(venue.exchange().clone())
                .market(symbol)
                .map_err(|e| e.to_string())?;
        Ok(super::journal::TapeReader::new(
            self.shared.watch.clone(),
            market,
        ))
    }

    /// Whether a strategy's orders wait to land: never through a shadow or
    /// the TPU, which watch for a send's fate after it; the node's own
    /// simulation first only where the TPU is told to (`preflight`).
    fn dispatch(&self, spec: &AddStrategy) -> mtx_kit::protocols::phoenix::eternal::Dispatch {
        use mtx_kit::protocols::phoenix::eternal::Dispatch;
        match (&self.tpu, &self.config.tpu) {
            _ if spec.shadow => Dispatch::FireAndForget { simulate: false },
            (Some(_), Some(config)) => Dispatch::FireAndForget {
                simulate: config.preflight,
            },
            _ => Dispatch::Confirm,
        }
    }

    /// Live deployments declare their funding and target accounts once.
    async fn subscribe_balances(
        &self,
        spec: &AddStrategy,
        owner: Pubkey,
    ) -> Result<Option<watch::Receiver<Option<mtx_kit::chain::inventory::service::Update>>>, String>
    {
        if spec.shadow {
            return Ok(None);
        }
        let authority = self
            .risk
            .as_ref()
            .map_err(Clone::clone)?
            .as_ref()
            .ok_or("live inventory requires risk authority")?;
        let service = authority
            .lock()
            .expect("risk poisoned")
            .balances
            .clone()
            .ok_or("balance worker unavailable")?;
        let mut mints = std::collections::BTreeSet::new();
        if let Some(policy) = &spec.mandate.setup {
            for target in &policy.targets {
                mints.insert(
                    target
                        .mint
                        .parse::<Pubkey>()
                        .map_err(|_| "invalid setup mint")?,
                );
            }
            mints.insert(
                policy
                    .funding_mint
                    .parse::<Pubkey>()
                    .map_err(|_| "invalid funding mint")?,
            );
        }
        let mut programs = std::collections::BTreeMap::new();
        if let Some(profile) = spec
            .pools
            .as_ref()
            .and_then(|pools| pools.inventory.as_ref())
        {
            let chain = RpcChainClient::with_timeout(&self.config.rpc_url, BACKFILL_TIMEOUT);
            programs = super::inventory_route::mint_programs(&chain, profile).await?;
            mints.extend(programs.keys().copied());
        }
        let tokens = mints
            .into_iter()
            .map(|mint| {
                let program = programs
                    .get(&mint)
                    .copied()
                    .unwrap_or(mtx_kit::token::TOKEN_PROGRAM_ID);
                mtx_kit::chain::inventory::batch::TokenAccount {
                    address: mtx_kit::token::associated_token_address(&owner, &mint, &program),
                    mint,
                    program,
                }
            })
            .collect();
        service
            .subscribe(mtx_kit::chain::inventory::batch::Wallet { owner, tokens })
            .await
            .map(Some)
    }

    fn sends(
        &self,
        spec: &AddStrategy,
        wallet: solana_pubkey::Pubkey,
    ) -> Result<HostedTransports, String> {
        let rpc = || RpcChainClient::new(self.config.rpc_url.clone());
        if spec.shadow {
            let journal = self.config.logs.join(format!("{}.shadow.jsonl", spec.name));
            let chain: Arc<dyn mtx_kit::chain::ChainClient> = Arc::new(
                super::shadow::ShadowChain::live(
                    rpc(),
                    &journal,
                    &spec.name,
                    self.shared.blockhash.clone(),
                    Some(self.shared.progress.clone()),
                )?
                .scanning(self.config.rpc_scans),
            );
            return Ok(HostedTransports {
                orders: Some(chain.clone()),
                exits: Some(chain),
            });
        }
        let guarded = self.live_guard(spec, wallet)?.with_cached_evidence()?;
        let exits = guarded.host_exits();
        Ok(HostedTransports {
            orders: Some(guarded),
            exits: Some(exits),
        })
    }

    fn live_guard(
        &self,
        spec: &AddStrategy,
        wallet: Pubkey,
    ) -> Result<super::risk::GuardedChain, String> {
        assert!(
            !spec.shadow,
            "shadow execution must use its journal transport"
        );
        self.guard_for(&spec.name, wallet)
    }

    /// A guarded chain sending as strategy `name` from `wallet`, under the
    /// shared risk authority: the strategy must be scoped to the wallet.
    fn guard_for(&self, name: &str, wallet: Pubkey) -> Result<super::risk::GuardedChain, String> {
        let rpc = || RpcChainClient::new(self.config.rpc_url.clone());
        if self.config.tpu.is_some() && self.tpu.is_none() {
            return Err("configured TPU delivery is unavailable".into());
        }
        let authority = self
            .risk
            .as_ref()
            .map_err(Clone::clone)?
            .as_ref()
            .ok_or("live sends require control.risk and explicit fee budgets")?
            .clone();
        authority
            .lock()
            .expect("risk authority poisoned")
            .check_scope(name, wallet)?;
        let reader: Arc<dyn mtx_kit::chain::ChainClient> =
            Arc::new(rpc().with_receipt_endpoint(self.config.receipt_rpc_url.as_deref()));
        let transport: Arc<dyn mtx_kit::chain::ChainClient> = match &self.tpu {
            Some(tpu) => Arc::new(
                super::tpu::TpuChainClient::new(
                    rpc(),
                    tpu.clone(),
                    name,
                    self.shared.events.clone(),
                )
                .with_blockhashes(self.shared.blockhash.clone()),
            ),
            None => reader.clone(),
        };
        // The same history endpoint an operator's recovery reads, at the
        // node's pace rather than a shared archive's.
        let history = self
            .config
            .receipt_rpc_url
            .as_ref()
            .unwrap_or(&self.config.rpc_url)
            .clone();
        let expiry = mtx_kit::chain::expiry::RpcReader::with_pace(
            history,
            super::risk::expiry_watch::PROOF_PACE,
        )?;
        Ok(
            super::risk::GuardedChain::new(reader, transport, authority, name.to_string(), wallet)
                .with_expiry_reader(Arc::new(expiry))
                .with_blockhashes(self.shared.blockhash.clone()),
        )
    }

    /// Watch a new strategy's accounts, and read them once from the node:
    /// the feed only tells of writes.
    async fn backfill(&self, reader: &PerpReader) -> Result<(), String> {
        self.backfill_addresses(&reader.addresses()).await
    }

    /// Watch `addresses`, and read them once from the node.
    async fn backfill_addresses(&self, addresses: &[Address]) -> Result<(), String> {
        for address in addresses {
            self.shared
                .watch
                .add(*address, super::feed::Holder::Strategy)?;
        }
        let chain = RpcChainClient::with_timeout(&self.config.rpc_url, BACKFILL_TIMEOUT);
        let mut found = AccountCache::default();
        super::backfill(&chain, addresses, &mut found).await?;
        lock(&self.shared.cache).merge(found);
        Ok(())
    }
}

/// What of the watches couldn't start (`control.watch`, `pools`,
/// `lending`), and when to try again (`super::retry`).
#[derive(Default)]
struct Retrying {
    backoff: super::retry::Backoff,
    /// The background read of what is missing, while one runs.
    task: Option<tokio::task::JoinHandle<()>>,
    /// What a background read found of the pools, for the loop to take.
    found: Arc<Mutex<Vec<(MarketRef, super::pools::Watched)>>>,
    /// The watched markets' exchange file, for their tapes.
    exchange: Option<PathBuf>,
    markets: Vec<(String, PerpReader, Option<mtx_core::market::MarketInfo>)>,
    pools: Vec<MarketRef>,
    lending: Option<super::lending::Lending>,
}

impl Retrying {
    fn is_empty(&self) -> bool {
        self.markets.is_empty() && self.pools.is_empty() && self.lending.is_none()
    }

    /// The accounts the waiting markets and obligations still lack.
    fn missing(&self, cache: &impl super::feed::Accounts) -> Vec<Address> {
        let mut wanted: Vec<Address> = self
            .markets
            .iter()
            .flat_map(|(_, reader, _)| reader.addresses())
            .collect();
        if let Some(lending) = &self.lending {
            wanted.extend(lending.addresses());
            wanted.extend(lending.reserves_named(cache).iter().map(Pubkey::to_bytes));
        }
        wanted.retain(|address| cache.data(address).is_none());
        wanted.sort_unstable();
        wanted.dedup();
        wanted
    }
}

/// What a strategy trades on, as its kind prepares it: a perp's reader
/// and tape, or a pool strategy's pools.
struct PreparedMarket {
    cap: f64,
    max_drawdown: f64,
    reader: Option<PerpReader>,
    pools: Option<Arc<Vec<crate::venue::amm::Pool>>>,
    tape: Option<super::journal::TapeReader>,
    pool_reads: Option<super::pooldesk::PoolReads>,
}

/// An `add` prepared off the strategies' loop, and where its answer goes.
struct Prepared {
    spec: AddStrategy,
    outcome: Result<Strategy, ControlError>,
    reply: oneshot::Sender<Reply>,
}

struct Manager {
    risk: Result<Option<Arc<std::sync::Mutex<super::risk::Authority>>>, String>,
    config: ControlConfig,
    shared: Shared,
    /// The TPU client strategies send through, if the runtime sends so.
    tpu: Option<Arc<super::tpu::Tpu>>,
    strategies: BTreeMap<String, Strategy>,
    /// Strategies the desired state holds that aren't running here: waiting
    /// for the node to catch up, or that
    /// couldn't be restored, and why. Kept in the desired state, so a
    /// restart that can't bring one back never forgets it.
    held: Vec<(Stored, Option<String>)>,
    /// The latest slot the feed reported.
    slot: u64,
    /// The trades of each market a strategy runs on, by symbol, read once
    /// for the event socket however many strategies share the market.
    tapes: BTreeMap<String, super::journal::TapeReader>,
    /// The markets watched without trading them (`control.watch`).
    watching: Option<super::watching::Watching>,
    /// The pools watched without trading them (`control.pools`).
    pools: Option<super::pools::Pools>,
    /// The lending obligations watched (`control.lending`).
    lending: Option<super::lending::Lending>,
    /// What of the three watches couldn't start, tried again.
    retrying: Retrying,
    /// Strategies being added, off the loop: their names are taken.
    adding: std::collections::BTreeSet<String>,
    /// CPU profiles on demand (`profile_start`, `profile_stop`).
    profiler: super::profile::Profiler,
    /// Where an `add`'s task hands back the strategy it prepared.
    prepared: (mpsc::Sender<Prepared>, Option<mpsc::Receiver<Prepared>>),
    /// Set when a step changed a strategy's holds (the enforcer, a trap):
    /// the desired state is written again at the next slot, so a restart
    /// doesn't run what the enforcer paused.
    unsaved: Arc<AtomicBool>,
    /// Where waking on pending intents is in the deshred feed: `None` until
    /// the first read, so nothing from before the strategies started.
    pending_cursor: Option<u64>,
}

impl Manager {
    fn new(config: ControlConfig, shared: Shared, tpu: Option<Arc<super::tpu::Tpu>>) -> Self {
        let risk = config
            .risk
            .clone()
            .map(super::risk::Authority::open)
            .transpose()
            .and_then(|authority| {
                let inventory_url = config
                    .inventory_rpc_url
                    .as_deref()
                    .or(Some(config.rpc_url.as_str()));
                if let (Some(authority), Some(url)) = (&authority, inventory_url) {
                    super::risk::Authority::start_inventory(
                        authority,
                        url,
                        config.balance_polling.clone(),
                    )?;
                }
                Ok(authority)
            });
        // Beside the control socket: the operator's directory.
        let profiler = super::profile::Profiler::new(
            config
                .socket
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .join("profiles"),
        );
        Self {
            risk,
            config,
            shared,
            tpu,
            strategies: BTreeMap::new(),
            held: Vec::new(),
            slot: 0,
            tapes: BTreeMap::new(),
            watching: None,
            retrying: Retrying::default(),
            pools: None,
            lending: None,
            adding: std::collections::BTreeSet::new(),
            profiler,
            prepared: {
                let (sender, receiver) = mpsc::channel(STRATEGIES_MAX);
                (sender, Some(receiver))
            },
            unsaved: Arc::new(AtomicBool::new(false)),
            pending_cursor: None,
        }
    }

    fn ctx(&self) -> Ctx {
        Ctx {
            risk: self.risk.clone(),
            config: self.config.clone(),
            shared: self.shared.clone(),
            tpu: self.tpu.clone(),
        }
    }

    /// Tell the event socket the trades on every market a strategy runs
    /// on, since the last slot. A market whose exchange file can't be read
    /// has no trades to tell, and its strategy fails on the same file.
    /// Start watching `control.watch`'s markets: their accounts into the
    /// feed and the cache, their trades onto the event stream. A market that
    /// can't be read is left out, and said so.
    async fn start_watching(&mut self) {
        let Some(config) = self.config.watch.clone() else {
            return;
        };
        let venue = match std::fs::read_to_string(&config.exchange)
            .map_err(|e| format!("{}: {e}", config.exchange.display()))
            .and_then(|json| mtx_kit::venue::PhoenixVenue::from_json(&json))
        {
            Ok(venue) => venue,
            Err(error) => {
                tracing::error!(%error, "the watched markets can't be listed; none is watched");
                return;
            }
        };
        let (mut markets, mut infos) = (Vec::new(), Vec::new());
        for symbol in super::watching::symbols(&venue, &config.symbols) {
            let reader =
                match PerpReader::new(venue.exchange().clone(), &symbol, &Pubkey::default()) {
                    Ok(reader) => reader.flat_without_account(),
                    Err(error) => {
                        tracing::warn!(symbol, %error, "a watched market can't be read");
                        continue;
                    }
                };
            let info = venue
                .markets()
                .into_iter()
                .find(|m| m.instrument.symbol == symbol);
            if let Err(error) = self.ctx().backfill(&reader).await {
                tracing::warn!(symbol, %error, "a watched market's accounts weren't found; trying again");
                self.retrying.markets.push((symbol, reader, info));
                continue;
            }
            if !self.tapes.contains_key(&symbol) {
                match self.ctx().tape_reader_for(&config.exchange, &symbol) {
                    Ok(tape) => {
                        self.tapes.insert(symbol.clone(), tape);
                    }
                    Err(error) => {
                        tracing::warn!(symbol, %error, "a watched market's trades can't be read")
                    }
                }
            }
            infos.extend(info);
            markets.push((symbol, reader));
        }
        self.retrying.exchange = Some(config.exchange.clone());
        tracing::info!(
            markets = markets.len(),
            every_slots = config.every_slots,
            "watching markets"
        );
        let watching =
            super::watching::Watching::new(markets, infos, config.every_slots, &config.touch);
        for symbol in &config.touch {
            if !watching.touches(symbol) {
                tracing::warn!(symbol, "a market to read every slot isn't watched");
            }
        }
        self.watching = Some(watching);
    }

    /// Start watching `control.pools`' pools: each read once from the node
    /// for what never changes about it, its account into the feed and the
    /// cache. A pool that can't be read is left out, and said so.
    async fn start_pools(&mut self) {
        let Some(config) = self.config.pools.clone() else {
            return;
        };
        if let Err(error) = config.validate() {
            tracing::error!(%error, "the watched pools' configuration is refused; none is watched");
            return;
        }
        let chain = RpcChainClient::with_timeout(&self.config.rpc_url, BACKFILL_TIMEOUT);
        let mut watched = Vec::new();
        for instrument in &config.pools {
            let pool = match crate::venue::amm::Pool::read(&chain, instrument).await {
                Ok(pool) => pool,
                Err(error) => {
                    tracing::warn!(%instrument, %error, "a watched pool can't be read; trying again");
                    self.retrying.pools.push(instrument.clone());
                    continue;
                }
            };
            let pool = super::pools::Watched::new(pool);
            if let Err(error) = self.ctx().backfill_addresses(&pool.addresses()).await {
                tracing::warn!(%instrument, %error, "a watched pool's account wasn't found; trying again");
                self.retrying.pools.push(instrument.clone());
                continue;
            }
            watched.push(pool);
        }
        tracing::info!(pools = watched.len(), "watching pools");
        self.pools = Some(super::pools::Pools::new(watched, &config));
    }

    /// Start watching `control.lending`'s obligations: their accounts into
    /// the feed and the cache, then the reserves they name. A file that
    /// can't be read watches none, and says so.
    async fn start_lending(&mut self) {
        let Some(config) = self.config.lending.clone() else {
            return;
        };
        let listed = config
            .market()
            .and_then(|market| Ok((market, config.listed()?)));
        let (market, obligations) = match listed {
            Ok(listed) => listed,
            Err(error) => {
                tracing::error!(%error, "the watched obligations can't be listed; none is watched");
                return;
            }
        };
        let lending = super::lending::Lending::new(market, obligations, config.every_slots);
        if let Err(error) = self.ctx().backfill_addresses(&lending.addresses()).await {
            tracing::error!(%error, "the watched obligations weren't read; trying again");
            self.retrying.lending = Some(lending);
            return;
        }
        let reserves = lending.reserves_named(&*lock(&self.shared.cache));
        let addresses: Vec<Address> = reserves.iter().map(Pubkey::to_bytes).collect();
        if let Err(error) = self.ctx().backfill_addresses(&addresses).await {
            tracing::error!(%error, "the obligations' reserves weren't read; trying again");
            self.retrying.lending = Some(lending);
            return;
        }
        self.watch_lending(lending);
    }

    /// Start watching `lending`, its obligations and reserves in the cache.
    fn watch_lending(&mut self, mut lending: super::lending::Lending) {
        let reserves = lending.reserves_named(&*lock(&self.shared.cache));
        for reserve in &reserves {
            lending.ask(*reserve);
        }
        tracing::info!(
            obligations = lending.len(),
            reserves = reserves.len(),
            "watching lending obligations"
        );
        self.lending = Some(lending);
    }

    /// Try again what of the watches couldn't start: start watching what
    /// the cache now holds, and when the backoff says so, read the rest
    /// from the node in the background. Nothing here waits on the node.
    fn retry_watches(&mut self, slot: u64) {
        if self.retrying.is_empty() {
            return;
        }
        self.finish_retried();
        if self.retrying.is_empty() {
            tracing::info!("every watch that couldn't start is now watched");
            return;
        }
        let running = self
            .retrying
            .task
            .as_ref()
            .is_some_and(|t| !t.is_finished());
        if running || !self.retrying.backoff.due(slot) {
            return;
        }
        let missing = self.retrying.missing(&*lock(&self.shared.cache));
        let pools = self.retrying.pools.clone();
        if self.retrying.backoff.worth_logging() {
            tracing::warn!(
                attempt = self.retrying.backoff.attempts(),
                markets = self.retrying.markets.len(),
                pools = pools.len(),
                lending = self.retrying.lending.is_some(),
                "watches still missing their accounts; reading them again"
            );
        }
        let ctx = self.ctx();
        let found = self.retrying.found.clone();
        self.retrying.task = Some(tokio::spawn(async move {
            if let Err(error) = ctx.backfill_addresses(&missing).await {
                tracing::debug!(%error, "a watch's accounts still aren't there");
            }
            let chain = RpcChainClient::with_timeout(&ctx.config.rpc_url, BACKFILL_TIMEOUT);
            for instrument in pools {
                let Ok(pool) = crate::venue::amm::Pool::read(&chain, &instrument).await else {
                    continue;
                };
                let pool = super::pools::Watched::new(pool);
                if ctx.backfill_addresses(&pool.addresses()).await.is_ok() {
                    lock(&found).push((instrument, pool));
                }
            }
        }));
    }

    /// Start watching what a retry found: the markets and the obligations
    /// whose accounts the cache now holds, and the pools the task read.
    fn finish_retried(&mut self) {
        let found = std::mem::take(&mut *lock(&self.retrying.found));
        for (instrument, pool) in found {
            self.retrying.pools.retain(|p| p != &instrument);
            if let Some(pools) = self.pools.as_mut() {
                tracing::info!(%instrument, "a watched pool is watched after all");
                pools.add(pool);
            }
        }
        let ready: Vec<(String, PerpReader, Option<mtx_core::market::MarketInfo>)> = {
            let cache = lock(&self.shared.cache);
            let (ready, waiting) = std::mem::take(&mut self.retrying.markets)
                .into_iter()
                .partition(|(_, reader, _)| super::retry::all_seen(&*cache, &reader.addresses()));
            self.retrying.markets = waiting;
            ready
        };
        for (symbol, reader, info) in ready {
            if let Some(exchange) = self.retrying.exchange.clone()
                && !self.tapes.contains_key(&symbol)
                && let Ok(tape) = self.ctx().tape_reader_for(&exchange, &symbol)
            {
                self.tapes.insert(symbol.clone(), tape);
            }
            if let Some(watching) = self.watching.as_mut() {
                tracing::info!(symbol, "a watched market is watched after all");
                watching.add(symbol, reader, info);
            }
        }
        let lending_ready = self.retrying.lending.as_ref().is_some_and(|lending| {
            let cache = lock(&self.shared.cache);
            let reserves: Vec<Address> = lending
                .reserves_named(&*cache)
                .iter()
                .map(Pubkey::to_bytes)
                .collect();
            super::retry::all_seen(&*cache, &lending.addresses())
                && super::retry::all_seen(&*cache, &reserves)
        });
        if lending_ready && let Some(lending) = self.retrying.lending.take() {
            self.watch_lending(lending);
        }
    }

    /// Tell the reserves whose price changed and the obligations a write
    /// changed or that are due again: only when someone listens. A reserve
    /// an obligation newly names is read from the node by a task, and the
    /// obligation told once it is in.
    fn emit_lending(&mut self, slot: u64) {
        if !self.shared.events.has_listeners() {
            return;
        }
        let Some(lending) = self.lending.as_mut() else {
            return;
        };
        let started = std::time::Instant::now();
        let told = {
            let cache = lock(&self.shared.cache);
            lending.tell(slot, &|address| cache.slot(&address.to_bytes()), &*cache)
        };
        let asked: Vec<Address> = told
            .missing
            .iter()
            .filter(|reserve| lending.ask(**reserve))
            .map(Pubkey::to_bytes)
            .collect();
        if !told.events.is_empty() {
            tracing::info!(
                histogram.mtx_lending_tell_us =
                    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                counter.mtx_lending_events = told.events.len() as u64,
                "lending accounts were told"
            );
        }
        for event in told.events {
            self.shared.events.emit(event);
        }
        if !asked.is_empty() {
            let ctx = self.ctx();
            tokio::spawn(async move {
                if let Err(error) = ctx.backfill_addresses(&asked).await {
                    tracing::warn!(%error, "a reserve an obligation names wasn't read");
                }
            });
        }
    }

    /// Read every watched pool a write changed, or that is due again, each
    /// told as a `pool`: only when someone listens. Nothing here waits on
    /// the node: a pool whose price needs accounts not read yet is left
    /// for a later slot, while a task reads them.
    fn emit_pools(&mut self, slot: u64) {
        if !self.shared.events.has_listeners() {
            return;
        }
        // Taken out for the reads, which borrow the manager's context.
        let Some(mut pools) = self.pools.take() else {
            return;
        };
        for pool in &mut pools.watched {
            let written_slot = {
                let cache = lock(&self.shared.cache);
                cache.slot(&pool.pool.address.to_bytes())
            };
            // A write of a later slot than the one stepped on is read
            // when its slot is.
            let Some(written_slot) = written_slot.filter(|written| *written <= slot) else {
                continue;
            };
            if !pool.due(slot, written_slot, pools.every_slots) {
                continue;
            }
            let started = std::time::Instant::now();
            match self.read_pool(pool) {
                Ok(Some(state)) => {
                    let event = pool.told(&state, &pools.rungs_bps, slot, written_slot, started);
                    if let Event::Pool { read_us, .. } = &event {
                        tracing::info!(
                            histogram.mtx_pool_read_us = *read_us,
                            counter.mtx_pool_reads = 1_u64,
                            pool = %pool.pool.instrument,
                            "a watched pool was read"
                        );
                    }
                    self.shared.events.emit(event);
                }
                // Its accounts are on their way from the node.
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        counter.mtx_pool_read_failures = 1_u64,
                        pool = %pool.pool.instrument,
                        %error,
                        "a watched pool wasn't read"
                    );
                }
            }
        }
        self.pools = Some(pools);
    }

    /// A pool's state from the cache, or `None` while the accounts its
    /// price newly needs are read from the node, off this loop.
    fn read_pool(
        &self,
        pool: &mut super::pools::Watched,
    ) -> Result<Option<crate::venue::amm::State>, String> {
        use crate::venue::amm::{self, Assembly};
        if !pool.fetched()? {
            return Ok(None);
        }
        let timestamp_s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let snapshot = lock(&self.shared.cache).snapshot(&pool.addresses());
        match pool.assemble(&snapshot, timestamp_s)? {
            Assembly::Ready(state) => Ok(Some(*state)),
            Assembly::Needs(needed) => {
                let keys = amm::Needed::keys(&needed);
                let ctx = self.ctx();
                let addresses: Vec<Address> = keys.iter().map(Pubkey::to_bytes).collect();
                let outcome = pool.fetch(keys)?;
                tokio::spawn(async move {
                    // Set once, by this task alone.
                    let _ = outcome.set(ctx.backfill_addresses(&addresses).await);
                });
                Ok(None)
            }
        }
    }

    /// Read this slot's share of the watched markets, each told as a
    /// `quote`: only when someone listens.
    fn emit_quotes(&mut self, slot: u64) {
        let Some(watching) = self.watching.as_mut() else {
            return;
        };
        for touched in watching.touched() {
            let changed = {
                let cache = lock(&self.shared.cache);
                touched.changed(|reader| reader.read_touch(&*cache, slot))
            };
            match changed {
                Ok(Some(touch)) => self.shared.events.emit(Event::Touch {
                    symbol: touched.symbol.clone(),
                    slot,
                    index: touch.index,
                    mark: touch.mark,
                    best_bid: touch.bid.map(|(price, _)| price),
                    best_bid_size: touch.bid.map(|(_, size)| size),
                    best_ask: touch.ask.map(|(price, _)| price),
                    best_ask_size: touch.ask.map(|(_, size)| size),
                }),
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(symbol = touched.symbol, %error, "a touched market wasn't read")
                }
            }
        }
        for (symbol, reader) in watching.due() {
            let reading = {
                let cache = lock(&self.shared.cache);
                reader.read(&*cache, slot)
            };
            match reading {
                Ok(reading) => self.shared.events.emit(Event::Quote {
                    symbol: symbol.clone(),
                    slot,
                    best_bid: reading.best_bid,
                    best_ask: reading.best_ask,
                    mark: reading.mark,
                }),
                Err(error) => tracing::debug!(symbol, %error, "a watched market wasn't read"),
            }
        }
    }

    fn emit_trades(&mut self) {
        let wanted: Vec<AddStrategy> = self
            .strategies
            .values()
            .filter(|s| !self.tapes.contains_key(&s.spec.symbol))
            .map(|s| s.spec.clone())
            .collect();
        for spec in wanted {
            match self.ctx().tape_reader(&spec) {
                Ok(reader) => {
                    self.tapes.insert(spec.symbol.clone(), reader);
                }
                Err(error) => {
                    tracing::warn!(symbol = spec.symbol, %error, "a market's trades can't be read");
                }
            }
        }
        for (symbol, tape) in &mut self.tapes {
            for trade in tape.trades("events") {
                self.shared.events.emit(Event::Trade {
                    symbol: symbol.clone(),
                    slot: trade.slot,
                    taker: match trade.taker {
                        mtx_kit::Side::Bid => EventSide::Buy,
                        mtx_kit::Side::Ask => EventSide::Sell,
                    },
                    price: trade.price,
                    size: trade.size,
                });
            }
        }
    }

    /// Read the desired state: its strategies wait in `held` until the
    /// node has caught up ([`Manager::restore_held`]): a strategy's start
    /// reads the market, which a node still replaying has behind the tip.
    async fn restore(&mut self) {
        let stored = match std::fs::read(&self.config.state) {
            Ok(bytes) => match serde_json::from_slice::<DesiredState>(&bytes) {
                Ok(state) => state.strategies,
                Err(error) => {
                    tracing::error!(%error, "the desired state can't be read; starting with none");
                    return;
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                tracing::error!(%error, "the desired state can't be read; starting with none");
                return;
            }
        };
        if stored.len() > STRATEGIES_MAX {
            // Only a state written by hand, or under a larger bound, holds
            // more: what is past the bound is not restored, and the next
            // write of the desired state forgets it.
            tracing::error!(
                stored = stored.len(),
                max = STRATEGIES_MAX,
                "the desired state holds more strategies than a runtime runs; the rest are dropped"
            );
        }
        self.held = stored
            .into_iter()
            .take(STRATEGIES_MAX)
            .map(|stored| (stored, None))
            .collect();
    }

    /// Whether the node says it has caught up with the cluster (its RPC's
    /// `getHealth`): its accounts are then the chain's, and a strategy can
    /// start on them.
    async fn node_is_healthy(&self) -> bool {
        // An error or no answer in time is a node not to start on yet: the
        // held strategies are asked about again in HEALTH_EVERY_SLOTS.
        RpcChainClient::with_timeout(&self.config.rpc_url, HEALTH_TIMEOUT)
            .rpc()
            .get_health()
            .await
            .is_ok()
    }

    /// Start every held strategy that hasn't been tried: once the node has
    /// caught up. One that fails stays held, stopped, with the reason.
    async fn restore_held(&mut self) {
        let waiting: Vec<Stored> = self
            .held
            .iter()
            .filter(|(_, why)| why.is_none())
            .map(|(stored, _)| stored.clone())
            .collect();
        self.held.retain(|(_, why)| why.is_some());
        for stored in waiting {
            let name = stored.spec.name.clone();
            let restored = Restored {
                component_sha256: stored.component_sha256.clone(),
                holds: stored.holds.clone(),
            };
            match self.add(stored.spec.clone(), Some(restored)).await {
                Ok(()) => tracing::info!(name, "a strategy was restored"),
                Err(error) => {
                    tracing::warn!(name, %error, "a strategy couldn't be restored");
                    self.held
                        .push((stored, Some(format!("not restored: {error}"))));
                }
            }
        }
    }

    async fn serve(
        &mut self,
        mut slots: watch::Receiver<u64>,
        mut commands: mpsc::Receiver<Request>,
    ) {
        let mut prepared = self.prepared.1.take().expect("the strategies serve once");
        let watch = self.shared.watch.clone();
        loop {
            tokio::select! {
                done = prepared.recv() => {
                    if let Some(done) = done {
                        self.finish_add(done);
                    }
                }
                () = watch.deshreds.arrival() => self.wake_on_pending(),
                changed = slots.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let slot = *slots.borrow_and_update();
                    self.slot = self.slot.max(slot);
                    self.profiler.expire();
                    if self.held.iter().any(|(_, why)| why.is_none())
                        && slot.is_multiple_of(HEALTH_EVERY_SLOTS)
                        && self.node_is_healthy().await
                    {
                        self.restore_held().await;
                        if let Err(error) = self.persist() {
                            tracing::error!(%error, "the desired state can't be written");
                        }
                    }
                    if slot.is_multiple_of(HEALTH_EVERY_SLOTS) {
                        self.reverify_restored_setups();
                    }
                    if self.unsaved.swap(false, Ordering::Relaxed)
                        && let Err(error) = self.persist()
                    {
                        self.unsaved.store(true, Ordering::Relaxed);
                        tracing::error!(%error, "the desired state can't be written");
                    }
                    self.step(self.slot).await;
                    // After the steps are on their way: decoding the tape
                    // and the watched markets for the event stream is no
                    // strategy's business.
                    self.emit_trades();
                    self.emit_quotes(self.slot);
                    self.emit_pools(self.slot);
                    self.emit_lending(self.slot);
                    self.retry_watches(self.slot);
                }
                request = commands.recv() => {
                    let Some((command, reply)) = request else {
                        return;
                    };
                    if let Command::Add(spec) = command {
                        self.begin_add(spec, reply);
                        continue;
                    }
                    // An expiry proof reads hundreds of blocks: off this loop,
                    // or every strategy waits for it.
                    if let Command::RiskReconcileExpired { signature, end_slot, expected_sequence } = command {
                        self.spawn_reconcile_expired(signature, end_slot, expected_sequence, reply);
                        continue;
                    }
                    // A route is a router round trip, a simulation and a
                    // send: off this loop too.
                    if let Command::RouterSwap(swap) = command {
                        self.spawn_router_swap(*swap, reply);
                        continue;
                    }
                    let answer = self.handle(command).await;
                    // A client that hung up doesn't need the answer.
                    let _ = reply.send(answer);
                }
            }
        }
    }

    /// Answer `router_swap` on a task of its own: the router's requests,
    /// the simulation and the send must not stall the strategies' steps.
    fn spawn_router_swap(&self, swap: mtx_core::router::RouterSwap, reply: oneshot::Sender<Reply>) {
        let prepared = self.prepare_router_swap(&swap);
        tokio::spawn(async move {
            let sent = match prepared {
                Ok((url, policy, signer, reader, guarded)) => {
                    super::router::swap(&url, &*reader, &guarded, &signer, &policy, &swap).await
                }
                Err(error) => Err(error),
            };
            match &sent {
                Ok(sent) => tracing::info!(
                    counter.mtx_router_swaps = 1_u64,
                    strategy = %swap.strategy,
                    signature = %sent.signature,
                    input_mint = %swap.input_mint,
                    output_mint = %swap.output_mint,
                    amount_in = swap.amount_in,
                    quoted_out = sent.quoted_out,
                    min_out = sent.min_out,
                    venues = ?sent.venues,
                    "a router swap was sent"
                ),
                Err(error) => tracing::warn!(
                    counter.mtx_router_swaps_refused = 1_u64,
                    strategy = %swap.strategy,
                    error = %error,
                    "a router swap was refused"
                ),
            }
            let answer = match sent {
                Ok(sent) => Reply::RouterSent { sent },
                Err(error) => Reply::Error {
                    error: invalid(error),
                },
            };
            // A client that hung up doesn't need the answer.
            let _ = reply.send(answer);
        });
    }

    /// What a router swap needs, checked before anything is requested: the
    /// router, the strategy's policy, its key and a guarded chain for its
    /// wallet in the risk configuration.
    #[allow(clippy::type_complexity)]
    fn prepare_router_swap(
        &self,
        swap: &mtx_core::router::RouterSwap,
    ) -> Result<
        (
            String,
            mtx_core::router::RouterPolicy,
            solana_keypair::Keypair,
            Arc<dyn mtx_kit::chain::ChainClient>,
            super::risk::GuardedChain,
        ),
        String,
    > {
        let router = self
            .config
            .router
            .as_ref()
            .ok_or("control.router isn't configured")?;
        let policy = router
            .strategies
            .get(&swap.strategy)
            .ok_or_else(|| format!("{} has no router policy", swap.strategy))?
            .clone();
        policy.validate()?;
        policy.admits(swap)?;
        let signer = super::read_keypair(&swap.keypair)?;
        let wallet = solana_signer::Signer::pubkey(&signer);
        let guarded = self.ctx().guard_for(&swap.strategy, wallet)?;
        let reader: Arc<dyn mtx_kit::chain::ChainClient> = Arc::new(
            RpcChainClient::new(self.config.rpc_url.clone())
                .with_receipt_endpoint(self.config.receipt_rpc_url.as_deref()),
        );
        Ok((router.url.clone(), policy, signer, reader, guarded))
    }

    /// Answer `risk_reconcile_expired` on a task of its own: its proof reads
    /// up to 512 finalized blocks, which must not stall the strategies' steps.
    fn spawn_reconcile_expired(
        &self,
        signature: String,
        end_slot: u64,
        expected_sequence: u64,
        reply: oneshot::Sender<Reply>,
    ) {
        let authority = self.risk.clone();
        let url = self
            .config
            .receipt_rpc_url
            .as_ref()
            .unwrap_or(&self.config.rpc_url)
            .clone();
        tokio::spawn(async move {
            let recover = async {
                let signature = signature.parse().map_err(|_| "invalid expiry signature")?;
                let authority = authority?.ok_or("risk admission not configured")?;
                let reader = mtx_kit::chain::expiry::RpcReader::new(url)?;
                super::risk::Authority::reconcile_expired(
                    &authority,
                    &reader,
                    signature,
                    end_slot,
                    expected_sequence,
                )
                .await?;
                // The risk status after the release: its reservation is gone.
                authority.lock().expect("risk authority poisoned").status()
            };
            let answer = match recover.await {
                Ok(risk) => Reply::Risk { risk },
                Err(error) => Reply::Error {
                    error: invalid(error),
                },
            };
            // A client that hung up doesn't need the answer.
            let _ = reply.send(answer);
        });
    }

    /// Step every running strategy whose step is due at `slot`, each on a
    /// task of its own: unless the feed is stale, which pauses them all.
    async fn step(&mut self, slot: u64) {
        let woke = std::time::Instant::now();
        self.report_feed(slot);
        if let Some(why) = self.feed_staleness() {
            self.pause_running_for_feed(why).await;
            return;
        }
        for (name, strategy) in &self.strategies {
            let Some(inner) = self.take_due(name, strategy, slot) else {
                continue;
            };
            self.spawn_step(name, strategy, inner, slot, woke, Vec::new());
        }
    }

    /// Step `strategy` on a task, at `slot`: `pending` are the intents that
    /// woke it, empty on its banked schedule.
    fn spawn_step(
        &self,
        name: &str,
        strategy: &Strategy,
        inner: tokio::sync::OwnedMutexGuard<Inner>,
        slot: u64,
        woke: std::time::Instant,
        pending: Vec<mtx_core::pending::Pending>,
    ) {
        let task = StepTask {
            name: name.to_string(),
            slot,
            woke,
            pending,
            // The step's clock starts as its slot reaches the strategies.
            started: std::time::Instant::now(),
            clock: self.shared.progress.clocks().get(slot),
            progress: self.shared.progress.clone(),
            events: self.shared.events.clone(),
            slot_cell: strategy.slot.clone(),
            stats: strategy.stats.clone(),
            mandate: strategy.spec.mandate.clone(),
            close_on_breach: strategy.spec.close_on_breach,
            instrument: instrument_of(&strategy.spec.symbol),
            shadow: strategy.spec.shadow,
            unsaved: self.unsaved.clone(),
            risk: self.risk.clone(),
            settlement: settlement_mint(&strategy.spec),
            wallet: strategy.authority,
            funding_slot: strategy.funding_slot.clone(),
        };
        let span = tracing::info_span!(
            "strategy.step",
            strategy = %name,
            slot,
            k = inner.k,
            shadow = task.shadow,
            woken = !task.pending.is_empty(),
            answered = tracing::field::Empty,
            step_ms = tracing::field::Empty,
        );
        tokio::spawn(tracing::Instrument::instrument(task.run(inner), span));
    }

    /// Tell the event stream of `slot`, and the metrics every few slots.
    fn report_feed(&self, slot: u64) {
        let progress = &self.shared.progress;
        self.shared.events.emit(Event::Slot {
            slot,
            behind: progress.slots_behind(),
            dropped: progress.dropped(),
        });
        if slot.is_multiple_of(FEED_METRICS_EVERY_SLOTS) {
            tracing::info!(
                gauge.mtx_feed_slot = slot,
                gauge.mtx_feed_slots_behind = progress.slots_behind(),
                gauge.mtx_feed_dropped = progress.dropped(),
                gauge.mtx_strategies = self.strategies.len() as u64,
                "feed"
            );
        }
    }

    /// Why nothing should be traded on the cache now, if so: the feed
    /// dropped an event, or lags the chain past [`FEED_SLOTS_BEHIND_MAX`].
    fn feed_staleness(&self) -> Option<String> {
        let progress = &self.shared.progress;
        match (progress.dropped(), progress.slots_behind()) {
            (0, behind) if behind <= FEED_SLOTS_BEHIND_MAX => None,
            (0, behind) => Some(format!("the feed is {behind} slots behind the chain")),
            (dropped, _) => Some(format!(
                "the feed dropped {dropped} events: the cache may be stale"
            )),
        }
    }

    /// The enforcer: pause every running strategy, cancelling its orders,
    /// because the feed is stale (`why`).
    async fn pause_running_for_feed(&self, why: String) {
        let running: Vec<String> = self
            .strategies
            .iter()
            .filter(|(_, s)| lock(&s.stats).life.is_running())
            .map(|(name, _)| name.clone())
            .collect();
        for name in running {
            tracing::warn!(
                counter.mtx_enforcer_pauses = 1_u64,
                strategy = %name,
                reason = "feed",
                why = %why,
                "the enforcer pauses a strategy"
            );
            self.shared.events.emit(Event::Paused {
                strategy: name.clone(),
                reason: PauseReason::Feed,
                why: why.clone(),
            });
            let held = self
                .hold(&name, Hold::Feed, OnPause::Cancel, why.clone())
                .await;
            if let Err(error) = held {
                tracing::warn!(name, %error, "a strategy couldn't be paused");
            }
        }
    }

    /// `strategy`'s component, locked for a step at `slot`, if it runs and
    /// its step is due: its next one is then set. A step still under way
    /// skips this one, counted, never queued.
    fn take_due(
        &self,
        name: &str,
        strategy: &Strategy,
        slot: u64,
    ) -> Option<tokio::sync::OwnedMutexGuard<Inner>> {
        let mut stats = lock(&strategy.stats);
        if !stats.life.is_running() || slot < stats.due {
            return None;
        }
        stats.due = next_due(slot, strategy.spec.slots_per_step);
        assert!(stats.due > slot, "a strategy's next step is after this one");
        let Ok(inner) = strategy.inner.clone().try_lock_owned() else {
            stats.skipped += 1;
            tracing::warn!(
                counter.mtx_strategy_steps_skipped = 1_u64,
                strategy = %name,
                slot,
                "a step is skipped: the one before still runs"
            );
            self.shared.events.emit(Event::StepSkipped {
                strategy: name.to_string(),
                slot,
            });
            return None;
        };
        Some(inner)
    }

    /// Step every opted-in strategy whose filter accepts an intent of the
    /// deshredded transactions since the last read, at once and outside
    /// its schedule (`live::pending`). Nothing on a stale feed: the banked
    /// step pauses for it.
    fn wake_on_pending(&mut self) {
        let (read, next) = self.shared.watch.deshreds.since(self.pending_cursor);
        self.pending_cursor = Some(next);
        let is_waking = self
            .strategies
            .values()
            .any(|strategy| strategy.wake.is_some());
        if !is_waking || read.transactions.is_empty() || self.feed_staleness().is_some() {
            return;
        }
        if read.missed > 0 {
            tracing::warn!(
                counter.mtx_pending_deshreds_missed = read.missed,
                missed = read.missed,
                "waking on pending intents fell behind the deshred feed"
            );
        }
        // What the banked slot already replayed is no news.
        let ahead: Vec<_> = read
            .transactions
            .into_iter()
            .filter(|transaction| transaction.slot >= self.slot)
            // A candidate is acted on once its verified copy follows
            // (`live::deshred`); a forged one never is.
            .filter(|transaction| transaction.is_verified())
            .collect();
        let pending = self.shared.pending.decode(&ahead);
        if pending.is_empty() {
            return;
        }
        let woke = std::time::Instant::now();
        for (name, strategy) in &self.strategies {
            let Some(wake) = &strategy.wake else {
                continue;
            };
            let waking: Vec<_> = pending
                .iter()
                .filter(|intent| wake.filter.wakes(&wake.spec, intent))
                .cloned()
                .collect();
            let Some(first) = waking.first() else {
                continue;
            };
            // A held strategy spends none of its slot's wakes.
            if !lock(&strategy.stats).life.is_running() {
                continue;
            }
            if !wake.take(first.slot) {
                tracing::debug!(
                    counter.mtx_strategy_wakes_refused = 1_u64,
                    strategy = %name,
                    slot = first.slot,
                    "a wake is past its slot's bound"
                );
                continue;
            }
            let Some(inner) = take_woken(name, strategy) else {
                continue;
            };
            tracing::info!(
                counter.mtx_strategy_wakes = 1_u64,
                strategy = %name,
                intents = waking.len(),
                "a strategy is woken by a pending intent"
            );
            self.spawn_step(name, strategy, inner, self.slot, woke, waking);
        }
    }

    async fn handle(&mut self, command: Command) -> Reply {
        let kind = command.kind();
        let span = tracing::info_span!("control.command", command = kind.as_str());
        let reply = tracing::Instrument::instrument(self.handle_in_span(command), span).await;
        self.report(kind, &reply);
        reply
    }

    /// Tell the logs, the metrics and the event stream what a command that
    /// changes something came to.
    fn report(&self, kind: CommandKind, reply: &Reply) {
        if !kind.changes() {
            return;
        }
        let error = match reply {
            Reply::Error { error } => Some(error.clone()),
            Reply::Ok { .. }
            | Reply::RouterSent { .. }
            | Reply::Markets { .. }
            | Reply::Spec { .. }
            | Reply::Risk { .. }
            | Reply::Profile { .. }
            | Reply::Executions { .. } => None,
        };
        match &error {
            Some(error) => tracing::warn!(
                counter.mtx_control_commands = 1_u64,
                command = kind.as_str(),
                outcome = "error",
                code = ?error.code,
                error = %error.error,
                "a command was refused"
            ),
            None => tracing::info!(
                counter.mtx_control_commands = 1_u64,
                command = kind.as_str(),
                outcome = "ok",
                "a command was done"
            ),
        }
        self.shared.events.emit(Event::Command {
            command: kind,
            error,
        });
    }

    /// The answer to a command done: the feed and every strategy.
    fn ok(&self) -> Reply {
        Reply::Ok {
            feed: FeedStatus {
                slot: self.slot,
                behind: self.shared.progress.slots_behind(),
                dropped: self.shared.progress.dropped(),
            },
            strategies: self.status(),
        }
    }

    async fn handle_in_span(&mut self, command: Command) -> Reply {
        if let Command::Executions {
            after_revision,
            limit,
        } = command
        {
            let page = self
                .risk
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|a| a.as_ref().ok_or("risk admission not configured".into()))
                .and_then(|a| {
                    a.lock()
                        .expect("risk authority poisoned")
                        .executions(after_revision, limit)
                });
            return match page {
                Ok(page) => Reply::Executions { page },
                Err(error) => Reply::Error {
                    error: invalid(error),
                },
            };
        }
        match command {
            Command::ProfileStart {
                frequency_hz,
                seconds_max,
            } => {
                return match self.profiler.start(frequency_hz, seconds_max) {
                    Ok(profile) => Reply::Profile { profile },
                    Err(error) => Reply::Error {
                        error: invalid(error),
                    },
                };
            }
            Command::ProfileStop => {
                return match self.profiler.stop() {
                    Ok(profile) => Reply::Profile { profile },
                    Err(error) => Reply::Error {
                        error: invalid(error),
                    },
                };
            }
            _ => {}
        }
        if matches!(command, Command::RiskStatus) {
            let status = self
                .risk
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|authority| {
                    authority
                        .as_ref()
                        .ok_or("risk admission not configured".into())
                })
                .and_then(|authority| authority.lock().expect("risk authority poisoned").status());
            return match status {
                Ok(risk) => Reply::Risk { risk },
                Err(error) => Reply::Error {
                    error: invalid(error),
                },
            };
        }
        if let Command::Spec { name } = &command {
            return self.spec(name);
        }
        if matches!(command, Command::Markets) {
            return Reply::Markets {
                markets: self
                    .watching
                    .as_ref()
                    .map(|w| w.markets().to_vec())
                    .unwrap_or_default(),
            };
        }
        // Only a command that changes something rewrites the desired state.
        let changes = !matches!(
            command,
            Command::Status
                | Command::RiskHold { .. }
                | Command::RiskConfigure { .. }
                | Command::RiskRenewRun { .. }
                | Command::RiskEndRun { .. }
                | Command::RiskReconcileExpired { .. }
        );
        let done = match command {
            Command::Executions { .. }
            | Command::ProfileStart { .. }
            | Command::ProfileStop
            | Command::Status
            | Command::Markets
            | Command::Spec { .. }
            | Command::RiskStatus => Ok(()),
            Command::RouterSwap(_) => {
                unreachable!("the strategies loop answers router swaps on their own task")
            }
            Command::RiskHold { held } => self
                .risk
                .as_ref()
                .map_err(|error| invalid(error.clone()))
                .and_then(|authority| {
                    authority
                        .as_ref()
                        .ok_or_else(|| invalid("risk admission not configured".into()))
                })
                .and_then(|authority| {
                    authority
                        .lock()
                        .expect("risk authority poisoned")
                        .hold(held)
                        .map_err(invalid)
                }),
            Command::RiskConfigure {
                expected_sequence,
                config,
            } => self
                .risk
                .as_ref()
                .map_err(|error| invalid(error.clone()))
                .and_then(|authority| {
                    authority
                        .as_ref()
                        .ok_or_else(|| invalid("risk admission not configured".into()))
                })
                .and_then(|authority| {
                    authority
                        .lock()
                        .expect("risk authority poisoned")
                        .configure(expected_sequence, *config)
                        .map_err(invalid)
                }),
            Command::RiskReconcileExpired { .. } => {
                unreachable!("the strategies loop answers expiry recovery on its own task")
            }
            Command::RiskRenewRun {
                wallet,
                expected_sequence,
                duration_ms,
            } => {
                let renew = || -> Result<(), String> {
                    let wallet = wallet.parse().map_err(|_| "invalid renewal wallet")?;
                    self.risk
                        .as_ref()
                        .map_err(Clone::clone)?
                        .as_ref()
                        .ok_or("risk admission not configured")?
                        .lock()
                        .expect("risk authority poisoned")
                        .renew_run(
                            expected_sequence,
                            wallet,
                            duration_ms,
                            super::roundtrip::now_ms()?,
                        )
                };
                renew().map_err(invalid)
            }
            Command::RiskEndRun {
                wallet,
                expected_sequence,
            } => {
                let end = || -> Result<(), String> {
                    let wallet = wallet.parse().map_err(|_| "invalid run wallet")?;
                    self.risk
                        .as_ref()
                        .map_err(Clone::clone)?
                        .as_ref()
                        .ok_or("risk admission not configured")?
                        .lock()
                        .expect("risk authority poisoned")
                        .end_run(expected_sequence, wallet, super::roundtrip::now_ms()?)
                };
                end().map_err(invalid)
            }
            Command::Pause { name, orders } => {
                self.each(name, |m, name| {
                    m.hold(name, Hold::Operator, orders, "paused".to_string())
                })
                .await
            }
            Command::Resume { name } => self.each(name, Self::resume).await,
            Command::Setup { name } => self.begin_setup(&name),
            Command::Kill => self.kill().await,
            Command::Mandate { name, mandate } => self.change_mandate(&name, mandate).await,
            Command::Upgrade { name, component } => self.upgrade(&name, component).await,
            Command::Add(spec) => self.add(spec, None).await,
            Command::Remove { name } => self.remove(&name).await,
        };
        let persisted = done.and_then(|()| match changes {
            true => self
                .persist()
                .map_err(|e| ControlError::new(ErrorCode::NotPersisted, e)),
            false => Ok(()),
        });
        match persisted {
            Ok(()) => self.ok(),
            Err(error) => Reply::Error { error },
        }
    }

    /// Do `action` to `name`, or to every strategy.
    async fn each<'a, F, Fut>(&'a mut self, name: Option<String>, mut action: F) -> Done
    where
        F: FnMut(&'a Self, &'a str) -> Fut,
        Fut: std::future::Future<Output = Done> + 'a,
    {
        let this: &'a Self = self;
        match name {
            Some(name) => {
                let (name, _) = this
                    .strategies
                    .get_key_value(&name)
                    .ok_or_else(|| unknown(&name))?;
                action(this, name).await
            }
            None => {
                // Every strategy, whatever the ones before it answered:
                // a kill that stopped at the first order it couldn't
                // cancel would leave the rest running.
                let mut failed = Vec::new();
                for name in this.strategies.keys() {
                    if let Err(error) = action(this, name).await {
                        failed.push((name.as_str(), error));
                    }
                }
                all_done(failed)
            }
        }
    }

    /// The kill switch: every strategy is held first, at once, so none
    /// steps again while another's orders are being cancelled; then each
    /// one's orders are cancelled, and the ones that couldn't be are told.
    async fn kill(&mut self) -> Done {
        let now = now_ms();
        for (name, strategy) in &self.strategies {
            let mut stats = lock(&strategy.stats);
            let changed = stats.life.hold(Hold::Kill, "the kill switch", now);
            tell(&self.shared.events, name, &stats.life, changed);
        }
        // Stop an already-running step at the shared admission boundary too.
        // The exit capability can use its reserve while this hold is active.
        if let Ok(Some(authority)) = &self.risk {
            authority
                .lock()
                .expect("risk authority poisoned")
                .hold(true)
                .map_err(|error| ControlError::new(ErrorCode::NotPersisted, error))?;
        }
        self.persist()
            .map_err(|error| ControlError::new(ErrorCode::NotPersisted, error))?;
        self.each(None, |m, name| {
            m.hold(
                name,
                Hold::Kill,
                OnPause::Cancel,
                "the kill switch".to_string(),
            )
        })
        .await
    }

    /// `hold` takes `name`: it stops stepping at its step boundary, and
    /// `orders` is done to its resting orders. Stopping a component does not
    /// establish that its previously submitted orders were cancelled.
    async fn hold(&self, name: &str, hold: Hold, orders: OnPause, why: String) -> Done {
        let strategy = self.get(name)?;
        strategy.interrupt_setup();
        let mut inner = strategy.inner.lock().await;
        {
            let mut stats = lock(&strategy.stats);
            let changed = stats.life.hold(hold, why, now_ms());
            tell(&self.shared.events, name, &stats.life, changed);
        }
        // Publish the hold before an exit can wait on the network or fail.
        self.persist()
            .map_err(|error| ControlError::new(ErrorCode::NotPersisted, error))?;
        let Some(bot) = inner.bot.as_mut() else {
            // A strategy on pools rests no order, started or not.
            if spec_has_no_live_exit(&strategy.spec, orders) || strategy.pools.is_some() {
                return Ok(());
            }
            return Err(ControlError::new(
                ErrorCode::OrdersNotCancelled,
                "no execution seat; cancellation cannot be established",
            ));
        };
        // A strategy on pools rests no order and holds its wallet on
        // paper: nothing to cancel, nothing to close.
        if strategy.pools.is_some() {
            return Ok(());
        }
        match orders {
            OnPause::Keep => Ok(()),
            OnPause::Cancel => cancelled(bot.cancel_all().await),
            OnPause::Flatten => {
                cancelled(bot.cancel_all().await)?;
                bot.flatten(FLATTEN_SLIPPAGE).await.map_err(|e| {
                    ControlError::new(
                        ErrorCode::Failed,
                        format!("the position couldn't be closed: {e}"),
                    )
                })
            }
        }
    }

    /// A person's will to run `name`: their own holds go. The enforcer's
    /// go only if cured: the feed fresh again, the mandate not broken by
    /// what was observed under it. Still held or stopped, it is refused
    /// with why, and what could be lifted was.
    async fn resume(&self, name: &str) -> Done {
        let strategy = self.get(name)?;
        if lock(&strategy.stats).setup_running {
            return Err(invalid("setup is still active".into()));
        }
        // A step under way finishes first: what it observes is judged.
        let breach = {
            let inner = strategy.inner.lock().await;
            strategy.spec.mandate.audit(&inner.observed).failure()
        };
        if let Some(setup) = self.setup_status(strategy) {
            if matches!(setup, mtx_core::setup::Status::Ready { .. }) {
                self.activate_inventory(strategy)?;
            }
            let mut stats = lock(&strategy.stats);
            let changed = match setup {
                mtx_core::setup::Status::Ready { .. } => stats.life.lift(Hold::Setup, now_ms()),
                _ => stats
                    .life
                    .hold(Hold::Setup, "deployment setup is incomplete", now_ms()),
            };
            tell(&self.shared.events, name, &stats.life, changed);
        }
        let cures = Cures {
            feed_stale: self.feed_staleness(),
            breach: breach.map(|breach| format!("the enforcer: {breach}")),
        };
        let mut stats = lock(&strategy.stats);
        let (changed, left) = stats.life.resume(&cures, now_ms());
        tell(&self.shared.events, name, &stats.life, changed);
        if stats.life.is_running() {
            stats.due = self.slot;
        }
        left.map_err(|left| ControlError::new(ErrorCode::Held, left.to_string()))
    }

    /// Restart `name` under `mandate`, paused or running as it was.
    async fn change_mandate(&mut self, name: &str, mandate: Mandate) -> Done {
        mandate.validate().map_err(invalid)?;
        let start_slot = self.slot;
        let strategy = self.get(name)?;
        let mut spec = strategy.spec.clone();
        spec.mandate = mandate;
        let (cap, max_drawdown) = spec_limits(&spec).map_err(invalid)?;
        strategy.interrupt_setup();
        let mut inner = strategy.inner.lock().await;
        strategy.invalidate_setup_result()?;
        if let Some(mut bot) = inner.bot.take() {
            bot.end().await;
        }
        let bot = self.ctx().start_bot(&spec, strategy, start_slot).await;
        let stopped = bot.as_ref().err().cloned();
        inner.bot = bot.ok();
        inner.k = 0;
        // A new mandate audits from here on.
        inner.observed = Observed::default();
        drop(inner);
        let strategy = self
            .strategies
            .get_mut(name)
            .expect("the strategy changed above");
        strategy.spec = spec;
        strategy.cap = cap;
        strategy.max_drawdown = max_drawdown;
        let now = now_ms();
        let mut stats = lock(&strategy.stats);
        // A new mandate audits from here on: the enforcer's hold under
        // the old one goes with it, started or not.
        if strategy.spec.mandate.setup.is_some() && !strategy.spec.shadow {
            stats
                .life
                .hold(Hold::Setup, "new mandate requires setup verification", now);
        }
        let lifted = stats.life.lift(Hold::Mandate, now);
        let restarted = match &stopped {
            Some(why) => stats.life.stop(StopCause::Start, why.clone(), now),
            None => stats.life.started(now),
        };
        tell(&self.shared.events, name, &stats.life, restarted.or(lifted));
        match stopped {
            Some(why) => Err(ControlError::new(ErrorCode::StartFailed, why)),
            None => Ok(()),
        }
    }

    /// Swap `name`'s component: end it, start the new one in its place
    /// (same name, key, mandate and state), and if that fails start the old
    /// one again, so a bad build costs a restart, not the strategy.
    async fn upgrade(&mut self, name: &str, component: PathBuf) -> Done {
        let bytes = std::fs::read(&component).map_err(|e| unreadable(&component, e))?;
        let component_sha256 = format!("{:x}", Sha256::digest(&bytes));
        let start_slot = self.slot;
        let strategy = self.get(name)?;
        let mut spec = strategy.spec.clone();
        spec.component = component;
        strategy.interrupt_setup();
        let mut inner = strategy.inner.lock().await;
        strategy.invalidate_setup_result()?;
        if let Some(mut bot) = inner.bot.take() {
            bot.end().await;
        }
        // A component that didn't load or whose `start` trapped still
        // makes a bot, stopped: for an upgrade, that is a failed start.
        let started = match self.ctx().start_bot(&spec, strategy, start_slot).await {
            Ok(mut bot) => match bot.stopped.clone() {
                Some(why) => {
                    bot.end().await;
                    Err(why)
                }
                None => Ok(bot),
            },
            Err(why) => Err(why),
        };
        let (bot, failed) = match started {
            Ok(bot) => (Ok(bot), None),
            Err(why) => {
                tracing::warn!(strategy = name, %why, "the new component didn't start; the old one starts again");
                let old = self
                    .ctx()
                    .start_bot(&strategy.spec, strategy, start_slot)
                    .await;
                (old, Some(why))
            }
        };
        let stopped = bot.as_ref().err().cloned();
        inner.bot = bot.ok();
        inner.k = 0;
        drop(inner);
        let strategy = self
            .strategies
            .get_mut(name)
            .expect("the strategy was got above");
        if failed.is_none() {
            strategy.spec = spec;
            strategy.component_sha256 = component_sha256;
        }
        {
            // Whichever component started is a new instance: it is no
            // longer stopped, and whoever held it still does.
            let now = now_ms();
            let mut stats = lock(&strategy.stats);
            let changed = match stopped {
                Some(why) => stats.life.stop(StopCause::Start, why, now),
                None => stats.life.started(now),
            };
            tell(&self.shared.events, name, &stats.life, changed);
        }
        match failed {
            Some(why) => Err(ControlError::new(
                ErrorCode::StartFailed,
                format!("the new component didn't start ({why}); the old one runs again"),
            )),
            None => Ok(()),
        }
    }

    /// Compile, start and keep `spec`: paused unless it runs. `restored`
    /// is the component's hash when the desired state brings it back.
    async fn add(&mut self, spec: AddStrategy, restored: Option<Restored>) -> Done {
        self.check_add(&spec, restored.is_some())?;
        let name = spec.name.clone();
        let strategy = self.ctx().prepare(spec, restored, self.slot).await?;
        self.check_setup_wallet(&strategy)?;
        self.strategies.insert(name, strategy);
        Ok(())
    }

    /// What an `add` can be refused for at once, before its slow work: a
    /// name taken (by a strategy, one held, or one being added), no room,
    /// a malformed step or mandate.
    fn check_add(&self, spec: &AddStrategy, restoring: bool) -> Done {
        let held = self
            .held
            .iter()
            .any(|(stored, _)| stored.spec.name == spec.name);
        if self.strategies.contains_key(&spec.name)
            || self.adding.contains(&spec.name)
            || (!restoring && held)
        {
            return Err(ControlError::new(
                ErrorCode::Exists,
                format!("a strategy is already named {}", spec.name),
            ));
        }
        // Held strategies count: the desired state keeps them, and a restart
        // brings back at most STRATEGIES_MAX of what it holds.
        if self.strategies.len() + self.adding.len() + self.held.len() >= STRATEGIES_MAX {
            return Err(ControlError::new(
                ErrorCode::TooMany,
                format!("a runtime runs at most {STRATEGIES_MAX} strategies"),
            ));
        }
        check_name(&spec.name)?;
        if spec.slots_per_step == 0 {
            return Err(invalid(
                "a strategy steps every slot at most: slots_per_step is at least 1".into(),
            ));
        }
        spec.mandate.validate().map_err(invalid)?;
        spec_limits(spec).map_err(invalid)?;
        if let Some(pending) = &spec.pending {
            pending.validate().map_err(invalid)?;
        }
        if let Some(family) = &spec.family {
            let is_label = !family.is_empty()
                && family.len() <= mtx_core::control::FAMILY_BYTES_MAX
                && !family.chars().any(char::is_control);
            if !is_label {
                return Err(invalid(format!(
                    "a family's name is 1 to {} bytes of text",
                    mtx_core::control::FAMILY_BYTES_MAX
                )));
            }
        }
        Ok(())
    }

    /// Start an `add` off the loop: refused at once if it can be, else
    /// prepared on a task while the other strategies step, and finished
    /// ([`Manager::finish_add`]) when it is ready.
    fn begin_add(&mut self, spec: AddStrategy, reply: oneshot::Sender<Reply>) {
        if let Err(error) = self.check_add(&spec, false) {
            let answer = Reply::Error { error };
            self.report(CommandKind::Add, &answer);
            let _ = reply.send(answer);
            return;
        }
        self.adding.insert(spec.name.clone());
        let (ctx, slot, prepared) = (self.ctx(), self.slot, self.prepared.0.clone());
        tokio::spawn(async move {
            let outcome = ctx.prepare(spec.clone(), None, slot).await;
            // The manager gone (the runtime stopping): nothing to finish.
            let _ = prepared
                .send(Prepared {
                    spec,
                    outcome,
                    reply,
                })
                .await;
        });
    }

    /// An `add` prepared off the loop: kept, written down, and answered.
    fn finish_add(&mut self, prepared: Prepared) {
        let Prepared {
            spec,
            outcome,
            reply,
        } = prepared;
        self.adding.remove(&spec.name);
        // Preparation is asynchronous. Recheck exclusivity at publication,
        // before this strategy can take its first step.
        let outcome = outcome.and_then(|strategy| {
            self.check_setup_wallet(&strategy)?;
            Ok(strategy)
        });
        let answer = match outcome {
            Ok(strategy) => {
                {
                    // It was prepared at an earlier slot: it steps from now.
                    let mut stats = lock(&strategy.stats);
                    stats.due = stats.due.max(self.slot);
                }
                self.strategies.insert(spec.name.clone(), strategy);
                match self.persist() {
                    Ok(()) => self.ok(),
                    Err(e) => Reply::Error {
                        error: ControlError::new(ErrorCode::NotPersisted, e),
                    },
                }
            }
            Err(error) => Reply::Error { error },
        };
        self.report(CommandKind::Add, &answer);
        // A client that hung up doesn't need the answer.
        let _ = reply.send(answer);
    }

    /// A setup hold owns its wallet until acquisition and reconciliation finish.
    fn check_setup_wallet(&self, incoming: &Strategy) -> Done {
        if incoming.spec.shadow {
            return Ok(());
        }
        let incoming_setup = lock(&incoming.stats).life.is_held_by(Hold::Setup);
        for existing in self.strategies.values() {
            if existing.spec.name == incoming.spec.name
                || existing.spec.shadow
                || existing.authority != incoming.authority
            {
                continue;
            }
            if incoming_setup
                || lock(&existing.stats).life.is_held_by(Hold::Setup)
                || incoming
                    .spec
                    .pools
                    .as_ref()
                    .is_some_and(|pools| pools.inventory.is_some())
                || existing
                    .spec
                    .pools
                    .as_ref()
                    .is_some_and(|pools| pools.inventory.is_some())
            {
                return Err(invalid(
                    "setup and inventory profiles require an exclusive live wallet".into(),
                ));
            }
        }
        Ok(())
    }

    /// Pause `name`, cancel its orders, `end` it and forget it.
    async fn remove(&mut self, name: &str) -> Done {
        let held = self.held.len();
        self.held.retain(|(stored, _)| stored.spec.name != name);
        if self.held.len() < held {
            return Ok(());
        }
        self.hold(name, Hold::Operator, OnPause::Cancel, "removed".into())
            .await?;
        let strategy = self.strategies.remove(name).expect("paused above");
        let mut inner = strategy.inner.lock().await;
        if let Some(mut bot) = inner.bot.take() {
            bot.end().await;
        }
        Ok(())
    }

    fn get(&self, name: &str) -> Result<&Strategy, ControlError> {
        self.strategies.get(name).ok_or_else(|| unknown(name))
    }

    /// Re-verify each strategy restored with its setup done: ready on fresh
    /// inventory, its setup hold lifts and only the holds it had before the
    /// restart remain; otherwise it stays held, saying why.
    fn reverify_restored_setups(&self) {
        let mut changed = false;
        for (name, strategy) in &self.strategies {
            let Some(until) = lock(&strategy.stats).reverify_setup_until else {
                continue;
            };
            let status = self.setup_status(strategy);
            let mut verdict = judge_restored_setup(status.as_ref(), self.slot, until);
            if matches!(verdict, RestoredSetup::Resume)
                && let Err(error) = self.activate_inventory(strategy)
            {
                verdict = RestoredSetup::Hold(format!(
                    "its inventory couldn't be activated after a restart: {}",
                    error.error
                ));
            }
            changed |=
                apply_restored_setup(&self.shared.events, name, strategy, verdict, self.slot);
        }
        if changed && let Err(error) = self.persist() {
            self.unsaved.store(true, Ordering::Relaxed);
            tracing::error!(%error, "the desired state can't be written");
        }
    }

    /// Advance setup outside the slot loop, lifting only its own hold when ready.
    fn begin_setup(&self, name: &str) -> Done {
        let strategy = self.get(name)?;
        let policy = strategy
            .spec
            .mandate
            .setup
            .clone()
            .ok_or_else(|| invalid("no setup mandate".into()))?;
        self.check_setup(strategy, &policy)?;
        let status = self.setup_status(strategy);
        if matches!(status, Some(mtx_core::setup::Status::Ready { .. })) {
            self.activate_inventory(strategy)?;
            let mut stats = lock(&strategy.stats);
            let changed = stats.life.lift(Hold::Setup, now_ms());
            tell(&self.shared.events, name, &stats.life, changed);
            drop(stats);
            return self
                .persist()
                .map_err(|error| ControlError::new(ErrorCode::NotPersisted, error));
        }
        if !matches!(status, Some(mtx_core::setup::Status::Reconciling { .. }))
            && let Ok(Some(authority)) = &self.risk
        {
            authority
                .lock()
                .expect("risk poisoned")
                .check_setup_admission(name, strategy.authority)
                .map_err(invalid)?;
        }
        let mut stats = lock(&strategy.stats);
        if stats.life.is_stopped() {
            return Err(invalid("stopped deployment cannot run setup".into()));
        }
        if stats.setup_running {
            return Err(invalid("setup already active".into()));
        }
        // Setup has no warm fast path. Read admission evidence in this worker
        // instead of racing a newly spawned trading-cache refresher.
        // What setup sends funds the wallet: capital, never profit.
        let chain = Arc::new(
            self.ctx()
                .live_guard(&strategy.spec, strategy.authority)
                .map_err(invalid)?
                .for_funding(),
        );
        stats
            .life
            .hold(Hold::Setup, "deployment setup in progress", now_ms());
        stats.setup_running = true;
        stats.setup_result = None;
        drop(stats);
        if let Err(error) = self.persist() {
            lock(&strategy.stats).setup_running = false;
            return Err(ControlError::new(ErrorCode::NotPersisted, error));
        }
        strategy.setup_cancelled.store(false, Ordering::Release);
        strategy.setup_interrupt.send_replace(false);
        let request = super::setup::Request {
            term: strategy.spec.mandate.term,
            policy,
            path: super::setup::path(&self.config.logs, name),
            rpc_url: self.config.rpc_url.clone(),
            inventory: self
                .risk
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .and_then(|authority| {
                    let authority = authority.lock().expect("risk poisoned");
                    authority.setup_inventory(strategy.authority)
                }),
            signer: strategy.keypair.clone(),
            chain,
            cancelled: strategy.setup_cancelled.clone(),
        };
        // The bounded worker publishes completion through Stats.
        drop(Self::spawn_setup(
            strategy,
            async move { request.run().await },
        ));
        Ok(())
    }

    fn check_setup(&self, strategy: &Strategy, policy: &mtx_core::setup::Policy) -> Done {
        let name = strategy.spec.name.as_str();
        if let Some(term) = strategy.spec.mandate.term
            && (self.slot > term.until_slot || term.from_slot.is_some_and(|from| self.slot < from))
        {
            return Err(invalid("setup is outside its mandate term".into()));
        }
        if strategy.spec.shadow {
            return Err(invalid("shadow deployments cannot acquire assets".into()));
        }
        if !lock(&strategy.stats).life.is_held_by(Hold::Setup) {
            return Err(invalid(
                "setup is only available inside a held deployment".into(),
            ));
        }
        self.check_setup_wallet(strategy)?;
        let pending = super::setup::pending(
            &super::setup::path(&self.config.logs, name),
            policy,
            &strategy.authority.to_string(),
        )
        .map_err(invalid)?;
        let allowed = match &pending {
            Some(mtx_core::setup::Status::Reconciling { signature }) => Some(signature.as_str()),
            _ => None,
        };
        if let Ok(Some(authority)) = &self.risk {
            authority
                .lock()
                .expect("risk poisoned")
                .check_setup_pending(&strategy.authority.to_string(), allowed)
                .map_err(invalid)?;
        }
        Ok(())
    }

    fn spawn_setup(
        strategy: &Strategy,
        work: impl std::future::Future<Output = Result<mtx_core::setup::Status, String>>
        + Send
        + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let inner = strategy.inner.clone();
        let stats = strategy.stats.clone();
        // Subscribe before spawning so an immediately following pause cannot be lost.
        let mut interrupted = strategy.setup_interrupt.subscribe();
        let generation = lock(&strategy.stats).setup_generation;
        tokio::spawn(async move {
            // Retain the boundary until status is published, even when the RPC
            // future is dropped. A following mandate cannot see old worker state.
            let mut step_boundary = None;
            let work = async {
                step_boundary = Some(inner.lock().await);
                work.await
            };
            let result = tokio::select! {
                biased;
                // A dropped strategy owner also cancels its worker.
                _ = interrupted.changed() => mtx_core::setup::Status::Blocked {
                    why: "setup interrupted; reconcile before retry".into(),
                },
                result = tokio::time::timeout(super::setup::DEADLINE, work) => match result {
                    Ok(Ok(status)) => status,
                    Ok(Err(why)) => mtx_core::setup::Status::Blocked { why },
                    Err(_) => mtx_core::setup::Status::Blocked {
                        why: "setup timed out; reconcile before retry".into(),
                    },
                },
            };
            let mut stats = lock(&stats);
            if stats.setup_generation == generation {
                stats.setup_result = Some(result);
                stats.setup_running = false;
            }
            drop(stats);
            drop(step_boundary);
        })
    }

    /// Registration follows verified setup and precedes lifting its hold.
    fn activate_inventory(&self, strategy: &Strategy) -> Done {
        if strategy.spec.shadow {
            return Ok(());
        }
        let Some(profile) = strategy
            .spec
            .pools
            .as_ref()
            .and_then(|pools| pools.inventory.as_ref())
        else {
            return Ok(());
        };
        self.ctx()
            .risk_authority()?
            .lock()
            .expect("risk poisoned")
            .register_inventory_position(
                &strategy.spec.name,
                profile.cycle.clone(),
                profile.opening,
            )
            .map_err(invalid)
    }

    fn setup_status(&self, strategy: &Strategy) -> Option<mtx_core::setup::Status> {
        if strategy.spec.shadow {
            return None;
        }
        let policy = strategy.spec.mandate.setup.as_ref()?;
        {
            let stats = lock(&strategy.stats);
            if stats.setup_running {
                return Some(mtx_core::setup::Status::Checking);
            }
        }
        let path = super::setup::path(&self.config.logs, &strategy.spec.name);
        match super::setup::pending(&path, policy, &strategy.authority.to_string()) {
            Ok(Some(status)) => return Some(status),
            Err(why) => return Some(mtx_core::setup::Status::Blocked { why }),
            Ok(None) => {}
        }
        let status = match &self.risk {
            Ok(Some(authority)) => authority.lock().expect("risk poisoned").setup_status(
                policy,
                &strategy.authority.to_string(),
                now_ms(),
            ),
            _ => mtx_core::setup::Status::Blocked {
                why: "setup requires risk inventory".into(),
            },
        };
        if let mtx_core::setup::Status::Ready { slot, .. } = &status
            && let Err(why) = super::setup::check_ready(&path, *slot)
        {
            return Some(mtx_core::setup::Status::Blocked { why });
        }
        if !matches!(status, mtx_core::setup::Status::Ready { .. })
            && let Some(result @ mtx_core::setup::Status::Blocked { .. }) =
                &lock(&strategy.stats).setup_result
        {
            return Some(result.clone());
        }
        Some(status)
    }

    /// What `strategy` made in its settlement asset, when it has one and
    /// the risk authority holds its executions. Refreshes the funding slot
    /// its steps read.
    fn results(
        &self,
        name: &str,
        strategy: &Strategy,
        mark: Option<f64>,
    ) -> Option<mtx_core::results::Results> {
        // A shadow sends nothing through the risk authority: zero results
        // from its records would read as a measurement.
        if strategy.spec.shadow {
            return None;
        }
        let mint = settlement_mint(&strategy.spec)?;
        let funding = super::setup::funding_slot(&super::setup::path(&self.config.logs, name));
        strategy
            .funding_slot
            .store(funding.unwrap_or(0), Ordering::Release);
        let authority = self.risk.as_ref().ok()?.as_ref()?;
        let authority = authority.lock().expect("risk poisoned");
        let mut results = authority.results(name, strategy.authority, &mint, funding);
        results.usd_per_unit = usd_per_unit(&mint, mark);
        Some(results)
    }

    fn status(&self) -> Vec<StrategyStatus> {
        self.strategies
            .iter()
            .map(|(name, strategy)| {
                let stats = lock(&strategy.stats).clone();
                StrategyStatus {
                    trigger_timing: super::reactive::timing::table(name),
                    hot_reads: super::reactive::timing::hot_reads(name),
                    candidates: super::reactive::timing::candidates(name),
                    setup: self.setup_status(strategy),
                    name: name.clone(),
                    state: stats.life.state(),
                    symbol: strategy.spec.symbol.clone(),
                    authority: strategy.authority.to_string(),
                    cap: strategy.cap,
                    max_drawdown: strategy.max_drawdown,
                    shadow: strategy.spec.shadow,
                    last_step_ms: stats.last_step_ms,
                    sends_landed: stats.sends_landed,
                    sends_failed: stats.sends_failed,
                    last_send_error: stats.last_send_error,
                    steps: stats.steps,
                    skipped: stats.skipped,
                    last_slot: stats.last_slot,
                    position: stats.position,
                    pnl: stats.pnl,
                    drawdown: stats.drawdown,
                    results: self.results(name, strategy, stats.mark),
                    since_ms: Some(stats.life.since_ms()),
                    family: strategy.spec.family.clone(),
                    component: Some(strategy.component_sha256.clone()),
                }
            })
            .chain(
                self.held
                    .iter()
                    .map(|(stored, why)| held_status(stored, why)),
            )
            .collect()
    }

    /// Write the desired state: each strategy's spec, its component's
    /// hash, and whether it runs. Written beside the file and renamed over
    /// it, so a crash leaves the old state or the new, never half of one.
    /// `name`'s spec as the desired state keeps it: `run` false when its
    /// operator holds it, as [`Self::persist`] writes it.
    fn spec(&self, name: &str) -> Reply {
        if let Some(strategy) = self.strategies.get(name) {
            let life = lock(&strategy.stats).life.clone();
            return Reply::Spec {
                strategy: Box::new(AddStrategy {
                    run: !life.is_held_by(Hold::Operator),
                    ..strategy.spec.clone()
                }),
                component_sha256: strategy.component_sha256.clone(),
            };
        }
        if let Some((stored, _)) = self
            .held
            .iter()
            .find(|(stored, _)| stored.spec.name == name)
        {
            return Reply::Spec {
                strategy: Box::new(stored.spec.clone()),
                component_sha256: stored.component_sha256.clone(),
            };
        }
        Reply::Error {
            error: ControlError::new(ErrorCode::UnknownStrategy, format!("no strategy {name}")),
        }
    }

    fn persist(&self) -> Result<(), String> {
        assert!(
            self.strategies.len() + self.held.len() <= STRATEGIES_MAX,
            "an add counts the running and the held strategies"
        );
        let state = DesiredState {
            strategies: self
                .strategies
                .values()
                .map(|strategy| {
                    let life = lock(&strategy.stats).life.clone();
                    Stored {
                        // What a runtime older than the holds reads.
                        spec: AddStrategy {
                            run: !life.is_held_by(Hold::Operator),
                            ..strategy.spec.clone()
                        },
                        component_sha256: strategy.component_sha256.clone(),
                        holds: life.kept(),
                    }
                })
                .chain(self.held.iter().map(|(stored, _)| stored.clone()))
                .collect(),
        };
        let text = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
        let path = &self.config.state;
        let partial = path.with_extension("partial");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&partial)
            .map_err(|e| format!("{}: {e}", partial.display()))?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("{}: {e}", partial.display()))?;
        std::fs::rename(&partial, path).map_err(|e| format!("{}: {e}", path.display()))?;
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|e| format!("{}: {e}", parent.display()))
    }
}

/// One strategy's step, run on a task of its own off the strategies' loop:
/// what it needs of the manager, cloned.
/// `strategy`'s component, locked for a woken step, if it runs and isn't
/// stepping. Its banked schedule doesn't move.
fn take_woken(name: &str, strategy: &Strategy) -> Option<tokio::sync::OwnedMutexGuard<Inner>> {
    if !lock(&strategy.stats).life.is_running() {
        return None;
    }
    let Ok(inner) = strategy.inner.clone().try_lock_owned() else {
        tracing::debug!(
            counter.mtx_strategy_wakes_skipped = 1_u64,
            strategy = %name,
            "a wake is skipped: a step still runs"
        );
        return None;
    };
    Some(inner)
}

struct StepTask {
    name: String,
    slot: u64,
    /// When the strategies' loop woke for `slot`.
    woke: std::time::Instant,
    /// The pending intents that woke it: empty on its banked schedule.
    pending: Vec<mtx_core::pending::Pending>,
    /// When this step was handed its task: what `step_ms` counts from.
    started: std::time::Instant,
    /// When the validator told of `slot`, and the feed applied it.
    clock: Option<SlotClock>,
    progress: FeedProgress,
    events: super::events::Events,
    /// The slot its market is read at.
    slot_cell: Arc<AtomicU64>,
    stats: Arc<Mutex<Stats>>,
    mandate: Mandate,
    close_on_breach: bool,
    instrument: MarketRef,
    shadow: bool,
    risk: Result<Option<Arc<Mutex<super::risk::Authority>>>, String>,
    /// Set when the step changed what a restart must bring back.
    unsaved: Arc<AtomicBool>,
    /// The asset its results are measured in, and its wallet: a strategy
    /// on pools is held to its drawdown limit on those results.
    settlement: Option<String>,
    wallet: Pubkey,
    funding_slot: Arc<AtomicU64>,
}

/// What a step came to, for its strategy's stats and the event stream.
struct Stepped {
    answered: bool,
    took_ms: u64,
    timings: StepTimings,
    arrival: SlotArrival,
    market: Option<mtx_kit::Market>,
}

impl StepTask {
    /// Its results' drawdown in USD, at `mark` (the settlement asset's
    /// price in USD on a SOL desk) for SOL, at par for a stablecoin; `None`
    /// without a settlement asset, a risk authority, or a price.
    fn settlement_drawdown_usd(&self, mark: f64) -> Option<f64> {
        let mint = self.settlement.as_deref()?;
        let authority = self.risk.as_ref().ok()?.as_ref()?;
        let funding = Some(self.funding_slot.load(Ordering::Acquire)).filter(|slot| *slot > 0);
        let results = authority.lock().expect("risk poisoned").results(
            &self.name,
            self.wallet,
            mint,
            funding,
        );
        drawdown_usd(mint, results.drawdown, mark)
    }

    /// Step the component once, record what it did, and enforce the
    /// mandate on what it left: a breach pauses it, cancels its orders,
    /// and closes its position if its spec says so.
    async fn run(self, mut inner: tokio::sync::OwnedMutexGuard<Inner>) {
        let Inner {
            bot,
            k,
            observed,
            tape,
            pool_reads,
        } = &mut *inner;
        let Some(bot) = bot.as_mut() else {
            return;
        };
        let on_pools = pool_reads.is_some();
        let stepped = self.turn(bot, tape.as_mut(), pool_reads.as_mut(), *k).await;
        let k = {
            *k += 1;
            *k - 1
        };
        // A pool strategy holds a paper wallet that never moves and rests
        // no order: nothing of it for the enforcer to see on a perp.
        if let (Some(market), false) = (&stepped.market, on_pools) {
            observe(observed, &self.instrument, market);
        }
        // A strategy on pools that settles in one asset is held to its
        // drawdown limit on what it made there, never on its wallet's marks.
        if let (Some(market), true) = (&stepped.market, on_pools)
            && let Some(drawn) = self.settlement_drawdown_usd(market.mark)
        {
            observed.max_drawdown_usd = observed.max_drawdown_usd.max(drawn);
        }
        let breach = self.mandate.audit(observed).failure();
        let paused = self.record(bot, k, &stepped, breach.as_ref());
        // On pools there is no order to cancel and no position to close.
        if paused && !on_pools {
            let failures = bot.cancel_all().await;
            let cancelled = failures.is_empty();
            for failed in failures {
                tracing::warn!(name = self.name, failed, "an order couldn't be cancelled");
            }
            if self.close_on_breach
                && cancelled
                && let Err(error) = bot.flatten(FLATTEN_SLIPPAGE).await
            {
                tracing::warn!(name = self.name, %error, "the position couldn't be closed");
            }
        }
    }

    /// The component's turn `k`, on the cache once the feed has applied
    /// what came before `slot` (or after [`SETTLE_WITHIN`], on what it holds).
    async fn turn(
        &self,
        bot: &mut WasmBot,
        tape: Option<&mut super::journal::TapeReader>,
        pool_reads: Option<&mut super::pooldesk::PoolReads>,
        k: u64,
    ) -> Stepped {
        let settling = std::time::Instant::now();
        let settled = tokio::task::block_in_place(|| self.progress.settle(SETTLE_WITHIN));
        let settle_us = micros(settling);
        if !settled {
            tracing::warn!(
                name = self.name,
                slot = self.slot,
                "the feed is behind; the step reads what the cache holds"
            );
        }
        self.slot_cell.store(self.slot, Ordering::Release);
        let mut step = mtx_core::Step::new(k, self.slot, false);
        step.pending = self.pending.clone();
        if let Some(tape) = tape {
            step.tape =
                super::journal::step_tape(&tape.trades(&self.name), &self.instrument.to_string());
        }
        // A pool strategy's wallet and trigger; without a reading of its
        // pools it skips the step, as a session without its wallet does.
        let mut wallet = None;
        let desk_started = std::time::Instant::now();
        let has_desk = pool_reads.is_some();
        if let Some(reads) = pool_reads {
            match reads.step(self.slot).await {
                Ok((read, trigger)) => {
                    wallet = Some(read);
                    step.trigger = trigger;
                }
                Err(error) => {
                    tracing::warn!(name = self.name, slot = self.slot, %error, "its pools couldn't be read")
                }
            }
        }
        let desk_us = if has_desk { micros(desk_started) } else { 0 };
        let answered = bot.turn(&step, wallet.as_ref()).await;
        let ended = std::time::Instant::now();
        let took_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let timings = step_timings(
            self.clock,
            self.woke,
            (settle_us, desk_us),
            bot.last_timings(),
            ended,
        );
        // Read after the turn: the tip is the cluster as the sends left.
        let arrival = slot_arrival(self.slot, self.clock, self.progress.clocks().tip(), ended);
        let current = tracing::Span::current();
        current.record("answered", answered);
        current.record("step_ms", took_ms);
        Stepped {
            answered,
            took_ms,
            timings,
            arrival,
            market: bot.last_market().cloned(),
        }
    }

    /// Fold step `k` into the strategy's stats, stop or pause it if it must,
    /// and tell the metrics and the event stream. Whether the enforcer
    /// paused it for `breach`.
    fn record(
        &self,
        bot: &WasmBot,
        k: u64,
        stepped: &Stepped,
        breach: Option<&mtx_core::mandate::AuditFailure>,
    ) -> bool {
        let name = &self.name;
        let mut stats = lock(&self.stats);
        stats.steps += u64::from(stepped.answered);
        stats.last_step_ms = Some(stepped.took_ms);
        if let Some(market) = &stepped.market {
            record_market(&mut stats, name, market);
        }
        if let Some(why) = &bot.stopped
            && !stats.life.is_stopped()
        {
            let changed = stats.life.stop(StopCause::Trap, why.clone(), now_ms());
            self.events.emit(Event::Stopped {
                strategy: name.clone(),
                why: why.clone(),
            });
            tell(&self.events, name, &stats.life, changed);
        }
        let paused = match breach {
            Some(breach) if stats.life.is_running() => {
                // A lifecycle save runs later. Close durable admission now so
                // a crash in that interval cannot resume ordinary live sends.
                if let Err(error) = hold_for_breach(&self.risk, self.shadow) {
                    tracing::error!(name, %error, "mandate hold could not be persisted");
                }
                self.pause_for_breach(&mut stats, breach);
                // A restart must not run what the enforcer paused.
                self.unsaved.store(true, Ordering::Relaxed);
                true
            }
            _ => false,
        };
        tracing::info!(
            counter.mtx_strategy_steps = 1_u64,
            histogram.mtx_strategy_step_ms = stepped.took_ms,
            gauge.mtx_strategy_position = stats.position.unwrap_or(0.0),
            gauge.mtx_strategy_pnl_usd = stats.pnl.unwrap_or(0.0),
            gauge.mtx_strategy_drawdown_usd = stats.drawdown.unwrap_or(0.0),
            gauge.mtx_strategy_running = u64::from(stats.life.is_running()),
            strategy = %name,
            shadow = self.shadow,
            answered = stepped.answered,
            slot = self.slot,
            total_us = stepped.timings.total_us,
            bank_us = stepped.arrival.bank_us,
            reaction_us = stepped.arrival.reaction_us,
            deshred_us = stepped.arrival.deshred_us,
            woken = !self.pending.is_empty(),
            tip_lead_slots = stepped.arrival.tip_lead_slots,
            tip_age_us = stepped.arrival.tip_age_us,
            "a strategy stepped"
        );
        self.events.emit(Event::Step {
            strategy: name.clone(),
            slot: self.slot,
            k,
            step_ms: stepped.took_ms,
            timings: stepped.timings,
            arrival: stepped.arrival,
            answered: stepped.answered,
            shadow: self.shadow,
            orders: bot.last_orders(),
            position: stats.position.unwrap_or(0.0),
            pnl_usd: stats.pnl.unwrap_or(0.0),
            drawdown_usd: stats.drawdown.unwrap_or(0.0),
            running: stats.life.is_running(),
            woken: !self.pending.is_empty(),
        });
        paused
    }

    /// The enforcer pauses a running strategy whose step breached its
    /// mandate.
    fn pause_for_breach(&self, stats: &mut Stats, breach: &mtx_core::mandate::AuditFailure) {
        assert!(stats.life.is_running(), "only a running strategy is paused");
        tracing::warn!(
            counter.mtx_enforcer_pauses = 1_u64,
            strategy = %self.name,
            reason = "mandate",
            breach = %breach,
            "the enforcer pauses a strategy"
        );
        self.events.emit(Event::Paused {
            strategy: self.name.clone(),
            reason: PauseReason::Mandate,
            why: breach.to_string(),
        });
        let why = format!("the enforcer: {breach}");
        let changed = stats.life.hold(Hold::Mandate, why, now_ms());
        tell(&self.events, &self.name, &stats.life, changed);
    }
}

/// Shadow breaches must not stop unrelated live execution. For live breaches,
/// the shared hold survives a restart even before lifecycle persistence runs.
fn hold_for_breach(
    risk: &Result<Option<Arc<Mutex<super::risk::Authority>>>, String>,
    shadow: bool,
) -> Result<(), String> {
    if shadow {
        return Ok(());
    }
    let authority = risk
        .as_ref()
        .map_err(Clone::clone)?
        .as_ref()
        .ok_or("live mandate breach has no risk authority")?;
    let mut authority = authority.lock().expect("risk authority poisoned");
    authority.hold(true)?;
    assert!(authority.status()?.portfolio.held);
    Ok(())
}

/// What a step left, into what the enforcer has seen of its strategy: the
/// position, the worst drawdown, and which sides rest orders.
fn observe(observed: &mut Observed, instrument: &MarketRef, market: &mtx_kit::Market) {
    observed.record(instrument, market.position.size);
    observed.max_drawdown_usd = observed.max_drawdown_usd.max(market.drawdown);
    if market.resting_bids > 0.0 {
        observed.record_open_order(instrument, mtx_core::Side::Buy);
    }
    if market.resting_asks > 0.0 {
        observed.record_open_order(instrument, mtx_core::Side::Sell);
    }
}

/// What became of the step before's orders, as this step's market reports
/// them, and where the strategy stands: into its stats and the metrics.
fn record_market(stats: &mut Stats, strategy: &str, market: &mtx_kit::Market) {
    for send in &market.sends {
        tracing::info!(
            counter.mtx_strategy_sends = 1_u64,
            strategy,
            outcome = send_outcome(&send.state),
            "a send's fate"
        );
        match &send.state {
            mtx_kit::SendState::Landed(_) => stats.sends_landed += 1,
            mtx_kit::SendState::Failed { reason, .. } | mtx_kit::SendState::NotSent(reason) => {
                stats.sends_failed += 1;
                // The step's first failure, not the orders it stopped
                // after it.
                if reason != crate::desk::EARLIER_ORDER_FAILED {
                    stats.last_send_error = Some(reason.clone());
                }
            }
            mtx_kit::SendState::Submitted(_)
            | mtx_kit::SendState::Responded(_)
            | mtx_kit::SendState::Delayed
            | mtx_kit::SendState::Expired => {}
        }
    }
    stats.last_slot = Some(market.slot);
    stats.position = Some(market.position.size);
    stats.pnl = Some(market.pnl);
    stats.drawdown = Some(market.drawdown);
    stats.mark = market.mark.is_finite().then_some(market.mark);
}

/// A send's fate, as the metrics label it.
fn send_outcome(state: &mtx_kit::SendState) -> &'static str {
    match state {
        mtx_kit::SendState::Landed(_) => "landed",
        mtx_kit::SendState::Submitted(_) => "submitted",
        mtx_kit::SendState::Responded(_) => "responded",
        mtx_kit::SendState::Failed { .. } => "failed",
        mtx_kit::SendState::NotSent(_) => "not_sent",
        mtx_kit::SendState::Delayed => "delayed",
        mtx_kit::SendState::Expired => "expired",
    }
}

/// USDC and USDT: six-decimal stablecoins valued at par when a strategy
/// settles in one.
const STABLE_MINTS: [&str; 2] = [
    "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
    "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB",
];

/// A settlement-asset drawdown, in its smallest units, in USD: SOL at
/// `mark`, a stablecoin at par; `None` for any other asset or without a
/// usable price.
fn drawdown_usd(mint: &str, drawdown: i128, mark: f64) -> Option<f64> {
    assert!(drawdown >= 0, "a drawdown is never negative");
    let drawn = drawdown as f64;
    if mtx_core::results::is_sol(mint) {
        return (mark.is_finite() && mark > 0.0).then(|| drawn / 1e9 * mark);
    }
    STABLE_MINTS.contains(&mint).then(|| drawn / 1e6)
}

/// A whole settlement unit in USD, as a courtesy: SOL at the strategy's
/// last mark, a stablecoin at par.
fn usd_per_unit(mint: &str, mark: Option<f64>) -> Option<f64> {
    if mtx_core::results::is_sol(mint) {
        return mark.filter(|mark| mark.is_finite() && *mark > 0.0);
    }
    STABLE_MINTS.contains(&mint).then_some(1.0)
}

/// The asset a strategy's results are measured in: its round trip's
/// settlement token (USDC for the first profile, which names none), or
/// its mandate's inventory numeraire.
fn settlement_mint(spec: &AddStrategy) -> Option<String> {
    let roundtrip = spec
        .pools
        .as_ref()
        .and_then(|pools| pools.roundtrip.as_ref());
    if let Some(policy) = roundtrip {
        return Some(
            policy
                .settlement_mint
                .clone()
                .unwrap_or_else(|| STABLE_MINTS[0].to_string()),
        );
    }
    spec.mandate
        .limits
        .inventory
        .as_ref()
        .map(|inventory| inventory.numeraire.clone())
}

/// A held strategy, as status shows it: stopped, waiting for the node, or
/// not restored.
fn held_status(stored: &Stored, why: &Option<String>) -> StrategyStatus {
    let spec = &stored.spec;
    // A held strategy's mandate passed its add's check once; one that no
    // longer reads (a mandate format that changed since) shows no limits,
    // and it is held all the same, never run.
    let (cap, max_drawdown) = spec_limits(spec).unwrap_or((0.0, 0.0));
    StrategyStatus {
        trigger_timing: Vec::new(),
        hot_reads: None,
        candidates: None,
        setup: spec
            .mandate
            .setup
            .as_ref()
            .map(|_| mtx_core::setup::Status::Checking),
        name: spec.name.clone(),
        state: match why {
            Some(why) => StrategyState::Stopped {
                cause: StopCause::Start,
                why: why.clone(),
            },
            None => StrategyState::Starting {
                why: "waiting for the node to catch up".into(),
            },
        },
        symbol: spec.symbol.clone(),
        authority: String::new(),
        cap,
        max_drawdown,
        shadow: spec.shadow,
        last_step_ms: None,
        sends_landed: 0,
        sends_failed: 0,
        last_send_error: None,
        steps: 0,
        skipped: 0,
        last_slot: None,
        position: None,
        pnl: None,
        drawdown: None,
        results: None,
        since_ms: None,
        family: spec.family.clone(),
        component: Some(stored.component_sha256.clone()),
    }
}

/// Tell the event stream of a strategy's new state, if it changed.
fn tell(
    events: &super::events::Events,
    name: &str,
    life: &Lifecycle,
    changed: Option<StrategyState>,
) {
    let Some(state) = changed else {
        return;
    };
    tracing::info!(
        counter.mtx_strategy_state_changes = 1_u64,
        strategy = name,
        state = ?state,
        "a strategy's state changed"
    );
    events.emit(Event::State {
        strategy: name.to_string(),
        state,
        since_ms: life.since_ms(),
    });
}

/// What a command done to every strategy came to: done, or the ones it
/// failed on, each with why, under the first one's code.
fn all_done(failed: Vec<(&str, ControlError)>) -> Done {
    let Some((_, first)) = failed.first() else {
        return Ok(());
    };
    let told: Vec<String> = failed
        .iter()
        .map(|(name, error)| format!("{name}: {}", error.error))
        .collect();
    Err(ControlError::new(first.code, told.join("; ")))
}

/// The runtime's clock, in milliseconds since the epoch: when a state
/// changed, as a sidecar's clock would say it.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// The mandate's position cap on `symbol`'s perpetual, and its drawdown
/// limit (none is no limit).
fn limits(mandate: &Mandate, symbol: &str) -> Result<(f64, f64), String> {
    let instrument = instrument_of(symbol);
    let allowance = mandate
        .allowance(&instrument)
        .ok_or_else(|| format!("the mandate doesn't allow {instrument}"))?;
    Ok((
        allowance.max_position,
        mandate.limits.max_drawdown_usd.unwrap_or(f64::INFINITY),
    ))
}

/// A strategy's position cap and drawdown limit under its mandate, or why
/// it can't be hosted. A perp strategy's are its market's allowance; a
/// pool planner uses a base-size ceiling, while live admission independently
/// enforces integer settlement limits against finalized wallet inventory.
fn spec_limits(spec: &AddStrategy) -> Result<(f64, f64), String> {
    let Some(pools) = &spec.pools else {
        return limits(&spec.mandate, &spec.symbol);
    };
    if !spec.shadow && pools.inventory.is_some() {
        super::inventory_route::validate_spec(spec)?;
    } else if !spec.shadow {
        let policy = pools
            .roundtrip
            .as_ref()
            .ok_or("pools are shadow only without explicit round trip limits")?;
        policy.validate()?;
        if spec.mandate.setup.is_none() {
            return Err("live round trip requires deployment setup".into());
        }
        let setup = spec.mandate.setup.as_ref().expect("setup checked above");
        setup.validate()?;
        // Setup buys the settlement ceiling and opens the intermediate's
        // account; trading creates no accounts. The first profile also funds
        // from its settlement token, as it always has.
        let pair = super::roundtrip::Pair::of(policy)?;
        let (settlement, intermediate) =
            (pair.settlement.to_string(), pair.intermediate.to_string());
        let funds_ceiling = setup
            .targets
            .iter()
            .any(|target| target.mint == settlement && target.atoms >= policy.input_atoms_max);
        let opens_intermediate = setup
            .targets
            .iter()
            .any(|target| target.mint == intermediate);
        let first_funding =
            pair != super::roundtrip::Pair::FIRST || setup.funding_mint == settlement;
        if !(funds_ceiling && opens_intermediate && first_funding) {
            return Err(
                "live round trip setup must fund its settlement ceiling and open its intermediate account"
                    .into(),
            );
        }
    }
    super::pooldesk::validate(pools)?;
    Ok((
        pools.paper_base,
        spec.mandate
            .limits
            .max_drawdown_usd
            .unwrap_or(f64::INFINITY),
    ))
}

/// The most bytes of a strategy's name: it names its files in the logs
/// directory (`<name>.steps.jsonl`, the longest), well under a file
/// system's 255-byte names.
const STRATEGY_NAME_BYTES_MAX: usize = 128;

/// Whether `name` can name a strategy: its files go in the logs directory as
/// `<name>.log` and the like, so it is a plain file name there, no path. A
/// `/` would put them in another directory, and a name that is a path from
/// the root would put them anywhere (`Path::join` replaces with one).
fn check_name(name: &str) -> Done {
    if name.is_empty() || name.len() > STRATEGY_NAME_BYTES_MAX {
        return Err(invalid(format!(
            "a strategy's name is 1 to {STRATEGY_NAME_BYTES_MAX} bytes"
        )));
    }
    if name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
        return Err(invalid(format!(
            "a strategy's name {name:?} names its log files: no path, no `/`"
        )));
    }
    Ok(())
}

/// The slot a strategy that stepped at `slot` steps next. Saturating: a
/// `slots_per_step` as large as a command may send would otherwise wrap in
/// a release build to a slot already past, and step it every slot.
fn next_due(slot: u64, slots_per_step: u64) -> u64 {
    assert!(slots_per_step > 0, "an add refuses a step of no slots");
    slot.saturating_add(slots_per_step)
}

fn micros(since: std::time::Instant) -> u64 {
    u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn between(from: std::time::Instant, to: std::time::Instant) -> u64 {
    u64::try_from(to.saturating_duration_since(from).as_micros()).unwrap_or(u64::MAX)
}

/// A step's timings: from the validator's notice of its slot (`clock`),
/// through the strategies waking (`woke`), the feed settling, the turn's
/// stages, to the turn's end. Without the slot's clock (a slot older than
/// the clocks keep), the feed's stages are 0 and the total starts at the
/// wake.
fn step_timings(
    clock: Option<SlotClock>,
    woke: std::time::Instant,
    (settle_us, desk_us): (u64, u64),
    turn: TurnTimings,
    ended: std::time::Instant,
) -> StepTimings {
    let (notified, applied) = match clock.and_then(|clock| clock.notified) {
        Some(notified) => (notified, clock.and_then(|c| c.applied).unwrap_or(notified)),
        None => (woke, woke),
    };
    let timings = StepTimings {
        feed_us: between(notified, applied),
        wake_us: between(applied, woke),
        settle_us,
        desk_us,
        read_us: turn.read_us,
        call_us: turn.call_us,
        send_us: turn.send_us,
        total_us: between(notified, ended),
    };
    debug_assert!(
        timings.total_us + 1_000
            >= timings.feed_us
                + timings.wake_us
                + timings.desk_us
                + timings.read_us
                + timings.call_us
                + timings.send_us,
        "the stages fit in the total: {timings:?}"
    );
    timings
}

/// Where step `slot` stood against the cluster as it `ended`: its shreds'
/// and bank's times from its clock, and the shred tip. A stage the
/// validator never reported is 0 (`SlotArrival`'s convention), and so is a
/// tip it never reported.
fn slot_arrival(
    slot: u64,
    clock: Option<SlotClock>,
    tip: Option<ShredTip>,
    ended: std::time::Instant,
) -> SlotArrival {
    let first_shred = clock.and_then(|clock| clock.first_shred);
    let since_first_shred = |to: Option<std::time::Instant>| match (first_shred, to) {
        (Some(from), Some(to)) => between(from, to),
        _ => 0,
    };
    let arrival = SlotArrival {
        shreds_us: since_first_shred(clock.and_then(|clock| clock.completed)),
        bank_us: since_first_shred(clock.and_then(|clock| clock.notified)),
        reaction_us: since_first_shred(Some(ended)),
        deshred_us: since_first_shred(clock.and_then(|clock| clock.first_deshred)),
        tip_slot: tip.map_or(0, |tip| tip.slot),
        tip_lead_slots: tip.map_or(0, |tip| tip.slot.saturating_sub(slot)),
        tip_age_us: tip.map_or(0, |tip| between(tip.at, ended)),
    };
    debug_assert!(
        arrival.bank_us <= arrival.reaction_us || first_shred.is_none(),
        "the bank comes before the step that read it: {arrival:?}"
    );
    arrival
}

/// `symbol`'s perpetual, as mandates name it.
fn instrument_of(symbol: &str) -> MarketRef {
    MarketRef {
        venue: crate::venue::perps::VENUE.into(),
        kind: mtx_core::mandate::MarketKind::OrderBook(mtx_core::InstrumentKind::Perpetual),
        symbol: symbol.into(),
    }
}

fn spec_has_no_live_exit(spec: &AddStrategy, orders: OnPause) -> bool {
    spec.shadow || matches!(orders, OnPause::Keep)
}

/// Every cancel went through, or why not.
fn cancelled(failed: Vec<String>) -> Done {
    match failed.is_empty() {
        true => Ok(()),
        false => Err(ControlError::new(
            ErrorCode::OrdersNotCancelled,
            format!("orders not cancelled: {}", failed.join("; ")),
        )),
    }
}

/// What a command's work comes to: done, or refused with a code.
type Done = Result<(), ControlError>;

fn unknown(name: &str) -> ControlError {
    ControlError::new(ErrorCode::UnknownStrategy, format!("no strategy {name}"))
}

fn invalid(error: String) -> ControlError {
    ControlError::new(ErrorCode::Invalid, error)
}

fn unreadable(path: &Path, error: impl std::fmt::Display) -> ControlError {
    ControlError::new(
        ErrorCode::Unreadable,
        format!("{}: {error}", path.display()),
    )
}

/// A lock no thread holds across a panic: each holder only copies numbers
/// in or out.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How long the strategies wait for the node's RPC before starting TPU
/// delivery: a validator that just booted loads its snapshot and replays
/// before its RPC answers, a few minutes on mainnet.
const RPC_READY_WITHIN: std::time::Duration = std::time::Duration::from_secs(600);
/// How often it asks meanwhile.
const RPC_READY_POLL: std::time::Duration = std::time::Duration::from_secs(2);
/// The longest one readiness request may take.
const RPC_READY_REQUEST: std::time::Duration = std::time::Duration::from_secs(2);

/// Wait until the node's RPC answers `getEpochInfo` (what the leader tracker
/// reads first), for at most `within`.
async fn wait_for_rpc(
    url: &str,
    within: std::time::Duration,
    poll: std::time::Duration,
) -> Result<(), String> {
    assert!(!poll.is_zero(), "a poll interval");
    let client = solana_rpc_client::nonblocking::rpc_client::RpcClient::new(url.to_string());
    let started = std::time::Instant::now();
    let polls_max = within.as_millis() / poll.as_millis() + 1;
    for _ in 0..polls_max {
        if let Ok(Ok(_)) = tokio::time::timeout(RPC_READY_REQUEST, client.get_epoch_info()).await {
            return Ok(());
        }
        if started.elapsed() >= within {
            break;
        }
        tokio::time::sleep(poll).await;
    }
    Err(format!("no answer within {} s", within.as_secs()))
}

/// What a restored strategy's setup status says about resuming it.
#[derive(Debug, PartialEq, Eq)]
enum RestoredSetup {
    /// Its setup still holds: lift the setup hold.
    Resume,
    /// It no longer holds, or couldn't be shown to in time: stay held.
    Hold(String),
    /// Inventory isn't fresh yet: ask again.
    Wait,
}

fn judge_restored_setup(
    status: Option<&mtx_core::setup::Status>,
    slot: u64,
    until: u64,
) -> RestoredSetup {
    use mtx_core::setup::Status;
    let expired = slot > until;
    match status {
        None => RestoredSetup::Resume,
        Some(Status::Ready { .. }) => RestoredSetup::Resume,
        Some(Status::FundingRequired { .. }) => RestoredSetup::Hold(
            "after a restart its inventory no longer satisfies its setup: funding required".into(),
        ),
        Some(Status::Blocked { why }) if expired => RestoredSetup::Hold(format!(
            "its setup couldn't be verified after a restart: {why}"
        )),
        Some(Status::Checking | Status::Reconciling { .. }) if expired => RestoredSetup::Hold(
            "its setup couldn't be verified after a restart: still reconciling".into(),
        ),
        Some(_) => RestoredSetup::Wait,
    }
}

/// Act on `verdict` for a restored strategy: whether its state changed.
fn apply_restored_setup(
    events: &super::events::Events,
    name: &str,
    strategy: &Strategy,
    verdict: RestoredSetup,
    slot: u64,
) -> bool {
    let mut stats = lock(&strategy.stats);
    assert!(
        stats.reverify_setup_until.is_some(),
        "only a restored setup is re-verified"
    );
    let now = now_ms();
    let changed = match verdict {
        RestoredSetup::Wait => return false,
        RestoredSetup::Resume => {
            tracing::info!(
                name,
                "a restored strategy's setup still holds; its setup hold lifts"
            );
            stats.life.lift(Hold::Setup, now)
        }
        RestoredSetup::Hold(why) => {
            tracing::warn!(name, %why, "a restored strategy stays held on its setup");
            stats.life.hold(Hold::Setup, &why, now)
        }
    };
    stats.reverify_setup_until = None;
    assert!(stats.reverify_setup_until.is_none());
    tell(events, name, &stats.life, changed);
    if stats.life.is_running() {
        stats.due = slot;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cores the calling thread may run on, by index. Linux only: the
    /// kernel's own answer, to check a pin against.
    #[cfg(target_os = "linux")]
    fn cores_allowed() -> Vec<usize> {
        // SAFETY: `cpu_set_t` is a plain bitmap, valid when zeroed; the
        // kernel writes at most the size given, into a live value; and
        // `CPU_ISSET` is asked only for indexes inside the bitmap.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            let read = libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set);
            assert_eq!(read, 0, "the thread's affinity can be read");
            (0..libc::CPU_SETSIZE as usize)
                .filter(|&core| libc::CPU_ISSET(core, &set))
                .collect()
        }
    }

    // As core_affinity's own `test_linux_set_for_current`: after a pin, the
    // kernel reports that core and no other. On a thread of its own, so the
    // test runner's threads keep their cores.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_pinned_thread_runs_on_its_core_only() {
        std::thread::spawn(|| {
            let allowed = cores_allowed();
            assert!(!allowed.is_empty(), "a thread runs somewhere");
            for &core in allowed.iter().take(2) {
                assert!(pin_current_thread(core), "core {core} is allowed");
                assert_eq!(cores_allowed(), vec![core]);
            }
        })
        .join()
        .expect("the pinned thread does not panic");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_core_the_machine_lacks_is_refused_and_the_thread_stays_where_it_was() {
        std::thread::spawn(|| {
            let before = cores_allowed();
            // The last index of the kernel's bitmap: no machine these tests
            // run on has 1024 cores.
            let absent = libc::CPU_SETSIZE as usize - 1;
            assert!(!before.contains(&absent));
            assert!(!pin_current_thread(absent));
            assert_eq!(cores_allowed(), before);
        })
        .join()
        .expect("the thread does not panic");
    }

    #[test]
    fn a_core_index_past_the_kernel_s_bitmap_is_refused() {
        // 1024 on Linux (`CPU_SETSIZE`), where setting such a bit would
        // write outside the bitmap; no pin succeeds anywhere else.
        for core in [1024, usize::MAX] {
            assert!(!pin_current_thread(core));
        }
    }

    #[test]
    fn a_refused_control_connection_is_told_why() {
        let (server, client) = UnixStream::pair().unwrap();
        refuse_connection(server);
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        let reply: Reply = serde_json::from_str(&line).unwrap();
        let Reply::Error { error } = reply else {
            panic!("a refusal is an error reply: {line}")
        };
        assert_eq!(error.code, ErrorCode::TooMany);
    }

    #[tokio::test]
    async fn waiting_for_rpc_stops_at_its_bound_and_returns_once_it_answers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Nothing listens: the wait gives up at its bound instead of hanging.
        let started = std::time::Instant::now();
        let closed = wait_for_rpc(
            "http://127.0.0.1:1",
            std::time::Duration::from_millis(300),
            std::time::Duration::from_millis(100),
        )
        .await;
        assert!(closed.is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // A node that answers getEpochInfo is ready at once.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0_u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            let body = r#"{"jsonrpc":"2.0","id":1,"result":{"absoluteSlot":10,"blockHeight":9,"epoch":1,"slotIndex":2,"slotsInEpoch":432000,"transactionCount":3}}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        });
        wait_for_rpc(
            &url,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_millis(100),
        )
        .await
        .unwrap();
        server.await.unwrap();
    }

    /// A cache that lacks a watched market's accounts at first and gains
    /// them later: what a retry still asks the node for shrinks to nothing,
    /// and the market is then ready to watch.
    #[test]
    fn a_retry_asks_only_for_what_the_cache_still_lacks() {
        struct Cache(BTreeMap<Address, Vec<u8>>);
        impl super::super::feed::Accounts for Cache {
            fn data(&self, address: &Address) -> Option<&[u8]> {
                self.0.get(address).map(Vec::as_slice)
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let json =
            std::fs::read_to_string(root.join("snapshots/phoenix-spcx-2026-10-29/exchange.json"))
                .unwrap();
        let reader = PerpReader::new(
            serde_json::from_str(&json).unwrap(),
            "SOL",
            &Pubkey::default(),
        )
        .unwrap()
        .flat_without_account();
        let addresses = reader.addresses();
        let mut retrying = Retrying::default();
        retrying.markets.push(("SOL".into(), reader, None));
        assert!(!retrying.is_empty());
        let mut cache = Cache(BTreeMap::new());
        let mut missing = retrying.missing(&cache);
        missing.sort_unstable();
        let mut wanted = addresses.clone();
        wanted.sort_unstable();
        wanted.dedup();
        assert_eq!(missing, wanted);
        // Half arrive: only the rest is asked for.
        for address in &addresses[..addresses.len() / 2] {
            cache.0.insert(*address, vec![0]);
        }
        let missing = retrying.missing(&cache);
        assert!(!missing.is_empty() && missing.len() < wanted.len());
        assert!(!super::super::retry::all_seen(&cache, &addresses));
        for address in &addresses {
            cache.0.insert(*address, vec![0]);
        }
        assert!(retrying.missing(&cache).is_empty());
        assert!(super::super::retry::all_seen(&cache, &addresses));
    }

    #[test]
    fn a_mandate_gives_the_cap_on_its_market_and_its_drawdown_limit() {
        let mandate = Mandate::perp("phoenix", "SOL", 2.5, 300.0);
        assert_eq!(limits(&mandate, "SOL"), Ok((2.5, 300.0)));
        assert!(
            limits(&mandate, "BTC")
                .unwrap_err()
                .contains("doesn't allow")
        );
    }

    #[test]
    fn the_desired_state_reads_back_as_it_was_written() {
        let state = DesiredState {
            strategies: vec![Stored {
                spec: AddStrategy {
                    name: "carry".into(),
                    component: "/bots/carry.wasm".into(),
                    mandate: Mandate::perp("phoenix", "SOL", 1.0, 100.0),
                    keypair: "/keys/carry.json".into(),
                    exchange: "/data/exchange.json".into(),
                    symbol: "SOL".into(),
                    slots_per_step: 2,
                    run: true,
                    close_on_breach: false,
                    shadow: false,
                    pools: None,
                    family: None,
                    pending: None,
                },
                component_sha256: "ab".into(),
                holds: BTreeMap::from([(Hold::Mandate, "the enforcer: drawdown".into())]),
            }],
        };
        let text = serde_json::to_string(&state).unwrap();
        let back: DesiredState = serde_json::from_str(&text).unwrap();
        assert_eq!(back.strategies.len(), 1);
        assert_eq!(back.strategies[0].spec, state.strategies[0].spec);
        assert_eq!(back.strategies[0].component_sha256, "ab");
        // The enforcer's hold outlives the restart: it comes back paused,
        // whatever `run` said.
        assert_eq!(back.strategies[0].holds, state.strategies[0].holds);
        let life = Lifecycle::restored(back.strategies[0].holds.clone(), 7);
        assert!(life.is_held_by(Hold::Mandate) && !life.is_running());
        // A state written before the holds has none.
        let mut old: serde_json::Value = serde_json::from_str(&text).unwrap();
        old["strategies"][0]
            .as_object_mut()
            .unwrap()
            .remove("holds");
        let old: DesiredState = serde_json::from_value(old).unwrap();
        assert!(old.strategies[0].holds.is_empty());
    }

    fn spec(name: &str) -> AddStrategy {
        AddStrategy {
            name: name.into(),
            component: "/bots/carry.wasm".into(),
            mandate: Mandate::perp("phoenix", "SOL", 1.0, 100.0),
            keypair: "/keys/carry.json".into(),
            exchange: "/data/exchange.json".into(),
            symbol: "SOL".into(),
            slots_per_step: 2,
            run: true,
            close_on_breach: false,
            shadow: false,
            pools: None,
            family: None,
            pending: None,
        }
    }

    /// `spec` on two pools, holding 50 on paper.
    fn on_pools(mut spec: AddStrategy, shadow: bool) -> AddStrategy {
        let pool = |address: &str| -> MarketRef { format!("orca:amm:{address}").parse().unwrap() };
        spec.shadow = shadow;
        spec.pools = Some(Box::new(mtx_core::control::PoolsSpec {
            roundtrip: None,
            inventory: None,
            venues: vec![
                pool("Czfq3xZZDmsdGdUyrNLtRhGc47cXcZtLG4crryfu44zE"),
                pool("Hp53XEtt4S8SvPCXarsLSdGfZBuUr5mMmZmX2DRNXQKp"),
            ],
            paper_base: 50.0,
            trigger_bps: 10.0,
            predict_from_deshred: false,
            bundle: None,
            reactive: None,
        }));
        spec
    }

    #[test]
    fn a_strategy_on_pools_holds_its_paper_wallet_and_only_in_shadow() {
        // A perp's limits are its market's allowance, as ever.
        assert_eq!(spec_limits(&spec("a")), Ok((1.0, 100.0)));
        // On pools: the paper wallet and the mandate's drawdown, whatever
        // the mandate says of the perp.
        assert_eq!(spec_limits(&on_pools(spec("a"), true)), Ok((50.0, 100.0)));
        let refused = spec_limits(&on_pools(spec("a"), false)).unwrap_err();
        assert!(refused.contains("shadow only"), "{refused}");
        let mut one_pool = on_pools(spec("a"), true);
        one_pool.pools.as_mut().unwrap().venues.truncate(1);
        assert!(spec_limits(&one_pool).is_err());
        // The add's check refuses it the same, before anything is read.
        let manager = manager();
        assert_eq!(manager.check_add(&on_pools(spec("a"), true), false), Ok(()));
        let refused = manager
            .check_add(&on_pools(spec("a"), false), false)
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Invalid);
    }

    fn roundtrip_spec(pool_count: usize) -> AddStrategy {
        use mtx_core::{roundtrip::Policy, setup};
        assert!(pool_count <= super::super::roundtrip::POOLS_MAX + 1);
        let mut spec = on_pools(spec("roundtrip"), false);
        spec.mandate.version = mtx_core::mandate::Version::V0_4_0;
        let pools = spec.pools.as_mut().unwrap();
        pools.venues = (0..pool_count)
            .map(|index| {
                let key = Pubkey::new_from_array([u8::try_from(index + 1).unwrap(); 32]);
                format!("raydium:amm:{key}").parse().unwrap()
            })
            .collect();
        pools.roundtrip = Some(Box::new(Policy {
            lookup_tables: vec![],
            submissions_max: 2,
            duration_ms_max: Some(1000),
            input_atoms_max: 100,
            cost_atoms_max: 10,
            profit_atoms_min: 1,
            quote_age_ms_max: 100,
            settlement_mint: None,
            intermediate_mint: None,
            blockhash: Default::default(),
        }));
        let settlement = mtx_kit::protocols::USDC_MINT.to_string();
        spec.mandate.setup = Some(setup::Policy {
            funding_mint: settlement.clone(),
            spend_atoms_max: 10,
            cost_lamports_max: 10,
            native_reserve_lamports: 5,
            slippage_bps_max: 100,
            venues: vec![],
            targets: vec![
                setup::Target {
                    mint: settlement,
                    atoms: 100,
                },
                setup::Target {
                    mint: super::super::roundtrip::WRAPPED_SOL_MINT.to_string(),
                    atoms: 0,
                },
            ],
        });
        spec
    }

    #[test]
    fn roundtrip_add_and_restore_share_the_bounded_pool_universe() {
        let manager = manager();
        let limit = super::super::roundtrip::POOLS_MAX;
        for count in 0..=limit + 1 {
            let spec = roundtrip_spec(count);
            let expected = (2..=limit).contains(&count);
            let added = manager.check_add(&spec, false);
            assert_eq!(added.is_ok(), expected, "add {count}: {added:?}");
            let stored = Stored {
                spec,
                component_sha256: "ab".into(),
                holds: BTreeMap::from([(Hold::Mandate, "test hold".into())]),
            };
            let restored: Stored =
                serde_json::from_str(&serde_json::to_string(&stored).unwrap()).unwrap();
            assert_eq!(restored.holds, stored.holds);
            assert_eq!(
                manager.check_add(&restored.spec, true).is_ok(),
                expected,
                "restore {count}"
            );
        }
        let mut spec = roundtrip_spec(4);
        spec.pools.as_mut().unwrap().venues[1] = spec.pools.as_ref().unwrap().venues[0].clone();
        assert!(manager.check_add(&spec, true).is_err());
        spec = roundtrip_spec(4);
        spec.mandate.setup.as_mut().unwrap().targets[0].atoms = 99;
        assert!(manager.check_add(&spec, true).is_err());
        spec.mandate.setup = None;
        assert!(manager.check_add(&spec, true).is_err());
    }

    #[test]
    fn a_wsol_settled_round_trip_funds_wsol_from_usdc_and_opens_usdc() {
        let wsol = super::super::roundtrip::WRAPPED_SOL_MINT.to_string();
        let usdc = mtx_kit::protocols::USDC_MINT.to_string();
        let wsol_spec = |targets: Vec<(String, u64)>| {
            let mut spec = roundtrip_spec(4);
            let pools = spec.pools.as_mut().unwrap();
            let policy = pools.roundtrip.as_mut().unwrap();
            policy.settlement_mint = Some(wsol.clone());
            policy.intermediate_mint = Some(usdc.clone());
            let ceiling = policy.input_atoms_max;
            let setup = spec.mandate.setup.as_mut().unwrap();
            setup.targets = targets
                .into_iter()
                .map(|(mint, atoms)| mtx_core::setup::Target {
                    mint,
                    // `u64::MAX` stands for "the ceiling".
                    atoms: if atoms == u64::MAX { ceiling } else { atoms },
                })
                .collect();
            spec
        };
        // Funded from USDC: the WSOL ceiling bought, the USDC account kept.
        let spec = wsol_spec(vec![(wsol.clone(), u64::MAX), (usdc.clone(), 1)]);
        assert_eq!(spec.mandate.setup.as_ref().unwrap().funding_mint, usdc);
        assert!(spec_limits(&spec).is_ok(), "{:?}", spec_limits(&spec));
        assert!(
            spec_limits(&wsol_spec(vec![(wsol.clone(), u64::MAX)])).is_err(),
            "no USDC account"
        );
        assert!(
            spec_limits(&wsol_spec(vec![(wsol.clone(), 1), (usdc.clone(), 1)])).is_err(),
            "ceiling unfunded"
        );
    }

    #[test]
    fn inventory_profile_requires_explicit_setup_and_separate_limits() {
        use mtx_core::{control::InventoryProfile, inventory_cycle::Policy, setup};
        let mut spec = on_pools(spec("inventory"), false);
        let settlement = mtx_kit::protocols::USDC_MINT;
        let bridge = super::super::roundtrip::WRAPPED_SOL_MINT;
        let profile = InventoryProfile {
            context_path: None,
            opening: None,
            cycle: Policy {
                wallet: [1; 32],
                inventory_mint: [2; 32],
                settlement_mint: settlement.to_bytes(),
                buy_input_units_max: 100,
                buy_reserved_units_max: 300,
                buy_attempts_max: 3,
                quote_age_ms_max: 1000,
            },
            bridge_mint: bridge.to_bytes(),
            lookup_tables: vec![],
        };
        spec.pools.as_mut().unwrap().inventory = Some(Box::new(profile));
        assert!(spec_limits(&spec).is_err());
        spec.mandate.setup = Some(setup::Policy {
            funding_mint: settlement.to_string(),
            spend_atoms_max: 10,
            cost_lamports_max: 10,
            native_reserve_lamports: 5,
            slippage_bps_max: 100,
            venues: vec![],
            targets: vec![
                setup::Target {
                    mint: settlement.to_string(),
                    atoms: 100,
                },
                setup::Target {
                    mint: bridge.to_string(),
                    atoms: 1,
                },
                setup::Target {
                    mint: Pubkey::new_from_array([2; 32]).to_string(),
                    atoms: 0,
                },
            ],
        });
        assert_eq!(spec_limits(&spec), Ok((50.0, 100.0)));
        let mut invalid = spec.clone();
        invalid.mandate.setup.as_mut().unwrap().targets[0].atoms = 99;
        assert!(spec_limits(&invalid).is_err());
        invalid = spec.clone();
        invalid.mandate.limits.max_drawdown_usd = None;
        assert!(spec_limits(&invalid).is_err());
        invalid = spec.clone();
        invalid
            .pools
            .as_mut()
            .unwrap()
            .inventory
            .as_mut()
            .unwrap()
            .bridge_mint = [9; 32];
        assert!(spec_limits(&invalid).is_err());
        invalid = spec.clone();
        invalid
            .pools
            .as_mut()
            .unwrap()
            .inventory
            .as_mut()
            .unwrap()
            .lookup_tables = vec!["table".into(); 5];
        assert!(spec_limits(&invalid).is_err());
        spec.mandate
            .setup
            .as_mut()
            .unwrap()
            .targets
            .push(setup::Target {
                mint: Pubkey::new_from_array([2; 32]).to_string(),
                atoms: 1,
            });
        assert!(spec_limits(&spec).is_err());
    }

    #[test]
    fn live_rpc_cannot_start_without_risk_configuration() {
        let manager = manager();
        let result = manager.ctx().sends(&spec("test"), Pubkey::default());
        assert!(
            result
                .err()
                .expect("missing risk refused")
                .contains("control.risk")
        );
    }

    #[tokio::test]
    async fn risk_control_reports_and_persists_operator_holds() {
        let mut manager = manager();
        let directory = std::env::temp_dir().join(format!(
            "mtx-risk-control-{}-{}",
            std::process::id(),
            Pubkey::new_unique()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let config = mtx_core::risk::FeeRiskConfig {
            wallet_pending_max: Default::default(),
            exit_reserve: None,
            state: directory.join("risk.json"),
            portfolio_fee_lamports: 10,
            transaction_fee_lamports_max: 10,
            pending_max: 1,
            wallets: [(Pubkey::default().to_string(), 10)].into(),
            strategies: [("synthetic".into(), 10)].into(),
        };
        manager.risk = Ok(Some(
            super::super::risk::Authority::open(config.clone()).unwrap(),
        ));
        assert!(matches!(
            manager.handle(Command::RiskHold { held: true }).await,
            Reply::Ok { .. }
        ));
        let Reply::Risk { risk } = manager.handle(Command::RiskStatus).await else {
            panic!("risk status reply");
        };
        assert!(risk.portfolio.held);
        assert!(risk.strategies["synthetic"].held);
        drop(manager);
        let authority = super::super::risk::Authority::open(config).unwrap();
        assert!(authority.lock().unwrap().status().unwrap().portfolio.held);
    }

    #[test]
    fn failed_tpu_startup_cannot_bypass_the_configured_delivery_policy() {
        let mut manager = manager();
        manager.config.tpu = Some(serde_json::from_str("{}").unwrap());
        let mut strategy = spec("synthetic");
        strategy.shadow = false;
        let error = manager
            .ctx()
            .sends(&strategy, Pubkey::default())
            .err()
            .expect("refused");
        assert!(error.contains("TPU delivery is unavailable"), "{error}");
    }

    fn manager() -> Manager {
        let directory = std::env::temp_dir().join(format!(
            "mtx-control-{}",
            solana_signer::Signer::pubkey(&solana_keypair::Keypair::new())
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let config: ControlConfig = serde_json::from_value(serde_json::json!({
            "socket": "/nonexistent/control.sock",
            "state": directory.join("strategies.json"),
            "rpc_url": "http://127.0.0.1:1",
            "logs": "/nonexistent/logs",
        }))
        .unwrap();
        let (_, receiver) = super::super::feed::channel(Arc::default());
        let shared = Shared {
            cache: Arc::default(),
            watch: Arc::default(),
            progress: receiver.progress(),
            events: super::super::events::Events::default(),
            blockhash: Arc::default(),
            readings: Arc::default(),
            references: Arc::default(),
            pending: Arc::default(),
        };
        Manager::new(config, shared, None)
    }

    /// A strategy with no component: what a command does to its life is
    /// all there is to see.
    #[test]
    fn a_settlement_drawdown_is_valued_in_sol_or_at_par_and_nothing_else() {
        let sol = mtx_core::results::WRAPPED_SOL;
        assert_eq!(drawdown_usd(sol, 50_000_000, 60.0), Some(3.0));
        assert_eq!(drawdown_usd(sol, 1, f64::NAN), None);
        assert_eq!(drawdown_usd(sol, 1, 0.0), None);
        assert_eq!(drawdown_usd(STABLE_MINTS[0], 2_500_000, 60.0), Some(2.5));
        assert_eq!(
            drawdown_usd("Other1111111111111111111111111111111111111", 9, 1.0),
            None
        );
    }

    #[test]
    fn settlement_comes_from_the_round_trip_then_the_numeraire() {
        let mut pooled = roundtrip_spec(2);
        assert_eq!(settlement_mint(&pooled).as_deref(), Some(STABLE_MINTS[0]));
        pooled
            .pools
            .as_mut()
            .unwrap()
            .roundtrip
            .as_mut()
            .unwrap()
            .settlement_mint = Some(mtx_core::results::WRAPPED_SOL.into());
        assert_eq!(
            settlement_mint(&pooled).as_deref(),
            Some(mtx_core::results::WRAPPED_SOL)
        );
        assert_eq!(settlement_mint(&spec("plain")), None);
    }

    fn idle(name: &str, run: bool) -> Strategy {
        let keypair = Keypair::new();
        let mut stats = Stats::added();
        stats.life = Lifecycle::added(run, 0);
        Strategy {
            _balances: None,
            setup_cancelled: Arc::new(AtomicBool::new(false)),
            setup_interrupt: watch::channel(false).0,
            spec: AddStrategy {
                run,
                shadow: true,
                ..spec(name)
            },
            component_sha256: "ab".into(),
            authority: solana_signer::Signer::pubkey(&keypair),
            keypair: Arc::new(keypair),
            reader: None,
            pools: None,
            fresh: None,
            slot: Arc::default(),
            cap: 1.0,
            max_drawdown: 100.0,
            inner: Arc::new(tokio::sync::Mutex::new(Inner {
                bot: None,
                k: 0,
                observed: Observed::default(),
                tape: None,
                pool_reads: None,
            })),
            stats: Arc::new(Mutex::new(stats)),
            wake: None,
            funding_slot: Arc::new(AtomicU64::new(0)),
        }
    }

    /// A legacy Whirlpool `swap` of one atom through `pool`, seen before
    /// replay in `slot`.
    fn deshredded_swap(pool: Pubkey, slot: u64, mark: u8) -> mtx_core::feed::DeshredTransaction {
        let mut data = vec![0xf8, 0xc6, 0x9e, 0x91, 0xe1, 0x75, 0x87, 0xc8];
        data.extend_from_slice(&1_u64.to_le_bytes());
        data.extend_from_slice(&0_u64.to_le_bytes());
        data.extend_from_slice(&0_u128.to_le_bytes());
        data.extend_from_slice(&[1, 1]);
        mtx_core::feed::DeshredTransaction {
            slot,
            signature: [mark; 64],
            account_keys: vec![
                [1; 32],
                [2; 32],
                pool.to_bytes(),
                mtx_kit::protocols::orca::whirlpool::PROGRAM_ID.to_bytes(),
            ],
            instructions: vec![mtx_core::feed::CompiledInstruction {
                program: 3,
                accounts: vec![0, 1, 2],
                data,
            }],
            shreds: None,
            stamps: None,
        }
    }

    fn waking_on(pool: Pubkey) -> Option<Wake> {
        Some(Wake {
            spec: super::super::pending::WakeSpec {
                kinds: vec![mtx_core::pending::IntentKind::Swap],
                accounts: vec![pool.to_bytes()],
            },
            filter: Arc::new(super::super::pending::DeclaredIntents),
            budget: Mutex::new((0, 0)),
        })
    }

    #[tokio::test]
    async fn a_pending_intent_wakes_only_the_strategies_that_declared_it_and_boundedly() {
        let pool = Pubkey::new_unique();
        let mut manager = running(&[
            ("woken", true),
            ("held", false),
            ("banked", true),
            ("elsewhere", true),
        ]);
        for name in ["woken", "held"] {
            manager.strategies.get_mut(name).unwrap().wake = waking_on(pool);
        }
        manager.strategies.get_mut("elsewhere").unwrap().wake = waking_on(Pubkey::new_unique());
        manager.slot = 100;
        let deshreds = &manager.shared.watch.clone().deshreds;
        // The first read starts the cursor: nothing from before.
        deshreds.push(deshredded_swap(pool, 101, 1));
        manager.wake_on_pending();
        let budget = |manager: &Manager, name: &str| {
            *lock(&manager.strategies[name].wake.as_ref().unwrap().budget)
        };
        assert_eq!(budget(&manager, "woken"), (0, 0));
        // A swap of a slot the banked read replayed is no news.
        deshreds.push(deshredded_swap(pool, 99, 2));
        manager.wake_on_pending();
        assert_eq!(budget(&manager, "woken"), (0, 0));
        let due = lock(&manager.strategies["woken"].stats).due;
        for (wakes, mark) in [(1, 3), (2, 4), (2, 5)] {
            deshreds.push(deshredded_swap(pool, 101, mark));
            manager.wake_on_pending();
            // The component isn't locked by a step: no bot, the task ends.
            tokio::task::yield_now().await;
            assert_eq!(
                budget(&manager, "woken"),
                (101, wakes),
                "at most {} a slot",
                super::super::pending::PENDING_WAKES_PER_SLOT_MAX
            );
        }
        assert_eq!(budget(&manager, "held"), (0, 0), "held: never woken");
        assert_eq!(budget(&manager, "elsewhere"), (0, 0), "another account");
        assert!(manager.strategies["banked"].wake.is_none());
        // A new slot has its own wakes; the banked schedule never moved.
        deshreds.push(deshredded_swap(pool, 102, 6));
        manager.wake_on_pending();
        assert_eq!(budget(&manager, "woken"), (102, 1));
        assert_eq!(lock(&manager.strategies["woken"].stats).due, due);
    }

    #[test]
    fn an_add_declaring_pending_intents_is_checked() {
        let manager = manager();
        let declared = |accounts: Vec<String>, filter: Option<&str>| AddStrategy {
            pending: Some(Box::new(mtx_core::pending::PendingSpec {
                wake_on: vec![mtx_core::pending::IntentKind::Swap],
                accounts,
                filter: filter.map(str::to_string),
            })),
            ..spec("p")
        };
        assert!(
            manager
                .check_add(&declared(Vec::new(), None), false)
                .is_err()
        );
        let pool = Pubkey::new_unique().to_string();
        assert!(
            manager
                .check_add(&declared(vec![pool.clone()], None), false)
                .is_ok()
        );
        let ctx = manager.ctx();
        assert!(
            ctx.prepare_wake(&declared(vec!["nope".into()], None))
                .is_err()
        );
        assert!(
            ctx.prepare_wake(&declared(vec![pool.clone()], Some("theirs")))
                .is_err()
        );
        let wake = ctx
            .prepare_wake(&declared(vec![pool.clone()], None))
            .unwrap()
            .expect("declared");
        assert!(manager.shared.watch.has(&wake.spec.accounts[0]), "watched");
        assert!(ctx.prepare_wake(&spec("plain")).unwrap().is_none());
    }

    fn running(names: &[(&str, bool)]) -> Manager {
        let mut manager = manager();
        for (name, run) in names {
            manager.strategies.insert((*name).into(), idle(name, *run));
        }
        manager
    }

    fn state(manager: &Manager, name: &str) -> StrategyState {
        lock(&manager.strategies[name].stats).life.state()
    }

    fn holds(manager: &Manager, name: &str) -> Vec<Hold> {
        match state(manager, name) {
            StrategyState::Paused { holds, .. } => holds,
            other => panic!("{name} is {other:?}"),
        }
    }

    #[tokio::test]
    async fn pause_interrupts_setup_without_waiting_for_the_network_deadline() {
        let mut manager = manager();
        let strategy = idle("setup-pause", false);
        {
            let mut stats = lock(&strategy.stats);
            stats.life.hold(Hold::Setup, "deployment setup", 1);
            stats.setup_running = true;
        }
        let (started, waiting) = oneshot::channel();
        let worker = Manager::spawn_setup(&strategy, async move {
            started.send(()).expect("test is waiting for setup");
            std::future::pending().await
        });
        manager.strategies.insert("setup-pause".into(), strategy);
        // This is a deadline for a local cancellation, not a sleep-based race.
        let deadline = std::time::Duration::from_secs(1);
        tokio::time::timeout(deadline, waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(deadline, manager.resume("setup-pause"))
                .await
                .unwrap()
                .is_err()
        );
        tokio::time::timeout(
            deadline,
            manager.hold("setup-pause", Hold::Operator, OnPause::Keep, "pause".into()),
        )
        .await
        .unwrap()
        .unwrap();
        tokio::time::timeout(deadline, worker)
            .await
            .unwrap()
            .unwrap();
        let strategy = manager.get("setup-pause").unwrap();
        {
            let stats = lock(&strategy.stats);
            assert!(!stats.setup_running);
            assert!(stats.life.is_held_by(Hold::Setup));
            assert!(stats.life.is_held_by(Hold::Operator));
        }
        assert!(strategy.setup_cancelled.load(Ordering::Acquire));
        // A new worker starts from a new version, not an old cancellation permit.
        strategy.setup_interrupt.send_replace(false);
        let (started, waiting) = oneshot::channel();
        let replacement = Manager::spawn_setup(strategy, async move {
            started.send(()).expect("test is waiting for replacement");
            Ok(mtx_core::setup::Status::Checking)
        });
        tokio::time::timeout(deadline, waiting)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(deadline, replacement)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_cancelled_queued_setup_cannot_replace_a_new_mandates_result() {
        let strategy = idle("setup-generation", false);
        let old = Manager::spawn_setup(&strategy, async {
            panic!("an interrupted queued worker must never run");
        });
        strategy.interrupt_setup();
        strategy.invalidate_setup_result().unwrap();
        strategy.setup_interrupt.send_replace(false);
        let (started, waiting) = oneshot::channel();
        let new = Manager::spawn_setup(&strategy, async move {
            started.send(()).expect("waiting for the new worker");
            Ok(mtx_core::setup::Status::Checking)
        });
        tokio::time::timeout(std::time::Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), old)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), new)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            lock(&strategy.stats).setup_result,
            Some(mtx_core::setup::Status::Checking)
        ));
    }

    #[tokio::test]
    async fn asynchronous_add_cannot_enter_a_wallet_held_for_setup() {
        let mut manager = manager();
        let mut preparing = idle("preparing", true);
        preparing.spec.shadow = false;
        lock(&preparing.stats)
            .life
            .hold(Hold::Setup, "preparing inventory", 0);
        let mut incoming = idle("late", true);
        incoming.spec.shadow = false;
        incoming.authority = preparing.authority;
        // Both preparations completed before either was published.
        for (strategy, accepted) in [(preparing, true), (incoming, false)] {
            let (reply, receiver) = oneshot::channel();
            manager.finish_add(Prepared {
                spec: strategy.spec.clone(),
                outcome: Ok(strategy),
                reply,
            });
            assert_eq!(
                matches!(receiver.await.unwrap(), Reply::Ok { .. }),
                accepted
            );
        }
        assert_eq!(manager.strategies.len(), 1);
        assert!(!manager.strategies.contains_key("late"));
        assert_eq!(holds(&manager, "preparing"), [Hold::Setup]);
    }

    #[test]
    fn setup_wallet_exclusivity_is_symmetric_and_ends_with_the_hold() {
        let mut manager = manager();
        let mut existing = idle("existing", true);
        existing.spec.shadow = false;
        let mut incoming = idle("incoming", true);
        incoming.spec.shadow = false;
        incoming.authority = existing.authority;
        manager.strategies.insert("existing".into(), existing);
        assert!(manager.check_setup_wallet(&incoming).is_ok());
        lock(&incoming.stats).life.hold(Hold::Setup, "setup", 0);
        assert!(manager.check_setup_wallet(&incoming).is_err());
        incoming.spec.shadow = true;
        assert!(manager.check_setup_wallet(&incoming).is_ok());
        incoming.spec.shadow = false;
        lock(&incoming.stats).life.lift(Hold::Setup, 1);
        let existing = &manager.strategies["existing"];
        lock(&existing.stats).life.hold(Hold::Setup, "setup", 0);
        assert!(manager.check_setup_wallet(&incoming).is_err());
        incoming.authority = Pubkey::new_unique();
        assert!(manager.check_setup_wallet(&incoming).is_ok());
        incoming.authority = existing.authority;
        lock(&existing.stats).life.lift(Hold::Setup, 1);
        assert!(manager.check_setup_wallet(&incoming).is_ok());
    }

    #[tokio::test]
    async fn spec_answers_what_was_added_with_the_operator_s_pause_as_run() {
        let mut manager = running(&[("a", true), ("c", false)]);
        for (name, runs) in [("a", true), ("c", false)] {
            let Reply::Spec {
                strategy,
                component_sha256,
            } = manager.handle(Command::Spec { name: name.into() }).await
            else {
                panic!("spec answers a spec");
            };
            assert_eq!(strategy.name, name);
            assert_eq!(strategy.run, runs, "{name}");
            assert_eq!(component_sha256, manager.strategies[name].component_sha256);
        }
        let Reply::Error { error } = manager
            .handle(Command::Spec {
                name: "nobody".into(),
            })
            .await
        else {
            panic!("an unknown name is refused");
        };
        assert_eq!(error.code, ErrorCode::UnknownStrategy);
    }

    #[tokio::test]
    async fn the_kill_switch_holds_every_strategy_and_a_resume_takes_it_back() {
        let mut manager = running(&[("a", true), ("b", true), ("c", false)]);
        assert_eq!(manager.kill().await, Ok(()));
        assert_eq!(holds(&manager, "a"), [Hold::Kill]);
        assert_eq!(holds(&manager, "b"), [Hold::Kill]);
        // The one a person had paused is held by both.
        assert_eq!(holds(&manager, "c"), [Hold::Operator, Hold::Kill]);
        // One by its name, then all of them: a resume is a person's will,
        // and takes back the kill switch and their own pause.
        assert_eq!(manager.resume("a").await, Ok(()));
        assert_eq!(state(&manager, "a"), StrategyState::Running);
        assert_eq!(holds(&manager, "b"), [Hold::Kill]);
        assert_eq!(manager.each(None, Manager::resume).await, Ok(()));
        for name in ["a", "b", "c"] {
            assert_eq!(state(&manager, name), StrategyState::Running, "{name}");
        }
    }

    #[tokio::test]
    async fn a_resume_doesn_t_talk_the_enforcer_out_of_a_breach() {
        let mut manager = running(&[("breached", true), ("fine", true)]);
        // The enforcer saw a drawdown past the mandate's 100, and paused it.
        {
            let strategy = &manager.strategies["breached"];
            strategy.inner.lock().await.observed.max_drawdown_usd = 150.0;
            lock(&strategy.stats)
                .life
                .hold(Hold::Mandate, "the enforcer: drawdown", 1);
        }
        manager.kill().await.unwrap();
        let refused = manager.resume("breached").await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::Held);
        assert!(refused.error.contains("new mandate"), "{}", refused.error);
        // The kill switch went; the enforcer's hold stands.
        assert_eq!(holds(&manager, "breached"), [Hold::Mandate]);
        // Every strategy resumed: the one that can runs, the other is told.
        manager.kill().await.unwrap();
        let refused = manager.each(None, Manager::resume).await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::Held);
        assert!(refused.error.starts_with("breached: "), "{}", refused.error);
        assert_eq!(state(&manager, "fine"), StrategyState::Running);
        assert_eq!(holds(&manager, "breached"), [Hold::Mandate]);
        // What was observed no longer breaks it: it runs.
        manager.strategies["breached"]
            .inner
            .lock()
            .await
            .observed
            .max_drawdown_usd = 0.0;
        assert_eq!(manager.resume("breached").await, Ok(()));
        assert_eq!(state(&manager, "breached"), StrategyState::Running);
    }

    #[tokio::test]
    async fn a_command_to_every_strategy_reaches_them_all_whatever_one_answers() {
        let mut manager = running(&[("a", true), ("b", true), ("c", true)]);
        let done = manager
            .each(None, |m, name| async move {
                m.hold(name, Hold::Operator, OnPause::Keep, "paused".into())
                    .await?;
                match name {
                    "a" | "b" => Err(ControlError::new(
                        ErrorCode::OrdersNotCancelled,
                        "an order rests",
                    )),
                    _ => Ok(()),
                }
            })
            .await;
        let failed = done.unwrap_err();
        assert_eq!(failed.code, ErrorCode::OrdersNotCancelled);
        assert_eq!(failed.error, "a: an order rests; b: an order rests");
        for name in ["a", "b", "c"] {
            assert_eq!(holds(&manager, name), [Hold::Operator], "{name}");
        }
    }

    #[tokio::test]
    async fn what_the_enforcer_paused_is_written_down_and_comes_back_paused() {
        let dir = std::env::temp_dir().join(format!("mtx-holds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut manager = running(&[("a", true), ("b", false)]);
        manager.config.state = dir.join("strategies.json");
        lock(&manager.strategies["a"].stats)
            .life
            .hold(Hold::Mandate, "the enforcer: drawdown", 1);
        lock(&manager.strategies["a"].stats)
            .life
            .hold(Hold::Feed, "the feed is behind", 2);
        manager.persist().unwrap();
        let text = std::fs::read_to_string(&manager.config.state).unwrap();
        let kept: DesiredState = serde_json::from_str(&text).unwrap();
        let of = |name: &str| {
            kept.strategies
                .iter()
                .find(|stored| stored.spec.name == name)
                .unwrap()
        };
        // The breach is kept, with its reason; the stale feed is not: the
        // next process judges its own.
        assert_eq!(
            of("a").holds,
            BTreeMap::from([(Hold::Mandate, "the enforcer: drawdown".to_string())])
        );
        assert!(Lifecycle::restored(of("a").holds.clone(), 9).is_held_by(Hold::Mandate));
        // What a runtime older than the holds reads: whether the operator
        // holds it.
        assert!(of("a").spec.run && !of("b").spec.run);
        assert_eq!(
            of("b").holds.keys().copied().collect::<Vec<_>>(),
            [Hold::Operator]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A strategy held because it couldn't be restored still takes a place:
    /// the desired state never holds more than a restart brings back.
    #[test]
    fn held_strategies_count_against_the_bound() {
        let mut manager = manager();
        assert_eq!(manager.check_add(&spec("new"), false), Ok(()));
        manager.held = (0..STRATEGIES_MAX)
            .map(|n| {
                let stored = Stored {
                    spec: spec(&format!("held-{n}")),
                    component_sha256: "ab".into(),
                    holds: BTreeMap::new(),
                };
                (stored, Some("not restored".into()))
            })
            .collect();
        let refused = manager.check_add(&spec("new"), false).unwrap_err();
        assert_eq!(refused.code, ErrorCode::TooMany);
        manager.held.pop();
        assert_eq!(manager.check_add(&spec("new"), false), Ok(()));
        // A held name is taken, unless it is the one being restored.
        let taken = manager.check_add(&spec("held-0"), false).unwrap_err();
        assert_eq!(taken.code, ErrorCode::Exists);
    }

    /// A family is a label a page shows: text, and short. A held strategy
    /// tells it back, with the code it would run.
    #[test]
    fn a_family_is_a_short_label_the_status_gives_back() {
        let manager = manager();
        let named = |family: &str| AddStrategy {
            family: Some(family.into()),
            ..spec("new")
        };
        assert_eq!(manager.check_add(&named("book-maker"), false), Ok(()));
        let longest = "f".repeat(mtx_core::control::FAMILY_BYTES_MAX);
        assert_eq!(manager.check_add(&named(&longest), false), Ok(()));
        for bad in ["", "two\nlines", &format!("{longest}f")] {
            let refused = manager.check_add(&named(bad), false).unwrap_err();
            assert_eq!(refused.code, ErrorCode::Invalid, "{bad:?}");
        }
        let stored = Stored {
            spec: named("book-maker"),
            component_sha256: "ab".into(),
            holds: BTreeMap::new(),
        };
        let status = held_status(&stored, &None);
        assert_eq!(status.family.as_deref(), Some("book-maker"));
        assert_eq!(status.component.as_deref(), Some("ab"));
    }

    #[test]
    fn a_strategy_s_next_step_is_after_this_one_whatever_its_period() {
        assert_eq!(next_due(100, 2), 102);
        assert_eq!(next_due(100, u64::MAX), u64::MAX);
        assert!(next_due(u64::MAX - 1, 5) > u64::MAX - 1);
    }

    /// A name is a file name in the logs directory, never a path out of it.
    #[test]
    fn a_strategy_s_name_names_no_path() {
        let manager = manager();
        for name in ["carry", "maker-1", "my bot", "SOL.v2"] {
            assert_eq!(manager.check_add(&spec(name), false), Ok(()), "{name}");
        }
        let long = "x".repeat(STRATEGY_NAME_BYTES_MAX + 1);
        for name in [
            "", ".", "..", "../state", "/tmp/x", "a/b", "a\\b", "a\0b", &long,
        ] {
            let refused = manager.check_add(&spec(name), false).unwrap_err();
            assert_eq!(refused.code, ErrorCode::Invalid, "{name:?}");
        }
    }

    #[tokio::test]
    async fn live_kill_without_a_seat_retains_hold_and_reports_unknown_cancellation() {
        let mut manager = running(&[("synthetic", true)]);
        manager.strategies.get_mut("synthetic").unwrap().spec.shadow = false;
        let error = manager.kill().await.unwrap_err();
        assert_eq!(error.code, ErrorCode::OrdersNotCancelled);
        assert_eq!(holds(&manager, "synthetic"), [Hold::Kill]);
        let persisted: DesiredState =
            serde_json::from_slice(&std::fs::read(&manager.config.state).unwrap()).unwrap();
        let restored = Lifecycle::restored(persisted.strategies[0].holds.clone(), 1);
        assert!(restored.is_held_by(Hold::Kill));
    }

    #[tokio::test]
    async fn kill_closes_the_fee_gate_even_when_cancellation_cannot_complete() {
        let mut manager = running(&[("synthetic", true)]);
        manager.strategies.get_mut("synthetic").unwrap().spec.shadow = false;
        let config = mtx_core::risk::FeeRiskConfig {
            wallet_pending_max: Default::default(),
            state: manager.config.state.with_file_name("risk.json"),
            portfolio_fee_lamports: 10,
            transaction_fee_lamports_max: 1,
            pending_max: 4,
            exit_reserve: None,
            wallets: [(Pubkey::default().to_string(), 10)].into(),
            strategies: [("synthetic".into(), 10)].into(),
        };
        let authority = super::super::risk::Authority::open(config.clone()).unwrap();
        manager.risk = Ok(Some(authority.clone()));
        assert!(manager.kill().await.is_err());
        assert!(authority.lock().unwrap().status().unwrap().portfolio.held);
        drop(manager);
        drop(authority);
        let restarted = super::super::risk::Authority::open(config).unwrap();
        assert!(restarted.lock().unwrap().status().unwrap().portfolio.held);
    }

    #[tokio::test]
    async fn live_breach_hold_survives_without_a_lifecycle_save() {
        let manager = running(&[("synthetic", true)]);
        let config = mtx_core::risk::FeeRiskConfig {
            wallet_pending_max: Default::default(),
            state: manager.config.state.with_file_name("breach-risk.json"),
            portfolio_fee_lamports: 10,
            transaction_fee_lamports_max: 1,
            pending_max: 4,
            exit_reserve: None,
            wallets: [(Pubkey::default().to_string(), 10)].into(),
            strategies: [("synthetic".into(), 10)].into(),
        };
        let authority = super::super::risk::Authority::open(config.clone()).unwrap();
        let risk = Ok(Some(authority.clone()));
        hold_for_breach(&risk, true).unwrap();
        assert!(!authority.lock().unwrap().status().unwrap().portfolio.held);
        hold_for_breach(&risk, false).unwrap();
        assert!(authority.lock().unwrap().status().unwrap().portfolio.held);
        drop(risk);
        drop(authority);
        let restarted = super::super::risk::Authority::open(config).unwrap();
        assert!(restarted.lock().unwrap().status().unwrap().portfolio.held);
    }

    #[test]
    fn live_breach_requires_an_available_authority_but_shadow_does_not() {
        assert!(hold_for_breach(&Ok(None), false).is_err());
        assert!(hold_for_breach(&Err("storage failed".into()), false).is_err());
        assert!(hold_for_breach(&Ok(None), true).is_ok());
    }

    #[tokio::test]
    async fn failed_hold_persistence_is_reported_without_resuming_memory_state() {
        let mut manager = running(&[("synthetic", true)]);
        // A directory cannot be replaced by the state file's atomic rename.
        std::fs::create_dir(&manager.config.state).unwrap();
        let error = manager.kill().await.unwrap_err();
        assert_eq!(error.code, ErrorCode::NotPersisted);
        assert_eq!(holds(&manager, "synthetic"), [Hold::Kill]);
    }

    #[test]
    fn cancels_that_failed_say_which() {
        assert_eq!(cancelled(Vec::new()), Ok(()));
        let error = cancelled(vec!["phoenix:perp:SOL: refused".into()]).unwrap_err();
        assert_eq!(error.code, ErrorCode::OrdersNotCancelled);
        assert!(error.error.contains("phoenix:perp:SOL"), "{error}");
    }

    #[test]
    fn a_step_s_stages_fit_in_its_total() {
        let notified = std::time::Instant::now();
        let applied = notified + std::time::Duration::from_micros(300);
        let woke = applied + std::time::Duration::from_micros(200);
        let ended = woke + std::time::Duration::from_micros(2_000);
        let clock = SlotClock {
            slot: 9,
            first_shred: None,
            first_shred_source: None,
            completed: None,
            notified: Some(notified),
            first_deshred: None,
            applied: Some(applied),
        };
        let turn = TurnTimings {
            read_us: 100,
            call_us: 1_200,
            send_us: 600,
        };
        let timings = step_timings(Some(clock), woke, (50, 0), turn, ended);
        assert_eq!(
            (timings.feed_us, timings.wake_us, timings.total_us),
            (300, 200, 2_500)
        );
        assert_eq!(
            (timings.read_us, timings.call_us, timings.send_us),
            (100, 1_200, 600)
        );
        // A slot the clocks no longer keep: the step is timed from its wake.
        let timings = step_timings(None, woke, (0, 0), turn, ended);
        assert_eq!(
            (timings.feed_us, timings.wake_us, timings.total_us),
            (0, 0, 2_000)
        );
    }

    #[test]
    fn a_step_s_arrival_counts_from_its_slot_s_first_shred() {
        let start = std::time::Instant::now();
        let at = |ms: u64| start + std::time::Duration::from_millis(ms);
        let clock = SlotClock {
            slot: 100,
            first_shred: Some(at(0)),
            first_shred_source: Some(0),
            completed: Some(at(380)),
            notified: Some(at(450)),
            first_deshred: Some(at(400)),
            applied: Some(at(451)),
        };
        let tip = ShredTip {
            slot: 102,
            at: at(700),
        };
        let arrival = slot_arrival(100, Some(clock), Some(tip), at(760));
        assert_eq!(
            arrival,
            SlotArrival {
                shreds_us: 380_000,
                bank_us: 450_000,
                reaction_us: 760_000,
                deshred_us: 400_000,
                tip_slot: 102,
                tip_lead_slots: 2,
                tip_age_us: 60_000,
            }
        );
    }

    #[test]
    fn an_arrival_the_validator_did_not_report_is_zero() {
        let now = std::time::Instant::now();
        // An older validator: banked statuses only, no shreds, no tip.
        let clock = SlotClock {
            slot: 100,
            first_shred: None,
            first_shred_source: None,
            completed: None,
            notified: Some(now),
            first_deshred: None,
            applied: Some(now),
        };
        assert_eq!(
            slot_arrival(100, Some(clock), None, now),
            SlotArrival::default()
        );
        assert_eq!(slot_arrival(100, None, None, now), SlotArrival::default());
        // A tip behind the step (a fork switch) is no lead, never a wrap.
        let behind = ShredTip { slot: 90, at: now };
        assert_eq!(slot_arrival(100, None, Some(behind), now).tip_lead_slots, 0);
    }

    fn restored(name: &str, operator_paused: bool) -> Strategy {
        let strategy = idle(name, true);
        {
            let mut stats = lock(&strategy.stats);
            stats.life = Lifecycle::added(true, 1);
            if operator_paused {
                stats.life.hold(Hold::Operator, "paused", 1);
            }
            stats.life.hold(
                Hold::Setup,
                "verifying deployment inventory after a restart",
                1,
            );
            stats.reverify_setup_until = Some(100);
        }
        strategy
    }

    #[test]
    fn a_restored_setup_resumes_only_on_fresh_proof() {
        use mtx_core::setup::Status;
        let ready = Status::Ready {
            slot: 5,
            observed_ms: 1,
        };
        let funding = Status::FundingRequired {
            deficits: vec![],
            native_deficit_lamports: 1,
        };
        let stale = Status::Blocked {
            why: "setup needs fresh finalized wallet inventory".into(),
        };
        assert_eq!(
            judge_restored_setup(Some(&ready), 10, 100),
            RestoredSetup::Resume
        );
        assert!(matches!(
            judge_restored_setup(Some(&funding), 10, 100),
            RestoredSetup::Hold(why) if why.contains("funding required")
        ));
        // Stale inventory is waited out until the deadline, then held.
        assert_eq!(
            judge_restored_setup(Some(&stale), 100, 100),
            RestoredSetup::Wait
        );
        assert!(matches!(
            judge_restored_setup(Some(&stale), 101, 100),
            RestoredSetup::Hold(why) if why.contains("fresh finalized wallet inventory")
        ));
        assert_eq!(
            judge_restored_setup(Some(&Status::Checking), 50, 100),
            RestoredSetup::Wait
        );
    }

    #[test]
    fn a_restored_strategy_whose_setup_holds_runs_again() {
        let manager = manager();
        let strategy = restored("restored-ready", false);
        assert!(apply_restored_setup(
            &manager.shared.events,
            "restored-ready",
            &strategy,
            RestoredSetup::Resume,
            42,
        ));
        let stats = lock(&strategy.stats);
        assert!(stats.life.is_running());
        assert_eq!(stats.due, 42);
        assert!(stats.reverify_setup_until.is_none());
    }

    #[test]
    fn a_restored_strategy_whose_inventory_changed_stays_held() {
        let manager = manager();
        let strategy = restored("restored-short", false);
        let why = "after a restart its inventory no longer satisfies its setup: funding required";
        assert!(apply_restored_setup(
            &manager.shared.events,
            "restored-short",
            &strategy,
            RestoredSetup::Hold(why.into()),
            42,
        ));
        let stats = lock(&strategy.stats);
        assert!(stats.life.is_held_by(Hold::Setup));
        assert!(!stats.life.is_running());
        assert!(
            stats.reverify_setup_until.is_none(),
            "an operator decides from here"
        );
    }

    #[test]
    fn an_operator_pause_survives_a_restored_setup() {
        let manager = manager();
        let strategy = restored("restored-paused", true);
        apply_restored_setup(
            &manager.shared.events,
            "restored-paused",
            &strategy,
            RestoredSetup::Resume,
            42,
        );
        let stats = lock(&strategy.stats);
        assert!(!stats.life.is_held_by(Hold::Setup));
        assert!(stats.life.is_held_by(Hold::Operator));
        assert!(!stats.life.is_running());
    }

    #[test]
    fn waiting_changes_nothing() {
        let manager = manager();
        let strategy = restored("restored-waiting", false);
        assert!(!apply_restored_setup(
            &manager.shared.events,
            "restored-waiting",
            &strategy,
            RestoredSetup::Wait,
            42,
        ));
        let stats = lock(&strategy.stats);
        assert!(stats.life.is_held_by(Hold::Setup));
        assert_eq!(stats.reverify_setup_until, Some(100));
    }
}
