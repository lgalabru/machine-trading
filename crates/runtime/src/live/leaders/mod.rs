//! Bounded leader discovery off the slot and transaction paths.
use std::{
    collections::BTreeMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use mtx_core::leader::{ClientObservation, LeaderContext, LeaderWindow};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
pub(crate) mod rpc;
#[cfg(test)]
mod tests;

/// About three minutes of slots. RPC work and retained schedules stay bounded.
const SLOTS_MAX: usize = 512;
/// Above the current cluster size, with a hard response and allocation ceiling.
const CLIENTS_MAX: usize = 16_384;
/// Match the transport's maximum leader fanout.
const LEADERS_MAX: usize = 8;
/// A stalled reader cannot grow retained snapshots indefinitely. A full queue
/// defers publication; freshness still expires. Retirement runs only here.
const RETIRED_MAX: usize = 8;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiscoveryConfig {
    pub schedule_refresh_ms: u64,
    pub clients_refresh_ms: u64,
    pub stale_after_ms: u64,
}
impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            schedule_refresh_ms: 30_000,
            clients_refresh_ms: 60_000,
            stale_after_ms: 180_000,
        }
    }
}
impl DiscoveryConfig {
    pub fn validate(&self) -> Result<(), String> {
        // At most one discovery request per second; stale data expires within 15 minutes.
        for interval in [self.schedule_refresh_ms, self.clients_refresh_ms] {
            if !(1_000..=300_000).contains(&interval) {
                return Err("leader discovery refresh must be 1000..=300000 ms".into());
            }
            if self.stale_after_ms < interval || self.stale_after_ms > 900_000 {
                return Err(
                    "leader discovery freshness must cover refresh and be <=900000 ms".into(),
                );
            }
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
struct Snapshot {
    first_slot: u64,
    schedule: Arc<Vec<String>>,
    schedule_at: Option<Instant>,
    schedule_observed_ms: u64,
    clients: Arc<BTreeMap<String, ClientObservation>>,
    clients_at: Option<Instant>,
}

#[async_trait::async_trait]
trait DiscoverySource: Send + Sync {
    async fn schedule(&self, slot: u64) -> Result<Vec<String>, String>;
    async fn clients(
        &self,
        observed_ms: u64,
    ) -> Result<BTreeMap<String, ClientObservation>, String>;
}

#[derive(Clone)]
pub struct LeaderRegistry {
    snapshot: Arc<RwLock<Arc<Snapshot>>>,
    stale_after: Duration,
}
impl LeaderRegistry {
    /// The task owns no send authority. Cancellation is shared with the TPU lifecycle.
    pub fn start(
        url: &str,
        slot: Arc<AtomicU64>,
        config: DiscoveryConfig,
        cancel: CancellationToken,
    ) -> Result<Self, String> {
        config.validate()?;
        let rpc = rpc::Reader::new(url)?;
        Ok(Self::spawn(rpc, slot, config, cancel))
    }

    fn spawn(
        rpc: impl DiscoverySource + 'static,
        slot: Arc<AtomicU64>,
        config: DiscoveryConfig,
        cancel: CancellationToken,
    ) -> Self {
        assert!(config.validate().is_ok());
        let registry = Self {
            snapshot: Arc::default(),
            stale_after: Duration::from_millis(config.stale_after_ms),
        };
        let task_registry = registry.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {},
                () = task_registry.capture(rpc, slot, config) => {},
            }
        });
        registry
    }

    /// Only called when preparing a send, never on every strategy/slot evaluation.
    /// No RPC or parsing; at most 512 slot entries and eight client copies.
    pub fn context(&self, slot: u64, leaders_max: usize) -> Option<LeaderContext> {
        assert!((1..=LEADERS_MAX).contains(&leaders_max));
        let snapshot = self
            .snapshot
            .read()
            .expect("leader registry poisoned")
            .clone();
        snapshot.context(slot, leaders_max, Instant::now(), self.stale_after)
    }

    fn publish(&self, state: Snapshot, retired: &mut Vec<Arc<Snapshot>>) -> Result<(), String> {
        assert!(retired.len() <= RETIRED_MAX);
        // Retain a background reference until readers finish, so the last send-path
        // reader cannot become responsible for freeing a large old client map.
        retired.retain(|snapshot| Arc::strong_count(snapshot) > 1);
        if retired.len() == RETIRED_MAX {
            return Err("leader snapshot readers stalled".into());
        }
        let previous = std::mem::replace(
            &mut *self.snapshot.write().expect("leader registry poisoned"),
            Arc::new(state),
        );
        retired.push(previous);
        assert!(retired.len() <= RETIRED_MAX);
        Ok(())
    }

    async fn capture(
        &self,
        rpc: impl DiscoverySource,
        slot: Arc<AtomicU64>,
        config: DiscoveryConfig,
    ) {
        let mut schedules =
            tokio::time::interval(Duration::from_millis(config.schedule_refresh_ms));
        let mut clients = tokio::time::interval(Duration::from_millis(config.clients_refresh_ms));
        schedules.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        clients.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut retired = Vec::with_capacity(RETIRED_MAX);
        // A lifecycle service: cancellation bounds its lifetime, cadence bounds work.
        loop {
            tokio::select! {
                _ = schedules.tick() => {
                    let current_slot = slot.load(Ordering::Relaxed);
                    if current_slot > 0 { self.refresh_schedule(&rpc, current_slot, &mut retired).await; }
                },
                _ = clients.tick() => {
                    if slot.load(Ordering::Relaxed) > 0 { self.refresh_clients(&rpc, &mut retired).await; }
                },
            }
        }
    }

    async fn refresh_schedule(
        &self,
        rpc: &impl DiscoverySource,
        slot: u64,
        retired: &mut Vec<Arc<Snapshot>>,
    ) {
        let result = async {
            let schedule = rpc.schedule(slot).await?;
            let observed_ms = super::roundtrip::now_ms()?;
            // Persist complete bounded observations, including overlap, for fork/revision audits.
            tracing::info!(first_slot = slot, observed_ms,
                leaders = %serde_json::to_string(&schedule).expect("schedule serialization"),
                "leader schedule observation");
            let previous = self
                .snapshot
                .read()
                .expect("leader registry poisoned")
                .clone();
            let mut state = (*previous).clone();
            state.first_slot = slot;
            state.schedule = Arc::new(schedule);
            state.schedule_at = Some(Instant::now());
            state.schedule_observed_ms = observed_ms;
            self.publish(state, retired)?;
            Ok::<_, String>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "leader schedule refresh failed; retained data expires");
        }
    }

    async fn refresh_clients(&self, rpc: &impl DiscoverySource, retired: &mut Vec<Arc<Snapshot>>) {
        let result = async {
            let observed_ms = super::roundtrip::now_ms()?;
            let clients = rpc.clients(observed_ms).await?;
            let previous = self.snapshot.read().expect("leader registry poisoned").clone();
            let mut state = (*previous).clone();
            for (identity, observation) in &clients {
                let changed = state.clients.get(identity).is_none_or(|previous| {
                    previous.reported_client != observation.reported_client
                        || previous.version != observation.version
                        || previous.feature_set != observation.feature_set
                });
                if changed {
                    tracing::info!(%identity, observation = %serde_json::to_string(observation).expect("client serialization"),
                        "leader client observation changed");
                }
            }
            // Removed identities do not inherit their former metadata indefinitely.
            tracing::info!(observed_ms, clients = clients.len(),
                identities = %serde_json::to_string(&clients.keys().collect::<Vec<_>>()).expect("identity serialization"),
                "leader client snapshot refreshed");
            state.clients = Arc::new(clients);
            state.clients_at = Some(Instant::now());
            self.publish(state, retired)?;
            Ok::<_, String>(())
        }.await;
        if let Err(error) = result {
            tracing::warn!(%error, "leader client refresh failed; retained data expires");
        }
    }
}

impl Snapshot {
    fn context(
        &self,
        slot: u64,
        leaders_max: usize,
        now: Instant,
        stale_after: Duration,
    ) -> Option<LeaderContext> {
        assert!(self.schedule.len() <= SLOTS_MAX);
        assert!(self.clients.len() <= CLIENTS_MAX);
        let age = now.checked_duration_since(self.schedule_at?)?;
        if age >= stale_after {
            return None;
        }
        let offset = usize::try_from(slot.checked_sub(self.first_slot)?).ok()?;
        let schedule = self.schedule.get(offset..)?;
        if schedule.is_empty() {
            return None;
        }
        let clients_fresh = self
            .clients_at
            .and_then(|at| now.checked_duration_since(at))
            .is_some_and(|age| age < stale_after);
        let mut leaders: Vec<LeaderWindow> = Vec::with_capacity(leaders_max);
        for (index, identity) in schedule.iter().enumerate() {
            let next_slot = slot.checked_add(u64::try_from(index).expect("bounded schedule"))?;
            if let Some(last) = leaders.last_mut()
                && last.identity == *identity
            {
                last.last_slot = next_slot;
                continue;
            }
            if leaders.len() == leaders_max {
                break;
            }
            leaders.push(LeaderWindow {
                first_slot: next_slot,
                last_slot: next_slot,
                identity: identity.clone(),
                client: if clients_fresh {
                    self.clients.get(identity).cloned()
                } else {
                    None
                },
            });
        }
        assert!(!leaders.is_empty() && leaders.len() <= leaders_max);
        Some(LeaderContext {
            schedule_observed_ms: self.schedule_observed_ms,
            feed_slot: slot,
            leaders,
        })
    }
}
