//! Read-only diagnostic. RPC credentials stay in the environment, not arguments.
use std::{error::Error, time::Duration};

use mtx_kit::{
    chain::{ChainError, RpcChainClient},
    protocols::propamm::{Snapshot, read},
};

/// Bound discovery and the coherent refresh together, with no automatic retry.
const DEADLINE: Duration = Duration::from_secs(10);

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args()
        .skip(1)
        .take(read::MARKETS_MAX + 1)
        .collect();
    if args.is_empty() || args.len() > read::MARKETS_MAX || args.iter().any(|arg| arg.len() > 44) {
        return Err("usage: MTX_RPC_URL=... propamm_observe MARKET [MARKET ...]".into());
    }
    let url = std::env::var("MTX_RPC_URL").map_err(|_| "MTX_RPC_URL is required")?;
    let chain = RpcChainClient::with_timeout(&url, DEADLINE);
    let result = tokio::time::timeout(DEADLINE, observe(&chain, &args)).await;
    // Transport errors may carry a credential-bearing URL. Keep diagnostics
    // generic here; the reusable adapter still returns typed errors to callers.
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err("observation failed: check endpoint and supported market schema".into()),
        Err(_) => Err("observation deadline exceeded".into()),
    }
}

async fn observe(chain: &RpcChainClient, markets: &[String]) -> Result<(), Box<dyn Error>> {
    let mut watches = Vec::with_capacity(markets.len());
    for market in markets {
        match read::discover(chain, market.parse()?).await {
            Ok(watch) => watches.push(watch),
            Err(ChainError::Decode { detail, .. }) => print_error(market, &detail),
            Err(error) => return Err(error.into()),
        }
    }
    if watches.is_empty() {
        return Err("no supported market".into());
    }
    let snapshots = read::refresh(chain, &watches).await?;
    for (watch, snapshot) in watches.iter().zip(snapshots) {
        match snapshot {
            Ok(snapshot) => print_snapshot(&snapshot),
            Err(error) => print_error(&watch.address().to_string(), &error.to_string()),
        }
    }
    Ok(())
}

fn print_error(market: &str, error: &str) {
    println!(
        "{}",
        serde_json::json!({
            "observation_only": true, "market": market, "error": error,
        })
    );
}

fn print_snapshot(snapshot: &Snapshot) {
    println!(
        "{}",
        serde_json::json!({
            "observation_only": true,
            "market": snapshot.address().to_string(),
            "venue": format!("{:?}", snapshot.market().venue),
            "schema": snapshot.market().version,
            "bank_slot": snapshot.bank_slot(),
            "publication_slot": snapshot.market().publication_slot,
            "vault_balances_smallest_units": snapshot.vault_balances(),
            "mint_decimals": snapshot.decimals(),
            "screening": format!("{:?}", snapshot.screen(snapshot.bank_slot(), 2)),
        })
    );
}
