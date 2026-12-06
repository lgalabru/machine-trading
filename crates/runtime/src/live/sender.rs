//! How a signed transaction is delivered: which routes, when, how often
//! (`docs/rfd/0006`).
//!
//! A [`TransactionSender`] owns that policy. mtx's own ([`RoutePolicy`]) is
//! the default; an operator may replace it entirely. Whatever the sender, mtx
//! keeps what protects funds outside it: risk admission before the send, the
//! signature (a sender gets the signed bytes only, through [`Outgoing`]),
//! a deadline on every call it makes into the sender, and the receipt watch,
//! which reads the chain on its own and decides the transaction's fate.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use mtx_core::delivery::Transport;
use serde::Deserialize;

use super::{
    delivery::DeliveryConfig,
    routes::{RouteContext, RouteSet, SignedWire},
};

/// The longest mtx waits on one call into a sender: a primary route, its
/// fallback and a hedge, each bounded by [`REQUEST_WITHIN`](super::delivery::REQUEST_WITHIN).
pub const SENDER_CALL_WITHIN: Duration = Duration::from_secs(3);

/// The most hedges a route plan races beside its primary: past a few, a
/// send only costs bandwidth.
pub const HEDGES_MAX: usize = 4;

/// The most operator senders a runtime registers; one is used.
pub const SENDERS_MAX: usize = 4;

/// Work a sender leaves running after its broadcast returns: mtx runs it
/// beside the receipt watch and drops it once the fate is known.
pub type Followup = Option<BoxFuture<'static, ()>>;

/// A delivery policy.
#[async_trait]
pub trait TransactionSender: Send + Sync + 'static {
    /// For logs and configuration (`control.tpu.sender`).
    fn label(&self) -> &str;

    /// The first broadcast. `Ok` once the transaction is on its way; mtx
    /// then watches for its receipt, whatever the sender does next.
    async fn broadcast(&self, outgoing: &Outgoing) -> Result<Followup, String>;

    /// mtx's retry tick: the transaction is still unconfirmed, its blockhash
    /// valid and its broadcast window open. `attempt` counts from 2 and never
    /// passes `delivery.attempts_max`.
    async fn rebroadcast(&self, outgoing: &Outgoing, attempt: u16) -> Result<(), String>;
}

/// The send in hand, as a sender may touch it.
#[derive(Clone)]
pub struct Outgoing(pub(super) Arc<dyn OutgoingCore>);

/// What [`Outgoing`] reaches into: the runtime's pending send.
#[async_trait]
pub(super) trait OutgoingCore: Send + Sync {
    fn wire(&self) -> &SignedWire;
    fn routes(&self) -> &RouteSet;
    fn context(&self, attempt: u16) -> RouteContext;
    fn claim_attempts(&self, through: u16) -> Result<(), String>;
    async fn via(&self, transport: Transport, attempt: u16) -> Result<(), String>;
}

impl Outgoing {
    pub fn wire(&self) -> &SignedWire {
        self.0.wire()
    }

    /// Whether a route is configured under `transport`.
    pub fn has_route(&self, transport: Transport) -> bool {
        self.0.routes().has(transport)
    }

    /// The operator route labelled `label`.
    pub fn operator_route(&self, label: &str) -> Option<Transport> {
        self.0.routes().operator_index(label)
    }

    pub fn context(&self, attempt: u16) -> RouteContext {
        self.0.context(attempt)
    }

    /// Send over a configured route as attempt `attempt`: traced, and bounded
    /// by [`REQUEST_WITHIN`](super::delivery::REQUEST_WITHIN) and the broadcast window.
    pub async fn via(&self, transport: Transport, attempt: u16) -> Result<(), String> {
        self.0.via(transport, attempt).await
    }

    /// Count attempts up to `through` as used by the broadcast, for ones a
    /// followup will make: mtx's retries number on from there.
    pub fn claim_attempts(&self, through: u16) -> Result<(), String> {
        self.0.claim_attempts(through)
    }
}

/// A route, as a configuration names it: `tpu`, `rpc`, `independent_rpc`,
/// `jito`, or `operator:<label>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteName {
    Builtin(Transport),
    Operator(String),
}

impl<'de> Deserialize<'de> for RouteName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        RouteName::parse(&text).map_err(serde::de::Error::custom)
    }
}

impl RouteName {
    fn parse(text: &str) -> Result<Self, String> {
        let builtin = match text {
            "tpu" => Transport::Tpu,
            "rpc" => Transport::Rpc,
            "independent_rpc" => Transport::IndependentRpc,
            "jito" => Transport::Jito,
            _ => {
                return match text.strip_prefix("operator:") {
                    Some(label) if !label.is_empty() => Ok(Self::Operator(label.into())),
                    _ => Err(format!("unknown route {text}")),
                };
            }
        };
        Ok(Self::Builtin(builtin))
    }

    fn resolve(&self, routes: &RouteSet) -> Result<Transport, String> {
        let transport = match self {
            Self::Builtin(transport) => *transport,
            Self::Operator(label) => routes
                .operator_index(label)
                .ok_or_else(|| format!("no operator route {label}"))?,
        };
        if !routes.has(transport) {
            return Err(format!("route {self:?} is not configured"));
        }
        Ok(transport)
    }
}

/// `control.tpu.routes`: the default policy's roles, by route name.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutePlanConfig {
    pub primary: RouteName,
    /// Tried once, at once, if the primary refuses: not with hedges.
    #[serde(default)]
    pub fallback: Option<RouteName>,
    /// Raced together once the primary accepts, or at once if it refuses.
    #[serde(default)]
    pub hedges: Vec<RouteName>,
    /// The route of each retry from attempt 2; the last repeats. Empty: the
    /// primary.
    #[serde(default)]
    pub retries: Vec<RouteName>,
}

/// The default policy's roles, resolved against the configured routes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePlan {
    primary: Transport,
    fallback: Option<Transport>,
    hedges: Vec<Transport>,
    retries: Vec<Transport>,
}

impl RoutePlan {
    /// The plan a configuration without `routes` always had: the TPU first,
    /// then the RPC flags of [`DeliveryConfig`].
    pub fn from_flags(delivery: &DeliveryConfig, routes: &RouteSet) -> Self {
        let rpc_hedge = match routes.has(Transport::IndependentRpc) {
            true => Transport::IndependentRpc,
            false => Transport::Rpc,
        };
        let (fallback, hedges) = match delivery.immediate_rpc {
            true => {
                let mut hedges = vec![rpc_hedge];
                if routes.has(Transport::Jito) {
                    hedges.push(Transport::Jito);
                }
                (None, hedges)
            }
            false if delivery.rpc_fallback && delivery.attempts_max >= 2 => {
                (Some(Transport::Rpc), Vec::new())
            }
            false => (None, Vec::new()),
        };
        let retries = match delivery.rpc_fallback {
            true => vec![Transport::Rpc, Transport::Tpu],
            false => vec![Transport::Tpu],
        };
        Self {
            primary: Transport::Tpu,
            fallback,
            hedges,
            retries,
        }
    }

    pub fn resolve(
        config: &RoutePlanConfig,
        delivery: &DeliveryConfig,
        routes: &RouteSet,
    ) -> Result<Self, String> {
        if config.hedges.len() > HEDGES_MAX {
            return Err(format!("at most {HEDGES_MAX} hedges"));
        }
        let many = |names: &[RouteName]| -> Result<Vec<Transport>, String> {
            names.iter().map(|name| name.resolve(routes)).collect()
        };
        let plan = Self {
            primary: config.primary.resolve(routes)?,
            fallback: config
                .fallback
                .as_ref()
                .map(|name| name.resolve(routes))
                .transpose()?,
            hedges: many(&config.hedges)?,
            retries: many(&config.retries)?,
        };
        let first = 1 + plan.hedges.len().max(usize::from(plan.fallback.is_some()));
        if first > usize::from(delivery.attempts_max) {
            return Err("the first broadcast's routes exceed delivery.attempts_max".into());
        }
        Ok(plan)
    }

    /// The route of retry `attempt` (from 2).
    fn retry(&self, attempt: u16) -> Transport {
        assert!(attempt >= 2, "attempt 1 is the broadcast");
        let index = usize::from(attempt - 2).min(self.retries.len().saturating_sub(1));
        self.retries.get(index).copied().unwrap_or(self.primary)
    }
}

/// mtx's delivery policy: a primary route, then either a fallback on refusal
/// or hedges raced beside the receipt watch, then retries on mtx's cadence.
pub struct RoutePolicy {
    plan: RoutePlan,
}

impl RoutePolicy {
    pub fn new(plan: RoutePlan) -> Self {
        Self { plan }
    }

    fn hedges(&self, outgoing: &Outgoing) -> BoxFuture<'static, Result<(), String>> {
        let (outgoing, hedges) = (outgoing.clone(), self.plan.hedges.clone());
        Box::pin(async move {
            let attempts = hedges.iter().zip(2_u16..).map(|(transport, attempt)| {
                let outgoing = outgoing.clone();
                async move { outgoing.via(*transport, attempt).await }
            });
            let results = futures_util::future::join_all(attempts).await;
            // One acknowledgment is enough (the receipt watch decides the
            // rest); with none, the last route's refusal says why.
            results
                .into_iter()
                .reduce(|first, next| first.or(next))
                .unwrap_or(Ok(()))
        })
    }
}

#[async_trait]
impl TransactionSender for RoutePolicy {
    fn label(&self) -> &str {
        "mtx"
    }

    async fn broadcast(&self, outgoing: &Outgoing) -> Result<Followup, String> {
        let primary = outgoing.via(self.plan.primary, 1).await;
        if !self.plan.hedges.is_empty() {
            let last = u16::try_from(1 + self.plan.hedges.len()).expect("bounded by HEDGES_MAX");
            outgoing.claim_attempts(last)?;
            let hedges = self.hedges(outgoing);
            if primary.is_ok() {
                return Ok(Some(Box::pin(async move {
                    if let Err(error) = hedges.await {
                        tracing::debug!(%error, "independent routes did not acknowledge");
                    }
                })));
            }
            return hedges.await.map(|()| None);
        }
        match (primary, self.plan.fallback) {
            (Ok(()), _) => Ok(None),
            (Err(error), Some(fallback)) => {
                tracing::debug!(%error, "primary route refused; trying the fallback");
                outgoing.claim_attempts(2)?;
                outgoing.via(fallback, 2).await.map(|()| None)
            }
            (Err(error), None) => Err(error),
        }
    }

    async fn rebroadcast(&self, outgoing: &Outgoing, attempt: u16) -> Result<(), String> {
        outgoing.via(self.plan.retry(attempt), attempt).await
    }
}

#[cfg(test)]
mod tests;
