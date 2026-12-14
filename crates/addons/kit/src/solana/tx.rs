//! Blocking RPC clients, for callers without an async runtime at hand (the
//! grader's chain setup, a bot's own sends): the chain layer's
//! [`ChainClient`](crate::solana::chain::ChainClient) is the async one.

use solana_commitment_config::CommitmentConfig;
use solana_rpc_client::rpc_client::RpcClient;

/// An RPC client that waits for `confirmed`, not the default `finalized`,
/// which on a surfnet costs ~8s per transaction.
pub fn rpc_client(url: impl Into<String>) -> RpcClient {
    RpcClient::new_with_commitment(url.into(), CommitmentConfig::confirmed())
}

/// [`rpc_client`] whose requests may take up to `timeout` (the default is
/// 30 s): for a caller that would rather wait out a starved server than
/// treat a slow answer as a failure.
pub fn rpc_client_with_timeout(url: impl Into<String>, timeout: std::time::Duration) -> RpcClient {
    RpcClient::new_with_timeout_and_commitment(url.into(), timeout, CommitmentConfig::confirmed())
}
