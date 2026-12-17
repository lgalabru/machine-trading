//! A synthetic operator plugin (`docs/rfd/0006`): what an operator's own
//! `cdylib` crate looks like, with a route, a sender, a feed source and an
//! inclusion policy of its own. Nothing here sends anywhere: the route
//! accepts and forgets.
//!
//! Built with `cargo build -p mtx-geyser --example operator --features
//! operator-example`, which also leaves mtx's own `_create_plugin` out.

use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

use mtx_core::{
    delivery::Transport,
    inclusion::{Candidate, Landing, Market, Outcome, Plan},
    roundtrip::BundleDelivery,
};
use mtx_runtime::live::{
    extensions::{CancellationToken, Extensions, async_trait},
    inclusion::InclusionPolicy,
    routes::{RouteContext, SignedWire, TransactionRoute},
    sender::{Followup, Outgoing, TransactionSender},
    sources::{FeedSource, Provides, SourceFeed},
};

/// Factory calls, for the test below.
static REGISTERED: AtomicU64 = AtomicU64::new(0);

mtx_geyser::export_plugin!(register);

/// Read the plugin file's `extensions` object and register what it names.
fn register(extensions: &mut Extensions, given: &serde_json::Value) -> Result<(), String> {
    let label = given
        .get("relay_label")
        .and_then(serde_json::Value::as_str)
        .ok_or("extensions.relay_label is required")?;
    extensions
        .route(Relay(label.to_string()))
        .sender(RelayFirst(label.to_string()))
        .source(Silent)
        .inclusion(Leaning::default());
    REGISTERED.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// A route that accepts every transaction and sends it nowhere.
struct Relay(String);

#[async_trait]
impl TransactionRoute for Relay {
    fn label(&self) -> &str {
        &self.0
    }

    async fn submit(&self, wire: &SignedWire, context: &RouteContext) -> Result<(), String> {
        assert!(!wire.bytes().is_empty() && context.attempt >= 1);
        Ok(())
    }
}

/// A policy: the relay first, then the leaders' TPU on every retry.
struct RelayFirst(String);

#[async_trait]
impl TransactionSender for RelayFirst {
    fn label(&self) -> &str {
        "relay-first"
    }

    async fn broadcast(&self, outgoing: &Outgoing) -> Result<Followup, String> {
        let relay = outgoing
            .operator_route(&self.0)
            .ok_or("the relay route is registered with this sender")?;
        outgoing.via(relay, 1).await.map(|()| None)
    }

    async fn rebroadcast(&self, outgoing: &Outgoing, attempt: u16) -> Result<(), String> {
        outgoing.via(Transport::Tpu, attempt).await
    }
}

/// A source that declares slots and sends nothing until it stops.
struct Silent;

impl FeedSource for Silent {
    fn label(&self) -> &str {
        "silent"
    }

    fn provides(&self) -> Provides {
        Provides {
            slots: true,
            ..Provides::default()
        }
    }

    fn start(
        self: Box<Self>,
        feed: SourceFeed,
        stop: CancellationToken,
    ) -> Result<Option<std::thread::JoinHandle<()>>, String> {
        // Holding the feed until stopped is what a real source does.
        Ok(Some(std::thread::spawn(move || {
            // Bounded: the runtime stops it within its stop bound.
            for _ in 0..600_000 {
                if stop.is_cancelled() {
                    drop(feed);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        })))
    }
}

/// The least and most a [`Leaning`] policy scales mtx's tips by: half to
/// double, so a run of wins or losses can't take it to nothing or to the
/// delivery's ceiling on every send.
const SCALE_BPS_MIN: u64 = 5_000;
const SCALE_BPS_MAX: u64 = 20_000;
/// How far one outcome moves the scale: a tenth.
const SCALE_STEP_BPS: u64 = 1_000;
const BPS: u64 = 10_000;

/// An inclusion policy that starts from mtx's plan and leans on what it
/// learns: a tenth more after each send a rival got to first, a tenth less
/// after each that landed. Admission still holds every tip to the
/// delivery's bounds and share of the profit, so a scaled tip past them
/// skips the send rather than overpaying.
struct Leaning {
    scale_bps: Mutex<u64>,
}

impl Default for Leaning {
    fn default() -> Self {
        Self {
            scale_bps: Mutex::new(BPS),
        }
    }
}

impl InclusionPolicy for Leaning {
    fn label(&self) -> &str {
        "leaning"
    }

    fn plan(&self, delivery: &BundleDelivery, candidate: &Candidate, market: &Market) -> Plan {
        match mtx_core::inclusion::default_plan(delivery, candidate, market) {
            Plan::Tip { auction, lamports } => {
                let scale = *self.scale_bps.lock().expect("never poisoned");
                assert!((SCALE_BPS_MIN..=SCALE_BPS_MAX).contains(&scale));
                let scaled = u128::from(lamports) * u128::from(scale) / u128::from(BPS);
                Plan::Tip {
                    auction,
                    lamports: u64::try_from(scaled).unwrap_or(u64::MAX),
                }
            }
            unchanged @ (Plan::Skip { .. } | Plan::Plain) => unchanged,
        }
    }

    fn observe(&self, outcome: &Outcome<'_>) {
        let mut scale = self.scale_bps.lock().expect("never poisoned");
        let beaten = !outcome.rivals.is_empty();
        *scale = match (outcome.landing, beaten) {
            (Landing::Landed { .. }, _) => scale.saturating_sub(SCALE_STEP_BPS).max(SCALE_BPS_MIN),
            (Landing::Failed { .. } | Landing::Unknown, true) => {
                (*scale + SCALE_STEP_BPS).min(SCALE_BPS_MAX)
            }
            // Lost to no one seen: nothing to learn about the price.
            (Landing::Failed { .. } | Landing::Unknown, false) => *scale,
        };
    }
}

#[cfg(test)]
mod tests {
    use mtx_geyser::host::geyser_plugin_interface::GeyserPlugin;

    use super::*;

    fn plugin_file(dir: &std::path::Path, extensions: serde_json::Value) -> std::path::PathBuf {
        let path = dir.join("plugin.json");
        let file = serde_json::json!({
            "libpath": "unused",
            "mtx": { "journal": dir.join("journal.jsonl"), "markets": [] },
            "extensions": extensions,
        });
        std::fs::write(&path, file.to_string()).unwrap();
        path
    }

    #[test]
    fn the_exported_plugin_registers_the_operator_s_extensions() {
        let dir = std::env::temp_dir().join(format!("mtx-operator-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: this test is the host, built with the same toolchain.
        let mut plugin = unsafe { Box::from_raw(_create_plugin()) };
        let missing = plugin_file(&dir, serde_json::json!({}));
        assert!(plugin.on_load(missing.to_str().unwrap(), false).is_err());
        let given = plugin_file(&dir, serde_json::json!({ "relay_label": "relay" }));
        plugin.on_load(given.to_str().unwrap(), false).unwrap();
        assert_eq!(REGISTERED.load(Ordering::Relaxed), 1);
        plugin.on_unload();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_leaning_policy_tips_more_after_losses_to_rivals_within_its_bounds() {
        use mtx_core::{
            inclusion::{Admitted, Origin, Sent},
            leader::Ingress,
            roundtrip::NonBundleLeader,
            tip::{Auction, PastCap, TipMarket, TipPolicy, TipStrategy},
        };
        let delivery = BundleDelivery {
            jito: Some(TipPolicy {
                strategy: TipStrategy::ShareOfProfit { bps: 5_000 },
                lamports_min: 1_000,
                lamports_max: 1_000_000,
                profit_bps_max: 9_000,
                past_cap: PastCap::Skip,
            }),
            harmonic: None,
            otherwise: NonBundleLeader::Skip,
            blockhash: None,
            inclusion: Some("leaning".into()),
        };
        let candidate = Candidate {
            origin: Origin::Reactive,
            surplus_units: 110_000,
            profit_units_min: 10_000,
            native_price_units_max: 1_000_000_000,
        };
        let market = Market {
            slot: 1,
            leaders: [Some(Ingress::Jito), None],
            jito_authenticated: false,
            tip: TipMarket::default(),
        };
        let rival = mtx_core::delivery::Rival {
            slot: 1,
            index: 0,
            signature: "synthetic".into(),
            signer: "synthetic".into(),
            fee_lamports: 5_000,
            tip_lamports: 60_000,
            compute_units: 100_000,
            priority_micro_lamports_per_cu: 0,
            signer_gain_lamports: 0,
            accounts_shared: 1,
        };
        let outcome = |landing, rivals| Outcome {
            strategy: "synthetic",
            sent: Sent {
                policy: Some(1),
                origin: Origin::Reactive,
                admitted: Admitted::Plain,
                slot: 1,
            },
            landing,
            position: None,
            rivals,
            rivals_more: 0,
        };
        let tip = |policy: &Leaning| match policy.plan(&delivery, &candidate, &market) {
            Plan::Tip {
                auction: Auction::Jito,
                lamports,
            } => lamports,
            other => panic!("a Jito tip: {other:?}"),
        };
        let policy = Leaning::default();
        assert_eq!(tip(&policy), 50_000, "mtx's half of the profit");
        policy.observe(&outcome(
            Landing::Failed { slot: 1 },
            std::slice::from_ref(&rival),
        ));
        assert_eq!(tip(&policy), 55_000);
        policy.observe(&outcome(Landing::Unknown, &[]));
        assert_eq!(tip(&policy), 55_000, "no rival seen: no lesson");
        for _ in 0..20 {
            policy.observe(&outcome(Landing::Unknown, std::slice::from_ref(&rival)));
        }
        assert_eq!(tip(&policy), 100_000, "at most double");
        for _ in 0..20 {
            policy.observe(&outcome(Landing::Landed { slot: 2 }, &[]));
        }
        assert_eq!(tip(&policy), 25_000, "at least half");
    }
}
