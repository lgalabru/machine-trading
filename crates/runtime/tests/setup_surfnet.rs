//! Full acquisition/recovery against a disposable local mainnet fork.
#![cfg(feature = "live")]
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use mtx_core::{
    risk::FeeRiskConfig,
    setup::{Policy, Status, Target},
};
use mtx_kit::{
    chain::{ChainClient, RpcChainClient},
    protocols::{USDC_MINT, orca::whirlpool, raydium::clmm},
    token::TOKEN_PROGRAM_ID,
};
use mtx_runtime::live::{
    risk::{Authority, GuardedChain},
    setup::{Request, path},
};
use solana_keypair::Keypair;
use solana_rpc_client_api::request::RpcRequest;
use solana_signer::Signer;

#[tokio::test]
#[ignore = "requires disposable loopback Surfpool fork at MTX_SURFNET_URL"]
async fn deployment_acquires_exact_inventory_once_and_survives_restart() {
    let url = std::env::var("MTX_SURFNET_URL").expect("local fork URL");
    assert!(
        url.starts_with("http://127.0.0.1:"),
        "never mutate a remote chain"
    );
    let client = Arc::new(RpcChainClient::new(&url));
    let signer = Arc::new(Keypair::new());
    let owner = signer.pubkey();
    let directory = std::env::temp_dir().join(format!("mtx-setup-fork-{owner}"));
    std::fs::create_dir(&directory).unwrap();
    let _: serde_json::Value = client
        .rpc()
        .send(
            RpcRequest::Custom {
                method: "surfnet_setAccount",
            },
            serde_json::json!([owner.to_string(), {"lamports":1_000_000_000u64}]),
        )
        .await
        .unwrap();
    let _: serde_json::Value = client.rpc().send(RpcRequest::Custom { method: "surfnet_setTokenAccount" }, serde_json::json!([owner.to_string(),USDC_MINT.to_string(),{"amount":100_000_000u64},TOKEN_PROGRAM_ID.to_string()])).await.unwrap();
    let authority = Authority::open(FeeRiskConfig {
        wallet_pending_max: Default::default(),
        state: directory.join("risk.json"),
        portfolio_fee_lamports: 1_000_000,
        transaction_fee_lamports_max: 100_000,
        pending_max: 4,
        exit_reserve: None,
        wallets: BTreeMap::from([(owner.to_string(), 1_000_000)]),
        strategies: BTreeMap::from([("synthetic".into(), 1_000_000)]),
    })
    .unwrap();
    let chain: Arc<dyn ChainClient> = Arc::new(GuardedChain::new(
        client.clone(),
        client.clone(),
        authority,
        "synthetic".into(),
        owner,
    ));
    let wrapped = solana_pubkey::pubkey!("So11111111111111111111111111111111111111112");
    let policy = Policy {
        funding_mint: USDC_MINT.to_string(),
        spend_atoms_max: 10_000_000,
        cost_lamports_max: 10_000_000,
        native_reserve_lamports: 1_000_000,
        slippage_bps_max: 100,
        venues: vec![
            format!("orca:amm:{}", whirlpool::SOL_USDC_POOL)
                .parse()
                .unwrap(),
            format!("raydium:amm:{}", clmm::SOL_USDC_POOL)
                .parse()
                .unwrap(),
        ],
        targets: vec![
            Target {
                mint: USDC_MINT.to_string(),
                atoms: 1_000_000,
            },
            Target {
                mint: wrapped.to_string(),
                atoms: 1_000_000,
            },
        ],
    };
    let mut request = Request {
        term: None,
        policy,
        path: path(&directory, "synthetic"),
        rpc_url: url.clone(),
        inventory: None,
        signer,
        chain,
        cancelled: Arc::new(AtomicBool::new(false)),
    };
    let acquired = tokio::time::timeout(Duration::from_secs(90), async {
        // Bound confirmation polling independently of the runtime worker deadline.
        for _ in 0..80 {
            let snapshot = mtx_kit::chain::inventory::inspect(&url, owner)
                .await
                .unwrap();
            let observed_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            request.inventory = Some((snapshot, observed_ms));
            let status = match request.run().await {
                Ok(status) => status,
                Err(error) => {
                    // The fork may temporarily fail reads while materializing a
                    // newly created token account. Bound retries by the outer deadline.
                    eprintln!("setup observation: {error}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            if matches!(status, Status::Ready { .. }) {
                return;
            }
            assert!(
                matches!(status, Status::Reconciling { .. } | Status::Checking),
                "{status:?}"
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        panic!("setup failed to finalize");
    })
    .await;
    acquired.expect("bounded setup deadline");
    let before = std::fs::read(&request.path).unwrap();
    assert!(matches!(request.run().await.unwrap(), Status::Ready { .. }));
    assert_eq!(
        before,
        std::fs::read(&request.path).unwrap(),
        "a repeated setup never buys twice"
    );
    let state: serde_json::Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(state["attempts"], 1);
    assert_eq!(state["pending"], serde_json::Value::Null);
    let inventory = mtx_kit::chain::inventory::inspect(&request.rpc_url, owner)
        .await
        .unwrap();
    assert_eq!(
        inventory
            .tokens
            .iter()
            .filter(|token| token.mint == wrapped.to_string())
            .map(|token| token.atoms)
            .sum::<u64>(),
        1_000_000
    );
    assert!(inventory.native_lamports >= request.policy.native_reserve_lamports);
}
