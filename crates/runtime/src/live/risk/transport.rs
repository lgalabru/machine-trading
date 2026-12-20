//! Both send methods pass through the same durable admission boundary.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use mtx_kit::chain::{ChainClient, ChainError, SimulationOutcome, TransactionSummary};
use sha2::{Digest, Sha256};
use solana_account::Account;
use solana_pubkey::Pubkey;
use solana_transaction::{Hash, Signature, versioned::VersionedTransaction};

use super::Authority;

/// The largest transaction, v1's (SIMD-0385), bounds validation, hashing and
/// serialization work; legacy and v0 are held to their own 1,232 bytes.
const TRANSACTION_BYTES_MAX: usize = mtx_kit::chain::MAX_TRANSACTION_SIZE;
/// Packet encoding limits bound each collection before allocating wire bytes.
const SIGNATURES_MAX: usize = 16;
const ACCOUNT_KEYS_MAX: usize = 256;
const LOOKUPS_MAX: usize = 32;
/// Hosted sheets need fewer than 64 instructions, including setup and compute.
const INSTRUCTIONS_MAX: usize = 64;
/// Bounds a fee quote, receipt read or transport call during admission.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Covers the delivery controller's 75-second observation window plus its
/// initial one-second submission, without cancelling recovery after ten seconds.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(80);
/// One receipt is attempted per send, keeping admission latency bounded.
/// Reservations remain charged until their final receipts are available.
const RECEIPTS_PER_SEND: usize = 1;
/// One diagnostic paragraph, bounded before exporting on the control socket.
const REFUSAL_CHARS_MAX: usize = 512;

pub struct GuardedChain {
    pub(super) reader: Arc<dyn ChainClient>,
    transport: Arc<dyn ChainClient>,
    pub(super) authority: Arc<Mutex<Authority>>,
    strategy: String,
    purpose: super::exits::Purpose,
    /// Funding for deployment setup, or the strategy's own trades.
    role: mtx_core::execution::Role,
    pub(super) wallet: Pubkey,
    pub(super) evidence: Option<super::evidence::Cache>,
    /// Proves its unlanded transactions expired, when given a history reader.
    expiry: Option<Expiry>,
    /// The blockhashes the validator produced, by height: what a send with a
    /// lifetime other than the newest is signed on, and how its expiry is
    /// known (`mtx_core::blockhash`).
    blockhashes: Option<Arc<super::super::blockhash::LatestBlockhash>>,
    /// Where a send that returns at dispatch runs on: the runtime that made
    /// this transport, on threads other than the caller's, and how many may
    /// be in flight at once (`DISPATCHES_MAX`).
    dispatch: Option<Dispatch>,
}

/// Sends dispatched and not yet answered at most: a wallet's pending bound
/// holds far fewer, and past it a send waits for its answer inline.
const DISPATCHES_MAX: usize = 16;

#[derive(Clone)]
struct Dispatch {
    runtime: tokio::runtime::Handle,
    slots: Arc<tokio::sync::Semaphore>,
}

/// A history reader and the watch it serves ([`super::expiry_watch`]).
#[derive(Clone)]
struct Expiry {
    reader: Arc<dyn mtx_kit::chain::expiry::Reader>,
    watch: Arc<super::expiry_watch::Watch>,
}

impl GuardedChain {
    pub(super) fn is_host_exit(&self) -> bool {
        matches!(self.purpose, super::exits::Purpose::HostExit)
    }

    pub fn new(
        reader: Arc<dyn ChainClient>,
        transport: Arc<dyn ChainClient>,
        authority: Arc<Mutex<Authority>>,
        strategy: String,
        wallet: Pubkey,
    ) -> Self {
        Self {
            reader,
            transport,
            authority,
            strategy,
            purpose: super::exits::Purpose::Orders,
            role: mtx_core::execution::Role::Trade,
            wallet,
            evidence: None,
            expiry: None,
            blockhashes: None,
            // Outside a runtime (tests that build it bare) every send waits.
            dispatch: tokio::runtime::Handle::try_current()
                .ok()
                .map(|runtime| Dispatch {
                    runtime,
                    slots: Arc::new(tokio::sync::Semaphore::new(DISPATCHES_MAX)),
                }),
        }
    }

    /// Sign sends asking a lifetime other than the newest on `blockhashes`,
    /// and admit those blockhashes ([`ChainClient::blockhash_for`]).
    pub fn with_blockhashes(
        mut self,
        blockhashes: Arc<super::super::blockhash::LatestBlockhash>,
    ) -> Self {
        self.blockhashes = Some(blockhashes);
        self
    }

    /// A rooted blockhash the ring holds that a transaction can still use,
    /// with its last valid height: what admission accepts besides the quoted
    /// ones. The fee doesn't depend on the blockhash (Agave prices it from
    /// the bank's fee structure, `check_transactions.rs`), so the quoted base
    /// fee prices it.
    fn ring_blockhash(&self, hash: &solana_transaction::Hash) -> Option<u64> {
        let blockhashes = self.blockhashes.as_ref()?;
        let (_, last_valid) = blockhashes.rooted_block(hash)?;
        (last_valid > blockhashes.tip_height()?).then_some(last_valid)
    }

    /// The same transport for deployment setup: what it sends funds the
    /// wallet, so results count it as capital, never profit.
    pub fn for_funding(mut self) -> Self {
        self.role = mtx_core::execution::Role::Funding;
        self
    }

    /// Prove, through `reader`, that its transactions which never land
    /// expired, releasing their reservations ([`super::expiry_watch`]).
    pub fn with_expiry_reader(mut self, reader: Arc<dyn mtx_kit::chain::expiry::Reader>) -> Self {
        self.expiry = Some(Expiry {
            reader,
            watch: Arc::default(),
        });
        self
    }

    /// A runtime-only capability. Guest sends never receive this transport.
    /// Exits quote their exact transaction on the control path. They must not
    /// depend on a trading cache invalidated by another strategy's settlement.
    pub(in crate::live) fn host_exits(&self) -> Arc<Self> {
        Arc::new(Self {
            reader: self.reader.clone(),
            transport: self.transport.clone(),
            authority: self.authority.clone(),
            strategy: self.strategy.clone(),
            wallet: self.wallet,
            evidence: None,
            // The trading transport's watch already covers the wallet's records.
            expiry: None,
            blockhashes: self.blockhashes.clone(),
            purpose: super::exits::Purpose::HostExit,
            role: mtx_core::execution::Role::Trade,
            // An exit waits for its answer: the control path reports it.
            dispatch: None,
        })
    }

    /// One bounded refresh task per hosted strategy. Weak ownership ends the
    /// task after the strategy releases its transport, including failed startup.
    pub fn cached(
        reader: Arc<dyn ChainClient>,
        transport: Arc<dyn ChainClient>,
        authority: Arc<Mutex<Authority>>,
        strategy: String,
        wallet: Pubkey,
    ) -> Result<Arc<Self>, String> {
        Self::new(reader, transport, authority, strategy, wallet).with_cached_evidence()
    }

    /// Trading uses refreshed evidence; one-shot control work can stay uncached.
    pub fn with_cached_evidence(mut self) -> Result<Arc<Self>, String> {
        self.authority
            .lock()
            .expect("risk authority poisoned")
            .check_scope(&self.strategy, self.wallet)?;
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| "cached risk transport requires an async runtime")?;
        assert!(self.evidence.is_none(), "a transport starts one refresher");
        self.evidence = Some(Arc::new(Mutex::new(None)));
        let chain = Arc::new(self);
        let weak = Arc::downgrade(&chain);
        // The task owns no permanent strong reference and has no work queue.
        runtime.spawn(async move {
            let mut interval = tokio::time::interval(super::evidence::REFRESH_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut failures: u32 = 0;
            loop {
                interval.tick().await;
                let Some(chain) = weak.upgrade() else {
                    return;
                };
                let result = async {
                    chain.reconcile_pending().await?;
                    chain.refresh_evidence().await
                }
                .await;
                if let Some(expiry) = &chain.expiry {
                    expiry
                        .watch
                        .pass(&chain.authority, chain.reader.as_ref(), &expiry.reader)
                        .await;
                }
                // The snapshot is written on a blocking thread, off the
                // authority's lock: a send waits only for the state's clone.
                let authority = chain.authority.clone();
                let checkpointed = tokio::task::spawn_blocking(move || {
                    super::maintenance::checkpoint_off_lock(&authority)
                })
                .await;
                if !matches!(checkpointed, Ok(Ok(_))) {
                    let mut authority = chain.authority.lock().expect("risk authority poisoned");
                    authority.monitoring.evidence_errors =
                        authority.monitoring.evidence_errors.saturating_add(1);
                }
                let maintenance = chain.retire_settled().await;
                if maintenance.is_err() {
                    let mut authority = chain.authority.lock().expect("risk authority poisoned");
                    authority.monitoring.evidence_errors =
                        authority.monitoring.evidence_errors.saturating_add(1);
                }
                if result.is_err() {
                    {
                        let mut authority =
                            chain.authority.lock().expect("risk authority poisoned");
                        authority.monitoring.evidence_errors =
                            authority.monitoring.evidence_errors.saturating_add(1);
                    }
                    // Failed reads invalidate evidence; submission reports the
                    // unavailable state without logging in the hot path.
                    *chain
                        .evidence
                        .as_ref()
                        .expect("cached transport")
                        .lock()
                        .expect("risk evidence poisoned") = None;
                    failures = failures.saturating_add(1).min(5);
                    // A persistent endpoint failure must not create a 4 Hz retry
                    // storm. Evidence stays invalid throughout the bounded backoff.
                    tokio::time::sleep(std::time::Duration::from_secs((1_u64 << failures).min(30)))
                        .await;
                    interval.reset();
                } else {
                    failures = 0;
                }
            }
        });
        Ok(chain)
    }

    async fn admit(
        &self,
        transaction: &VersionedTransaction,
        fee_lamports_max: Option<u64>,
    ) -> Result<Signature, ChainError> {
        let result = self.admit_inner(transaction, fee_lamports_max).await;
        // One short accounting lock; no I/O, logging or durable write for telemetry.
        let mut authority = self.authority.lock().expect("risk authority poisoned");
        let monitoring = &mut authority.monitoring;
        monitoring.admission_calls = monitoring.admission_calls.saturating_add(1);
        match &result {
            Ok(_) => {
                monitoring.admitted = monitoring.admitted.saturating_add(1);
                if matches!(self.purpose, super::exits::Purpose::HostExit) {
                    monitoring.host_exits_admitted = Some(
                        monitoring
                            .host_exits_admitted
                            .unwrap_or(0)
                            .saturating_add(1),
                    );
                }
            }
            Err(error) => {
                monitoring.refused = monitoring.refused.saturating_add(1);
                // Bound the diagnostic retained and exported on the control socket.
                monitoring.last_refusal =
                    Some(error.to_string().chars().take(REFUSAL_CHARS_MAX).collect());
            }
        }
        result
    }

    fn observe_transport(&self, result: &Result<Signature, ChainError>, expected: Signature) {
        if !matches!(result, Ok(signature) if *signature == expected) {
            let mut authority = self.authority.lock().expect("risk authority poisoned");
            authority.monitoring.transport_errors =
                authority.monitoring.transport_errors.saturating_add(1);
        }
    }

    async fn admit_inner(
        &self,
        transaction: &VersionedTransaction,
        fee_lamports_max: Option<u64>,
    ) -> Result<Signature, ChainError> {
        let started = std::time::Instant::now();
        let (signature, digest) = validate_transaction(transaction, self.wallet)?;
        // A tip is a cost like the fee: reserved with it, against the same
        // budgets, and refused where its accounting has no profile.
        let tip = super::super::bundle::declared_tip(transaction).map_err(refused)?;
        let hash = *transaction.message.recent_blockhash();
        let ring_last_valid = self.ring_blockhash(&hash);
        let identity = super::TransactionIdentity {
            purpose: self.purpose,
            role: self.role,
            digest,
            blockhash: Some(hash),
            last_valid_block_height: ring_last_valid,
            // Taken with the reservation, under the same lock.
            legs: vec![],
        };
        if self.evidence.is_some() {
            let validated = started.elapsed();
            let snapshot = self.cached_snapshot()?;
            let identity = super::TransactionIdentity {
                last_valid_block_height: identity
                    .last_valid_block_height
                    .or_else(|| snapshot.last_valid(hash)),
                ..identity
            };
            let snapshotted = started.elapsed();
            let mut authority = self.authority.lock().expect("risk authority poisoned");
            let locked = started.elapsed();
            let paid = authority
                .state
                .wallets
                .get(&self.wallet.to_string())
                .expect("configured risk wallet")
                .budget()
                .committed;
            let (fee, balance) =
                snapshot.admission(transaction, paid, ring_last_valid.is_some())?;
            check_quote_fee(fee, fee_lamports_max)?;
            let priced = started.elapsed();
            self.reserve(
                &mut authority,
                transaction,
                signature,
                identity,
                (fee, tip),
                balance,
            )?;
            let us = |at: std::time::Duration| u64::try_from(at.as_micros()).unwrap_or(u64::MAX);
            let [checked_us, run_us, persisted_us] = authority.reserve_us;
            let [encoded_us, appended_us, applied_us] = authority.persist_us;
            // Where an admission's time goes, cumulative from its start; the
            // reservation's own parts from its start.
            tracing::info!(signature = %signature, checked_us, run_us, persisted_us,
                encoded_us, appended_us, applied_us,
                validated_us = us(validated),
                snapshotted_us = us(snapshotted), locked_us = us(locked), priced_us = us(priced),
                reserved_us = us(started.elapsed()), "risk admission parts");
            return Ok(signature);
        }
        // The cached calculation already validates the fee shape. Uncached
        // readers must also exclude nonces before recording expiry provenance.
        super::fees::calculate(transaction, 0).map_err(refused)?;
        self.reconcile_pending().await?;
        let (fee, (balance_lamports, paid, observed)) = tokio::try_join!(
            bounded(self.reader.transaction_fee(transaction)),
            self.admission_balance(),
        )?;
        check_quote_fee(fee, fee_lamports_max)?;
        if observed.elapsed() >= std::time::Duration::from_secs(1) {
            return Err(refused("native balance expired during admission"));
        }
        let mut authority = self.authority.lock().expect("risk authority poisoned");
        let current_paid = authority
            .state
            .wallets
            .get(&self.wallet.to_string())
            .expect("configured risk wallet")
            .budget()
            .committed;
        let spent = current_paid
            .checked_sub(paid)
            .ok_or_else(|| refused("risk paid total regressed"))?;
        let balance_lamports = balance_lamports.saturating_sub(spent);
        self.reserve(
            &mut authority,
            transaction,
            signature,
            identity,
            (fee, tip),
            balance_lamports,
        )?;
        // No await between durable admission and invoking the transport.
        Ok(signature)
    }

    fn reserve(
        &self,
        authority: &mut Authority,
        transaction: &VersionedTransaction,
        signature: Signature,
        identity: super::TransactionIdentity,
        (fee, tip): (u64, u64),
        balance: u64,
    ) -> Result<(), ChainError> {
        let identity = super::TransactionIdentity {
            legs: authority.take_legs(self.wallet, transaction),
            ..identity
        };
        let is_routed = super::atomic::is_routed(transaction).map_err(refused)?;
        let is_cycle = authority
            .state
            .cycles
            .contains_key(&self.wallet.to_string());
        if tip > 0 && (is_routed || is_cycle) {
            // Their receipt contracts allow the payer the network fee only.
            return Err(refused("a tip on a routed or inventory send"));
        }
        if is_routed {
            return authority
                .reserve_atomic(
                    self.wallet,
                    &self.strategy,
                    transaction,
                    super::atomic::Reservation {
                        signature,
                        identity,
                        fee_lamports: fee,
                        balance_lamports: balance,
                    },
                )
                .map_err(refused);
        }
        if is_cycle {
            if self.evidence.is_none() {
                return Err(refused(
                    "inventory admission requires cached blockhash provenance",
                ));
            }
            let height = self
                .cached_snapshot()?
                .expiry(*transaction.message.recent_blockhash())?;
            let now_ms = super::super::roundtrip::now_ms().map_err(refused)?;
            let admission = authority
                .inventory_admission(
                    self.wallet,
                    &self.strategy,
                    transaction,
                    identity.digest,
                    height,
                    now_ms,
                )
                .map_err(refused)?;
            authority
                .reserve_cycle(&self.strategy, signature, identity, admission, fee, balance)
                .map_err(refused)?;
            authority.staged_inventory.remove(&self.wallet);
            return Ok(());
        }
        authority
            .reserve_tipped(
                &self.strategy,
                &self.wallet,
                signature,
                identity,
                fee,
                tip,
                balance,
            )
            .map_err(refused)
    }

    pub async fn reconcile_pending(&self) -> Result<(), ChainError> {
        let pending = self
            .authority
            .lock()
            .expect("risk authority poisoned")
            .next_pending();
        for signature in pending.into_iter().take(RECEIPTS_PER_SEND) {
            if let Some(receipt) = bounded(self.reader.finalized_transaction(&signature)).await? {
                let mut authority = self.authority.lock().expect("risk authority poisoned");
                let Some(record) = authority.state.records.get(&signature.to_string()) else {
                    // Another refresher already settled and retired this signature.
                    continue;
                };
                let expected = &record.wallet;
                if receipt.signature != signature
                    || receipt
                        .account_keys
                        .first()
                        .map(ToString::to_string)
                        .as_ref()
                        != Some(expected)
                {
                    return Err(refused("receipt identity mismatch"));
                }
                let wallet = expected
                    .parse()
                    .map_err(|_| refused("invalid reserved wallet"))?;
                let settlement =
                    mtx_kit::chain::accounting::settlement(&receipt, wallet).map_err(refused)?;
                let failure = receipt_failure(receipt.error.as_ref(), &receipt.logs);
                authority
                    .settle_with_error(
                        signature,
                        settlement,
                        receipt.error.map(|e| e.to_string()),
                        failure,
                    )
                    .map_err(refused)?;
            }
        }
        Ok(())
    }
}

/// A receipt's custom program error, read with its logs: none for success or
/// for a failure that isn't one instruction's custom error.
fn receipt_failure(
    error: Option<&solana_transaction::TransactionError>,
    logs: &[String],
) -> Option<mtx_core::failure::Failure> {
    use solana_transaction::{InstructionError, TransactionError};
    match error? {
        TransactionError::InstructionError(index, InstructionError::Custom(code)) => {
            Some(mtx_core::failure::read(*index, *code, logs))
        }
        _ => None,
    }
}

fn validate_transaction(
    transaction: &VersionedTransaction,
    wallet: Pubkey,
) -> Result<(Signature, [u8; 32]), ChainError> {
    // Check vector bounds before serialization, including hostile callers.
    if transaction.signatures.len() > SIGNATURES_MAX
        || transaction.message.static_account_keys().len() > ACCOUNT_KEYS_MAX
        || transaction.message.instructions().len() > INSTRUCTIONS_MAX
        || transaction
            .message
            .instructions()
            .iter()
            .any(|instruction| {
                instruction.data.len() > TRANSACTION_BYTES_MAX
                    || instruction.accounts.len() > ACCOUNT_KEYS_MAX
            })
    {
        return Err(refused("transaction exceeds validation bounds"));
    }
    let oversized_lookups = transaction
        .message
        .address_table_lookups()
        .is_some_and(|lookups| {
            lookups.len() > LOOKUPS_MAX
                || lookups.iter().any(|lookup| {
                    lookup.writable_indexes.len() > ACCOUNT_KEYS_MAX
                        || lookup.readonly_indexes.len() > ACCOUNT_KEYS_MAX
                })
        });
    if oversized_lookups {
        return Err(refused("transaction lookup bounds exceeded"));
    }
    transaction
        .sanitize()
        .map_err(|_| refused("invalid transaction"))?;
    let bytes =
        wincode::serialize(transaction).map_err(|_| refused("transaction encoding failed"))?;
    let size_max = match transaction.message {
        solana_transaction::VersionedMessage::V1(_) => TRANSACTION_BYTES_MAX,
        _ => mtx_kit::chain::MAX_LEGACY_TRANSACTION_SIZE,
    };
    if bytes.len() > size_max {
        return Err(refused("transaction exceeds packet size"));
    }
    transaction
        .verify_and_hash_message()
        .map_err(|_| refused("invalid transaction signature"))?;
    if transaction.message.static_account_keys().first() != Some(&wallet) {
        return Err(refused("fee payer differs from strategy authority"));
    }
    let signature = *transaction
        .signatures
        .first()
        .ok_or_else(|| refused("unsigned transaction"))?;
    Ok((signature, Sha256::digest(&bytes).into()))
}

/// Hand an admitted `transaction` to `transport` and record what it
/// answered in the risk book: accepted only with the signature admitted.
/// A delivery observation never moves a reservation's resolution: a
/// settled or expired one ignores it.
async fn deliver(
    transport: Arc<dyn ChainClient>,
    authority: Arc<Mutex<Authority>>,
    transaction: &VersionedTransaction,
    context: Option<mtx_kit::chain::tx::SubmissionContext>,
    expected: Signature,
) -> Result<Signature, ChainError> {
    let result = bounded(transport.send_with_context(transaction, context)).await;
    let is_accepted = matches!(&result, Ok(signature) if *signature == expected);
    let mut authority = authority.lock().expect("risk authority poisoned");
    if !is_accepted {
        authority.monitoring.transport_errors =
            authority.monitoring.transport_errors.saturating_add(1);
    }
    authority
        .delivery_observed(expected.to_string(), is_accepted)
        .map_err(refused)?;
    drop(authority);
    let signature = result?;
    if signature != expected {
        return Err(refused(
            "transport signature mismatch; reservation retained",
        ));
    }
    Ok(signature)
}

pub(super) fn refused(reason: impl std::fmt::Display) -> ChainError {
    ChainError::Rpc(format!("risk admission: {reason}"))
}
pub(super) async fn bounded<T>(
    future: impl std::future::Future<Output = Result<T, ChainError>>,
) -> Result<T, ChainError> {
    tokio::time::timeout(REQUEST_TIMEOUT, future)
        .await
        .map_err(|_| refused("request timeout; reservation retained"))?
}

#[async_trait]
impl ChainClient for GuardedChain {
    async fn finalized_blockhash_valid(&self, blockhash: &Hash) -> Result<bool, ChainError> {
        self.reader.finalized_blockhash_valid(blockhash).await
    }
    async fn send(&self, transaction: &VersionedTransaction) -> Result<Signature, ChainError> {
        self.send_with_context(transaction, None).await
    }
    async fn send_with_context(
        &self,
        transaction: &VersionedTransaction,
        context: Option<mtx_kit::chain::tx::SubmissionContext>,
    ) -> Result<Signature, ChainError> {
        if context.is_some_and(|value| value.is_expired()) {
            return Err(ChainError::NotSubmitted(
                "quote expired before risk admission".into(),
            ));
        }
        let started = std::time::Instant::now();
        let admitted = self
            .admit(
                transaction,
                context.and_then(|value| value.fee_lamports_max),
            )
            .await;
        // Timed refused too: a send the budget refuses spends this much of
        // the hot path before it learns so.
        let admission_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let expected = admitted.map_err(|error| {
            tracing::info!(admission_us, "risk admission refusal timing");
            ChainError::NotSubmitted(error.to_string())
        })?;
        tracing::info!(signature = %expected,
            admission_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
            "risk admission timing");
        let context = context.map(|mut context| {
            context.timing.admission_us =
                Some(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
            context
        });
        let wants_dispatch = context.is_some_and(|context| context.returns_at_dispatch);
        let slot = self
            .dispatch
            .as_ref()
            .filter(|_| wants_dispatch)
            .and_then(|dispatch| {
                Some((
                    dispatch.runtime.clone(),
                    dispatch.slots.clone().try_acquire_owned().ok()?,
                ))
            });
        let Some((runtime, slot)) = slot else {
            if wants_dispatch {
                tracing::info!(counter.mtx_risk_dispatch_inline = 1_u64, signature = %expected,
                    "a send waits for its transport's answer: no dispatch slot");
            }
            return deliver(
                self.transport.clone(),
                self.authority.clone(),
                transaction,
                context,
                expected,
            )
            .await;
        };
        // Admitted, its fee reserved and journaled: the transport takes it
        // on another thread, and its answers reach the risk book from
        // there, as they would here. The caller is free at once.
        let (transport, authority, transaction) = (
            self.transport.clone(),
            self.authority.clone(),
            transaction.clone(),
        );
        runtime.spawn(async move {
            let _slot = slot;
            if let Err(error) = deliver(transport, authority, &transaction, context, expected).await {
                tracing::info!(signature = %expected, %error, "a dispatched send's delivery failed");
            }
        });
        Ok(expected)
    }
    async fn send_and_confirm(
        &self,
        transaction: &VersionedTransaction,
    ) -> Result<Signature, ChainError> {
        let expected = self
            .admit(transaction, None)
            .await
            .map_err(|error| ChainError::NotSubmitted(error.to_string()))?;
        let result = tokio::time::timeout(
            CONFIRM_TIMEOUT,
            self.transport.send_and_confirm(transaction),
        )
        .await
        .map_err(|_| refused("confirmation timeout; reservation retained"))
        .and_then(|result| result);
        self.observe_transport(&result, expected);
        self.authority
            .lock()
            .expect("risk authority poisoned")
            .delivery_observed(
                expected.to_string(),
                matches!(&result, Ok(s) if *s == expected),
            )
            .map_err(refused)?;
        let signature = result?;
        if signature != expected {
            return Err(refused(
                "transport signature mismatch; reservation retained",
            ));
        }
        Ok(signature)
    }
    async fn get_account(&self, key: &Pubkey) -> Result<Option<Account>, ChainError> {
        self.reader.get_account(key).await
    }
    async fn account_snapshot(
        &self,
        keys: &[Pubkey],
    ) -> Result<mtx_kit::chain::client::AccountSnapshot, ChainError> {
        self.reader.account_snapshot(keys).await
    }

    async fn get_multiple_accounts(
        &self,
        keys: &[Pubkey],
    ) -> Result<Vec<Option<Account>>, ChainError> {
        self.reader.get_multiple_accounts(keys).await
    }
    async fn get_program_accounts(
        &self,
        program: &Pubkey,
        filters: Vec<solana_rpc_client_api::filter::RpcFilterType>,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        self.reader.get_program_accounts(program, filters).await
    }
    async fn get_token_accounts_by_owner(
        &self,
        owner: &Pubkey,
        mint: &Pubkey,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        self.reader.get_token_accounts_by_owner(owner, mint).await
    }
    async fn get_balance(&self, key: &Pubkey) -> Result<u64, ChainError> {
        self.reader.get_balance(key).await
    }
    async fn get_slot(&self) -> Result<u64, ChainError> {
        self.reader.get_slot().await
    }
    async fn get_latest_blockhash(&self) -> Result<Hash, ChainError> {
        if self.evidence.is_some() {
            return Ok(self.cached_snapshot()?.blockhash);
        }
        self.reader.get_latest_blockhash().await
    }
    async fn blockhash_for(
        &self,
        lifetime: mtx_core::blockhash::BlockhashLifetime,
    ) -> Result<mtx_kit::chain::ChosenBlockhash, ChainError> {
        if lifetime.is_latest() {
            let hash = self.get_latest_blockhash().await?;
            let last_valid_block_height = self
                .evidence
                .as_ref()
                .and_then(|_| self.cached_snapshot().ok())
                .and_then(|snapshot| snapshot.last_valid(hash));
            return Ok(mtx_kit::chain::ChosenBlockhash {
                hash,
                last_valid_block_height,
            });
        }
        let blockhashes = self
            .blockhashes
            .as_ref()
            .ok_or_else(|| refused("a blockhash lifetime needs the runtime's blockhash ring"))?;
        let chosen = blockhashes.choose(lifetime).ok_or_else(|| {
            // Signing on the newest instead would let a time-sensitive send
            // land late: refuse, and say why.
            refused("no rooted blockhash gives this lifetime yet")
        })?;
        if chosen.younger_than_asked {
            tracing::info!(
                height = chosen.height,
                last_valid = chosen.last_valid_block_height,
                "the blockhash for a lifetime isn't held; a younger one is used, lasting longer"
            );
        }
        Ok(mtx_kit::chain::ChosenBlockhash {
            hash: chosen.hash,
            last_valid_block_height: Some(chosen.last_valid_block_height),
        })
    }
    async fn simulate(
        &self,
        transaction: &VersionedTransaction,
        watch: &[Pubkey],
    ) -> Result<SimulationOutcome, ChainError> {
        self.reader.simulate(transaction, watch).await
    }
    async fn get_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        self.reader.get_transaction(signature).await
    }
    async fn transaction_fee(&self, transaction: &VersionedTransaction) -> Result<u64, ChainError> {
        if self.evidence.is_some() {
            let snapshot = self.cached_snapshot()?;
            let paid = self
                .authority
                .lock()
                .expect("risk authority poisoned")
                .state
                .wallets
                .get(&self.wallet.to_string())
                .expect("configured risk wallet")
                .budget()
                .committed;
            let ring = self
                .ring_blockhash(transaction.message.recent_blockhash())
                .is_some();
            return snapshot
                .admission(transaction, paid, ring)
                .map(|(fee, _)| fee);
        }
        self.reader.transaction_fee(transaction).await
    }
    async fn finalized_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        self.reader.finalized_transaction(signature).await
    }
    async fn signatures_for_address(
        &self,
        address: &Pubkey,
        slot: u64,
    ) -> Result<Vec<(Signature, u64)>, ChainError> {
        self.reader.signatures_for_address(address, slot).await
    }
}
fn check_quote_fee(fee: u64, maximum: Option<u64>) -> Result<(), ChainError> {
    if maximum.is_some_and(|maximum| fee > maximum) {
        return Err(refused("signed transaction fee exceeds economic quote"));
    }
    Ok(())
}

#[cfg(test)]
mod quote_fee_tests {
    use super::*;
    #[test]
    fn fee_bound_is_inclusive() {
        assert!(check_quote_fee(5000, Some(5000)).is_ok());
        assert!(check_quote_fee(5001, Some(5000)).is_err());
        assert!(check_quote_fee(5001, None).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_instruction_s_custom_error_is_decoded() {
        use solana_transaction::{InstructionError, TransactionError};
        let logs = vec![format!(
            "Program {} invoke [1]",
            mtx_core::failure::RAYDIUM_CLMM
        )];
        let custom = TransactionError::InstructionError(0, InstructionError::Custom(6018));
        let failure = receipt_failure(Some(&custom), &logs).unwrap();
        assert_eq!((failure.instruction, failure.code), (0, 6018));
        assert_eq!(
            failure.program.as_deref(),
            Some(mtx_core::failure::RAYDIUM_CLMM)
        );
        assert!(
            receipt_failure(None, &logs).is_none(),
            "success has no failure"
        );
        let other = TransactionError::InstructionError(0, InstructionError::InvalidArgument);
        assert!(receipt_failure(Some(&other), &logs).is_none());
        assert!(receipt_failure(Some(&TransactionError::AccountNotFound), &logs).is_none());
    }
}
