//! The mtx runtime as a geyser plugin
//! (`docs/adr/0003-strategy-lifecycle.md`).
//!
//! A validator (or surfpool) loads this library, and calls it on its own
//! threads for every account written, every slot and every block. The
//! plugin does as little as it can there: it drops what the runtime
//! doesn't watch, copies the rest, and hands it over without waiting
//! (`mtx_runtime::live::feed`). The runtime has a thread of its own.
//!
//! Its configuration is the file the host loads the plugin from: the
//! library's path, as every geyser plugin's, and an `mtx` member
//! (`mtx_runtime::live::Config`):
//!
//! ```json
//! { "libpath": "libmtx_geyser.dylib",
//!   "mtx": { "journal": "/var/log/mtx/journal.jsonl",
//!            "backfill_rpc_url": "http://127.0.0.1:8899",
//!            "markets": [ { "exchange": "exchange.json", "symbol": "SPCX",
//!                           "authority": "<base58>" } ] } }
//! ```
//!
//! A panic on a validator's thread would take the validator down, so every
//! callback catches its own.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
};

// The host's interface, as the build chose it (see Cargo.toml's features).
#[cfg(all(feature = "agave-4-3", feature = "agave-4-4"))]
compile_error!("one host interface a build: agave-4-3 or agave-4-4");
/// The host's plugin interface this build speaks, for `export_plugin!`.
#[cfg(not(feature = "agave-4-4"))]
pub use agave_geyser_plugin_interface as host;
#[cfg(feature = "agave-4-4")]
pub use agave_geyser_plugin_interface_5 as host;
use host::geyser_plugin_interface::{
    GeyserPlugin, GeyserPluginError, ReplicaAccountInfoVersions, ReplicaBlockInfoVersions,
    ReplicaDeshredTransactionInfoVersions, ReplicaTransactionInfoVersions, Result as PluginResult,
    SlotStatus as HostSlotStatus,
};
use mtx_core::feed::{
    AccountWrite, Address, CompiledInstruction, DeshredTransaction, FeedEvent, SlotStatus,
};
use mtx_runtime::live::{
    Config, Runtime,
    deshred::{DESHRED_INSTRUCTIONS_MAX, DESHRED_KEYS_MAX},
    extensions::Extensions,
    feed::FeedSender,
    tape::{TAPE_INSTRUCTIONS_MAX, Tape, TapeTransaction},
};

/// The name the host lists the plugin under.
pub const NAME: &str = "mtx-geyser";

/// What an operator's build registers: its sources, routes and senders,
/// from the plugin file's `extensions` object, which mtx never reads.
pub type Factory = fn(&mut Extensions, &serde_json::Value) -> Result<(), String>;

/// The plugin: nothing until it is loaded, then the runtime and its feed.
#[derive(Debug, Default)]
pub struct MtxGeyser {
    running: Option<Running>,
    /// An operator's build's registrations; none in mtx's own.
    factory: Option<Factory>,
}

impl MtxGeyser {
    /// The plugin of an operator's build (`export_plugin!`).
    pub fn with_extensions(factory: Factory) -> Self {
        Self {
            running: None,
            factory: Some(factory),
        }
    }

    /// The operator's registrations for the file at `path`: nothing without a
    /// factory.
    fn extensions(&self, path: &Path) -> Result<Extensions, String> {
        let mut extensions = Extensions::default();
        let Some(factory) = self.factory else {
            return Ok(extensions);
        };
        let given = Config::plugin_extensions(path)?;
        factory(&mut extensions, &given).map_err(|error| format!("extensions: {error}"))?;
        let (sources, routes, senders) = extensions.counts();
        log_extensions(sources, routes, senders);
        Ok(extensions)
    }
}

fn log_extensions(sources: usize, routes: usize, senders: usize) {
    // The runtime's telemetry isn't up yet: the host's log has it.
    eprintln!(
        "mtx-geyser: operator extensions: {sources} sources, {routes} routes, {senders} senders"
    );
}

#[derive(Debug)]
struct Running {
    /// Stopped before the feed is let go, or its sender would keep the
    /// runtime's feed open through an unload.
    shredtap: Option<mtx_runtime::live::shredtap::Listener>,
    feed: FeedSender,
    runtime: Runtime,
    /// The deshred feed's options, if the configuration asks for it.
    deshred: Option<mtx_runtime::live::DeshredConfig>,
}

impl MtxGeyser {
    /// The feed, in a callback: an error before the plugin is loaded, which
    /// a host never does.
    fn feed(&self) -> PluginResult<&FeedSender> {
        self.running
            .as_ref()
            .map(|running| &running.feed)
            .ok_or_else(|| custom("the plugin isn't loaded"))
    }
}

impl GeyserPlugin for MtxGeyser {
    fn name(&self) -> &'static str {
        NAME
    }

    fn on_load(&mut self, config_file: &str, _is_reload: bool) -> PluginResult<()> {
        guarded(|| {
            let path = Path::new(config_file);
            let config =
                Config::load(path).map_err(|msg| GeyserPluginError::ConfigFileReadError { msg })?;
            let extensions = self.extensions(path).map_err(custom)?;
            let deshred = config.deshred;
            let shredtap_config = config.shredtap.clone();
            let (runtime, feed) = Runtime::start_with(config, extensions).map_err(custom)?;
            // The shred reader is an early source only: a socket that can't
            // bind leaves the validator's deshred feed, said why.
            let shredtap = shredtap_config.and_then(|tap| {
                mtx_runtime::live::shredtap::Listener::start(&tap, feed.clone())
                    .inspect_err(|error| eprintln!("mtx-geyser: shred reader socket: {error}"))
                    .ok()
            });
            self.running = Some(Running {
                shredtap,
                feed,
                runtime,
                deshred,
            });
            Ok(())
        })
    }

    /// The host is done with the plugin: the feed ends, and the runtime
    /// finishes what it was handed, so its journal is whole.
    fn on_unload(&mut self) {
        // Not loaded (a load that failed): nothing runs, nothing to stop.
        let Some(Running {
            shredtap,
            feed,
            runtime,
            ..
        }) = self.running.take()
        else {
            return;
        };
        drop(shredtap);
        drop(feed);
        runtime.join();
    }

    fn update_account(
        &self,
        account: ReplicaAccountInfoVersions,
        slot: u64,
        _is_startup: bool,
    ) -> PluginResult<()> {
        guarded(|| {
            let ReplicaAccountInfoVersions::V0_0_3(account) = account else {
                return Err(custom(
                    "the host's account notifications are older than 0.0.3",
                ));
            };
            let feed = self.feed()?;
            feed.sight(account.owner, account.pubkey, slot, account.data);
            if !feed.watches(account.pubkey) {
                return Ok(());
            }
            feed.send(FeedEvent::Account(AccountWrite {
                slot,
                address: address(account.pubkey)?,
                owner: address(account.owner)?,
                lamports: account.lamports,
                data: account.data.to_vec(),
                write_version: account.write_version,
            }));
            Ok(())
        })
    }

    fn update_slot_status(
        &self,
        slot: u64,
        parent: Option<u64>,
        status: &HostSlotStatus,
    ) -> PluginResult<()> {
        guarded(|| {
            self.feed()?.send(FeedEvent::Slot {
                slot,
                parent,
                status: slot_status(status),
            });
            Ok(())
        })
    }

    fn notify_block_metadata(&self, block: ReplicaBlockInfoVersions) -> PluginResult<()> {
        guarded(|| {
            // 0.0.4 through Agave v4.3 (surfpool's), 0.0.5 from v4.4: the
            // fields the runtime reads are the same in both.
            #[cfg(not(feature = "agave-4-4"))]
            let ReplicaBlockInfoVersions::V0_0_4(block) = block else {
                return Err(custom(
                    "the host's block notifications are older than 0.0.4",
                ));
            };
            #[cfg(feature = "agave-4-4")]
            let ReplicaBlockInfoVersions::V0_0_5(block) = block;
            self.feed()?.send(FeedEvent::Block {
                slot: block.slot,
                blockhash: block.blockhash.to_string(),
                block_time_unix: block.block_time,
                block_height: block.block_height,
            });
            Ok(())
        })
    }

    fn account_data_notifications_enabled(&self) -> bool {
        true
    }

    /// The host asks once, at its start: a configuration turned on later
    /// waits for a validator restart.
    fn deshred_transaction_notifications_enabled(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|running| running.deshred.is_some())
    }

    fn deshred_transaction_alt_resolution_enabled(&self) -> bool {
        self.running
            .as_ref()
            .and_then(|running| running.deshred)
            .is_some_and(|deshred| deshred.lookup_tables)
    }

    /// A transaction rebuilt from shreds, before replay: kept if it touches
    /// a watched account ([`mtx_runtime::live::deshred`]).
    fn notify_deshred_transaction(
        &self,
        transaction: ReplicaDeshredTransactionInfoVersions,
        slot: u64,
    ) -> PluginResult<()> {
        guarded(|| {
            // Both versions carry the same transaction; 0.0.2 adds its shreds.
            let (signature, is_vote, transaction, loaded, shreds) = match transaction {
                ReplicaDeshredTransactionInfoVersions::V0_0_1(info) => (
                    info.signature,
                    info.is_vote,
                    info.transaction,
                    info.loaded_addresses,
                    None,
                ),
                ReplicaDeshredTransactionInfoVersions::V0_0_2(info) => (
                    info.signature,
                    info.is_vote,
                    info.transaction,
                    info.loaded_addresses,
                    Some((
                        info.completed_data_set_starting_shred_index,
                        info.completed_data_set_ending_shred_index_exclusive,
                    )),
                ),
            };
            if is_vote {
                return Ok(());
            }
            let message = &transaction.message;
            let mut keys: Vec<Address> = message
                .static_account_keys()
                .iter()
                .map(|key| key.to_bytes())
                .collect();
            if let Some(loaded) = loaded {
                keys.extend(
                    loaded
                        .writable
                        .iter()
                        .chain(loaded.readonly.iter())
                        .map(|key| key.to_bytes()),
                );
            }
            let instructions = message
                .instructions()
                .iter()
                .map(|instruction| CompiledInstruction {
                    program: instruction.program_id_index,
                    accounts: instruction.accounts.clone(),
                    data: instruction.data.clone(),
                })
                .collect();
            let signature: [u8; 64] = signature
                .as_ref()
                .try_into()
                .map_err(|_| custom("a signature that isn't 64 bytes"))?;
            if let Some(kept) = deshred_record(slot, signature, keys, instructions, shreds) {
                self.feed()?.deshredded(kept);
            }
            Ok(())
        })
    }

    /// Every transaction comes by, and those that ran Phoenix go on the
    /// tape ([`mtx_runtime::live::tape`]): what a shadow strategy's paper
    /// book fills against.
    fn transaction_notifications_enabled(&self) -> bool {
        true
    }

    // The host's default `notify_transaction_for_bank` calls this, on both
    // interfaces; the bank's id says nothing the tape needs.
    #[allow(deprecated)]
    fn notify_transaction(
        &self,
        transaction: ReplicaTransactionInfoVersions,
        slot: u64,
    ) -> PluginResult<()> {
        guarded(|| {
            // 0.0.3 through Agave v4.3, 0.0.4 from v4.4: the same fields
            // for what the tape reads.
            #[cfg(not(feature = "agave-4-4"))]
            let ReplicaTransactionInfoVersions::V0_0_3(info) = transaction else {
                return Err(custom(
                    "the host's transaction notifications are older than 0.0.3",
                ));
            };
            #[cfg(feature = "agave-4-4")]
            let ReplicaTransactionInfoVersions::V0_0_4(info) = transaction;
            let meta = info.transaction_status_meta;
            if info.is_vote {
                return Ok(());
            }
            // Whether a trigger a reactive desk saw landed: one atomic load
            // unless a desk asked about some.
            let feed = self.feed()?;
            feed.executed(
                info.signature.as_ref(),
                meta.status.is_ok(),
                meta.compute_units_consumed.unwrap_or(0),
                meta.log_messages.as_deref(),
            );
            if feed.rivals_watched() {
                // Who wrote a watched send's accounts before it ran: built
                // only while a send is watched (a few seconds per send).
                let message = &info.transaction.message;
                let statics = message.static_account_keys();
                let loaded = &meta.loaded_addresses;
                let mut writable: Vec<&[u8]> = statics
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| {
                        message
                            .is_maybe_writable_with_reserved_addresses(*index, no_reserved(statics))
                    })
                    .map(|(_, key)| key.as_ref())
                    .collect();
                writable.extend(loaded.writable.iter().map(|key| key.as_ref()));
                let keys: Vec<_> = statics
                    .iter()
                    .chain(loaded.writable.iter())
                    .chain(loaded.readonly.iter())
                    .collect();
                let pre = &meta.pre_balances[..];
                let post = &meta.post_balances[..];
                let tip_lamports = keys
                    .iter()
                    .enumerate()
                    .filter(|(_, key)| {
                        mtx_runtime::live::bundle::TIP_ACCOUNTS
                            .iter()
                            .any(|tip| tip.as_ref() == key.as_ref())
                    })
                    .map(|(index, _)| {
                        post.get(index)
                            .zip(pre.get(index))
                            .map_or(0, |(post, pre)| post.saturating_sub(*pre))
                    })
                    .sum();
                let signer_delta_lamports =
                    post.first().zip(pre.first()).map_or(0, |(post, pre)| {
                        i64::try_from(*post).unwrap_or(i64::MAX)
                            - i64::try_from(*pre).unwrap_or(i64::MAX)
                    });
                feed.rival(&mtx_runtime::live::rivals::Executed {
                    slot,
                    index: u32::try_from(info.index).unwrap_or(u32::MAX),
                    signature: info.signature.as_ref(),
                    succeeded: meta.status.is_ok(),
                    signer: statics.first().map_or(&[][..], |key| key.as_ref()),
                    writable: &writable,
                    fee_lamports: meta.fee,
                    tip_lamports,
                    compute_units: meta.compute_units_consumed.unwrap_or(0),
                    signatures: u64::from(message.header().num_required_signatures),
                    signer_delta_lamports,
                });
            }
            if meta.status.is_err() {
                return Ok(());
            }
            let program = Tape::program().to_bytes();
            let statics = info.transaction.message.static_account_keys();
            let loaded = &meta.loaded_addresses;
            let keys = || {
                statics
                    .iter()
                    .chain(loaded.writable.iter())
                    .chain(loaded.readonly.iter())
            };
            // Most transactions stop here: a scan of their keys.
            if !keys().any(|key| key.to_bytes() == program) {
                return Ok(());
            }
            // An owned list on 0.0.3, a borrowed slice on 0.0.4.
            #[allow(clippy::needless_option_as_deref)]
            let Some(groups) = meta.inner_instructions.as_deref() else {
                return Ok(());
            };
            let mut calls = Vec::new();
            for group in groups {
                for inner in group.instructions.iter() {
                    let index = usize::from(inner.instruction.program_id_index);
                    if keys()
                        .nth(index)
                        .is_some_and(|key| key.to_bytes() == program)
                    {
                        if calls.len() == TAPE_INSTRUCTIONS_MAX {
                            return Ok(());
                        }
                        calls.push((group.index, inner.instruction.data.to_vec()));
                    }
                }
            }
            if calls.is_empty() {
                return Ok(());
            }
            assert!(
                calls.len() <= TAPE_INSTRUCTIONS_MAX,
                "the loop above stops at the tape's bound"
            );
            let signature: [u8; 64] = info
                .signature
                .as_ref()
                .try_into()
                .map_err(|_| custom("a signature that isn't 64 bytes"))?;
            self.feed()?.tape().push(TapeTransaction {
                slot,
                signature,
                calls,
            });
            Ok(())
        })
    }
}

/// A deshredded transaction as the runtime keeps it, or none past the bounds
/// a kept transaction respects.
fn deshred_record(
    slot: u64,
    signature: [u8; 64],
    account_keys: Vec<Address>,
    instructions: Vec<CompiledInstruction>,
    shreds: Option<(u32, u32)>,
) -> Option<DeshredTransaction> {
    if account_keys.len() > DESHRED_KEYS_MAX || instructions.len() > DESHRED_INSTRUCTIONS_MAX {
        return None;
    }
    Some(DeshredTransaction {
        slot,
        signature,
        account_keys,
        instructions,
        shreds,
        stamps: None,
    })
}

/// Run a callback's body, and turn a panic into an error the host logs: it
/// must not cross into the host's thread.
fn guarded(body: impl FnOnce() -> PluginResult<()>) -> PluginResult<()> {
    catch_unwind(AssertUnwindSafe(body)).unwrap_or_else(|_| Err(custom("the plugin panicked")))
}

fn custom(reason: impl Into<String>) -> GeyserPluginError {
    GeyserPluginError::Custom(reason.into().into())
}

fn address(bytes: &[u8]) -> PluginResult<Address> {
    Address::try_from(bytes).map_err(|_| custom("an address that isn't 32 bytes"))
}

fn slot_status(status: &HostSlotStatus) -> SlotStatus {
    match status {
        HostSlotStatus::Processed => SlotStatus::Processed,
        HostSlotStatus::Rooted => SlotStatus::Rooted,
        HostSlotStatus::Confirmed => SlotStatus::Confirmed,
        HostSlotStatus::FirstShredReceived => SlotStatus::FirstShredReceived,
        HostSlotStatus::Completed => SlotStatus::Completed,
        HostSlotStatus::CreatedBank => SlotStatus::CreatedBank,
        HostSlotStatus::Dead(_) => SlotStatus::Dead,
    }
}

/// Export the plugin a host loads, with an operator's registrations
/// (`docs/rfd/0006`). In the operator's own `cdylib` crate, with this
/// crate's default features off:
///
/// ```ignore
/// mtx_geyser::export_plugin!(|extensions, given| {
///     extensions.route(MyRelay::from_config(given)?);
///     Ok(())
/// });
/// ```
///
/// The host takes the pointer as a `Box<dyn GeyserPlugin>`: the library
/// must be built with the host's Rust toolchain and plugin interface.
#[macro_export]
macro_rules! export_plugin {
    ($factory:expr) => {
        /// What a host calls to make the plugin.
        ///
        /// # Safety
        ///
        /// Built with the host's toolchain and plugin interface.
        #[unsafe(no_mangle)]
        #[allow(improper_ctypes_definitions)]
        pub unsafe extern "C" fn _create_plugin()
        -> *mut dyn $crate::host::geyser_plugin_interface::GeyserPlugin {
            let factory: $crate::Factory = $factory;
            let plugin: Box<dyn $crate::host::geyser_plugin_interface::GeyserPlugin> =
                Box::new($crate::MtxGeyser::with_extensions(factory));
            Box::into_raw(plugin)
        }
    };
}

/// No reserved addresses: a rival's writable keys are its maybe-writable
/// static keys, as its message declares them.
fn no_reserved<A>(_keys: &[A]) -> Option<&'static std::collections::HashSet<A>> {
    None
}

// mtx's own plugin registers nothing: the defaults only.
#[cfg(all(feature = "plugin", not(feature = "operator-example")))]
export_plugin!(|_, _| Ok(()));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deshredded_transaction_past_the_bounds_is_left_out() {
        let instruction = CompiledInstruction {
            program: 0,
            accounts: vec![0],
            data: vec![1],
        };
        let kept = deshred_record(
            3,
            [1; 64],
            vec![[2; 32]],
            vec![instruction.clone()],
            Some((4, 9)),
        )
        .unwrap();
        assert_eq!((kept.slot, kept.shreds), (3, Some((4, 9))));
        assert!(
            deshred_record(
                3,
                [1; 64],
                vec![[2; 32]; DESHRED_KEYS_MAX + 1],
                Vec::new(),
                None
            )
            .is_none()
        );
        assert!(
            deshred_record(
                3,
                [1; 64],
                Vec::new(),
                vec![instruction; DESHRED_INSTRUCTIONS_MAX + 1],
                None
            )
            .is_none()
        );
    }

    #[test]
    fn a_plugin_that_isnt_loaded_refuses_its_callbacks() {
        let plugin = MtxGeyser::default();
        assert!(
            plugin
                .update_slot_status(1, None, &HostSlotStatus::Processed)
                .is_err()
        );
    }

    #[test]
    fn a_configuration_that_cant_be_read_fails_the_load() {
        let mut plugin = MtxGeyser::default();
        let loaded = plugin.on_load("/nonexistent/mtx-geyser.json", false);
        assert!(matches!(
            loaded,
            Err(GeyserPluginError::ConfigFileReadError { .. })
        ));
        // Unloading what never loaded is nothing.
        plugin.on_unload();
    }

    #[test]
    fn a_panic_in_a_callback_is_an_error_not_the_hosts_problem() {
        let caught = guarded(|| panic!("a bug"));
        assert!(caught.is_err());
    }

    #[test]
    fn every_status_the_host_names_has_ours() {
        let dead = HostSlotStatus::Dead("why".into());
        assert_eq!(slot_status(&dead), SlotStatus::Dead);
        assert_eq!(
            slot_status(&HostSlotStatus::FirstShredReceived),
            SlotStatus::FirstShredReceived
        );
        assert_eq!(slot_status(&HostSlotStatus::Rooted), SlotStatus::Rooted);
    }
}
