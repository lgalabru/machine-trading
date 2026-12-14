//! A blocking send for the bot plumbing: it reports the bot's own
//! [`Error`], so it lives beside it, with Phoenix's compute limit. The
//! blocking RPC clients are the chain layer's (`mtx_addon_kit::solana::tx`).

use mtx_addon_kit::solana::chain::{InstructionGroup, TransactionPlan};
use solana_keypair::Keypair;
use solana_rpc_client::rpc_client::RpcClient;
use solana_signer::Signer;
use solana_transaction::{Instruction, Signature};
use tracing::info;

use crate::{Error, Result, eternal::COMPUTE_UNIT_LIMIT};

/// Sign, simulate, send and confirm `instructions` with a raised compute
/// limit, on the blocking RPC client.
///
/// The transaction is built by the chain layer's [`TransactionPlan`]; this is the
/// blocking counterpart of [`mtx_addon_kit::solana::chain::execute`], for callers without an
/// async runtime at hand (the grader's chain setup, [`Trader::cancel_all`](crate::Trader::cancel_all)).
pub fn send(
    rpc: &RpcClient,
    payer: &Keypair,
    instructions: Vec<Instruction>,
    label: &str,
) -> Result<Signature> {
    let plan = TransactionPlan::from_group(
        &InstructionGroup::new(label, instructions),
        COMPUTE_UNIT_LIMIT,
    );
    let blockhash = rpc.get_latest_blockhash()?;
    let tx = plan
        .signed(&payer.pubkey(), blockhash, &[payer])
        .map_err(|e| Error::Transaction {
            label: label.to_string(),
            reason: e.to_string(),
        })?;

    // Simulate first: a failed send only says "failed", the simulation logs say why.
    let simulation = rpc.simulate_transaction(&tx)?.value;
    if let Some(err) = simulation.err {
        let logs = simulation.logs.unwrap_or_default();
        let tail = logs[logs.len().saturating_sub(12)..].join("\n");
        return Err(Error::Transaction {
            label: label.to_string(),
            reason: format!("{err}\n{tail}"),
        });
    }
    let signature = rpc.send_and_confirm_transaction(&tx)?;
    info!(%signature, label, "transaction confirmed");
    Ok(signature)
}
