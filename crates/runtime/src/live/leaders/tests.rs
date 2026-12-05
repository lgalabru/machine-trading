use mtx_core::leader::Client;
use solana_pubkey::Pubkey;

use super::*;

fn identity(byte: u8) -> String {
    Pubkey::new_from_array([byte; 32]).to_string()
}
fn snapshot(at: Instant) -> Snapshot {
    let client = ClientObservation {
        client: Client::HarmonicAgave,
        reported_client: Some("HarmonicAgave".into()),
        version: Some("1.2.3".into()),
        feature_set: Some(7),
        observed_ms: 1000,
    };
    Snapshot {
        first_slot: 100,
        schedule: Arc::new(vec![identity(1), identity(1), identity(2), identity(2)]),
        schedule_at: Some(at),
        schedule_observed_ms: 1000,
        clients: Arc::new(BTreeMap::from([(identity(1), client)])),
        clients_at: Some(at),
    }
}
#[test]
fn schedule_and_client_freshness_are_independent_and_bounded() {
    let at = Instant::now();
    let mut state = snapshot(at);
    let expiry = Duration::from_secs(10);
    let context = state.context(101, 2, at, expiry).unwrap();
    assert_eq!(context.leaders.len(), 2);
    assert_eq!(
        (context.leaders[0].first_slot, context.leaders[0].last_slot),
        (101, 101)
    );
    assert_eq!(
        context.leaders[0].client.as_ref().unwrap().client,
        Client::HarmonicAgave
    );
    assert!(context.leaders[1].client.is_none());
    assert!(state.context(99, 2, at, expiry).is_none());
    assert!(state.context(104, 2, at, expiry).is_none());
    assert!(state.context(100, 2, at + expiry, expiry).is_none());
    state.schedule_at = Some(at + expiry);
    let context = state.context(100, 1, at + expiry, expiry).unwrap();
    assert_eq!(context.leaders.len(), 1);
    assert!(context.leaders[0].client.is_none());
    assert!(state.context(100, 1, at, expiry).is_none());
}
#[test]
fn rpc_metadata_preserves_versions_and_refuses_ambiguous_identity() {
    let make = || rpc::Contact {
        pubkey: identity(1),
        client_id: Some("FutureClient".into()),
        version: Some("9.1.0-custom".into()),
        feature_set: Some(123),
    };
    let clients = rpc::contacts_map(vec![make()], 88).unwrap();
    assert_eq!(clients[&identity(1)].client, Client::Unknown);
    assert_eq!(
        clients[&identity(1)].reported_client.as_deref(),
        Some("FutureClient")
    );
    assert!(rpc::contacts_map(vec![make(), make()], 88).is_err());
    assert!(rpc::contacts_map(vec![], 88).is_err());
    let mut invalid = make();
    invalid.version = Some("x".repeat(129));
    assert!(rpc::contacts_map(vec![invalid], 88).is_err());
    let mut missing = make();
    missing.client_id = None;
    let clients = rpc::contacts_map(vec![missing], 90).unwrap();
    assert_eq!(clients[&identity(1)].client, Client::Unknown);
    assert!(clients[&identity(1)].reported_client.is_none());
}
#[test]
fn discovery_cadence_cannot_disable_freshness_or_flood_rpc() {
    assert!(DiscoveryConfig::default().validate().is_ok());
    assert!(
        DiscoveryConfig {
            schedule_refresh_ms: 0,
            ..Default::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        DiscoveryConfig {
            stale_after_ms: 100,
            ..Default::default()
        }
        .validate()
        .is_err()
    );
}

#[test]
fn slow_readers_bound_retirement_without_forcing_send_path_cleanup() {
    let at = Instant::now();
    let registry = LeaderRegistry {
        snapshot: Arc::new(RwLock::new(Arc::new(snapshot(at)))),
        stale_after: Duration::from_secs(10),
    };
    let mut retired = Vec::new();
    let mut readers = Vec::new();
    for _ in 0..RETIRED_MAX {
        readers.push(registry.snapshot.read().unwrap().clone());
        registry.publish(snapshot(at), &mut retired).unwrap();
    }
    assert_eq!(retired.len(), RETIRED_MAX);
    assert!(registry.publish(snapshot(at), &mut retired).is_err());
    assert!(registry.context(100, 2).is_some());
    drop(readers);
    registry.publish(snapshot(at), &mut retired).unwrap();
    assert_eq!(retired.len(), 1);
}

#[derive(Clone, Default)]
struct FakeDiscovery {
    schedules: Arc<AtomicU64>,
    clients: Arc<AtomicU64>,
}
#[async_trait::async_trait]
impl DiscoverySource for FakeDiscovery {
    async fn schedule(&self, _slot: u64) -> Result<Vec<String>, String> {
        self.schedules.fetch_add(1, Ordering::Relaxed);
        Ok(vec![identity(1); SLOTS_MAX])
    }
    async fn clients(
        &self,
        _observed_ms: u64,
    ) -> Result<BTreeMap<String, ClientObservation>, String> {
        let revision = self.clients.fetch_add(1, Ordering::Relaxed) + 1;
        let mut clients = (*snapshot(Instant::now()).clients).clone();
        for observation in clients.values_mut() {
            observation.version = Some(format!("1.0.{revision}"));
            observation.observed_ms = _observed_ms;
        }
        Ok(clients)
    }
}

#[tokio::test(start_paused = true)]
async fn slot_updates_and_send_lookups_never_trigger_discovery_rpc() {
    let source = FakeDiscovery::default();
    let slot = Arc::new(AtomicU64::new(100));
    let cancel = CancellationToken::new();
    let registry = LeaderRegistry::spawn(
        source.clone(),
        slot.clone(),
        DiscoveryConfig::default(),
        cancel.clone(),
    );
    tokio::task::yield_now().await;
    assert_eq!(source.schedules.load(Ordering::Relaxed), 1);
    assert_eq!(source.clients.load(Ordering::Relaxed), 1);
    for second in 1..=120 {
        for _ in 0..1000 {
            std::hint::black_box(registry.context(slot.load(Ordering::Relaxed), 2));
        }
        slot.store(100 + second, Ordering::Relaxed);
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(source.schedules.load(Ordering::Relaxed), 5);
    assert_eq!(source.clients.load(Ordering::Relaxed), 3);
    assert_eq!(
        registry.context(220, 2).unwrap().leaders[0]
            .client
            .as_ref()
            .unwrap()
            .version
            .as_deref(),
        Some("1.0.3")
    );
    cancel.cancel();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(120)).await;
    tokio::task::yield_now().await;
    assert_eq!(source.schedules.load(Ordering::Relaxed), 5);
    assert_eq!(source.clients.load(Ordering::Relaxed), 3);
}
