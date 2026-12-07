//! The paths a signed transaction takes to a leader (`docs/rfd/0006`).
//!
//! A [`TransactionRoute`] hands on bytes that are already signed: it never
//! sees a key and can't change what it sends. mtx's own routes (the leaders'
//! TPU, the node's RPC, an independent RPC and Jito) are implementations, and
//! an operator may register more ([`RouteSet::with_operator`]); each is
//! addressed by a [`Transport`], so the delivery traces stay typed.
//!
//! Every call is bounded by the caller (`delivery::attempt_route`), and risk
//! admission runs before any route is reached.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
pub use mtx_core::delivery::OPERATOR_ROUTES_MAX;
use mtx_core::{delivery::Transport, leader::LeaderContext};
use solana_commitment_config::CommitmentConfig;
use solana_transaction::{Signature, versioned::VersionedTransaction};

/// A transaction as it was signed: the same bytes on every route.
#[derive(Clone)]
pub struct SignedWire {
    transaction: Arc<VersionedTransaction>,
    bytes: bytes::Bytes,
    signature: Signature,
}

impl SignedWire {
    /// `bytes` must be `transaction`'s wire encoding, signed by its payer.
    pub(super) fn new(
        transaction: VersionedTransaction,
        bytes: bytes::Bytes,
    ) -> Result<Self, String> {
        let signature = *transaction
            .signatures
            .first()
            .ok_or("an unsigned transaction")?;
        assert!(!bytes.is_empty(), "a transaction encodes to some bytes");
        Ok(Self {
            transaction: Arc::new(transaction),
            bytes,
            signature,
        })
    }

    /// The signed transaction, read-only.
    pub fn transaction(&self) -> &VersionedTransaction {
        &self.transaction
    }

    /// Its wire encoding, as leaders receive it.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// A cheap handle on the same bytes.
    pub fn bytes_handle(&self) -> bytes::Bytes {
        self.bytes.clone()
    }

    pub fn signature(&self) -> Signature {
        self.signature
    }
}

/// What a route may know about the send in hand.
#[derive(Debug, Clone)]
pub struct RouteContext {
    /// The newest slot the leader tracker saw, not an inclusion slot.
    pub feed_slot: Option<u64>,
    /// The leaders the tracker expects from `feed_slot`.
    pub leaders: Option<LeaderContext>,
    /// The attempt this call is, from 1.
    pub attempt: u16,
    /// How long the caller waits for this call before counting it as timed
    /// out.
    pub within: Duration,
}

/// One path a signed transaction can take to a leader.
#[async_trait]
pub trait TransactionRoute: Send + Sync + 'static {
    /// For logs. Operator text: it never enters the event protocol.
    fn label(&self) -> &str;

    /// Hand `wire` on. `Ok` means the route accepted it, never that it
    /// landed. Must not block the thread: the caller bounds it by awaiting.
    async fn submit(&self, wire: &SignedWire, context: &RouteContext) -> Result<(), String>;
}

/// The routes a runtime can send over, each under its [`Transport`].
#[derive(Clone, Default)]
pub struct RouteSet {
    tpu: Option<Arc<dyn TransactionRoute>>,
    rpc: Option<Arc<dyn TransactionRoute>>,
    independent_rpc: Option<Arc<dyn TransactionRoute>>,
    jito: Option<Arc<dyn TransactionRoute>>,
    harmonic_bundle: Option<Arc<dyn TransactionRoute>>,
    jito_bundle: Option<Arc<dyn TransactionRoute>>,
    operator: Vec<Arc<dyn TransactionRoute>>,
}

impl RouteSet {
    pub(super) fn with_builtin(
        mut self,
        transport: Transport,
        route: Arc<dyn TransactionRoute>,
    ) -> Self {
        let slot = match transport {
            Transport::Tpu => &mut self.tpu,
            Transport::Rpc => &mut self.rpc,
            Transport::IndependentRpc => &mut self.independent_rpc,
            Transport::Jito => &mut self.jito,
            Transport::HarmonicBundle => &mut self.harmonic_bundle,
            Transport::JitoBundle => &mut self.jito_bundle,
            Transport::Operator(_) => unreachable!("operator routes go through with_operator"),
        };
        assert!(slot.is_none(), "each built-in route is set once");
        *slot = Some(route);
        self
    }

    /// Add an operator's route: refused past [`OPERATOR_ROUTES_MAX`] or under
    /// a label already taken.
    pub fn with_operator(mut self, route: Arc<dyn TransactionRoute>) -> Result<Self, String> {
        if self.operator.len() >= OPERATOR_ROUTES_MAX {
            return Err(format!("at most {OPERATOR_ROUTES_MAX} operator routes"));
        }
        if self.operator_index(route.label()).is_some() {
            return Err(format!("two operator routes labelled {}", route.label()));
        }
        self.operator.push(route);
        Ok(self)
    }

    /// The route under `transport`, if configured.
    pub fn get(&self, transport: Transport) -> Option<&Arc<dyn TransactionRoute>> {
        match transport {
            Transport::Tpu => self.tpu.as_ref(),
            Transport::Rpc => self.rpc.as_ref(),
            Transport::IndependentRpc => self.independent_rpc.as_ref(),
            Transport::Jito => self.jito.as_ref(),
            Transport::HarmonicBundle => self.harmonic_bundle.as_ref(),
            Transport::JitoBundle => self.jito_bundle.as_ref(),
            Transport::Operator(index) => self.operator.get(usize::from(index)),
        }
    }

    /// The transport of the operator route labelled `label`.
    pub fn operator_index(&self, label: &str) -> Option<Transport> {
        let index = self
            .operator
            .iter()
            .position(|route| route.label() == label)?;
        Some(Transport::Operator(
            u8::try_from(index).expect("bounded by OPERATOR_ROUTES_MAX"),
        ))
    }

    pub fn has(&self, transport: Transport) -> bool {
        self.get(transport).is_some()
    }
}

/// The leaders' TPU, over the QUIC client's queue.
pub(super) struct TpuRoute(pub(super) solana_tpu_client_next::TransactionSender);

#[async_trait]
impl TransactionRoute for TpuRoute {
    fn label(&self) -> &str {
        "tpu"
    }

    async fn submit(&self, wire: &SignedWire, _context: &RouteContext) -> Result<(), String> {
        assert!(wire.bytes().len() <= super::tpu::PACKET_BYTES_MAX);
        self.0
            .try_send_transaction(wire.bytes_handle())
            .map_err(|e| format!("the TPU client: {e}"))
    }
}

/// The node's RPC, with no preflight and no RPC-side retries.
pub(super) struct NodeRpcRoute(
    pub(super) Arc<solana_rpc_client::nonblocking::rpc_client::RpcClient>,
);

#[async_trait]
impl TransactionRoute for NodeRpcRoute {
    fn label(&self) -> &str {
        "rpc"
    }

    async fn submit(&self, wire: &SignedWire, _context: &RouteContext) -> Result<(), String> {
        let config = solana_rpc_client_api::config::RpcSendTransactionConfig {
            skip_preflight: true,
            preflight_commitment: Some(CommitmentConfig::confirmed().commitment),
            max_retries: Some(0),
            ..Default::default()
        };
        let signature = self
            .0
            .send_transaction_with_config(wire.transaction(), config)
            .await
            .map_err(super::tpu::rpc_send_diagnostic)?;
        if signature != wire.signature() {
            return Err("RPC returned a different signature".into());
        }
        Ok(())
    }
}

/// A `sendTransaction` endpoint other than the node: an independent RPC or
/// Jito's.
pub(super) struct EndpointRoute {
    pub(super) label: &'static str,
    pub(super) endpoint: super::submission::Endpoint,
}

#[async_trait]
impl TransactionRoute for EndpointRoute {
    fn label(&self) -> &str {
        self.label
    }

    async fn submit(&self, wire: &SignedWire, _context: &RouteContext) -> Result<(), String> {
        self.endpoint.send(wire.bytes(), wire.signature()).await
    }
}

/// A one-transaction bundle endpoint (Harmonic's or Jito's block engine):
/// the builder drops the bundle if its transaction reverts.
pub(super) struct BundleRoute {
    pub(super) label: &'static str,
    pub(super) endpoint: super::submission::Endpoint,
}

#[async_trait]
impl TransactionRoute for BundleRoute {
    fn label(&self) -> &str {
        self.label
    }

    async fn submit(&self, wire: &SignedWire, context: &RouteContext) -> Result<(), String> {
        let bundle_id = self.endpoint.send_bundle(wire.bytes()).await?;
        // The engine's id is the handle its status API and support take; the
        // receipt watch still decides the fate from the chain.
        tracing::info!(route = self.label, %bundle_id, signature = %wire.signature(),
            attempt = context.attempt, feed_slot = ?context.feed_slot, "bundle accepted");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Named(&'static str);

    #[async_trait]
    impl TransactionRoute for Named {
        fn label(&self) -> &str {
            self.0
        }
        async fn submit(&self, _: &SignedWire, _: &RouteContext) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn operator_routes_are_bounded_and_uniquely_labelled() {
        let mut routes = RouteSet::default();
        for index in 0..OPERATOR_ROUTES_MAX {
            let label: &'static str = Box::leak(format!("relay-{index}").into_boxed_str());
            routes = routes.with_operator(Arc::new(Named(label))).unwrap();
        }
        let full = routes.clone().with_operator(Arc::new(Named("one-more")));
        assert!(full.is_err(), "past the bound");
        let routes = RouteSet::default()
            .with_operator(Arc::new(Named("relay")))
            .unwrap();
        assert!(
            routes
                .clone()
                .with_operator(Arc::new(Named("relay")))
                .is_err()
        );
        assert_eq!(routes.operator_index("relay"), Some(Transport::Operator(0)));
        assert!(routes.has(Transport::Operator(0)));
        assert!(!routes.has(Transport::Operator(1)));
        assert!(!routes.has(Transport::Tpu), "nothing built in unless set");
    }

    #[test]
    fn a_route_is_a_signed_transaction_s_bytes_only() {
        let payer = solana_pubkey::Pubkey::new_unique();
        let message = solana_transaction::Message::new(&[], Some(&payer));
        let unsigned =
            VersionedTransaction::from(solana_transaction::Transaction::new_unsigned(message));
        assert!(
            SignedWire::new(
                VersionedTransaction {
                    signatures: Vec::new(),
                    ..unsigned
                },
                bytes::Bytes::from_static(&[1])
            )
            .is_err(),
            "no signature, no wire"
        );
    }
}
