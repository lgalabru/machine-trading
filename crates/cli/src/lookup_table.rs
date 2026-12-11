//! `mtx lookup-table`: create and extend an address lookup table owned by a
//! wallet, so the wallet's routes compile as v0 transactions that fit the
//! 1,232-byte packet (`docs/adr/0003-strategy-lifecycle.md`).
//!
//! This is an operator action outside the runtime: it signs with the
//! wallet's keypair file and pays rent and fees from it. The risk authority
//! doesn't admit it, the same as deployment setup's own transactions; the
//! command bounds its own spend instead, with an explicit
//! `--cost-lamports-max` checked before anything is sent.
use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use mtx_kit::chain::{
    ChainClient, InstructionGroup, RpcChainClient, TransactionPlan, TransactionSigner, lookup,
};
use solana_pubkey::Pubkey;

/// Addresses one extend transaction carries at most: 30 keys are 960 bytes
/// of instruction data, which with the message header, the table, the
/// signer and the programs stays under the 1,232-byte packet.
pub const EXTEND_BATCH_MAX: usize = 30;
/// Addresses one table holds at most (the program's limit).
pub const TABLE_ADDRESSES_MAX: usize = 256;
/// Compute units for a create or an extend: the program uses a few
/// thousand.
const COMPUTE_UNIT_LIMIT: u32 = 50_000;
/// Base fee per signature, in lamports.
const SIGNATURE_FEE_LAMPORTS: u64 = 5_000;
/// The rent of the table's 56-byte header and of each 32-byte address, from
/// the account's size; queried from the node at run time.
const TABLE_META_BYTES: u64 = 56;
const ADDRESS_BYTES: u64 = 32;
/// How long a table's new addresses take to serve: a table extended in a
/// slot is usable from the next slot. Waiting a few slots' worth covers a
/// lagging node.
const ACTIVATION_WAIT: Duration = Duration::from_secs(2);

#[derive(Subcommand)]
pub enum Command {
    /// Create a table owned and paid for by the keypair's wallet, extended
    /// with `--address` keys (repeatable) or a file of them, one per line.
    Create {
        #[command(flatten)]
        wallet: Wallet,
        #[command(flatten)]
        addresses: Addresses,
    },
    /// Append addresses to an existing table owned by the keypair's wallet;
    /// those already in it are skipped.
    Extend {
        #[command(flatten)]
        wallet: Wallet,
        /// The table to extend.
        #[arg(long)]
        table: Pubkey,
        #[command(flatten)]
        addresses: Addresses,
    },
}

#[derive(clap::Args)]
pub struct Wallet {
    /// A Solana JSON-RPC endpoint. Never included in the report.
    #[arg(long, env = "MTX_RPC_URL")]
    rpc_url: String,
    /// The wallet's keypair file: it owns the table and pays for it.
    #[arg(long)]
    keypair: PathBuf,
    /// The most rent plus fees this run may spend; refused before sending
    /// if the plan costs more.
    #[arg(long)]
    cost_lamports_max: u64,
}

#[derive(clap::Args)]
pub struct Addresses {
    /// An address to add. Repeatable.
    #[arg(long = "address")]
    addresses: Vec<Pubkey>,
    /// A file of addresses, one per line; blank lines and `#` comments are
    /// skipped.
    #[arg(long)]
    addresses_file: Option<PathBuf>,
}

impl Addresses {
    fn read(&self) -> Result<Vec<Pubkey>> {
        let mut all = self.addresses.clone();
        if let Some(path) = &self.addresses_file {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            for line in text.lines() {
                let line = line.split('#').next().unwrap_or("").trim();
                if line.is_empty() {
                    continue;
                }
                all.push(
                    line.parse()
                        .with_context(|| format!("{line} isn't an address"))?,
                );
            }
        }
        Ok(dedup(all))
    }
}

/// `addresses` in order, each once.
fn dedup(addresses: Vec<Pubkey>) -> Vec<Pubkey> {
    let mut seen = std::collections::BTreeSet::new();
    addresses.into_iter().filter(|a| seen.insert(*a)).collect()
}

/// The extend batches for `wanted` that `existing` doesn't hold, at most
/// [`EXTEND_BATCH_MAX`] each.
pub fn batches(existing: &[Pubkey], wanted: &[Pubkey]) -> Result<Vec<Vec<Pubkey>>> {
    let new: Vec<Pubkey> = wanted
        .iter()
        .filter(|a| !existing.contains(a))
        .copied()
        .collect();
    ensure!(
        existing.len() + new.len() <= TABLE_ADDRESSES_MAX,
        "a table holds at most {TABLE_ADDRESSES_MAX} addresses: {} + {} new",
        existing.len(),
        new.len()
    );
    let out: Vec<Vec<Pubkey>> = new.chunks(EXTEND_BATCH_MAX).map(<[_]>::to_vec).collect();
    assert!(
        out.iter()
            .all(|b| !b.is_empty() && b.len() <= EXTEND_BATCH_MAX)
    );
    Ok(out)
}

pub async fn run(command: Command) -> Result<serde_json::Value> {
    let (wallet, table, addresses) = match command {
        Command::Create { wallet, addresses } => (wallet, None, addresses),
        Command::Extend {
            wallet,
            table,
            addresses,
        } => (wallet, Some(table), addresses),
    };
    let url = reqwest::Url::parse(&wallet.rpc_url).context("invalid RPC URL")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        bail!("RPC URL must use HTTP or HTTPS and name a host");
    }
    let wanted = addresses.read()?;
    let signer = mtx_kit::chain::read_keypair_file(&wallet.keypair)
        .map_err(|e| anyhow::anyhow!("reading the keypair: {e}"))?;
    let owner = signer.address();
    let chain = RpcChainClient::new(wallet.rpc_url.clone());
    let existing = match table {
        Some(table) => {
            let account = lookup::lookup_table(&chain, &table)
                .await
                .map_err(|e| anyhow::anyhow!("reading the table: {e}"))?;
            account.addresses
        }
        None => Vec::new(),
    };
    let plan = batches(&existing, &wanted)?;
    let new_addresses: u64 = plan.iter().map(|b| b.len() as u64).sum();
    let transactions = plan.len() as u64 + u64::from(table.is_none());
    let rent_bytes =
        new_addresses * ADDRESS_BYTES + if table.is_none() { TABLE_META_BYTES } else { 0 };
    let rent = chain
        .rpc()
        .get_minimum_balance_for_rent_exemption(usize::try_from(rent_bytes)?)
        .await
        .context("rent quote unavailable")?;
    let cost = rent + transactions * SIGNATURE_FEE_LAMPORTS;
    ensure!(
        cost <= wallet.cost_lamports_max,
        "the plan costs {cost} lamports (rent {rent}, {transactions} transactions), past --cost-lamports-max {}",
        wallet.cost_lamports_max
    );
    let mut signatures = Vec::new();
    let table = match table {
        Some(table) => table,
        None => {
            let slot = chain.get_slot().await.context("slot unavailable")?;
            // A slot the chain still remembers: the latest finalized one less
            // one, as the program derives the address from it.
            let (create, address) = lookup::create(&owner, &owner, slot.saturating_sub(1));
            signatures.push(send(&chain, &signer, group(vec![create])).await?);
            address
        }
    };
    for batch in plan {
        let extend = lookup::extend(&table, &owner, &owner, batch);
        signatures.push(send(&chain, &signer, group(vec![extend])).await?);
    }
    tokio::time::sleep(ACTIVATION_WAIT).await;
    let account = lookup::lookup_table(&chain, &table)
        .await
        .map_err(|e| anyhow::anyhow!("reading the table back: {e}"))?;
    let missing: Vec<String> = wanted
        .iter()
        .filter(|a| !account.addresses.contains(a))
        .map(ToString::to_string)
        .collect();
    ensure!(
        missing.is_empty(),
        "the table lacks {missing:?} after extending"
    );
    Ok(serde_json::json!({
        "table": table.to_string(),
        "authority": owner.to_string(),
        "addresses": account.addresses.len(),
        "added": new_addresses,
        "cost_lamports_max_planned": cost,
        "signatures": signatures,
    }))
}

/// One lookup-table transaction's instructions.
fn group(instructions: Vec<mtx_kit::Instruction>) -> InstructionGroup {
    InstructionGroup::new("lookup table", instructions)
}

/// Sign `group` on the latest blockhash and wait for confirmation.
async fn send(
    chain: &RpcChainClient,
    signer: &solana_keypair::Keypair,
    group: InstructionGroup,
) -> Result<String> {
    let owner = signer.address();
    let plan = TransactionPlan::from_group(&group, COMPUTE_UNIT_LIMIT);
    let blockhash = chain.get_latest_blockhash().await.context("blockhash")?;
    let mut transaction = plan.versioned(&owner, blockhash)?;
    signer
        .sign_transaction(&mut transaction)
        .await
        .map_err(|e| anyhow::anyhow!("signing: {e}"))?;
    let signature = chain
        .send_and_confirm(&transaction)
        .await
        .map_err(|e| anyhow::anyhow!("sending: {e}"))?;
    Ok(signature.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_skip_known_addresses_and_stay_bounded() {
        let existing: Vec<Pubkey> = (0..3).map(|_| Pubkey::new_unique()).collect();
        let mut wanted = existing.clone();
        wanted.extend((0..61).map(|_| Pubkey::new_unique()));
        let plan = batches(&existing, &wanted).unwrap();
        assert_eq!(plan.iter().map(Vec::len).collect::<Vec<_>>(), [30, 30, 1]);
        assert!(plan.iter().flatten().all(|a| !existing.contains(a)));
        assert!(batches(&wanted, &wanted).unwrap().is_empty());
    }

    #[test]
    fn a_table_never_passes_its_limit() {
        let existing: Vec<Pubkey> = (0..250).map(|_| Pubkey::new_unique()).collect();
        let wanted: Vec<Pubkey> = (0..7).map(|_| Pubkey::new_unique()).collect();
        assert!(batches(&existing, &wanted).is_err());
        assert!(batches(&existing, &wanted[..6]).is_ok());
    }

    #[test]
    fn duplicates_are_added_once() {
        let a = Pubkey::new_unique();
        assert_eq!(dedup(vec![a, a, a]), vec![a]);
    }
}
