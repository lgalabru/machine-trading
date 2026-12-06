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
        atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use base64::Engine;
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
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;

use super::{
    delivery::{Delivery, DeliveryConfig, Fate, Observation, watch},
    routes::{
        EndpointRoute, NodeRpcRoute, RouteContext, RouteSet, SignedWire, TpuRoute, TransactionRoute,
    },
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
    #[serde(default)]
    pub priority: Option<super::priority::Config>,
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
            .field("priority", &self.priority.is_some())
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
        if self.jito_submission_url.is_some()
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

/// The channel slot events cross from the feed to the leader tracker.
pub fn slot_events() -> (SlotEvents, mpsc::Receiver<SlotEvent>) {
    let (sender, receiver) = mpsc::channel(SLOT_EVENTS_MAX);
    (SlotEvents(sender), receiver)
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
    pub(crate) priority: Option<Arc<super::priority::Prices>>,
    delivery: DeliveryConfig,
    /// A permit for each send watched for its fate
    /// ([`CONFIRMS_IN_FLIGHT_MAX`]).
    confirms: Arc<tokio::sync::Semaphore>,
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
        Self::start_with_routes(config, rpc_url, slots, Vec::new()).await
    }

    /// As [`Tpu::start`], with the operator's routes beside mtx's: each is
    /// addressed as `Transport::Operator(index)`, in this order.
    pub async fn start_with_routes(
        config: &TpuConfig,
        rpc_url: &str,
        slots: mpsc::Receiver<SlotEvent>,
        operator_routes: Vec<Arc<dyn TransactionRoute>>,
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
            tokio_stream::wrappers::ReceiverStream::new(slots).map(move |event| {
                let value = match event {
                    SlotEvent::Start(slot) | SlotEvent::End(slot) => slot,
                };
                observed_slot.fetch_max(value, Ordering::Relaxed);
                event
            }),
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
            submission_rpc.iter().chain(jito.iter()).cloned().collect(),
            cancel.child_token(),
        );
        let routes = routes(
            sender.clone(),
            node_rpc,
            submission_rpc,
            jito,
            operator_routes,
        )?;
        Ok(Self {
            priority,
            leaders,
            slot,
            fanout: u8::try_from(config.fanout).expect("validated fanout"),
            configured_identity: config.identity.is_some(),
            sender,
            routes,
            delivery: config.delivery,
            confirms: Arc::new(tokio::sync::Semaphore::new(CONFIRMS_IN_FLIGHT_MAX)),
            _client: client,
            cancel,
        })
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

/// mtx's routes, as configured, then the operator's.
fn routes(
    tpu: TransactionSender,
    node_rpc: Arc<solana_rpc_client::nonblocking::rpc_client::RpcClient>,
    independent_rpc: Option<super::submission::Endpoint>,
    jito: Option<super::submission::Endpoint>,
    operator: Vec<Arc<dyn TransactionRoute>>,
) -> Result<RouteSet, String> {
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
}

impl TpuChainClient {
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
        }
    }

    fn pending(&self, transaction: &VersionedTransaction) -> Result<Pending, ChainError> {
        self.pending_with_context(transaction, None)
    }
    fn pending_with_context(
        &self,
        transaction: &VersionedTransaction,
        context: Option<mtx_kit::chain::tx::SubmissionContext>,
    ) -> Result<Pending, ChainError> {
        if context.is_some_and(|value| value.is_expired()) {
            return Err(ChainError::NotSubmitted(
                "quote expired before transport".into(),
            ));
        }
        let bytes = prepare(transaction).map_err(ChainError::Rpc)?;
        let wire = SignedWire::new(transaction.clone(), bytes).map_err(ChainError::Rpc)?;
        let pending = Pending {
            strategy: self.strategy.clone(),
            events: self.events.clone(),
            rpc: self.rpc.clone(),
            tpu: self.tpu.clone(),
            wire,
            created: tokio::time::Instant::now(),
            context,
            initial_attempts: AtomicU16::new(0),
            observed_levels: AtomicU16::new(0),
            supplemental_pending: AtomicBool::new(false),
        };
        let (compute_unit_limit, compute_unit_price_micro_lamports) = compute_budget(transaction);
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
        pending.initial().await.map_err(ChainError::Rpc)?;
        let signature = pending.wire.signature();
        match pending.watch().await {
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
        pending.initial().await.map_err(ChainError::Rpc)?;
        let signature = pending.wire.signature();
        let sent_at = Instant::now();
        let (strategy, events) = (self.strategy.clone(), self.events.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let fate = tokio::select! {
                fate = pending.watch() => fate,
                () = pending.tpu.cancel.cancelled() => Fate::Unknown("delivery stopped with runtime".into()),
            };
            let after_us = u64::try_from(sent_at.elapsed().as_micros()).unwrap_or(u64::MAX);
            let (landed, slot, error) = match fate {
                Fate::Landed { slot } => (true, Some(slot), None),
                Fate::Failed { slot, error } => (false, Some(slot), Some(error.to_string())),
                Fate::Unknown(error) => (false, None, Some(error)),
            };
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

/// Solana's maximum packet payload.
pub(super) const PACKET_BYTES_MAX: usize = 1232;

// Serialize once; retries clone the byte handle.
fn prepare(transaction: &VersionedTransaction) -> Result<bytes::Bytes, String> {
    let mut buffer = [0_u8; PACKET_BYTES_MAX];
    let mut remaining = buffer.as_mut_slice();
    // A fixed writer refuses oversize input before allocating or walking an
    // unbounded message. Sanitize only after proving the encoded packet fits.
    wincode::serialize_into(&mut remaining, transaction).map_err(|e| e.to_string())?;
    let used = PACKET_BYTES_MAX - remaining.len();
    transaction.sanitize().map_err(|e| e.to_string())?;
    assert!(used > 0 && used <= PACKET_BYTES_MAX);
    Ok(bytes::Bytes::copy_from_slice(&buffer[..used]))
}

/// Decode only explicit v0/legacy compute settings. Missing is not zero: the
/// chain's defaults depend on the message and can change independently of us.
fn compute_budget(transaction: &VersionedTransaction) -> (Option<u32>, Option<u64>) {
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
    (limit, price)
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

struct Pending {
    strategy: String,
    events: super::events::Events,
    rpc: Arc<RpcChainClient>,
    tpu: Arc<Tpu>,
    wire: SignedWire,
    created: tokio::time::Instant,
    context: Option<mtx_kit::chain::tx::SubmissionContext>,
    initial_attempts: AtomicU16,
    observed_levels: AtomicU16,
    supplemental_pending: AtomicBool,
}

impl Pending {
    async fn initial(&self) -> Result<(), String> {
        if self.context.is_some_and(|value| value.is_expired()) {
            return Err("quote expired before initial broadcast".into());
        }
        if let Some(context) = self.context {
            tracing::info!(signature = %self.wire.signature(),
                quote_to_broadcast_us = u64::try_from(context.quote_started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "quote delivery timing");
        }
        self.initial_attempts.store(1, Ordering::Relaxed);
        let primary = super::delivery::attempt(self, 1, false).await;
        if self.tpu.delivery.immediate_rpc {
            let jito = self.tpu.routes.has(Transport::Jito);
            self.initial_attempts
                .store(if jito { 3 } else { 2 }, Ordering::Relaxed);
            if primary.is_ok() {
                self.supplemental_pending.store(true, Ordering::Relaxed);
                return Ok(());
            }
            return super::delivery::hedge_routes(self, self.rpc_route(), jito).await;
        }
        match primary {
            Ok(()) => Ok(()),
            Err(error) if self.tpu.delivery.rpc_fallback && self.tpu.delivery.attempts_max >= 2 => {
                tracing::debug!(%error, "TPU queue refused; trying RPC");
                self.initial_attempts.store(2, Ordering::Relaxed);
                super::delivery::attempt(self, 2, true).await
            }
            Err(error) => Err(error),
        }
    }
    fn rpc_route(&self) -> Transport {
        if self.tpu.routes.has(Transport::IndependentRpc) {
            Transport::IndependentRpc
        } else {
            Transport::Rpc
        }
    }
    async fn watch(&self) -> Fate {
        if self.supplemental_pending.swap(false, Ordering::Relaxed) {
            super::delivery::watch_hedged(
                self,
                self.tpu.delivery,
                self.rpc_route(),
                self.tpu.routes.has(Transport::Jito),
            )
            .await
        } else {
            watch(self, self.tpu.delivery).await
        }
    }
}

#[async_trait]
impl Delivery for Pending {
    fn initial_attempts(&self) -> u16 {
        self.initial_attempts.load(Ordering::Relaxed)
    }
    fn broadcast_remaining(&self) -> Duration {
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
        if self.context.is_some_and(|value| value.is_expired()) {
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

    async fn submit_route(&self, transport: Transport, attempt: u16) -> Result<(), String> {
        let route = self
            .tpu
            .routes
            .get(transport)
            .ok_or("route not configured")?;
        tracing::info!(counter.mtx_delivery_attempts = 1_u64, route = route.label(),
            bytes = self.wire.bytes().len(), signature = %self.wire.signature(),
            "submitting identical signed transaction");
        let feed_slot = self.feed_slot();
        let context = RouteContext {
            feed_slot,
            leaders: feed_slot.and_then(|slot| self.leader_context(slot)),
            attempt,
            within: super::delivery::REQUEST_WITHIN.min(self.broadcast_remaining()),
        };
        route.submit(&self.wire, &context).await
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

    #[test]
    fn oversized_or_unsigned_packets_are_refused() {
        assert!(prepare(&transaction(1232)).is_err());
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
        assert_eq!(compute_budget(&signed), (Some(120_000), Some(0)));
        assert_eq!(compute_budget(&transaction(10)), (None, None));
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
            priority: None,
        };
        let error = Tpu::start(&config, "http://127.0.0.1:1", slots)
            .await
            .err()
            .expect("refused");
        assert!(error.contains("fanout"), "{error}");
    }
}
