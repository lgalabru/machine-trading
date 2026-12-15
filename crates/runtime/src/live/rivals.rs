//! Who wrote a send's accounts before it ran: the successful transactions
//! the host executed, from the send's decision slot until the send itself
//! ran or was forgotten, that write any account the send writes.
//!
//! A send registers its writable accounts ([`Rivals::watch`]) and takes what
//! was seen when its fate is known ([`Rivals::take`]). The host reports
//! every executed transaction ([`Rivals::executed`]) on its replay thread, so
//! that call costs one atomic load when nothing is watched and never waits:
//! with a lock contended, the transaction is dropped from the evidence, and a
//! dropped rival only makes a send's list one entry short.
//!
//! A rival executed before the send was registered (registration follows the
//! broadcast by a few milliseconds) is missed. So is one in a slot replayed
//! before the decision slot. The list is evidence, never a trading input.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde::Serialize;

/// Sends watched at once at most: each strategy keeps at most
/// `wallet_pending_max` (8) sends unresolved, and a node hosts a handful of
/// live strategies.
pub const WATCHED_MAX: usize = 32;
/// Writable accounts registered per send at most: a three-pool route writes
/// about 25 (pools, vaults, tick or bin arrays, oracles, token accounts).
pub const ACCOUNTS_MAX: usize = 64;
/// Rivals kept per send at most: 64 successful writers of the same pools
/// before a send were the most seen in a block (2026-12 mainnet, RFD 0008).
pub const RIVALS_MAX: usize = 64;
/// Slots a send is watched after its decision at most: a blockhash lifetime
/// of 150 blocks, and the fate watch forgets a send long before.
pub const SLOTS_MAX: u64 = 160;

/// Slots after a send's decision whose rivals count as having competed
/// for its opportunity: the decision's slot and the next two. A rival
/// later than that traded something else on the same pool.
pub const CONTEST_SLOTS: u64 = 2;
/// Accounts whose recent winning bids are kept at most: a desk watches a
/// few hundred pools, each written through a few accounts.
pub const BID_ACCOUNTS_MAX: usize = 4_096;
/// Winning bids kept per account at most: the most recent contests.
pub const BIDS_PER_ACCOUNT_MAX: usize = 8;

/// A transaction signature.
pub type Signature = [u8; 64];
/// An account address.
pub type Address = [u8; 32];

pub use mtx_core::delivery::Rival;

/// What a send saw before it ran.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Seen {
    /// The send's own slot and index in its block, when the host ran it.
    pub ours: Option<(u64, u32)>,
    pub rivals: Vec<Rival>,
    /// Rivals beyond [`RIVALS_MAX`], counted but not kept.
    pub more: u32,
}

/// An executed transaction, as the host reports it.
pub struct Executed<'a> {
    pub slot: u64,
    pub index: u32,
    pub signature: &'a [u8],
    pub succeeded: bool,
    pub signer: &'a [u8],
    pub writable: &'a [&'a [u8]],
    pub fee_lamports: u64,
    pub tip_lamports: u64,
    pub compute_units: u64,
    pub signatures: u64,
    pub signer_delta_lamports: i64,
}

#[derive(Debug)]
struct Watched {
    accounts: HashSet<Address>,
    from_slot: u64,
    seen: Seen,
    done: bool,
}

#[derive(Debug, Default)]
pub struct Rivals {
    /// How many sends are watched: zero lets the host return at once.
    count: AtomicUsize,
    inner: Mutex<Inner>,
    /// What the rivals that beat recent sends bid, per account they wrote.
    bids: Mutex<Bids>,
}

/// The strongest bids among the rivals that competed for one send's
/// opportunity: the most any paid to land (priority fee and tip, in
/// lamports) and the highest priority per compute unit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bid {
    pub slot: u64,
    pub paid_lamports: u64,
    pub priority_micro_lamports_per_cu: u64,
}

impl Bid {
    /// The stronger of two bids, measure by measure.
    fn max(self, other: Bid) -> Bid {
        Bid {
            slot: self.slot.max(other.slot),
            paid_lamports: self.paid_lamports.max(other.paid_lamports),
            priority_micro_lamports_per_cu: self
                .priority_micro_lamports_per_cu
                .max(other.priority_micro_lamports_per_cu),
        }
    }
}

/// Recent winning bids per account, bounded both ways.
#[derive(Debug, Default)]
struct Bids {
    by_account: HashMap<Address, std::collections::VecDeque<Bid>>,
    /// The order accounts were first recorded in, to forget the oldest.
    order: std::collections::VecDeque<Address>,
}

impl Bids {
    fn record(&mut self, accounts: &HashSet<Address>, bid: Bid) {
        for account in accounts {
            if !self.by_account.contains_key(account) {
                if self.order.len() == BID_ACCOUNTS_MAX {
                    let oldest = self.order.pop_front().expect("full");
                    self.by_account.remove(&oldest);
                }
                self.order.push_back(*account);
            }
            let bids = self.by_account.entry(*account).or_default();
            if bids.len() == BIDS_PER_ACCOUNT_MAX {
                bids.pop_front();
            }
            bids.push_back(bid);
            assert!(bids.len() <= BIDS_PER_ACCOUNT_MAX, "bounded bids");
        }
        assert!(
            self.by_account.len() <= BID_ACCOUNTS_MAX,
            "bounded accounts"
        );
    }
}

#[derive(Debug, Default)]
struct Inner {
    sends: HashMap<Signature, Watched>,
    /// Every watched send's accounts, for the host's first, cheap test.
    union: HashMap<Address, u32>,
}

impl Rivals {
    /// Watch `signature`'s `accounts` from `from_slot`. Refused past
    /// [`WATCHED_MAX`]; accounts past [`ACCOUNTS_MAX`] are dropped.
    pub fn watch(&self, signature: Signature, accounts: &[Address], from_slot: u64) -> bool {
        let mut inner = self.inner.lock().expect("rivals never poisoned");
        if inner.sends.len() >= WATCHED_MAX || inner.sends.contains_key(&signature) {
            return false;
        }
        let accounts: HashSet<Address> = accounts.iter().take(ACCOUNTS_MAX).copied().collect();
        for account in &accounts {
            *inner.union.entry(*account).or_default() += 1;
        }
        inner.sends.insert(
            signature,
            Watched {
                accounts,
                from_slot,
                seen: Seen::default(),
                done: false,
            },
        );
        self.count.store(inner.sends.len(), Ordering::Release);
        assert!(inner.sends.len() <= WATCHED_MAX, "bounded watches");
        true
    }

    /// Stop watching `signature` and return what was seen. The strongest
    /// bids among its rivals within [`CONTEST_SLOTS`] of its decision are
    /// kept for the accounts it wrote ([`Self::strongest`]).
    pub fn take(&self, signature: &Signature) -> Option<Seen> {
        let mut inner = self.inner.lock().expect("rivals never poisoned");
        let watched = inner.sends.remove(signature)?;
        let contest = watched
            .seen
            .rivals
            .iter()
            .filter(|rival| rival.slot <= watched.from_slot.saturating_add(CONTEST_SLOTS))
            .map(|rival| Bid {
                slot: rival.slot,
                paid_lamports: rival.tip_lamports.saturating_add(
                    rival
                        .priority_micro_lamports_per_cu
                        .saturating_mul(rival.compute_units)
                        / 1_000_000,
                ),
                priority_micro_lamports_per_cu: rival.priority_micro_lamports_per_cu,
            })
            .reduce(Bid::max);
        if let Some(bid) = contest {
            self.bids
                .lock()
                .expect("bids never poisoned")
                .record(&watched.accounts, bid);
        }
        for account in &watched.accounts {
            if let Some(count) = inner.union.get_mut(account) {
                *count -= 1;
                if *count == 0 {
                    inner.union.remove(account);
                }
            }
        }
        self.count.store(inner.sends.len(), Ordering::Release);
        Some(watched.seen)
    }

    /// The strongest recent bids, from `since_slot` on, of the rivals that
    /// competed with sends writing any of `accounts`; `None` when none did.
    pub fn strongest(&self, accounts: &[Address], since_slot: u64) -> Option<Bid> {
        let bids = self.bids.lock().expect("bids never poisoned");
        accounts
            .iter()
            .filter_map(|account| bids.by_account.get(account))
            .flatten()
            .filter(|bid| bid.slot >= since_slot)
            .copied()
            .reduce(Bid::max)
    }

    /// Sends watched now.
    pub fn watched(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    /// The host executed a transaction. Never waits.
    pub fn executed(&self, executed: &Executed<'_>) {
        if self.count.load(Ordering::Acquire) == 0 {
            return;
        }
        let Ok(mut inner) = self.inner.try_lock() else {
            return;
        };
        let ours = <Signature>::try_from(executed.signature)
            .ok()
            .filter(|signature| inner.sends.contains_key(signature));
        if let Some(signature) = ours {
            let watched = inner.sends.get_mut(&signature).expect("checked above");
            watched.seen.ours = Some((executed.slot, executed.index));
            watched.done = true;
            return;
        }
        if !executed.succeeded {
            return;
        }
        let union = &inner.union;
        let touched: Vec<Address> = executed
            .writable
            .iter()
            .filter_map(|key| <Address>::try_from(*key).ok())
            .filter(|key| union.contains_key(key))
            .collect();
        if touched.is_empty() {
            return;
        }
        let rival = |shared: u32| Rival {
            slot: executed.slot,
            index: executed.index,
            signature: signature_text(executed.signature),
            signer: address_text(executed.signer),
            fee_lamports: executed.fee_lamports,
            tip_lamports: executed.tip_lamports,
            compute_units: executed.compute_units,
            priority_micro_lamports_per_cu: priority_per_cu(executed),
            signer_gain_lamports: executed
                .signer_delta_lamports
                .saturating_add(i64::try_from(executed.fee_lamports).unwrap_or(i64::MAX))
                .saturating_add(i64::try_from(executed.tip_lamports).unwrap_or(i64::MAX)),
            accounts_shared: shared,
        };
        for watched in inner.sends.values_mut() {
            if watched.done
                || executed.slot < watched.from_slot
                || executed.slot > watched.from_slot.saturating_add(SLOTS_MAX)
            {
                continue;
            }
            let shared = touched
                .iter()
                .filter(|key| watched.accounts.contains(*key))
                .count();
            if shared == 0 {
                continue;
            }
            if watched.seen.rivals.len() == RIVALS_MAX {
                watched.seen.more = watched.seen.more.saturating_add(1);
                continue;
            }
            watched
                .seen
                .rivals
                .push(rival(u32::try_from(shared).unwrap_or(u32::MAX)));
            assert!(watched.seen.rivals.len() <= RIVALS_MAX, "bounded rivals");
        }
    }
}

fn signature_text(bytes: &[u8]) -> String {
    <[u8; 64]>::try_from(bytes)
        .map(|bytes| solana_transaction::Signature::from(bytes).to_string())
        .unwrap_or_default()
}

fn address_text(bytes: &[u8]) -> String {
    <[u8; 32]>::try_from(bytes)
        .map(|bytes| solana_pubkey::Pubkey::new_from_array(bytes).to_string())
        .unwrap_or_default()
}

/// Base fee per signature, in lamports: Solana's fixed lamports-per-signature.
const BASE_FEE_PER_SIGNATURE_LAMPORTS: u64 = 5_000;

fn priority_per_cu(executed: &Executed<'_>) -> u64 {
    let base = executed
        .signatures
        .saturating_mul(BASE_FEE_PER_SIGNATURE_LAMPORTS);
    let priority = executed.fee_lamports.saturating_sub(base);
    if executed.compute_units == 0 {
        return 0;
    }
    priority.saturating_mul(1_000_000) / executed.compute_units
}

#[cfg(test)]
mod tests {
    use super::*;

    fn executed<'a>(
        slot: u64,
        index: u32,
        signature: &'a [u8],
        writable: &'a [&'a [u8]],
        succeeded: bool,
    ) -> Executed<'a> {
        Executed {
            slot,
            index,
            signature,
            succeeded,
            signer: &[9; 32],
            writable,
            fee_lamports: 105_000,
            tip_lamports: 0,
            compute_units: 100_000,
            signatures: 1,
            signer_delta_lamports: -105_000 + 3_000_000,
        }
    }

    #[test]
    fn only_successful_writers_of_watched_accounts_before_the_send_are_kept() {
        let rivals = Rivals::default();
        let pool = [1u8; 32];
        let other = [2u8; 32];
        rivals.executed(&executed(10, 0, &[7; 64], &[&pool], true));
        assert!(rivals.watch([5; 64], &[pool], 10));
        assert_eq!(rivals.watched(), 1);
        rivals.executed(&executed(9, 3, &[7; 64], &[&pool], true));
        rivals.executed(&executed(10, 4, &[8; 64], &[&other], true));
        rivals.executed(&executed(10, 5, &[6; 64], &[&pool], false));
        rivals.executed(&executed(10, 6, &[4; 64], &[&pool, &other], true));
        rivals.executed(&executed(10, 9, &[5; 64], &[&pool], false));
        rivals.executed(&executed(11, 1, &[3; 64], &[&pool], true));
        let seen = rivals.take(&[5; 64]).expect("watched");
        assert_eq!(seen.ours, Some((10, 9)), "its own slot and index");
        assert_eq!(
            seen.rivals.len(),
            1,
            "an earlier slot, another account, a failure and a later writer don't count"
        );
        let rival = &seen.rivals[0];
        assert_eq!((rival.slot, rival.index, rival.accounts_shared), (10, 6, 1));
        assert_eq!(
            rival.priority_micro_lamports_per_cu, 1_000_000,
            "100,000 lamports over 100,000 units"
        );
        assert_eq!(rival.signer_gain_lamports, 3_000_000, "fees added back");
        assert_eq!(rivals.watched(), 0);
        assert!(rivals.take(&[5; 64]).is_none());
    }

    #[test]
    fn a_send_s_contest_leaves_its_strongest_rival_bid_on_its_accounts() {
        let rivals = Rivals::default();
        let (pool, other) = ([1u8; 32], [2u8; 32]);
        assert!(rivals.watch([7; 64], &[pool], 10));
        let writes: [&[u8]; 1] = [&pool];
        // In the contest: 100,000 lamports of priority over 100,000 units.
        rivals.executed(&executed(10, 3, &[8; 64], &writes, true));
        // Past the contest's two slots: another trade on the same pool.
        let mut late = executed(20, 0, &[9; 64], &writes, true);
        late.tip_lamports = 9_000_000;
        rivals.executed(&late);
        let seen = rivals.take(&[7; 64]).expect("watched");
        assert_eq!(seen.rivals.len(), 2, "both are evidence");
        let bid = rivals.strongest(&[pool], 0).expect("one contest");
        assert_eq!(
            bid.paid_lamports, 100_000,
            "the late tip isn't the contest's"
        );
        assert_eq!(bid.priority_micro_lamports_per_cu, 1_000_000);
        assert_eq!(rivals.strongest(&[other], 0), None);
        assert_eq!(rivals.strongest(&[pool], 11), None, "older than asked");
        // The record is bounded by accounts.
        let mut bids = Bids::default();
        for n in 0..=BID_ACCOUNTS_MAX {
            let mut account = [0u8; 32];
            account[..8].copy_from_slice(&(n as u64).to_le_bytes());
            bids.record(&HashSet::from([account]), Bid::default());
        }
        assert_eq!(bids.by_account.len(), BID_ACCOUNTS_MAX);
    }

    #[test]
    fn watches_and_rivals_are_bounded() {
        let rivals = Rivals::default();
        for i in 0..WATCHED_MAX {
            let mut signature = [0u8; 64];
            signature[0] = u8::try_from(i).unwrap();
            assert!(rivals.watch(signature, &[[1; 32]], 0));
        }
        assert!(
            !rivals.watch([200; 64], &[[1; 32]], 0),
            "refused past the bound"
        );
        let pool = [1u8; 32];
        for i in 0..(RIVALS_MAX + 5) {
            let mut signature = [100u8; 64];
            signature[1] = u8::try_from(i).unwrap();
            rivals.executed(&executed(
                1,
                u32::try_from(i).unwrap(),
                &signature,
                &[&pool],
                true,
            ));
        }
        let seen = rivals.take(&[0; 64]).unwrap();
        assert_eq!(seen.rivals.len(), RIVALS_MAX);
        assert_eq!(seen.more, 5);
        let accounts: Vec<Address> = (0..=u8::try_from(ACCOUNTS_MAX + 3).unwrap())
            .map(|i| [i; 32])
            .collect();
        let mut second = [0u8; 64];
        second[0] = 1;
        assert!(rivals.take(&second).is_some(), "a freed place");
        assert!(rivals.watch([201; 64], &accounts, 0));
    }
}
