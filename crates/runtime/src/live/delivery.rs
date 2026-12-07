//! Bounded recovery of one signed transaction. A deadline never proves expiry.

use std::time::Duration;

use async_trait::async_trait;
use mtx_core::delivery::{AttemptResult, Observations, Trace, Transport};
use serde::Deserialize;
use tokio::time::Instant;

/// Operator-supplied delivery bounds. Transport retries never rebuild a message.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeliveryConfig {
    pub deadline_ms: u32,
    pub retry_ms: u32,
    pub attempts_max: u16,
    /// Use the configured RPC for attempt two, even after TPU queue acceptance.
    pub rpc_fallback: bool,
    /// Race TPU and RPC at admission instead of waiting for the first retry.
    pub immediate_rpc: bool,
    /// Stop broadcasting after this age; continue observing until deadline_ms.
    pub broadcast_ms_max: u32,
}

impl Default for DeliveryConfig {
    fn default() -> Self {
        Self {
            deadline_ms: 75_000,
            retry_ms: 400,
            attempts_max: 8,
            rpc_fallback: true,
            immediate_rpc: false,
            broadcast_ms_max: 75_000,
        }
    }
}

impl DeliveryConfig {
    pub fn validate(&self) -> Result<(), String> {
        // These ceilings bound retained packets, request rate and work per send.
        if !(100..=75_000).contains(&self.deadline_ms) {
            return Err("delivery.deadline_ms must be 100..=75000".into());
        }
        if !(100..=5_000).contains(&self.retry_ms) {
            return Err("delivery.retry_ms must be 100..=5000".into());
        }
        if !(1..=16).contains(&self.attempts_max) {
            return Err("delivery.attempts_max must be 1..=16".into());
        }
        if !(1..=75_000).contains(&self.broadcast_ms_max) {
            return Err("delivery.broadcast_ms_max must be 1..=75000".into());
        }
        if self.immediate_rpc && (!self.rpc_fallback || self.attempts_max < 2) {
            return Err("immediate RPC requires fallback and at least two attempts".into());
        }
        Ok(())
    }
}

/// Individual network calls cannot consume the entire observation window.
pub(super) const REQUEST_WITHIN: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq)]
pub(super) enum Observation {
    Missing,
    Processed,
    Confirmed {
        slot: u64,
        error: Option<solana_transaction::TransactionError>,
    },
}

#[derive(Debug, PartialEq)]
pub(super) enum Fate {
    Landed {
        slot: u64,
    },
    Failed {
        slot: u64,
        error: solana_transaction::TransactionError,
    },
    Unknown(String),
}

#[async_trait]
pub(super) trait Delivery: Sync {
    fn trace(&self, trace: Trace);
    fn feed_slot(&self) -> Option<u64>;
    fn initial_attempts(&self) -> u16 {
        1
    }
    fn broadcast_remaining(&self) -> Duration {
        REQUEST_WITHIN
    }
    fn broadcast_age(&self) -> Duration {
        Duration::ZERO
    }
    fn leader_context(&self, _slot: u64) -> Option<mtx_core::leader::LeaderContext> {
        None
    }
    async fn observe(&self) -> Result<Observation, String>;
    async fn is_valid(&self) -> Result<bool, String>;
    async fn submit(&self, via_rpc: bool) -> Result<(), String>;
    /// Retry `attempt` (from 2): mtx's own choice of route unless the send's
    /// policy says otherwise.
    async fn rebroadcast(&self, attempt: u16, config: DeliveryConfig) -> Result<(), String>
    where
        Self: Sized,
    {
        let via_rpc = config.rpc_fallback && attempt == 2;
        self::attempt(self, attempt, via_rpc).await
    }
    async fn submit_route(&self, transport: Transport, _attempt: u16) -> Result<(), String> {
        match transport {
            Transport::Tpu => self.submit(false).await,
            Transport::Rpc => self.submit(true).await,
            Transport::IndependentRpc
            | Transport::Jito
            | Transport::HarmonicBundle
            | Transport::JitoBundle
            | Transport::Operator(_) => Err("route not configured".into()),
        }
    }
}

/// Record the attempt before awaiting I/O. Cancellation leaves an explicit
/// started attempt, never a fabricated rejection or successful transmission.
pub(super) async fn attempt(
    delivery: &impl Delivery,
    number: u16,
    via_rpc: bool,
) -> Result<(), String> {
    assert!((1..=16).contains(&number));
    let transport = if via_rpc {
        Transport::Rpc
    } else {
        Transport::Tpu
    };
    attempt_route(delivery, number, transport).await
}

pub(super) async fn attempt_route(
    delivery: &impl Delivery,
    number: u16,
    transport: Transport,
) -> Result<(), String> {
    assert!((1..=16).contains(&number));
    let feed_slot = delivery.feed_slot();
    delivery.trace(Trace::AttemptStarted {
        leader_context: feed_slot.and_then(|slot| delivery.leader_context(slot)),
        attempt: number,
        transport,
        feed_slot,
    });
    let started = Instant::now();
    let within = REQUEST_WITHIN.min(delivery.broadcast_remaining());
    let result = if within.is_zero() {
        Ok(Err("quote expired before transport request".into()))
    } else {
        tokio::time::timeout(within, delivery.submit_route(transport, number)).await
    };
    let observed = match &result {
        Ok(Ok(())) => AttemptResult::Accepted,
        Ok(Err(_)) => AttemptResult::Rejected,
        Err(_) => AttemptResult::TimedOut,
    };
    delivery.trace(Trace::AttemptFinished {
        attempt: number,
        transport,
        result: observed,
        diagnostic: match &result {
            Ok(Err(error)) => Some(error.chars().take(256).collect()),
            Err(_) => Some("request exceeded delivery or quote deadline".into()),
            Ok(Ok(())) => None,
        },
        elapsed_us: u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
    });
    result.map_err(|_| "delivery attempt timed out".to_string())?
}

/// Supplemental routes begin together after TPU queue admission. Their latency
/// must not postpone receipt observation or later bounded retries.
#[cfg(test)]
pub(super) async fn hedge_routes(
    delivery: &impl Delivery,
    rpc: Transport,
    jito: bool,
) -> Result<(), String> {
    assert!(matches!(rpc, Transport::Rpc | Transport::IndependentRpc));
    if jito {
        let (rpc, jito) = tokio::join!(
            attempt_route(delivery, 2, rpc),
            attempt_route(delivery, 3, Transport::Jito),
        );
        rpc.or(jito)
    } else {
        attempt_route(delivery, 2, rpc).await
    }
}

#[cfg(test)]
pub(super) async fn watch_hedged(
    delivery: &impl Delivery,
    config: DeliveryConfig,
    rpc: Transport,
    jito: bool,
) -> Fate {
    let hedges = async {
        if let Err(error) = hedge_routes(delivery, rpc, jito).await {
            tracing::debug!(%error, "independent routes did not acknowledge");
        }
    };
    watch_beside(delivery, config, hedges).await
}

/// Watch for the receipt while `beside` (a sender's followup) runs: it never
/// delays the watch, and is dropped once the fate is known.
pub(super) async fn watch_beside(
    delivery: &impl Delivery,
    config: DeliveryConfig,
    beside: impl std::future::Future<Output = ()>,
) -> Fate {
    let observation = watch(delivery, config);
    tokio::pin!(beside, observation);
    tokio::select! { biased;
        () = &mut beside => observation.await,
        fate = &mut observation => fate,
    }
}

/// Observe even after retries stop: an invalid hash does not rule out prior execution.
pub(super) async fn watch(delivery: &impl Delivery, config: DeliveryConfig) -> Fate {
    assert!(
        config.validate().is_ok(),
        "validated before transport starts"
    );
    let deadline = Instant::now() + Duration::from_millis(u64::from(config.deadline_ms));
    let mut counts = Observations::default();
    let fate =
        match tokio::time::timeout_at(deadline, recover(delivery, config, deadline, &mut counts))
            .await
        {
            Ok(fate) => fate,
            Err(_) => {
                Fate::Unknown("delivery deadline reached; execution remains unresolved".into())
            }
        };
    delivery.trace(Trace::ObservationSummary { counts });
    fate
}

async fn recover(
    delivery: &impl Delivery,
    config: DeliveryConfig,
    deadline: Instant,
    counts: &mut Observations,
) -> Fate {
    // Initial submission already happened. Every later submission, including errors,
    // consumes a slot; an RPC timeout may still have transmitted the packet.
    let mut attempts = delivery.initial_attempts();
    assert!((1..=config.attempts_max).contains(&attempts));
    let mut may_retry = true;
    // The outer deadline is authoritative. This count also bounds a ready fake clock.
    let polls_max = config.deadline_ms / config.retry_ms + 1;
    for _ in 0..polls_max {
        if Instant::now() >= deadline {
            break;
        }
        match tokio::time::timeout(REQUEST_WITHIN, delivery.observe()).await {
            Ok(Ok(Observation::Confirmed { slot, error })) => {
                counts.confirmed += 1;
                return match error {
                    Some(error) => Fate::Failed { slot, error },
                    None => Fate::Landed { slot },
                };
            }
            Ok(Ok(Observation::Processed)) => {
                counts.processed += 1;
                may_retry = false;
            }
            Ok(Ok(Observation::Missing)) => counts.missing += 1,
            Ok(Err(_)) => counts.status_errors += 1,
            Err(_) => counts.status_timeouts += 1,
        }
        tokio::time::sleep(Duration::from_millis(u64::from(config.retry_ms))).await;
        if Instant::now() >= deadline {
            break;
        }
        if delivery.broadcast_age() >= Duration::from_millis(u64::from(config.broadcast_ms_max)) {
            may_retry = false;
        }
        if may_retry && attempts < config.attempts_max {
            match tokio::time::timeout(REQUEST_WITHIN, delivery.is_valid()).await {
                Ok(Ok(true)) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    if delivery.broadcast_age()
                        >= Duration::from_millis(u64::from(config.broadcast_ms_max))
                    {
                        may_retry = false;
                        continue;
                    }
                    attempts += 1;
                    assert!(attempts <= config.attempts_max);
                    match delivery.rebroadcast(attempts, config).await {
                        Ok(()) => {}
                        Err(error) => {
                            tracing::debug!(%error, attempts, "delivery attempt failed")
                        }
                    }
                }
                Ok(Ok(false)) => {
                    counts.invalid_blockhash = true;
                    may_retry = false;
                }
                Ok(Err(_)) | Err(_) => {
                    counts.validity_errors += 1;
                    // Unknown validity suppresses this retry; continue observing.
                }
            }
        }
    }
    Fate::Unknown("delivery observation limit reached; execution remains unresolved".into())
}

#[cfg(test)]
mod tests;
