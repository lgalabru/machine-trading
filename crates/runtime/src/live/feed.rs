//! The feed: what the chain did, handed from the threads that saw it (a
//! validator's, inside a geyser plugin) to the runtime's own thread, and
//! the accounts the runtime keeps from it.
//!
//! The sending side runs on threads that aren't ours and must never wait:
//! [`FeedSender::send`] drops an event the runtime has no room for, and
//! counts it. A feed that dropped anything is lossy, and what was read
//! from it can't be traded on.

use std::{
    collections::HashMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
};

use mtx_core::feed::{AccountWrite, Address, FeedEvent};

/// The most events that wait between the chain's threads and the runtime.
/// A slot of a session writes a few hundred watched accounts at most, so
/// this is minutes of a runtime that stopped reading, and about 64 MiB of
/// 1 KiB accounts at worst.
pub const FEED_EVENTS_MAX: usize = 1 << 16;

/// The most accounts the runtime watches. A market's reader needs at most
/// [`super::perp::ADDRESSES_MAX`] accounts, and the runtime reads up to
/// [`super::MARKETS_MAX`] configured markets, 32 strategies' and 256 watched
/// ones: 352 markets, 12,672 accounts if none were shared (most are: a
/// market's arena is every market's). Room for strategies added again
/// under new keys.
pub const WATCHED_ADDRESSES_MAX: usize = 16_384;

/// The accounts the runtime wants: the sender drops every other write
/// before copying it.
#[derive(Debug, Default)]
pub struct Watch {
    /// Each watched account, with who holds it watched (a [`Holder`] bit
    /// each): it stays watched while anyone does.
    addresses: RwLock<HashMap<Address, u8>>,
    /// The transactions of the program the tape keeps ([`super::tape`]).
    pub tape: super::tape::Tape,
    /// Watched transactions as rebuilt from shreds ([`super::deshred`]).
    pub deshreds: super::deshred::Deshreds,
    /// Pool accounts of the discovery venues ([`super::reactive::sightings`]).
    pub sightings: super::reactive::sightings::Sightings,
    /// Every write to a pool a scanning desk re-prices
    /// ([`super::reactive::touches`]).
    pub touches: super::reactive::touches::Touches,
    /// Whether triggers reactive desks asked about landed
    /// ([`super::reactive::outcomes`]).
    pub outcomes: super::reactive::outcomes::Outcomes,
    /// Who wrote a send's accounts before it ran ([`super::rivals`]).
    pub rivals: Arc<super::rivals::Rivals>,
}

/// Who holds an account watched. Each holds and lets go of its own: a pool
/// discovery evicts stays watched while the cache keeps it for a read, and
/// the reverse, where one shared set let either unwatch the other's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// The runtime's configured markets, for good.
    Configured,
    /// A strategy's own accounts, added while the runtime runs.
    Strategy,
    /// A reactive desk's discovered pools and bridges.
    Discovery,
    /// Accounts the cached reads kept after reading them through.
    Adopted,
}

impl Holder {
    fn bit(self) -> u8 {
        match self {
            Holder::Configured => 1,
            Holder::Strategy => 2,
            Holder::Discovery => 4,
            Holder::Adopted => 8,
        }
    }
}

impl Watch {
    pub fn new(addresses: impl IntoIterator<Item = Address>) -> Self {
        let addresses: HashMap<Address, u8> = addresses
            .into_iter()
            .map(|address| (address, Holder::Configured.bit()))
            .collect();
        assert!(
            addresses.len() <= WATCHED_ADDRESSES_MAX,
            "the configured markets are bounded well under the watch's bound"
        );
        Self {
            addresses: RwLock::new(addresses),
            tape: super::tape::Tape::default(),
            deshreds: super::deshred::Deshreds::default(),
            sightings: super::reactive::sightings::Sightings::default(),
            touches: super::reactive::touches::Touches::default(),
            outcomes: super::reactive::outcomes::Outcomes::default(),
            rivals: Arc::new(super::rivals::Rivals::default()),
        }
    }

    /// Watch one more account for `holder`. Refused past
    /// [`WATCHED_ADDRESSES_MAX`] accounts.
    pub fn add(&self, address: Address, holder: Holder) -> Result<(), String> {
        let mut addresses = self
            .addresses
            .write()
            .expect("the watch lock is never held across a panic");
        if addresses.len() >= WATCHED_ADDRESSES_MAX && !addresses.contains_key(&address) {
            return Err(format!(
                "the runtime watches {WATCHED_ADDRESSES_MAX} accounts already"
            ));
        }
        *addresses.entry(address).or_default() |= holder.bit();
        Ok(())
    }

    /// `holder` lets go of one account: unwatched once nobody holds it.
    pub fn remove(&self, address: &Address, holder: Holder) {
        let mut addresses = self
            .addresses
            .write()
            .expect("the watch lock is never held across a panic");
        if let Some(holders) = addresses.get_mut(address) {
            *holders &= !holder.bit();
            if *holders == 0 {
                addresses.remove(address);
            }
        }
    }

    /// Whether `address` is watched. Anything that isn't 32 bytes isn't.
    pub fn has(&self, address: &[u8]) -> bool {
        let Ok(address) = Address::try_from(address) else {
            return false;
        };
        self.addresses
            .read()
            .expect("the watch lock is never held across a panic")
            .contains_key(&address)
    }
}

/// The chain's side of the feed. Cheap to clone; safe to call from any
/// thread.
#[derive(Debug, Clone)]
pub struct FeedSender {
    events: SyncSender<FeedEvent>,
    watch: Arc<Watch>,
    dropped: Arc<AtomicU64>,
    /// Events handed to the runtime so far.
    sent: Arc<AtomicU64>,
    /// The newest slot the chain told of.
    notified_slot: Arc<AtomicU64>,
    /// When each recent slot was told of, and applied.
    clocks: Arc<SlotClocks>,
}

/// Whether a slot's status means the node has a bank for it: what the
/// strategies step on, since the accounts they read are that bank's. A slot
/// whose shreds have only started arriving is the cluster's tip, ahead of
/// the accounts while the node catches up; a dead or merely completed one
/// has no bank to read.
pub fn banked(status: mtx_core::feed::SlotStatus) -> bool {
    !matches!(
        status,
        mtx_core::feed::SlotStatus::FirstShredReceived
            | mtx_core::feed::SlotStatus::Completed
            | mtx_core::feed::SlotStatus::Dead
    )
}

/// Slots whose times are kept: about two minutes of ~210 ms slots, more
/// than a step ever looks back.
pub const SLOT_CLOCKS_MAX: usize = 512;

/// When the validator told the plugin of each recent slot's stages (its
/// first shred, its last, its first banked status) and when the runtime's
/// feed applied a banked status of it: where a step's
/// [`mtx_core::events::StepTimings`] and [`mtx_core::events::SlotArrival`]
/// start. It also keeps the shred tip, the newest slot whose first shred
/// arrived: the cluster's slot as this node can see it.
#[derive(Debug, Default)]
pub struct SlotClocks {
    slots: std::sync::Mutex<Clocks>,
}

#[derive(Debug, Default)]
struct Clocks {
    /// In the order slots were first told of, oldest first: a slot's shreds
    /// may start arriving while an older one is still replaying.
    ring: std::collections::VecDeque<SlotClock>,
    tip: Option<ShredTip>,
    /// How many slots' first shred each source told of first, by source
    /// index ([`super::sources`]).
    first_shred_wins: [u64; SOURCES_MAX],
}

/// The feed's sources: the geyser and the operator's.
pub const SOURCES_MAX: usize = 1 + super::sources::OPERATOR_SOURCES_MAX;

/// One slot's stages, each the first time the validator told of it.
#[derive(Debug, Clone, Copy)]
pub struct SlotClock {
    pub slot: u64,
    /// Its leader's first shred reached this node.
    pub first_shred: Option<std::time::Instant>,
    /// The source that told of it first.
    pub first_shred_source: Option<u8>,
    /// Its last shred did.
    pub completed: Option<std::time::Instant>,
    /// The validator's first banked status of it ([`banked`]).
    pub notified: Option<std::time::Instant>,
    /// The first watched transaction rebuilt from its shreds
    /// ([`super::deshred`]), before replay.
    pub first_deshred: Option<std::time::Instant>,
    /// The runtime's feed applied that status.
    pub applied: Option<std::time::Instant>,
}

/// The newest slot whose first shred arrived, and when it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShredTip {
    pub slot: u64,
    pub at: std::time::Instant,
}

impl SlotClocks {
    /// The validator told of `slot` at `status`: each stage is kept the
    /// first time only.
    fn notified(
        &self,
        slot: u64,
        status: mtx_core::feed::SlotStatus,
        at: std::time::Instant,
        source: u8,
    ) {
        assert!(usize::from(source) < SOURCES_MAX, "a bounded source index");
        use mtx_core::feed::SlotStatus;
        // Poisoned: a thread panicked holding it. Clocks are a step's
        // timings, not its inputs, so none is kept rather than trust it.
        let Ok(mut clocks) = self.slots.lock() else {
            return;
        };
        if status == SlotStatus::FirstShredReceived && clocks.tip.is_none_or(|tip| slot > tip.slot)
        {
            clocks.tip = Some(ShredTip { slot, at });
        }
        let clock = clocks.entry(slot);
        if status == SlotStatus::FirstShredReceived && clock.first_shred.is_none() {
            clock.first_shred_source = Some(source);
            clocks.first_shred_wins[usize::from(source)] += 1;
            let clock = clocks.entry(slot);
            clock.first_shred = Some(at);
            return;
        }
        let stage = match status {
            SlotStatus::FirstShredReceived => &mut clock.first_shred,
            SlotStatus::Completed => &mut clock.completed,
            SlotStatus::Dead => return,
            banked_status => {
                debug_assert!(banked(banked_status), "every other status is banked");
                &mut clock.notified
            }
        };
        stage.get_or_insert(at);
    }

    /// A watched transaction of `slot` was rebuilt from shreds: kept the
    /// first time.
    fn deshredded(&self, slot: u64, at: std::time::Instant) {
        // Poisoned: as in `notified`, a timing is left out.
        let Ok(mut clocks) = self.slots.lock() else {
            return;
        };
        clocks.entry(slot).first_deshred.get_or_insert(at);
    }

    /// The feed applied a banked status of `slot`: kept the first time.
    pub fn applied(&self, slot: u64, at: std::time::Instant) {
        // Poisoned: as in `notified`, a timing is left out.
        let Ok(mut clocks) = self.slots.lock() else {
            return;
        };
        if let Some(clock) = clocks.ring.iter_mut().rev().find(|c| c.slot == slot) {
            clock.applied.get_or_insert(at);
        }
    }

    pub fn get(&self, slot: u64) -> Option<SlotClock> {
        // Poisoned: no clock, and the step is timed from its wake.
        let clocks = self.slots.lock().ok()?;
        clocks.ring.iter().rev().find(|c| c.slot == slot).copied()
    }

    /// The newest slot whose first shred arrived: none before the validator
    /// reports shreds (an older validator, a recorded feed).
    pub fn tip(&self) -> Option<ShredTip> {
        self.slots.lock().ok()?.tip
    }

    /// How many slots' first shred each source told of first, by index.
    pub fn first_shred_wins(&self) -> [u64; SOURCES_MAX] {
        self.slots
            .lock()
            .map(|clocks| clocks.first_shred_wins)
            .unwrap_or_default()
    }
}

impl Clocks {
    /// `slot`'s clock, made if the ring has none: the oldest is dropped to
    /// make room.
    fn entry(&mut self, slot: u64) -> &mut SlotClock {
        let found = self.ring.iter().rposition(|c| c.slot == slot);
        let index = match found {
            Some(index) => index,
            None => {
                if self.ring.len() == SLOT_CLOCKS_MAX {
                    self.ring.pop_front();
                }
                self.ring.push_back(SlotClock {
                    slot,
                    first_shred: None,
                    first_shred_source: None,
                    completed: None,
                    notified: None,
                    first_deshred: None,
                    applied: None,
                });
                self.ring.len() - 1
            }
        };
        assert!(self.ring.len() <= SLOT_CLOCKS_MAX, "the clocks are a ring");
        &mut self.ring[index]
    }
}

impl FeedSender {
    /// Whether a write to `address` is worth copying.
    pub fn watches(&self, address: &[u8]) -> bool {
        self.watch.has(address)
    }

    /// An account write offered to discovery: kept only if it is a pool of
    /// a watched venue ([`super::reactive::sightings::Sightings::offer`]).
    pub fn sight(&self, owner: &[u8], address: &[u8], slot: u64, data: &[u8]) {
        self.watch.sightings.offer(owner, address, slot, data);
        self.watch.touches.offer(address, slot);
    }

    /// A transaction rebuilt from shreds: kept, and its slot's clock noted,
    /// only if one of its keys is watched. Never waits.
    pub fn deshredded(&self, transaction: mtx_core::feed::DeshredTransaction) {
        if !transaction
            .account_keys
            .iter()
            .any(|key| self.watch.has(key))
        {
            return;
        }
        self.clocks
            .deshredded(transaction.slot, std::time::Instant::now());
        self.watch.deshreds.push(transaction);
    }

    /// A shred reader's candidate of `signature` failed its signature
    /// check: nothing may act on it.
    pub fn forged(&self, signature: &[u8; 64]) {
        self.watch.deshreds.forged(signature);
    }

    /// The ring of watched deshredded transactions, for a reader.
    pub fn deshreds(&self) -> &super::deshred::Deshreds {
        &self.watch.deshreds
    }

    /// Where the transactions of [`super::tape::Tape::program`] go: apart
    /// from the account feed, so a busy tape never drops an account write.
    pub fn tape(&self) -> &super::tape::Tape {
        &self.watch.tape
    }

    /// The host executed `signature`, using `compute_units`: for the
    /// triggers and cycles reactive desks asked about. Costs one atomic load
    /// when none are asked.
    pub fn executed<Line: AsRef<str>>(
        &self,
        signature: &[u8],
        succeeded: bool,
        compute_units: u64,
        logs: Option<&[Line]>,
    ) {
        self.watch
            .outcomes
            .executed(signature, succeeded, compute_units, logs);
    }

    /// Whether any send is watched for rivals: the host builds an
    /// [`super::rivals::Executed`] only then.
    pub fn rivals_watched(&self) -> bool {
        self.watch.rivals.watched() > 0
    }

    /// The host executed a transaction: for sends watched for rivals.
    pub fn rival(&self, executed: &super::rivals::Executed<'_>) {
        self.watch.rivals.executed(executed);
    }

    /// Hand `event` to the runtime as the geyser, without waiting. With no
    /// room, the event is dropped and counted. A runtime that stopped takes
    /// nothing, and that isn't a loss.
    pub fn send(&self, event: FeedEvent) {
        // The counts above are the outcome; the geyser has nothing to add.
        let _ = self.send_from(super::sources::GEYSER_SOURCE, event);
    }

    /// Hand `event` to the runtime as source `source`, without waiting.
    pub(super) fn send_from(&self, source: u8, event: FeedEvent) -> Handed {
        if let FeedEvent::Slot { slot, status, .. } = &event {
            self.notified_slot.fetch_max(*slot, Ordering::Release);
            self.clocks
                .notified(*slot, *status, std::time::Instant::now(), source);
        }
        match self.events.try_send(event) {
            Ok(()) => {
                self.sent.fetch_add(1, Ordering::Release);
                Handed::Yes
            }
            // The runtime stopped: nothing reads the cache, so nothing is lost.
            Err(TrySendError::Disconnected(_)) => Handed::Closed,
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Handed::Dropped
            }
        }
    }
}

/// What became of an event handed to the feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Handed {
    Yes,
    Dropped,
    Closed,
}

/// The runtime's side of the feed.
#[derive(Debug)]
pub struct FeedReceiver {
    events: Receiver<FeedEvent>,
    dropped: Arc<AtomicU64>,
    progress: FeedProgress,
}

/// How far the runtime has got through what the feed was handed: what a
/// step that must see every write so far waits on ([`FeedProgress::settle`]).
#[derive(Debug, Clone)]
pub struct FeedProgress {
    sent: Arc<AtomicU64>,
    applied: Arc<AtomicU64>,
    dropped: Arc<AtomicU64>,
    /// The newest slot the chain told of, and the newest the runtime has
    /// applied.
    notified_slot: Arc<AtomicU64>,
    applied_slot: Arc<AtomicU64>,
    /// The newest slot the runtime has applied as processed (replayed, the
    /// heaviest fork's newest): every account write of it is in the cache,
    /// since a slot's writes reach the feed before its processed status, and
    /// the node's RPC answers at it.
    processed_slot: Arc<AtomicU64>,
    clocks: Arc<SlotClocks>,
}

/// How often [`FeedProgress::settle`] looks again.
const SETTLE_LOOKS_EVERY: std::time::Duration = std::time::Duration::from_micros(200);

impl FeedProgress {
    /// The newest slot the runtime has applied.
    pub fn newest_applied_slot(&self) -> u64 {
        self.applied_slot.load(Ordering::Acquire)
    }

    /// The newest slot the runtime has applied as processed: the cache
    /// holds that slot's state of every watched account.
    pub fn newest_processed_slot(&self) -> u64 {
        self.processed_slot.load(Ordering::Acquire)
    }

    /// When recent slots were told of and applied.
    pub fn clocks(&self) -> &SlotClocks {
        &self.clocks
    }

    /// How many events the senders dropped so far: above 0, the cache may
    /// be stale, and nothing read from it should be traded on.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// How many slots the runtime is behind what the chain told of: the
    /// slots still waiting in the feed. A runtime that far behind reads a
    /// market that has moved on.
    pub fn slots_behind(&self) -> u64 {
        self.notified_slot
            .load(Ordering::Acquire)
            .saturating_sub(self.applied_slot.load(Ordering::Acquire))
    }

    /// Wait until the runtime has applied every event handed to the feed
    /// before this call, for at most `within`: whether it did. Events sent
    /// after the call aren't waited for, so a busy chain can't hold it.
    pub fn settle(&self, within: std::time::Duration) -> bool {
        let target = self.sent.load(Ordering::Acquire);
        let deadline = std::time::Instant::now() + within;
        while self.applied.load(Ordering::Acquire) < target {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(SETTLE_LOOKS_EVERY);
        }
        true
    }
}

impl FeedReceiver {
    /// The next event, waiting for it: `None` once every sender is gone.
    pub fn next(&self) -> Option<FeedEvent> {
        // `recv` fails only when every sender is gone: the feed's end.
        self.events.recv().ok()
    }

    /// How many events the senders dropped so far.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Say the last event [`FeedReceiver::next`] gave is applied.
    pub fn applied(&self) {
        self.progress.applied.fetch_add(1, Ordering::Release);
    }

    /// Say a slot event for `slot` is applied: the runtime has caught up
    /// with the chain that far.
    pub fn applied_slot(&self, slot: u64) {
        self.progress
            .applied_slot
            .fetch_max(slot, Ordering::Release);
    }

    /// Say a banked status of `slot` is applied: when it was, for its
    /// steps' timings.
    pub fn slot_banked(&self, slot: u64) {
        self.progress
            .clocks
            .applied(slot, std::time::Instant::now());
    }

    /// Say a processed status of `slot` is applied: the cache holds every
    /// write of it.
    pub fn slot_processed(&self, slot: u64) {
        self.progress
            .processed_slot
            .fetch_max(slot, Ordering::Release);
    }

    /// A handle on how far the runtime has got, for another thread.
    pub fn progress(&self) -> FeedProgress {
        self.progress.clone()
    }
}

/// A feed of at most [`FEED_EVENTS_MAX`] waiting events, for the accounts
/// of `watch`.
pub fn channel(watch: Arc<Watch>) -> (FeedSender, FeedReceiver) {
    let (sender, receiver) = sync_channel(FEED_EVENTS_MAX);
    let dropped = Arc::new(AtomicU64::new(0));
    let sent = Arc::new(AtomicU64::new(0));
    let notified_slot = Arc::new(AtomicU64::new(0));
    let clocks = Arc::new(SlotClocks::default());
    (
        FeedSender {
            events: sender,
            watch,
            dropped: dropped.clone(),
            sent: sent.clone(),
            notified_slot: notified_slot.clone(),
            clocks: clocks.clone(),
        },
        FeedReceiver {
            events: receiver,
            dropped: dropped.clone(),
            progress: FeedProgress {
                sent,
                applied: Arc::new(AtomicU64::new(0)),
                dropped,
                notified_slot,
                applied_slot: Arc::new(AtomicU64::new(0)),
                processed_slot: Arc::new(AtomicU64::new(0)),
                clocks,
            },
        },
    )
}

/// The watched accounts, each as its latest write left it.
///
/// Each account's bytes are behind an [`Arc`]: a reader takes the accounts
/// it needs under the cache's lock (a reference count each) and decodes
/// them after letting go, so a strategy's read never holds the feed's
/// writes, nor another strategy's read, for as long as a decode takes.
#[derive(Debug, Default)]
pub struct AccountCache {
    accounts: HashMap<Address, Held>,
    /// Each account's latest write from a slot before its latest's: what
    /// it was as the slot replaying now began. The processed state a
    /// cached read serves is usually this one for an account written in
    /// every slot (a busy pool, the clock), whose latest write is past it.
    /// Its keys are among `accounts`'.
    earlier: HashMap<Address, Held>,
}

#[derive(Debug, Clone)]
struct Held {
    owner: Address,
    lamports: u64,
    slot: u64,
    write_version: u64,
    data: Arc<Vec<u8>>,
}

/// One cached account, its bytes shared with the cache.
#[derive(Debug, Clone)]
pub struct CachedAccount {
    pub owner: Address,
    pub lamports: u64,
    /// The slot of the write it is.
    pub slot: u64,
    pub data: Arc<Vec<u8>>,
}

/// Accounts a read decodes: the cache under its lock, or a [`Snapshot`]
/// taken from it.
pub trait Accounts {
    fn data(&self, address: &Address) -> Option<&[u8]>;
}

impl Accounts for AccountCache {
    fn data(&self, address: &Address) -> Option<&[u8]> {
        AccountCache::data(self, address)
    }
}

/// Some accounts of the cache as they stood when it was taken, held
/// without the cache's lock.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    accounts: HashMap<Address, Held>,
}

impl Accounts for Snapshot {
    fn data(&self, address: &Address) -> Option<&[u8]> {
        existing(self.accounts.get(address)).map(|held| held.data.as_slice())
    }
}

impl Snapshot {
    /// Account ownership and write provenance retained with the immutable
    /// bytes. `None` for an account that doesn't exist, as [`Accounts::data`].
    pub fn account(&self, address: &Address) -> Option<(Address, u64, &[u8])> {
        existing(self.accounts.get(address))
            .map(|held| (held.owner, held.slot, held.data.as_slice()))
    }
}

/// `held`, unless it stands for an account that doesn't exist. The cache
/// keeps a closed account, or one the node answered absent, as a write
/// with no lamports (so a later write of it is still ordered against it);
/// no live account has none, and a reader must see it as absent, as the
/// node and [`super::cached_reads::CachedReads`] do. Handing out its empty
/// bytes made every static Whirlpool's never-created oracle decode as an
/// oracle and fail.
fn existing(held: Option<&Held>) -> Option<&Held> {
    held.filter(|held| held.lamports > 0)
}

impl AccountCache {
    /// Keep `write` if it is the account's latest: a later slot, or the
    /// same slot and no lower a write version. Returns whether it was kept.
    pub fn apply(&mut self, write: AccountWrite) -> bool {
        self.keep(
            write.address,
            Held {
                owner: write.owner,
                lamports: write.lamports,
                slot: write.slot,
                write_version: write.write_version,
                // The write's bytes move in: no copy.
                data: Arc::new(write.data),
            },
        )
    }

    fn keep(&mut self, address: Address, write: Held) -> bool {
        // The sender copies only watched accounts, and the backfill reads
        // only those: the cache is bounded by the watch.
        debug_assert!(
            self.accounts.len() <= WATCHED_ADDRESSES_MAX,
            "the cache holds watched accounts only"
        );
        let latest = self.accounts.get(&address);
        let is_latest = latest.is_none_or(|held| {
            (write.slot, write.write_version) >= (held.slot, held.write_version)
        });
        if is_latest {
            if let Some(replaced) = self.accounts.insert(address, write.clone())
                && replaced.slot < write.slot
            {
                // A new slot's first write: the last of an earlier slot.
                self.earlier.insert(address, replaced);
            }
        } else {
            // A write of an earlier slot told late (another fork's bank, or
            // a backfill), when it is the latest before the latest's slot.
            let latest_slot = latest.expect("not the latest of none").slot;
            let is_earlier = write.slot < latest_slot
                && self.earlier.get(&address).is_none_or(|held| {
                    (write.slot, write.write_version) >= (held.slot, held.write_version)
                });
            if is_earlier {
                self.earlier.insert(address, write);
            }
        }
        debug_assert!(
            self.earlier.len() <= self.accounts.len(),
            "an earlier write is an account's"
        );
        is_latest
    }

    /// The account's latest write at or before `slot`: its latest, or the
    /// last of an earlier slot when the latest is past `slot`. `None` when
    /// neither is: nothing known of it then.
    pub fn account_at(&self, address: &Address, slot: u64) -> Option<CachedAccount> {
        let latest = self.accounts.get(address)?;
        let held = if latest.slot <= slot {
            latest
        } else {
            self.earlier.get(address).filter(|held| held.slot <= slot)?
        };
        assert!(held.slot <= slot, "a write at or before the slot");
        Some(CachedAccount {
            owner: held.owner,
            lamports: held.lamports,
            slot: held.slot,
            data: held.data.clone(),
        })
    }

    /// The account's data, if a write of it was seen and the account
    /// exists (see [`existing`]).
    pub fn data(&self, address: &Address) -> Option<&[u8]> {
        existing(self.accounts.get(address)).map(|held| held.data.as_slice())
    }

    /// `addresses` as they stand, to read without the cache's lock: a
    /// reference count each. An address never written is left out.
    pub fn snapshot(&self, addresses: &[Address]) -> Snapshot {
        Snapshot {
            accounts: addresses
                .iter()
                .filter_map(|address| Some((*address, self.accounts.get(address)?.clone())))
                .collect(),
        }
    }

    /// Keep every write of `other` that is the latest of its account.
    pub fn merge(&mut self, other: AccountCache) {
        for (address, write) in other.accounts {
            self.keep(address, write);
        }
    }

    /// The account as its latest write left it, its bytes shared, not
    /// copied: what a read-through client serves
    /// ([`super::cached_reads::CachedReads`]).
    pub fn account(&self, address: &Address) -> Option<CachedAccount> {
        self.accounts.get(address).map(|held| CachedAccount {
            owner: held.owner,
            lamports: held.lamports,
            slot: held.slot,
            data: held.data.clone(),
        })
    }

    /// The slot of the account's latest write.
    pub fn slot(&self, address: &Address) -> Option<u64> {
        self.accounts.get(address).map(|held| held.slot)
    }

    pub fn len(&self) -> usize {
        self.accounts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use mtx_core::feed::SlotStatus;

    use super::*;

    fn deshredded(slot: u64, keys: Vec<Address>) -> mtx_core::feed::DeshredTransaction {
        mtx_core::feed::DeshredTransaction {
            slot,
            // Each its own: a repeat is dropped.
            signature: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let mut signature = [0u8; 64];
                let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                signature[..8].copy_from_slice(&n.to_le_bytes());
                signature
            },
            account_keys: keys,
            instructions: Vec::new(),
            shreds: Some((0, 32)),
            stamps: None,
        }
    }

    #[test]
    fn only_watched_deshredded_transactions_are_kept_and_the_first_one_is_clocked() {
        let watched = [9; 32];
        let (sender, _receiver) = channel(Arc::new(Watch::new([watched])));
        sender.deshredded(deshredded(5, vec![[1; 32], [2; 32]]));
        assert!(
            sender.clocks.get(5).is_none(),
            "an unwatched transaction leaves no trace"
        );
        let (read, _) = sender.deshreds().since(Some(0));
        assert!(read.transactions.is_empty());
        sender.deshredded(deshredded(5, vec![[1; 32], watched]));
        let first = sender.clocks.get(5).unwrap().first_deshred.unwrap();
        sender.deshredded(deshredded(5, vec![watched]));
        assert_eq!(
            sender.clocks.get(5).unwrap().first_deshred,
            Some(first),
            "the first one wins"
        );
        let (read, _) = sender.deshreds().since(Some(0));
        assert_eq!(read.transactions.len(), 2);
    }

    #[test]
    fn a_deshred_flood_never_makes_the_account_feed_lossy() {
        let watched = [9; 32];
        let (sender, receiver) = channel(Arc::new(Watch::new([watched])));
        for slot in 0..(super::super::deshred::DESHRED_TRANSACTIONS_MAX as u64 * 2) {
            sender.deshredded(deshredded(slot, vec![watched]));
        }
        assert_eq!(
            receiver.dropped(),
            0,
            "deshred overflow is the ring's, not the feed's"
        );
        let (read, _) = sender.deshreds().since(Some(0));
        assert!(read.missed > 0, "the ring says what it dropped");
    }

    #[test]
    fn a_slot_s_clock_keeps_each_stage_the_first_time() {
        let clocks = SlotClocks::default();
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        clocks.notified(10, SlotStatus::FirstShredReceived, at(0), 0);
        // The next leader's shreds start while 10 is still arriving.
        clocks.notified(11, SlotStatus::FirstShredReceived, at(300), 0);
        clocks.notified(10, SlotStatus::Completed, at(350), 0);
        clocks.notified(10, SlotStatus::CreatedBank, at(360), 0);
        clocks.notified(10, SlotStatus::Processed, at(420), 0);
        clocks.notified(10, SlotStatus::FirstShredReceived, at(500), 0);
        clocks.applied(10, at(361));
        clocks.applied(10, at(421));
        let clock = clocks.get(10).unwrap();
        assert_eq!(clock.first_shred, Some(at(0)));
        assert_eq!(clock.completed, Some(at(350)));
        assert_eq!(clock.notified, Some(at(360)), "the first banked status");
        assert_eq!(clock.applied, Some(at(361)));
        assert_eq!(
            clocks.tip(),
            Some(ShredTip {
                slot: 11,
                at: at(300)
            })
        );
        let next = clocks.get(11).unwrap();
        assert_eq!((next.completed, next.notified), (None, None));
    }

    #[test]
    fn the_shred_tip_never_goes_back_and_dead_slots_leave_no_stage() {
        let clocks = SlotClocks::default();
        let start = Instant::now();
        assert_eq!(clocks.tip(), None, "no shreds reported yet");
        clocks.notified(20, SlotStatus::FirstShredReceived, start, 0);
        clocks.notified(
            19,
            SlotStatus::FirstShredReceived,
            start + Duration::from_millis(5),
            0,
        );
        assert_eq!(clocks.tip().map(|tip| tip.slot), Some(20));
        clocks.notified(21, SlotStatus::Dead, start, 0);
        let dead = clocks.get(21).unwrap();
        assert!(dead.first_shred.is_none() && dead.notified.is_none());
        // A clock applied before the validator told of it isn't made up.
        clocks.applied(30, start);
        assert!(clocks.get(30).is_none());
    }

    #[test]
    fn the_clocks_keep_the_newest_slots_only() {
        let clocks = SlotClocks::default();
        let start = Instant::now();
        let extra = 3_u64;
        for slot in 0..SLOT_CLOCKS_MAX as u64 + extra {
            clocks.notified(slot, SlotStatus::FirstShredReceived, start, 0);
        }
        assert!(clocks.get(extra - 1).is_none(), "the oldest was dropped");
        assert!(clocks.get(extra).is_some());
        assert_eq!(
            clocks.slots.lock().unwrap().ring.len(),
            SLOT_CLOCKS_MAX,
            "the ring never grows past its bound"
        );
    }

    fn write(address: u8, slot: u64, write_version: u64, byte: u8) -> AccountWrite {
        AccountWrite {
            slot,
            address: [address; 32],
            owner: [0; 32],
            lamports: 1,
            data: vec![byte],
            write_version,
        }
    }

    #[test]
    fn an_account_stays_watched_while_anyone_holds_it() {
        let watch = Watch::new([[1; 32]]);
        watch.add([2; 32], Holder::Discovery).unwrap();
        watch.add([2; 32], Holder::Adopted).unwrap();
        watch.add([2; 32], Holder::Adopted).unwrap();
        // The cache letting go of a pool discovery still watches.
        watch.remove(&[2; 32], Holder::Adopted);
        assert!(watch.has(&[2; 32]), "discovery still holds it");
        watch.remove(&[2; 32], Holder::Discovery);
        assert!(!watch.has(&[2; 32]), "nobody holds it");
        // Nobody else's letting go unwatches a configured market.
        watch.remove(&[1; 32], Holder::Discovery);
        assert!(watch.has(&[1; 32]));
        watch.remove(&[3; 32], Holder::Adopted);
        assert!(!watch.has(&[3; 32]), "never watched");
    }

    #[test]
    fn an_account_is_read_as_it_stood_at_a_slot_before_its_latest_write() {
        let mut cache = AccountCache::default();
        let data = |cache: &AccountCache, slot| cache.account_at(&[1; 32], slot).map(|a| a.data[0]);
        assert!(cache.apply(write(1, 10, 1, 0xA)));
        assert!(
            cache.apply(write(1, 10, 2, 0xB)),
            "a later write of its slot"
        );
        assert_eq!(data(&cache, 9), None, "nothing at or before 9");
        assert_eq!(data(&cache, 10), Some(0xB));
        assert!(cache.apply(write(1, 12, 1, 0xC)));
        assert_eq!(data(&cache, 11), Some(0xB), "slot 10's last write");
        assert_eq!(data(&cache, 12), Some(0xC));
        // A slot between, told late: not the latest, but the earlier write.
        assert!(!cache.apply(write(1, 11, 1, 0xD)));
        assert_eq!(data(&cache, 11), Some(0xD));
        assert_eq!(data(&cache, 10), None, "only one earlier write is kept");
        // Two slots past: the earlier write is the first's.
        assert!(cache.apply(write(1, 13, 1, 0xE)));
        assert_eq!(data(&cache, 12), Some(0xC));
        assert_eq!(data(&cache, 11), None);
        assert_eq!(
            cache.data(&[1; 32]),
            Some(&[0xE][..]),
            "reads see the latest"
        );
    }

    #[test]
    fn the_cache_keeps_the_latest_write_whatever_order_they_come_in() {
        let mut cache = AccountCache::default();
        assert!(cache.apply(write(1, 10, 5, 1)));
        // An earlier slot, and an earlier write of the same slot: stale.
        assert!(!cache.apply(write(1, 9, 9, 2)));
        assert!(!cache.apply(write(1, 10, 4, 3)));
        assert_eq!(cache.data(&[1; 32]), Some(&[1][..]));
        // The same slot and version again (a host that numbers no writes),
        // and a later slot: both replace it.
        assert!(cache.apply(write(1, 10, 5, 4)));
        assert!(cache.apply(write(1, 11, 0, 5)));
        assert_eq!(cache.data(&[1; 32]), Some(&[5][..]));
        assert_eq!(cache.slot(&[1; 32]), Some(11));
        assert_eq!(cache.data(&[2; 32]), None);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn the_watch_knows_its_accounts_and_takes_more() {
        let watch = Watch::new([[1; 32]]);
        assert!(watch.has(&[1; 32]));
        assert!(!watch.has(&[2; 32]));
        assert!(!watch.has(&[1; 31]), "not an address");
        watch.add([2; 32], Holder::Strategy).unwrap();
        assert!(watch.has(&[2; 32]));
    }

    #[test]
    fn the_watch_refuses_accounts_past_its_bound_but_not_one_it_has() {
        let watch = Watch::new((0..WATCHED_ADDRESSES_MAX as u32).map(|n| {
            let mut address = [0; 32];
            address[..4].copy_from_slice(&n.to_le_bytes());
            address
        }));
        assert!(watch.add([0xff; 32], Holder::Strategy).is_err());
        assert!(
            watch.add([0; 32], Holder::Strategy).is_ok(),
            "already watched"
        );
        assert!(!watch.has(&[0xff; 32]));
    }

    #[test]
    fn settling_waits_for_what_was_sent_before_and_nothing_after() {
        let (sender, receiver) = channel(Arc::new(Watch::default()));
        let progress = receiver.progress();
        // Nothing sent: settled at once.
        assert!(progress.settle(std::time::Duration::ZERO));
        sender.send(FeedEvent::Account(write(1, 1, 0, 1)));
        sender.send(FeedEvent::Account(write(1, 2, 0, 2)));
        // Two sent, none applied: not settled.
        assert!(!progress.settle(std::time::Duration::from_millis(5)));
        let applier = std::thread::spawn(move || {
            for _ in 0..2 {
                receiver.next().unwrap();
                receiver.applied();
            }
            receiver
        });
        assert!(progress.settle(std::time::Duration::from_secs(5)));
        let _receiver = applier.join().unwrap();
        // A third, not applied: not settled.
        sender.send(FeedEvent::Account(write(1, 3, 0, 3)));
        assert!(!progress.settle(std::time::Duration::from_millis(5)));
    }

    #[test]
    fn a_runtime_behind_the_chain_knows_by_how_many_slots() {
        let (sender, receiver) = channel(Arc::new(Watch::default()));
        let progress = receiver.progress();
        let slot = |slot| FeedEvent::Slot {
            slot,
            parent: None,
            status: SlotStatus::Processed,
        };
        sender.send(slot(10));
        sender.send(slot(14));
        assert_eq!(progress.slots_behind(), 14);
        receiver.applied_slot(10);
        assert_eq!(progress.slots_behind(), 4);
        receiver.applied_slot(14);
        assert_eq!(progress.slots_behind(), 0);
    }

    #[test]
    fn a_full_feed_drops_and_counts_instead_of_waiting() {
        let (sender, receiver) = channel(Arc::new(Watch::default()));
        let slot = |slot| FeedEvent::Slot {
            slot,
            parent: None,
            status: SlotStatus::Processed,
        };
        for n in 0..FEED_EVENTS_MAX as u64 + 3 {
            sender.send(slot(n));
        }
        assert_eq!(receiver.dropped(), 3);
        // What was kept is the oldest, in order.
        assert_eq!(receiver.next(), Some(slot(0)));
        assert_eq!(receiver.next(), Some(slot(1)));
        drop(sender);
        let mut left = 2;
        while receiver.next().is_some() {
            left += 1;
        }
        assert_eq!(left, FEED_EVENTS_MAX);
    }

    #[test]
    fn a_stopped_runtime_is_not_a_loss() {
        let (sender, receiver) = channel(Arc::new(Watch::default()));
        let dropped = receiver.dropped.clone();
        drop(receiver);
        sender.send(FeedEvent::Slot {
            slot: 1,
            parent: None,
            status: SlotStatus::Rooted,
        });
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
    }
}
