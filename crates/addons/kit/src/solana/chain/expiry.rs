//! Bounded, finalized ancestry evidence for a recent-blockhash transaction.
//! A missing receipt alone never proves that a transaction did not land.
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use solana_transaction::{Hash, Signature};

/// Two recent-blockhash windows plus room for an operator-selected end block.
pub const BLOCKS_MAX: usize = 512;
/// The fewest blocks a proof's end must sit above the blockhash's: the
/// blocks at heights `h + 1` through `h + 151` are every block that can
/// include a transaction signed on the blockhash of the block at height `h`
/// (`mtx_core::blockhash::last_valid_block_height`, from Agave's
/// `BlockhashQueue::is_hash_index_valid` with `MAX_PROCESSING_AGE`, and the
/// processing bank's newest entry being its parent's). A scan that covers
/// them all without the signature proves it can never land.
const EXPIRY_AGE_MIN: u64 = mtx_core::blockhash::PROCESSING_AGE_BLOCKS + 1;
/// Signature-only blocks fit comfortably below this bound, including large blocks.
const RESPONSE_BYTES_MAX: usize = 4 * 1024 * 1024;
const SIGNATURES_MAX: usize = 32_768;

#[derive(Clone, Debug)]
pub struct Block {
    pub blockhash: Hash,
    pub previous_blockhash: Hash,
    pub parent_slot: u64,
    pub block_height: u64,
    pub signatures: Vec<Signature>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    pub signature: Signature,
    pub recent_blockhash: Hash,
    pub origin_slot: u64,
    pub origin_height: u64,
    pub end_slot: u64,
    pub end_height: u64,
    pub end_blockhash: Hash,
    pub blocks_checked: u32,
}
impl Proof {
    pub fn validate(&self) -> Result<(), String> {
        let age = self
            .end_height
            .checked_sub(self.origin_height)
            .ok_or("expiry height order")?;
        if age < EXPIRY_AGE_MIN
            || self.end_slot <= self.origin_slot
            || Some(u64::from(self.blocks_checked)) != age.checked_add(1)
            || self.blocks_checked as usize > BLOCKS_MAX
        {
            return Err("invalid expiry evidence bounds".into());
        }
        Ok(())
    }
}

#[async_trait]
pub trait Reader: Send + Sync {
    async fn finalized_block(&self, slot: u64) -> Result<Block, String>;
    /// The newest finalized slot: always a produced block, so a proof may end
    /// there. Readers without it can still prove from an operator's end slot.
    async fn finalized_slot(&self) -> Result<u64, String> {
        Err("finalized slot unsupported by this expiry reader".into())
    }
}

/// Scan one canonical finalized parent chain. Never infer missing blocks from
/// skipped slots: follow parent links and verify both heights and hashes.
pub async fn prove(
    reader: &dyn Reader,
    signature: Signature,
    recent_blockhash: Hash,
    end_slot: u64,
) -> Result<Proof, String> {
    let mut slot = end_slot;
    let mut child: Option<Block> = None;
    let mut end: Option<(u64, Hash)> = None;
    for index in 0..BLOCKS_MAX {
        let block = reader.finalized_block(slot).await?;
        if block.parent_slot >= slot || block.signatures.len() > SIGNATURES_MAX {
            return Err("invalid finalized block bounds".into());
        }
        if let Some(child) = &child
            && (child.previous_blockhash != block.blockhash
                || block.block_height.checked_add(1) != Some(child.block_height))
        {
            return Err("finalized ancestry is incomplete or inconsistent".into());
        }
        if block.signatures.contains(&signature) {
            return Err("transaction landed; reconcile its receipt".into());
        }
        let (end_height, end_blockhash) = *end.get_or_insert((block.block_height, block.blockhash));
        if block.blockhash == recent_blockhash {
            let proof = Proof {
                signature,
                recent_blockhash,
                origin_slot: slot,
                origin_height: block.block_height,
                end_slot,
                end_height,
                end_blockhash,
                blocks_checked: u32::try_from(index + 1).expect("bounded block count"),
            };
            proof.validate()?;
            return Ok(proof);
        }
        slot = block.parent_slot;
        child = Some(block);
    }
    Err("recent blockhash not found within finalized ancestry bound".into())
}

/// An operator's recovery paces itself to five history calls a second: it
/// may run against a shared, rate-limited archive.
const OPERATOR_PACE: Duration = Duration::from_millis(200);

/// History-capable RPC reader. Errors deliberately omit the credential-bearing URL.
pub struct RpcReader {
    client: reqwest::Client,
    url: String,
    pace: Duration,
}
impl RpcReader {
    pub fn new(url: String) -> Result<Self, String> {
        Self::with_pace(url, OPERATOR_PACE)
    }

    /// As [`RpcReader::new`], waiting `pace` before each block request.
    pub fn with_pace(url: String, pace: Duration) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "expiry HTTP client initialization failed")?;
        Ok(Self { client, url, pace })
    }

    async fn call(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let mut response = self
            .client
            .post(&self.url)
            .json(
                &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
            )
            .send()
            .await
            .map_err(|_| "expiry evidence request failed")?;
        if !response.status().is_success() {
            return Err("expiry evidence HTTP failure".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "expiry evidence body failed")?
        {
            if chunk.len() > RESPONSE_BYTES_MAX.saturating_sub(bytes.len()) {
                return Err("expiry evidence body exceeds bound".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| "invalid expiry evidence JSON")?;
        if value.get("error").is_some() {
            return Err("expiry evidence RPC refused".into());
        }
        value
            .get("result")
            .cloned()
            .ok_or_else(|| "missing expiry evidence result".into())
    }
}
#[async_trait]
impl Reader for RpcReader {
    async fn finalized_block(&self, slot: u64) -> Result<Block, String> {
        tokio::time::sleep(self.pace).await;
        let result = self
            .call(
                "getBlock",
                serde_json::json!([slot, {
                    "commitment": "finalized", "transactionDetails": "signatures", "rewards": false,
                    "maxSupportedTransactionVersion": 0
                }]),
            )
            .await?;
        let wire: WireBlock = serde_json::from_value(result)
            .map_err(|_| "missing or invalid finalized block evidence")?;
        wire.decode()
    }

    async fn finalized_slot(&self) -> Result<u64, String> {
        let result = self
            .call("getSlot", serde_json::json!([{"commitment": "finalized"}]))
            .await?;
        result
            .as_u64()
            .ok_or_else(|| "invalid finalized slot".into())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireBlock {
    blockhash: String,
    previous_blockhash: String,
    parent_slot: u64,
    block_height: u64,
    signatures: Vec<String>,
}
impl WireBlock {
    fn decode(self) -> Result<Block, String> {
        if self.signatures.len() > SIGNATURES_MAX {
            return Err("block signature count exceeds bound".into());
        }
        Ok(Block {
            blockhash: self.blockhash.parse().map_err(|_| "invalid blockhash")?,
            previous_blockhash: self
                .previous_blockhash
                .parse()
                .map_err(|_| "invalid parent blockhash")?,
            parent_slot: self.parent_slot,
            block_height: self.block_height,
            signatures: self
                .signatures
                .into_iter()
                .map(|s| s.parse().map_err(|_| "invalid block signature".into()))
                .collect::<Result<_, String>>()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Chain {
        corrupt: u8,
    }
    fn hash(height: u64) -> Hash {
        let mut bytes = [1; 32];
        bytes[..8].copy_from_slice(&height.to_le_bytes());
        Hash::new_from_array(bytes)
    }
    #[async_trait]
    impl Reader for Chain {
        async fn finalized_block(&self, slot: u64) -> Result<Block, String> {
            let height = slot / 2;
            if self.corrupt == 1 && height == 200 {
                return Err("missing archive block".into());
            }
            let mut block = Block {
                blockhash: hash(height),
                previous_blockhash: hash(height - 1),
                parent_slot: slot - 2,
                block_height: height,
                signatures: vec![],
            };
            if height == 200 {
                match self.corrupt {
                    2 => block.previous_blockhash = hash(1),
                    3 => block.block_height += 1,
                    4 => block.signatures.push(Signature::default()),
                    5 => block.parent_slot = slot,
                    0 | 1 => {}
                    _ => unreachable!("test corruption enumerated"),
                }
            }
            Ok(block)
        }
    }
    #[tokio::test]
    async fn complete_chain_proves_absence_across_skipped_slots() {
        let proof = prove(&Chain { corrupt: 0 }, Signature::default(), hash(100), 800)
            .await
            .unwrap();
        assert_eq!(proof.blocks_checked, 301);
        assert_eq!(proof.origin_slot, 200);
        let roundtrip: Proof =
            serde_json::from_slice(&serde_json::to_vec(&proof).unwrap()).unwrap();
        assert_eq!(proof, roundtrip);
    }
    #[tokio::test]
    async fn the_end_just_past_the_last_valid_height_proves_absence() {
        // Block 249's blockhash: blocks 250 to 400 may include it; an end at
        // height 400 (slot 800) covers them all.
        let proof = prove(&Chain { corrupt: 0 }, Signature::default(), hash(249), 800)
            .await
            .unwrap();
        assert_eq!(proof.end_height - proof.origin_height, 151);
        assert_eq!(
            mtx_core::blockhash::last_valid_block_height(proof.origin_height),
            proof.end_height
        );
    }
    #[tokio::test]
    async fn incomplete_inconsistent_or_landed_evidence_never_releases() {
        for corrupt in 1..=5 {
            assert!(
                prove(&Chain { corrupt }, Signature::default(), hash(100), 800)
                    .await
                    .is_err()
            );
        }
        // The end, at height 400, is only 150 blocks above the blockhash of
        // block 250: block 401 could still include its transaction.
        assert!(
            prove(&Chain { corrupt: 0 }, Signature::default(), hash(250), 800)
                .await
                .is_err()
        );
        assert!(
            prove(&Chain { corrupt: 0 }, Signature::default(), hash(1), 1400)
                .await
                .is_err()
        );
    }
    #[test]
    fn rpc_base58_values_are_decoded_without_assuming_serde_wire_layout() {
        let block: WireBlock = serde_json::from_value(serde_json::json!({
            "blockhash": hash(2).to_string(), "previousBlockhash": hash(1).to_string(),
            "blockHeight": 2, "parentSlot": 1, "signatures": [Signature::default().to_string()]
        }))
        .unwrap();
        let decoded = block.decode().unwrap();
        assert_eq!(decoded.blockhash, hash(2));
        assert_eq!(decoded.signatures, [Signature::default()]);
    }
}
