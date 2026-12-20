use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use super::*;
static NEXT: AtomicU64 = AtomicU64::new(0);
fn signature() -> Signature {
    let mut bytes = [0_u8; 64];
    bytes[..8].copy_from_slice(&NEXT.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    Signature::from(bytes)
}
pub(super) fn config() -> Config {
    let directory = std::env::temp_dir().join(format!(
        "mtx-risk-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&directory).unwrap();
    Config {
        wallet_pending_max: Default::default(),
        state: directory.join("ledger.json"),
        portfolio_fee_lamports: 10,
        transaction_fee_lamports_max: 10,
        pending_max: 4,
        exit_reserve: None,
        wallets: [(Pubkey::default().to_string(), 10)].into(),
        strategies: [("first".into(), 10), ("second".into(), 10)].into(),
    }
}
#[test]
fn reservations_survive_restart_and_duplicate_receipts_are_idempotent() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let sent_signature = signature();
    authority
        .lock()
        .unwrap()
        .reserve("first", &Pubkey::default(), sent_signature, [1; 32], 7, 100)
        .unwrap();
    assert!(
        Authority::open(config.clone()).is_err(),
        "a second process cannot own the ledger"
    );
    drop(authority);
    let authority = Authority::open(config).unwrap();
    let mut ledger = authority.lock().unwrap();
    assert!(
        ledger
            .reserve("second", &Pubkey::default(), signature(), [2; 32], 4, 100)
            .is_err()
    );
    ledger.reconcile(sent_signature, 2).unwrap();
    ledger.reconcile(sent_signature, 2).unwrap();
    assert!(ledger.reconcile(sent_signature, 3).is_err());
    assert_eq!(ledger.state.portfolio.budget().committed, 2);
    ledger
        .reserve("second", &Pubkey::default(), signature(), [2; 32], 8, 100)
        .unwrap();
}
#[test]
fn rejected_scope_does_not_consume_portfolio_budget() {
    let authority = Authority::open(config()).unwrap();
    let mut ledger = authority.lock().unwrap();
    assert!(
        ledger
            .reserve("unknown", &Pubkey::default(), signature(), [0; 32], 10, 100)
            .is_err()
    );
    ledger
        .reserve("first", &Pubkey::default(), signature(), [1; 32], 10, 100)
        .unwrap();
}
#[test]
fn concurrent_strategies_cannot_spend_the_same_budget() {
    let authority = Authority::open(config()).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let jobs: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|strategy| {
            let authority = authority.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                authority
                    .lock()
                    .unwrap()
                    .reserve(strategy, &Pubkey::default(), signature(), [0; 32], 10, 100)
                    .is_ok()
            })
        })
        .collect();
    let admitted = jobs
        .into_iter()
        .map(|job| u32::from(job.join().unwrap()))
        .sum::<u32>();
    assert_eq!(admitted, 1);
}
#[test]
fn config_changes_corruption_and_sticky_faults_fail_closed() {
    let mut config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let sent_signature = signature();
    {
        let mut ledger = authority.lock().unwrap();
        ledger
            .reserve("first", &Pubkey::default(), sent_signature, [0; 32], 1, 100)
            .unwrap();
        ledger.reconcile(sent_signature, 2).unwrap();
        ledger.hold(false).unwrap();
        assert!(
            ledger
                .reserve("first", &Pubkey::default(), signature(), [1; 32], 1, 100)
                .is_err()
        );
    }
    drop(authority);
    assert!(
        Authority::open(config.clone())
            .unwrap()
            .lock()
            .unwrap()
            .state
            .portfolio
            .is_held()
    );
    config.portfolio_fee_lamports += 1;
    assert!(Authority::open(config.clone()).is_err());
    std::fs::write(&config.state, b"{broken").unwrap();
    assert!(Authority::open(config).is_err());
}

use async_trait::async_trait;
use mtx_kit::chain::{
    ChainClient, ChainError, SimulationOutcome, TransactionSummary, mock::MockChainClient,
};
use solana_account::Account;
use solana_keypair::Keypair;
use solana_signer::Signer;
use solana_transaction::{Hash, Transaction, versioned::VersionedTransaction};

struct Wire {
    mock: MockChainClient,
    path: PathBuf,
    calls: AtomicU64,
    reads: AtomicU64,
    fail: bool,
    fee: u64,
    balance: u64,
    hang: bool,
    blockhash_valid: AtomicU64,
    confirm_delay: std::time::Duration,
}

#[async_trait]
impl ChainClient for Wire {
    async fn finalized_blockhash_valid(&self, _: &Hash) -> Result<bool, ChainError> {
        match self.blockhash_valid.load(Ordering::Relaxed) {
            0 => Ok(false),
            1 => Ok(true),
            2 => Err(ChainError::Rpc("expiry reader unavailable".into())),
            _ => unreachable!("test validity states are bounded"),
        }
    }
    async fn send_and_confirm(
        &self,
        transaction: &VersionedTransaction,
    ) -> Result<Signature, ChainError> {
        tokio::time::sleep(self.confirm_delay).await;
        self.send(transaction).await
    }
    async fn send(&self, transaction: &VersionedTransaction) -> Result<Signature, ChainError> {
        let bytes = std::fs::read(&self.path).unwrap();
        let mut persisted: State = serde_json::from_slice(&bytes).unwrap();
        for event in wal::read(&self.path.with_extension("wal"), persisted.sequence).unwrap() {
            persisted
                .apply(serde_json::from_slice(&event).unwrap())
                .unwrap();
        }
        persisted.validate(&persisted.config).unwrap();
        assert!(
            persisted
                .records
                .contains_key(&transaction.signatures[0].to_string()),
            "disk admission precedes transport"
        );
        self.calls.fetch_add(1, Ordering::Relaxed);
        if self.hang {
            std::future::pending::<()>().await;
        }
        if self.fail {
            return Err(ChainError::Rpc("connection lost after send".into()));
        }
        Ok(transaction.signatures[0])
    }
    async fn transaction_fee(&self, _: &VersionedTransaction) -> Result<u64, ChainError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(self.fee)
    }
    async fn finalized_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.mock.get_transaction(signature).await
    }
    async fn get_account(&self, key: &Pubkey) -> Result<Option<Account>, ChainError> {
        self.mock.get_account(key).await
    }
    async fn get_multiple_accounts(
        &self,
        keys: &[Pubkey],
    ) -> Result<Vec<Option<Account>>, ChainError> {
        self.mock.get_multiple_accounts(keys).await
    }
    async fn get_program_accounts(
        &self,
        program: &Pubkey,
        filters: Vec<solana_rpc_client_api::filter::RpcFilterType>,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        self.mock.get_program_accounts(program, filters).await
    }
    async fn get_token_accounts_by_owner(
        &self,
        owner: &Pubkey,
        mint: &Pubkey,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        self.mock.get_token_accounts_by_owner(owner, mint).await
    }
    async fn get_balance(&self, key: &Pubkey) -> Result<u64, ChainError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let _ = key;
        Ok(self.balance)
    }
    async fn get_slot(&self) -> Result<u64, ChainError> {
        self.mock.get_slot().await
    }
    async fn get_latest_blockhash(&self) -> Result<Hash, ChainError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.mock.get_latest_blockhash().await
    }
    async fn latest_blockhash_context(&self) -> Result<(Hash, Option<u64>), ChainError> {
        self.get_latest_blockhash()
            .await
            .map(|hash| (hash, Some(100)))
    }
    async fn simulate(
        &self,
        transaction: &VersionedTransaction,
        watch: &[Pubkey],
    ) -> Result<SimulationOutcome, ChainError> {
        self.mock.simulate(transaction, watch).await
    }
    async fn get_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.mock.get_transaction(signature).await
    }
}

fn setup_wire(fail: bool) -> (Arc<Wire>, GuardedChain, Keypair, Config) {
    let key = Keypair::new();
    let mut config = config();
    config.wallets = [(key.pubkey().to_string(), 10)].into();
    let authority = Authority::open(config.clone()).unwrap();
    let wire = Arc::new(Wire {
        mock: MockChainClient::new(),
        path: config.state.clone(),
        calls: AtomicU64::new(0),
        reads: AtomicU64::new(0),
        fail,
        fee: 7,
        balance: 100,
        hang: false,
        blockhash_valid: AtomicU64::new(1),
        confirm_delay: std::time::Duration::ZERO,
    });
    let guard = GuardedChain::new(
        wire.clone(),
        wire.clone(),
        authority,
        "first".into(),
        key.pubkey(),
    );
    (wire, guard, key, config)
}
fn transaction(key: &Keypair) -> VersionedTransaction {
    Transaction::new_signed_with_payer(&[], Some(&key.pubkey()), &[key], Hash::new_unique()).into()
}
#[tokio::test]
async fn both_send_methods_reserve_before_transport_and_unknown_outcomes_survive() {
    for confirm in [false, true] {
        let (wire, guard, key, config) = setup_wire(true);
        let transaction = transaction(&key);
        let result = if confirm {
            guard.send_and_confirm(&transaction).await
        } else {
            guard.send(&transaction).await
        };
        assert!(matches!(result, Err(ChainError::Rpc(_))));
        assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
        assert!(guard.send(&transaction).await.is_err());
        drop(guard);
        let authority = Authority::open(config).unwrap();
        assert_eq!(
            authority.lock().unwrap().pending(),
            [transaction.signatures[0]]
        );
        let guard = GuardedChain::new(
            wire.clone(),
            wire.clone(),
            authority,
            "second".into(),
            key.pubkey(),
        );
        assert!(guard.send(&super::tests::transaction(&key)).await.is_err());
        assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    }
}
#[tokio::test]
async fn held_admission_is_a_proven_pre_send_refusal() {
    for confirm in [false, true] {
        let (wire, guard, key, _) = setup_wire(false);
        {
            let mut authority = guard.authority.lock().unwrap();
            assert!(
                authority
                    .check_setup_admission("first", key.pubkey())
                    .is_ok()
            );
            authority.hold(true).unwrap();
            assert!(
                authority
                    .check_setup_admission("first", key.pubkey())
                    .is_err()
            );
        }
        let transaction = transaction(&key);
        let result = if confirm {
            guard.send_and_confirm(&transaction).await
        } else {
            guard.send(&transaction).await
        };
        assert!(matches!(result, Err(ChainError::NotSubmitted(_))));
        assert_eq!(wire.calls.load(Ordering::Relaxed), 0);
        assert!(guard.authority.lock().unwrap().pending().is_empty());
        guard.authority.lock().unwrap().hold(false).unwrap();
        assert!(guard.send(&transaction).await.is_ok());
        assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test]
async fn malformed_modified_and_foreign_transactions_never_reach_transport() {
    let (wire, guard, key, _) = setup_wire(false);
    let mut changed = transaction(&key);
    changed.message.set_recent_blockhash(Hash::new_unique());
    assert!(guard.send(&changed).await.is_err());
    assert!(guard.send(&transaction(&Keypair::new())).await.is_err());
    changed.signatures.clear();
    assert!(guard.send(&changed).await.is_err());
    assert_eq!(wire.calls.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn storage_failure_never_reaches_transport_and_latches() {
    let (wire, guard, key, config) = setup_wire(false);
    std::fs::rename(
        config.state.with_extension("wal"),
        config.state.with_extension("backup"),
    )
    .unwrap();
    std::fs::create_dir(config.state.with_extension("wal")).unwrap();
    assert!(guard.send(&transaction(&key)).await.is_err());
    std::fs::remove_dir(config.state.with_extension("wal")).unwrap();
    std::fs::rename(
        config.state.with_extension("backup"),
        config.state.with_extension("wal"),
    )
    .unwrap();
    assert!(guard.send(&transaction(&key)).await.is_err());
    assert_eq!(wire.calls.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn failed_finalized_transactions_still_charge_fees() {
    let (wire, guard, key, _) = setup_wire(false);
    let sent = transaction(&key);
    guard.send(&sent).await.unwrap();
    wire.mock.set_receipt(TransactionSummary {
        signature: sent.signatures[0],
        slot: 1,
        block_time: None,
        fee_lamports: 7,
        error: Some(solana_transaction::TransactionError::AccountNotFound),
        logs: vec![],
        account_keys: vec![key.pubkey()],
        pre_balances: vec![100],
        post_balances: vec![93],
        token_balance_changes: vec![],
        inner_instructions: vec![],
    });
    guard.reconcile_pending().await.unwrap();
    guard.reconcile_pending().await.unwrap();
    let page = guard.authority.lock().unwrap().executions(0, 64).unwrap();
    assert_eq!(
        page.records[0].phase,
        mtx_core::execution::Phase::FinalizedFailed
    );
    assert!(
        page.records[0]
            .error
            .as_deref()
            .unwrap()
            .contains("account")
    );
    assert_eq!(page.records[0].fee_lamports, Some(7));
    assert!(guard.send(&transaction(&key)).await.is_err());
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
}

#[test]
fn snapshot_reservation_tampering_is_rejected() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    authority
        .lock()
        .unwrap()
        .reserve("first", &Pubkey::default(), signature(), [0; 32], 7, 100)
        .unwrap();
    drop(authority);
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config.state).unwrap()).unwrap();
    json["portfolio"]["budget"]["committed"] = serde_json::json!(1);
    std::fs::write(&config.state, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(Authority::open(config).is_err());
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config { cases: 128,
        rng_seed: proptest::test_runner::RngSeed::Fixed(20261130), ..Default::default() })]
    #[test]
    fn reservations_conserve_budget(operations in proptest::collection::vec((proptest::bool::ANY, 0_u64..=100), 0..128)) {
        let mut ledger = RiskEnforcer::new(Budget { limit: 100, committed: 0 }, 128).unwrap();
        let mut pending = std::collections::VecDeque::new();
        let mut spent = 0_u64;
        for (admit, amount) in operations {
            if admit {
                let reserved = pending.iter().map(|(_, value)| *value).sum::<u64>();
                let result = ledger.reserve(&LimitsOnly, &(), amount);
                proptest::prop_assert_eq!(result.is_ok(), spent + reserved + amount <= 100);
                if let Ok(id) = result { pending.push_back((id, amount)); }
            } else if let Some((id, reserved)) = pending.pop_front() {
                let paid = amount.min(reserved);
                ledger.reconcile(id, paid).unwrap();
                spent += paid;
                proptest::prop_assert!(ledger.reconcile(id, paid).is_err());
            }
            proptest::prop_assert_eq!(ledger.budget().committed, spent);
            proptest::prop_assert_eq!(ledger.pending_count(), pending.len());
            proptest::prop_assert!(ledger.validate().is_ok());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn timeout_retains_the_reservation_without_sleeping() {
    let (wire, guard, key, config) = setup_wire(false);
    drop(guard);
    let mut wire = Arc::try_unwrap(wire)
        .ok()
        .expect("only test owns transport");
    wire.hang = true;
    let wire = Arc::new(wire);
    let authority = Authority::open(config).unwrap();
    let guard = GuardedChain::new(
        wire.clone(),
        wire.clone(),
        authority.clone(),
        "first".into(),
        key.pubkey(),
    );
    let sent = transaction(&key);
    assert!(
        guard
            .send(&sent)
            .await
            .unwrap_err()
            .to_string()
            .contains("timeout")
    );
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    assert_eq!(authority.lock().unwrap().pending(), [sent.signatures[0]]);
}
#[test]
fn native_balance_accounts_for_unsettled_transactions() {
    let authority = Authority::open(config()).unwrap();
    let mut ledger = authority.lock().unwrap();
    ledger
        .reserve("first", &Pubkey::default(), signature(), [0; 32], 7, 7)
        .unwrap();
    assert!(
        ledger
            .reserve("second", &Pubkey::default(), signature(), [1; 32], 1, 7)
            .is_err()
    );
    assert_eq!(ledger.status().unwrap().portfolio.reserved_lamports, 7);
}
#[test]
fn unresolved_receipt_does_not_starve_other_receipts() {
    let authority = Authority::open(config()).unwrap();
    let mut ledger = authority.lock().unwrap();
    let first = signature();
    let second = signature();
    ledger
        .reserve("first", &Pubkey::default(), first, [0; 32], 1, 100)
        .unwrap();
    ledger
        .reserve("second", &Pubkey::default(), second, [1; 32], 1, 100)
        .unwrap();
    let one = ledger.next_pending().unwrap();
    let two = ledger.next_pending().unwrap();
    assert_ne!(one, two);
    assert_eq!(ledger.next_pending().unwrap(), one);
}

#[test]
fn a_hold_is_durable_and_an_accounting_fault_cannot_be_resumed() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    authority.lock().unwrap().hold(true).unwrap();
    drop(authority);
    let authority = Authority::open(config).unwrap();
    let mut ledger = authority.lock().unwrap();
    assert!(ledger.status().unwrap().portfolio.held);
    ledger.hold(false).unwrap();
    assert!(!ledger.status().unwrap().portfolio.held);
    let id = signature();
    ledger
        .reserve("first", &Pubkey::default(), id, [0; 32], 1, 100)
        .unwrap();
    ledger.reconcile(id, 2).unwrap();
    ledger.hold(false).unwrap();
    assert!(ledger.status().unwrap().portfolio.held);
}

#[test]
fn an_oversized_snapshot_is_refused_before_deserialization() {
    let config = config();
    let file = std::fs::File::create(&config.state).unwrap();
    file.set_len(super::store::SNAPSHOT_BYTES_MAX + 1).unwrap();
    assert!(
        Authority::open(config)
            .err()
            .expect("oversized refused")
            .contains("too large")
    );
}

#[tokio::test]
async fn receipt_with_wrong_payer_does_not_release_budget() {
    let (wire, guard, key, _) = setup_wire(false);
    let sent = transaction(&key);
    guard.send(&sent).await.unwrap();
    wire.mock.set_receipt(TransactionSummary {
        signature: sent.signatures[0],
        slot: 1,
        block_time: None,
        fee_lamports: 1,
        error: None,
        logs: vec![],
        account_keys: vec![Pubkey::default()],
        pre_balances: vec![10],
        post_balances: vec![9],
        token_balance_changes: vec![],
        inner_instructions: vec![],
    });
    assert!(guard.reconcile_pending().await.is_err());
    assert!(guard.send(&transaction(&key)).await.is_err());
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
}

#[test]
fn deleting_a_snapshot_cannot_silently_reset_accounting() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    drop(authority);
    std::fs::remove_file(&config.state).unwrap();
    assert!(
        Authority::open(config)
            .err()
            .expect("missing snapshot refused")
            .contains("refusing to reset")
    );
}

/// Run with --release --ignored --nocapture on the deployment filesystem.
/// This isolates durable admission; it excludes RPC, signing and transport.
#[test]
#[ignore = "explicit admission latency measurement on the target filesystem"]
fn durable_admission_latency_distribution() {
    // Cover small and populated journals without exceeding the 4096-record cap.
    const RECORDS: u64 = 1024;
    const WINDOW: usize = 128;
    let mut config = config();
    config.portfolio_fee_lamports = RECORDS;
    config
        .wallets
        .values_mut()
        .for_each(|limit| *limit = RECORDS);
    config
        .strategies
        .values_mut()
        .for_each(|limit| *limit = RECORDS);
    config.pending_max = RECORDS as u32;
    let authority = Authority::open(config).unwrap();
    let mut timings_ns = Vec::with_capacity(RECORDS as usize);
    for _ in 0..RECORDS {
        let signature = signature();
        let started = std::time::Instant::now();
        authority
            .lock()
            .unwrap()
            .reserve("first", &Pubkey::default(), signature, [0; 32], 1, RECORDS)
            .unwrap();
        timings_ns.push(started.elapsed().as_nanos());
    }
    let profile = if cfg!(debug_assertions) {
        "debug, not a release baseline"
    } else {
        "release"
    };
    for (name, values) in [
        ("first 128", &timings_ns[..WINDOW]),
        ("last 128", &timings_ns[timings_ns.len() - WINDOW..]),
    ] {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        eprintln!(
            "durable admission ({profile}, {name}): p50={} ns p95={} ns p99={} ns max={} ns",
            sorted[WINDOW / 2],
            sorted[WINDOW * 95 / 100],
            sorted[WINDOW * 99 / 100],
            sorted[WINDOW - 1]
        );
    }
    assert_eq!(
        authority
            .lock()
            .unwrap()
            .status()
            .unwrap()
            .portfolio
            .reserved_lamports,
        RECORDS
    );
}

#[test]
fn damaged_or_missing_event_log_refuses_restart() {
    for damage in 0..4 {
        let config = config();
        let authority = Authority::open(config.clone()).unwrap();
        authority
            .lock()
            .unwrap()
            .reserve("first", &Pubkey::default(), signature(), [0; 32], 7, 100)
            .unwrap();
        drop(authority);
        let path = config.state.with_extension("wal");
        let mut bytes = std::fs::read(&path).unwrap();
        match damage {
            0 => {
                bytes.pop();
                std::fs::write(&path, bytes).unwrap();
            }
            1 => {
                bytes[12] ^= 1;
                std::fs::write(&path, bytes).unwrap();
            }
            2 => {
                bytes[4] ^= 1;
                std::fs::write(&path, bytes).unwrap();
            }
            3 => std::fs::remove_file(&path).unwrap(),
            _ => unreachable!("bounded corruption cases"),
        }
        assert!(Authority::open(config).is_err());
    }
}

#[test]
fn admission_does_not_rewrite_initial_snapshot() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let initial = std::fs::read(&config.state).unwrap();
    let signature = signature();
    {
        let mut ledger = authority.lock().unwrap();
        ledger
            .reserve("first", &Pubkey::default(), signature, [0; 32], 7, 100)
            .unwrap();
        ledger.reconcile(signature, 5).unwrap();
        ledger.hold(true).unwrap();
    }
    let status = authority.lock().unwrap().status().unwrap();
    assert_eq!(std::fs::read(&config.state).unwrap(), initial);
    assert_eq!(
        wal::read(&config.state.with_extension("wal"), 0)
            .unwrap()
            .len(),
        3
    );
    drop(authority);
    let reopened = Authority::open(config).unwrap();
    let mut reopened_status = reopened.lock().unwrap().status().unwrap();
    assert!(
        reopened_status.monitoring.as_ref().unwrap().started_ms
            >= status.monitoring.as_ref().unwrap().started_ms
    );
    // Economic state survives; observation counters start a new process epoch.
    reopened_status.monitoring.as_mut().unwrap().started_ms =
        status.monitoring.as_ref().unwrap().started_ms;
    assert_eq!(reopened_status, status);
}

#[tokio::test]
async fn shared_native_evidence_removes_balance_rpc_and_refuses_stale_cache() {
    use mtx_kit::chain::inventory::service::{Config as Polling, Service};
    let (wire, mut guard, key, _) = setup_wire(false);
    guard.evidence = Some(Arc::new(Mutex::new(None)));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    {
        let mut authority = guard.authority.lock().unwrap();
        // No configured wallets means this worker performs no RPC; test evidence
        // is injected explicitly, so any get_balance call is visible on Wire.
        authority.balances = Some(
            Service::start(
                "http://synthetic.invalid".into(),
                vec![],
                Polling::default(),
                Arc::new(|_, _| panic!("no wallets")),
            )
            .unwrap(),
        );
        authority.inventory_status.insert(
            key.pubkey().to_string(),
            mtx_core::risk::accounting::InventoryStatus {
                observed_ms: now,
                slot: 1,
                native_lamports: 100,
                native_lamports_exact: "100".into(),
                ..Default::default()
            },
        );
    }
    assert_eq!(guard.balance_evidence().await.unwrap().0, 100);
    assert_eq!(wire.reads.load(Ordering::Relaxed), 0);
    guard.refresh_evidence().await.unwrap();
    assert_eq!(
        wire.reads.load(Ordering::Relaxed),
        2,
        "only blockhash and fee quote use RPC"
    );
    guard
        .authority
        .lock()
        .unwrap()
        .inventory_status
        .get_mut(&key.pubkey().to_string())
        .unwrap()
        .observed_ms = now - 1_000;
    assert!(guard.balance_evidence().await.is_err());
    assert_eq!(
        wire.reads.load(Ordering::Relaxed),
        2,
        "stale cache never silently falls back to per-strategy RPC"
    );
    let exits = guard.host_exits();
    let mut waiting = std::pin::pin!(exits.admission_balance());
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(std::future::Future::poll(waiting.as_mut(), &mut context).is_pending());
    guard
        .authority
        .lock()
        .unwrap()
        .inventory_status
        .get_mut(&key.pubkey().to_string())
        .unwrap()
        .observed_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert_eq!(waiting.await.unwrap().0, 100);
    assert_eq!(
        wire.reads.load(Ordering::Relaxed),
        2,
        "host exits wait for shared evidence without another balance RPC"
    );
}

#[tokio::test]
async fn warmed_admission_and_blockhash_perform_no_network_reads() {
    let (wire, mut guard, key, _) = setup_wire(false);
    guard.evidence = Some(Arc::new(Mutex::new(None)));
    assert!(guard.get_latest_blockhash().await.is_err());
    guard.refresh_evidence().await.unwrap();
    let reads = wire.reads.load(Ordering::Relaxed);
    let blockhash = guard.get_latest_blockhash().await.unwrap();
    let transaction: VersionedTransaction =
        Transaction::new_signed_with_payer(&[], Some(&key.pubkey()), &[&key], blockhash).into();
    guard.send(&transaction).await.unwrap();
    assert_eq!(wire.reads.load(Ordering::Relaxed), reads);
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    *guard.evidence.as_ref().unwrap().lock().unwrap() = None;
    assert!(guard.send(&transaction).await.is_err());
    assert_eq!(wire.reads.load(Ordering::Relaxed), reads);
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_lifetime_signs_on_a_rooted_ring_blockhash_and_records_its_expiry() {
    let (_wire, mut guard, key, _) = setup_wire(false);
    guard.evidence = Some(Arc::new(Mutex::new(None)));
    guard.refresh_evidence().await.unwrap();
    let lifetime = mtx_core::blockhash::BlockhashLifetime::ExpiresWithin { blocks: 2 };
    // Without the runtime's ring, a lifetime is refused, never signed on
    // the newest blockhash instead.
    assert!(guard.blockhash_for(lifetime).await.is_err());
    let ring = Arc::new(super::super::blockhash::LatestBlockhash::default());
    let tip: u64 = 1_000;
    for height in 700..=tip {
        let mut bytes = [9; 32];
        bytes[..8].copy_from_slice(&height.to_le_bytes());
        ring.produced(height + 50, Hash::new_from_array(bytes), Some(height));
        if height <= tip - 32 {
            ring.rooted(height + 50);
        }
    }
    let guard = guard.with_blockhashes(ring);
    let chosen = guard.blockhash_for(lifetime).await.unwrap();
    assert_eq!(chosen.last_valid_block_height, Some(tip + 2));
    let transaction: VersionedTransaction =
        Transaction::new_signed_with_payer(&[], Some(&key.pubkey()), &[&key], chosen.hash).into();
    // Admitted though no quote named it: priced at the quoted base fee.
    let signature = guard.send(&transaction).await.unwrap();
    let recorded = guard
        .authority
        .lock()
        .unwrap()
        .unresolved_last_valid(&signature);
    assert_eq!(
        recorded,
        Some(tip + 2),
        "its expiry is recorded with the reservation"
    );
    // The newest blockhash's expiry is one block past what RPC reported.
    let latest = guard
        .blockhash_for(mtx_core::blockhash::BlockhashLifetime::Latest)
        .await
        .unwrap();
    let reported = guard.cached_snapshot().unwrap().last_valid_block_height;
    assert_eq!(
        latest.last_valid_block_height,
        reported.map(|height| height + 1)
    );
}

/// Includes signature verification, cached checks, reservation and durable sync.
/// Select a real disk explicitly with TMPDIR; /tmp may be memory-backed.
#[tokio::test]
#[ignore = "explicit warmed admission latency measurement on the target filesystem"]
async fn warmed_admission_latency_distribution() {
    // Cross a checkpoint so the maximum includes maintenance latency.
    const SAMPLES: u32 = 2048;
    let key = Keypair::new();
    let mut config = config();
    config.portfolio_fee_lamports = u64::from(SAMPLES + 1);
    config.transaction_fee_lamports_max = 1;
    config.pending_max = SAMPLES + 1;
    config.exit_reserve = Some(mtx_core::risk::ExitReserve {
        fee_lamports: 1,
        pending: 1,
    });
    config.wallets = [(key.pubkey().to_string(), u64::from(SAMPLES + 1))].into();
    config.strategies = [("first".into(), u64::from(SAMPLES + 1))].into();
    let authority = Authority::open(config.clone()).unwrap();
    let reader = Arc::new(Wire {
        mock: MockChainClient::new(),
        path: config.state.clone(),
        calls: AtomicU64::new(0),
        reads: AtomicU64::new(0),
        fail: false,
        fee: 1,
        balance: u64::from(SAMPLES + 1),
        hang: false,
        blockhash_valid: AtomicU64::new(1),
        confirm_delay: std::time::Duration::ZERO,
    });
    let mut guard = GuardedChain::new(
        reader.clone(),
        Arc::new(MockChainClient::new()),
        authority,
        "first".into(),
        key.pubkey(),
    );
    guard.evidence = Some(Arc::new(Mutex::new(None)));
    let mut timings = Vec::with_capacity(SAMPLES as usize);
    for _ in 0..SAMPLES {
        // Refresh and signing are deliberately outside the measured gate.
        guard.refresh_evidence().await.unwrap();
        let hash = guard.get_latest_blockhash().await.unwrap();
        let instruction =
            solana_system_interface::instruction::transfer(&key.pubkey(), &Pubkey::new_unique(), 1);
        let transaction: VersionedTransaction =
            Transaction::new_signed_with_payer(&[instruction], Some(&key.pubkey()), &[&key], hash)
                .into();
        let reads = reader.reads.load(Ordering::Relaxed);
        let start = std::time::Instant::now();
        guard.send(&transaction).await.unwrap();
        timings.push(start.elapsed().as_nanos());
        assert_eq!(reader.reads.load(Ordering::Relaxed), reads);
    }
    timings.sort_unstable();
    let count = timings.len();
    eprintln!(
        "warmed admission: path={} p50={} ns p95={} ns p99={} ns max={} ns",
        config.state.display(),
        timings[count / 2],
        timings[count * 95 / 100],
        timings[count * 99 / 100],
        timings[count - 1]
    );
    assert_eq!(
        guard.authority.lock().unwrap().status().unwrap().records,
        SAMPLES
    );
}

#[test]
fn cached_startup_reports_missing_scope_and_runtime_without_panicking() {
    let config = config();
    let authority = Authority::open(config).unwrap();
    let reader = Arc::new(MockChainClient::new());
    let missing_scope = GuardedChain::cached(
        reader.clone(),
        reader.clone(),
        authority.clone(),
        "unknown".into(),
        Pubkey::default(),
    )
    .err()
    .expect("unknown scope refused");
    assert!(missing_scope.contains("strategy has no risk budget"));
    let missing_runtime = GuardedChain::cached(
        reader.clone(),
        reader,
        authority,
        "first".into(),
        Pubkey::default(),
    )
    .err()
    .expect("missing runtime refused");
    assert!(missing_runtime.contains("requires an async runtime"));
}

#[tokio::test]
async fn monitoring_separates_refusal_transport_failure_and_durable_exposure() {
    let (_, guard, key, config) = setup_wire(true);
    let mut invalid = transaction(&key);
    invalid.signatures.clear();
    assert!(guard.send(&invalid).await.is_err());
    assert!(guard.send(&transaction(&key)).await.is_err());
    let status = guard.authority.lock().unwrap().status().unwrap();
    let monitoring = status.monitoring.unwrap();
    assert_eq!(monitoring.admission_calls, 2);
    assert_eq!(monitoring.admitted, 1);
    assert_eq!(monitoring.refused, 1);
    assert_eq!(monitoring.transport_errors, 1);
    assert_eq!(monitoring.pending, 1);
    assert_eq!(status.portfolio.reserved_lamports, 7);
    assert!(monitoring.last_refusal.is_some());
    drop(guard);
    let authority = Authority::open(config).unwrap();
    let reopened = authority.lock().unwrap().status().unwrap();
    assert_eq!(reopened.monitoring.unwrap().admission_calls, 0);
    assert_eq!(reopened.portfolio.reserved_lamports, 7);
}

#[test]
fn checkpoint_recovers_before_and_after_log_replacement() {
    for retained_prefix in [true, false] {
        let config = config();
        let authority = Authority::open(config.clone()).unwrap();
        let pending = signature();
        let settled = signature();
        {
            let mut ledger = authority.lock().unwrap();
            ledger
                .reserve("first", &Pubkey::default(), settled, [0; 32], 3, 100)
                .unwrap();
            ledger.reconcile(settled, 2).unwrap();
            ledger.checkpoint().unwrap();
            // Second checkpoint tests a WAL starting at a nonzero sequence.
            ledger
                .reserve("second", &Pubkey::default(), pending, [1; 32], 4, 100)
                .unwrap();
            ledger.hold(true).unwrap();
            let old_log = std::fs::read(config.state.with_extension("wal")).unwrap();
            ledger.checkpoint().unwrap();
            if retained_prefix {
                std::fs::write(config.state.with_extension("wal"), old_log).unwrap();
            }
        }
        drop(authority);
        let reopened = Authority::open(config.clone()).unwrap();
        let mut ledger = reopened.lock().unwrap();
        let status = ledger.status().unwrap();
        assert_eq!(status.portfolio.paid_lamports, 2);
        assert_eq!(status.portfolio.reserved_lamports, 4);
        assert!(status.portfolio.held);
        ledger.reconcile(pending, 3).unwrap();
        drop(ledger);
        drop(reopened);
        let reopened = Authority::open(config).unwrap();
        assert_eq!(
            reopened
                .lock()
                .unwrap()
                .status()
                .unwrap()
                .portfolio
                .paid_lamports,
            5
        );
    }
}

#[test]
fn retiring_settled_records_preserves_totals_and_unknowns() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let known = signature();
    let unknown = signature();
    let legacy = signature();
    {
        let mut ledger = authority.lock().unwrap();
        let identity = TransactionIdentity {
            legs: vec![],
            purpose: exits::Purpose::Orders,
            role: mtx_core::execution::Role::Trade,
            digest: [0; 32],
            blockhash: Some(Hash::new_unique()),
            last_valid_block_height: None,
        };
        ledger
            .reserve("first", &Pubkey::default(), known, identity.clone(), 3, 100)
            .unwrap();
        ledger
            .reserve("second", &Pubkey::default(), unknown, identity, 4, 100)
            .unwrap();
        ledger
            .reserve("first", &Pubkey::default(), legacy, [0; 32], 1, 100)
            .unwrap();
        ledger.reconcile(known, 2).unwrap();
        ledger.reconcile(legacy, 1).unwrap();
        assert!(ledger.state.apply_retirement(&unknown.to_string()).is_err());
        assert!(ledger.state.apply_retirement(&legacy.to_string()).is_err());
        ledger
            .persist(Event::Retire {
                signature: known.to_string(),
            })
            .unwrap();
        ledger.checkpoint().unwrap();
        ledger.state.validate(&config).unwrap();
        assert_eq!(ledger.state.records.len(), 2);
    }
    drop(authority);
    let reopened = Authority::open(config).unwrap();
    let status = reopened.lock().unwrap().status().unwrap();
    assert_eq!(status.portfolio.paid_lamports, 3);
    assert_eq!(status.portfolio.reserved_lamports, 4);
    assert_eq!(status.strategies["first"].paid_lamports, 3);
    assert_eq!(status.strategies["second"].reserved_lamports, 4);
}

#[test]
fn checkpoint_failure_latches_fault_and_missing_log_is_not_recreated() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let mut ledger = authority.lock().unwrap();
    ledger.hold(true).unwrap();
    std::fs::remove_file(config.state.with_extension("wal")).unwrap();
    assert!(ledger.checkpoint().is_err());
    assert!(ledger.status().unwrap().monitoring.unwrap().storage_fault);
    assert!(ledger.hold(false).is_err());
    assert!(!config.state.with_extension("wal").exists());
}

#[test]
fn repeated_checkpoints_keep_log_bounded_without_resetting_hold() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    {
        let mut ledger = authority.lock().unwrap();
        for _ in 0..3_100 {
            ledger.hold(true).unwrap();
        }
        // Its events and the zeros written ahead of them, never more.
        assert!(
            std::fs::metadata(config.state.with_extension("wal"))
                .unwrap()
                .len()
                <= wal::PREALLOCATE_BYTES
        );
        assert_eq!(ledger.state.sequence, 3_100);
    }
    drop(authority);
    let reopened = Authority::open(config).unwrap();
    let ledger = reopened.lock().unwrap();
    assert_eq!(ledger.state.sequence, 3_100);
    assert!(ledger.status().unwrap().portfolio.held);
}

#[tokio::test]
async fn retirement_requires_finality_and_definitive_expiry() {
    let (wire, guard, key, _) = setup_wire(false);
    let transaction = transaction(&key);
    let signature = transaction.signatures[0];
    guard.send(&transaction).await.unwrap();
    wire.blockhash_valid.store(0, Ordering::Relaxed);
    guard.retire_settled().await.unwrap();
    assert_eq!(guard.authority.lock().unwrap().state.records.len(), 1);
    guard
        .authority
        .lock()
        .unwrap()
        .reconcile(signature, 1)
        .unwrap();
    wire.blockhash_valid.store(1, Ordering::Relaxed);
    guard.retire_settled().await.unwrap();
    assert_eq!(guard.authority.lock().unwrap().state.records.len(), 1);
    wire.blockhash_valid.store(2, Ordering::Relaxed);
    assert!(guard.retire_settled().await.is_err());
    assert_eq!(guard.authority.lock().unwrap().state.records.len(), 1);
    wire.blockhash_valid.store(0, Ordering::Relaxed);
    guard.retire_settled().await.unwrap();
    let ledger = guard.authority.lock().unwrap();
    assert!(ledger.state.records.is_empty());
    assert_eq!(ledger.status().unwrap().portfolio.paid_lamports, 1);
    assert_eq!(
        ledger.status().unwrap().monitoring.unwrap().records_retired,
        Some(1)
    );
}

#[tokio::test(start_paused = true)]
async fn confirmation_can_outlive_rpc_timeout_but_remains_bounded() {
    for seconds in [12, 81] {
        let (mut wire, guard, key, _) = setup_wire(false);
        let authority = guard.authority.clone();
        drop(guard);
        Arc::get_mut(&mut wire)
            .expect("exclusive wire")
            .confirm_delay = std::time::Duration::from_secs(seconds);
        let guard = GuardedChain::new(wire.clone(), wire, authority, "first".into(), key.pubkey());
        let transaction = transaction(&key);
        let result = guard.send_and_confirm(&transaction).await;
        assert_eq!(result.is_ok(), seconds == 12);
        assert_eq!(
            guard
                .authority
                .lock()
                .unwrap()
                .status()
                .unwrap()
                .portfolio
                .reserved_lamports,
            7
        );
    }
}

#[test]
fn impossible_retirement_count_is_rejected_during_recovery() {
    let config = config();
    let mut state = State::new(config.clone()).unwrap();
    state.archived.records = u64::MAX;
    assert!(
        state
            .validate(&config)
            .unwrap_err()
            .contains("retired record count")
    );
}

fn exit_identity() -> TransactionIdentity {
    TransactionIdentity {
        legs: vec![],
        purpose: exits::Purpose::HostExit,
        role: mtx_core::execution::Role::Trade,
        digest: [9; 32],
        blockhash: None,
        last_valid_block_height: None,
    }
}
fn exit_config() -> Config {
    let mut config = config();
    config.transaction_fee_lamports_max = 3;
    config.exit_reserve = Some(mtx_core::risk::ExitReserve {
        fee_lamports: 3,
        pending: 1,
    });
    config
}

#[test]
fn normal_orders_preserve_fee_balance_and_pending_headroom_for_exits() {
    let config = exit_config();
    let authority = Authority::open(config).unwrap();
    let mut ledger = authority.lock().unwrap();
    let wallet = Pubkey::default();
    assert!(
        ledger
            .reserve("first", &wallet, signature(), [0; 32], 3, 5)
            .is_err()
    );
    for _ in 0..3 {
        ledger
            .reserve("first", &wallet, signature(), [0; 32], 2, 100)
            .unwrap();
    }
    assert!(
        ledger
            .reserve("first", &wallet, signature(), [0; 32], 1, 100)
            .is_err()
    );
    ledger.hold(true).unwrap();
    ledger
        .reserve("first", &wallet, signature(), exit_identity(), 3, 100)
        .unwrap();
    assert_eq!(ledger.status().unwrap().portfolio.reserved_lamports, 9);
    assert_eq!(
        ledger
            .status()
            .unwrap()
            .monitoring
            .unwrap()
            .host_exits_pending,
        Some(1)
    );
    assert!(
        ledger
            .reserve("first", &wallet, signature(), exit_identity(), 1, 100)
            .is_err()
    );
}

#[test]
fn exit_permission_never_bypasses_fault_fee_ceiling_or_budget() {
    for fault in [false, true] {
        let config = exit_config();
        let authority = Authority::open(config.clone()).unwrap();
        let wallet = Pubkey::default();
        let mut ledger = authority.lock().unwrap();
        ledger.hold(true).unwrap();
        assert!(
            ledger
                .reserve("first", &wallet, signature(), exit_identity(), 4, 100)
                .is_err()
        );
        assert!(
            ledger
                .reserve("first", &wallet, signature(), exit_identity(), 3, 2)
                .is_err()
        );
        if fault {
            ledger.persist(Event::Fault).unwrap();
            assert!(
                ledger
                    .reserve("first", &wallet, signature(), exit_identity(), 1, 100)
                    .is_err()
            );
        } else {
            for _ in 0..3 {
                let id = signature();
                ledger
                    .reserve("first", &wallet, id, exit_identity(), 3, 100)
                    .unwrap();
                ledger.reconcile(id, 3).unwrap();
            }
            assert!(
                ledger
                    .reserve("first", &wallet, signature(), exit_identity(), 2, 100)
                    .is_err()
            );
        }
        drop(ledger);
        drop(authority);
        let restarted = Authority::open(config).unwrap();
        assert!(restarted.lock().unwrap().status().unwrap().portfolio.held);
    }
    let authority = Authority::open(config()).unwrap();
    assert!(
        authority
            .lock()
            .unwrap()
            .reserve(
                "first",
                &Pubkey::default(),
                signature(),
                exit_identity(),
                1,
                100
            )
            .is_err()
    );
}

#[test]
fn invalid_exit_reserves_are_refused_before_opening_storage() {
    for (fee_lamports, pending) in [(0, 1), (2, 1), (11, 1), (3, 0), (3, 2), (3, 5)] {
        let mut config = exit_config();
        config.exit_reserve = Some(mtx_core::risk::ExitReserve {
            fee_lamports,
            pending,
        });
        assert!(Authority::open(config).is_err());
    }
}

#[tokio::test]
async fn host_exit_uses_fresh_admission_when_trading_evidence_is_unavailable() {
    let (wire, guard, key, mut config) = setup_wire(false);
    drop(guard);
    // Change only a fresh test authority's config, never reset a live ledger.
    config.state = config.state.with_file_name("exits.json");
    config.exit_reserve = Some(mtx_core::risk::ExitReserve {
        fee_lamports: 10,
        pending: 1,
    });
    let authority = Authority::open(config).unwrap();
    authority.lock().unwrap().hold(true).unwrap();
    let mut normal = GuardedChain::new(
        wire.clone(),
        Arc::new(MockChainClient::new()),
        authority.clone(),
        "first".into(),
        key.pubkey(),
    );
    normal.evidence = Some(Arc::new(Mutex::new(None)));
    let exits = normal.host_exits();
    assert!(exits.evidence.is_none());
    assert!(Arc::ptr_eq(&normal.authority, &exits.authority));
    let mut tx = transaction(&key);
    tx.message
        .set_recent_blockhash(exits.get_latest_blockhash().await.unwrap());
    tx.signatures[0] = key.sign_message(&tx.message.serialize());
    assert!(normal.send(&tx).await.is_err());
    // A valid quote cannot reopen ordinary admission under a risk hold.
    normal.refresh_evidence().await.unwrap();
    assert!(normal.send(&tx).await.is_err());
    *normal.evidence.as_ref().unwrap().lock().unwrap() = None;
    exits.send(&tx).await.unwrap();
    let status = authority.lock().unwrap().status().unwrap();
    assert_eq!(status.portfolio.reserved_lamports, 7);
    assert_eq!(status.monitoring.unwrap().host_exits_admitted, Some(1));
}

#[test]
fn settled_order_costs_cannot_consume_exit_fee_headroom_and_pending_exits_survive_restart() {
    let config = exit_config();
    let authority = Authority::open(config.clone()).unwrap();
    let exit = signature();
    {
        let mut ledger = authority.lock().unwrap();
        for fee in [3, 3, 1] {
            let id = signature();
            ledger
                .reserve("first", &Pubkey::default(), id, [0; 32], fee, 100)
                .unwrap();
            ledger.reconcile(id, fee).unwrap();
        }
        assert!(
            ledger
                .reserve("first", &Pubkey::default(), signature(), [0; 32], 1, 100)
                .is_err()
        );
        ledger.hold(true).unwrap();
        ledger
            .reserve("first", &Pubkey::default(), exit, exit_identity(), 3, 100)
            .unwrap();
        ledger.checkpoint().unwrap();
    }
    drop(authority);
    let authority = Authority::open(config).unwrap();
    let mut ledger = authority.lock().unwrap();
    let status = ledger.status().unwrap();
    assert!(status.portfolio.held);
    assert_eq!(status.portfolio.paid_lamports, 7);
    assert_eq!(status.portfolio.reserved_lamports, 3);
    assert_eq!(status.monitoring.unwrap().host_exits_pending, Some(1));
    ledger.reconcile(exit, 2).unwrap();
    assert_eq!(ledger.status().unwrap().portfolio.paid_lamports, 9);
}

#[test]
fn signature_evidence_capacity_also_preserves_exit_headroom() {
    let mut config = exit_config();
    config.pending_max = mtx_core::risk::PENDING_MAX;
    let mut state = State::new(config).unwrap();
    for _ in 0..RECORDS_MAX - 1 {
        state
            .apply(Event::Reserve {
                legs: vec![],
                atomic: None,
                at_ms: 0,
                inventory: None,
                roundtrip: None,
                strategy: "first".into(),
                wallet: Pubkey::default().to_string(),
                signature: signature().to_string(),
                digest: [0; 32],
                blockhash: None,
                purpose: exits::Purpose::Orders,
                role: mtx_core::execution::Role::Trade,
                fee: 0,
                balance_lamports: 100,
                tip_lamports: 0,
                last_valid_block_height: None,
            })
            .unwrap();
    }
    assert!(
        state
            .preflight(
                "first",
                &Pubkey::default(),
                signature(),
                0,
                100,
                exits::Purpose::Orders
            )
            .is_err()
    );
    state
        .apply(Event::Reserve {
            legs: vec![],
            atomic: None,
            at_ms: 0,
            inventory: None,
            roundtrip: None,
            strategy: "second".into(),
            wallet: Pubkey::default().to_string(),
            signature: signature().to_string(),
            digest: [0; 32],
            blockhash: None,
            purpose: exits::Purpose::HostExit,
            role: mtx_core::execution::Role::Trade,
            fee: 3,
            balance_lamports: 100,
            tip_lamports: 0,
            last_valid_block_height: None,
        })
        .unwrap();
    assert_eq!(state.records.len(), RECORDS_MAX);
    assert!(
        state
            .preflight(
                "second",
                &Pubkey::default(),
                signature(),
                0,
                100,
                exits::Purpose::HostExit
            )
            .is_err()
    );
    state.validate(&state.config).unwrap();
}

#[test]
fn economic_receipts_are_atomic_idempotent_and_survive_checkpoints() {
    use mtx_core::risk::accounting::{Asset, BalanceChange, Settlement};
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let id = signature();
    let wallet = Pubkey::default();
    let receipt = Settlement {
        slot: 50,
        network_fee_lamports: 3,
        succeeded: true,
        changes: vec![BalanceChange {
            account: wallet.to_string(),
            asset: Asset::Native,
            before: 100,
            after: 90,
        }],
    };
    {
        let mut guard = authority.lock().unwrap();
        guard
            .reserve("first", &wallet, id, [1; 32], 4, 100)
            .unwrap();
        guard.settle(id, receipt.clone()).unwrap();
        guard.settle(id, receipt.clone()).unwrap();
        let mut conflict = receipt.clone();
        conflict.changes[0].after = 89;
        assert!(guard.settle(id, conflict).is_err());
        assert_eq!(guard.state.accounting.totals.receipts, 1);
        assert_eq!(guard.state.accounting.totals.native_before_fee.debits, 7);
        assert_eq!(guard.status().unwrap().portfolio.paid_lamports, 3);
        guard.checkpoint().unwrap();
    }
    drop(authority);
    let restored = Authority::open(config).unwrap();
    let mut guard = restored.lock().unwrap();
    guard.settle(id, receipt).unwrap();
    let page = guard.executions(0, 64).unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].phase, mtx_core::execution::Phase::Finalized);
    assert_eq!(page.records[0].flows[0].delta, -10);
    assert_eq!(page.records[0].fee_lamports, Some(3));
    let revision = page.next_revision;
    guard.delivery_observed(id.to_string(), false).unwrap();
    assert!(guard.executions(revision, 64).unwrap().records.is_empty());
    assert_eq!(guard.state.accounting.totals.receipts, 1);
    guard.state.validate(&guard.state.config).unwrap();
}

#[test]
fn fee_migration_preserves_paid_costs_requires_hold_and_exact_sequence() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let mut next = config.clone();
    next.portfolio_fee_lamports = 30;
    next.wallets.values_mut().for_each(|v| *v = 30);
    next.strategies.values_mut().for_each(|v| *v = 30);
    next.exit_reserve = Some(mtx_core::risk::ExitReserve {
        fee_lamports: 10,
        pending: 1,
    });
    {
        let mut guard = authority.lock().unwrap();
        assert!(guard.configure(0, next.clone()).is_err());
        let id = signature();
        guard
            .reserve("first", &Pubkey::default(), id, [1; 32], 5, 100)
            .unwrap();
        guard.hold(true).unwrap();
        let sequence = guard.state.sequence;
        assert!(guard.configure(sequence, next.clone()).is_err());
        guard.reconcile(id, 4).unwrap();
        assert!(guard.configure(0, next.clone()).is_err());
        let sequence = guard.state.sequence;
        guard.configure(sequence, next.clone()).unwrap();
        assert_eq!(guard.state.portfolio.budget().committed, 4);
        assert!(guard.state.portfolio.is_held());
    }
    drop(authority);
    assert!(
        Authority::open(config).is_err(),
        "old external configuration must not revert funding"
    );
    let restored = Authority::open(next).unwrap();
    let guard = restored.lock().unwrap();
    assert_eq!(guard.state.portfolio.budget().committed, 4);
    assert_eq!(guard.state.portfolio.budget().limit, 30);
    assert!(guard.state.portfolio.is_held());
}

#[test]
fn fee_migration_rejects_lost_scope_history_faults_and_insufficient_reserve() {
    let authority = Authority::open(config()).unwrap();
    let mut guard = authority.lock().unwrap();
    guard.hold(true).unwrap();
    let mut next = guard.state.config.clone();
    next.wallets.clear();
    let sequence = guard.state.sequence;
    assert!(guard.configure(sequence, next).is_err());
    let mut next = guard.state.config.clone();
    next.state = next.state.with_file_name("reset.json");
    assert!(guard.configure(sequence, next).is_err());
    let next = guard.state.config.clone();
    guard.persist(Event::Fault).unwrap();
    let sequence = guard.state.sequence;
    assert!(guard.configure(sequence, next).is_err());
}

#[test]
fn a_migration_adds_a_strategy_scope_but_never_drops_one() {
    let original = config();
    let authority = Authority::open(original.clone()).unwrap();
    let mut added = original.clone();
    added.strategies.insert("newcomer".into(), 20);
    {
        let mut guard = authority.lock().unwrap();
        guard.hold(true).unwrap();
        let mut dropped = original.clone();
        let first = dropped.strategies.keys().next().unwrap().clone();
        dropped.strategies.remove(&first);
        dropped.strategies.insert("renamed".into(), 0);
        let sequence = guard.state.sequence;
        assert!(
            guard.configure(sequence, dropped).is_err(),
            "a scope's history stays owned"
        );
        guard.configure(sequence, added.clone()).unwrap();
        let newcomer = &guard.state.strategies["newcomer"];
        assert_eq!(newcomer.budget().limit, 20);
        assert_eq!(newcomer.budget().committed, 0, "a new scope starts empty");
        guard.hold(false).unwrap();
        guard
            .reserve("newcomer", &Pubkey::default(), signature(), [3; 32], 1, 100)
            .unwrap();
    }
    drop(authority);
    let restored = Authority::open(added).unwrap();
    assert!(
        restored
            .lock()
            .unwrap()
            .state
            .strategies
            .contains_key("newcomer")
    );
}

#[test]
fn one_funded_strategy_does_not_fund_other_scopes_or_erase_costs() {
    let original = config();
    let authority = Authority::open(original.clone()).unwrap();
    let mut next = original;
    next.portfolio_fee_lamports = 30;
    next.wallets.values_mut().for_each(|limit| *limit = 30);
    next.strategies.insert("first".into(), 30);
    next.strategies.insert("second".into(), 0);
    next.exit_reserve = Some(mtx_core::risk::ExitReserve {
        fee_lamports: 10,
        pending: 1,
    });
    {
        let mut guard = authority.lock().unwrap();
        guard.hold(true).unwrap();
        let sequence = guard.state.sequence;
        guard.configure(sequence, next.clone()).unwrap();
        guard.hold(false).unwrap();
        let sent = signature();
        guard
            .reserve("first", &Pubkey::default(), sent, [1; 32], 1, 100)
            .unwrap();
        assert!(
            guard
                .reserve("second", &Pubkey::default(), signature(), [2; 32], 0, 100)
                .is_err()
        );
        let disabled = &guard.state.strategies["second"];
        let headroom = exits::headroom(&next, exits::Purpose::HostExit).unwrap();
        assert!(
            exits::check(
                disabled,
                0,
                headroom,
                next.pending_max,
                exits::Purpose::HostExit
            )
            .is_err()
        );
        guard.reconcile(sent, 1).unwrap();
        guard.hold(true).unwrap();
        let mut invalid = next.clone();
        invalid.strategies.insert("first".into(), 0);
        let sequence = guard.state.sequence;
        assert!(guard.configure(sequence, invalid).is_err());
    }
    drop(authority);
    let recovered = Authority::open(next).unwrap();
    let status = recovered.lock().unwrap().status().unwrap();
    assert_eq!(status.strategies["second"].limit_lamports, 0);
    assert_eq!(status.strategies["first"].paid_lamports, 1);
    assert!(status.portfolio.held);
}

#[test]
fn roundtrip_wallet_reservation_is_shared_and_survives_restart() {
    let config = config();
    let wallet = Pubkey::default();
    let original = signature();
    let authority = Authority::open(config.clone()).unwrap();
    {
        let mut ledger = authority.lock().unwrap();
        ledger.serialize_wallet(wallet, roundtrip_policy()).unwrap();
        ledger
            .reserve("first", &wallet, original, [1; 32], 2, 100)
            .unwrap();
        assert!(
            ledger
                .reserve("second", &wallet, signature(), [2; 32], 2, 100)
                .is_err()
        );
    }
    drop(authority);
    let authority = Authority::open(config).unwrap();
    let mut ledger = authority.lock().unwrap();
    ledger.serialize_wallet(wallet, roundtrip_policy()).unwrap();
    assert!(
        ledger
            .reserve("first", &wallet, signature(), [3; 32], 2, 100)
            .is_err()
    );
    ledger.reconcile(original, 1).unwrap();
    let second = signature();
    ledger
        .reserve("second", &wallet, second, [4; 32], 2, 100)
        .unwrap();
    ledger.reconcile(second, 1).unwrap();
    ledger.serial_wallets.clear();
    assert!(
        ledger
            .reserve("first", &wallet, signature(), [5; 32], 2, 100)
            .is_err()
    );
}

fn roundtrip_policy() -> mtx_core::roundtrip::Policy {
    mtx_core::roundtrip::Policy {
        lookup_tables: Vec::new(),
        input_atoms_max: 100,
        cost_atoms_max: 2,
        profit_atoms_min: 1,
        quote_age_ms_max: 1000,
        settlement_mint: None,
        intermediate_mint: None,
        submissions_max: 2,
        duration_ms_max: Some(300_000),
        blockhash: Default::default(),
    }
}

#[tokio::test]
async fn inventory_send_reserves_both_ledgers_before_transport_without_rpc_reads() {
    use mtx_core::{
        inventory_cycle::{Policy, Side},
        risk::accounting::{InventorySnapshot, TokenHolding},
    };
    use mtx_kit::chain::TransactionPlan;
    use solana_transaction::Instruction;
    let (wire, mut guard, key, config) = setup_wire(true);
    let policy = Policy {
        wallet: key.pubkey().to_bytes(),
        inventory_mint: [2; 32],
        settlement_mint: [3; 32],
        buy_input_units_max: 100,
        buy_reserved_units_max: 300,
        buy_attempts_max: 3,
        quote_age_ms_max: 1000,
    };
    {
        let mut ledger = guard.authority.lock().unwrap();
        ledger
            .register_inventory_cycle("first", policy.clone())
            .unwrap();
        ledger.record_inventory(
            key.pubkey(),
            Ok(InventorySnapshot {
                owner: key.pubkey().to_string(),
                slot: 1,
                native_lamports: 100,
                tokens: vec![
                    TokenHolding {
                        account: Pubkey::new_from_array([4; 32]).to_string(),
                        mint: Pubkey::new_from_array([3; 32]).to_string(),
                        atoms: 100,
                        frozen: false,
                        native_backing_and_rent_lamports: 0,
                    },
                    TokenHolding {
                        account: Pubkey::new_from_array([7; 32]).to_string(),
                        mint: Pubkey::new_from_array([2; 32]).to_string(),
                        atoms: 0,
                        frozen: false,
                        native_backing_and_rent_lamports: 0,
                    },
                ],
            }),
        );
    }
    guard.evidence = Some(Arc::new(Mutex::new(None)));
    guard.refresh_evidence().await.unwrap();
    let blockhash = guard.get_latest_blockhash().await.unwrap();
    let instruction = Instruction {
        program_id: Pubkey::new_from_array([8; 32]),
        accounts: vec![],
        data: vec![1],
    };
    let plan = TransactionPlan {
        inclusion: None,
        submission_context: None,
        labels: vec![],
        instructions: vec![instruction; 2],
        compute_unit_limit: 100_000,
        compute_unit_price: None,
        lookup_tables: vec![],
    };
    let tx = VersionedTransaction::try_new(
        plan.versioned_message(&key.pubkey(), blockhash).unwrap(),
        &[&key],
    )
    .unwrap();
    guard
        .authority
        .lock()
        .unwrap()
        .stage_inventory_plan(
            key.pubkey(),
            "first",
            InventoryPlan {
                plan,
                side: Side::Buy,
                input_units_max: 100,
                output_units_min: 3,
                quoted_ms: super::super::roundtrip::now_ms().unwrap(),
            },
        )
        .unwrap();
    let reads = wire.reads.load(Ordering::Relaxed);
    assert!(
        guard.send(&tx).await.is_err(),
        "lost transport outcome stays pending"
    );
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        wire.reads.load(Ordering::Relaxed),
        reads,
        "warmed send performs no RPC reads"
    );
    assert!(guard.send(&tx).await.is_err());
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    drop(guard);
    let authority = Authority::open(config).unwrap();
    let ledger = authority.lock().unwrap();
    assert_eq!(ledger.pending(), vec![tx.signatures[0]]);
    assert_eq!(
        ledger.inventory_cycle(key.pubkey()).unwrap().buy_attempts(),
        1
    );
    assert!(
        ledger
            .inventory_cycle(key.pubkey())
            .unwrap()
            .pending()
            .is_some()
    );
    assert_eq!(ledger.state.portfolio.reserved().unwrap(), 7);
}

#[tokio::test]
async fn inventory_without_expiry_cache_refuses_without_transport_or_reservation() {
    let (wire, guard, key, _) = setup_wire(false);
    guard
        .authority
        .lock()
        .unwrap()
        .register_inventory_cycle(
            "first",
            mtx_core::inventory_cycle::Policy {
                wallet: key.pubkey().to_bytes(),
                inventory_mint: [2; 32],
                settlement_mint: [3; 32],
                buy_input_units_max: 100,
                buy_reserved_units_max: 300,
                buy_attempts_max: 3,
                quote_age_ms_max: 1000,
            },
        )
        .unwrap();
    assert!(guard.send(&transaction(&key)).await.is_err());
    assert_eq!(wire.calls.load(Ordering::Relaxed), 0);
    assert!(guard.authority.lock().unwrap().pending().is_empty());
}

fn tipped_receipt(
    succeeded: bool,
    before: u64,
    after: u64,
) -> mtx_core::risk::accounting::Settlement {
    mtx_core::risk::accounting::Settlement {
        slot: 9,
        network_fee_lamports: 2,
        succeeded,
        changes: vec![mtx_core::risk::accounting::BalanceChange {
            account: Pubkey::default().to_string(),
            asset: mtx_core::risk::accounting::Asset::Native,
            before,
            after,
        }],
    }
}

fn reserve_tipped(
    authority: &mut Authority,
    signature: Signature,
    fee: u64,
    tip: u64,
) -> Result<(), String> {
    authority.reserve_tipped(
        "first",
        &Pubkey::default(),
        signature,
        [5; 32],
        fee,
        tip,
        100,
    )
}

#[test]
fn a_tip_is_reserved_with_its_fee_and_consumed_only_when_the_send_succeeds() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let (landed, reverted) = (signature(), signature());
    {
        let mut authority = authority.lock().unwrap();
        reserve_tipped(&mut authority, landed, 2, 5).unwrap();
        assert_eq!(
            authority.status().unwrap().portfolio.reserved_lamports,
            7,
            "fee and tip"
        );
        authority
            .settle_with_error(landed, tipped_receipt(true, 100, 93), None, None)
            .unwrap();
        assert_eq!(authority.state.portfolio.budget().committed, 7);
        reserve_tipped(&mut authority, reverted, 2, 1).unwrap();
        authority
            .settle_with_error(reverted, tipped_receipt(false, 93, 91), None, None)
            .unwrap();
        assert_eq!(
            authority.state.portfolio.budget().committed,
            9,
            "no tip on a failure"
        );
    }
    drop(authority);
    // The journal replays to the same accounting.
    let reopened = Authority::open(config).unwrap();
    let reopened = reopened.lock().unwrap();
    assert_eq!(reopened.state.portfolio.budget().committed, 9);
    assert_eq!(reopened.state.records[&landed.to_string()].tip_lamports, 5);
}

/// A Harmonic bundle's tip is its priority fee: reserved as fee, with no
/// transfer to account, and paid by the receipt's network fee on success and
/// failure alike, against the same per-transaction limit.
#[test]
fn a_tip_paid_as_priority_fee_is_reserved_and_settled_as_fee() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let receipt = |succeeded: bool, before: u64, fee: u64| mtx_core::risk::accounting::Settlement {
        slot: 9,
        network_fee_lamports: fee,
        succeeded,
        changes: vec![mtx_core::risk::accounting::BalanceChange {
            account: Pubkey::default().to_string(),
            asset: mtx_core::risk::accounting::Asset::Native,
            before,
            after: before - fee,
        }],
    };
    let (landed, failed) = (signature(), signature());
    let mut authority = authority.lock().unwrap();
    // Base fee 2 plus a 3-lamport priority tip, no transfer.
    reserve_tipped(&mut authority, landed, 5, 0).unwrap();
    assert_eq!(authority.status().unwrap().portfolio.reserved_lamports, 5);
    authority
        .settle_with_error(landed, receipt(true, 100, 5), None, None)
        .unwrap();
    assert_eq!(authority.state.portfolio.budget().committed, 5);
    assert_eq!(authority.state.records[&landed.to_string()].tip_lamports, 0);
    // A landed failure still pays its priority fee, as any transaction does.
    reserve_tipped(&mut authority, failed, 4, 0).unwrap();
    authority
        .settle_with_error(failed, receipt(false, 95, 4), None, None)
        .unwrap();
    assert_eq!(authority.state.portfolio.budget().committed, 9);
    // A priority tip past the per-transaction limit is refused like any fee.
    assert!(reserve_tipped(&mut authority, signature(), 11, 0).is_err());
}

#[test]
fn a_tip_past_the_fee_limit_or_a_mismatched_receipt_is_refused() {
    let authority = Authority::open(config()).unwrap();
    let mut authority = authority.lock().unwrap();
    // The per-transaction limit is 10: fee and tip count together.
    assert!(reserve_tipped(&mut authority, signature(), 6, 5).is_err());
    let sent = signature();
    reserve_tipped(&mut authority, sent, 2, 5).unwrap();
    // Succeeded, yet the payer moved only the fee: the tip isn't accounted.
    assert!(
        authority
            .settle_with_error(sent, tipped_receipt(true, 100, 98), None, None)
            .is_err()
    );
}

/// A finalized chain for the expiry watch, with no skipped slot: block
/// `height` sits at slot `height`, and the reservation was signed against
/// `origin`'s.
struct History {
    origin: u64,
    tip: AtomicU64,
    landed_at: Option<u64>,
    signature: Signature,
    /// Block reads that fail before any succeeds: a history endpoint's
    /// transient errors.
    failures: AtomicU64,
    /// The newest slot a block was read at: where every scan started.
    newest_read: AtomicU64,
}
fn history_hash(height: u64) -> Hash {
    let mut bytes = [7; 32];
    bytes[..8].copy_from_slice(&height.to_le_bytes());
    Hash::new_from_array(bytes)
}
#[async_trait]
impl mtx_kit::chain::expiry::Reader for History {
    async fn finalized_block(&self, slot: u64) -> Result<mtx_kit::chain::expiry::Block, String> {
        if self
            .failures
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return Err("expiry evidence body failed".into());
        }
        self.newest_read.fetch_max(slot, Ordering::Relaxed);
        let height = slot;
        Ok(mtx_kit::chain::expiry::Block {
            blockhash: history_hash(height),
            previous_blockhash: history_hash(height - 1),
            parent_slot: slot - 1,
            block_height: height,
            signatures: if self.landed_at == Some(height) {
                vec![self.signature]
            } else {
                vec![]
            },
        })
    }
    async fn finalized_slot(&self) -> Result<u64, String> {
        Ok(self.tip.load(Ordering::Relaxed))
    }
}

fn watched(
    blockhash: Hash,
) -> (
    Arc<Mutex<Authority>>,
    Arc<Wire>,
    Signature,
    Arc<expiry_watch::Watch>,
) {
    watched_until(blockhash, None)
}

/// As [`watched`], the reservation recording `last_valid` as the last block
/// height that can include it.
fn watched_until(
    blockhash: Hash,
    last_valid: Option<u64>,
) -> (
    Arc<Mutex<Authority>>,
    Arc<Wire>,
    Signature,
    Arc<expiry_watch::Watch>,
) {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let sent = signature();
    authority
        .lock()
        .unwrap()
        .reserve(
            "first",
            &Pubkey::default(),
            sent,
            TransactionIdentity {
                legs: vec![],
                digest: [5; 32],
                blockhash: Some(blockhash),
                purpose: exits::Purpose::Orders,
                role: mtx_core::execution::Role::Trade,
                last_valid_block_height: last_valid,
            },
            7,
            100,
        )
        .unwrap();
    let bank = Arc::new(Wire {
        mock: MockChainClient::new(),
        path: config.state.clone(),
        calls: AtomicU64::new(0),
        reads: AtomicU64::new(0),
        fail: false,
        fee: 1,
        balance: 100,
        hang: false,
        blockhash_valid: AtomicU64::new(1),
        confirm_delay: std::time::Duration::ZERO,
    });
    (authority, bank, sent, Arc::default())
}

/// Run passes, each past the watch's pacing, until `done` or a bound.
async fn passes(
    watch: &Arc<expiry_watch::Watch>,
    authority: &Arc<Mutex<Authority>>,
    bank: &Wire,
    reader: &Arc<dyn mtx_kit::chain::expiry::Reader>,
    done: impl Fn() -> bool,
) {
    for _ in 0..20 {
        watch.pass(authority, bank, reader).await;
        // The paused clock runs a spawned proof's paced reads meanwhile.
        tokio::time::sleep(expiry_watch::CHECK_EVERY).await;
        if done() {
            return;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_runtime_proves_a_transaction_that_never_landed_expired_and_releases_it() {
    let origin = 1_000;
    let (authority, bank, sent, watch) = watched(history_hash(origin));
    let history = Arc::new(History {
        origin,
        tip: AtomicU64::new(origin + 100),
        landed_at: None,
        signature: sent,
        failures: AtomicU64::new(0),
        newest_read: AtomicU64::new(0),
    });
    assert_eq!(history.origin, origin);
    let reader: Arc<dyn mtx_kit::chain::expiry::Reader> = history.clone();
    let pending = || authority.lock().unwrap().state.portfolio.pending_count();
    // Still valid: nothing is concluded, however many passes.
    passes(&watch, &authority, &bank, &reader, || pending() == 0).await;
    assert_eq!(pending(), 1, "a valid blockhash may still land");
    // Expired at height origin + 151; the proof waits PROOF_DELAY_SLOTS.
    bank.blockhash_valid.store(0, Ordering::Relaxed);
    history.tip.store(origin + 151, Ordering::Relaxed);
    passes(&watch, &authority, &bank, &reader, || pending() == 0).await;
    assert_eq!(
        pending(),
        1,
        "without a recorded height, no proof before the delay for a trailing history endpoint"
    );
    history.tip.store(
        origin + 151 + expiry_watch::PROOF_DELAY_SLOTS,
        Ordering::Relaxed,
    );
    passes(&watch, &authority, &bank, &reader, || pending() == 0).await;
    let ledger = authority.lock().unwrap();
    assert_eq!(ledger.state.portfolio.pending_count(), 0);
    assert_eq!(ledger.state.portfolio.budget().committed, 0);
    let record = &ledger.state.records[&sent.to_string()];
    assert!(
        record.expiry_proof.is_some(),
        "released by proof, not inferred"
    );
    assert_eq!(record.fee_paid_lamports, Some(0));
    assert!(!ledger.state.portfolio.is_held(), "the watch never holds");
}

#[tokio::test(start_paused = true)]
async fn a_recorded_last_valid_height_releases_as_soon_as_it_is_finalized() {
    let origin = 1_000;
    let last_valid = mtx_core::blockhash::last_valid_block_height(origin);
    let (authority, bank, sent, watch) = watched_until(history_hash(origin), Some(last_valid));
    assert_eq!(
        authority.lock().unwrap().unresolved_last_valid(&sent),
        Some(last_valid)
    );
    let history = Arc::new(History {
        origin,
        // The node's bank calls it expired, but the history endpoint trails:
        // block `last_valid` isn't finalized there yet.
        tip: AtomicU64::new(last_valid - 1),
        landed_at: None,
        signature: sent,
        failures: AtomicU64::new(0),
        newest_read: AtomicU64::new(0),
    });
    let reader: Arc<dyn mtx_kit::chain::expiry::Reader> = history.clone();
    let pending = || authority.lock().unwrap().state.portfolio.pending_count();
    bank.blockhash_valid.store(0, Ordering::Relaxed);
    passes(&watch, &authority, &bank, &reader, || pending() == 0).await;
    assert_eq!(pending(), 1, "block {last_valid} could still include it");
    // At the last valid height: every block that could include it is
    // finalized, with no delay on top.
    history.tip.store(last_valid, Ordering::Relaxed);
    passes(&watch, &authority, &bank, &reader, || pending() == 0).await;
    let ledger = authority.lock().unwrap();
    assert_eq!(ledger.state.portfolio.pending_count(), 0);
    let proof = ledger.state.records[&sent.to_string()]
        .expiry_proof
        .clone()
        .expect("released by proof");
    assert_eq!(proof.end_height, last_valid);
    assert_eq!(proof.origin_height, origin);
}

#[tokio::test(start_paused = true)]
async fn the_watch_never_releases_a_transaction_that_landed_or_one_it_cant_prove() {
    for landed in [true, false] {
        let origin = 1_000;
        // Out of reach: a blockhash older than the scan's 512 blocks.
        let blockhash = if landed {
            history_hash(origin)
        } else {
            history_hash(origin - 400)
        };
        let (authority, bank, sent, watch) = watched(blockhash);
        let reader: Arc<dyn mtx_kit::chain::expiry::Reader> = Arc::new(History {
            origin,
            tip: AtomicU64::new(origin + 151 + expiry_watch::PROOF_DELAY_SLOTS + 1),
            landed_at: landed.then_some(origin + 40),
            signature: sent,
            failures: AtomicU64::new(0),
            newest_read: AtomicU64::new(0),
        });
        bank.blockhash_valid.store(0, Ordering::Relaxed);
        let pending = || authority.lock().unwrap().state.portfolio.pending_count();
        passes(&watch, &authority, &bank, &reader, || pending() == 0).await;
        assert_eq!(pending(), 1, "landed: {landed}");
        assert!(
            authority.lock().unwrap().state.records[&sent.to_string()]
                .expiry_proof
                .is_none()
        );
    }
}

/// A history endpoint that fails some reads, while finalized slots race
/// ahead between tries, as they did on mainnet: every retry scans from the
/// first try's end, so the blockhash stays in reach.
fn flaky_history(origin: u64, sent: Signature, failures: u64) -> Arc<History> {
    Arc::new(History {
        origin,
        tip: AtomicU64::new(origin + 151 + expiry_watch::PROOF_DELAY_SLOTS),
        landed_at: None,
        signature: sent,
        failures: AtomicU64::new(failures),
        newest_read: AtomicU64::new(0),
    })
}

/// Passes while the finalized tip races ahead `per_pass` slots each time.
async fn racing_passes(
    watch: &Arc<expiry_watch::Watch>,
    authority: &Arc<Mutex<Authority>>,
    bank: &Wire,
    history: &Arc<History>,
    per_pass: u64,
    rounds: usize,
) {
    let reader: Arc<dyn mtx_kit::chain::expiry::Reader> = history.clone();
    for _ in 0..rounds {
        watch.pass(authority, bank, &reader).await;
        tokio::time::sleep(expiry_watch::CHECK_EVERY).await;
        history.tip.fetch_add(per_pass, Ordering::Relaxed);
        if authority.lock().unwrap().state.portfolio.pending_count() == 0 {
            return;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_proof_is_retried_from_the_same_end_and_releases() {
    let origin = 1_000;
    let (authority, bank, sent, watch) = watched(history_hash(origin));
    bank.blockhash_valid.store(0, Ordering::Relaxed);
    let history = flaky_history(origin, sent, 1);
    // The expiry is seen at the first pass's tip.
    let seen = history.tip.load(Ordering::Relaxed);
    history.tip.store(origin + 151, Ordering::Relaxed);
    racing_passes(&watch, &authority, &bank, &history, 0, 1).await;
    history.tip.store(seen, Ordering::Relaxed);
    // Slots race on 250 per pass: a moving end would leave the bound.
    racing_passes(&watch, &authority, &bank, &history, 250, 60).await;
    let ledger = authority.lock().unwrap();
    assert_eq!(
        ledger.state.portfolio.pending_count(),
        0,
        "released on a retry"
    );
    assert!(
        ledger.state.records[&sent.to_string()]
            .expiry_proof
            .is_some()
    );
    let newest = history.newest_read.load(Ordering::Relaxed);
    assert!(
        newest <= origin + 151 + expiry_watch::END_SPAN_SLOTS_MAX,
        "every scan started near the expiry, not at the racing tip ({newest})"
    );
}

#[tokio::test(start_paused = true)]
async fn repeated_proof_failures_go_to_an_operator_without_leaving_the_bound() {
    let origin = 1_000;
    let (authority, bank, sent, watch) = watched(history_hash(origin));
    bank.blockhash_valid.store(0, Ordering::Relaxed);
    // More failures than attempts: every scan fails on its first read.
    let history = flaky_history(origin, sent, 1_000);
    history.tip.store(origin + 151, Ordering::Relaxed);
    racing_passes(&watch, &authority, &bank, &history, 0, 1).await;
    history.tip.store(
        origin + 151 + expiry_watch::PROOF_DELAY_SLOTS,
        Ordering::Relaxed,
    );
    racing_passes(&watch, &authority, &bank, &history, 250, 80).await;
    let ledger = authority.lock().unwrap();
    assert_eq!(
        ledger.state.portfolio.pending_count(),
        1,
        "unproven stays pending"
    );
    assert!(
        ledger.state.records[&sent.to_string()]
            .expiry_proof
            .is_none()
    );
    // Every scan failed before reading a block: none was read at all.
    assert_eq!(history.newest_read.load(Ordering::Relaxed), 0);
    // Five tries spent: later passes leave it to an operator.
    let left = history.failures.load(Ordering::Relaxed);
    assert_eq!(1_000 - left, 5, "a bounded number of tries");
}

#[tokio::test(start_paused = true)]
async fn a_watch_that_fell_behind_ends_its_proof_near_the_expiry() {
    let origin = 1_000;
    let (authority, bank, sent, watch) = watched(history_hash(origin));
    bank.blockhash_valid.store(0, Ordering::Relaxed);
    let history = flaky_history(origin, sent, 0);
    history.tip.store(origin + 151, Ordering::Relaxed);
    racing_passes(&watch, &authority, &bank, &history, 0, 1).await;
    // The next pass sees a tip far past the scan's reach.
    history.tip.store(origin + 151 + 2_000, Ordering::Relaxed);
    racing_passes(&watch, &authority, &bank, &history, 0, 20).await;
    let ledger = authority.lock().unwrap();
    assert_eq!(
        ledger.state.portfolio.pending_count(),
        0,
        "proved from an older end"
    );
    let newest = history.newest_read.load(Ordering::Relaxed);
    assert!(
        newest <= origin + 151 + expiry_watch::PROOF_DELAY_SLOTS + 16,
        "{newest}"
    );
}

#[test]
fn a_funding_reservation_is_recorded_as_funding_and_survives_reopening() {
    use mtx_core::execution::{Phase, Role};
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let funding = signature();
    let trade = signature();
    {
        let mut ledger = authority.lock().unwrap();
        let identity = |role| TransactionIdentity {
            legs: vec![],
            purpose: exits::Purpose::Orders,
            role,
            digest: [0; 32],
            blockhash: Some(Hash::new_unique()),
            last_valid_block_height: None,
        };
        ledger
            .reserve(
                "first",
                &Pubkey::default(),
                funding,
                identity(Role::Funding),
                3,
                100,
            )
            .unwrap();
        ledger
            .reserve(
                "first",
                &Pubkey::default(),
                trade,
                identity(Role::Trade),
                3,
                100,
            )
            .unwrap();
    }
    drop(authority);
    let reopened = Authority::open(config).unwrap();
    let ledger = reopened.lock().unwrap();
    let page = ledger.executions(0, 64).unwrap();
    let role = |signature: Signature| {
        page.records
            .iter()
            .find(|record| record.signature == signature.to_string())
            .map(|record| (record.role, record.phase))
            .unwrap()
    };
    assert_eq!(role(funding), (Role::Funding, Phase::Admitted));
    assert_eq!(role(trade), (Role::Trade, Phase::Admitted));
    let results = ledger.results(
        "first",
        Pubkey::default(),
        mtx_core::results::WRAPPED_SOL,
        None,
    );
    assert_eq!((results.funding, results.pending), (1, 1));
    assert_eq!((results.trading, results.capital), (0, 0));
}

mod overlapping_sends {
    //! A wallet with a pending bound above one: each unresolved send holds
    //! its round trip's whole input, so overlapping sends never count the
    //! same tokens, and each settles on its own.
    use mtx_core::risk::accounting::{InventorySnapshot, TokenHolding};
    use mtx_kit::{
        protocols::USDC_MINT,
        token::{TOKEN_PROGRAM_ID, associated_token_address},
    };

    use super::*;

    const INPUT: u64 = 100;

    fn policy() -> mtx_core::roundtrip::Policy {
        mtx_core::roundtrip::Policy {
            lookup_tables: vec![],
            submissions_max: 10,
            duration_ms_max: Some(60_000),
            input_atoms_max: INPUT,
            cost_atoms_max: 2,
            profit_atoms_min: 1,
            quote_age_ms_max: 1000,
            settlement_mint: None,
            intermediate_mint: None,
            blockhash: Default::default(),
        }
    }

    fn overlapping(bound: u32) -> Config {
        let mut config = config();
        config.portfolio_fee_lamports = 100;
        config.wallets = [(Pubkey::default().to_string(), 100)].into();
        config.strategies = [("first".into(), 100)].into();
        config.wallet_pending_max = [(Pubkey::default().to_string(), bound)].into();
        config
    }

    fn holdings(authority: &mut Authority, usdc: u64) {
        let wallet = Pubkey::default();
        let tokens = [super::super::super::roundtrip::WRAPPED_SOL_MINT, USDC_MINT]
            .map(|mint| TokenHolding {
                account: associated_token_address(&wallet, &mint, &TOKEN_PROGRAM_ID).to_string(),
                mint: mint.to_string(),
                atoms: if mint == USDC_MINT { usdc } else { 1_000 },
                frozen: false,
                native_backing_and_rent_lamports: 0,
            })
            .to_vec();
        authority.record_inventory(
            wallet,
            Ok(InventorySnapshot {
                owner: wallet.to_string(),
                slot: 10,
                native_lamports: 1_000,
                tokens,
            }),
        );
    }

    fn send(authority: &mut Authority, digest: u8) -> Result<Signature, String> {
        let sent = signature();
        authority.reserve("first", &Pubkey::default(), sent, [digest; 32], 5, 1_000)?;
        Ok(sent)
    }

    fn now() -> u64 {
        super::super::super::roundtrip::now_ms().unwrap()
    }

    #[test]
    fn overlapping_sends_reserve_their_input_up_to_the_bound() {
        let authority = Authority::open(overlapping(2)).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger
            .serialize_wallet(Pubkey::default(), policy())
            .unwrap();
        holdings(&mut ledger, 250);
        send(&mut ledger, 1).unwrap();
        // The first send's whole input is no longer available to quote.
        assert_eq!(
            ledger.pool_inventory(Pubkey::default(), now()).unwrap()[1],
            150
        );
        assert_eq!(
            ledger
                .inventory_balance(Pubkey::default(), USDC_MINT, now())
                .unwrap(),
            150
        );
        send(&mut ledger, 2).unwrap();
        assert_eq!(
            ledger.pool_inventory(Pubkey::default(), now()).unwrap()[1],
            50
        );
        let refused = send(&mut ledger, 3).unwrap_err();
        assert!(refused.contains("its bound is 2"), "{refused}");
        assert_eq!(ledger.state.portfolio.pending_count(), 2);
    }

    #[test]
    fn a_send_whose_input_overlaps_anothers_is_refused() {
        let authority = Authority::open(overlapping(2)).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger
            .serialize_wallet(Pubkey::default(), policy())
            .unwrap();
        holdings(&mut ledger, 150);
        send(&mut ledger, 1).unwrap();
        // Two sends need 200; the wallet holds 150.
        let refused = send(&mut ledger, 2).unwrap_err();
        assert!(refused.contains("need 200 input atoms"), "{refused}");
        assert_eq!(ledger.state.portfolio.pending_count(), 1);
    }

    #[test]
    fn one_is_the_default_and_keeps_the_old_refusal() {
        let mut config = overlapping(1);
        config.wallet_pending_max.clear();
        let authority = Authority::open(config).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger
            .serialize_wallet(Pubkey::default(), policy())
            .unwrap();
        holdings(&mut ledger, 1_000);
        send(&mut ledger, 1).unwrap();
        assert_eq!(
            send(&mut ledger, 2).unwrap_err(),
            "setup wallet has another unresolved transaction"
        );
        assert!(ledger.pool_inventory(Pubkey::default(), now()).is_err());
    }

    #[test]
    fn overlapping_sends_settle_out_of_order_and_survive_a_restart() {
        let config = overlapping(3);
        let authority = Authority::open(config.clone()).unwrap();
        let (first, second, third) = {
            let mut ledger = authority.lock().unwrap();
            ledger
                .serialize_wallet(Pubkey::default(), policy())
                .unwrap();
            holdings(&mut ledger, 1_000);
            (
                send(&mut ledger, 1).unwrap(),
                send(&mut ledger, 2).unwrap(),
                send(&mut ledger, 3).unwrap(),
            )
        };
        drop(authority);
        // All three come back unresolved, each still holding its input.
        let authority = Authority::open(config).unwrap();
        let mut ledger = authority.lock().unwrap();
        holdings(&mut ledger, 1_000);
        assert_eq!(ledger.state.portfolio.pending_count(), 3);
        assert_eq!(
            ledger.pool_inventory(Pubkey::default(), now()).unwrap()[1],
            700
        );
        ledger.reconcile(third, 4).unwrap();
        ledger.reconcile(first, 5).unwrap();
        assert_eq!(
            ledger.pool_inventory(Pubkey::default(), now()).unwrap()[1],
            900
        );
        ledger.reconcile(second, 3).unwrap();
        assert_eq!(ledger.state.portfolio.pending_count(), 0);
        assert_eq!(ledger.state.portfolio.budget().committed, 12);
        assert_eq!(
            ledger.pool_inventory(Pubkey::default(), now()).unwrap()[1],
            1_000
        );
    }

    #[test]
    fn a_bound_must_name_a_funded_wallet_within_its_limit() {
        let mut config = overlapping(9);
        assert!(validate_config(&config).is_err());
        config.wallet_pending_max = [(Pubkey::new_unique().to_string(), 2)].into();
        assert!(validate_config(&config).is_err());
        config.wallet_pending_max = [(Pubkey::default().to_string(), 2)].into();
        validate_config(&config).unwrap();
    }
}

/// A transport that holds each send until it is let go, then answers as
/// `inner` does: a slow first answer.
struct Gated {
    inner: Arc<Wire>,
    gate: tokio::sync::Semaphore,
}

#[async_trait]
impl ChainClient for Gated {
    async fn send(&self, transaction: &VersionedTransaction) -> Result<Signature, ChainError> {
        // Closed only when the test ends: a closed gate fails the send.
        let _let_go = self
            .gate
            .acquire()
            .await
            .map_err(|_| ChainError::Rpc("gate closed".into()))?;
        self.inner.send(transaction).await
    }
    async fn send_with_context(
        &self,
        transaction: &VersionedTransaction,
        _: Option<mtx_kit::chain::tx::SubmissionContext>,
    ) -> Result<Signature, ChainError> {
        self.send(transaction).await
    }
    async fn send_and_confirm(
        &self,
        transaction: &VersionedTransaction,
    ) -> Result<Signature, ChainError> {
        self.send(transaction).await
    }
    async fn get_account(&self, key: &Pubkey) -> Result<Option<Account>, ChainError> {
        self.inner.get_account(key).await
    }
    async fn get_multiple_accounts(
        &self,
        keys: &[Pubkey],
    ) -> Result<Vec<Option<Account>>, ChainError> {
        self.inner.get_multiple_accounts(keys).await
    }
    async fn get_program_accounts(
        &self,
        program: &Pubkey,
        filters: Vec<solana_rpc_client_api::filter::RpcFilterType>,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        self.inner.get_program_accounts(program, filters).await
    }
    async fn get_token_accounts_by_owner(
        &self,
        owner: &Pubkey,
        mint: &Pubkey,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        self.inner.get_token_accounts_by_owner(owner, mint).await
    }
    async fn get_balance(&self, key: &Pubkey) -> Result<u64, ChainError> {
        self.inner.get_balance(key).await
    }
    async fn get_slot(&self) -> Result<u64, ChainError> {
        self.inner.get_slot().await
    }
    async fn get_latest_blockhash(&self) -> Result<Hash, ChainError> {
        self.inner.get_latest_blockhash().await
    }
    async fn simulate(
        &self,
        transaction: &VersionedTransaction,
        watch: &[Pubkey],
    ) -> Result<SimulationOutcome, ChainError> {
        self.inner.simulate(transaction, watch).await
    }
    async fn get_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        self.inner.get_transaction(signature).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_returns_at_dispatch_and_its_answer_reaches_the_book_after() {
    let (wire, setup, key, config) = setup_wire(false);
    // One authority at a time over a ledger: the setup's lets go first.
    drop(setup);
    let authority = Authority::open(config.clone()).unwrap();
    let gated = Arc::new(Gated {
        inner: wire.clone(),
        gate: tokio::sync::Semaphore::new(0),
    });
    let guard = GuardedChain::new(
        wire.clone(),
        gated.clone(),
        authority,
        "first".into(),
        key.pubkey(),
    );
    let phase = |signature: Signature| {
        let page = guard.authority.lock().unwrap().executions(0, 64).unwrap();
        page.records
            .iter()
            .find(|record| record.signature == signature.to_string())
            .map(|record| record.phase)
    };
    let context = |returns_at_dispatch| mtx_kit::chain::tx::SubmissionContext {
        returns_at_dispatch,
        fee_lamports_max: None,
        priority_fee_lamports_max: None,
        quote_started: std::time::Instant::now(),
        timing: Default::default(),
        broadcast_until: std::time::Instant::now() + std::time::Duration::from_secs(60),
        only_route: None,
        priority_tip_lamports: None,
        bundle_tip_lamports: None,
        simulation: mtx_kit::chain::tx::Simulation::SkippedForPredictedState,
        blockhash: Default::default(),
        last_valid_block_height: None,
        inclusion: None,
    };
    // Returned before the transport answered: admitted, not yet submitted.
    let first = transaction(&key);
    let signature = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        guard.send_with_context(&first, Some(context(true))),
    )
    .await
    .expect("returns without the transport's answer")
    .unwrap();
    assert_eq!(signature, first.signatures[0]);
    assert_eq!(phase(signature), Some(mtx_core::execution::Phase::Admitted));
    assert_eq!(wire.calls.load(Ordering::Relaxed), 0, "still at the gate");
    // Let go: the answer is recorded in the book, once.
    gated.gate.add_permits(1);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while phase(signature) != Some(mtx_core::execution::Phase::Submitted) {
        assert!(
            std::time::Instant::now() < deadline,
            "the answer reached the book"
        );
        tokio::task::yield_now().await;
    }
    assert_eq!(wire.calls.load(Ordering::Relaxed), 1);
    // Its reservation survives a restart: still pending, never lost.
    drop(guard);
    let reopened = Authority::open(config).unwrap();
    let pending = reopened.lock().unwrap().pending();
    assert_eq!(pending, [first.signatures[0]]);
}

#[test]
fn a_wallets_unresolved_sends_are_counted_from_its_ledger_across_restarts() {
    let mut config = config();
    config.pending_max = 8;
    let wallet = Pubkey::default().to_string();
    let authority = Authority::open(config.clone()).unwrap();
    let signatures: Vec<Signature> = (0..3).map(|_| signature()).collect();
    {
        let mut ledger = authority.lock().unwrap();
        assert_eq!(ledger.unresolved_count(&wallet), 0);
        for signature in &signatures {
            ledger
                .reserve("first", &Pubkey::default(), *signature, [0; 32], 1, 100)
                .unwrap();
        }
        assert_eq!(ledger.unresolved_count(&wallet), 3);
        ledger.reconcile(signatures[1], 1).unwrap();
        assert_eq!(
            ledger.unresolved_count(&wallet),
            2,
            "a receipt resolves one"
        );
        // Another wallet's count is its own.
        assert_eq!(
            ledger.unresolved_count(&Pubkey::new_unique().to_string()),
            0
        );
    }
    drop(authority);
    let reopened = Authority::open(config).unwrap();
    assert_eq!(
        reopened.lock().unwrap().unresolved_count(&wallet),
        2,
        "rebuilt from the journal, as the records say"
    );
}

/// Holds until a checkpoint is due: 1,024 events.
fn due_ledger() -> (Config, Arc<Mutex<Authority>>) {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    {
        let mut ledger = authority.lock().unwrap();
        for _ in 0..1_100 {
            ledger.hold(true).unwrap();
        }
        assert!(ledger.store.checkpoint_due() && !ledger.store.checkpoint_overdue());
    }
    (config, authority)
}

#[test]
fn a_checkpoint_off_the_lock_keeps_the_events_appended_while_it_wrote() {
    let (config, authority) = due_ledger();
    let pending = authority.lock().unwrap().checkpoint_begin().expect("due");
    assert!(
        authority.lock().unwrap().checkpoint_begin().is_none(),
        "one at a time"
    );
    // Events land while the snapshot is written off the lock.
    for _ in 0..5 {
        authority.lock().unwrap().hold(false).unwrap();
    }
    pending.write().unwrap();
    authority
        .lock()
        .unwrap()
        .checkpoint_finish(pending.sequence(), Ok(()))
        .unwrap();
    assert_eq!(
        wal::read(&config.state.with_extension("wal"), pending.sequence())
            .unwrap()
            .len(),
        5,
        "the new log holds only what the snapshot lacks"
    );
    let sequence = authority.lock().unwrap().state.sequence;
    assert_eq!(sequence, pending.sequence() + 5);
    drop(authority);
    let reopened = Authority::open(config).unwrap();
    let ledger = reopened.lock().unwrap();
    assert_eq!(ledger.state.sequence, sequence);
    assert!(
        !ledger.status().unwrap().portfolio.held,
        "the last event applied"
    );
}

#[test]
fn a_crash_between_the_snapshot_and_the_new_log_recovers_from_the_old() {
    let (config, authority) = due_ledger();
    let pending = authority.lock().unwrap().checkpoint_begin().expect("due");
    authority.lock().unwrap().hold(false).unwrap();
    pending.write().unwrap();
    // The process dies before the log is replaced: the old log still
    // holds every event, the snapshot those before its sequence.
    let sequence = authority.lock().unwrap().state.sequence;
    drop(authority);
    let reopened = Authority::open(config).unwrap();
    let ledger = reopened.lock().unwrap();
    assert_eq!(ledger.state.sequence, sequence);
    assert!(!ledger.status().unwrap().portfolio.held);
}

#[test]
fn a_failed_snapshot_write_fails_the_store_closed() {
    let (_, authority) = due_ledger();
    let pending = authority.lock().unwrap().checkpoint_begin().expect("due");
    let mut ledger = authority.lock().unwrap();
    assert!(
        ledger
            .checkpoint_finish(pending.sequence(), Err("disk full".into()))
            .is_err()
    );
    assert!(
        ledger.hold(false).is_err(),
        "no event after a lost snapshot"
    );
}

#[test]
fn an_overdue_log_is_checkpointed_on_the_send_path_unless_one_is_writing() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let mut ledger = authority.lock().unwrap();
    for _ in 0..4_200 {
        ledger.hold(true).unwrap();
    }
    assert!(!ledger.store.checkpoint_overdue(), "checkpointed inline");
    // While a snapshot is being written off the lock, none starts inline.
    for _ in 0..1_100 {
        ledger.hold(true).unwrap();
    }
    let pending = ledger.checkpoint_begin().expect("due");
    for _ in 0..4_200 {
        ledger.hold(true).unwrap();
    }
    assert!(
        ledger.store.checkpoint_overdue(),
        "left to the one under way"
    );
    pending.write().unwrap();
    ledger
        .checkpoint_finish(pending.sequence(), Ok(()))
        .unwrap();
    // Its new log keeps the 4,200 events it lacks: still overdue, so the
    // next event checkpoints inline.
    assert!(ledger.store.checkpoint_overdue());
    ledger.hold(false).unwrap();
    assert!(!ledger.store.checkpoint_overdue());
    let sequence = ledger.state.sequence;
    drop(ledger);
    drop(authority);
    assert_eq!(
        Authority::open(config)
            .unwrap()
            .lock()
            .unwrap()
            .state
            .sequence,
        sequence
    );
}

#[test]
fn checkpoints_off_the_lock_race_appends_and_recovery_still_agrees() {
    let config = config();
    let authority = Authority::open(config.clone()).unwrap();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let (authority, done) = (authority.clone(), done.clone());
        std::thread::spawn(move || {
            for n in 0..6_000_u32 {
                authority.lock().unwrap().hold(n % 2 == 0).unwrap();
            }
            done.store(true, Ordering::Release);
        })
    };
    let mut checkpoints = 0;
    while !done.load(Ordering::Acquire) {
        checkpoints += u32::from(super::maintenance::checkpoint_off_lock(&authority).unwrap());
        std::thread::yield_now();
    }
    writer.join().unwrap();
    assert!(checkpoints > 0, "some ran while events were appended");
    let (sequence, held) = {
        let ledger = authority.lock().unwrap();
        (
            ledger.state.sequence,
            ledger.status().unwrap().portfolio.held,
        )
    };
    assert_eq!(sequence, 6_000);
    drop(authority);
    let reopened = Authority::open(config).unwrap();
    let ledger = reopened.lock().unwrap();
    assert_eq!(ledger.state.sequence, sequence);
    assert_eq!(ledger.status().unwrap().portfolio.held, held);
}
