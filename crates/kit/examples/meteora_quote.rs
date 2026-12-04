//! Read-only pool inspection. No wallet, signing, simulation or transaction send.
use std::{error::Error, time::Duration};

use mtx_kit::{
    chain::RpcChainClient,
    protocols::meteora::damm_v2::{Direction, quote_exact_in, read},
};
use solana_pubkey::Pubkey;

/// Two reads with a ten-second overall deadline bound this diagnostic operation.
const DEADLINE: Duration = Duration::from_secs(10);

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).take(5).collect();
    if args.len() != 4 || args.iter().any(|value| value.len() > 2048) {
        return Err("usage: meteora_quote RPC_URL POOL a-to-b|b-to-a INPUT_SMALLEST_UNITS".into());
    }
    let address: Pubkey = args[1].parse()?;
    let direction = match args[2].as_str() {
        "a-to-b" => Direction::AToB,
        "b-to-a" => Direction::BToA,
        _ => return Err("direction must be a-to-b or b-to-a".into()),
    };
    let amount: u64 = args[3].parse()?;
    if amount == 0 {
        return Err("input must be positive".into());
    }
    let chain = RpcChainClient::with_timeout(&args[0], DEADLINE);
    let snapshot = tokio::time::timeout(DEADLINE, read::read(&chain, address)).await??;
    let observed = snapshot.observation();
    let quote = quote_exact_in(
        snapshot.pool(),
        direction,
        amount,
        observed.slot,
        observed.timestamp_s,
    )?;
    println!(
        "{}",
        serde_json::json!({
            "quote_only": true,
            "commitment": "confirmed",
            "pool": address.to_string(),
            "direction": args[2],
            "slot": observed.slot,
            "timestamp_s": observed.timestamp_s,
            "input_units": quote.amount_in,
            "output_units": quote.amount_out,
            "fee_units": quote.trading_fee,
            "fee_on_input": quote.fee_on_input,
            "fee_numerator": quote.fee_numerator,
            "fee_denominator": 1_000_000_000_u64,
        })
    );
    Ok(())
}
