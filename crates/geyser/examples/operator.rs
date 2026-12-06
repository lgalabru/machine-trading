//! A synthetic operator plugin (`docs/rfd/0006`): what an operator's own
//! `cdylib` crate looks like, with a route, a sender and a feed source of its
//! own. Nothing here sends anywhere: the route accepts and forgets.
//!
//! Built with `cargo build -p mtx-geyser --example operator --features
//! operator-example`, which also leaves mtx's own `_create_plugin` out.

use std::sync::atomic::{AtomicU64, Ordering};

use mtx_core::delivery::Transport;
use mtx_runtime::live::{
    extensions::{CancellationToken, Extensions, async_trait},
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
        .source(Silent);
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
}
