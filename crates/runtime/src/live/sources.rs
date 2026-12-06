//! Where the runtime hears what the chain did (`docs/rfd/0006`).
//!
//! The validator's geyser callbacks are the feed's built-in source (index
//! [`GEYSER_SOURCE`]). An operator may add [`FeedSource`]s beside it: an
//! earlier shred feed, a relay's transaction stream. All of them hand events
//! to the same bounded feed, and the first notice of each slot stage wins
//! (`feed::SlotClocks`), so a faster source moves the step clocks and the
//! shred tip earlier and changes nothing else.
//!
//! A source sends only what it declared ([`Provides`]). Account writes come
//! from the geyser alone for now: another source's writes carry no validator
//! write version to order them against replay.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use mtx_core::feed::FeedEvent;
use tokio_util::sync::CancellationToken;

use super::{
    feed::{FeedSender, Handed},
    tape::TapeTransaction,
};

/// The geyser callbacks' index among the feed's sources.
pub const GEYSER_SOURCE: u8 = 0;

/// The most sources an operator may add: a few feeds race for each slot;
/// past that, they only cost the feed's bound.
pub const OPERATOR_SOURCES_MAX: usize = 4;

/// What a source may send.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Provides {
    /// Slot statuses and blocks.
    pub slots: bool,
    /// Transactions, for the tape.
    pub transactions: bool,
    /// Account writes: refused from operator sources for now.
    pub accounts: bool,
}

/// Something that tells the runtime what the chain did, beside the geyser.
pub trait FeedSource: Send + 'static {
    /// For logs. Operator text: it never enters the event protocol.
    fn label(&self) -> &str;

    /// What it will send; anything else is refused and counted.
    fn provides(&self) -> Provides;

    /// Start sending into `feed` until `stop` is cancelled. A thread it
    /// returns is joined when the runtime stops, so it must end promptly on
    /// `stop` and drop `feed`: the runtime ends once every feed is gone.
    fn start(
        self: Box<Self>,
        feed: SourceFeed,
        stop: CancellationToken,
    ) -> Result<Option<std::thread::JoinHandle<()>>, String>;
}

/// Why a source's event didn't reach the runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Outside what the source declared.
    Undeclared,
    /// The feed was full: counted as a drop, which pauses trading.
    Dropped,
    /// The runtime has stopped.
    Closed,
}

/// One source's counts, for its logs and the runtime's status.
#[derive(Debug, Default)]
pub struct SourceStats {
    pub handed: AtomicU64,
    pub dropped: AtomicU64,
    pub undeclared: AtomicU64,
}

/// A source's handle on the feed: it sends as its index, within what it
/// declared.
#[derive(Clone)]
pub struct SourceFeed {
    feed: FeedSender,
    index: u8,
    provides: Provides,
    stats: Arc<SourceStats>,
}

impl SourceFeed {
    pub(super) fn new(feed: FeedSender, index: u8, provides: Provides) -> Self {
        assert!(
            usize::from(index) <= OPERATOR_SOURCES_MAX,
            "bounded source index"
        );
        Self {
            feed,
            index,
            provides,
            stats: Arc::default(),
        }
    }

    pub fn index(&self) -> u8 {
        self.index
    }

    pub fn stats(&self) -> &Arc<SourceStats> {
        &self.stats
    }

    /// Hand `event` to the runtime, never waiting.
    pub fn send(&self, event: FeedEvent) -> Result<(), Refusal> {
        let declared = match &event {
            FeedEvent::Slot { .. } | FeedEvent::Block { .. } => self.provides.slots,
            FeedEvent::Account(_) => self.provides.accounts,
        };
        if !declared {
            self.stats.undeclared.fetch_add(1, Ordering::Relaxed);
            return Err(Refusal::Undeclared);
        }
        self.count(self.feed.send_from(self.index, event))
    }

    /// Whether a write to `address` is worth copying.
    pub fn watches(&self, address: &[u8]) -> bool {
        self.feed.watches(address)
    }

    /// Put a transaction on the tape, if this source declared transactions.
    pub fn tape(&self, transaction: TapeTransaction) -> Result<(), Refusal> {
        if !self.provides.transactions {
            self.stats.undeclared.fetch_add(1, Ordering::Relaxed);
            return Err(Refusal::Undeclared);
        }
        self.feed.tape().push(transaction);
        self.stats.handed.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn count(&self, handed: Handed) -> Result<(), Refusal> {
        match handed {
            Handed::Yes => {
                self.stats.handed.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Handed::Dropped => {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                Err(Refusal::Dropped)
            }
            Handed::Closed => Err(Refusal::Closed),
        }
    }
}

/// The operator's sources, started: stopped and joined with the runtime.
#[derive(Debug, Default)]
pub(super) struct Started {
    stop: CancellationToken,
    threads: Vec<(String, std::thread::JoinHandle<()>)>,
    stats: Vec<(String, Arc<SourceStats>)>,
}

/// Start `sources` on `feed`, as indexes 1 and up. Refused past
/// [`OPERATOR_SOURCES_MAX`], or for a source that would send accounts.
pub(super) fn start(
    sources: Vec<Box<dyn FeedSource>>,
    feed: &FeedSender,
) -> Result<Started, String> {
    if sources.len() > OPERATOR_SOURCES_MAX {
        return Err(format!("at most {OPERATOR_SOURCES_MAX} feed sources"));
    }
    let mut started = Started::default();
    for (source, index) in sources.into_iter().zip(1_u8..) {
        let (label, provides) = (source.label().to_string(), source.provides());
        if provides.accounts {
            started.stop();
            return Err(format!(
                "feed source {label}: account writes come from the geyser only"
            ));
        }
        let handle = SourceFeed::new(feed.clone(), index, provides);
        started.stats.push((label.clone(), handle.stats().clone()));
        match source.start(handle, started.stop.child_token()) {
            Ok(thread) => started
                .threads
                .extend(thread.map(|thread| (label.clone(), thread))),
            Err(error) => {
                started.stop();
                return Err(format!("feed source {label}: {error}"));
            }
        }
        tracing::info!(source = %label, index, ?provides, "feed source started");
    }
    Ok(started)
}

impl Started {
    /// Stop every source and wait for its thread: its feed is dropped then.
    pub(super) fn stop(&mut self) {
        self.stop.cancel();
        for (label, thread) in self.threads.drain(..) {
            if thread.join().is_err() {
                tracing::error!(source = %label, "a feed source's thread panicked");
            }
        }
        for (label, stats) in &self.stats {
            tracing::info!(
                source = %label,
                handed = stats.handed.load(Ordering::Relaxed),
                dropped = stats.dropped.load(Ordering::Relaxed),
                undeclared = stats.undeclared.load(Ordering::Relaxed),
                "feed source stopped"
            );
        }
        self.stats.clear();
    }
}

#[cfg(test)]
mod tests;
