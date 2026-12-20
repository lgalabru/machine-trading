//! Account reads from the runtime's own cache, read through to the node.
//!
//! A reactive desk reads a token's pools, vaults and tick or bin arrays at
//! every trigger. Over the node's RPC that is several sequential HTTP round
//! trips, about 1.7 ms a decision measured on mainnet in December 2026,
//! for accounts the plugin already sees written. [`CachedReads`] answers
//! from the feed's [`AccountCache`] instead, and reads an account the cache
//! doesn't hold through to the node once, keeps the answer at the slot the
//! node read it at, and watches the account so the feed keeps it current.
//!
//! The cache holds every write up to the newest processed slot, and the writes
//! of the slot replaying now as they arrive. Only the first are served: an
//! account written in a slot not yet processed is read through, so a read is
//! the state at the processed slot, a slot the node's processed bank has
//! reached too. A read raises the shared [`FreshReads`] floor to that slot,
//! as an RPC read does with its context slot; raising it past what the node
//! can answer would make every later RPC read wait and fail.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use mtx_kit::chain::{
    ChainClient, ChainError, ChosenBlockhash, FreshReads, SimulationOutcome, TransactionSummary,
    client::AccountSnapshot, tx::SubmissionContext,
};
use solana_account::Account;
use solana_pubkey::Pubkey;
use solana_rpc_client_api::filter::RpcFilterType;
use solana_transaction::{Hash, Signature, versioned::VersionedTransaction};

use mtx_core::control::{AccountRole, ReadMiss};

use super::feed::{AccountCache, CachedAccount, FeedProgress, Holder, Watch};

/// The clock sysvar: an adaptive-fee pool's fee and a pool's open time read
/// its timestamp.
const CLOCK: Pubkey = solana_pubkey::pubkey!("SysvarC1ock11111111111111111111111111111111");

/// Why a hot assembly read through, and the kind of account that made it
/// when one did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Miss {
    pub reason: ReadMiss,
    pub role: Option<AccountRole>,
}

impl Miss {
    fn of(reason: ReadMiss) -> Self {
        Self { reason, role: None }
    }
}

/// The bank's clock timestamp when the cache holds it: `None` sends the
/// caller to the wall clock.
fn clock_timestamp_s(clock: Option<&Lookup>) -> Option<u64> {
    let Some(Lookup::Held(held)) = clock else {
        return None;
    };
    let bytes = held.data.get(32..40)?.try_into().ok()?;
    u64::try_from(i64::from_le_bytes(bytes)).ok()
}

/// Accounts this client added to the watch set at most. A desk's watched
/// pools each need about a dozen more accounts than themselves (vaults,
/// arrays, configs, mints, an oracle or extension, and the arrays read
/// ahead): 433 pools on a mainnet node on 2026-12-20 needed more than the
/// 4,096 this was, and evicting the oldest sent a trigger's reads to the
/// node for accounts it had read minutes before. Three quarters of the
/// watch set's 16,384 leaves the rest to the configured markets and the
/// discovered pools. Past it, the oldest added is unwatched first; it is
/// read through again if asked.
pub const ADOPTED_MAX: usize = 3 * super::feed::WATCHED_ADDRESSES_MAX / 4;
/// Accounts one warm-up reads through at most: one batched node read, a
/// few per watched pool.
pub const WARM_KEYS_MAX: usize = 64;

/// What the cache says of one account at the processed slot.
#[derive(Debug, Clone)]
enum Lookup {
    /// Its latest write, at or before the processed slot, its bytes shared
    /// with the cache.
    Held(CachedAccount),
    /// Known not to exist: closed, or answered absent and watched since.
    Absent,
    /// Not held, not watched, or written past the processed slot: which,
    /// for the desk's counters.
    Unknown(ReadMiss),
}

impl Lookup {
    fn is_known(&self) -> bool {
        !matches!(self, Lookup::Unknown(_))
    }

    /// The account as a read answers it, its bytes copied. Only for a known
    /// lookup.
    fn known(self) -> Option<Account> {
        match self {
            Lookup::Held(held) => Some(Account {
                lamports: held.lamports,
                data: held.data.as_ref().clone(),
                owner: Pubkey::new_from_array(held.owner),
                executable: false,
                rent_epoch: u64::MAX,
            }),
            Lookup::Absent => None,
            Lookup::Unknown(_) => {
                unreachable!("an unknown account is read through, not answered")
            }
        }
    }
}

/// An account of a [`WrittenSnapshot`], its bytes shared with the cache
/// when the cache answered.
#[derive(Debug, Clone)]
pub struct WrittenAccount {
    pub owner: Pubkey,
    pub data: Arc<Vec<u8>>,
}

/// A snapshot of one bank, as [`ChainClient::account_snapshot`] answers it,
/// and, when the cache answered it, the slot of each account's latest write:
/// what tells a reader that an account it read before is unchanged.
#[derive(Debug)]
pub struct WrittenSnapshot {
    pub slot: u64,
    pub accounts: Vec<Option<WrittenAccount>>,
    /// One a key when the cache answered (0 for an absent account), none
    /// when the node did: the node doesn't say when an account was written.
    pub written_slots: Option<Vec<u64>>,
}

/// A [`ChainClient`] that reads accounts from the runtime's cache and
/// everything else from `inner`.
pub struct CachedReads {
    cache: Arc<Mutex<AccountCache>>,
    watch: Arc<Watch>,
    progress: FeedProgress,
    inner: Arc<dyn ChainClient>,
    fresh: FreshReads,
    /// The addresses this client added to the watch set, oldest first.
    adopted: Mutex<VecDeque<[u8; 32]>>,
}

impl CachedReads {
    pub fn new(
        cache: Arc<Mutex<AccountCache>>,
        watch: Arc<Watch>,
        progress: FeedProgress,
        inner: Arc<dyn ChainClient>,
        fresh: FreshReads,
    ) -> Self {
        Self {
            cache,
            watch,
            progress,
            inner,
            fresh,
            adopted: Mutex::new(VecDeque::with_capacity(ADOPTED_MAX)),
        }
    }

    /// `keys` from the cache, `None` for each it doesn't hold, holds closed
    /// or holds from a slot not yet processed, with the processed slot they stand
    /// at. Served only while
    /// the feed is caught up: a dropped event or a backlog leaves the cache
    /// behind the node, and then everything is read through.
    fn cached(&self, keys: &[Pubkey]) -> (Vec<Lookup>, u64) {
        let caught_up = self.progress.dropped() == 0 && self.progress.slots_behind() == 0;
        let processed = self.progress.newest_processed_slot();
        let behind = Lookup::Unknown(ReadMiss::FeedBehind);
        if !caught_up || processed == 0 || processed < self.fresh.floor() {
            return (vec![behind; keys.len()], 0);
        }
        // Poisoned: the feed's thread panicked holding it; read through.
        let Ok(cache) = self.cache.lock() else {
            return (vec![behind; keys.len()], 0);
        };
        // Only a watched account is kept current: one no longer watched (a
        // discovered pool evicted, an adoption past the bound) keeps its last
        // write in the cache, frozen, and serving it would price a live pool
        // at a stale state for as long as the runtime runs. Read it through.
        // An account written in the slot replaying now is served as it was
        // before that slot, its write of an earlier slot: what the node's
        // processed bank answers too, so serving it is exactly the read
        // through it saves, never staler. Only when no write at or before
        // the processed slot is kept is it read through.
        let held: Vec<Result<CachedAccount, ReadMiss>> = keys
            .iter()
            .map(|key| {
                let address = key.to_bytes();
                if !self.watch.has(&address) {
                    return Err(ReadMiss::Unwatched);
                }
                if cache.slot(&address).is_none() {
                    return Err(ReadMiss::NotHeld);
                }
                cache
                    .account_at(&address, processed)
                    .ok_or(ReadMiss::WrittenPastProcessed)
            })
            .collect();
        drop(cache);
        let accounts = held
            .into_iter()
            .map(|held| match held {
                // No lamports: closed, or adopted as absent. The account is
                // watched, so its creation would have been written since.
                Ok(held) if held.lamports == 0 => Lookup::Absent,
                Ok(held) => Lookup::Held(held),
                Err(miss) => Lookup::Unknown(miss),
            })
            .collect();
        (accounts, processed)
    }

    /// Every one of `pools`' states assembled now from the cache alone, at
    /// one processed slot, with no read through and no await: the reactive
    /// desk's hot path. The same accounts [`crate::venue::amm::State::read`]
    /// reads, under the same rules as a cached read (the feed caught up,
    /// watched accounts only, none written past the processed slot, no
    /// lamports as absent), and the floor raised to the slot as one is.
    /// A Meteora DAMM v2 pool assembles as the pool desk's does, its
    /// accounts' owners and write slots validated against the clock. The
    /// first [`Miss`] when an account the cache can't answer, the processed
    /// slot moved between rounds, or a pool's accounts don't decode or
    /// validate: the caller reads the usual way.
    pub fn assemble_now(
        &self,
        pools: &[crate::venue::amm::Pool],
        wall_s: u64,
    ) -> Result<(Vec<crate::venue::amm::State>, u64), Miss> {
        use std::collections::HashMap;

        use crate::venue::amm::{
            ASSEMBLY_ROUNDS_MAX, Assembly, Lookup as Assembled, OwnedLookup, Program, State,
            assemble_meteora,
        };
        /// Accounts one hot assembly looks up at most: three rounds of a
        /// cycle's pools, each a pool, its tick arrays or bins, oracle and
        /// clock.
        const KEYS_MAX: usize = 1_024;

        let mut known: HashMap<Pubkey, Lookup> = HashMap::new();
        let mut roles: HashMap<Pubkey, AccountRole> = HashMap::new();
        let mut ask: Vec<Pubkey> = pools.iter().map(|pool| pool.address).collect();
        roles.extend(ask.iter().map(|key| (*key, AccountRole::Pool)));
        ask.push(CLOCK);
        roles.insert(CLOCK, AccountRole::Clock);
        let mut slot = None;
        for _ in 0..=ASSEMBLY_ROUNDS_MAX + 1 {
            ask.retain(|key| !known.contains_key(key));
            if !ask.is_empty() {
                if known.len() + ask.len() > KEYS_MAX {
                    return Err(Miss::of(ReadMiss::KeysOverLimit));
                }
                let (lookups, processed) = self.cached(&ask);
                if processed == 0 {
                    return Err(Miss::of(ReadMiss::FeedBehind));
                }
                if slot.is_some_and(|slot| slot != processed) {
                    return Err(Miss::of(ReadMiss::SlotMoved));
                }
                slot = Some(processed);
                known.extend(ask.drain(..).zip(lookups));
            }
            let lookup = |key: &Pubkey| match known.get(key) {
                None => Assembled::Unread,
                Some(Lookup::Held(held)) => Assembled::Data(held.data.as_slice()),
                Some(Lookup::Absent) => Assembled::Absent,
                // The cache can't answer it: the node must.
                Some(Lookup::Unknown(_)) => Assembled::Unread,
            };
            // A Meteora DAMM v2 pool validates its accounts' owners and
            // write slots against the clock.
            let owned = |key: &Pubkey| match known.get(key) {
                None | Some(Lookup::Unknown(_)) => OwnedLookup::Unread,
                Some(Lookup::Held(held)) => OwnedLookup::Data {
                    owner: Pubkey::new_from_array(held.owner),
                    written_slot: held.slot,
                    data: held.data.as_slice(),
                },
                Some(Lookup::Absent) => OwnedLookup::Absent,
            };
            let timestamp_s = clock_timestamp_s(known.get(&CLOCK)).unwrap_or(wall_s);
            let mut states = Vec::with_capacity(pools.len());
            for pool in pools {
                let assembled = match pool.program {
                    Program::MeteoraDammV2 => assemble_meteora(pool, &owned).ok(),
                    _ => State::assemble(pool, timestamp_s, &lookup).ok(),
                };
                let assembled = assembled.ok_or(Miss {
                    reason: ReadMiss::Unassemblable,
                    role: Some(AccountRole::Pool),
                })?;
                match assembled {
                    Assembly::Ready(state) => states.push(*state),
                    Assembly::Needs(needed) => {
                        // Asked once and still unanswered: the cache can't.
                        if let Some(asked) = needed.iter().find(|n| known.contains_key(&n.key)) {
                            let reason = match known.get(&asked.key) {
                                Some(Lookup::Unknown(reason)) => *reason,
                                _ => unreachable!("only an unknown account is needed again"),
                            };
                            let role = roles.get(&asked.key).copied().unwrap_or(asked.role);
                            return Err(Miss {
                                reason,
                                role: Some(role),
                            });
                        }
                        for needed in needed {
                            roles.entry(needed.key).or_insert(needed.role);
                            ask.push(needed.key);
                        }
                    }
                }
            }
            if ask.is_empty() {
                assert_eq!(states.len(), pools.len(), "a state a pool");
                let slot = slot.expect("a round read the cache");
                self.fresh.observed(slot);
                return Ok((states, slot));
            }
            ask.sort_unstable();
            ask.dedup();
        }
        Err(Miss::of(ReadMiss::KeysOverLimit))
    }

    /// Read `keys` through to the node where the cache doesn't hold them,
    /// at most [`WARM_KEYS_MAX`]: they are kept and watched from then on, so
    /// a later assembly finds them (an absent one as absent). How many were
    /// read; the rest the cache already knew.
    pub async fn warm(&self, keys: &[Pubkey]) -> Result<usize, ChainError> {
        let keys = &keys[..keys.len().min(WARM_KEYS_MAX)];
        let (lookups, _) = self.cached(keys);
        let missing: Vec<Pubkey> = keys
            .iter()
            .zip(&lookups)
            .filter(|(_, lookup)| {
                matches!(
                    lookup,
                    Lookup::Unknown(ReadMiss::Unwatched | ReadMiss::NotHeld)
                )
            })
            .map(|(key, _)| *key)
            .collect();
        if missing.is_empty() {
            return Ok(0);
        }
        self.read(&missing).await?;
        Ok(missing.len())
    }

    /// How many accounts this client keeps watched after reading them
    /// through, of [`ADOPTED_MAX`].
    pub fn adopted(&self) -> usize {
        self.adopted.lock().map_or(0, |adopted| adopted.len())
    }

    /// The pool accounts' prefetch keys ([`crate::venue::amm::prefetch_keys`])
    /// from what the cache holds now.
    pub fn prefetch_keys(&self, pools: &[crate::venue::amm::Pool]) -> Vec<Pubkey> {
        use crate::venue::amm::Lookup as Assembled;
        let keys: Vec<Pubkey> = pools.iter().map(|pool| pool.address).collect();
        let (lookups, _) = self.cached(&keys);
        let mut prefetch = Vec::new();
        for (pool, lookup) in pools.iter().zip(&lookups) {
            let Lookup::Held(held) = lookup else {
                continue;
            };
            // A Raydium pool's extension, read as the cache holds it.
            let extension = (pool.program == crate::venue::amm::Program::RaydiumClmm).then(|| {
                mtx_kit::protocols::raydium::clmm::ix::bitmap_extension_address(&pool.address)
            });
            let extension_held = extension.and_then(|key| match self.cached(&[key]).0.pop() {
                Some(Lookup::Held(held)) => Some((key, held)),
                _ => None,
            });
            let account = |key: &Pubkey| {
                if *key == pool.address {
                    return Assembled::Data(held.data.as_slice());
                }
                match &extension_held {
                    Some((extension, held)) if extension == key => {
                        Assembled::Data(held.data.as_slice())
                    }
                    _ => Assembled::Unread,
                }
            };
            prefetch.extend(crate::venue::amm::prefetch_keys(pool, &account));
        }
        prefetch.sort_unstable();
        prefetch.dedup();
        prefetch
    }

    /// One account from the cache alone, now: `Some` of it, or `None`
    /// known absent, at the processed slot; the [`ReadMiss`] when the cache
    /// can't answer it. Raises the floor to the slot, as a cached read does.
    pub fn account_now(&self, key: &Pubkey) -> Result<Option<Account>, ReadMiss> {
        let (mut lookups, processed) = self.cached(std::slice::from_ref(key));
        let lookup = lookups.pop().expect("one lookup a key");
        match lookup {
            Lookup::Unknown(miss) => Err(miss),
            known => {
                self.fresh.observed(processed);
                Ok(known.known())
            }
        }
    }

    /// Keep what the node answered for `keys` at `slot`, and watch them so
    /// the feed keeps them current. A full watch set leaves an account
    /// unwatched: it is read through each time, which is slower, not wrong.
    fn adopt(&self, keys: &[Pubkey], snapshot: &AccountSnapshot) {
        assert_eq!(keys.len(), snapshot.accounts.len(), "one answer a key");
        let Ok(mut adopted) = self.adopted.lock() else {
            return;
        };
        let Ok(mut cache) = self.cache.lock() else {
            return;
        };
        for (key, account) in keys.iter().zip(&snapshot.accounts) {
            let address = key.to_bytes();
            if self.watch.add(address, Holder::Adopted).is_err() {
                continue;
            }
            if !adopted.contains(&address) {
                if adopted.len() == ADOPTED_MAX {
                    let oldest = adopted.pop_front().expect("a full queue has an oldest");
                    self.watch.remove(&oldest, Holder::Adopted);
                }
                adopted.push_back(address);
            }
            // At the slot the node read it at: a write the feed tells of
            // from that slot on replaces it, an older one doesn't.
            // An account that doesn't exist is kept as one with no lamports:
            // watched, its creation replaces it, and until then a read needn't
            // ask the node again.
            cache.apply(mtx_core::feed::AccountWrite {
                slot: snapshot.slot,
                address,
                owner: account.as_ref().map_or([0; 32], |a| a.owner.to_bytes()),
                lamports: account.as_ref().map_or(0, |a| a.lamports),
                data: account.as_ref().map_or_else(Vec::new, |a| a.data.clone()),
                write_version: 0,
            });
        }
        assert!(adopted.len() <= ADOPTED_MAX, "adoptions are bounded");
    }

    async fn read(&self, keys: &[Pubkey]) -> Result<Vec<Option<Account>>, ChainError> {
        let (lookups, newest) = self.cached(keys);
        let missing: Vec<usize> = (0..keys.len())
            .filter(|i| !lookups[*i].is_known())
            .collect();
        // An unknown account's place is filled by the read through below.
        let mut accounts: Vec<Option<Account>> = lookups
            .into_iter()
            .map(|lookup| match lookup {
                Lookup::Unknown(_) => None,
                known => known.known(),
            })
            .collect();
        if missing.is_empty() {
            self.fresh.observed(newest);
            return Ok(accounts);
        }
        let asked: Vec<Pubkey> = missing.iter().map(|i| keys[*i]).collect();
        let snapshot = self.inner.account_snapshot(&asked).await?;
        assert_eq!(
            snapshot.accounts.len(),
            asked.len(),
            "one answer a key asked"
        );
        self.adopt(&asked, &snapshot);
        for (at, account) in missing.into_iter().zip(snapshot.accounts) {
            accounts[at] = account;
        }
        self.fresh.observed(newest.max(snapshot.slot));
        Ok(accounts)
    }

    /// [`ChainClient::account_snapshot`], with the slot of each account's
    /// latest write when the cache answers: one bank either way, the
    /// cache's when it holds every account, else the node's, whole. The
    /// cache's bytes are shared, not copied.
    pub async fn written_snapshot(&self, keys: &[Pubkey]) -> Result<WrittenSnapshot, ChainError> {
        if let Some((processed, lookups)) = self.cached_snapshot(keys) {
            let mut accounts = Vec::with_capacity(keys.len());
            let mut written_slots = Vec::with_capacity(keys.len());
            for lookup in lookups {
                let (account, written_slot) = match lookup {
                    Lookup::Held(held) => {
                        assert!(held.slot <= processed, "a held write is processed");
                        let owner = Pubkey::new_from_array(held.owner);
                        (
                            Some(WrittenAccount {
                                owner,
                                data: held.data,
                            }),
                            held.slot,
                        )
                    }
                    Lookup::Absent => (None, 0),
                    Lookup::Unknown(_) => unreachable!("a cached snapshot knows every account"),
                };
                accounts.push(account);
                written_slots.push(written_slot);
            }
            return Ok(WrittenSnapshot {
                slot: processed,
                accounts,
                written_slots: Some(written_slots),
            });
        }
        let snapshot = self.snapshot_through(keys).await?;
        let accounts = snapshot
            .accounts
            .into_iter()
            .map(|account| {
                account.map(|account| WrittenAccount {
                    owner: account.owner,
                    data: Arc::new(account.data),
                })
            })
            .collect();
        Ok(WrittenSnapshot {
            slot: snapshot.slot,
            accounts,
            written_slots: None,
        })
    }

    /// `keys` from the cache at the processed slot, if it holds them all:
    /// one bank's state. The floor is raised to it.
    fn cached_snapshot(&self, keys: &[Pubkey]) -> Option<(u64, Vec<Lookup>)> {
        let (lookups, processed) = self.cached(keys);
        if processed == 0 || !lookups.iter().all(Lookup::is_known) {
            return None;
        }
        assert_eq!(lookups.len(), keys.len(), "one answer a key");
        self.fresh.observed(processed);
        Some((processed, lookups))
    }

    /// The node's snapshot of `keys`, whole; what it answered is kept and
    /// watched, and the floor raised to its bank.
    async fn snapshot_through(&self, keys: &[Pubkey]) -> Result<AccountSnapshot, ChainError> {
        let snapshot = self.inner.account_snapshot(keys).await?;
        assert_eq!(snapshot.accounts.len(), keys.len(), "one answer a key");
        self.adopt(keys, &snapshot);
        self.fresh.observed(snapshot.slot);
        Ok(snapshot)
    }
}

#[async_trait]
impl ChainClient for CachedReads {
    async fn get_account(&self, pubkey: &Pubkey) -> Result<Option<Account>, ChainError> {
        let mut accounts = self.read(std::slice::from_ref(pubkey)).await?;
        Ok(accounts.pop().flatten())
    }

    async fn get_multiple_accounts(
        &self,
        pubkeys: &[Pubkey],
    ) -> Result<Vec<Option<Account>>, ChainError> {
        self.read(pubkeys).await
    }

    /// The cache's state at the newest processed slot is that bank's, for
    /// every account it holds: when it holds them all, they are one bank's.
    /// Otherwise the node's snapshot, whole, so the answer is never two
    /// banks mixed; what it answered is kept and watched.
    async fn account_snapshot(&self, keys: &[Pubkey]) -> Result<AccountSnapshot, ChainError> {
        if let Some((processed, lookups)) = self.cached_snapshot(keys) {
            return Ok(AccountSnapshot {
                slot: processed,
                accounts: lookups.into_iter().map(Lookup::known).collect(),
            });
        }
        self.snapshot_through(keys).await
    }

    async fn get_program_accounts(
        &self,
        program: &Pubkey,
        filters: Vec<RpcFilterType>,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        self.inner.get_program_accounts(program, filters).await
    }

    async fn get_token_accounts_by_owner(
        &self,
        owner: &Pubkey,
        mint: &Pubkey,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        self.inner.get_token_accounts_by_owner(owner, mint).await
    }

    async fn get_balance(&self, pubkey: &Pubkey) -> Result<u64, ChainError> {
        self.inner.get_balance(pubkey).await
    }

    async fn get_slot(&self) -> Result<u64, ChainError> {
        self.inner.get_slot().await
    }

    async fn get_latest_blockhash(&self) -> Result<Hash, ChainError> {
        self.inner.get_latest_blockhash().await
    }

    async fn blockhash_for(
        &self,
        lifetime: mtx_core::blockhash::BlockhashLifetime,
    ) -> Result<ChosenBlockhash, ChainError> {
        self.inner.blockhash_for(lifetime).await
    }

    async fn latest_blockhash_context(&self) -> Result<(Hash, Option<u64>), ChainError> {
        self.inner.latest_blockhash_context().await
    }

    async fn finalized_blockhash_valid(&self, blockhash: &Hash) -> Result<bool, ChainError> {
        self.inner.finalized_blockhash_valid(blockhash).await
    }

    async fn simulate(
        &self,
        transaction: &VersionedTransaction,
        watch: &[Pubkey],
    ) -> Result<SimulationOutcome, ChainError> {
        self.inner.simulate(transaction, watch).await
    }

    async fn send_and_confirm(
        &self,
        transaction: &VersionedTransaction,
    ) -> Result<Signature, ChainError> {
        self.inner.send_and_confirm(transaction).await
    }

    async fn send_with_context(
        &self,
        transaction: &VersionedTransaction,
        context: Option<SubmissionContext>,
    ) -> Result<Signature, ChainError> {
        self.inner.send_with_context(transaction, context).await
    }

    async fn send(&self, transaction: &VersionedTransaction) -> Result<Signature, ChainError> {
        self.inner.send(transaction).await
    }

    async fn transaction_fee(&self, transaction: &VersionedTransaction) -> Result<u64, ChainError> {
        self.inner.transaction_fee(transaction).await
    }

    async fn finalized_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        self.inner.finalized_transaction(signature).await
    }

    async fn get_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        self.inner.get_transaction(signature).await
    }

    async fn signatures_for_address(
        &self,
        address: &Pubkey,
        after_slot: u64,
    ) -> Result<Vec<(Signature, u64)>, ChainError> {
        self.inner.signatures_for_address(address, after_slot).await
    }
}

#[cfg(test)]
mod tests {
    use mtx_kit::chain::mock::MockChainClient;

    use super::*;
    use crate::live::feed::{FeedReceiver, channel};

    fn account(lamports: u64, byte: u8) -> Account {
        Account {
            lamports,
            data: vec![byte; 8],
            owner: Pubkey::new_from_array([7; 32]),
            executable: false,
            rent_epoch: u64::MAX,
        }
    }

    struct Fixture {
        reads: CachedReads,
        node: Arc<MockChainClient>,
        cache: Arc<Mutex<AccountCache>>,
        watch: Arc<Watch>,
        receiver: FeedReceiver,
        fresh: FreshReads,
    }

    fn fixture() -> Fixture {
        let watch = Arc::new(Watch::new([]));
        let (_sender, receiver) = channel(watch.clone());
        let cache = Arc::new(Mutex::new(AccountCache::default()));
        let node = Arc::new(MockChainClient::new());
        let fresh = FreshReads::new();
        let reads = CachedReads::new(
            cache.clone(),
            watch.clone(),
            receiver.progress(),
            node.clone(),
            fresh.clone(),
        );
        Fixture {
            reads,
            node,
            cache,
            watch,
            receiver,
            fresh,
        }
    }

    fn write(cache: &Mutex<AccountCache>, key: Pubkey, slot: u64, lamports: u64, byte: u8) {
        cache.lock().unwrap().apply(mtx_core::feed::AccountWrite {
            slot,
            address: key.to_bytes(),
            owner: [7; 32],
            lamports,
            data: vec![byte; 8],
            write_version: 1,
        });
    }

    #[tokio::test]
    async fn an_account_no_longer_watched_is_read_through_not_served_frozen() {
        let f = fixture();
        let key = Pubkey::new_unique();
        f.watch.add(key.to_bytes(), Holder::Strategy).unwrap();
        f.receiver.slot_processed(100);
        write(&f.cache, key, 100, 5, 1);
        f.node.set_account(key, account(9, 9)).set_slot(100);
        assert_eq!(f.reads.get_account(&key).await.unwrap().unwrap().data[0], 1);
        // Unwatched, the feed stops telling of its writes: the cache's copy
        // is the last it saw, however old.
        f.watch.remove(&key.to_bytes(), Holder::Strategy);
        let got = f.reads.get_account(&key).await.unwrap().unwrap();
        assert_eq!(got.data[0], 9, "read through to the node");
        assert!(f.watch.has(&key.to_bytes()), "and watched again");
    }

    /// A step's pool reads: 4 pools, their configs and 6 tick arrays each
    /// (28 accounts, ~10 KiB of tick array each), all in the cache at slot
    /// 100, and the reads a component's watch goes through.
    fn step_reads() -> (super::super::chain_reads::ChainReads, Vec<Pubkey>) {
        let f = fixture();
        f.receiver.slot_processed(100);
        let keys: Vec<Pubkey> = (0..28).map(|_| Pubkey::new_unique()).collect();
        for (i, key) in keys.iter().enumerate() {
            f.watch.add(key.to_bytes(), Holder::Strategy).unwrap();
            let bytes = if i % 7 == 0 { 1_544 } else { 10_136 };
            f.cache.lock().unwrap().apply(mtx_core::feed::AccountWrite {
                // Written before the bank the next step read at: unchanged then.
                slot: 99,
                address: key.to_bytes(),
                owner: [7; 32],
                lamports: 1,
                data: vec![i as u8; bytes],
                write_version: 1,
            });
        }
        let reads = super::super::chain_reads::ChainReads {
            chain: Arc::new(f.reads),
            fallback: crate::live::bot::LiveReads::boxed("http://127.0.0.1:1", None, false),
        };
        (reads, keys)
    }

    /// [`step_reads`] answered as a 0.5.0 component asks them, as JSON,
    /// from the cache. Run with `cargo test --release -p mtx-runtime
    /// --features live --lib component_snapshot_cost -- --ignored
    /// --nocapture`.
    #[tokio::test]
    #[ignore = "a benchmark: run it in release"]
    async fn component_snapshot_cost() {
        use base64::Engine as _;

        use crate::host::Reads as _;
        const ROUNDS: u32 = 2_000;
        let (mut adapter, keys) = step_reads();
        let names: Vec<String> = keys.iter().map(Pubkey::to_string).collect();
        let params = serde_json::json!([names, {"encoding": "base64", "commitment": "processed"}]);
        let started = std::time::Instant::now();
        let mut bytes = 0usize;
        for _ in 0..ROUNDS {
            let answer = adapter
                .rpc("getMultipleAccounts", params.clone())
                .await
                .unwrap();
            // What crosses into the component, and what it parses back.
            let text = answer.to_string();
            bytes = text.len();
            let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
            for value in parsed["value"].as_array().unwrap() {
                let data = value["data"][0].as_str().unwrap();
                std::hint::black_box(
                    base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .unwrap(),
                );
            }
        }
        println!(
            "28 accounts ({} KiB as JSON): {:?} a step, cache to decoded bytes",
            bytes / 1024,
            started.elapsed() / ROUNDS
        );
    }

    /// [`step_reads`] answered as a 0.6.0 component asks them, as bytes:
    /// a first step that never read them (every account whole, copied
    /// once more as it crosses into the component), and a step that read
    /// them at the bank before (every account unchanged). Run as
    /// [`component_snapshot_cost`].
    #[tokio::test]
    #[ignore = "a benchmark: run it in release"]
    async fn component_binary_snapshot_cost() {
        use crate::host::Reads as _;
        const ROUNDS: u32 = 2_000;
        let (mut adapter, keys) = step_reads();
        for (step, read_at_slot) in [("first", 0_u64), ("next", 100)] {
            let read_at = vec![read_at_slot; keys.len()];
            let started = std::time::Instant::now();
            for _ in 0..ROUNDS {
                let reads = adapter.accounts(&keys, &read_at, 0).await.unwrap();
                reads.check(&read_at).unwrap();
                for read in &reads.accounts {
                    if let mtx_kit::AccountRead::Changed { data, .. } = read {
                        // Lowered into the component's memory: a copy.
                        std::hint::black_box(data.clone());
                    }
                }
            }
            println!(
                "28 accounts as bytes, {step} step: {:?} a step, cache to the component",
                started.elapsed() / ROUNDS
            );
        }
    }

    #[tokio::test]
    async fn a_snapshot_is_one_bank_from_the_cache_or_from_the_node_never_mixed() {
        let f = fixture();
        let (held, other) = (Pubkey::new_unique(), Pubkey::new_unique());
        f.watch.add(held.to_bytes(), Holder::Strategy).unwrap();
        f.receiver.slot_processed(100);
        write(&f.cache, held, 100, 5, 1);
        f.node
            .set_account(held, account(9, 9))
            .set_account(other, account(9, 8))
            .set_slot(103);
        // One of two held: the node's snapshot, whole, at its bank.
        let snapshot = f.reads.account_snapshot(&[held, other]).await.unwrap();
        assert_eq!(snapshot.slot, 103);
        assert_eq!(
            snapshot.accounts[0].as_ref().unwrap().data[0],
            9,
            "not mixed"
        );
        // Both now held and watched: the cache's, at the processed slot,
        // without the node (which now says something else).
        f.receiver.slot_processed(104);
        f.node.set_account(held, account(1, 1)).set_slot(105);
        let snapshot = f.reads.account_snapshot(&[held, other]).await.unwrap();
        assert_eq!(snapshot.slot, 104);
        assert_eq!(snapshot.accounts[1].as_ref().unwrap().data[0], 8);
        assert_eq!(
            f.fresh.floor(),
            104,
            "raised to the bank the cache answered at"
        );
    }

    #[tokio::test]
    async fn an_absent_account_is_remembered_until_it_is_written() {
        let f = fixture();
        let missing = Pubkey::new_unique();
        f.receiver.slot_processed(100);
        f.node.set_slot(100);
        let snapshot = f.reads.account_snapshot(&[missing]).await.unwrap();
        assert!(snapshot.accounts[0].is_none());
        assert!(f.watch.has(&missing.to_bytes()), "watched for its creation");
        // The node would now say it exists; the cache knows it doesn't,
        // until the feed writes it.
        f.node.set_account(missing, account(9, 9)).set_slot(101);
        f.receiver.slot_processed(101);
        let snapshot = f.reads.account_snapshot(&[missing]).await.unwrap();
        assert_eq!(snapshot.slot, 101);
        assert!(snapshot.accounts[0].is_none(), "answered by the cache");
        write(&f.cache, missing, 101, 3, 4);
        let snapshot = f.reads.account_snapshot(&[missing]).await.unwrap();
        assert_eq!(snapshot.accounts[0].as_ref().unwrap().data[0], 4);
    }

    #[tokio::test]
    async fn a_cached_account_is_served_without_the_node_and_raises_the_floor() {
        let f = fixture();
        let key = Pubkey::new_unique();
        f.watch.add(key.to_bytes(), Holder::Strategy).unwrap();
        f.receiver.slot_processed(100);
        write(&f.cache, key, 100, 5, 1);
        // The node holds something else: a cached read never asks it.
        f.node.set_account(key, account(9, 9)).set_slot(101);
        let got = f.reads.get_account(&key).await.unwrap().unwrap();
        assert_eq!((got.lamports, got.data[0]), (5, 1));
        assert_eq!(
            f.fresh.floor(),
            100,
            "a cached read stands at the processed slot"
        );
        // A write of a slot still replaying is past the processed state:
        // the account is served as it was before that slot, as the node's
        // processed bank would answer.
        write(&f.cache, key, 101, 5, 2);
        let got = f.reads.get_account(&key).await.unwrap().unwrap();
        assert_eq!(got.data[0], 1, "its processed state, from the cache");
        assert_eq!(f.fresh.floor(), 100);
        // Written in two slots past the processed one: nothing kept stands
        // at it, so the read goes through, and the floor never passes what
        // the node answered.
        write(&f.cache, key, 102, 5, 3);
        let got = f.reads.get_account(&key).await.unwrap().unwrap();
        assert_eq!(got.data[0], 9, "read through");
        assert_eq!(f.fresh.floor(), 101);
    }

    #[tokio::test]
    async fn a_miss_reads_through_once_then_is_kept_and_watched() {
        let f = fixture();
        let key = Pubkey::new_unique();
        f.receiver.slot_processed(100);
        f.node.set_slot(103).set_account(key, account(9, 2));
        let first = f.reads.get_account(&key).await.unwrap().unwrap();
        assert_eq!(first.data[0], 2);
        assert!(
            f.watch.has(&key.to_bytes()),
            "a read-through account is watched"
        );
        assert_eq!(f.fresh.floor(), 103);
        // Now cached at the node's slot: the node changing doesn't show
        // until the feed tells of a write.
        f.node.set_account(key, account(9, 3));
        f.receiver.slot_processed(103);
        assert_eq!(f.reads.get_account(&key).await.unwrap().unwrap().data[0], 2);
        write(&f.cache, key, 104, 9, 4);
        f.receiver.slot_processed(104);
        assert_eq!(f.reads.get_account(&key).await.unwrap().unwrap().data[0], 4);
    }

    #[tokio::test]
    async fn closed_absent_and_behind_the_floor_read_through() {
        let f = fixture();
        let (closed, absent) = (Pubkey::new_unique(), Pubkey::new_unique());
        f.receiver.slot_processed(100);
        write(&f.cache, closed, 100, 0, 1);
        f.node.set_slot(100);
        let got = f
            .reads
            .get_multiple_accounts(&[closed, absent])
            .await
            .unwrap();
        assert!(
            got.iter().all(Option::is_none),
            "a closed account is absent, as on the node"
        );
        // A floor past the processed slot: the cache is behind what was already
        // read, so everything reads through.
        let held = Pubkey::new_unique();
        write(&f.cache, held, 100, 5, 1);
        f.node.set_account(held, account(6, 6));
        f.fresh.observed(150);
        f.node.set_slot(150);
        assert_eq!(
            f.reads.get_account(&held).await.unwrap().unwrap().data[0],
            6
        );
    }

    #[tokio::test]
    async fn adoptions_are_bounded_and_the_oldest_is_unwatched() {
        let f = fixture();
        f.receiver.slot_processed(1);
        f.node.set_slot(1);
        let keys: Vec<Pubkey> = (0..=ADOPTED_MAX).map(|_| Pubkey::new_unique()).collect();
        for key in &keys {
            f.node.set_account(*key, account(1, 1));
        }
        for chunk in keys.chunks(mtx_kit::chain::client::SNAPSHOT_ACCOUNTS_MAX) {
            f.reads.get_multiple_accounts(chunk).await.unwrap();
        }
        assert!(
            !f.watch.has(&keys[0].to_bytes()),
            "the oldest adoption left"
        );
        assert!(f.watch.has(&keys[ADOPTED_MAX].to_bytes()));
        assert_eq!(f.reads.adopted.lock().unwrap().len(), ADOPTED_MAX);
    }

    /// The Orca SOL/USDC fixture's every account, watched and in the cache
    /// at slot 10 with a clock, and its pool.
    fn whirlpool_fixture(f: &Fixture, skip: Option<usize>) -> crate::venue::amm::Pool {
        use std::io::Read as _;

        use base64::Engine as _;
        let path = format!(
            "{}/../kit/tests/fixtures/orca-whirlpool-sol-usdc/accounts.json.gz",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut json = String::new();
        flate2::read::GzDecoder::new(std::fs::File::open(path).expect("fixture"))
            .read_to_string(&mut json)
            .expect("gzip");
        let fixture: serde_json::Value = serde_json::from_str(&json).expect("json");
        let accounts = fixture["accounts"].as_object().expect("accounts");
        let program = crate::venue::amm::Program::Whirlpool;
        let mut cache = f.cache.lock().unwrap();
        for (at, (key, account)) in accounts.iter().enumerate() {
            let key: Pubkey = key.parse().expect("key");
            if skip == Some(at) {
                continue;
            }
            f.watch.add(key.to_bytes(), Holder::Strategy).unwrap();
            cache.apply(mtx_core::feed::AccountWrite {
                slot: 10,
                address: key.to_bytes(),
                owner: program.id().to_bytes(),
                lamports: 1,
                data: base64::engine::general_purpose::STANDARD
                    .decode(account["data"].as_str().expect("data"))
                    .expect("base64"),
                write_version: 0,
            });
        }
        let clock = solana_pubkey::pubkey!("SysvarC1ock11111111111111111111111111111111");
        let mut clock_data = vec![0; 40];
        clock_data[32..40].copy_from_slice(&1_795_000_000_i64.to_le_bytes());
        f.watch.add(clock.to_bytes(), Holder::Strategy).unwrap();
        cache.apply(mtx_core::feed::AccountWrite {
            slot: 10,
            address: clock.to_bytes(),
            owner: [0; 32],
            lamports: 1,
            data: clock_data,
            write_version: 0,
        });
        let address: Pubkey = fixture["pool"].as_str().expect("pool").parse().unwrap();
        let token = |mint: Pubkey, symbol: &str, decimals: u8| crate::venue::amm::Token {
            mint,
            token_program: Pubkey::default(),
            vault: Pubkey::default(),
            asset: mtx_core::Asset::new(mint.to_string(), symbol, decimals).unwrap(),
        };
        crate::venue::amm::Pool {
            instrument: mtx_core::mandate::MarketRef {
                venue: mtx_kit::protocols::orca::whirlpool::VENUE.into(),
                kind: mtx_core::mandate::MarketKind::Amm,
                symbol: address.to_string(),
            },
            address,
            program,
            base: token(
                solana_pubkey::pubkey!("So11111111111111111111111111111111111111112"),
                "SOL",
                9,
            ),
            quote: token(mtx_kit::protocols::USDC_MINT, "USDC", 6),
        }
    }

    /// The hot path assembles what the usual read does, from the cache
    /// alone and at once, and raises the floor to the processed slot.
    #[tokio::test]
    async fn a_pool_assembles_now_from_the_cache_as_a_read_would() {
        use crate::venue::amm::{Direction, Mode, State};
        let f = fixture();
        let pool = whirlpool_fixture(&f, None);
        f.receiver.slot_processed(10);
        // Not yet: the static pool's oracle and its uninitialized arrays
        // exist nowhere, and nobody asked the node, so the cache can't say.
        let miss = f
            .reads
            .assemble_now(std::slice::from_ref(&pool), 0)
            .unwrap_err();
        assert_eq!(miss.reason, ReadMiss::Unwatched, "{miss:?}");
        assert!(
            matches!(
                miss.role,
                Some(AccountRole::TickArray | AccountRole::Oracle)
            ),
            "{miss:?}"
        );
        // The usual read asks the node once, and the cache keeps its
        // answers, absent ones included, watched.
        let read = State::read(&f.reads, &pool).await.expect("reads");
        let processed = f.receiver.progress().newest_processed_slot();
        let (states, slot) = f
            .reads
            .assemble_now(std::slice::from_ref(&pool), 0)
            .expect("assembles");
        assert_eq!((states.len(), slot), (1, processed));
        assert_eq!(f.fresh.floor(), processed);
        for direction in [Direction::BaseIn, Direction::QuoteIn] {
            let hot = states[0].quote(&pool.address, direction, Mode::ExactIn, 1_000_000);
            let usual = read.quote(&pool.address, direction, Mode::ExactIn, 1_000_000);
            assert_eq!(
                hot.map(|q| (q.amount_in, q.amount_out)),
                usual.map(|q| (q.amount_in, q.amount_out)),
                "{direction:?}"
            );
        }
    }

    /// A Meteora DAMM v2 pool assembles now from the cache as the node's
    /// owner-validated snapshot does, on every fixture pool.
    #[tokio::test]
    async fn a_damm_pool_assembles_now_from_the_cache_as_a_read_would() {
        use crate::venue::amm::{Direction, Mode, Pool, State};
        use mtx_kit::chain::ChainClient as _;
        let chains = crate::venue::amm::tests::damm_chains();
        assert!(!chains.is_empty(), "fixture pools");
        for (chain, instrument) in chains {
            let pool = Pool::read(&*chain, &instrument).await.expect("pool");
            let usual = State::read(&*chain, &pool).await.expect("reads");
            let f = fixture();
            let keys = [
                pool.address,
                pool.base.mint,
                pool.quote.mint,
                pool.base.vault,
                pool.quote.vault,
                CLOCK,
            ];
            let clock = chain.get_account(&CLOCK).await.unwrap().expect("a clock");
            let slot = u64::from_le_bytes(clock.data[..8].try_into().unwrap());
            for key in keys {
                let account = chain.get_account(&key).await.unwrap().expect("held");
                f.watch.add(key.to_bytes(), Holder::Strategy).unwrap();
                f.cache.lock().unwrap().apply(mtx_core::feed::AccountWrite {
                    slot,
                    address: key.to_bytes(),
                    owner: account.owner.to_bytes(),
                    lamports: account.lamports,
                    data: account.data,
                    write_version: 0,
                });
            }
            f.receiver.slot_processed(slot);
            let (states, _) = f
                .reads
                .assemble_now(std::slice::from_ref(&pool), 0)
                .unwrap_or_else(|miss| panic!("{instrument}: {miss:?}"));
            for direction in [Direction::BaseIn, Direction::QuoteIn] {
                let amount = 1_000_000;
                let hot = states[0].quote(&pool.address, direction, Mode::ExactIn, amount);
                let read = usual.quote(&pool.address, direction, Mode::ExactIn, amount);
                assert_eq!(
                    hot.map(|q| (q.amount_in, q.amount_out)),
                    read.map(|q| (q.amount_in, q.amount_out)),
                    "{instrument} {direction:?}"
                );
            }
            // A vault owned by another program is refused, not assembled.
            let vault = chain.get_account(&pool.base.vault).await.unwrap().unwrap();
            f.cache.lock().unwrap().apply(mtx_core::feed::AccountWrite {
                slot,
                address: pool.base.vault.to_bytes(),
                owner: [9; 32],
                lamports: vault.lamports,
                data: vault.data,
                write_version: 1,
            });
            let miss = f
                .reads
                .assemble_now(std::slice::from_ref(&pool), 0)
                .unwrap_err();
            assert_eq!(miss.reason, ReadMiss::Unassemblable, "{instrument}");
        }
    }

    /// A warm-up reads through only what the cache doesn't hold, keeps it
    /// watched (an absent account as absent), and stays within its bound.
    #[tokio::test]
    async fn arrays_read_ahead_are_answered_from_the_cache_after() {
        let f = fixture();
        f.receiver.slot_processed(100);
        f.node.set_slot(100);
        let (held, absent) = (Pubkey::new_unique(), Pubkey::new_unique());
        f.node.set_account(held, account(5, 3));
        let known = Pubkey::new_unique();
        f.watch.add(known.to_bytes(), Holder::Strategy).unwrap();
        write(&f.cache, known, 100, 5, 1);
        assert_eq!(f.reads.warm(&[held, absent, known]).await.unwrap(), 2);
        assert!(f.watch.has(&held.to_bytes()) && f.watch.has(&absent.to_bytes()));
        assert_eq!(
            f.reads.warm(&[held, absent, known]).await.unwrap(),
            0,
            "known now"
        );
        assert_eq!(f.reads.account_now(&held).unwrap().unwrap().data[0], 3);
        assert_eq!(
            f.reads.account_now(&absent).unwrap(),
            None,
            "kept as absent"
        );
        // Past the bound, the rest wait for a later pass.
        let many: Vec<Pubkey> = (0..WARM_KEYS_MAX + 10)
            .map(|_| Pubkey::new_unique())
            .collect();
        assert_eq!(f.reads.warm(&many).await.unwrap(), WARM_KEYS_MAX);
        assert_eq!(f.reads.warm(&many[WARM_KEYS_MAX..]).await.unwrap(), 10);
    }

    /// A Whirlpool's next arrays, from the cache's copy of its pool.
    #[test]
    fn a_cached_pool_names_its_next_arrays() {
        let f = fixture();
        let pool = whirlpool_fixture(&f, None);
        f.receiver.slot_processed(10);
        let keys = f.reads.prefetch_keys(std::slice::from_ref(&pool));
        assert_eq!(keys.len(), 2);
        assert!(f.reads.prefetch_keys(&[]).is_empty());
    }

    /// Anything the cache can't answer leaves the read to the usual path:
    /// an account it doesn't hold, a feed not processed yet.
    #[test]
    fn a_pool_the_cache_cant_answer_isnt_assembled_now() {
        let f = fixture();
        let pool = whirlpool_fixture(&f, None);
        assert_eq!(
            f.reads
                .assemble_now(std::slice::from_ref(&pool), 0)
                .unwrap_err(),
            Miss::of(ReadMiss::FeedBehind),
            "nothing processed"
        );
        let g = fixture();
        // The fixture's accounts are its pool and arrays: drop one array.
        let missing = whirlpool_fixture(&g, Some(1));
        g.receiver.slot_processed(10);
        let miss = g.reads.assemble_now(&[missing], 0).unwrap_err();
        assert_eq!(miss.role, Some(AccountRole::TickArray), "{miss:?}");
        assert_eq!(g.fresh.floor(), 0, "a refused assembly raises no floor");
    }
}
