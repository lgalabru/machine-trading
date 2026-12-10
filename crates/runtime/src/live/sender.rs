//! How a signed transaction is delivered: which routes, when, how often
//! (`docs/rfd/0006`).
//!
//! A [`TransactionSender`] owns that policy. mtx's own ([`RoutePolicy`]) is
//! the default; an operator may replace it entirely. Whatever the sender, mtx
//! keeps what protects funds outside it: risk admission before the send, the
//! signature (a sender gets the signed bytes only, through [`Outgoing`]),
//! a deadline on every call it makes into the sender, and the receipt watch,
//! which reads the chain on its own and decides the transaction's fate.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use mtx_core::{delivery::Transport, leader::Ingress};
use serde::Deserialize;

use super::{
    delivery::DeliveryConfig,
    routes::{RouteContext, RouteSet, SignedWire},
};

/// The longest mtx waits on one call into a sender: a primary route, its
/// fallback and a hedge, each bounded by [`REQUEST_WITHIN`](super::delivery::REQUEST_WITHIN).
pub const SENDER_CALL_WITHIN: Duration = Duration::from_secs(3);
/// The most attempts a bundle's forced route makes. A bundle is decided for
/// the newest slot's leader and the next's; three attempts at the retry
/// pace cover both. Block engines take a resent identical bundle as the
/// same one and rate-limit unauthenticated senders, so more attempts only
/// risk refusals.
pub const BUNDLE_ATTEMPTS_MAX: u16 = 3;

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

/// A send's first broadcast: over its forced route alone (`only`, a tipped
/// bundle's), else by `policy`. Bounded by [`SENDER_CALL_WITHIN`].
pub(super) async fn broadcast(
    policy: &dyn TransactionSender,
    outgoing: &Outgoing,
    only: Option<Transport>,
) -> Result<Followup, String> {
    let Some(route) = only else {
        return tokio::time::timeout(SENDER_CALL_WITHIN, policy.broadcast(outgoing))
            .await
            .map_err(|_| format!("the sender's broadcast exceeded {SENDER_CALL_WITHIN:?}"))?;
    };
    // Past the policy: no hedge, fallback or followup may carry these bytes.
    tokio::time::timeout(SENDER_CALL_WITHIN, outgoing.via(route, 1))
        .await
        .map_err(|_| format!("the {route:?} broadcast exceeded {SENDER_CALL_WITHIN:?}"))??;
    Ok(None)
}

/// A send's retry `attempt`: its forced route again, else `policy`'s choice.
pub(super) async fn rebroadcast(
    policy: &dyn TransactionSender,
    outgoing: &Outgoing,
    only: Option<Transport>,
    attempt: u16,
) -> Result<(), String> {
    assert!(attempt >= 2, "attempt 1 is the broadcast");
    let is_bundle = matches!(
        only,
        Some(Transport::JitoBundle | Transport::HarmonicBundle)
    );
    if is_bundle && attempt > BUNDLE_ATTEMPTS_MAX {
        // Sent enough: the receipt watch keeps watching for it.
        return Ok(());
    }
    let retry = async {
        match only {
            Some(route) => outgoing.via(route, attempt).await,
            None => policy.rebroadcast(outgoing, attempt).await,
        }
    };
    tokio::time::timeout(SENDER_CALL_WITHIN, retry)
        .await
        .map_err(|_| format!("the sender's rebroadcast exceeded {SENDER_CALL_WITHIN:?}"))?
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
/// `jito`, `harmonic_bundle`, `jito_bundle`, or `operator:<label>`.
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
            "harmonic_bundle" => Transport::HarmonicBundle,
            "jito_bundle" => Transport::JitoBundle,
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

/// `control.tpu.routes`: the default policy's roles, by route name, and
/// optionally other roles for leaders of one ingress kind (`by_ingress`):
/// a Harmonic leader takes bundles from its builder, a Jito or BAM one sits
/// behind a relayer, and the roles that reach each differ.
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
    /// Roles for leaders of an ingress kind, chosen by the leader producing
    /// the newest slot when each attempt starts. A leader of another kind,
    /// or one the schedule doesn't place, gets the roles above.
    #[serde(default)]
    pub by_ingress: BTreeMap<Ingress, RouteRolesConfig>,
}

/// One ingress kind's roles, as `by_ingress` names them.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteRolesConfig {
    pub primary: RouteName,
    #[serde(default)]
    pub fallback: Option<RouteName>,
    #[serde(default)]
    pub hedges: Vec<RouteName>,
    #[serde(default)]
    pub retries: Vec<RouteName>,
}

/// One set of roles, resolved against the configured routes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Roles {
    primary: Transport,
    fallback: Option<Transport>,
    hedges: Vec<Transport>,
    retries: Vec<Transport>,
}

impl Roles {
    fn resolve(
        names: (&RouteName, Option<&RouteName>, &[RouteName], &[RouteName]),
        delivery: &DeliveryConfig,
        routes: &RouteSet,
    ) -> Result<Self, String> {
        let (primary, fallback, hedges, retries) = names;
        let all = std::iter::once(primary)
            .chain(fallback)
            .chain(hedges)
            .chain(retries);
        if all
            .into_iter()
            .any(|name| *name == RouteName::Builtin(Transport::JitoBundle))
        {
            // An untipped bundle loses every auction; the route carries only
            // the tipped round trips `pools.bundle` builds, on its own.
            return Err("jito_bundle is not a plan route: `pools.bundle` uses it".into());
        }
        if hedges.len() > HEDGES_MAX {
            return Err(format!("at most {HEDGES_MAX} hedges"));
        }
        let many = |names: &[RouteName]| -> Result<Vec<Transport>, String> {
            names.iter().map(|name| name.resolve(routes)).collect()
        };
        let roles = Self {
            primary: primary.resolve(routes)?,
            fallback: fallback.map(|name| name.resolve(routes)).transpose()?,
            hedges: many(hedges)?,
            retries: many(retries)?,
        };
        let first = 1 + roles
            .hedges
            .len()
            .max(usize::from(roles.fallback.is_some()));
        if first > usize::from(delivery.attempts_max) {
            return Err("the first broadcast's routes exceed delivery.attempts_max".into());
        }
        Ok(roles)
    }

    /// The route of retry `attempt` (from 2).
    fn retry(&self, attempt: u16) -> Transport {
        assert!(attempt >= 2, "attempt 1 is the broadcast");
        let index = usize::from(attempt - 2).min(self.retries.len().saturating_sub(1));
        self.retries.get(index).copied().unwrap_or(self.primary)
    }
}

/// The default policy's roles, resolved against the configured routes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePlan {
    default: Roles,
    by_ingress: BTreeMap<Ingress, Roles>,
}

impl RoutePlan {
    /// The plan a configuration without `routes` always had: the TPU first,
    /// then the RPC flags of [`DeliveryConfig`], for every leader.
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
        let default = Roles {
            primary: Transport::Tpu,
            fallback,
            hedges,
            retries,
        };
        Self {
            default,
            by_ingress: BTreeMap::new(),
        }
    }

    pub fn resolve(
        config: &RoutePlanConfig,
        delivery: &DeliveryConfig,
        routes: &RouteSet,
    ) -> Result<Self, String> {
        let default = Roles::resolve(
            (
                &config.primary,
                config.fallback.as_ref(),
                &config.hedges,
                &config.retries,
            ),
            delivery,
            routes,
        )?;
        let mut by_ingress = BTreeMap::new();
        for (ingress, roles) in &config.by_ingress {
            let names = (
                &roles.primary,
                roles.fallback.as_ref(),
                &roles.hedges[..],
                &roles.retries[..],
            );
            let resolved = Roles::resolve(names, delivery, routes)
                .map_err(|error| format!("by_ingress.{ingress:?}: {error}"))?;
            by_ingress.insert(*ingress, resolved);
        }
        Ok(Self {
            default,
            by_ingress,
        })
    }

    /// The roles for a leader of `ingress`; none known, the default ones.
    fn roles(&self, ingress: Option<Ingress>) -> &Roles {
        ingress
            .and_then(|ingress| self.by_ingress.get(&ingress))
            .unwrap_or(&self.default)
    }
}

/// The ingress of the leader producing the newest slot as `context` saw it:
/// none when the schedule doesn't place that slot or the leader's client is
/// unreported.
fn current_ingress(context: &RouteContext) -> Option<Ingress> {
    let slot = context.feed_slot?;
    let leader = context.leaders.as_ref()?.leader_at(slot)?;
    Some(leader.client.as_ref()?.client.ingress())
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

    fn hedges(outgoing: &Outgoing, roles: &Roles) -> BoxFuture<'static, Result<(), String>> {
        let (outgoing, hedges) = (outgoing.clone(), roles.hedges.clone());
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
        let roles = self.plan.roles(current_ingress(&outgoing.context(1)));
        let primary = outgoing.via(roles.primary, 1).await;
        if !roles.hedges.is_empty() {
            let last = u16::try_from(1 + roles.hedges.len()).expect("bounded by HEDGES_MAX");
            outgoing.claim_attempts(last)?;
            let hedges = Self::hedges(outgoing, roles);
            if primary.is_ok() {
                return Ok(Some(Box::pin(async move {
                    if let Err(error) = hedges.await {
                        tracing::debug!(%error, "independent routes did not acknowledge");
                    }
                })));
            }
            return hedges.await.map(|()| None);
        }
        match (primary, roles.fallback) {
            (Ok(()), _) => Ok(None),
            (Err(error), Some(fallback)) => {
                tracing::debug!(%error, "primary route refused; trying the fallback");
                outgoing.claim_attempts(2)?;
                outgoing.via(fallback, 2).await.map(|()| None)
            }
            (Err(error), None) => Err(error),
        }
    }

    /// A retry follows the leader producing the newest slot now, which may
    /// not be the broadcast's.
    async fn rebroadcast(&self, outgoing: &Outgoing, attempt: u16) -> Result<(), String> {
        let roles = self.plan.roles(current_ingress(&outgoing.context(attempt)));
        outgoing.via(roles.retry(attempt), attempt).await
    }
}

#[cfg(test)]
mod tests;
