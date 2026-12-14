//! Recovery evidence binds a finalized exit to a later finalized venue view.
use std::time::Duration;

use base64::Engine;
use phoenix_rise::ix::hawkeye::{HawkeyeReturnData, decode_hawkeye_return_data};
use solana_commitment_config::CommitmentConfig;
use solana_rpc_client::nonblocking::rpc_client::RpcClient;
use solana_rpc_client_api::config::RpcSimulateTransactionConfig;
use solana_transaction::{Signature, versioned::VersionedTransaction};
use solana_transaction_status_client_types::UiReturnDataEncoding;

use super::PhoenixTrader;

/// Position and order absence at one finalized bank. This is scoped to the
/// trader's market, not proof that its entire cross-margin portfolio is flat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryEvidence {
    pub signature: Signature,
    pub finalized_slot: u64,
    pub observed_slot: u64,
    pub asset_id: u32,
    pub base_lots: i64,
    pub has_position_or_orders: bool,
}
impl RecoveryEvidence {
    pub fn require_flat(&self) -> Result<(), String> {
        if self.finalized_slot == 0 || self.observed_slot < self.finalized_slot {
            return Err("recovery observation predates finalized exit".into());
        }
        if self.base_lots != 0 || self.has_position_or_orders {
            return Err("venue still reports a position or orders".into());
        }
        Ok(())
    }
}

impl PhoenixTrader {
    pub async fn recovery_after(&self, signature: Signature) -> Result<RecoveryEvidence, String> {
        // Finality normally takes dozens of slots. Bound both polling and all
        // network calls within the host's existing 120-second exit deadline.
        tokio::time::timeout(Duration::from_secs(80), self.recovery_inner(signature))
            .await
            .map_err(|_| "recovery evidence deadline; outcome unknown".to_string())?
    }

    async fn recovery_inner(&self, signature: Signature) -> Result<RecoveryEvidence, String> {
        // 160 polls at 500 ms bound an otherwise healthy reader with no receipt.
        for _ in 0..160 {
            if let Some(receipt) = self
                .chain
                .finalized_transaction(&signature)
                .await
                .map_err(|e| e.to_string())?
            {
                if receipt.signature != signature
                    || receipt.account_keys.first() != Some(&self.authority)
                    || receipt.error.is_some()
                    || receipt.slot == 0
                {
                    return Err("invalid finalized recovery receipt".into());
                }
                return self.recovery_view(signature, receipt.slot).await;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err("finalized recovery receipt unavailable".into())
    }

    async fn recovery_view(
        &self,
        signature: Signature,
        finalized_slot: u64,
    ) -> Result<RecoveryEvidence, String> {
        let instructions = self
            .exchange
            .tx()
            .build_hawkeye_view_margin_for_asset(self.authority, 0, 0, self.market.asset_id)
            .map_err(|e| e.to_string())?;
        if instructions.len() != 1 {
            return Err("unexpected recovery view instruction count".into());
        }
        let program = instructions[0].program_id;
        // v1, with the compute a legacy transaction would get by default;
        // unsigned: the node replaces its blockhash and skips signatures.
        let message = mtx_addon_kit::solana::chain::compile_message(
            &self.authority,
            &instructions,
            &[],
            solana_transaction::Hash::default(),
        )
        .map_err(|e| e.to_string())?;
        let transaction = VersionedTransaction {
            signatures: vec![
                Signature::default();
                usize::from(message.header().num_required_signatures)
            ],
            message,
        };
        let rpc = RpcClient::new_with_timeout(self.rpc_url.clone(), Duration::from_secs(5));
        let response = rpc
            .simulate_transaction_with_config(
                &transaction,
                RpcSimulateTransactionConfig {
                    sig_verify: false,
                    replace_recent_blockhash: true,
                    commitment: Some(CommitmentConfig::finalized()),
                    min_context_slot: Some(finalized_slot),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        if response.value.err.is_some() || response.context.slot < finalized_slot {
            return Err("recovery view failed or stale".into());
        }
        let returned = response
            .value
            .return_data
            .ok_or("recovery view missing return data")?;
        // ViewAssetReturn is fixed size. Refuse oversized or foreign return data.
        if returned.program_id != program.to_string()
            || returned.data.1 != UiReturnDataEncoding::Base64
            || returned.data.0.len() > 512
        {
            return Err("invalid recovery view provenance or size".into());
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(returned.data.0)
            .map_err(|e| e.to_string())?;
        let HawkeyeReturnData::Asset(asset) =
            decode_hawkeye_return_data(&bytes).map_err(|e| e.to_string())?
        else {
            return Err("wrong recovery view kind".into());
        };
        if asset.asset_id != self.market.asset_id
            || asset.has_position_or_orders > 1
            || asset.version != phoenix_rise::ix::hawkeye::HAWKEYE_RETURN_VERSION
        {
            return Err("recovery asset mismatch or invalid presence flag".into());
        }
        Ok(RecoveryEvidence {
            signature,
            finalized_slot,
            observed_slot: response.context.slot,
            asset_id: asset.asset_id,
            base_lots: asset.base_lots,
            has_position_or_orders: asset.has_position_or_orders != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_finalized_order_free_flat_evidence_proves_recovery() {
        let valid = RecoveryEvidence {
            signature: Signature::default(),
            finalized_slot: 10,
            observed_slot: 11,
            asset_id: 1,
            base_lots: 0,
            has_position_or_orders: false,
        };
        assert!(valid.require_flat().is_ok());
        for invalid in [
            RecoveryEvidence {
                observed_slot: 9,
                ..valid.clone()
            },
            RecoveryEvidence {
                finalized_slot: 0,
                ..valid.clone()
            },
            RecoveryEvidence {
                base_lots: 1,
                ..valid.clone()
            },
            RecoveryEvidence {
                base_lots: -1,
                ..valid.clone()
            },
            RecoveryEvidence {
                has_position_or_orders: true,
                ..valid.clone()
            },
        ] {
            assert!(invalid.require_flat().is_err());
        }
    }
}

#[cfg(test)]
mod rpc_tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::Arc,
    };

    use phoenix_rise::ix::hawkeye::ViewAssetReturn;

    use super::*;

    #[tokio::test]
    async fn finalized_view_request_binds_bank_asset_and_return_program() {
        // A local fake RPC checks the actual request and returns the SDK wire layout.
        for stale in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../snapshots/phoenix-spcx-2026-10-29/exchange.json");
            let exchange = Arc::new(super::super::super::PhoenixExchange::load(&path).unwrap());
            let trader =
                PhoenixTrader::new(exchange, "SPCX", solana_pubkey::Pubkey::new_unique(), url)
                    .unwrap();
            let asset_id = trader.market.asset_id;
            let program = trader
                .exchange
                .tx()
                .build_hawkeye_view_margin_for_asset(trader.authority, 0, 0, asset_id)
                .unwrap()[0]
                .program_id;
            listener.set_nonblocking(true).unwrap();
            let server = std::thread::spawn(move || {
                let mut accepted = None;
                for _ in 0..500 {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            accepted = Some(stream);
                            break;
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10))
                        }
                        Err(error) => panic!("fake RPC accept: {error}"),
                    }
                }
                let mut stream = accepted.expect("client connected within five seconds");
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                for _ in 0..32 {
                    let mut buffer = [0_u8; 1024];
                    let count = stream.read(&mut buffer).unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                    assert!(bytes.len() <= 8192);
                    if let Some(at) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..at]).to_ascii_lowercase();
                        let length: usize = headers
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length: "))
                            .unwrap()
                            .parse()
                            .unwrap();
                        if bytes.len() >= at + 4 + length {
                            break;
                        }
                    }
                }
                let at = bytes.windows(4).position(|v| v == b"\r\n\r\n").unwrap() + 4;
                let request: serde_json::Value = serde_json::from_slice(&bytes[at..]).unwrap();
                assert_eq!(request["method"], "simulateTransaction");
                assert_eq!(request["params"][1]["commitment"], "finalized");
                assert_eq!(request["params"][1]["minContextSlot"], 100);
                let asset = ViewAssetReturn {
                    magic: phoenix_rise::ix::sha2_const(b"return:phoenix_hawkeye_asset"),
                    asset_id,
                    version: 1,
                    ..Default::default()
                };
                let encoded =
                    base64::engine::general_purpose::STANDARD.encode(bytemuck::bytes_of(&asset));
                let body = serde_json::json!({"jsonrpc":"2.0","id":request["id"],"result":{
                    "context":{"slot":if stale {99} else {101}},"value":{"err":null,"logs":[],"accounts":null,"unitsConsumed":1,
                    "returnData":{"programId":program.to_string(),"data":[encoded,"base64"]}}
                }}).to_string();
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
            });
            let evidence = trader.recovery_view(Signature::default(), 100).await;
            server.join().unwrap();
            if stale {
                assert!(evidence.is_err());
            } else {
                evidence.unwrap().require_flat().unwrap();
            }
        }
    }
}
