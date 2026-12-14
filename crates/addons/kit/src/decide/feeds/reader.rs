//! The reads a feed makes: through a [`Reader`], bounded per step and
//! cached, against a [`Host`] the driver supplies (the session's RPC, or a
//! fake chain in a test).

use std::collections::BTreeMap;

use super::{Address, Feed, FeedError, RAW_BYTES_MAX, Reading};
use crate::decide::{
    market::{Session, Signature, Snapshot},
    window::Window,
};

/// The most host calls one step's reads make: a batch of accounts, a program
/// scan, an address's signatures and a transaction are one call each. A
/// dozen pools with their tick arrays, a lending market and a tape of
/// thirty transactions fit.
pub const READ_CALLS_MAX: u32 = 96;

/// The most accounts one step's reads name: twelve pools with their configs
/// and a score of tick arrays each.
pub const READ_ACCOUNTS_MAX: u32 = 600;

/// The most accounts one batch carries: the host's own limit
/// (`rpc_account_snapshot`).
pub const BATCH_ACCOUNTS_MAX: usize = 100;

/// The most accounts a list (a program scan, an owner's token accounts)
/// may answer with before it is refused as too broad: a lending market's
/// obligations number in the hundreds.
pub const LIST_ACCOUNTS_MAX: usize = 1_024;

/// The most signatures an address's list returns: the RPC's own limit.
pub const SIGNATURES_LIMIT_MAX: u16 = 1_000;

/// An account as the host read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainAccount {
    pub owner: Address,
    pub data: Vec<u8>,
}

/// Where a step's reads come from. The driver reads the session's chain;
/// a test supplies a fake one.
pub trait Host {
    /// The accounts at `addresses`, in order, and the slot they were read
    /// at; at most [`BATCH_ACCOUNTS_MAX`].
    fn accounts(
        &mut self,
        addresses: &[Address],
    ) -> Result<(u64, Vec<Option<ChainAccount>>), FeedError>;

    /// A program's accounts that match a query.
    fn program_accounts(
        &mut self,
        query: &ProgramQuery,
    ) -> Result<Vec<(Address, ChainAccount)>, FeedError>;

    /// The token accounts `owner` holds of `mint`.
    fn token_accounts(
        &mut self,
        owner: &Address,
        mint: &Address,
    ) -> Result<Vec<(Address, ChainAccount)>, FeedError>;

    /// An address's newest transactions, newest first.
    fn signatures(
        &mut self,
        address: &Address,
        limit: u16,
    ) -> Result<Vec<SignatureInfo>, FeedError>;

    /// One transaction, if the host has it.
    fn transaction(&mut self, signature: &Signature) -> Result<Option<TransactionInfo>, FeedError>;
}

/// A step's reads, as a feed makes them: bounded by [`READ_CALLS_MAX`] and
/// [`READ_ACCOUNTS_MAX`] in all, and cached, so two feeds that read one
/// account read it once.
pub struct Reader<'a> {
    host: &'a mut dyn Host,
    session: &'a Session,
    /// What the host already read for this step: the venues' views, which
    /// [`Venue`](crate::decide::watch::venue::Venue) and
    /// [`Perp`](crate::decide::watch::venue::Perp) read without a call.
    snapshot: Option<&'a Snapshot>,
    /// The step's slot: what a reading is dated by when it read no account.
    slot: u64,
    calls_left: u32,
    accounts_left: u32,
    cache: BTreeMap<Address, (u64, Option<ChainAccount>)>,
    /// The oldest slot the feed being read has seen.
    oldest: Option<u64>,
}

impl<'a> Reader<'a> {
    pub fn new(host: &'a mut dyn Host, session: &'a Session, slot: u64) -> Reader<'a> {
        Reader {
            host,
            session,
            snapshot: None,
            slot,
            calls_left: READ_CALLS_MAX,
            accounts_left: READ_ACCOUNTS_MAX,
            cache: BTreeMap::new(),
            oldest: None,
        }
    }

    /// A reader that also sees what the host read for this step.
    pub fn with_snapshot(mut self, snapshot: &'a Snapshot) -> Reader<'a> {
        self.snapshot = Some(snapshot);
        self
    }

    /// What the host read for this step, if the reader was given it.
    pub fn snapshot(&self) -> Option<&'a Snapshot> {
        self.snapshot
    }

    /// The step's slot: what an order's expiry is measured against.
    pub fn slot(&self) -> u64 {
        self.slot
    }

    /// The session: its venues, their addresses and units, and its metadata.
    pub fn session(&self) -> &Session {
        self.session
    }

    /// One feed, read and dated by the oldest slot it read at.
    pub fn reading<F: Feed>(&mut self, source: &F::Source) -> Reading<F> {
        self.oldest = None;
        let value = F::read(source, self);
        Reading {
            slot: self.oldest.take().unwrap_or(self.slot),
            value,
        }
    }

    /// The account at `address`, if there is one.
    pub fn account(&mut self, address: Address) -> Result<Option<ChainAccount>, FeedError> {
        Ok(self.accounts(&[address])?.pop().flatten())
    }

    /// The accounts at `addresses`, in order: those not read yet this step
    /// in batches of [`BATCH_ACCOUNTS_MAX`].
    pub fn accounts(
        &mut self,
        addresses: &[Address],
    ) -> Result<Vec<Option<ChainAccount>>, FeedError> {
        let mut missing: Vec<Address> = addresses
            .iter()
            .filter(|address| !self.cache.contains_key(address))
            .copied()
            .collect();
        missing.sort();
        missing.dedup();
        let needed = u32::try_from(missing.len()).map_err(|_| FeedError::OverBudget)?;
        if needed > self.accounts_left {
            return Err(FeedError::OverBudget);
        }
        for batch in missing.chunks(BATCH_ACCOUNTS_MAX) {
            self.call()?;
            let (slot, found) = self.host.accounts(batch)?;
            if found.len() != batch.len() {
                return Err(FeedError::Undecodable);
            }
            for (address, account) in batch.iter().zip(found) {
                // The host refuses an account past its limit, which is ours.
                assert!(
                    account
                        .as_ref()
                        .is_none_or(|account| account.data.len() <= RAW_BYTES_MAX)
                );
                self.cache.insert(*address, (slot, account));
            }
            self.accounts_left -= batch.len() as u32;
        }
        let mut accounts = Vec::with_capacity(addresses.len());
        for address in addresses {
            let (slot, account) = self
                .cache
                .get(address)
                .cloned()
                .expect("every address was read above");
            self.seen(slot);
            accounts.push(account);
        }
        Ok(accounts)
    }

    /// A program's accounts that match a query, in address order.
    pub fn program_accounts(
        &mut self,
        query: &ProgramQuery,
    ) -> Result<Vec<(Address, ChainAccount)>, FeedError> {
        self.call()?;
        self.listed(|host| host.program_accounts(query))
    }

    /// The token accounts `owner` holds of `mint`, in address order.
    pub fn token_accounts(
        &mut self,
        owner: &Address,
        mint: &Address,
    ) -> Result<Vec<(Address, ChainAccount)>, FeedError> {
        self.call()?;
        self.listed(|host| host.token_accounts(owner, mint))
    }

    /// An address's newest transactions, newest first, at most `limit`.
    pub fn signatures(
        &mut self,
        address: &Address,
        limit: u16,
    ) -> Result<Vec<SignatureInfo>, FeedError> {
        self.call()?;
        let mut found = self
            .host
            .signatures(address, limit.min(SIGNATURES_LIMIT_MAX))?;
        found.truncate(usize::from(limit));
        Ok(found)
    }

    /// One transaction, if the host has it.
    pub fn transaction(
        &mut self,
        signature: &Signature,
    ) -> Result<Option<TransactionInfo>, FeedError> {
        self.call()?;
        self.host.transaction(signature)
    }

    fn listed(
        &mut self,
        read: impl FnOnce(&mut dyn Host) -> Result<Vec<(Address, ChainAccount)>, FeedError>,
    ) -> Result<Vec<(Address, ChainAccount)>, FeedError> {
        let mut found = read(&mut *self.host)?;
        if found.len() > LIST_ACCOUNTS_MAX {
            return Err(FeedError::OverBudget);
        }
        found.sort_by_key(|(address, _)| *address);
        Ok(found)
    }

    fn call(&mut self) -> Result<(), FeedError> {
        if self.calls_left == 0 {
            return Err(FeedError::OverBudget);
        }
        self.calls_left -= 1;
        Ok(())
    }

    fn seen(&mut self, slot: u64) {
        self.oldest = Some(self.oldest.map_or(slot, |oldest| oldest.min(slot)));
    }
}

/// The most filters a program scan carries: a size and two byte matches
/// pick out one kind of account of one owner.
pub const FILTERS_MAX: usize = 3;

/// The most bytes one filter matches: an address.
pub const FILTER_BYTES_MAX: usize = 32;

/// A program's accounts that match every filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgramQuery {
    pub program: Address,
    pub filters: [Option<Filter>; FILTERS_MAX],
}

/// One filter of a program scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// Accounts of exactly this many bytes.
    DataSize(u64),
    /// Accounts whose bytes at `offset` are `bytes`.
    Memcmp {
        offset: u32,
        bytes: crate::decide::raw::Bytes<FILTER_BYTES_MAX>,
    },
}

/// One of an address's transactions, as its signature list names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignatureInfo {
    pub signature: Signature,
    pub slot: u64,
    /// Whether it failed.
    pub failed: bool,
}

/// The most account keys of a transaction a feed keeps: a v0 message
/// names at most 64 without lookup tables.
pub const TRANSACTION_KEYS_MAX: usize = 64;

/// A transaction: where it landed, whether it failed, and the accounts its
/// message names, the fee payer (its first signer) first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionInfo {
    pub slot: u64,
    pub failed: bool,
    pub keys: Window<Address, TRANSACTION_KEYS_MAX>,
}

impl TransactionInfo {
    /// The fee payer: the first signer.
    pub fn payer(&self) -> Option<Address> {
        self.keys.iter().next().copied()
    }
}

/// A fake chain for tests: accounts by address, lists by query, and
/// transactions by signature, all at one slot.
#[derive(Debug, Default, Clone)]
pub struct FakeHost {
    pub slot: u64,
    pub accounts: BTreeMap<Address, ChainAccount>,
    pub programs: Vec<(ProgramQuery, Vec<(Address, ChainAccount)>)>,
    pub token_accounts: BTreeMap<(Address, Address), Vec<(Address, ChainAccount)>>,
    pub signatures: BTreeMap<Address, Vec<SignatureInfo>>,
    pub transactions: Vec<(Signature, TransactionInfo)>,
    /// Every call the host answered, for a test to count.
    pub calls: u32,
}

impl Host for FakeHost {
    fn accounts(
        &mut self,
        addresses: &[Address],
    ) -> Result<(u64, Vec<Option<ChainAccount>>), FeedError> {
        self.calls += 1;
        Ok((
            self.slot,
            addresses
                .iter()
                .map(|address| self.accounts.get(address).cloned())
                .collect(),
        ))
    }

    fn program_accounts(
        &mut self,
        query: &ProgramQuery,
    ) -> Result<Vec<(Address, ChainAccount)>, FeedError> {
        self.calls += 1;
        Ok(self
            .programs
            .iter()
            .find(|(known, _)| known == query)
            .map(|(_, found)| found.clone())
            .unwrap_or_default())
    }

    fn token_accounts(
        &mut self,
        owner: &Address,
        mint: &Address,
    ) -> Result<Vec<(Address, ChainAccount)>, FeedError> {
        self.calls += 1;
        Ok(self
            .token_accounts
            .get(&(*owner, *mint))
            .cloned()
            .unwrap_or_default())
    }

    fn signatures(
        &mut self,
        address: &Address,
        limit: u16,
    ) -> Result<Vec<SignatureInfo>, FeedError> {
        self.calls += 1;
        let mut found = self.signatures.get(address).cloned().unwrap_or_default();
        found.truncate(usize::from(limit));
        Ok(found)
    }

    fn transaction(&mut self, signature: &Signature) -> Result<Option<TransactionInfo>, FeedError> {
        self.calls += 1;
        Ok(self
            .transactions
            .iter()
            .find(|(known, _)| known == signature)
            .map(|(_, info)| *info))
    }
}
