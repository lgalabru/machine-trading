//! Bounded recovery of one signed transaction. A deadline never proves expiry.

use std::time::Duration;

use async_trait::async_trait;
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
}

impl Default for DeliveryConfig {
    fn default() -> Self {
        Self {
            deadline_ms: 75_000,
            retry_ms: 400,
            attempts_max: 8,
            rpc_fallback: true,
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
    async fn observe(&self) -> Result<Observation, String>;
    async fn is_valid(&self) -> Result<bool, String>;
    async fn submit(&self, via_rpc: bool) -> Result<(), String>;
}

/// Observe even after retries stop: an invalid hash does not rule out prior execution.
pub(super) async fn watch(delivery: &impl Delivery, config: DeliveryConfig) -> Fate {
    assert!(
        config.validate().is_ok(),
        "validated before transport starts"
    );
    let deadline = Instant::now() + Duration::from_millis(u64::from(config.deadline_ms));
    match tokio::time::timeout_at(deadline, recover(delivery, config, deadline)).await {
        Ok(fate) => fate,
        Err(_) => Fate::Unknown("delivery deadline reached; execution remains unresolved".into()),
    }
}

async fn recover(delivery: &impl Delivery, config: DeliveryConfig, deadline: Instant) -> Fate {
    // Initial submission already happened. Every later submission, including errors,
    // consumes a slot; an RPC timeout may still have transmitted the packet.
    let mut attempts = 1_u16;
    let mut may_retry = true;
    // The outer deadline is authoritative. This count also bounds a ready fake clock.
    let polls_max = config.deadline_ms / config.retry_ms + 1;
    for _ in 0..polls_max {
        if Instant::now() >= deadline {
            break;
        }
        match tokio::time::timeout(REQUEST_WITHIN, delivery.observe()).await {
            Ok(Ok(Observation::Confirmed { slot, error })) => {
                return match error {
                    Some(error) => Fate::Failed { slot, error },
                    None => Fate::Landed { slot },
                };
            }
            Ok(Ok(Observation::Processed)) => may_retry = false,
            Ok(Ok(Observation::Missing)) | Ok(Err(_)) | Err(_) => {
                // Missing or unavailable status is not proof of failure.
            }
        }
        tokio::time::sleep(Duration::from_millis(u64::from(config.retry_ms))).await;
        if Instant::now() >= deadline {
            break;
        }
        if may_retry && attempts < config.attempts_max {
            match tokio::time::timeout(REQUEST_WITHIN, delivery.is_valid()).await {
                Ok(Ok(true)) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    attempts += 1;
                    assert!(attempts <= config.attempts_max);
                    let via_rpc = config.rpc_fallback && attempts == 2;
                    match tokio::time::timeout(REQUEST_WITHIN, delivery.submit(via_rpc)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::debug!(%error, attempts, "delivery attempt failed")
                        }
                        Err(_) => tracing::debug!(attempts, "delivery attempt timed out"),
                    }
                }
                Ok(Ok(false)) => may_retry = false,
                Ok(Err(_)) | Err(_) => {
                    // Unknown validity suppresses this retry; continue observing.
                }
            }
        }
    }
    Fate::Unknown("delivery observation limit reached; execution remains unresolved".into())
}

#[cfg(test)]
mod tests;
