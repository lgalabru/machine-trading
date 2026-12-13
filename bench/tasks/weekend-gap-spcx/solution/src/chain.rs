//! The reads the feeds can't make yet: the market's signatures, their
//! signers, and the late signers' trader accounts, through `rpc` in the
//! step as the bot read them before the port.
//!
//! TODO(PhoenixTraders): replace `read_tape` and `late_trader_accounts`
//! with the kit's `PhoenixTraders` watch, which reads the signers of a
//! venue and their trader accounts in the driver, and drop this module.

use mtx_kit::{
    Pubkey,
    prelude::*,
    serde_json::{self, Value, json},
};

use crate::tape::{Tape, signature_id};

/// The most signatures one read lists: more than a step's transactions.
const SIGNATURES_PER_READ: u64 = 100;

/// Read the market's transactions since the tape's cursor into the tape,
/// oldest first. A read that fails keeps what was read before it, as the
/// tape always has.
pub fn read_tape(tape: &mut Tape, market_account: &str) -> Result<(), String> {
    let listed = call(
        "getSignaturesForAddress",
        json!([market_account, { "limit": SIGNATURES_PER_READ, "commitment": "confirmed" }]),
    )?;
    let mut fresh: Vec<(u64, String)> = listed
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["err"].is_null())
        .filter_map(|s| Some((s["slot"].as_u64()?, s["signature"].as_str()?.to_string())))
        .filter(|(slot, signature)| tape.is_unread(*slot, signature_id(signature)))
        .collect();
    fresh.sort();
    for (slot, signature) in fresh {
        let transaction = call(
            "getTransaction",
            json!([signature, { "encoding": "json", "maxSupportedTransactionVersion": 0, "commitment": "confirmed" }]),
        )?;
        let signer = transaction["transaction"]["message"]["accountKeys"][0]
            .as_str()
            .and_then(|key| Address::from_base58(key).ok());
        tape.record(slot, signature_id(&signature), signer);
    }
    Ok(())
}

/// The trader accounts of `traders`, in order: `None` for one that doesn't
/// exist yet.
pub fn late_trader_accounts(traders: &[Pubkey]) -> Result<Vec<Option<Vec<u8>>>, String> {
    let addresses: Vec<String> = traders.iter().map(ToString::to_string).collect();
    let addresses: Vec<&str> = addresses.iter().map(String::as_str).collect();
    let accounts = mtx_kit::rpc_accounts(&addresses)?;
    if accounts.len() != traders.len() {
        return Err("the trader accounts' read named a different count".into());
    }
    Ok(accounts)
}

fn call(method: &str, params: Value) -> Result<Value, String> {
    let text = mtx_kit::rpc(method, &params.to_string())?;
    serde_json::from_str(&text).map_err(|e| format!("{method}: {e}"))
}
