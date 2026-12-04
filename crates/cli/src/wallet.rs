//! Read-only wallet funding checks. Operator budgets are explicit inputs.
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use mtx_kit::chain::{RpcChainClient, funding};
use solana_pubkey::Pubkey;

/// The funding library bounds the whole read to ten seconds as well.
const RPC_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Subcommand)]
pub enum Command {
    /// Check explicit balances and account rent without signing or sending.
    Check(Check),
    /// Read all plain SPL token accounts and native balance at one finalized bank.
    Inventory {
        #[arg(long, env = "MTX_RPC_URL")]
        rpc_url: String,
        #[arg(long)]
        owner: Pubkey,
    },
}

#[derive(Args)]
pub struct Check {
    /// A Solana JSON-RPC endpoint. Never included in the report.
    #[arg(long, env = "MTX_RPC_URL")]
    rpc_url: String,
    /// The public wallet address. No keypair is read.
    #[arg(long)]
    owner: Pubkey,
    /// An explicit operating reserve for fees and tips, excluding account rent.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    native_reserve_lamports: u64,
    /// Required associated-token balance as MINT:ATOMS. Repeat for each mint;
    /// use zero for a destination account that needs rent but no inventory.
    #[arg(long = "token", value_parser = parse_token)]
    tokens: Vec<funding::TokenRequirement>,
}

/// Return the report for the CLI to print before assigning its exit status.
pub async fn run(command: Command) -> Result<(serde_json::Value, bool)> {
    let check = match command {
        Command::Check(check) => check,
        Command::Inventory { rpc_url, owner } => {
            let snapshot = mtx_kit::chain::inventory::inspect(&rpc_url, owner)
                .await
                .map_err(anyhow::Error::msg)?;
            return Ok((serde_json::to_value(snapshot)?, false));
        }
    };
    let url = reqwest::Url::parse(&check.rpc_url).context("invalid RPC URL")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        bail!("RPC URL must use HTTP or HTTPS and name a host");
    }
    let request = funding::Request {
        owner: check.owner,
        native_reserve_lamports: check.native_reserve_lamports,
        tokens: check.tokens,
    };
    request.validate()?;
    let client = RpcChainClient::with_timeout(check.rpc_url, RPC_TIMEOUT);
    let report = funding::inspect(&client, &request)
        .await
        .context("wallet funding check")?;
    let shortfall = report.funding == funding::Funding::Shortfall;
    Ok((serde_json::to_value(report)?, shortfall))
}

fn parse_token(value: &str) -> Result<funding::TokenRequirement, String> {
    let (mint, atoms) = value.split_once(':').ok_or("expected MINT:ATOMS")?;
    let mint = mint
        .parse::<Pubkey>()
        .map_err(|_| "invalid token mint public key")?;
    let atoms = atoms
        .parse::<u64>()
        .map_err(|_| "token atoms must be a nonnegative u64 integer")?;
    Ok(funding::TokenRequirement { mint, atoms })
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct TestArgs {
        #[command(flatten)]
        check: Check,
    }

    #[test]
    fn funding_inputs_are_explicit_integer_atoms_not_float_amounts() {
        let mint = Pubkey::new_unique();
        assert_eq!(parse_token(&format!("{mint}:0")).unwrap().atoms, 0);
        assert_eq!(
            parse_token(&format!("{mint}:{}", u64::MAX)).unwrap().atoms,
            u64::MAX
        );
        for amount in ["-1", "1.2", "1e9", "18446744073709551616", ""] {
            assert!(parse_token(&format!("{mint}:{amount}")).is_err());
        }
        assert!(parse_token("not-a-pubkey:1").is_err());
        assert!(parse_token(&mint.to_string()).is_err());
        let args = [
            "check",
            "--rpc-url",
            "http://localhost:8899",
            "--owner",
            &mint.to_string(),
        ];
        assert!(
            TestArgs::try_parse_from(args).is_err(),
            "there is no default operating budget"
        );
    }
}
