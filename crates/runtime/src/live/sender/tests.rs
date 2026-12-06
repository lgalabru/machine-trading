use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU16, Ordering},
};

use async_trait::async_trait;
use mtx_core::delivery::Transport;

use super::*;
use crate::live::routes::{RouteSet, SignedWire, TransactionRoute};

/// A route that answers as told and remembers nothing: the core records.
struct Answer(&'static str, bool);

#[async_trait]
impl TransactionRoute for Answer {
    fn label(&self) -> &str {
        self.0
    }
    async fn submit(&self, _: &SignedWire, _: &RouteContext) -> Result<(), String> {
        if self.1 {
            Ok(())
        } else {
            Err(format!("{} refused", self.0))
        }
    }
}

/// A pending send with the given routes: records each `via` and claim.
struct Core {
    wire: SignedWire,
    routes: RouteSet,
    attempts_max: u16,
    claimed: AtomicU16,
    sent: Mutex<Vec<(Transport, u16)>>,
}

impl Core {
    fn new(routes: RouteSet, attempts_max: u16) -> Arc<Self> {
        let payer = solana_pubkey::Pubkey::new_unique();
        let message = solana_transaction::Message::new(&[], Some(&payer));
        let mut transaction = solana_transaction::versioned::VersionedTransaction::from(
            solana_transaction::Transaction::new_unsigned(message),
        );
        transaction.signatures = vec![solana_transaction::Signature::default()];
        Arc::new(Self {
            wire: SignedWire::new(transaction, bytes::Bytes::from_static(&[1, 2, 3])).unwrap(),
            routes,
            attempts_max,
            claimed: AtomicU16::new(0),
            sent: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl OutgoingCore for Core {
    fn wire(&self) -> &SignedWire {
        &self.wire
    }
    fn routes(&self) -> &RouteSet {
        &self.routes
    }
    fn context(&self, attempt: u16) -> RouteContext {
        RouteContext {
            feed_slot: None,
            leaders: None,
            attempt,
            within: std::time::Duration::from_millis(10),
        }
    }
    fn claim_attempts(&self, through: u16) -> Result<(), String> {
        if !(1..=self.attempts_max).contains(&through) {
            return Err("past attempts_max".into());
        }
        self.claimed.fetch_max(through, Ordering::Relaxed);
        Ok(())
    }
    async fn via(&self, transport: Transport, attempt: u16) -> Result<(), String> {
        self.claim_attempts(attempt)?;
        self.sent.lock().unwrap().push((transport, attempt));
        let route = self.routes.get(transport).ok_or("route not configured")?;
        route.submit(&self.wire, &self.context(attempt)).await
    }
}

fn routes(tpu_accepts: bool) -> RouteSet {
    RouteSet::default()
        .with_builtin(Transport::Tpu, Arc::new(Answer("tpu", tpu_accepts)))
        .with_builtin(Transport::Rpc, Arc::new(Answer("rpc", true)))
        .with_builtin(Transport::Jito, Arc::new(Answer("jito", true)))
        .with_operator(Arc::new(Answer("relay", true)))
        .unwrap()
}

fn delivery(immediate_rpc: bool, rpc_fallback: bool) -> DeliveryConfig {
    DeliveryConfig {
        immediate_rpc,
        rpc_fallback,
        attempts_max: 4,
        ..DeliveryConfig::default()
    }
}

#[test]
fn the_flags_choose_the_plan_they_always_did() {
    let routes = routes(true);
    let fallback = RoutePlan::from_flags(&delivery(false, true), &routes);
    assert_eq!(fallback.primary, Transport::Tpu);
    assert_eq!(fallback.fallback, Some(Transport::Rpc));
    assert!(fallback.hedges.is_empty());
    assert_eq!(
        (fallback.retry(2), fallback.retry(3), fallback.retry(9)),
        (Transport::Rpc, Transport::Tpu, Transport::Tpu)
    );
    let immediate = RoutePlan::from_flags(&delivery(true, true), &routes);
    assert_eq!(immediate.fallback, None);
    assert_eq!(immediate.hedges, vec![Transport::Rpc, Transport::Jito]);
    let plain = RoutePlan::from_flags(&delivery(false, false), &routes);
    assert_eq!((plain.fallback, plain.retry(2)), (None, Transport::Tpu));
}

#[test]
fn a_plan_names_only_configured_routes_within_its_bounds() {
    let routes = routes(true);
    let parse = |json: &str| serde_json::from_str::<RoutePlanConfig>(json);
    let plan = parse(r#"{"primary":"operator:relay","hedges":["tpu"],"retries":["rpc"]}"#).unwrap();
    let plan = RoutePlan::resolve(&plan, &delivery(false, true), &routes).unwrap();
    assert_eq!(plan.primary, Transport::Operator(0));
    assert_eq!(plan.retry(5), Transport::Rpc);
    for refused in [
        r#"{"primary":"independent_rpc"}"#,
        r#"{"primary":"operator:nobody"}"#,
        r#"{"primary":"tpu","hedges":["rpc","jito","tpu","rpc","jito"]}"#,
    ] {
        let config = parse(refused).unwrap();
        assert!(
            RoutePlan::resolve(&config, &delivery(false, true), &routes).is_err(),
            "{refused}"
        );
    }
    assert!(parse(r#"{"primary":"carrier-pigeon"}"#).is_err());
    assert!(parse(r#"{"primary":"operator:"}"#).is_err());
    assert!(parse(r#"{"primary":"tpu","extra":1}"#).is_err());
    let wide = parse(r#"{"primary":"tpu","hedges":["rpc","jito","operator:relay"]}"#).unwrap();
    let narrow = DeliveryConfig {
        attempts_max: 3,
        ..delivery(false, true)
    };
    assert!(
        RoutePlan::resolve(&wide, &narrow, &routes).is_err(),
        "first broadcast past attempts_max"
    );
}

#[tokio::test]
async fn hedges_follow_an_accepted_primary_and_claim_their_attempts() {
    let core = Core::new(routes(true), 4);
    let policy = RoutePolicy::new(RoutePlan::from_flags(&delivery(true, true), &core.routes));
    let outgoing = Outgoing(core.clone());
    let followup = policy.broadcast(&outgoing).await.unwrap();
    assert_eq!(*core.sent.lock().unwrap(), vec![(Transport::Tpu, 1)]);
    assert_eq!(
        core.claimed.load(Ordering::Relaxed),
        3,
        "retries number on after the hedges"
    );
    followup.expect("hedges run beside the watch").await;
    let sent = core.sent.lock().unwrap().clone();
    assert_eq!(sent[1..], [(Transport::Rpc, 2), (Transport::Jito, 3)]);
}

#[tokio::test]
async fn a_refused_primary_falls_back_or_races_its_hedges_at_once() {
    let core = Core::new(routes(false), 4);
    let fallback = RoutePolicy::new(RoutePlan::from_flags(&delivery(false, true), &core.routes));
    assert!(
        fallback
            .broadcast(&Outgoing(core.clone()))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        *core.sent.lock().unwrap(),
        vec![(Transport::Tpu, 1), (Transport::Rpc, 2)]
    );
    let core = Core::new(routes(false), 4);
    let hedged = RoutePolicy::new(RoutePlan::from_flags(&delivery(true, true), &core.routes));
    assert!(
        hedged
            .broadcast(&Outgoing(core.clone()))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        core.sent.lock().unwrap().len(),
        3,
        "primary then both hedges"
    );
    let core = Core::new(routes(false), 4);
    let alone = RoutePolicy::new(RoutePlan::from_flags(&delivery(false, false), &core.routes));
    assert!(
        alone.broadcast(&Outgoing(core.clone())).await.is_err(),
        "nothing to fall back to"
    );
}

#[tokio::test]
async fn retries_take_the_plan_s_route_for_their_attempt() {
    let core = Core::new(routes(true), 4);
    let policy = RoutePolicy::new(RoutePlan::from_flags(&delivery(false, true), &core.routes));
    let outgoing = Outgoing(core.clone());
    policy.rebroadcast(&outgoing, 2).await.unwrap();
    policy.rebroadcast(&outgoing, 3).await.unwrap();
    assert_eq!(
        *core.sent.lock().unwrap(),
        vec![(Transport::Rpc, 2), (Transport::Tpu, 3)]
    );
    assert!(
        outgoing.via(Transport::Tpu, 5).await.is_err(),
        "past attempts_max"
    );
}
