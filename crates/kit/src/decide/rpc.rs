//! The session's chain as a [`Host`]: what the driver reads feeds
//! through, in a component (the grader answers) or a process (the session's
//! endpoint does).

use super::{
    feeds::{
        Address, ChainAccount, FeedError, Filter, Host, ProgramQuery, SignatureInfo,
        TransactionInfo,
    },
    market::Signature,
    window::Window,
};

/// The most bytes a host's answer may carry, as for an account snapshot.
const ANSWER_BYTES_MAX: usize = 8 * 1024 * 1024;

/// The session's RPC, read-only and paused at the step.
pub(crate) struct RpcHost;

impl Host for RpcHost {
    fn accounts(
        &mut self,
        addresses: &[Address],
    ) -> Result<(u64, Vec<Option<ChainAccount>>), FeedError> {
        let names: Vec<String> = addresses.iter().map(Address::to_base58).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let snapshot = crate::rpc_account_snapshot(&names).map_err(|_| FeedError::Unavailable)?;
        let accounts = snapshot
            .accounts
            .into_iter()
            .map(|account| match account {
                None => Ok(None),
                Some(account) => Ok(Some(ChainAccount {
                    owner: Address::from_base58(&account.owner)?,
                    data: account.data,
                })),
            })
            .collect::<Result<Vec<_>, FeedError>>()?;
        Ok((snapshot.slot, accounts))
    }

    fn program_accounts(
        &mut self,
        query: &ProgramQuery,
    ) -> Result<Vec<(Address, ChainAccount)>, FeedError> {
        let filters: Vec<serde_json::Value> = query
            .filters
            .iter()
            .flatten()
            .map(|filter| match filter {
                Filter::DataSize(size) => serde_json::json!({ "dataSize": size }),
                Filter::Memcmp { offset, bytes } => serde_json::json!({
                    "memcmp": { "offset": offset, "bytes": bs58::encode(bytes.as_slice()).into_string() }
                }),
            })
            .collect();
        let params = serde_json::json!([query.program.to_base58(), { "encoding": "base64", "filters": filters }]);
        listed("getProgramAccounts", &params)
    }

    fn token_accounts(
        &mut self,
        owner: &Address,
        mint: &Address,
    ) -> Result<Vec<(Address, ChainAccount)>, FeedError> {
        let params = serde_json::json!([owner.to_base58(), { "mint": mint.to_base58() }, { "encoding": "base64" }]);
        listed("getTokenAccountsByOwner", &params)
    }

    fn signatures(
        &mut self,
        address: &Address,
        limit: u16,
    ) -> Result<Vec<SignatureInfo>, FeedError> {
        let params =
            serde_json::json!([address.to_base58(), { "limit": limit, "commitment": "confirmed" }]);
        let answer = answer("getSignaturesForAddress", &params)?;
        let entries = answer.as_array().ok_or(FeedError::Undecodable)?;
        let mut found = Vec::with_capacity(entries.len().min(usize::from(limit)));
        for entry in entries.iter().take(usize::from(limit)) {
            let signature =
                super::host::signature_of(entry["signature"].as_str().unwrap_or_default())
                    .ok_or(FeedError::Undecodable)?;
            let slot = entry["slot"].as_u64().ok_or(FeedError::Undecodable)?;
            found.push(SignatureInfo {
                signature,
                slot,
                failed: !entry["err"].is_null(),
            });
        }
        Ok(found)
    }

    fn transaction(&mut self, signature: &Signature) -> Result<Option<TransactionInfo>, FeedError> {
        let text = bs58::encode(signature.0).into_string();
        let params = serde_json::json!([text, {
            "encoding": "json", "commitment": "confirmed", "maxSupportedTransactionVersion": 0
        }]);
        let answer = answer("getTransaction", &params)?;
        if answer.is_null() {
            return Ok(None);
        }
        let slot = answer["slot"].as_u64().ok_or(FeedError::Undecodable)?;
        let keys = answer["transaction"]["message"]["accountKeys"]
            .as_array()
            .ok_or(FeedError::Undecodable)?;
        let keys = keys
            .iter()
            .map(|key| Address::from_base58(key.as_str().unwrap_or_default()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(TransactionInfo {
            slot,
            failed: !answer["meta"]["err"].is_null(),
            keys: Window::of(keys),
        }))
    }
}

/// An RPC answer as JSON, refused past [`ANSWER_BYTES_MAX`].
fn answer(method: &str, params: &serde_json::Value) -> Result<serde_json::Value, FeedError> {
    let answer = crate::rpc(method, &params.to_string()).map_err(|_| FeedError::Unavailable)?;
    if answer.len() > ANSWER_BYTES_MAX {
        return Err(FeedError::OverBudget);
    }
    serde_json::from_str(&answer).map_err(|_| FeedError::Undecodable)
}

/// A list the host answers as `[{ pubkey, account: { owner, data } }]`,
/// bare or in `value`.
fn listed(
    method: &str,
    params: &serde_json::Value,
) -> Result<Vec<(Address, ChainAccount)>, FeedError> {
    let answer = answer(method, params)?;
    let entries = answer
        .as_array()
        .or_else(|| answer["value"].as_array())
        .ok_or(FeedError::Undecodable)?;
    if entries.len() > super::feeds::LIST_ACCOUNTS_MAX {
        return Err(FeedError::OverBudget);
    }
    let mut found = Vec::with_capacity(entries.len());
    for entry in entries {
        let address = Address::from_base58(entry["pubkey"].as_str().unwrap_or_default())?;
        let owner = Address::from_base58(entry["account"]["owner"].as_str().unwrap_or_default())?;
        let encoded = entry["account"]["data"][0]
            .as_str()
            .ok_or(FeedError::Undecodable)?;
        let data = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
            .map_err(|_| FeedError::Undecodable)?;
        found.push((address, ChainAccount { owner, data }));
    }
    Ok(found)
}
