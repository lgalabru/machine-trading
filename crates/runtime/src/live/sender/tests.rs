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

/// A relay that answers from a script, one answer per call, and refuses
/// once the script runs out: a rate limit that doesn't lift.
struct Script(&'static str, Mutex<std::collections::VecDeque<bool>>);

impl Script {
    fn new(label: &'static str, answers: &[bool]) -> Arc<Self> {
        Arc::new(Self(label, Mutex::new(answers.iter().copied().collect())))
    }
}

#[async_trait]
impl TransactionRoute for Script {
    fn label(&self) -> &str {
        self.0
    }
    async fn submit(&self, _: &SignedWire, _: &RouteContext) -> Result<(), String> {
        match self.1.lock().unwrap().pop_front() {
            Some(true) => Ok(()),
            Some(false) | None => Err("submission HTTP status 429: rate limited".into()),
        }
    }
}

/// A pending send with the given routes: records each `via` and claim.
struct Core {
    wire: SignedWire,
    routes: RouteSet,
    /// The client of the leader producing the newest slot, if the schedule
    /// places one: changeable between attempts, as the cluster moves on.
    leader: Mutex<Option<mtx_core::leader::Client>>,
    /// That leader's identity.
    identity: Mutex<&'static str>,
    attempts_max: u16,
    accepted: Mutex<Option<Accepted>>,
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
            leader: Mutex::new(None),
            identity: Mutex::new("leader-a"),
            attempts_max,
            accepted: Mutex::new(None),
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
        use mtx_core::leader::{ClientObservation, LeaderContext, LeaderWindow};
        let leaders = self.leader.lock().unwrap().map(|client| LeaderContext {
            schedule_observed_ms: 0,
            feed_slot: 100,
            leaders: vec![LeaderWindow {
                first_slot: 100,
                last_slot: 103,
                identity: (*self.identity.lock().unwrap()).into(),
                client: Some(ClientObservation {
                    client,
                    reported_client: None,
                    version: None,
                    feature_set: None,
                    observed_ms: 0,
                }),
            }],
        });
        RouteContext {
            feed_slot: Some(100),
            leaders,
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
    fn accepted(&self) -> Option<Accepted> {
        self.accepted.lock().unwrap().clone()
    }
    fn set_accepted(&self, accepted: Accepted) {
        *self.accepted.lock().unwrap() = Some(accepted);
    }
}

fn routes(tpu_accepts: bool) -> RouteSet {
    RouteSet::default()
        .with_builtin(Transport::Tpu, Arc::new(Answer("tpu", tpu_accepts)))
        .with_builtin(Transport::Rpc, Arc::new(Answer("rpc", true)))
        .with_builtin(Transport::Jito, Arc::new(Answer("jito", true)))
        .with_builtin(
            Transport::HarmonicBundle,
            Arc::new(Answer("harmonic_bundle", true)),
        )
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
    assert_eq!(fallback.default.primary, Transport::Tpu);
    assert_eq!(fallback.default.fallback, Some(Transport::Rpc));
    assert!(fallback.default.hedges.is_empty());
    assert_eq!(
        (
            fallback.default.retry(2),
            fallback.default.retry(3),
            fallback.default.retry(9)
        ),
        (Transport::Rpc, Transport::Tpu, Transport::Tpu)
    );
    let immediate = RoutePlan::from_flags(&delivery(true, true), &routes);
    assert_eq!(immediate.default.fallback, None);
    assert_eq!(
        immediate.default.hedges,
        vec![Transport::Rpc, Transport::Jito]
    );
    let plain = RoutePlan::from_flags(&delivery(false, false), &routes);
    assert_eq!(
        (plain.default.fallback, plain.default.retry(2)),
        (None, Transport::Tpu)
    );
}

#[test]
fn a_plan_names_only_configured_routes_within_its_bounds() {
    let routes = routes(true);
    let parse = |json: &str| serde_json::from_str::<RoutePlanConfig>(json);
    let plan = parse(r#"{"primary":"operator:relay","hedges":["tpu"],"retries":["rpc"]}"#).unwrap();
    let plan = RoutePlan::resolve(&plan, &delivery(false, true), &routes).unwrap();
    assert_eq!(plan.default.primary, Transport::Operator(0));
    assert_eq!(plan.default.retry(5), Transport::Rpc);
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

/// A plan: the TPU with an RPC retry for every leader, but Harmonic's bundle
/// engine alone for Harmonic leaders.
fn by_ingress_plan(routes: &RouteSet) -> RoutePlan {
    let config: RoutePlanConfig = serde_json::from_str(
        r#"{"primary":"tpu","retries":["rpc"],"by_ingress":{"harmonic":{"primary":"harmonic_bundle"}}}"#,
    )
    .unwrap();
    RoutePlan::resolve(&config, &delivery(false, true), routes).unwrap()
}

#[tokio::test]
async fn a_harmonic_leader_gets_a_bundle_and_no_tpu_copy() {
    use mtx_core::leader::Client;
    let core = Core::new(routes(true), 4);
    *core.leader.lock().unwrap() = Some(Client::HarmonicFiredancer);
    let policy = RoutePolicy::new(by_ingress_plan(&core.routes));
    assert!(
        policy
            .broadcast(&Outgoing(core.clone()))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        *core.sent.lock().unwrap(),
        vec![(Transport::HarmonicBundle, 1)]
    );
    // A native leader, an unknown client and an unplaced slot all keep the default roles.
    for leader in [Some(Client::Agave), Some(Client::Unknown), None] {
        let core = Core::new(routes(true), 4);
        *core.leader.lock().unwrap() = leader;
        policy.broadcast(&Outgoing(core.clone())).await.unwrap();
        assert_eq!(
            *core.sent.lock().unwrap(),
            vec![(Transport::Tpu, 1)],
            "{leader:?}"
        );
    }
}

#[tokio::test]
async fn a_retry_follows_the_leader_producing_the_slot_then() {
    use mtx_core::leader::Client;
    let core = Core::new(routes(true), 4);
    let policy = RoutePolicy::new(by_ingress_plan(&core.routes));
    let outgoing = Outgoing(core.clone());
    *core.leader.lock().unwrap() = Some(Client::Agave);
    policy.rebroadcast(&outgoing, 2).await.unwrap();
    *core.leader.lock().unwrap() = Some(Client::HarmonicAgave);
    policy.rebroadcast(&outgoing, 3).await.unwrap();
    assert_eq!(
        *core.sent.lock().unwrap(),
        vec![(Transport::Rpc, 2), (Transport::HarmonicBundle, 3)]
    );
}

#[test]
fn by_ingress_roles_name_known_kinds_and_configured_routes() {
    let routes = routes(true);
    let parse = |json: &str| serde_json::from_str::<RoutePlanConfig>(json);
    assert!(
        parse(r#"{"primary":"tpu","by_ingress":{"paladin":{"primary":"tpu"}}}"#).is_err(),
        "an unknown ingress kind"
    );
    assert!(
        parse(r#"{"primary":"tpu","by_ingress":{"bam":{"primary":"tpu","by_ingress":{}}}}"#)
            .is_err(),
        "no nesting"
    );
    let missing =
        parse(r#"{"primary":"tpu","by_ingress":{"harmonic":{"primary":"independent_rpc"}}}"#)
            .unwrap();
    let error = RoutePlan::resolve(&missing, &delivery(false, true), &routes).unwrap_err();
    assert!(
        error.contains("Harmonic"),
        "the failing kind is named: {error}"
    );
}

#[tokio::test]
async fn a_forced_route_carries_every_attempt_and_no_hedge() {
    // The relay refuses, so the retry goes out, and only over the bundle route.
    let with_bundle = routes(true).with_builtin(
        Transport::JitoBundle,
        Arc::new(Answer("jito_bundle", false)),
    );
    let core = Core::new(with_bundle, 4);
    // A plan that would race two hedges beside the TPU.
    let config: RoutePlanConfig =
        serde_json::from_str(r#"{"primary":"tpu","hedges":["rpc","jito"],"retries":["rpc"]}"#)
            .unwrap();
    let policy = RoutePolicy::new(
        RoutePlan::resolve(&config, &delivery(false, true), &core.routes).unwrap(),
    );
    let outgoing = Outgoing(core.clone());
    let followup = broadcast(&policy, &outgoing, Some(Transport::JitoBundle))
        .await
        .unwrap();
    assert!(followup.is_none(), "nothing races beside it");
    let refused = rebroadcast(&policy, &outgoing, Some(Transport::JitoBundle), 2).await;
    assert!(refused.is_err(), "the refusal reaches the retry loop's log");
    assert_eq!(
        *core.sent.lock().unwrap(),
        vec![(Transport::JitoBundle, 1), (Transport::JitoBundle, 2)]
    );
    // Unforced, the same plan races its hedges.
    let core = Core::new(routes(true), 4);
    let outgoing = Outgoing(core.clone());
    let followup = broadcast(&policy, &outgoing, None).await.unwrap();
    followup.expect("hedges follow").await;
    let sent = core.sent.lock().unwrap().clone();
    assert!(sent.contains(&(Transport::Rpc, 2)) && sent.contains(&(Transport::Jito, 3)));
}

/// A send forced over `route`, with a relay answering from `answers` and,
/// when `client` is some, a leader of that client producing the newest slot.
fn bundle_send(
    route: Transport,
    answers: &[bool],
    client: Option<mtx_core::leader::Client>,
) -> (Arc<Core>, RoutePolicy) {
    // Only the TPU beside the bundle route: the plan needs a primary.
    let routes = RouteSet::default()
        .with_builtin(Transport::Tpu, Arc::new(Answer("tpu", true)))
        .with_builtin(route, Script::new("bundle", answers));
    let core = Core::new(routes, 8);
    *core.leader.lock().unwrap() = client;
    let config: RoutePlanConfig = serde_json::from_str(r#"{"primary":"tpu"}"#).unwrap();
    let policy = RoutePolicy::new(
        RoutePlan::resolve(&config, &delivery(false, true), &core.routes).unwrap(),
    );
    (core, policy)
}

fn attempts_sent(core: &Core) -> Vec<u16> {
    core.sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, attempt)| *attempt)
        .collect()
}

#[tokio::test]
async fn a_refused_bundle_is_retried_up_to_its_attempt_cap() {
    use mtx_core::leader::Client;
    for route in [Transport::JitoBundle, Transport::HarmonicBundle] {
        let (core, policy) = bundle_send(route, &[], Some(Client::JitoLabs));
        let outgoing = Outgoing(core.clone());
        let followup = broadcast(&policy, &outgoing, Some(route)).await;
        assert!(
            matches!(followup, Ok(None)),
            "{route:?}: a refused first attempt doesn't end the send"
        );
        for attempt in 2..=8 {
            let _refused = rebroadcast(&policy, &outgoing, Some(route), attempt).await;
        }
        let sent = core.sent.lock().unwrap().clone();
        assert_eq!(
            sent,
            (1..=BUNDLE_ATTEMPTS_MAX)
                .map(|attempt| (route, attempt))
                .collect::<Vec<_>>(),
            "{route:?}: only its own route, and no more than the cap"
        );
        assert_eq!(core.accepted(), None);
    }
}

#[tokio::test]
async fn an_accepted_bundle_is_not_resent_to_the_same_leader() {
    use mtx_core::leader::Client;
    // Accepted at once, or after a refusal: either way nothing follows.
    for (answers, sent) in [(&[true][..], vec![1]), (&[false, true][..], vec![1, 2])] {
        let (core, policy) = bundle_send(Transport::JitoBundle, answers, Some(Client::JitoLabs));
        let outgoing = Outgoing(core.clone());
        broadcast(&policy, &outgoing, Some(Transport::JitoBundle))
            .await
            .unwrap();
        for attempt in 2..=BUNDLE_ATTEMPTS_MAX {
            let _ = rebroadcast(&policy, &outgoing, Some(Transport::JitoBundle), attempt).await;
        }
        assert_eq!(attempts_sent(&core), sent, "answers {answers:?}");
        assert_eq!(
            core.accepted(),
            Some(Accepted {
                leader: Some("leader-a".into())
            })
        );
    }
}

#[tokio::test]
async fn a_leader_change_after_acceptance_resends_once() {
    use mtx_core::leader::Client;
    let (core, policy) = bundle_send(Transport::JitoBundle, &[true, true], Some(Client::JitoLabs));
    let outgoing = Outgoing(core.clone());
    broadcast(&policy, &outgoing, Some(Transport::JitoBundle))
        .await
        .unwrap();
    *core.identity.lock().unwrap() = "leader-b";
    rebroadcast(&policy, &outgoing, Some(Transport::JitoBundle), 2)
        .await
        .unwrap();
    rebroadcast(&policy, &outgoing, Some(Transport::JitoBundle), 3)
        .await
        .unwrap();
    assert_eq!(
        attempts_sent(&core),
        vec![1, 2],
        "one copy for the new leader"
    );
    assert_eq!(
        core.accepted(),
        Some(Accepted {
            leader: Some("leader-b".into())
        })
    );
}

#[test]
fn a_bundle_goes_out_again_only_before_acceptance_or_for_a_new_leader() {
    let under = |leader: Option<&str>| Accepted {
        leader: leader.map(str::to_string),
    };
    assert!(
        resends_bundle(None, None),
        "never accepted, schedule unknown"
    );
    assert!(resends_bundle(None, Some("a")), "never accepted");
    assert!(
        !resends_bundle(Some(&under(Some("a"))), Some("a")),
        "same leader"
    );
    assert!(
        resends_bundle(Some(&under(Some("a"))), Some("b")),
        "new leader"
    );
    assert!(
        !resends_bundle(Some(&under(None)), Some("b")),
        "no leader then"
    );
    assert!(
        !resends_bundle(Some(&under(Some("a"))), None),
        "no leader now"
    );
}

#[test]
fn jito_bundle_is_never_a_plan_route() {
    let with_bundle =
        routes(true).with_builtin(Transport::JitoBundle, Arc::new(Answer("jito_bundle", true)));
    for plan in [
        r#"{"primary":"jito_bundle"}"#,
        r#"{"primary":"tpu","hedges":["jito_bundle"]}"#,
        r#"{"primary":"tpu","retries":["jito_bundle"]}"#,
        r#"{"primary":"tpu","by_ingress":{"jito":{"primary":"jito_bundle"}}}"#,
    ] {
        let config: RoutePlanConfig = serde_json::from_str(plan).unwrap();
        assert!(
            RoutePlan::resolve(&config, &delivery(false, true), &with_bundle).is_err(),
            "{plan}"
        );
    }
}
