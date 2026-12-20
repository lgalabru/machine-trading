//! Shared, durable transaction-fee admission for hosted live strategies.
//!
//! This supplements mandate enforcement. It does not value positions or
//! authorize pool trading. One state file is owned by one runtime process.
mod accounting;
mod atomic;
mod cycles;
mod evidence;
mod execution;
mod exits;
mod expiry;
pub(crate) mod expiry_watch;
mod fees;
mod inventory;
mod inventory_cycle;
mod legs;
mod maintenance;
mod migration;
mod roundtrip;
mod staged;
mod store;
pub use atomic::AtomicPlan;
pub use staged::InventoryPlan;
#[cfg(test)]
mod tests;
/// A risk configuration in a fresh directory, for other modules' tests.
#[cfg(test)]
pub(crate) fn tests_config() -> Config {
    tests::config()
}
mod transport;
mod wal;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

pub use inventory_cycle::InventoryCycle;
use mtx_core::{
    execution::Role,
    risk::{Budget, Reservation, RiskEnforcer, RiskPolicy},
};
use serde::{Deserialize, Serialize};
use solana_pubkey::Pubkey;
use solana_transaction::{Hash, Signature};
pub use transport::GuardedChain;

/// Bounds configuration scans and journal size; operators split larger desks
/// into separately funded authorities rather than silently dropping checks.
const SCOPES_MAX: usize = 128;
/// Bound replay evidence. Only finalized transactions with expired recent
/// blockhashes may retire; uncertain outcomes never release capacity.
const RECORDS_MAX: usize = 4_096;
const NAME_BYTES_MAX: usize = 128;

pub use mtx_core::risk::FeeRiskConfig as Config;

fn validate_config(config: &Config) -> Result<(), String> {
    if config.state.as_os_str().is_empty()
        || config.pending_max == 0
        || config.pending_max > mtx_core::risk::PENDING_MAX
    {
        return Err("invalid risk path or pending capacity".into());
    }
    for scopes in [&config.wallets, &config.strategies] {
        if scopes.is_empty() || scopes.len() > SCOPES_MAX {
            return Err("risk requires 1..=128 wallet and strategy limits".into());
        }
        if scopes
            .keys()
            .any(|name| name.is_empty() || name.len() > NAME_BYTES_MAX)
        {
            return Err("invalid risk scope name".into());
        }
    }
    for wallet in config.wallets.keys() {
        wallet
            .parse::<Pubkey>()
            .map_err(|_| "invalid risk wallet")?;
    }
    for (wallet, bound) in &config.wallet_pending_max {
        if !config.wallets.contains_key(wallet) {
            return Err("a pending bound names a wallet without a fee scope".into());
        }
        if *bound == 0 || *bound > mtx_core::risk::WALLET_PENDING_MAX || *bound > config.pending_max
        {
            return Err("a wallet's pending bound must be within 1..=8 and the authority's".into());
        }
    }
    exits::validate(config)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    atomic: Option<mtx_core::roundtrip::receipt::Contract>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expiry_proof: Option<mtx_kit::chain::expiry::Proof>,
    #[serde(default)]
    settlement_digest: Option<[u8; 32]>,
    digest: [u8; 32],
    #[serde(default)]
    blockhash: Option<Hash>,
    /// The last block height that can include it (`mtx_core::blockhash`).
    /// Written only when known, so journals without it stay readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_valid_block_height: Option<u64>,
    #[serde(default)]
    purpose: exits::Purpose,
    #[serde(default, skip_serializing_if = "Role::is_trade")]
    role: Role,
    wallet: String,
    strategy: String,
    reservations: [Reservation; 3],
    fee_reserved_lamports: u64,
    fee_paid_lamports: Option<u64>,
    /// The Jito tip the transaction declares, inside `fee_reserved_lamports`:
    /// paid only if it succeeds. Absent before tipped bundles, and for any
    /// send that doesn't tip.
    #[serde(default, skip_serializing_if = "is_zero")]
    tip_lamports: u64,
    /// The swaps it was sent to make (`mtx_core::execution::Record::legs`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    legs: Vec<mtx_core::execution::Leg>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    #[serde(default)]
    execution: execution::Book,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    cycles: BTreeMap<String, cycles::Cycle>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    roundtrip_runs: BTreeMap<String, roundtrip::Run>,
    #[serde(default)]
    accounting: mtx_core::risk::accounting::Ledger,
    #[serde(default)]
    inventory: BTreeMap<String, mtx_core::risk::accounting::InventorySnapshot>,
    version: u32,
    #[serde(default)]
    sequence: u64,
    #[serde(default)]
    archived: Archived,
    config: Config,
    portfolio: RiskEnforcer,
    wallets: BTreeMap<String, RiskEnforcer>,
    strategies: BTreeMap<String, RiskEnforcer>,
    records: BTreeMap<String, Record>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Event {
    DeliveryObserved {
        signature: String,
        accepted: bool,
        at_ms: u64,
    },
    Expired {
        #[serde(default)]
        at_ms: u64,
        proof: mtx_kit::chain::expiry::Proof,
    },
    RegisterCycle {
        strategy: String,
        policy: mtx_core::inventory_cycle::Policy,
        #[serde(default)]
        opening: Option<mtx_core::inventory_cycle::OpeningPosition>,
        #[serde(default)]
        registered_ms: u64,
    },
    RenewRun {
        wallet: String,
        renewed_at_ms: u64,
        duration_ms: u64,
    },
    EndRun {
        wallet: String,
        ended_at_ms: u64,
    },
    Reserve {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        atomic: Option<mtx_core::roundtrip::receipt::Contract>,
        #[serde(default)]
        at_ms: u64,
        #[serde(default)]
        inventory: Option<Box<cycles::Admission>>,
        #[serde(default)]
        roundtrip: Option<Box<roundtrip::Run>>,
        strategy: String,
        wallet: String,
        signature: String,
        digest: [u8; 32],
        #[serde(default)]
        blockhash: Option<Hash>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_valid_block_height: Option<u64>,
        #[serde(default)]
        purpose: exits::Purpose,
        /// Funding (deployment setup) or a trade; written only for funding,
        /// so journals without it stay readable by older runtimes.
        #[serde(default, skip_serializing_if = "Role::is_trade")]
        role: Role,
        /// The lamports reserved: the network fee, plus `tip_lamports`.
        fee: u64,
        balance_lamports: u64,
        /// Written only when the send tips, so journals without tips stay
        /// readable by runtimes before this field.
        #[serde(default, skip_serializing_if = "is_zero")]
        tip_lamports: u64,
        /// Written only when the host staged its swaps, so journals without
        /// legs stay readable by runtimes before this field.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        legs: Vec<mtx_core::execution::Leg>,
    },
    Receipt {
        signature: String,
        fee: u64,
    },
    Settlement {
        #[serde(default)]
        at_ms: u64,
        #[serde(default)]
        error: Option<String>,
        /// The decoded failure; written only when there is one, so a journal
        /// without failures stays readable by runtimes before this field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<mtx_core::failure::Failure>,
        signature: String,
        receipt: mtx_core::risk::accounting::Settlement,
    },
    Hold {
        held: bool,
    },
    Inventory {
        snapshot: mtx_core::risk::accounting::InventorySnapshot,
    },
    Configure {
        config: Config,
    },
    Fault,
    Retire {
        signature: String,
    },
}

/// One shared authority, including all strategies and all transports.
pub struct Authority {
    staged_atomic: BTreeMap<Pubkey, (String, AtomicPlan)>,
    /// The swaps a host guard last authorized per wallet, until a send of
    /// them is admitted (`legs.rs`). Ephemeral: losing them on restart
    /// loses only the description of sends not yet admitted.
    staged_legs: BTreeMap<Pubkey, legs::Staged>,
    staged_inventory: BTreeMap<Pubkey, (String, InventoryPlan)>,
    pub balances: Option<mtx_kit::chain::inventory::service::Service>,
    serial_wallets: BTreeMap<Pubkey, mtx_core::roundtrip::Policy>,
    /// Wallets whose round-trip run an operator ended since their seat
    /// registered: their sends are refused until a seat registers again,
    /// so none goes out without a run bounding it.
    ended_wallets: std::collections::BTreeSet<Pubkey>,
    state: State,
    store: store::Store,
    inventory_status: BTreeMap<String, mtx_core::risk::accounting::InventoryStatus>,
    receipt_cursor: usize,
    retirement_cursor: usize,
    monitoring: mtx_core::risk::FeeRiskMonitoring,
    /// The last reservation's microseconds, cumulative: its checks, its
    /// round-trip run, its journal write and apply. Logged with admission's.
    pub(super) reserve_us: [u32; 3],
    /// The last durable event's microseconds, cumulative: encoded, synced
    /// to the log, applied.
    pub(super) persist_us: [u32; 3],
    /// A checkpoint off the send path is under way (`maintenance.rs`): its
    /// snapshot is being written outside the lock.
    pub(super) checkpointing: bool,
}

impl Authority {
    pub fn open(config: Config) -> Result<Arc<Mutex<Self>>, String> {
        validate_config(&config)?;
        let mut store = store::Store::open(&config.state)?;
        let mut state = match store.read()? {
            Some(bytes) => {
                let state: State =
                    serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
                state.validate(&state.config)?;
                state
            }
            None => {
                let state = State::new(config.clone())?;
                store.write(&serde_json::to_vec(&state).map_err(|error| error.to_string())?)?;
                store.initialize_log()?;
                state
            }
        };
        for bytes in store.events(state.sequence)? {
            let event: Event = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            state.apply(event)?;
        }
        state.sequence = store.sequence();
        state.validate(&config)?;
        if state.backfill_executions() {
            state.validate(&config)?;
            store.checkpoint(&serde_json::to_vec(&state).map_err(|e| e.to_string())?)?;
        }
        Ok(Arc::new(Mutex::new(Self {
            staged_atomic: BTreeMap::new(),
            staged_legs: BTreeMap::new(),
            staged_inventory: BTreeMap::new(),
            state,
            store,
            inventory_status: BTreeMap::new(),
            balances: None,
            serial_wallets: BTreeMap::new(),
            ended_wallets: Default::default(),
            receipt_cursor: 0,
            retirement_cursor: 0,
            reserve_us: [0; 3],
            persist_us: [0; 3],
            checkpointing: false,
            monitoring: mtx_core::risk::FeeRiskMonitoring {
                started_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                ..Default::default()
            },
        })))
    }

    /// [`Authority::reserve_tipped`] without a tip, as tests reserve.
    #[cfg(test)]
    fn reserve(
        &mut self,
        strategy: &str,
        wallet: &Pubkey,
        signature: Signature,
        identity: impl Into<TransactionIdentity>,
        fee: u64,
        balance_lamports: u64,
    ) -> Result<(), String> {
        self.reserve_tipped(
            strategy,
            wallet,
            signature,
            identity,
            fee,
            0,
            balance_lamports,
        )
    }

    /// Reserve `fee` plus the `tip` the transaction declares: both count
    /// against every budget, and settlement consumes the tip only if the
    /// transaction succeeded.
    #[allow(clippy::too_many_arguments)]
    fn reserve_tipped(
        &mut self,
        strategy: &str,
        wallet: &Pubkey,
        signature: Signature,
        identity: impl Into<TransactionIdentity>,
        fee: u64,
        tip: u64,
        balance_lamports: u64,
    ) -> Result<(), String> {
        let started = std::time::Instant::now();
        let fee = fee.checked_add(tip).ok_or("fee and tip overflow")?;
        if self.state.cycles.contains_key(&wallet.to_string()) {
            return Err("inventory wallet requires inventory admission".into());
        }
        if self.ended_wallets.contains(wallet) {
            return Err(
                "the wallet's round-trip run was ended; its strategy must start again to open a new run"
                    .into(),
            );
        }
        if self.serial_wallets.contains_key(wallet)
            || self.state.roundtrip_runs.contains_key(&wallet.to_string())
        {
            // The durable fee reservation is also the wallet's lease, shared
            // by every transport through this lock: up to its pending bound,
            // each one holding its worst-case input, and unknown outcomes keep
            // theirs.
            let unresolved = self.check_trading_pending(&wallet.to_string())?;
            if unresolved > 0 {
                self.check_concurrent_input(*wallet, unresolved)?;
            }
        }
        let identity = identity.into();
        self.state.preflight(
            strategy,
            wallet,
            signature,
            fee,
            balance_lamports,
            identity.purpose,
        )?;
        let checked = started.elapsed();
        let roundtrip = self.next_roundtrip(wallet, super::roundtrip::now_ms()?)?;
        let micros = |at: std::time::Duration| u32::try_from(at.as_micros()).unwrap_or(u32::MAX);
        self.reserve_us = [micros(checked), micros(started.elapsed()), 0];
        let persisted = self.persist(Event::Reserve {
            atomic: None,
            at_ms: super::roundtrip::now_ms()?,
            inventory: None,
            roundtrip: roundtrip.map(Box::new),
            strategy: strategy.into(),
            wallet: wallet.to_string(),
            signature: signature.to_string(),
            digest: identity.digest,
            blockhash: identity.blockhash,
            last_valid_block_height: identity.last_valid_block_height,
            purpose: identity.purpose,
            role: identity.role,
            fee,
            balance_lamports,
            tip_lamports: tip,
            legs: identity.legs,
        });
        self.reserve_us[2] = micros(started.elapsed());
        persisted
    }

    #[cfg(test)]
    fn reconcile(&mut self, signature: Signature, fee: u64) -> Result<(), String> {
        let key = signature.to_string();
        let record = self.state.records.get(&key).ok_or("unreserved receipt")?;
        if self.state.cycles.contains_key(&record.wallet) || record.atomic.is_some() {
            return Err("inventory requires a complete accounting settlement".into());
        }
        if let Some(paid) = record.fee_paid_lamports {
            return if paid == fee {
                Ok(())
            } else {
                Err("conflicting receipt".into())
            };
        }
        if let Err(error) = self.state.check_receipt(&key, fee) {
            self.persist(Event::Fault)?;
            return Err(error);
        }
        self.persist(Event::Receipt {
            signature: key,
            fee,
        })
    }

    pub fn check_scope(&self, strategy: &str, wallet: Pubkey) -> Result<(), String> {
        if !self.state.strategies.contains_key(strategy) {
            return Err("strategy has no risk budget".into());
        }
        if !self.state.wallets.contains_key(&wallet.to_string()) {
            return Err("wallet has no risk budget".into());
        }
        Ok(())
    }

    pub fn status(&self) -> Result<mtx_core::risk::FeeRiskStatus, String> {
        use mtx_core::risk::{FeeRiskStatus, FeeScopeStatus};
        let authority_held = self.state.portfolio.is_held() || self.store.is_failed();
        let scope = |ledger: &RiskEnforcer| -> Result<FeeScopeStatus, String> {
            Ok(FeeScopeStatus {
                limit_lamports: ledger.budget().limit,
                paid_lamports: ledger.budget().committed,
                reserved_lamports: ledger.reserved().map_err(debug)?,
                held: ledger.is_held() || authority_held,
            })
        };
        let scopes = |ledgers: &BTreeMap<String, RiskEnforcer>| {
            ledgers
                .iter()
                .map(|(name, ledger)| Ok((name.clone(), scope(ledger)?)))
                .collect::<Result<BTreeMap<_, _>, String>>()
        };
        let mut portfolio = scope(&self.state.portfolio)?;
        portfolio.held |= self.store.is_failed();
        let mut monitoring = self.monitoring.clone();
        monitoring.pending = self
            .state
            .records
            .values()
            .filter(|r| r.fee_paid_lamports.is_none())
            .count() as u32;
        monitoring.inventory_registered_ms = Some(self.inventory_registration_times());
        monitoring.pending_max = self.state.config.pending_max;
        monitoring.transaction_fee_lamports_max = self.state.config.transaction_fee_lamports_max;
        monitoring.storage_fault = self.store.is_failed();
        monitoring.exit_reserve = self.state.config.exit_reserve;
        monitoring.host_exits_pending = Some(
            self.state
                .records
                .values()
                .filter(|record| {
                    matches!(record.purpose, exits::Purpose::HostExit)
                        && record.fee_paid_lamports.is_none()
                })
                .count() as u32,
        );
        monitoring.host_exits_admitted = Some(monitoring.host_exits_admitted.unwrap_or(0));
        monitoring.roundtrip_runs = Some(
            self.state
                .roundtrip_runs
                .iter()
                .map(|(wallet, run)| Ok((wallet.clone(), run.status(super::roundtrip::now_ms()?)?)))
                .collect::<Result<_, String>>()?,
        );
        monitoring.inventory_cycles = Some(self.inventory_cycle_status()?);
        monitoring.records_retired = Some(self.state.archived.records);
        monitoring.ledger_sequence = Some(self.state.sequence);
        Ok(FeeRiskStatus {
            accounting: Some(Box::new(self.state.accounting.summary())),
            inventory: Some(Box::new(self.inventory_status.clone())),
            portfolio,
            wallets: scopes(&self.state.wallets)?,
            strategies: scopes(&self.state.strategies)?,
            records: self.state.records.len() as u32,
            records_max: RECORDS_MAX as u32,
            monitoring: Some(Box::new(monitoring)),
        })
    }

    fn next_pending(&mut self) -> Option<Signature> {
        let pending = self.pending();
        if pending.is_empty() {
            return None;
        }
        self.receipt_cursor %= pending.len();
        let signature = pending[self.receipt_cursor];
        self.receipt_cursor += 1;
        Some(signature)
    }

    pub(crate) fn pending(&self) -> Vec<Signature> {
        assert!(self.state.records.len() <= RECORDS_MAX);
        self.state
            .records
            .iter()
            .filter(|(_, record)| record.fee_paid_lamports.is_none())
            .map(|(signature, _)| signature.parse().expect("validated signature"))
            .collect()
    }

    /// Operator holds are durable and cannot clear sticky accounting faults.
    pub fn hold(&mut self, held: bool) -> Result<(), String> {
        self.persist(Event::Hold { held })
    }

    fn persist(&mut self, event: Event) -> Result<(), String> {
        if !self.state.execution.has_capacity() {
            return Err("execution revision exhausted".into());
        }
        let started = std::time::Instant::now();
        // A background task checkpoints off the send path
        // (`Authority::checkpoint_begin`); only a log it let grow past the
        // overdue bound is checkpointed here, and never while its snapshot is
        // being written, which a newer one here would race.
        let is_checkpoint = self.store.checkpoint_overdue() && !self.checkpointing;
        if is_checkpoint {
            self.checkpoint()?;
        }
        let checkpointed = started.elapsed();
        let bytes = serde_json::to_vec(&event).map_err(|error| error.to_string())?;
        let encoded = started.elapsed();
        self.store.append(&bytes)?;
        let appended = started.elapsed();
        // Preflight and append share the authority lock. Replay must agree.
        self.state
            .apply(event)
            .expect("validated durable event must apply");
        self.state.sequence = self.store.sequence();
        let us = |at: std::time::Duration| u64::try_from(at.as_micros()).unwrap_or(u64::MAX);
        let micros = |at| u32::try_from(us(at)).unwrap_or(u32::MAX);
        self.persist_us = [
            micros(encoded.saturating_sub(checkpointed)),
            micros(appended.saturating_sub(checkpointed)),
            micros(started.elapsed().saturating_sub(checkpointed)),
        ];
        // Only a slow one: most events persist in tens of microseconds.
        if started.elapsed() >= std::time::Duration::from_micros(PERSIST_SLOW_US) {
            tracing::info!(
                is_checkpoint,
                checkpointed_us = us(checkpointed),
                encoded_us = us(encoded),
                appended_us = us(appended),
                applied_us = us(started.elapsed()),
                bytes = bytes.len(),
                "risk persist timing"
            );
        }
        Ok(())
    }
}

/// A durable event slower than this is logged with its parts: a synced
/// append takes about 35 µs on a mainnet node's disk (2026-12-20).
const PERSIST_SLOW_US: u64 = 150;

struct LimitsOnly;
impl RiskPolicy<()> for LimitsOnly {
    type Rejection = std::convert::Infallible;
    fn assess(&self, _: &()) -> Result<(), Self::Rejection> {
        Ok(())
    }
}
fn reserve(
    ledger: &mut RiskEnforcer,
    fee: u64,
    purpose: exits::Purpose,
) -> Result<Reservation, String> {
    match purpose {
        exits::Purpose::Orders => ledger.reserve(&LimitsOnly, &(), fee),
        exits::Purpose::HostExit => ledger.reserve_exit(&LimitsOnly, &(), fee),
    }
    .map_err(debug)
}
fn debug(error: impl std::fmt::Debug) -> String {
    format!("risk: {error:?}")
}

impl State {
    fn apply(&mut self, event: Event) -> Result<(), String> {
        match event {
            Event::DeliveryObserved {
                signature,
                accepted,
                at_ms,
            } => {
                if !self.records.contains_key(&signature) {
                    return Err("delivery observation lacks a reservation".into());
                }
                self.observe_delivery(&signature, accepted, at_ms);
                Ok(())
            }
            Event::Expired { proof, at_ms } => {
                let signature = proof.signature.to_string();
                self.apply_expiry(proof)?;
                self.execution_expired(&signature, at_ms);
                Ok(())
            }
            Event::RegisterCycle {
                strategy,
                policy,
                opening,
                registered_ms,
            } => self.register_cycle(strategy, policy, opening, registered_ms),
            Event::Reserve {
                atomic,
                at_ms,
                inventory,
                roundtrip,
                strategy,
                wallet,
                signature,
                digest,
                blockhash,
                last_valid_block_height,
                purpose,
                role,
                fee,
                balance_lamports,
                tip_lamports,
                legs,
            } => {
                mtx_core::execution::validate_legs(&legs)?;
                if tip_lamports > fee
                    || (tip_lamports > 0 && (atomic.is_some() || inventory.is_some()))
                {
                    return Err("a tip outside its fee reservation or profile".into());
                }
                if let Some(contract) = &atomic {
                    if inventory.is_some() || !matches!(purpose, exits::Purpose::Orders) {
                        return Err("atomic settlement conflicts with admission profile".into());
                    }
                    let run = roundtrip
                        .as_ref()
                        .ok_or("atomic settlement requires durable run limits")?;
                    run.check_contract(&wallet, contract)?;
                }
                let cycle = self.reserved_cycle(
                    &wallet,
                    &strategy,
                    &signature,
                    digest,
                    inventory.as_deref(),
                )?;
                let wallet = wallet.parse().map_err(|_| "invalid event wallet")?;
                let signature = signature.parse().map_err(|_| "invalid event signature")?;
                self.preflight(
                    &strategy,
                    &wallet,
                    signature,
                    fee,
                    balance_lamports,
                    purpose,
                )?;
                if roundtrip.is_none() && self.roundtrip_runs.contains_key(&wallet.to_string()) {
                    return Err("round trip reservation omitted durable run limits".into());
                }
                if let Some(run) = roundtrip {
                    run.validate_successor(self.roundtrip_runs.get(&wallet.to_string()))?;
                    self.roundtrip_runs.insert(wallet.to_string(), *run);
                }
                self.apply_reservation(
                    &strategy,
                    &wallet,
                    signature,
                    TransactionIdentity {
                        digest,
                        blockhash,
                        last_valid_block_height,
                        purpose,
                        role,
                        legs,
                    },
                    fee,
                )?;
                let record = self
                    .records
                    .get_mut(&signature.to_string())
                    .expect("reserved signature");
                record.atomic = atomic;
                record.tip_lamports = tip_lamports;
                self.ensure_execution(&signature.to_string(), at_ms);
                if let Some(cycle) = cycle {
                    self.cycles.insert(wallet.to_string(), cycle);
                }
                Ok(())
            }
            Event::Receipt { signature, fee } => {
                if self.records.get(&signature).is_some_and(|record| {
                    self.cycles.contains_key(&record.wallet) || record.atomic.is_some()
                }) {
                    return Err("inventory cannot settle from fee-only evidence".into());
                }
                if !self.records.contains_key(&signature) {
                    return Err("unreserved receipt".into());
                }
                self.apply_receipt(&signature, fee)?;
                self.execution_legacy(&signature, fee);
                Ok(())
            }
            Event::Settlement {
                signature,
                receipt,
                at_ms,
                error,
                failure,
            } => {
                self.apply_settlement(&signature, &receipt)?;
                self.execution_settled(&signature, &receipt, at_ms, error, failure);
                Ok(())
            }
            Event::Hold { held } => {
                self.portfolio.set_held(held);
                Ok(())
            }
            Event::Retire { signature } => self.apply_retirement(&signature),
            Event::Inventory { snapshot } => self.apply_inventory(snapshot),
            Event::Configure { config } => self.apply_configuration(config),
            Event::RenewRun {
                wallet,
                renewed_at_ms,
                duration_ms,
            } => self.apply_run_renewal(&wallet, renewed_at_ms, duration_ms),
            Event::EndRun {
                wallet,
                ended_at_ms,
            } => self.apply_run_end(&wallet, ended_at_ms),
            Event::Fault => {
                self.portfolio.latch_fault();
                Ok(())
            }
        }
    }

    fn preflight(
        &self,
        strategy: &str,
        wallet: &Pubkey,
        signature: Signature,
        fee: u64,
        balance_lamports: u64,
        purpose: exits::Purpose,
    ) -> Result<(), String> {
        let headroom = exits::headroom(&self.config, purpose)?;
        if self.records.contains_key(&signature.to_string()) {
            // Do not resend uncertain transactions through a fresh admission.
            return Err("transaction already admitted; reconcile its original signature".into());
        }
        if self.records.len() >= RECORDS_MAX - headroom.pending as usize {
            return Err("risk epoch full".into());
        }
        if fee > self.config.transaction_fee_lamports_max {
            return Err("transaction fee limit".into());
        }
        let wallet = wallet.to_string();
        let reserved = self
            .wallets
            .get(&wallet)
            .ok_or("wallet has no risk budget")?
            .reserved()
            .map_err(debug)?;
        if reserved
            .checked_add(fee)
            .and_then(|amount| amount.checked_add(headroom.fee_lamports))
            .ok_or("wallet fee reservation overflow")?
            > balance_lamports
        {
            return Err("insufficient native balance after pending fee reservations".into());
        }
        for ledger in [
            &self.portfolio,
            self.wallets
                .get(&wallet)
                .ok_or("wallet has no risk budget")?,
            self.strategies
                .get(strategy)
                .ok_or("strategy has no risk budget")?,
        ] {
            exits::check(ledger, fee, headroom, self.config.pending_max, purpose)?;
        }
        Ok(())
    }

    fn apply_reservation(
        &mut self,
        strategy: &str,
        wallet: &Pubkey,
        signature: Signature,
        identity: TransactionIdentity,
        fee: u64,
    ) -> Result<(), String> {
        let portfolio = reserve(&mut self.portfolio, fee, identity.purpose)?;
        let wallet_reservation = reserve(
            self.wallets
                .get_mut(&wallet.to_string())
                .ok_or("wallet has no risk budget")?,
            fee,
            identity.purpose,
        )?;
        let strategy_reservation = reserve(
            self.strategies
                .get_mut(strategy)
                .ok_or("strategy has no risk budget")?,
            fee,
            identity.purpose,
        )?;
        self.records.insert(
            signature.to_string(),
            Record {
                atomic: None,
                expiry_proof: None,
                settlement_digest: None,
                digest: identity.digest,
                blockhash: identity.blockhash,
                last_valid_block_height: identity.last_valid_block_height,
                purpose: identity.purpose,
                role: identity.role,
                wallet: wallet.to_string(),
                strategy: strategy.into(),
                reservations: [portfolio, wallet_reservation, strategy_reservation],
                fee_reserved_lamports: fee,
                fee_paid_lamports: None,
                tip_lamports: 0,
                legs: identity.legs,
            },
        );
        Ok(())
    }

    fn check_receipt(&self, key: &str, fee: u64) -> Result<(), String> {
        let record = self.records.get(key).ok_or("unreserved receipt")?;
        if record.fee_paid_lamports.is_some() {
            return Err("duplicate receipt event".into());
        }
        self.portfolio
            .check_reconcile(record.reservations[0], fee)
            .map_err(debug)?;
        self.wallets
            .get(&record.wallet)
            .ok_or("missing reserved wallet")?
            .check_reconcile(record.reservations[1], fee)
            .map_err(debug)?;
        self.strategies
            .get(&record.strategy)
            .ok_or("missing reserved strategy")?
            .check_reconcile(record.reservations[2], fee)
            .map_err(debug)?;
        Ok(())
    }

    fn apply_receipt(&mut self, key: &str, fee: u64) -> Result<(), String> {
        self.check_receipt(key, fee)?;
        let record = self.records.get_mut(key).expect("validated receipt record");
        self.portfolio
            .reconcile(record.reservations[0], fee)
            .map_err(debug)?;
        self.wallets
            .get_mut(&record.wallet)
            .expect("reserved wallet")
            .reconcile(record.reservations[1], fee)
            .map_err(debug)?;
        self.strategies
            .get_mut(&record.strategy)
            .expect("reserved strategy")
            .reconcile(record.reservations[2], fee)
            .map_err(debug)?;
        record.fee_paid_lamports = Some(fee);
        Ok(())
    }

    fn new(config: Config) -> Result<Self, String> {
        let ledger = |limit| {
            RiskEnforcer::new(
                Budget {
                    limit,
                    committed: 0,
                },
                config.pending_max,
            )
            .map_err(debug)
        };
        let ledgers = |limits: &BTreeMap<String, u64>| {
            limits
                .iter()
                .map(|(key, limit)| Ok((key.clone(), ledger(*limit)?)))
                .collect::<Result<BTreeMap<_, _>, String>>()
        };
        Ok(Self {
            execution: execution::Book::default(),
            cycles: BTreeMap::new(),
            roundtrip_runs: BTreeMap::new(),
            inventory: BTreeMap::new(),
            accounting: Default::default(),
            version: 2,
            sequence: 0,
            archived: Archived::default(),
            portfolio: ledger(config.portfolio_fee_lamports)?,
            wallets: ledgers(&config.wallets)?,
            strategies: ledgers(&config.strategies)?,
            records: BTreeMap::new(),
            config,
        })
    }

    fn validate(&self, config: &Config) -> Result<(), String> {
        if self.version != 2 || &self.config != config {
            return Err("risk configuration changed; explicit migration required".into());
        }
        if self.records.len() > RECORDS_MAX
            || self.wallets.len() != config.wallets.len()
            || self.strategies.len() != config.strategies.len()
        {
            return Err("invalid risk snapshot counts".into());
        }
        self.portfolio.validate().map_err(debug)?;
        if self.portfolio.budget().limit != config.portfolio_fee_lamports {
            return Err("portfolio limit mismatch".into());
        }
        for (ledgers, limits) in [
            (&self.wallets, &config.wallets),
            (&self.strategies, &config.strategies),
        ] {
            for (key, limit) in limits {
                let ledger = ledgers.get(key).ok_or("missing scope")?;
                ledger.validate().map_err(debug)?;
                if ledger.budget().limit != *limit {
                    return Err("scope limit mismatch".into());
                }
            }
        }
        for (signature, record) in &self.records {
            self.validate_expiry(signature, record)?;
            if let Some(contract) = &record.atomic {
                let run = self
                    .roundtrip_runs
                    .get(&record.wallet)
                    .ok_or("atomic receipt missing run limits")?;
                run.check_contract(&record.wallet, contract)?;
                if record.fee_paid_lamports.is_some()
                    && record.settlement_digest.is_none()
                    && record.expiry_proof.is_none()
                {
                    return Err("atomic route lacks complete settlement or expiry evidence".into());
                }
            }
            if matches!(record.purpose, exits::Purpose::HostExit) && config.exit_reserve.is_none() {
                return Err("exit record without an authorized reserve".into());
            }
            signature
                .parse::<Signature>()
                .map_err(|_| "invalid stored signature")?;
            if !self.wallets.contains_key(&record.wallet)
                || !self.strategies.contains_key(&record.strategy)
            {
                return Err("unknown stored scope".into());
            }
        }
        if self.archived.records > self.sequence {
            return Err("retired record count exceeds durable event sequence".into());
        }
        self.validate_cycles()?;
        self.validate_roundtrip_runs()?;
        self.validate_inventory()?;
        self.accounting.validate()?;
        if self
            .accounting
            .wallets
            .keys()
            .any(|key| !self.wallets.contains_key(key))
            || self
                .accounting
                .strategies
                .keys()
                .any(|key| !self.strategies.contains_key(key))
        {
            return Err("unknown accounting scope".into());
        }
        if self.accounting.totals.network_fee_lamports > self.portfolio.budget().committed {
            return Err("accounted fees exceed durable fee payments".into());
        }
        self.execution.validate()?;
        self.archived.validate(&self.config)?;
        self.validate_records()?;
        Ok(())
    }
    fn validate_records(&self) -> Result<(), String> {
        let check = |ledger: &RiskEnforcer, scope: Option<(&str, bool)>, index: usize| {
            let mut pending = std::collections::HashSet::new();
            let mut paid = match scope {
                None => self.archived.portfolio,
                Some((name, true)) => *self.archived.wallets.get(name).unwrap_or(&0),
                Some((name, false)) => *self.archived.strategies.get(name).unwrap_or(&0),
            };
            for record in self.records.values() {
                if let Some((name, wallet)) = scope {
                    let actual = if wallet {
                        &record.wallet
                    } else {
                        &record.strategy
                    };
                    if actual != name {
                        continue;
                    }
                }
                if let Some(fee) = record.fee_paid_lamports {
                    paid = paid.checked_add(fee).ok_or("receipt total overflow")?;
                } else {
                    if !pending.insert(record.reservations[index]) {
                        return Err("duplicate reservation reference");
                    }
                    if !ledger.contains(record.reservations[index], record.fee_reserved_lamports) {
                        return Err("reservation mismatch");
                    }
                }
            }
            if ledger.pending_count() != pending.len() || ledger.budget().committed != paid {
                return Err("risk journal accounting mismatch");
            }
            Ok(())
        };
        check(&self.portfolio, None, 0)?;
        for (name, ledger) in &self.wallets {
            check(ledger, Some((name, true)), 1)?;
        }
        for (name, ledger) in &self.strategies {
            check(ledger, Some((name, false)), 2)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
struct TransactionIdentity {
    purpose: exits::Purpose,
    role: Role,
    digest: [u8; 32],
    blockhash: Option<Hash>,
    /// The last block height that can include it, when known: from the
    /// runtime's blockhash ring, or one past what RPC reported for a quoted
    /// blockhash (`mtx_core::blockhash`).
    last_valid_block_height: Option<u64>,
    /// The swaps it makes, as the host that built them staged them
    /// ([`Authority::stage_legs`]); empty otherwise.
    legs: Vec<mtx_core::execution::Leg>,
}
impl From<[u8; 32]> for TransactionIdentity {
    fn from(digest: [u8; 32]) -> Self {
        Self {
            purpose: exits::Purpose::Orders,
            role: Role::Trade,
            digest,
            blockhash: None,
            last_valid_block_height: None,
            legs: vec![],
        }
    }
}

use maintenance::Archived;
