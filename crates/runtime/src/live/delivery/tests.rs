use std::sync::Mutex;

use super::*;

struct Fake {
    traces: Mutex<Vec<Trace>>,
    observations: Mutex<std::collections::VecDeque<Result<Observation, String>>>,
    submissions: Mutex<Vec<bool>>,
    valid: Option<bool>,
    delivered_after_retry: bool,
    hangs: bool,
    rejects: bool,
    validity_delay_ms: u64,
    submission_delay_ms: u64,
    created: Instant,
}

impl Fake {
    fn new(observations: Vec<Result<Observation, String>>) -> Self {
        Self {
            traces: Mutex::new(Vec::new()),
            observations: Mutex::new(observations.into()),
            submissions: Mutex::new(Vec::new()),
            valid: Some(true),
            delivered_after_retry: false,
            hangs: false,
            rejects: false,
            validity_delay_ms: 0,
            submission_delay_ms: 0,
            created: Instant::now(),
        }
    }
}

#[async_trait]
impl Delivery for Fake {
    fn broadcast_age(&self) -> Duration {
        self.created.elapsed()
    }
    fn trace(&self, trace: Trace) {
        self.traces.lock().unwrap().push(trace);
    }
    fn feed_slot(&self) -> Option<u64> {
        Some(7)
    }
    async fn observe(&self) -> Result<Observation, String> {
        if self.hangs {
            std::future::pending().await
        } else if self.delivered_after_retry && !self.submissions.lock().unwrap().is_empty() {
            Ok(Observation::Confirmed {
                slot: 8,
                error: None,
            })
        } else {
            self.observations
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(Observation::Missing))
        }
    }

    async fn is_valid(&self) -> Result<bool, String> {
        tokio::time::sleep(Duration::from_millis(self.validity_delay_ms)).await;
        self.valid.ok_or("validity RPC unavailable".into())
    }

    async fn submit(&self, via_rpc: bool) -> Result<(), String> {
        self.submissions.lock().unwrap().push(via_rpc);
        tokio::time::sleep(Duration::from_millis(self.submission_delay_ms)).await;
        if self.rejects {
            Err("queue full".into())
        } else {
            Ok(())
        }
    }
}

fn config() -> DeliveryConfig {
    DeliveryConfig {
        deadline_ms: 2_000,
        retry_ms: 100,
        attempts_max: 4,
        rpc_fallback: true,
        ..DeliveryConfig::default()
    }
}

#[tokio::test(start_paused = true)]
async fn attempt_trace_distinguishes_acceptance_rejection_timeout_and_cancellation() {
    let mut peer = Fake::new(vec![]);
    attempt(&peer, 1, false).await.unwrap();
    peer.rejects = true;
    assert!(attempt(&peer, 2, true).await.is_err());
    peer.submission_delay_ms = 2_000;
    assert!(attempt(&peer, 3, false).await.is_err());
    let result = tokio::time::timeout(Duration::from_millis(1), attempt(&peer, 4, true)).await;
    assert!(result.is_err());
    let traces = peer.traces.lock().unwrap();
    assert_eq!(traces.len(), 7, "cancelled attempt has no invented result");
    for (index, expected) in [
        AttemptResult::Accepted,
        AttemptResult::Rejected,
        AttemptResult::TimedOut,
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            matches!(&traces[index * 2 + 1], Trace::AttemptFinished { result, .. } if *result == expected)
        );
    }
    assert!(matches!(
        traces.last(),
        Some(Trace::AttemptStarted {
            attempt: 4,
            feed_slot: Some(7),
            transport: Transport::Rpc,
            leader_context: None,
        })
    ));
}

#[tokio::test(start_paused = true)]
async fn accepted_then_lost_packet_recovers_after_leader_transition() {
    let mut one_shot = Fake::new(vec![]);
    one_shot.delivered_after_retry = true;
    let mut bounded = Fake::new(vec![]);
    bounded.delivered_after_retry = true;
    let before = watch(
        &one_shot,
        DeliveryConfig {
            attempts_max: 1,
            ..config()
        },
    )
    .await;
    let started = Instant::now();
    let after = watch(&bounded, config()).await;
    assert!(matches!(before, Fate::Unknown(_)));
    assert_eq!(after, Fate::Landed { slot: 8 });
    assert_eq!(started.elapsed(), Duration::from_millis(100));
    assert_eq!(*bounded.submissions.lock().unwrap(), [true]);
}

#[tokio::test(start_paused = true)]
async fn transient_status_errors_do_not_end_confirmation() {
    let peer = Fake::new(vec![
        Err("unavailable".into()),
        Ok(Observation::Confirmed {
            slot: 9,
            error: None,
        }),
    ]);
    assert_eq!(watch(&peer, config()).await, Fate::Landed { slot: 9 });
    assert_eq!(peer.submissions.lock().unwrap().len(), 1);
    assert!(
        matches!(peer.traces.lock().unwrap().last(), Some(Trace::ObservationSummary { counts }) if counts.status_errors == 1 && counts.confirmed == 1 && counts.missing == 0)
    );
}

#[tokio::test(start_paused = true)]
async fn processed_observation_stops_delivery_but_waits_for_confirmation() {
    let peer = Fake::new(vec![
        Ok(Observation::Processed),
        Ok(Observation::Missing),
        Ok(Observation::Confirmed {
            slot: 9,
            error: None,
        }),
    ]);
    assert_eq!(watch(&peer, config()).await, Fate::Landed { slot: 9 });
    assert!(peer.submissions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn failure_is_terminal_only_at_confirmed_commitment() {
    let error = solana_transaction::TransactionError::AccountNotFound;
    let peer = Fake::new(vec![
        Ok(Observation::Processed),
        Ok(Observation::Confirmed {
            slot: 9,
            error: Some(error.clone()),
        }),
    ]);
    assert_eq!(
        watch(&peer, config()).await,
        Fate::Failed { slot: 9, error }
    );
    assert!(peer.submissions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn invalid_hash_stops_retries_without_claiming_non_execution() {
    let mut peer = Fake::new(vec![
        Ok(Observation::Missing),
        Ok(Observation::Confirmed {
            slot: 9,
            error: None,
        }),
    ]);
    peer.valid = Some(false);
    assert_eq!(watch(&peer, config()).await, Fate::Landed { slot: 9 });
    assert!(peer.submissions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn unknown_validity_suppresses_retries() {
    let mut peer = Fake::new(vec![]);
    peer.valid = None;
    assert!(matches!(watch(&peer, config()).await, Fate::Unknown(_)));
    assert!(peer.submissions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn attempt_limit_counts_rejections_and_rpc_hedge() {
    let mut peer = Fake::new(vec![]);
    peer.rejects = true;
    assert!(matches!(watch(&peer, config()).await, Fate::Unknown(_)));
    assert_eq!(*peer.submissions.lock().unwrap(), [true, false, false]);
}

#[tokio::test(start_paused = true)]
async fn fallback_can_be_disabled() {
    let peer = Fake::new(vec![]);
    let policy = DeliveryConfig {
        rpc_fallback: false,
        ..config()
    };
    assert!(matches!(watch(&peer, policy).await, Fate::Unknown(_)));
    assert_eq!(*peer.submissions.lock().unwrap(), [false, false, false]);
}

#[tokio::test(start_paused = true)]
async fn hung_observation_cannot_exceed_deadline() {
    let mut peer = Fake::new(vec![]);
    peer.hangs = true;
    let started = Instant::now();
    let fate = watch(&peer, config()).await;
    assert_eq!(started.elapsed(), Duration::from_millis(2_000));
    assert!(matches!(fate, Fate::Unknown(message) if message.contains("unresolved")));
}

#[tokio::test(start_paused = true)]
async fn no_retry_at_deadline_boundary() {
    let peer = Fake::new(vec![]);
    let policy = DeliveryConfig {
        deadline_ms: 100,
        ..config()
    };
    assert!(matches!(watch(&peer, policy).await, Fate::Unknown(_)));
    assert!(peer.submissions.lock().unwrap().is_empty());
}

#[test]
fn configuration_bounds_and_unknown_fields_fail_closed() {
    assert!(DeliveryConfig::default().validate().is_ok());
    for deadline_ms in [0, 99, 75_001, u32::MAX] {
        assert!(
            DeliveryConfig {
                deadline_ms,
                ..config()
            }
            .validate()
            .is_err()
        );
    }
    for retry_ms in [0, 99, 5_001, u32::MAX] {
        assert!(
            DeliveryConfig {
                retry_ms,
                ..config()
            }
            .validate()
            .is_err()
        );
    }
    for attempts_max in [0, 17, u16::MAX] {
        assert!(
            DeliveryConfig {
                attempts_max,
                ..config()
            }
            .validate()
            .is_err()
        );
    }
    assert!(serde_json::from_str::<DeliveryConfig>(r#"{"retries": 8}"#).is_err());
    let partial: DeliveryConfig = serde_json::from_str(r#"{"attempts_max": 1}"#).unwrap();
    assert_eq!(partial.deadline_ms, 75_000);
}

#[tokio::test(start_paused = true)]
async fn validity_returning_at_deadline_cannot_start_submission() {
    let mut peer = Fake::new(vec![]);
    peer.validity_delay_ms = 100;
    let policy = DeliveryConfig {
        deadline_ms: 200,
        ..config()
    };
    assert!(matches!(watch(&peer, policy).await, Fate::Unknown(_)));
    assert!(peer.submissions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn hung_submission_consumes_an_attempt_and_respects_deadline() {
    let mut peer = Fake::new(vec![]);
    peer.submission_delay_ms = 10_000;
    let started = Instant::now();
    assert!(matches!(watch(&peer, config()).await, Fate::Unknown(_)));
    assert_eq!(started.elapsed(), Duration::from_millis(2_000));
    assert_eq!(*peer.submissions.lock().unwrap(), [true, false]);
}

#[tokio::test(start_paused = true)]
async fn expired_quote_stops_retries_but_keeps_observing() {
    let peer = Fake::new(vec![
        Ok(Observation::Missing),
        Ok(Observation::Missing),
        Ok(Observation::Confirmed {
            slot: 9,
            error: None,
        }),
    ]);
    let policy = DeliveryConfig {
        broadcast_ms_max: 100,
        ..config()
    };
    assert_eq!(watch(&peer, policy).await, Fate::Landed { slot: 9 });
    assert!(peer.submissions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn quote_expiring_during_validity_read_is_not_rebroadcast() {
    let mut peer = Fake::new(vec![]);
    peer.validity_delay_ms = 100;
    let policy = DeliveryConfig {
        broadcast_ms_max: 150,
        ..config()
    };
    assert!(matches!(watch(&peer, policy).await, Fate::Unknown(_)));
    assert!(peer.submissions.lock().unwrap().is_empty());
}

#[test]
fn immediate_routes_require_attempt_capacity() {
    assert!(
        DeliveryConfig {
            immediate_rpc: true,
            attempts_max: 1,
            ..config()
        }
        .validate()
        .is_err()
    );
    assert!(
        DeliveryConfig {
            immediate_rpc: true,
            rpc_fallback: false,
            ..config()
        }
        .validate()
        .is_err()
    );
    assert!(
        DeliveryConfig {
            broadcast_ms_max: 0,
            ..config()
        }
        .validate()
        .is_err()
    );
}

#[tokio::test(start_paused = true)]
async fn slow_hedge_never_delays_receipt_observation() {
    let mut peer = Fake::new(vec![Ok(Observation::Confirmed {
        slot: 8,
        error: None,
    })]);
    peer.submission_delay_ms = 700;
    let started = Instant::now();
    assert_eq!(
        watch_hedged(&peer, config(), Transport::Rpc, false).await,
        Fate::Landed { slot: 8 }
    );
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(*peer.submissions.lock().unwrap(), vec![true]);
    let traces = peer.traces.lock().unwrap();
    assert!(matches!(
        traces[0],
        Trace::AttemptStarted { attempt: 2, .. }
    ));
    assert!(
        !traces
            .iter()
            .any(|trace| matches!(trace, Trace::AttemptFinished { attempt: 2, .. })),
        "a cancelled hedge must not fabricate an acknowledgment"
    );
}
