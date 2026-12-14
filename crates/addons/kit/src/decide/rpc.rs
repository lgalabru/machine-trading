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

/// The most accounts a component keeps across steps: a step reads at most
/// [`READ_ACCOUNTS_MAX`](super::feeds::READ_ACCOUNTS_MAX) (600), so a
/// steady watch is kept whole, with room for the accounts it moves on to.
pub(crate) const KEPT_ACCOUNTS_MAX: usize = 1_024;

/// The most account bytes a component keeps across steps: a sixteenth of
/// the 1 GiB a host lets a component's memory grow to, and room for sixteen
/// of the largest accounts a snapshot reads
/// ([`SNAPSHOT_ACCOUNT_BYTES_MAX`](crate::SNAPSHOT_ACCOUNT_BYTES_MAX)).
pub(crate) const KEPT_BYTES_MAX: usize = 64 * 1024 * 1024;

const _: () = assert!(KEPT_BYTES_MAX >= 16 * crate::SNAPSHOT_ACCOUNT_BYTES_MAX);

/// The session's RPC, read-only and paused at the step, and the accounts it
/// read before: what the host answers `unchanged` resolves to.
#[derive(Debug, Default)]
pub(crate) struct RpcHost {
    kept: KeptAccounts,
}

impl Host for RpcHost {
    fn accounts(
        &mut self,
        addresses: &[Address],
    ) -> Result<(u64, Vec<Option<ChainAccount>>), FeedError> {
        let asked: Vec<[u8; 32]> = addresses.iter().map(|address| address.0).collect();
        let read_at = self.kept.read_at(addresses);
        let reads = crate::account_reads(&asked, &read_at).map_err(|_| FeedError::Unavailable)?;
        let slot = reads.slot;
        let accounts = self.kept.resolve(addresses, reads)?;
        assert_eq!(accounts.len(), addresses.len(), "one answer an address");
        Ok((slot, accounts))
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
            "encoding": "json", "commitment": "confirmed", "maxSupportedTransactionVersion": 1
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

/// Accounts read on earlier steps, each with the bank it was last read at,
/// at most [`KEPT_ACCOUNTS_MAX`] of them and [`KEPT_BYTES_MAX`] in all.
/// Past either, the least recently read go first.
#[derive(Debug, Default)]
pub(crate) struct KeptAccounts {
    accounts: std::collections::HashMap<Address, Kept>,
    bytes: usize,
    /// A count of reads: each kept account's last is its place in the
    /// eviction order, the same on every run whatever the map's order.
    reads: u64,
}

#[derive(Debug)]
struct Kept {
    read_at_slot: u64,
    account: ChainAccount,
    last_read: u64,
}

impl KeptAccounts {
    /// The bank each of `addresses` was last read at, 0 for one not kept.
    pub(crate) fn read_at(&self, addresses: &[Address]) -> Vec<u64> {
        addresses
            .iter()
            .map(|address| {
                self.accounts
                    .get(address)
                    .map_or(0, |kept| kept.read_at_slot)
            })
            .collect()
    }

    /// The accounts `reads` answers for `addresses`, `unchanged` ones as
    /// they were kept; and keep what changed. An `unchanged` account the
    /// component doesn't hold is the host's error: the read is refused.
    pub(crate) fn resolve(
        &mut self,
        addresses: &[Address],
        reads: crate::AccountReads,
    ) -> Result<Vec<Option<ChainAccount>>, FeedError> {
        assert_eq!(
            addresses.len(),
            reads.accounts.len(),
            "one answer an address"
        );
        self.reads = self.reads.saturating_add(1);
        // What is unchanged is taken before anything changed is kept, so
        // keeping can't evict an account this answer still needs.
        let mut found: Vec<Option<ChainAccount>> = Vec::with_capacity(addresses.len());
        for (address, read) in addresses.iter().zip(&reads.accounts) {
            found.push(match read {
                crate::AccountRead::Absent | crate::AccountRead::Changed { .. } => None,
                crate::AccountRead::Unchanged => {
                    let kept = self
                        .accounts
                        .get_mut(address)
                        .ok_or(FeedError::Undecodable)?;
                    kept.read_at_slot = kept.read_at_slot.max(reads.slot);
                    kept.last_read = self.reads;
                    Some(kept.account.clone())
                }
            });
        }
        for ((address, read), slot) in addresses.iter().zip(reads.accounts).zip(&mut found) {
            match read {
                crate::AccountRead::Unchanged => {}
                crate::AccountRead::Absent => self.forget(address),
                crate::AccountRead::Changed { owner, data } => {
                    let account = ChainAccount {
                        owner: Address(owner),
                        data,
                    };
                    *slot = Some(account.clone());
                    self.keep(*address, reads.slot, account);
                }
            }
        }
        assert!(
            self.accounts.len() <= KEPT_ACCOUNTS_MAX,
            "kept accounts are bounded"
        );
        assert!(self.bytes <= KEPT_BYTES_MAX, "kept bytes are bounded");
        Ok(found)
    }

    fn keep(&mut self, address: Address, read_at_slot: u64, account: ChainAccount) {
        assert!(
            account.data.len() <= KEPT_BYTES_MAX,
            "an account fits what is kept"
        );
        self.forget(&address);
        while self.accounts.len() >= KEPT_ACCOUNTS_MAX
            || self.bytes + account.data.len() > KEPT_BYTES_MAX
        {
            self.evict_least_recently_read();
        }
        self.bytes += account.data.len();
        self.accounts.insert(
            address,
            Kept {
                read_at_slot,
                account,
                last_read: self.reads,
            },
        );
    }

    fn forget(&mut self, address: &Address) {
        if let Some(kept) = self.accounts.remove(address) {
            assert!(
                kept.account.data.len() <= self.bytes,
                "bytes count what is kept"
            );
            self.bytes -= kept.account.data.len();
        }
    }

    fn evict_least_recently_read(&mut self) {
        let oldest = self
            .accounts
            .iter()
            .min_by_key(|(_, kept)| kept.last_read)
            .map(|(address, _)| *address);
        let Some(oldest) = oldest else {
            unreachable!("eviction is asked only of a non-empty store");
        };
        self.forget(&oldest);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.accounts.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountRead, AccountReads};

    fn address(n: u32) -> Address {
        let mut bytes = [0u8; 32];
        bytes[..4].copy_from_slice(&n.to_le_bytes());
        Address(bytes)
    }

    fn changed(byte: u8, length: usize) -> AccountRead {
        AccountRead::Changed {
            owner: [7; 32],
            data: vec![byte; length],
        }
    }

    #[test]
    fn unchanged_is_the_bytes_read_before() {
        let mut kept = KeptAccounts::default();
        let (a, b) = (address(1), address(2));
        assert_eq!(kept.read_at(&[a, b]), [0, 0]);
        let first = AccountReads {
            slot: 10,
            accounts: vec![changed(1, 4), changed(2, 4)],
        };
        let found = kept.resolve(&[a, b], first).unwrap();
        assert_eq!(found[0].as_ref().unwrap().data, [1; 4]);
        assert_eq!(kept.read_at(&[a, b]), [10, 10]);
        let next = AccountReads {
            slot: 12,
            accounts: vec![AccountRead::Unchanged, changed(3, 2)],
        };
        let found = kept.resolve(&[a, b], next).unwrap();
        assert_eq!(
            found[0],
            Some(ChainAccount {
                owner: Address([7; 32]),
                data: vec![1; 4]
            }),
            "the bytes kept"
        );
        assert_eq!(found[1].as_ref().unwrap().data, [3; 2]);
        assert_eq!(kept.read_at(&[a, b]), [12, 12], "read again at 12");
        assert_eq!(kept.bytes, 6);
        // Closed since: forgotten, so its next read asks for it whole.
        let closed = AccountReads {
            slot: 13,
            accounts: vec![AccountRead::Absent],
        };
        assert_eq!(kept.resolve(&[a], closed).unwrap(), [None]);
        assert_eq!(kept.read_at(&[a]), [0]);
        assert_eq!(kept.bytes, 2);
    }

    #[test]
    fn unchanged_for_an_account_not_kept_is_refused() {
        let mut kept = KeptAccounts::default();
        let reads = AccountReads {
            slot: 10,
            accounts: vec![AccountRead::Unchanged],
        };
        assert_eq!(
            kept.resolve(&[address(1)], reads),
            Err(FeedError::Undecodable)
        );
    }

    #[test]
    fn the_least_recently_read_are_evicted_past_the_bound() {
        let mut kept = KeptAccounts::default();
        let first = address(0);
        let batches = (u32::try_from(KEPT_ACCOUNTS_MAX).unwrap() + 150).div_ceil(50);
        for batch in 0..batches {
            let addresses: Vec<Address> = (batch * 50..batch * 50 + 50).map(address).collect();
            let mut accounts = vec![changed(1, 8); addresses.len()];
            let mut asked = addresses.clone();
            // The first account is read again every batch: never the least
            // recently read.
            if batch > 0 {
                asked.push(first);
                accounts.push(AccountRead::Unchanged);
            }
            let reads = AccountReads {
                slot: u64::from(batch) + 1,
                accounts,
            };
            kept.resolve(&asked, reads).unwrap();
            assert!(kept.len() <= KEPT_ACCOUNTS_MAX);
        }
        assert_eq!(kept.len(), KEPT_ACCOUNTS_MAX);
        assert_eq!(kept.bytes, 8 * KEPT_ACCOUNTS_MAX);
        assert_ne!(kept.read_at(&[first]), [0], "kept: read every batch");
        assert_eq!(
            kept.read_at(&[address(1)]),
            [0],
            "evicted: read once, first"
        );
        assert_ne!(kept.read_at(&[address(batches * 50 - 1)]), [0]);
    }

    #[test]
    fn kept_bytes_are_bounded() {
        let mut kept = KeptAccounts::default();
        let largest = crate::SNAPSHOT_ACCOUNT_BYTES_MAX;
        for n in 0..=(KEPT_BYTES_MAX / largest) as u32 {
            let reads = AccountReads {
                slot: 1,
                accounts: vec![changed(1, largest)],
            };
            kept.resolve(&[address(n)], reads).unwrap();
        }
        assert_eq!(kept.bytes, KEPT_BYTES_MAX);
        assert_eq!(kept.len(), KEPT_BYTES_MAX / largest);
        assert_eq!(kept.read_at(&[address(0)]), [0], "the oldest went");
    }
}
