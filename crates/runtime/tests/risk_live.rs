//! Real RPC evidence and guarded submission on a private local validator.
//! No remote endpoint or existing wallet is accepted by this test.
#![cfg(feature = "live")]
use std::{
    collections::BTreeMap,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

use mtx_core::risk::FeeRiskConfig;
use mtx_kit::chain::{ChainClient, RpcChainClient};
use mtx_runtime::live::risk::{Authority, GuardedChain};
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_rpc_client::nonblocking::rpc_client::RpcClient;
use solana_signer::Signer;
use solana_transaction::{Transaction, versioned::VersionedTransaction};

// Separate from the existing TPU test's ports so the suites cannot share state.
const RPC_PORT: u16 = 18_909;
const FAUCET_PORT: u16 = 19_910;
const GOSSIP_PORT: u16 = 18_101;
// A local validator may need a minute to start or finalize a transaction.
const ATTEMPTS_MAX: u32 = 150;
const POLL_INTERVAL: Duration = Duration::from_millis(400);
const RPC_TIMEOUT: Duration = Duration::from_secs(2);
// The two integration cases intentionally share one isolated port range.
static VALIDATOR_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Validator {
    child: Child,
    directory: PathBuf,
}
impl Drop for Validator {
    fn drop(&mut self) {
        // The owned child may already have exited, including on startup error.
        if let Err(error) = self.child.kill() {
            eprintln!("validator stop: {error}");
        }
        if let Err(error) = self.child.wait() {
            eprintln!("validator wait: {error}");
        }
        // Retain failure evidence rather than deleting an arbitrary test path.
        eprintln!("local risk test ledger: {}", self.directory.display());
    }
}
async fn wait_for(mut attempt: impl AsyncFnMut() -> bool) {
    for _ in 0..ATTEMPTS_MAX {
        if attempt().await {
            return;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!("local validator did not produce the required evidence within the test bound");
}
fn start() -> Validator {
    let directory =
        std::env::temp_dir().join(format!("mtx-risk-validator-{}", Keypair::new().pubkey()));
    std::fs::create_dir_all(&directory).unwrap();
    let log = std::fs::File::create(directory.join("process.log")).unwrap();
    let child = Command::new("solana-test-validator")
        .args(["--quiet", "--bind-address", "127.0.0.1", "--ledger"])
        .arg(directory.join("chain"))
        .args([
            "--rpc-port",
            &RPC_PORT.to_string(),
            "--faucet-port",
            &FAUCET_PORT.to_string(),
            "--gossip-port",
            &GOSSIP_PORT.to_string(),
            "--dynamic-port-range",
            "18102-18140",
        ])
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("solana-test-validator is installed");
    Validator { child, directory }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts an isolated local solana-test-validator"]
async fn real_fees_are_reserved_finalized_and_preserved_on_restart() {
    let _exclusive = VALIDATOR_LOCK.lock().await;
    let (validator, payer, reader) = funded_validator().await;
    let recipient = Keypair::new().pubkey();
    let transaction = transfer(&*reader, &payer, recipient).await;
    let fee = reader.transaction_fee(&transaction).await.unwrap();
    assert!(fee > 0);
    let config = fee_config(&validator, &payer, fee);
    let authority = Authority::open(config.clone()).unwrap();
    let guard = GuardedChain::new(
        reader.clone(),
        reader.clone(),
        authority.clone(),
        "synthetic".into(),
        payer.pubkey(),
    );
    guard.send_and_confirm(&transaction).await.unwrap();
    assert!(guard.send(&transaction).await.is_err());
    wait_for(async || {
        guard.reconcile_pending().await.unwrap();
        authority
            .lock()
            .unwrap()
            .status()
            .unwrap()
            .portfolio
            .paid_lamports
            == fee
    })
    .await;
    assert_eq!(reader.get_balance(&recipient).await.unwrap(), 1_000_000);
    drop(guard);
    drop(authority);
    let authority = Authority::open(config).unwrap();
    let status = authority.lock().unwrap().status().unwrap();
    assert_eq!(status.portfolio.paid_lamports, fee);
    assert_eq!(status.portfolio.reserved_lamports, 0);
    let accounting = status.accounting.unwrap();
    assert_eq!(accounting.totals.receipts, 1);
    assert_eq!(accounting.totals.network_fee_lamports, fee);
    assert_eq!(accounting.totals.native_before_fee.debits, 1_000_000);
    let inventory =
        mtx_kit::chain::inventory::inspect(&format!("http://127.0.0.1:{RPC_PORT}"), payer.pubkey())
            .await
            .unwrap();
    assert_eq!(inventory.native_lamports, 2_000_000_000 - 1_000_000 - fee);
    assert!(inventory.tokens.is_empty());
    let guard = GuardedChain::new(
        reader.clone(),
        reader.clone(),
        authority,
        "synthetic".into(),
        payer.pubkey(),
    );
    let second = transfer(&*reader, &payer, Keypair::new().pubkey()).await;
    assert!(
        guard.send(&second).await.is_err(),
        "restarting cannot replenish the spent budget"
    );
}

async fn funded_validator() -> (Validator, Keypair, Arc<RpcChainClient>) {
    let mut validator = start();
    let url = format!("http://127.0.0.1:{RPC_PORT}");
    let rpc = RpcClient::new_with_timeout(url.clone(), RPC_TIMEOUT);
    wait_for(async || {
        assert!(
            validator.child.try_wait().unwrap().is_none(),
            "validator exited; inspect process.log"
        );
        // Startup failure is expected until this owned process opens its port.
        matches!(rpc.get_slot().await, Ok(slot) if slot > 2)
    })
    .await;
    let payer = Keypair::new();
    let airdrop = rpc
        .request_airdrop(&payer.pubkey(), 2_000_000_000)
        .await
        .unwrap();
    wait_for(async || matches!(rpc.confirm_transaction(&airdrop).await, Ok(true))).await;
    let reader = Arc::new(RpcChainClient::with_timeout(&url, RPC_TIMEOUT));
    (validator, payer, reader)
}

async fn transfer(
    reader: &dyn ChainClient,
    payer: &Keypair,
    recipient: Pubkey,
) -> VersionedTransaction {
    Transaction::new_signed_with_payer(
        &[solana_system_interface::instruction::transfer(
            &payer.pubkey(),
            &recipient,
            1_000_000,
        )],
        Some(&payer.pubkey()),
        &[payer],
        reader.get_latest_blockhash().await.unwrap(),
    )
    .into()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts an isolated local solana-test-validator"]
async fn guarded_tpu_submission_uses_the_same_durable_authority() {
    let _exclusive = VALIDATOR_LOCK.lock().await;
    let (validator, payer, reader) = funded_validator().await;
    let url = format!("http://127.0.0.1:{RPC_PORT}");
    let (transport, polling) = tpu_transport(reader.clone(), &url).await;
    let recipient = Keypair::new().pubkey();
    let transaction = transfer(&*reader, &payer, recipient).await;
    let fee = reader.transaction_fee(&transaction).await.unwrap();
    let authority = Authority::open(fee_config(&validator, &payer, fee)).unwrap();
    let guard = GuardedChain::new(
        reader.clone(),
        transport,
        authority.clone(),
        "synthetic".into(),
        payer.pubkey(),
    );
    assert_eq!(
        guard.send(&transaction).await.unwrap(),
        transaction.signatures[0]
    );
    assert_eq!(
        authority
            .lock()
            .unwrap()
            .status()
            .unwrap()
            .portfolio
            .reserved_lamports,
        fee
    );
    wait_for(async || {
        guard.reconcile_pending().await.unwrap();
        authority
            .lock()
            .unwrap()
            .status()
            .unwrap()
            .portfolio
            .paid_lamports
            == fee
    })
    .await;
    assert_eq!(reader.get_balance(&recipient).await.unwrap(), 1_000_000);
    polling.abort();
    match polling.await {
        Ok(()) => {}
        Err(error) if error.is_cancelled() => {}
        Err(error) => panic!("slot poller failed: {error}"),
    }
}

fn fee_config(validator: &Validator, payer: &Keypair, fee: u64) -> FeeRiskConfig {
    FeeRiskConfig {
        wallet_pending_max: Default::default(),
        state: validator.directory.join("risk.json"),
        portfolio_fee_lamports: fee,
        transaction_fee_lamports_max: fee,
        pending_max: 2,
        exit_reserve: None,
        wallets: BTreeMap::from([(payer.pubkey().to_string(), fee)]),
        strategies: BTreeMap::from([("synthetic".into(), fee)]),
    }
}

async fn tpu_transport(
    reader: Arc<RpcChainClient>,
    url: &str,
) -> (Arc<dyn ChainClient>, tokio::task::JoinHandle<()>) {
    let (events, slots) = mtx_runtime::live::tpu::slot_events();
    let slot_reader = reader.clone();
    let polling = tokio::spawn(async move {
        for _ in 0..ATTEMPTS_MAX {
            if let Ok(slot) = slot_reader.get_slot().await {
                events.offer(
                    slot.saturating_sub(1),
                    mtx_core::feed::SlotStatus::Completed,
                );
                events.offer(slot, mtx_core::feed::SlotStatus::FirstShredReceived);
            }
            // Transient local RPC errors retry only within the fixed test bound.
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });
    let tpu = Arc::new(
        mtx_runtime::live::tpu::Tpu::start(
            &mtx_runtime::live::tpu::TpuConfig {
                identity: None,
                fanout: 1,
                preflight: false,
                delivery: Default::default(),
                leader_discovery: Default::default(),
                submission_rpc_url: None,
                jito_submission_url: None,
                harmonic_bundle_url: None,
                jito_bundle_url: None,
                jito_auth_uuid: None,
                jito_tip_floor_url: None,
                priority: None,
                routes: None,
                sender: None,
            },
            url,
            slots,
        )
        .await
        .unwrap(),
    );
    let transport = Arc::new(mtx_runtime::live::tpu::TpuChainClient::new(
        RpcChainClient::with_timeout(url, RPC_TIMEOUT),
        tpu,
        "synthetic",
        Default::default(),
    ));
    (transport, polling)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts an isolated local solana-test-validator"]
async fn cached_fees_match_rpc_and_cached_submission_finalizes() {
    use solana_transaction::{Instruction, Message};
    let _exclusive = VALIDATOR_LOCK.lock().await;
    let (validator, payer, reader) = funded_validator().await;
    let authority = Authority::open(fee_config(&validator, &payer, 100_000)).unwrap();
    let guard = GuardedChain::cached(
        reader.clone(),
        reader.clone(),
        authority.clone(),
        "synthetic".into(),
        payer.pubkey(),
    )
    .unwrap();
    wait_for(async || guard.get_latest_blockhash().await.is_ok()).await;
    let compute = solana_pubkey::pubkey!("ComputeBudget111111111111111111111111111111");
    let mut limit = vec![2];
    limit.extend_from_slice(&200_000_u32.to_le_bytes());
    let mut price = vec![3];
    price.extend_from_slice(&7_u64.to_le_bytes());
    let instructions = [
        Instruction {
            program_id: compute,
            accounts: vec![],
            data: limit,
        },
        Instruction {
            program_id: compute,
            accounts: vec![],
            data: price,
        },
        solana_system_interface::instruction::transfer(
            &payer.pubkey(),
            &Pubkey::new_unique(),
            1_000_000,
        ),
    ];
    let message = Message::new_with_blockhash(
        &instructions,
        Some(&payer.pubkey()),
        &guard.get_latest_blockhash().await.unwrap(),
    );
    let transaction: VersionedTransaction =
        Transaction::new(&[&payer], message.clone(), message.recent_blockhash).into();
    let cached_fee = guard.transaction_fee(&transaction).await.unwrap();
    assert_eq!(
        cached_fee,
        reader.transaction_fee(&transaction).await.unwrap()
    );
    assert_eq!(
        guard.send(&transaction).await.unwrap(),
        transaction.signatures[0]
    );
    wait_for(async || {
        authority
            .lock()
            .unwrap()
            .status()
            .unwrap()
            .portfolio
            .paid_lamports
            == cached_fee
    })
    .await;
    assert_eq!(
        authority
            .lock()
            .unwrap()
            .status()
            .unwrap()
            .portfolio
            .reserved_lamports,
        0
    );
}
