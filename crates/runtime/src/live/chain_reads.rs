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
//!
//! A component on `mtx:strategy@0.6.0` reads them through `accounts`
//! instead, as bytes: no JSON, no base64. An account the cache answers and
//! hasn't seen written since the bank the component last read it at is
//! answered `unchanged`, and not copied at all.

use std::sync::Arc;

use base64::Engine as _;
use mtx_kit::{
    AccountRead, AccountReads,
    chain::{ChainClient, client::SNAPSHOT_ACCOUNTS_MAX},
};
use solana_account::Account;
use solana_pubkey::Pubkey;

use super::cached_reads::{CachedReads, WrittenSnapshot};
use crate::host::Reads;

// The kit bounds a strategy's account read by the chain client's own limit.
const _: () = assert!(mtx_kit::ACCOUNT_READS_MAX == SNAPSHOT_ACCOUNTS_MAX);

/// The error text a node gives a read below its `minContextSlot`: the
/// floor's retry ([`super::pooldesk::FreshComponentReads`]) waits on it.
pub const BELOW_MIN_CONTEXT_SLOT: &str = "Minimum context slot has not been reached";

/// Answers account snapshots from `chain`, the rest from `fallback`.
pub struct ChainReads {
    pub chain: Arc<CachedReads>,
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

    async fn accounts(
        &mut self,
        keys: &[Pubkey],
        read_at: &[u64],
        min_context_slot: u64,
    ) -> Result<AccountReads, String> {
        assert_eq!(keys.len(), read_at.len(), "one read slot a key");
        let snapshot = self
            .chain
            .written_snapshot(keys)
            .await
            .map_err(|error| error.to_string())?;
        assert_eq!(snapshot.accounts.len(), keys.len(), "one answer a key");
        if snapshot.slot < min_context_slot {
            return Err(BELOW_MIN_CONTEXT_SLOT.into());
        }
        Ok(account_reads(snapshot, read_at))
    }
}

/// `snapshot` as a reader who last read each account at `read_at` sees it:
/// unchanged where the cache says so, every other account whole.
fn account_reads(snapshot: WrittenSnapshot, read_at: &[u64]) -> AccountReads {
    assert_eq!(
        snapshot.accounts.len(),
        read_at.len(),
        "one read slot a key"
    );
    let written_slots = snapshot.written_slots.as_deref();
    let accounts = snapshot
        .accounts
        .into_iter()
        .enumerate()
        .map(|(at, account)| match account {
            None => AccountRead::Absent,
            Some(account) => {
                let written_slot = written_slots.map(|slots| slots[at]);
                if is_unchanged(written_slot, read_at[at], snapshot.slot) {
                    AccountRead::Unchanged
                } else {
                    AccountRead::Changed {
                        owner: account.owner.to_bytes(),
                        // The cache's bytes are copied; the node's moved.
                        data: Arc::unwrap_or_clone(account.data),
                    }
                }
            }
        })
        .collect();
    AccountReads {
        slot: snapshot.slot,
        accounts,
    }
}

/// Whether an account last written at `written_slot` (none: the node
/// answered, which doesn't say) is unchanged for a reader who read it at
/// `read_at_slot` (0: never), at the bank of `bank_slot`. A reader's bank
/// past this one is one this answer can't speak for. A write in the very
/// slot the reader read at counts as a change: the reader's copy may have
/// been the node's answer for another fork's block of that slot, which the
/// feed's write then replaced. Sending it once more is cheap; a wrong
/// `unchanged` would price a pool on bytes the bank doesn't hold.
fn is_unchanged(written_slot: Option<u64>, read_at_slot: u64, bank_slot: u64) -> bool {
    let Some(written_slot) = written_slot else {
        return false;
    };
    if read_at_slot == 0 || read_at_slot > bank_slot {
        return false;
    }
    assert!(written_slot <= bank_slot, "a bank holds no later write");
    written_slot < read_at_slot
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
    use crate::live::feed::{AccountCache, FeedReceiver, Watch, channel};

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

    /// Reads over the plugin's cache, read through to `node`.
    struct Fixture {
        reads: ChainReads,
        cache: Arc<std::sync::Mutex<AccountCache>>,
        watch: Arc<Watch>,
        receiver: FeedReceiver,
    }

    fn fixture(node: Arc<MockChainClient>) -> Fixture {
        let watch = Arc::new(Watch::new([]));
        let (_sender, receiver) = channel(watch.clone());
        let cache = Arc::new(std::sync::Mutex::new(AccountCache::default()));
        let chain = CachedReads::new(
            cache.clone(),
            watch.clone(),
            receiver.progress(),
            node,
            mtx_kit::chain::FreshReads::new(),
        );
        Fixture {
            reads: ChainReads {
                chain: Arc::new(chain),
                fallback: Box::new(Refuses),
            },
            cache,
            watch,
            receiver,
        }
    }

    fn reads(node: Arc<MockChainClient>) -> ChainReads {
        fixture(node).reads
    }

    /// A watched account the feed wrote at `slot`: `lamports` 0 is closed.
    fn written(f: &Fixture, key: Pubkey, slot: u64, lamports: u64, byte: u8) {
        f.watch
            .add(key.to_bytes(), crate::live::feed::Holder::Strategy)
            .unwrap();
        f.cache.lock().unwrap().apply(mtx_core::feed::AccountWrite {
            slot,
            address: key.to_bytes(),
            owner: [7; 32],
            lamports,
            data: vec![byte; 4],
            write_version: 1,
        });
    }

    fn changed(byte: u8) -> AccountRead {
        AccountRead::Changed {
            owner: [7; 32],
            data: vec![byte; 4],
        }
    }

    #[tokio::test]
    async fn the_cache_answers_unchanged_only_what_wasnt_written_since_the_read() {
        let mut f = fixture(Arc::new(MockChainClient::new()));
        let (held, older, closed) = (
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            Pubkey::new_unique(),
        );
        f.receiver.slot_processed(100);
        written(&f, held, 100, 5, 1);
        written(&f, older, 90, 5, 2);
        written(&f, closed, 95, 0, 3);
        let keys = [held, older, closed];
        let answer = f.reads.accounts(&keys, &[100, 0, 99], 0).await.unwrap();
        assert_eq!(answer.slot, 100);
        assert_eq!(
            answer.accounts,
            [changed(1), changed(2), AccountRead::Absent],
            "written in the slot read: whole; never read: whole; closed: absent"
        );
        written(&f, held, 101, 5, 4);
        f.receiver.slot_processed(101);
        let answer = f.reads.accounts(&keys, &[100, 100, 100], 0).await.unwrap();
        assert_eq!(
            answer.accounts,
            [changed(4), AccountRead::Unchanged, AccountRead::Absent]
        );
        // A read said to be from a bank past this one: whole.
        let answer = f.reads.accounts(&[older], &[102], 0).await.unwrap();
        assert_eq!(answer.accounts, [changed(2)]);
        assert!(answer.check(&[102]).is_ok());
    }

    #[tokio::test]
    async fn the_node_s_snapshot_is_never_answered_unchanged() {
        let node = Arc::new(MockChainClient::new());
        let (held, unknown) = (Pubkey::new_unique(), Pubkey::new_unique());
        let account = Account {
            lamports: 1,
            data: vec![9; 4],
            owner: Pubkey::new_from_array([7; 32]),
            executable: false,
            rent_epoch: u64::MAX,
        };
        node.set_account(held, account.clone())
            .set_account(unknown, account)
            .set_slot(103);
        let mut f = fixture(node);
        f.receiver.slot_processed(100);
        written(&f, held, 90, 5, 1);
        // One account the cache doesn't hold: the node's bank, whole, even
        // for the one the cache would call unchanged.
        let answer = f
            .reads
            .accounts(&[held, unknown], &[100, 100], 0)
            .await
            .unwrap();
        assert_eq!(answer.slot, 103);
        assert_eq!(answer.accounts, [changed(9), changed(9)]);
        let floor = f.reads.accounts(&[held, unknown], &[0, 0], 104).await;
        assert_eq!(floor.unwrap_err(), BELOW_MIN_CONTEXT_SLOT);
    }

    #[test]
    fn unchanged_needs_the_cache_a_read_and_no_later_write() {
        assert!(is_unchanged(Some(90), 100, 100));
        assert!(
            !is_unchanged(Some(100), 100, 105),
            "written in the slot read"
        );
        assert!(is_unchanged(Some(99), 100, 105));
        assert!(!is_unchanged(None, 100, 100), "the node doesn't say");
        assert!(!is_unchanged(Some(90), 0, 100), "never read");
        assert!(!is_unchanged(Some(101), 100, 101), "written since");
        assert!(!is_unchanged(Some(90), 101, 100), "read past this bank");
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
