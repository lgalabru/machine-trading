//! A hosted strategy's account reads, answered by the runtime's chain
//! client.
//!
//! A strategy's watches (`mtx_kit::decide::watch`) read the accounts they
//! need as `getMultipleAccounts` at `processed`, through the `rpc` import.
//! Where the bytes come from is the host's concern: this [`Reads`] answers
//! those reads with [`ChainClient::account_snapshot`], which in the live
//! runtime is [`super::cached_reads::CachedReads`] — the plugin's account
//! cache when it holds every account asked, one bank's state, and the node
//! otherwise. The answer has the node's shape, so a strategy can't tell the
//! two apart, and needn't. Every other method passes to `fallback`.

use std::sync::Arc;

use base64::Engine as _;
use mtx_kit::chain::{ChainClient, client::SNAPSHOT_ACCOUNTS_MAX};
use solana_account::Account;
use solana_pubkey::Pubkey;

use crate::host::Reads;

/// The error text a node gives a read below its `minContextSlot`: the
/// floor's retry ([`super::pooldesk::FreshComponentReads`]) waits on it.
pub const BELOW_MIN_CONTEXT_SLOT: &str = "Minimum context slot has not been reached";

/// Answers account snapshots from `chain`, the rest from `fallback`.
pub struct ChainReads {
    pub chain: Arc<dyn ChainClient>,
    pub fallback: Box<dyn Reads>,
}

#[async_trait::async_trait]
impl Reads for ChainReads {
    async fn rpc(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let Some(request) = SnapshotRequest::of(method, &params) else {
            return self.fallback.rpc(method, params).await;
        };
        let snapshot = self
            .chain
            .account_snapshot(&request.keys)
            .await
            .map_err(|error| error.to_string())?;
        assert_eq!(
            snapshot.accounts.len(),
            request.keys.len(),
            "one answer a key"
        );
        if snapshot.slot < request.min_context_slot {
            return Err(BELOW_MIN_CONTEXT_SLOT.into());
        }
        Ok(answer(snapshot.slot, &snapshot.accounts))
    }
}

/// A `getMultipleAccounts` this module answers: base64 at `processed`,
/// whole accounts, at most [`SNAPSHOT_ACCOUNTS_MAX`].
#[derive(Debug, PartialEq)]
struct SnapshotRequest {
    keys: Vec<Pubkey>,
    min_context_slot: u64,
}

impl SnapshotRequest {
    /// The request in `params`, if it is one; anything else (another
    /// method, encoding or commitment, a data slice, a bad key) is the
    /// fallback's to answer, or to refuse, as the node would.
    fn of(method: &str, params: &serde_json::Value) -> Option<Self> {
        if method != "getMultipleAccounts" {
            return None;
        }
        let names = params.get(0)?.as_array()?;
        let config = params.get(1)?.as_object()?;
        let is_whole_base64_processed = config.get("encoding")?.as_str()? == "base64"
            && config.get("commitment")?.as_str()? == "processed"
            && config.get("dataSlice").is_none();
        if !is_whole_base64_processed || names.is_empty() || names.len() > SNAPSHOT_ACCOUNTS_MAX {
            return None;
        }
        let keys = names
            .iter()
            .map(|name| name.as_str()?.parse().ok())
            .collect::<Option<Vec<Pubkey>>>()?;
        let min_context_slot = match config.get("minContextSlot") {
            None => 0,
            Some(slot) => slot.as_u64()?,
        };
        Some(Self {
            keys,
            min_context_slot,
        })
    }
}

/// The node's answer to `getMultipleAccounts`, for accounts read at `slot`.
fn answer(slot: u64, accounts: &[Option<Account>]) -> serde_json::Value {
    let engine = base64::engine::general_purpose::STANDARD;
    let value: Vec<serde_json::Value> = accounts
        .iter()
        .map(|account| match account {
            None => serde_json::Value::Null,
            Some(account) => serde_json::json!({
                "data": [engine.encode(&account.data), "base64"],
                "executable": account.executable,
                "lamports": account.lamports,
                "owner": account.owner.to_string(),
                "rentEpoch": account.rent_epoch,
                "space": account.data.len(),
            }),
        })
        .collect();
    serde_json::json!({ "context": { "slot": slot }, "value": value })
}

#[cfg(test)]
mod tests {
    use mtx_kit::chain::mock::MockChainClient;

    use super::*;

    struct Refuses;

    #[async_trait::async_trait]
    impl Reads for Refuses {
        async fn rpc(
            &mut self,
            method: &str,
            _: serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            Err(format!("fallback: {method}"))
        }
    }

    fn reads(chain: Arc<MockChainClient>) -> ChainReads {
        ChainReads {
            chain,
            fallback: Box::new(Refuses),
        }
    }

    fn params(keys: &[Pubkey], config: serde_json::Value) -> serde_json::Value {
        let names: Vec<String> = keys.iter().map(Pubkey::to_string).collect();
        serde_json::json!([names, config])
    }

    #[tokio::test]
    async fn a_snapshot_is_answered_by_the_chain_in_the_node_s_shape() {
        let chain = Arc::new(MockChainClient::new());
        let held = Pubkey::new_unique();
        let missing = Pubkey::new_unique();
        let owner = Pubkey::new_unique();
        chain
            .set_account(
                held,
                Account {
                    lamports: 7,
                    data: vec![1, 2, 3],
                    owner,
                    executable: false,
                    rent_epoch: u64::MAX,
                },
            )
            .set_slot(42);
        let mut reads = reads(chain);
        let config = serde_json::json!({"encoding": "base64", "commitment": "processed"});
        let answer = reads
            .rpc("getMultipleAccounts", params(&[held, missing], config))
            .await
            .unwrap();
        assert_eq!(answer["context"]["slot"], 42);
        assert_eq!(answer["value"][0]["data"][0], "AQID");
        assert_eq!(answer["value"][0]["owner"], owner.to_string());
        assert_eq!(answer["value"][0]["lamports"], 7);
        assert!(answer["value"][1].is_null(), "an absent account is null");
    }

    #[tokio::test]
    async fn a_floor_above_the_answer_is_the_node_s_refusal() {
        let chain = Arc::new(MockChainClient::new());
        chain.set_slot(10);
        let config = serde_json::json!({
            "encoding": "base64", "commitment": "processed", "minContextSlot": 11
        });
        let error = reads(chain)
            .rpc(
                "getMultipleAccounts",
                params(&[Pubkey::new_unique()], config),
            )
            .await
            .unwrap_err();
        assert_eq!(error, BELOW_MIN_CONTEXT_SLOT);
    }

    #[test]
    fn only_whole_base64_processed_snapshots_are_taken() {
        let keys = [Pubkey::new_unique()];
        let base = serde_json::json!({"encoding": "base64", "commitment": "processed"});
        assert!(SnapshotRequest::of("getMultipleAccounts", &params(&keys, base.clone())).is_some());
        assert!(SnapshotRequest::of("getAccountInfo", &params(&keys, base.clone())).is_none());
        for config in [
            serde_json::json!({"encoding": "jsonParsed", "commitment": "processed"}),
            serde_json::json!({"encoding": "base64", "commitment": "finalized"}),
            serde_json::json!({"encoding": "base64", "commitment": "processed",
                "dataSlice": {"offset": 0, "length": 8}}),
        ] {
            assert!(SnapshotRequest::of("getMultipleAccounts", &params(&keys, config)).is_none());
        }
        let too_many: Vec<Pubkey> = (0..=SNAPSHOT_ACCOUNTS_MAX)
            .map(|_| Pubkey::new_unique())
            .collect();
        assert!(
            SnapshotRequest::of("getMultipleAccounts", &params(&too_many, base.clone())).is_none()
        );
        assert!(
            SnapshotRequest::of(
                "getMultipleAccounts",
                &serde_json::json!([["not a key"], base])
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn anything_else_goes_to_the_fallback() {
        let error = reads(Arc::new(MockChainClient::new()))
            .rpc("getSlot", serde_json::json!([]))
            .await
            .unwrap_err();
        assert_eq!(error, "fallback: getSlot");
    }
}
