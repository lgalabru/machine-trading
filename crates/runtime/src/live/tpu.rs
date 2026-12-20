//! Sending straight to the leaders (`docs/rfd/0004`, step 5): a strategy's
//! transactions go over QUIC to the TPU of the current leader and the next
//! ones, with no RPC hop.
//!
//! Anza's `solana-tpu-client-next` holds the connections: it connects to
//! the next leaders ahead of their slots to reduce cold handshakes, and with a staked identity its certificate gets the stake's
//! share of the leaders' streams. Who leads comes from two places: the
//! slot from the feed (the geyser's `FirstShredReceived` and `Completed`,
//! as the client expects), and the epoch's schedule and the cluster's TPU
//! addresses from the node's own RPC, once an epoch and every few minutes,
//! off the hot path.
//!
//! [`TpuChainClient`] is the chain a strategy's desk trades through: its
//! reads go to the node's RPC as before, its sends to the TPU. A send the
//! TPU client can't take (no leader connection yet) goes through the RPC.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU16, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use base64::Engine;
use futures_util::{Stream, StreamExt};
use mtx_core::{
    delivery::{Trace, Transport},
    feed::SlotStatus,
};
use mtx_kit::chain::{
    ChainClient, ChainError, RpcChainClient, SimulationOutcome, TransactionSummary,
};
use serde::Deserialize;
use solana_account::Account;
use solana_commitment_config::CommitmentConfig;
use solana_pubkey::Pubkey;
use solana_tpu_client_next::{
    ClientBuilder, TransactionSender,
    client_builder::Client,
    node_address_service::{LeaderTpuCacheServiceConfig, NodeAddressService, SlotEvent},
};
use solana_transaction::{Hash, Signature, versioned::VersionedTransaction};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    delivery::{Delivery, DeliveryConfig, Fate, Observation, watch},
    routes::{
        BundleRoute, EndpointRoute, NodeRpcRoute, RouteContext, RouteSet, SignedWire, TpuRoute,
        TransactionRoute,
    },
    sender::{self, Accepted, Followup, Outgoing, OutgoingCore, RoutePlan, RoutePolicy},
};

/// How the runtime sends: the `tpu` member of its `control` configuration.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TpuConfig {
    /// The keypair whose stake the sends carry: the validator's identity,
    /// whose path the operator gives, since the geyser interface doesn't.
    /// Without it the sends are an unstaked peer's, the first a loaded
    /// leader drops.
    #[serde(default)]
    pub identity: Option<PathBuf>,
    /// How many leaders each transaction goes to: the current one and the
    /// next.
    #[serde(default = "default_fanout")]
    pub fanout: usize,
    /// Have the node simulate each transaction before it is sent, and send
    /// nothing that would fail. Off by default: a round trip to the node on
    /// every order, against the fee of a transaction that fails on chain
    /// (5,000 lamports), which a post-only order that came too late is.
    #[serde(default)]
    pub preflight: bool,
    /// Recovery bounds, shared by hosted sends and confirmations.
    #[serde(default)]
    pub delivery: DeliveryConfig,
    /// Background metadata discovery, independent of blockhash freshness.
    #[serde(default)]
    pub leader_discovery: super::leaders::DiscoveryConfig,
    /// Independent sendTransaction endpoint. Status reads retain the primary RPC.
    #[serde(default)]
    pub submission_rpc_url: Option<String>,
    /// Opt-in Jito sendTransaction endpoint; never inserts a tip or rebuilds bytes.
    #[serde(default)]
    pub jito_submission_url: Option<String>,
    /// Opt-in Harmonic block-engine bundle endpoint (`/api/v1/bundles`): the
    /// `harmonic_bundle` route, a one-transaction bundle its builder drops if
    /// it reverts. The bid is the transaction's priority fee; no tip is added.
    #[serde(default)]
    pub harmonic_bundle_url: Option<String>,
    /// Opt-in Jito block-engine bundle endpoint (`/api/v1/bundles`): the
    /// `jito_bundle` route, the only one a round trip that tips a Jito tip
    /// account takes (`pools.bundle`). Never a route of a plan: an untipped
    /// bundle loses every auction.
    #[serde(default)]
    pub jito_bundle_url: Option<String>,
    /// A whitelisted Jito block-engine access key (a UUID), sent with each
    /// bundle as `x-jito-auth`. With it, the block engine forwards bundles to
    /// BAM leaders too, so a BAM leader counts as taking Jito bundles;
    /// without it, only a Jito relayer's does. Never logged.
    #[serde(default)]
    pub jito_auth_uuid: Option<String>,
    /// Jito's landed-tip distribution (`https://bundles.jito.wtf/api/v1/bundles/tip_floor`),
    /// read every 15 s for tips that aim from it ([`super::tipfloor`]).
    #[serde(default)]
    pub jito_tip_floor_url: Option<String>,
    #[serde(default)]
    pub priority: Option<super::priority::Config>,
    /// The default policy's route roles; without it, the RPC flags of
    /// `delivery` choose them as they always have.
    #[serde(default)]
    pub routes: Option<sender::RoutePlanConfig>,
    /// An operator's sender, by label, in place of mtx's policy.
    #[serde(default)]
    pub sender: Option<String>,
}

impl std::fmt::Debug for TpuConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TpuConfig")
            .field("fanout", &self.fanout)
            .field("preflight", &self.preflight)
            .field("delivery", &self.delivery)
            .field("configured_identity", &self.identity.is_some())
            .field("independent_rpc", &self.submission_rpc_url.is_some())
            .field("jito", &self.jito_submission_url.is_some())
            .field("harmonic_bundle", &self.harmonic_bundle_url.is_some())
            .field("jito_bundle", &self.jito_bundle_url.is_some())
            .field("jito_auth", &self.jito_auth_uuid.is_some())
            .field("jito_tip_floor", &self.jito_tip_floor_url.is_some())
            .field("priority", &self.priority.is_some())
            .field("routes", &self.routes)
            .field("sender", &self.sender)
            .finish_non_exhaustive()
    }
}

impl TpuConfig {
    pub fn validate(&self) -> Result<(), String> {
        self.delivery.validate()?;
        self.leader_discovery.validate()?;
        if let Some(priority) = &self.priority {
            priority.validate()?;
        }
        // The flags' plan races Jito only as an immediate hedge; a plan or a
        // sender of the operator's places it as it likes.
        let flags_plan = self.routes.is_none() && self.sender.is_none();
        if flags_plan
            && self.jito_submission_url.is_some()
            && (!self.delivery.immediate_rpc || self.delivery.attempts_max < 3)
        {
            return Err("Jito race requires immediate RPC and at least three attempts".into());
        }
        if !(1..=FANOUT_MAX).contains(&self.fanout) {
            return Err(format!(
                "a TPU fanout of 1 to {FANOUT_MAX}, not {}",
                self.fanout
            ));
        }
        Ok(())
    }
}

fn default_fanout() -> usize {
    DEFAULT_FANOUT
}

/// The current leader and the next: a send made at the end of a leader's
/// window can reach the next leader too. Queue acceptance does not prove landing.
const DEFAULT_FANOUT: usize = 2;

/// The most leaders a send may go to: past a few, a send only costs
/// bandwidth.
const FANOUT_MAX: usize = 8;

/// Connections kept open: the fanout's leaders and the ones after, with
/// room for leaders that repeat.
const CONNECTIONS_MAX: usize = 32;

/// Slot events waiting between the feed and the leader tracker: a few
/// seconds of slots.
const SLOT_EVENTS_MAX: usize = 1_024;

/// Bound retained signed packets to about 320 KiB, plus transaction structures.
/// Admission refuses overload before transmitting instead of losing supervision.
const CONFIRMS_IN_FLIGHT_MAX: usize = 256;

/// The leader tracker's view of the slots: what the feed hands it.
#[derive(Debug, Clone)]
pub struct SlotEvents(mpsc::Sender<SlotEvent>);

impl SlotEvents {
    /// Hand over a slot's status, if the tracker counts it: a slot's first
    /// shred starts it, its last completes it. Never waits: a full channel
    /// drops the event, and the tracker's estimate catches up on the next.
    pub fn offer(&self, slot: u64, status: SlotStatus) {
        let event = match status {
            SlotStatus::FirstShredReceived => SlotEvent::Start(slot),
            SlotStatus::Completed => SlotEvent::End(slot),
            _ => return,
        };
        // Dropping is the documented choice above: the next slot corrects.
        let _ = self.0.try_send(event);
    }
}

/// Lookup tables a send's rival watch reads at most: v0 messages rarely
/// load from more than two.
const LOOKUP_TABLES_MAX: usize = 4;
/// Lookup tables kept once read at most: the few a node's strategies use.
const LOOKUP_TABLES_CACHED_MAX: usize = 64;

/// The channel slot events cross from the feed to the leader tracker.
pub fn slot_events() -> (SlotEvents, mpsc::Receiver<SlotEvent>) {
    let (sender, receiver) = mpsc::channel(SLOT_EVENTS_MAX);
    (SlotEvents(sender), receiver)
}

/// The slot events as the stream the leader tracker reads, each one also
/// raising `newest` to its slot: the newest slot a send is aimed after. The
/// stream ends once every [`SlotEvents`] handle is dropped and the events
/// already offered have been read.
fn observed_slots(
    slots: mpsc::Receiver<SlotEvent>,
    newest: Arc<AtomicU64>,
) -> impl Stream<Item = SlotEvent> + Send + Unpin + 'static {
    let mut slots = slots;
    // A receiver polled as a stream: `poll_recv` is ready with `None` once
    // the channel is closed and empty, which is the stream's end.
    futures_util::stream::poll_fn(move |context| slots.poll_recv(context)).map(move |event| {
        let value = match event {
            SlotEvent::Start(slot) | SlotEvent::End(slot) => slot,
        };
        newest.fetch_max(value, Ordering::Relaxed);
        event
    })
}

/// A running TPU client: what sends, and what keeps its connections.
pub struct Tpu {
    slot: Arc<AtomicU64>,
    fanout: u8,
    configured_identity: bool,
    leaders: super::leaders::LeaderRegistry,
    sender: TransactionSender,
    /// Every route a send can take, mtx's and the operator's.
    routes: RouteSet,
    /// The delivery policy: mtx's [`RoutePolicy`] or the operator's.
    sender_policy: Arc<dyn sender::TransactionSender>,
    pub(crate) priority: Option<Arc<super::priority::Prices>>,
    /// Whether Jito bundles carry a whitelisted block-engine key, which BAM
    /// leaders require (`TpuConfig::jito_auth_uuid`).
    jito_bundle_authenticated: bool,
    /// Jito's landed tips, when `jito_tip_floor_url` is set.
    tip_floors: Option<Arc<super::tipfloor::TipFloors>>,
    delivery: DeliveryConfig,
    /// A permit for each send watched for its fate
    /// ([`CONFIRMS_IN_FLIGHT_MAX`]).
    confirms: Arc<tokio::sync::Semaphore>,
    /// Where each send's rivals are recorded ([`super::rivals`]), when the
    /// host reports executed transactions.
    rivals: Option<Arc<super::rivals::Rivals>>,
    /// mtx's inclusion policy and the operator's: what a bundling desk's
    /// sends are planned by, and whose outcomes they learn from.
    inclusion: super::inclusion::Policies,
    /// Lookup tables already read, for a send's writable accounts: Zoom-like
    /// strategies reuse one or two.
    tables: std::sync::Mutex<std::collections::HashMap<Pubkey, Arc<Vec<Pubkey>>>>,
    /// Holds the connection workers and the leader tracker; they stop
    /// with the token.
    _client: Client,
    cancel: CancellationToken,
}

impl Drop for Tpu {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Tpu {
    /// Start tracking leaders from `slots` and the node at `rpc_url`, and
    /// connecting to them. Must run inside a Tokio runtime, whose tasks
    /// keep the connections.
    pub async fn start(
        config: &TpuConfig,
        rpc_url: &str,
        slots: mpsc::Receiver<SlotEvent>,
    ) -> Result<Self, String> {
        Self::start_with(config, rpc_url, slots, DeliveryExtensions::default()).await
    }

    /// As [`Tpu::start`], with the operator's routes beside mtx's (each
    /// addressed as `Transport::Operator(index)`, in order) and senders, one of
    /// which `config.sender` may choose.
    pub async fn start_with(
        config: &TpuConfig,
        rpc_url: &str,
        slots: mpsc::Receiver<SlotEvent>,
        extensions: DeliveryExtensions,
    ) -> Result<Self, String> {
        config.validate()?;
        let submission_rpc = config
            .submission_rpc_url
            .as_deref()
            .map(super::submission::Endpoint::new)
            .transpose()?;
        let jito = config
            .jito_submission_url
            .as_deref()
            .map(super::submission::Endpoint::new)
            .transpose()?;
        let harmonic_bundle = config
            .harmonic_bundle_url
            .as_deref()
            .map(|url| super::submission::Endpoint::bundle(url, None))
            .transpose()?;
        if config.jito_auth_uuid.is_some() && config.jito_bundle_url.is_none() {
            return Err("tpu.jito_auth_uuid needs tpu.jito_bundle_url".into());
        }
        let jito_bundle = config
            .jito_bundle_url
            .as_deref()
            .map(|url| super::submission::Endpoint::bundle(url, config.jito_auth_uuid.as_deref()))
            .transpose()?;
        let identity = match &config.identity {
            Some(path) => Some(super::read_keypair(path)?),
            None => None,
        };
        let cancel = CancellationToken::new();
        let rpc = Arc::new(solana_rpc_client::nonblocking::rpc_client::RpcClient::new(
            rpc_url.to_string(),
        ));
        let node_rpc = rpc.clone();
        let slot = Arc::new(AtomicU64::new(0));
        let observed_slot = slot.clone();
        let leaders = NodeAddressService::run(
            rpc,
            observed_slots(slots, observed_slot),
            LeaderTpuCacheServiceConfig {
                // Enough to connect ahead to the leaders after the ones sent
                // to.
                lookahead_leaders: u8::try_from(config.fanout + 1).unwrap_or(u8::MAX),
                ..LeaderTpuCacheServiceConfig::default()
            },
            cancel.child_token(),
        )
        .await
        .map_err(|e| format!("the leader tracker: {e}"))?;
        let socket =
            std::net::UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
                .map_err(|e| format!("the TPU client's socket: {e}"))?;
        let (sender, client) = ClientBuilder::new(Box::new(leaders))
            .cancel_token(cancel.child_token())
            .bind_socket(socket)
            .leader_send_fanout(config.fanout)
            .identity(identity.as_ref())
            .max_cache_size(
                std::num::NonZeroUsize::new(CONNECTIONS_MAX).expect("a positive constant"),
            )
            .metric_reporter(report_client_stats)
            .build()
            .map_err(|e| format!("the TPU client: {e}"))?;
        tracing::info!(
            fanout = config.fanout,
            attempts_max = config.delivery.attempts_max,
            deadline_ms = config.delivery.deadline_ms,
            rpc_fallback = config.delivery.rpc_fallback,
            "TPU delivery ready"
        );
        let leaders = super::leaders::LeaderRegistry::start(
            rpc_url,
            slot.clone(),
            config.leader_discovery.clone(),
            cancel.child_token(),
        )?;
        let priority = config
            .priority
            .clone()
            .map(|config| {
                super::priority::Prices::start(config, rpc_url, cancel.child_token(), slot.clone())
            })
            .transpose()?;
        super::submission::keep_warm(
            // Not the bundle endpoint: its public tier rate-limits per IP, and a
            // probe every 30 s spends the allowance a send needs.
            submission_rpc.iter().chain(jito.iter()).cloned().collect(),
            cancel.child_token(),
        );
        let routes = routes(
            sender.clone(),
            node_rpc,
            Endpoints {
                independent_rpc: submission_rpc,
                jito,
                harmonic_bundle,
                jito_bundle,
            },
            extensions.routes,
        )?;
        let sender_policy = sender_policy(config, &routes, extensions.senders)?;
        let inclusion = super::inclusion::Policies::new(extensions.inclusion)?;
        let tip_floors = config
            .jito_tip_floor_url
            .as_deref()
            .map(|url| super::tipfloor::TipFloors::start(url, cancel.child_token()))
            .transpose()?;
        Ok(Self {
            tip_floors,
            priority,
            leaders,
            slot,
            fanout: u8::try_from(config.fanout).expect("validated fanout"),
            configured_identity: config.identity.is_some(),
            jito_bundle_authenticated: config.jito_auth_uuid.is_some(),
            sender,
            routes,
            sender_policy,
            delivery: config.delivery,
            confirms: Arc::new(tokio::sync::Semaphore::new(CONFIRMS_IN_FLIGHT_MAX)),
            rivals: None,
            inclusion,
            tables: std::sync::Mutex::new(std::collections::HashMap::new()),
            _client: client,
            cancel,
        })
    }

    /// Record each send's rivals in `rivals` ([`super::rivals`]).
    pub fn with_rivals(mut self, rivals: Arc<super::rivals::Rivals>) -> Self {
        self.rivals = Some(rivals);
        self
    }

    /// Hand `transaction` to the connection workers, without waiting for a
    /// leader: what became of it is read from the chain.
    pub fn send(&self, transaction: &VersionedTransaction) -> Result<Signature, String> {
        let signature = *transaction
            .signatures
            .first()
            .ok_or("an unsigned transaction")?;
        self.enqueue(prepare(transaction)?)?;
        Ok(signature)
    }

    /// Whether a route is configured under `transport`.
    pub fn has_route(&self, transport: Transport) -> bool {
        self.routes.has(transport)
    }

    /// Whether this runtime's Jito bundles carry a whitelisted block-engine
    /// key, so the block engine forwards them to BAM leaders.
    pub fn jito_bundle_authenticated(&self) -> bool {
        self.jito_bundle_authenticated
    }

    /// Jito's latest landed-tip distribution, unless none was read lately.
    pub fn tip_floor(&self) -> Option<mtx_core::tip::TipFloor> {
        self.tip_floors.as_ref().and_then(|floors| floors.latest())
    }

    /// The inclusion policies a strategy's bundle delivery chooses from.
    pub fn inclusion(&self) -> &super::inclusion::Policies {
        &self.inclusion
    }

    /// Cached discovery evidence for policy adapters. No discovery RPC runs here.
    pub fn leader_context(&self) -> Option<mtx_core::leader::LeaderContext> {
        self.leaders
            .context(self.slot.load(Ordering::Relaxed), usize::from(self.fanout))
    }

    fn enqueue(&self, wire: bytes::Bytes) -> Result<(), String> {
        assert!(wire.len() <= PACKET_BYTES_MAX);
        self.sender
            .try_send_transaction(wire)
            .map_err(|e| format!("the TPU client: {e}"))
    }
}

/// The fee market a strategy that bids sees live: the priority fee the
/// runtime samples, Jito's median landed tip, and the next leaders, as a
/// transaction layer shows them in a graded session.
impl crate::desk::FeeMarket for Tpu {
    fn fee_view(&self) -> mtx_kit::FeeView {
        let cu_prices = match &self.priority {
            Some(prices) => prices
                .bid()
                .map(|price| vec![(prices.config.percentile, price)])
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let leaders = self
            .leader_context()
            .map(|context| {
                context
                    .leaders
                    .iter()
                    .filter(|window| window.last_slot >= context.feed_slot)
                    .take(FEE_VIEW_LEADERS_MAX)
                    .map(|window| window.identity.clone())
                    .collect()
            })
            .unwrap_or_default();
        mtx_kit::FeeView {
            cu_prices,
            tip_floor: self.tip_floor().map(|floor| floor.p50),
            leaders,
        }
    }
}

/// Leaders a fee view names at most: the kit's window holds four.
const FEE_VIEW_LEADERS_MAX: usize = 4;

/// What an operator brings to delivery (`docs/rfd/0006`).
#[derive(Clone, Default)]
pub struct DeliveryExtensions {
    pub routes: Vec<Arc<dyn TransactionRoute>>,
    pub senders: Vec<Arc<dyn sender::TransactionSender>>,
    pub inclusion: Vec<Arc<dyn super::inclusion::InclusionPolicy>>,
}

/// The policy `config` chooses: an operator's sender by label, or mtx's own
/// over its route plan.
fn sender_policy(
    config: &TpuConfig,
    routes: &RouteSet,
    senders: Vec<Arc<dyn sender::TransactionSender>>,
) -> Result<Arc<dyn sender::TransactionSender>, String> {
    if senders.len() > sender::SENDERS_MAX {
        return Err(format!("at most {} operator senders", sender::SENDERS_MAX));
    }
    if let Some(label) = &config.sender {
        return senders
            .into_iter()
            .find(|sender| sender.label() == label)
            .ok_or_else(|| format!("no operator sender {label}"));
    }
    let plan = match &config.routes {
        Some(plan) => RoutePlan::resolve(plan, &config.delivery, routes)?,
        None => RoutePlan::from_flags(&config.delivery, routes),
    };
    tracing::info!(?plan, "delivery route plan");
    Ok(Arc::new(RoutePolicy::new(plan)))
}

/// The HTTP endpoints mtx's own routes may use, each opt-in.
struct Endpoints {
    independent_rpc: Option<super::submission::Endpoint>,
    jito: Option<super::submission::Endpoint>,
    harmonic_bundle: Option<super::submission::Endpoint>,
    jito_bundle: Option<super::submission::Endpoint>,
}

/// How often the QUIC client's counters are logged: often enough to line a
/// connection failure up with a send, and silent when nothing happened.
const CLIENT_STATS_EVERY: Duration = Duration::from_secs(10);

/// Log what the QUIC client did with the packets it was handed. Queueing a
/// packet is all a TPU attempt's "accepted" means; these counters say whether
/// it reached a leader: sent streams, failed connections, closed streams and
/// congestion, each reset as it is read.
async fn report_client_stats(
    stats: Arc<solana_tpu_client_next::SendTransactionStats>,
    cancel: CancellationToken,
) {
    let mut interval = tokio::time::interval(CLIENT_STATS_EVERY);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! { biased;
            () = cancel.cancelled() => return,
            _ = interval.tick() => {}
        }
        let view = stats.read_and_reset();
        let connect_errors = view.connect_error_cids_exhausted
            + view.connect_error_invalid_remote_address
            + view.connect_error_other;
        let connection_errors = view.connection_error_application_closed
            + view.connection_error_cids_exhausted
            + view.connection_error_connection_closed
            + view.connection_error_locally_closed
            + view.connection_error_reset
            + view.connection_error_timed_out
            + view.connection_error_transport_error
            + view.connection_error_version_mismatch;
        let write_errors = view.write_error_closed_stream
            + view.write_error_connection_lost
            + view.write_error_stopped
            + view.write_error_zero_rtt_rejected;
        let active = view.successfully_sent
            + connect_errors
            + connection_errors
            + write_errors
            + view.transport_congestion_events;
        if active == 0 {
            continue;
        }
        tracing::info!(
            counter.mtx_tpu_sent = view.successfully_sent,
            counter.mtx_tpu_connect_errors = connect_errors,
            counter.mtx_tpu_connection_errors = connection_errors,
            counter.mtx_tpu_write_errors = write_errors,
            counter.mtx_tpu_congestion_events = view.transport_congestion_events,
            connection_timed_out = view.connection_error_timed_out,
            connection_reset = view.connection_error_reset,
            connection_closed =
                view.connection_error_application_closed + view.connection_error_connection_closed,
            zero_rtt_rejected = view.write_error_zero_rtt_rejected,
            "TPU client stats"
        );
    }
}

/// mtx's routes, as configured, then the operator's.
fn routes(
    tpu: TransactionSender,
    node_rpc: Arc<solana_rpc_client::nonblocking::rpc_client::RpcClient>,
    endpoints: Endpoints,
    operator: Vec<Arc<dyn TransactionRoute>>,
) -> Result<RouteSet, String> {
    let Endpoints {
        independent_rpc,
        jito,
        harmonic_bundle,
        jito_bundle,
    } = endpoints;
    let mut routes = RouteSet::default()
        .with_builtin(Transport::Tpu, Arc::new(TpuRoute(tpu)))
        .with_builtin(Transport::Rpc, Arc::new(NodeRpcRoute(node_rpc)));
    if let Some(endpoint) = independent_rpc {
        let route = EndpointRoute {
            label: "independent_rpc",
            endpoint,
        };
        routes = routes.with_builtin(Transport::IndependentRpc, Arc::new(route));
    }
    if let Some(endpoint) = jito {
        let route = EndpointRoute {
            label: "jito",
            endpoint,
        };
        routes = routes.with_builtin(Transport::Jito, Arc::new(route));
    }
    if let Some(endpoint) = harmonic_bundle {
        let route = BundleRoute {
            label: "harmonic_bundle",
            endpoint,
        };
        routes = routes.with_builtin(Transport::HarmonicBundle, Arc::new(route));
    }
    if let Some(endpoint) = jito_bundle {
        let route = BundleRoute {
            label: "jito_bundle",
            endpoint,
        };
        routes = routes.with_builtin(Transport::JitoBundle, Arc::new(route));
    }
    for route in operator {
        routes = routes.with_operator(route)?;
    }
    Ok(routes)
}

/// The chain a hosted strategy trades through when the runtime sends over
/// the TPU: every read is the node's RPC's, every send goes to the leaders.
pub struct TpuChainClient {
    rpc: Arc<RpcChainClient>,
    tpu: Arc<Tpu>,
    /// The strategy whose sends these are, for their metrics and fates.
    strategy: String,
    /// Where a send's fate is told, once the watcher knows it.
    events: super::events::Events,
    /// The blockhashes the validator produced: a send stops being retried
    /// once the newest block is past its last valid height.
    blockhashes: Option<Arc<super::blockhash::LatestBlockhash>>,
}

impl TpuChainClient {
    /// Stop retrying each send once the newest block in `blockhashes` is
    /// past the send's last valid height ([`SubmissionContext::last_valid_block_height`]).
    ///
    /// [`SubmissionContext::last_valid_block_height`]: mtx_kit::chain::tx::SubmissionContext::last_valid_block_height
    pub fn with_blockhashes(mut self, blockhashes: Arc<super::blockhash::LatestBlockhash>) -> Self {
        self.blockhashes = Some(blockhashes);
        self
    }

    /// `strategy`'s chain: its name labels the sends' metrics and fates.
    pub fn new(
        rpc: RpcChainClient,
        tpu: Arc<Tpu>,
        strategy: &str,
        events: super::events::Events,
    ) -> Self {
        Self {
            rpc: Arc::new(rpc),
            tpu,
            strategy: strategy.to_string(),
            events,
            blockhashes: None,
        }
    }

    fn pending(&self, transaction: &VersionedTransaction) -> Result<Arc<Pending>, ChainError> {
        self.pending_with_context(transaction, None)
    }
    fn pending_with_context(
        &self,
        transaction: &VersionedTransaction,
        context: Option<mtx_kit::chain::tx::SubmissionContext>,
    ) -> Result<Arc<Pending>, ChainError> {
        if context.is_some_and(|value| value.is_expired()) {
            return Err(ChainError::NotSubmitted(
                "quote expired before transport".into(),
            ));
        }
        if past_last_valid(self.blockhashes.as_deref(), context) {
            return Err(ChainError::NotSubmitted(
                "its blockhash expired before transport".into(),
            ));
        }
        let bytes = prepare(transaction).map_err(ChainError::Rpc)?;
        let wire = SignedWire::new(transaction.clone(), bytes).map_err(ChainError::Rpc)?;
        let pending = Arc::new_cyclic(|me| Pending {
            me: me.clone(),
            strategy: self.strategy.clone(),
            events: self.events.clone(),
            rpc: self.rpc.clone(),
            tpu: self.tpu.clone(),
            wire,
            created: tokio::time::Instant::now(),
            context,
            blockhashes: self.blockhashes.clone(),
            initial_attempts: AtomicU16::new(0),
            observed_levels: AtomicU16::new(0),
            accepted: std::sync::Mutex::new(None),
        });
        let (compute_unit_limit, compute_unit_price_micro_lamports, priority_fee_lamports) =
            compute_budget(transaction);
        let feed_slot = pending.feed_slot();
        pending.trace(Trace::Prepared {
            timing: context.map(|context| {
                let mut timing = context.timing;
                timing.quote_age_us =
                    u64::try_from(context.quote_started.elapsed().as_micros()).unwrap_or(u64::MAX);
                timing
            }),
            leader_context: feed_slot.and_then(|slot| pending.leader_context(slot)),
            feed_slot,
            packet_base64: base64::engine::general_purpose::STANDARD.encode(pending.wire.bytes()),
            recent_blockhash: transaction.message.recent_blockhash().to_string(),
            compute_unit_limit,
            compute_unit_price_micro_lamports,
            priority_fee_lamports,
            leader_fanout: self.tpu.fanout,
            configured_identity: self.tpu.configured_identity,
        });
        Ok(pending)
    }

    fn permit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, ChainError> {
        self.tpu.confirms.clone().try_acquire_owned().map_err(|_| {
            ChainError::Rpc(format!(
                "delivery capacity exhausted: {CONFIRMS_IN_FLIGHT_MAX}"
            ))
        })
    }
}

#[async_trait]
impl ChainClient for TpuChainClient {
    async fn get_account(&self, pubkey: &Pubkey) -> Result<Option<Account>, ChainError> {
        self.rpc.get_account(pubkey).await
    }

    async fn account_snapshot(
        &self,
        keys: &[Pubkey],
    ) -> Result<mtx_kit::chain::client::AccountSnapshot, ChainError> {
        self.rpc.account_snapshot(keys).await
    }

    async fn get_multiple_accounts(
        &self,
        pubkeys: &[Pubkey],
    ) -> Result<Vec<Option<Account>>, ChainError> {
        self.rpc.get_multiple_accounts(pubkeys).await
    }

    async fn get_program_accounts(
        &self,
        program: &Pubkey,
        filters: Vec<solana_rpc_client_api::filter::RpcFilterType>,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        self.rpc.get_program_accounts(program, filters).await
    }

    async fn get_token_accounts_by_owner(
        &self,
        owner: &Pubkey,
        mint: &Pubkey,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        self.rpc.get_token_accounts_by_owner(owner, mint).await
    }

    async fn get_balance(&self, pubkey: &Pubkey) -> Result<u64, ChainError> {
        self.rpc.get_balance(pubkey).await
    }

    async fn get_slot(&self) -> Result<u64, ChainError> {
        self.rpc.get_slot().await
    }

    async fn get_latest_blockhash(&self) -> Result<Hash, ChainError> {
        // Feed receipt age is not canonical chain age. Hosted risk admission supplies
        // its background-quoted hash; direct callers use confirmed RPC evidence.
        self.rpc.get_latest_blockhash().await
    }

    async fn simulate(
        &self,
        transaction: &VersionedTransaction,
        watch: &[Pubkey],
    ) -> Result<SimulationOutcome, ChainError> {
        self.rpc.simulate(transaction, watch).await
    }

    /// Send over the TPU, then watch for it landing, as `send_and_confirm`
    /// does over RPC: a desk waits for a confirmed fill before it plans
    /// the next line.
    async fn send_and_confirm(
        &self,
        transaction: &VersionedTransaction,
    ) -> Result<Signature, ChainError> {
        let _permit = self.permit()?;
        let pending = self.pending(transaction)?;
        let followup = pending.initial().await.map_err(ChainError::Rpc)?;
        let signature = pending.wire.signature();
        match pending.watch(followup).await {
            Fate::Landed { .. } => Ok(signature),
            Fate::Failed { error, .. } => Err(ChainError::Failed {
                label: "a TPU send".into(),
                signature,
                error,
            }),
            Fate::Unknown(error) => Err(ChainError::Rpc(format!("{signature}: {error}"))),
        }
    }

    /// Return after queue acceptance. Bounded recovery retains the exact signed bytes.
    async fn send(&self, transaction: &VersionedTransaction) -> Result<Signature, ChainError> {
        self.send_with_context(transaction, None).await
    }
    async fn send_with_context(
        &self,
        transaction: &VersionedTransaction,
        context: Option<mtx_kit::chain::tx::SubmissionContext>,
    ) -> Result<Signature, ChainError> {
        let permit = self.permit()?;
        let pending = self.pending_with_context(transaction, context)?;
        let decided_slot = pending.feed_slot();
        let followup = pending.initial().await.map_err(ChainError::Rpc)?;
        let signature = pending.wire.signature();
        let sent_at = Instant::now();
        let watched_rivals = pending.watch_rivals(decided_slot).await;
        let (strategy, events) = (self.strategy.clone(), self.events.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let fate = tokio::select! {
                fate = pending.watch(followup) => fate,
                () = pending.tpu.cancel.cancelled() => Fate::Unknown("delivery stopped with runtime".into()),
            };
            let after_us = u64::try_from(sent_at.elapsed().as_micros()).unwrap_or(u64::MAX);
            let (landed, slot, error) = match fate {
                Fate::Landed { slot } => (true, Some(slot), None),
                Fate::Failed { slot, error } => (false, Some(slot), Some(error.to_string())),
                Fate::Unknown(error) => (false, None, Some(error)),
            };
            pending.log_lateness(decided_slot, slot, landed);
            let seen = if watched_rivals {
                pending.report_rivals()
            } else {
                None
            };
            if let Some(sent) = pending.context.and_then(|context| context.inclusion) {
                let landing = match (landed, slot) {
                    (true, Some(slot)) => mtx_core::inclusion::Landing::Landed { slot },
                    (false, Some(slot)) => mtx_core::inclusion::Landing::Failed { slot },
                    (_, None) => mtx_core::inclusion::Landing::Unknown,
                };
                pending.tpu.inclusion.observe(&inclusion_outcome(
                    &strategy,
                    sent,
                    landing,
                    seen.as_ref(),
                ));
            }
            events.emit(mtx_core::events::Event::Fate {
                strategy,
                signature: signature.to_string(),
                landed,
                slot,
                error,
                after_us,
            });
        });
        Ok(signature)
    }

    async fn get_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        self.rpc.get_transaction(signature).await
    }

    async fn signatures_for_address(
        &self,
        address: &Pubkey,
        after_slot: u64,
    ) -> Result<Vec<(Signature, u64)>, ChainError> {
        self.rpc.signatures_for_address(address, after_slot).await
    }
}

/// What `strategy`'s send, planned as `sent`, came to, as its policy learns
/// it: how it landed and, when rivals were watched, who wrote its accounts
/// before it.
fn inclusion_outcome<'a>(
    strategy: &'a str,
    sent: mtx_core::inclusion::Sent,
    landing: mtx_core::inclusion::Landing,
    seen: Option<&'a super::rivals::Seen>,
) -> mtx_core::inclusion::Outcome<'a> {
    mtx_core::inclusion::Outcome {
        strategy,
        sent,
        landing,
        position: seen.and_then(|seen| seen.ours),
        rivals: seen.map_or(&[], |seen| seen.rivals.as_slice()),
        rivals_more: seen.map_or(0, |seen| seen.more),
    }
}

/// The largest transaction a leader's TPU takes: a v1 one (SIMD-0385; agave
/// 4.4 and Firedancer read QUIC streams of up to 4,096 bytes).
pub(super) const PACKET_BYTES_MAX: usize = mtx_kit::chain::MAX_TRANSACTION_SIZE;

// Serialize once; retries clone the byte handle.
fn prepare(transaction: &VersionedTransaction) -> Result<bytes::Bytes, String> {
    let mut buffer = [0_u8; PACKET_BYTES_MAX];
    let mut remaining = buffer.as_mut_slice();
    // A fixed writer refuses oversize input before allocating or walking an
    // unbounded message. Sanitize only after proving the encoded packet fits.
    wincode::serialize_into(&mut remaining, transaction).map_err(|e| e.to_string())?;
    let used = PACKET_BYTES_MAX - remaining.len();
    // Legacy and v0 keep the old packet size: only v1 may use the rest.
    let limit = match transaction.message {
        solana_transaction::VersionedMessage::V1(_) => PACKET_BYTES_MAX,
        _ => mtx_kit::chain::MAX_LEGACY_TRANSACTION_SIZE,
    };
    if used > limit {
        return Err(format!(
            "{used} bytes: this transaction's format is at most {limit}"
        ));
    }
    transaction.sanitize().map_err(|e| e.to_string())?;
    assert!(used > 0 && used <= PACKET_BYTES_MAX);
    Ok(bytes::Bytes::copy_from_slice(&buffer[..used]))
}

/// A send's compute settings as its packet states them: the limit, the
/// price per unit (legacy and v0) and the priority fee in lamports (v1's
/// config). Missing is not zero: the chain's defaults depend on the message
/// and can change independently of us.
fn compute_budget(transaction: &VersionedTransaction) -> (Option<u32>, Option<u64>, Option<u64>) {
    if let solana_transaction::VersionedMessage::V1(message) = &transaction.message {
        return (
            message.config.compute_unit_limit,
            None,
            message.config.priority_fee,
        );
    }
    let mut limit = None;
    let mut price = None;
    let keys = transaction.message.static_account_keys();
    for instruction in transaction.message.instructions() {
        let Some(program) = keys.get(usize::from(instruction.program_id_index)) else {
            continue;
        };
        if program.to_string() != "ComputeBudget111111111111111111111111111111" {
            continue;
        }
        match instruction.data.as_slice() {
            [2, a, b, c, d] => limit = Some(u32::from_le_bytes([*a, *b, *c, *d])),
            [3, a, b, c, d, e, f, g, h] => {
                price = Some(u64::from_le_bytes([*a, *b, *c, *d, *e, *f, *g, *h]))
            }
            // Heap/data-size controls and malformed settings are preserved in
            // the packet. The chain, not this diagnostic decoder, validates them.
            _ => {}
        }
    }
    (limit, price, None)
}

pub(super) fn rpc_send_diagnostic(error: solana_rpc_client_api::client_error::Error) -> String {
    use solana_rpc_client_api::{client_error::ErrorKind, request::RpcError};
    // Error Display may contain the credential-bearing endpoint. Preserve the
    // RPC code without copying provider messages, HTTP URLs or response bodies.
    match error.kind() {
        ErrorKind::RpcError(RpcError::RpcResponseError { code, .. }) => {
            format!("RPC send rejected with code {code}")
        }
        ErrorKind::Reqwest(_) => "RPC HTTP transport failed".into(),
        _ => "RPC send failed before a valid signature acknowledgment".into(),
    }
}

/// Whether the newest block told is already at or past the send's last
/// valid height: the next block can't include it, so no broadcast helps.
fn past_last_valid(
    blockhashes: Option<&super::blockhash::LatestBlockhash>,
    context: Option<mtx_kit::chain::tx::SubmissionContext>,
) -> bool {
    let Some(last_valid) = context.and_then(|context| context.last_valid_block_height) else {
        return false;
    };
    blockhashes
        .and_then(super::blockhash::LatestBlockhash::tip_height)
        .is_some_and(|tip| tip >= last_valid)
}

struct Pending {
    /// Itself, for the [`Outgoing`] handles a sender gets.
    me: std::sync::Weak<Pending>,
    strategy: String,
    events: super::events::Events,
    rpc: Arc<RpcChainClient>,
    tpu: Arc<Tpu>,
    wire: SignedWire,
    created: tokio::time::Instant,
    context: Option<mtx_kit::chain::tx::SubmissionContext>,
    /// What says the newest block's height: past the send's last valid one,
    /// nothing more is broadcast.
    blockhashes: Option<Arc<super::blockhash::LatestBlockhash>>,
    /// Attempts the broadcast used or claimed: mtx's retries number on from
    /// here.
    initial_attempts: AtomicU16,
    observed_levels: AtomicU16,
    /// The latest acceptance of a forced bundle route: retries skip a copy
    /// to the leader whose auction already holds it.
    accepted: std::sync::Mutex<Option<Accepted>>,
}

impl Pending {
    /// The first broadcast, by the runtime's sender, bounded by
    /// [`SENDER_CALL_WITHIN`]: its followup runs beside the receipt watch.
    async fn initial(self: &Arc<Self>) -> Result<Followup, String> {
        if self.context.is_some_and(|value| value.is_expired()) {
            return Err("quote expired before initial broadcast".into());
        }
        if let Some(context) = self.context {
            tracing::info!(signature = %self.wire.signature(),
                quote_to_broadcast_us = u64::try_from(context.quote_started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "quote delivery timing");
        }
        let outgoing = Outgoing(self.clone());
        let followup = sender::broadcast(
            self.tpu.sender_policy.as_ref(),
            &outgoing,
            self.only_route(),
        )
        .await?;
        // A sender that sent on its own, not through `via`, used attempt 1.
        self.initial_attempts.fetch_max(1, Ordering::Relaxed);
        Ok(followup)
    }

    /// How many slots after the one it was decided on a send landed, and
    /// which leader took it: the lateness a route and a leader's ingress
    /// cost, counted per send.
    fn log_lateness(&self, decided_slot: Option<u64>, landed_slot: Option<u64>, succeeded: bool) {
        let (Some(decided_slot), Some(landed_slot)) = (decided_slot, landed_slot) else {
            return;
        };
        let ingress = self
            .tpu
            .leaders
            .context(landed_slot, 1)
            .and_then(|context| context.ingress_at(landed_slot));
        tracing::info!(strategy = %self.strategy, signature = %self.wire.signature(),
            decided_slot, landed_slot, slots_late = landed_slot.saturating_sub(decided_slot),
            succeeded, landing_ingress = ?ingress, only_route = ?self.only_route(),
            histogram.mtx_send_slots_late = landed_slot.saturating_sub(decided_slot),
            "a send's landing");
    }

    /// Register this send's writable accounts for rivals, from its decision
    /// slot: its static writable keys past the payer, and the writable keys
    /// it loads from lookup tables. Bounded by [`LOOKUP_TABLES_MAX`] reads;
    /// false when rivals aren't recorded or the watch is full.
    async fn watch_rivals(&self, decided_slot: Option<u64>) -> bool {
        let (Some(rivals), Some(from_slot)) = (&self.tpu.rivals, decided_slot) else {
            return false;
        };
        let message = &self.wire.transaction().message;
        let statics = message.static_account_keys();
        let mut accounts: Vec<[u8; 32]> = statics
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(index, _)| {
                message.is_maybe_writable_with_reserved_addresses(
                    *index,
                    None::<&std::collections::HashSet<Pubkey>>,
                )
            })
            .map(|(_, key)| key.to_bytes())
            .collect();
        for lookup in message
            .address_table_lookups()
            .unwrap_or_default()
            .iter()
            .take(LOOKUP_TABLES_MAX)
        {
            let Some(addresses) = self.table(&lookup.account_key).await else {
                continue;
            };
            accounts.extend(
                lookup
                    .writable_indexes
                    .iter()
                    .filter_map(|index| addresses.get(usize::from(*index)))
                    .map(Pubkey::to_bytes),
            );
        }
        rivals.watch(self.wire.signature().into(), &accounts, from_slot)
    }

    /// A lookup table's addresses, read once per table.
    async fn table(&self, key: &Pubkey) -> Option<Arc<Vec<Pubkey>>> {
        if let Some(addresses) = self.tpu.tables.lock().expect("never poisoned").get(key) {
            return Some(addresses.clone());
        }
        let table = mtx_kit::chain::lookup::lookup_table(self.rpc.as_ref(), key)
            .await
            .ok()?;
        let addresses = Arc::new(table.addresses);
        let mut tables = self.tpu.tables.lock().expect("never poisoned");
        if tables.len() < LOOKUP_TABLES_CACHED_MAX {
            tables.insert(*key, addresses.clone());
        }
        Some(addresses)
    }

    /// What wrote this send's accounts before it ran: logged, and kept in
    /// its delivery evidence.
    /// Log who wrote this send's accounts before it, and return them.
    fn report_rivals(&self) -> Option<super::rivals::Seen> {
        let rivals = self.tpu.rivals.as_ref()?;
        let seen = rivals.take(&self.wire.signature().into())?;
        let first = seen.rivals.first();
        tracing::info!(strategy = %self.strategy, signature = %self.wire.signature(),
            rivals = seen.rivals.len(), more = seen.more,
            ours_slot = seen.ours.map(|(slot, _)| slot), ours_index = seen.ours.map(|(_, index)| index),
            first_signer = first.map(|rival| rival.signer.as_str()),
            first_slot = first.map(|rival| rival.slot), first_index = first.map(|rival| rival.index),
            first_priority_micro_lamports_per_cu = first.map(|rival| rival.priority_micro_lamports_per_cu),
            first_tip_lamports = first.map(|rival| rival.tip_lamports),
            "who wrote a send's accounts before it");
        self.trace(Trace::Rivals {
            ours: seen.ours,
            rivals: seen.rivals.clone(),
            more: seen.more,
        });
        Some(seen)
    }

    /// The route every attempt of this send takes, when its context forces one.
    fn only_route(&self) -> Option<Transport> {
        self.context.and_then(|context| context.only_route)
    }

    async fn watch(&self, followup: Followup) -> Fate {
        match followup {
            Some(beside) => super::delivery::watch_beside(self, self.tpu.delivery, beside).await,
            None => watch(self, self.tpu.delivery).await,
        }
    }
}

#[async_trait]
impl OutgoingCore for Pending {
    fn wire(&self) -> &SignedWire {
        &self.wire
    }

    fn routes(&self) -> &RouteSet {
        &self.tpu.routes
    }

    fn context(&self, attempt: u16) -> RouteContext {
        let feed_slot = self.feed_slot();
        RouteContext {
            feed_slot,
            leaders: feed_slot.and_then(|slot| self.leader_context(slot)),
            attempt,
            within: super::delivery::REQUEST_WITHIN.min(self.broadcast_remaining()),
        }
    }

    fn claim_attempts(&self, through: u16) -> Result<(), String> {
        if !(1..=self.tpu.delivery.attempts_max).contains(&through) {
            return Err(format!(
                "attempt {through} is past delivery.attempts_max {}",
                self.tpu.delivery.attempts_max
            ));
        }
        self.initial_attempts.fetch_max(through, Ordering::Relaxed);
        Ok(())
    }

    async fn via(&self, transport: Transport, attempt: u16) -> Result<(), String> {
        self.claim_attempts(attempt)?;
        super::delivery::attempt_route(self, attempt, transport).await
    }

    fn accepted(&self) -> Option<Accepted> {
        self.accepted
            .lock()
            .expect("a send's acceptance lock is never poisoned")
            .clone()
    }

    fn set_accepted(&self, accepted: Accepted) {
        *self
            .accepted
            .lock()
            .expect("a send's acceptance lock is never poisoned") = Some(accepted);
    }
}

#[async_trait]
impl Delivery for Pending {
    fn initial_attempts(&self) -> u16 {
        self.initial_attempts.load(Ordering::Relaxed)
    }
    fn broadcast_remaining(&self) -> Duration {
        if past_last_valid(self.blockhashes.as_deref(), self.context) {
            return Duration::ZERO;
        }
        let configured = Duration::from_millis(u64::from(self.tpu.delivery.broadcast_ms_max))
            .saturating_sub(self.created.elapsed());
        self.context.map_or(configured, |context| {
            configured.min(
                context
                    .broadcast_until
                    .saturating_duration_since(std::time::Instant::now()),
            )
        })
    }
    fn broadcast_age(&self) -> Duration {
        if self.context.is_some_and(|value| value.is_expired())
            || past_last_valid(self.blockhashes.as_deref(), self.context)
        {
            return Duration::MAX;
        }
        self.created.elapsed()
    }
    fn trace(&self, trace: Trace) {
        // The structured log remains available even with no sidecar subscriber.
        tracing::info!(strategy = %self.strategy, signature = %self.wire.signature(),
            delivery = %serde_json::to_string(&trace).expect("trace serialization"),
            "transaction delivery evidence");
        self.events.emit(mtx_core::events::Event::Delivery {
            strategy: self.strategy.clone(),
            signature: self.wire.signature().to_string(),
            trace,
        });
    }

    fn feed_slot(&self) -> Option<u64> {
        match self.tpu.slot.load(Ordering::Relaxed) {
            0 => None,
            slot => Some(slot),
        }
    }
    fn leader_context(&self, slot: u64) -> Option<mtx_core::leader::LeaderContext> {
        self.tpu.leaders.context(slot, usize::from(self.tpu.fanout))
    }
    async fn observe(&self) -> Result<Observation, String> {
        let response = self
            .rpc
            .rpc()
            .get_signature_statuses(&[self.wire.signature()])
            .await
            .map_err(|e| e.to_string())?;
        let status = response.value.into_iter().next().flatten();
        if let Some(status) = &status {
            let confirmed = status.satisfies_commitment(CommitmentConfig::confirmed());
            let bit = if confirmed { 2 } else { 1 };
            if self.observed_levels.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
                self.trace(Trace::FirstObserved {
                    slot: status.slot,
                    confirmed,
                    after_us: u64::try_from(self.created.elapsed().as_micros()).unwrap_or(u64::MAX),
                });
            }
        }
        match status {
            Some(status) if status.satisfies_commitment(CommitmentConfig::confirmed()) => {
                Ok(Observation::Confirmed {
                    slot: status.slot,
                    error: status.err,
                })
            }
            Some(_) => Ok(Observation::Processed),
            None => Ok(Observation::Missing),
        }
    }

    async fn is_valid(&self) -> Result<bool, String> {
        self.rpc
            .rpc()
            .is_blockhash_valid(
                self.wire.transaction().message.recent_blockhash(),
                CommitmentConfig::confirmed(),
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn rebroadcast(&self, attempt: u16, _config: DeliveryConfig) -> Result<(), String>
    where
        Self: Sized,
    {
        // `recover` holds `&self`, not the `Arc` an `Outgoing` needs: the
        // runtime's pending sends are always `Arc`ed, so rebuild the handle.
        let me = self
            .me
            .upgrade()
            .expect("a pending send is alive while it retries");
        let outgoing = Outgoing(me);
        sender::rebroadcast(
            self.tpu.sender_policy.as_ref(),
            &outgoing,
            self.only_route(),
            attempt,
        )
        .await
    }

    async fn submit_route(&self, transport: Transport, attempt: u16) -> Result<(), String> {
        let route = self
            .tpu
            .routes
            .get(transport)
            .ok_or("route not configured")?;
        tracing::info!(counter.mtx_delivery_attempts = 1_u64, route = route.label(),
            bytes = self.wire.bytes().len(), signature = %self.wire.signature(),
            "submitting identical signed transaction");
        route
            .submit(&self.wire, &OutgoingCore::context(self, attempt))
            .await
    }

    async fn submit(&self, via_rpc: bool) -> Result<(), String> {
        // Only the default `submit_route` calls this; ours dispatches itself.
        let transport = if via_rpc {
            Transport::Rpc
        } else {
            Transport::Tpu
        };
        self.submit_route(transport, 1).await
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_send_is_not_broadcast_once_the_newest_block_passes_its_last_valid_height() {
        let blockhashes = super::super::blockhash::LatestBlockhash::default();
        let now = std::time::Instant::now();
        let context = |last_valid: Option<u64>| mtx_kit::chain::tx::SubmissionContext {
            returns_at_dispatch: false,
            inclusion: None,
            fee_lamports_max: None,
            priority_fee_lamports_max: None,
            quote_started: now,
            timing: Default::default(),
            broadcast_until: now + Duration::from_secs(5),
            only_route: None,
            priority_tip_lamports: None,
            bundle_tip_lamports: None,
            simulation: mtx_kit::chain::tx::Simulation::Required,
            blockhash: mtx_core::blockhash::BlockhashLifetime::ExpiresWithin { blocks: 2 },
            last_valid_block_height: last_valid,
        };
        // No height known yet: broadcast as before.
        assert!(!past_last_valid(
            Some(&blockhashes),
            Some(context(Some(1_002)))
        ));
        blockhashes.produced(2_000, solana_transaction::Hash::new_unique(), Some(1_001));
        // The next block, 1,002, may still include it.
        assert!(!past_last_valid(
            Some(&blockhashes),
            Some(context(Some(1_002)))
        ));
        blockhashes.produced(2_001, solana_transaction::Hash::new_unique(), Some(1_002));
        // The next block is 1,003: past it.
        assert!(past_last_valid(
            Some(&blockhashes),
            Some(context(Some(1_002)))
        ));
        // Without a recorded height, or a ring, time alone bounds it.
        assert!(!past_last_valid(Some(&blockhashes), Some(context(None))));
        assert!(!past_last_valid(None, Some(context(Some(1_002)))));
    }

    use super::*;

    fn transaction(data_bytes: usize) -> VersionedTransaction {
        use solana_signer::Signer;
        let payer = solana_keypair::Keypair::new();
        VersionedTransaction::from(solana_transaction::Transaction::new_signed_with_payer(
            &[solana_transaction::Instruction {
                program_id: Pubkey::new_unique(),
                accounts: vec![],
                data: vec![7; data_bytes],
            }],
            Some(&payer.pubkey()),
            &[&payer],
            Hash::new_unique(),
        ))
    }

    #[test]
    fn retry_handles_preserve_signed_wire_bytes() {
        let transaction = transaction(64);
        let bytes = prepare(&transaction).unwrap();
        assert_eq!(&bytes[..], wincode::serialize(&transaction).unwrap());
        let signature = transaction.signatures[0];
        for _ in 0..16 {
            let retry = bytes.clone();
            assert_eq!(retry.as_ptr(), bytes.as_ptr());
            let decoded: VersionedTransaction = wincode::deserialize(&retry).unwrap();
            assert_eq!(decoded.signatures[0], signature);
            assert_eq!(decoded, transaction);
        }
    }

    /// A v1 transaction of `data_bytes` instruction data, as the kit signs it.
    fn transaction_v1(data_bytes: usize) -> VersionedTransaction {
        use solana_signer::Signer;
        let payer = solana_keypair::Keypair::new();
        let instruction = solana_transaction::Instruction::new_with_bytes(
            Pubkey::new_unique(),
            &vec![7; data_bytes],
            vec![],
        );
        mtx_kit::chain::TransactionPlan::from_group(
            &mtx_kit::chain::InstructionGroup::new("v1", vec![instruction]),
            10_000,
        )
        .signed(&payer.pubkey(), Hash::new_unique(), &[&payer])
        .unwrap()
    }

    #[test]
    fn oversized_or_unsigned_packets_are_refused() {
        // Legacy keeps its 1,232 bytes; v1 goes to 4,096 and no further.
        assert!(prepare(&transaction(1232)).is_err());
        assert!(prepare(&transaction_v1(3_000)).is_ok());
        assert!(prepare(&transaction_v1(4_096)).is_err());
        let mut unsigned = transaction(0);
        unsigned.signatures.clear();
        assert!(prepare(&unsigned).is_err());
    }

    #[test]
    fn rpc_diagnostics_never_copy_provider_messages_or_credentials() {
        use solana_rpc_client_api::{
            client_error::ErrorKind,
            request::{RpcError, RpcResponseErrorData},
        };
        let error = ErrorKind::RpcError(RpcError::RpcResponseError {
            code: -32002,
            message: "https://rpc.invalid/?api-key=secret-provider-token".into(),
            data: RpcResponseErrorData::Empty,
        })
        .into();
        assert_eq!(
            rpc_send_diagnostic(error),
            "RPC send rejected with code -32002"
        );
    }

    #[test]
    fn compute_trace_distinguishes_defaults_from_explicit_zero_price() {
        use solana_signer::Signer;
        let payer = solana_keypair::Keypair::new();
        let program_id: Pubkey = "ComputeBudget111111111111111111111111111111"
            .parse()
            .unwrap();
        let instructions = [
            solana_transaction::Instruction {
                program_id,
                accounts: vec![],
                data: [vec![2], 120_000_u32.to_le_bytes().to_vec()].concat(),
            },
            solana_transaction::Instruction {
                program_id,
                accounts: vec![],
                data: vec![3, 0, 0, 0, 0, 0, 0, 0, 0],
            },
        ];
        let signed =
            VersionedTransaction::from(solana_transaction::Transaction::new_signed_with_payer(
                &instructions,
                Some(&payer.pubkey()),
                &[&payer],
                Hash::new_unique(),
            ));
        assert_eq!(compute_budget(&signed), (Some(120_000), Some(0), None));
        assert_eq!(compute_budget(&transaction(10)), (None, None, None));
        let v1 = mtx_kit::chain::TransactionPlan::from_group(
            &mtx_kit::chain::InstructionGroup::new("v1", instructions.to_vec()),
            90_000,
        )
        .with_compute_unit_price(10_000);
        let v1 = v1
            .signed(&payer.pubkey(), Hash::new_unique(), &[&payer])
            .unwrap();
        // The config's, not the ignored instructions': 10,000 µ-lamports
        // over 90,000 units.
        assert_eq!(compute_budget(&v1), (Some(90_000), None, Some(900)));
    }

    #[test]
    #[ignore = "manual packet preparation and retry benchmark"]
    fn packet_preparation_and_retry_latency() {
        let transaction = transaction(64);
        let wire = prepare(&transaction).unwrap();
        const SAMPLES: usize = 10_000;
        #[derive(Debug)]
        enum Measurement {
            Serialize,
            Prepare,
            RetryClone,
        }
        for measurement in [
            Measurement::Serialize,
            Measurement::Prepare,
            Measurement::RetryClone,
        ] {
            let mut elapsed = Vec::with_capacity(SAMPLES);
            for _ in 0..SAMPLES {
                let start = Instant::now();
                match measurement {
                    Measurement::Serialize => {
                        std::hint::black_box(wincode::serialize(&transaction).unwrap());
                    }
                    Measurement::Prepare => {
                        std::hint::black_box(prepare(&transaction).unwrap());
                    }
                    Measurement::RetryClone => {
                        std::hint::black_box(wire.clone());
                    }
                }
                elapsed.push(start.elapsed().as_nanos());
            }
            elapsed.sort_unstable();
            eprintln!(
                "{measurement:?}: n={SAMPLES} p50_ns={} p99_ns={} max_ns={}",
                elapsed[SAMPLES / 2],
                elapsed[SAMPLES * 99 / 100],
                elapsed[SAMPLES - 1]
            );
        }
    }

    #[test]
    fn only_a_slots_start_and_end_reach_the_leader_tracker() {
        let (events, mut received) = slot_events();
        events.offer(7, SlotStatus::FirstShredReceived);
        events.offer(7, SlotStatus::Processed);
        events.offer(7, SlotStatus::Completed);
        assert!(matches!(received.try_recv(), Ok(SlotEvent::Start(7))));
        assert!(matches!(received.try_recv(), Ok(SlotEvent::End(7))));
        assert!(received.try_recv().is_err());
    }

    /// The next event if one is ready, without waiting: `None` while the
    /// stream is pending, `Some(None)` once it has ended.
    fn ready(stream: &mut (impl Stream<Item = SlotEvent> + Unpin)) -> Option<Option<SlotEvent>> {
        use futures_util::FutureExt;
        stream.next().now_or_never()
    }

    #[test]
    fn the_slot_stream_yields_events_in_order_and_ends_with_its_senders() {
        let (events, received) = slot_events();
        let newest = Arc::new(AtomicU64::new(0));
        let mut stream = observed_slots(received, newest.clone());
        // Nothing offered yet: pending, not ended.
        assert!(ready(&mut stream).is_none());
        events.offer(7, SlotStatus::FirstShredReceived);
        events.offer(7, SlotStatus::Completed);
        events.offer(8, SlotStatus::FirstShredReceived);
        assert!(matches!(
            ready(&mut stream),
            Some(Some(SlotEvent::Start(7)))
        ));
        assert!(matches!(ready(&mut stream), Some(Some(SlotEvent::End(7)))));
        assert!(matches!(
            ready(&mut stream),
            Some(Some(SlotEvent::Start(8)))
        ));
        assert!(ready(&mut stream).is_none());
        // What was offered before the last sender went is still read.
        events.offer(8, SlotStatus::Completed);
        drop(events);
        assert!(matches!(ready(&mut stream), Some(Some(SlotEvent::End(8)))));
        assert!(matches!(ready(&mut stream), Some(None)));
        assert_eq!(newest.load(Ordering::Relaxed), 8);
    }

    #[test]
    fn the_newest_slot_never_moves_back_and_moves_only_when_an_event_is_read() {
        let (events, received) = slot_events();
        let newest = Arc::new(AtomicU64::new(5));
        let mut stream = observed_slots(received, newest.clone());
        events.offer(9, SlotStatus::FirstShredReceived);
        // Offered, not read: the tracker has not seen the slot yet.
        assert_eq!(newest.load(Ordering::Relaxed), 5);
        assert!(matches!(
            ready(&mut stream),
            Some(Some(SlotEvent::Start(9)))
        ));
        assert_eq!(newest.load(Ordering::Relaxed), 9);
        // A late event for an older slot is passed on and leaves the newest.
        events.offer(3, SlotStatus::Completed);
        assert!(matches!(ready(&mut stream), Some(Some(SlotEvent::End(3)))));
        assert_eq!(newest.load(Ordering::Relaxed), 9);
    }

    #[tokio::test]
    async fn a_waiting_slot_stream_wakes_when_an_event_is_offered() {
        let (events, received) = slot_events();
        let mut stream = observed_slots(received, Arc::new(AtomicU64::new(0)));
        let reader = tokio::spawn(async move { stream.next().await });
        // Let the reader park on the empty channel before the offer.
        tokio::task::yield_now().await;
        events.offer(4, SlotStatus::FirstShredReceived);
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), reader)
            .await
            .expect("the reader wakes")
            .expect("the reader does not panic");
        assert!(matches!(event, Some(SlotEvent::Start(4))));
    }

    struct Operator;

    #[async_trait]
    impl sender::TransactionSender for Operator {
        fn label(&self) -> &str {
            "operator-policy"
        }
        async fn broadcast(&self, _: &Outgoing) -> Result<Followup, String> {
            Ok(None)
        }
        async fn rebroadcast(&self, _: &Outgoing, _: u16) -> Result<(), String> {
            Ok(())
        }
    }

    fn config_with(sender: Option<&str>) -> TpuConfig {
        let mut config: TpuConfig = serde_json::from_str("{}").unwrap();
        config.sender = sender.map(str::to_string);
        config
    }

    #[test]
    fn an_operator_sender_replaces_mtx_s_policy_only_when_chosen() {
        let routes = RouteSet::default();
        let senders: Vec<Arc<dyn sender::TransactionSender>> = vec![Arc::new(Operator)];
        let chosen = sender_policy(
            &config_with(Some("operator-policy")),
            &routes,
            senders.clone(),
        );
        assert_eq!(chosen.unwrap().label(), "operator-policy");
        let default = sender_policy(&config_with(None), &routes, senders.clone()).unwrap();
        assert_eq!(default.label(), "mtx", "registered but not chosen");
        let missing = sender_policy(&config_with(Some("nobody")), &routes, senders);
        assert!(missing.is_err());
        let crowd =
            vec![Arc::new(Operator) as Arc<dyn sender::TransactionSender>; sender::SENDERS_MAX + 1];
        assert!(sender_policy(&config_with(None), &routes, crowd).is_err());
    }

    #[tokio::test]
    async fn a_fanout_past_the_limit_is_refused() {
        let (_, slots) = slot_events();
        let config = TpuConfig {
            identity: None,
            fanout: FANOUT_MAX + 1,
            preflight: false,
            delivery: DeliveryConfig::default(),
            leader_discovery: Default::default(),
            submission_rpc_url: None,
            jito_submission_url: None,
            harmonic_bundle_url: None,
            jito_bundle_url: None,
            jito_auth_uuid: None,
            jito_tip_floor_url: None,
            priority: None,
            routes: None,
            sender: None,
        };
        let error = Tpu::start(&config, "http://127.0.0.1:1", slots)
            .await
            .err()
            .expect("refused");
        assert!(error.contains("fanout"), "{error}");
    }
}
