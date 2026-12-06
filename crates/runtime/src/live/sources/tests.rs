use std::sync::Arc;

use mtx_core::feed::{AccountWrite, FeedEvent, SlotStatus};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::live::feed::{self, Watch};

/// A source that sends a first shred for `slot` and stops when told.
struct Shreds {
    slot: u64,
    provides: Provides,
}

impl FeedSource for Shreds {
    fn label(&self) -> &str {
        "synthetic-shreds"
    }
    fn provides(&self) -> Provides {
        self.provides
    }
    fn start(
        self: Box<Self>,
        feed: SourceFeed,
        stop: CancellationToken,
    ) -> Result<Option<std::thread::JoinHandle<()>>, String> {
        let thread = std::thread::spawn(move || {
            let shred = FeedEvent::Slot {
                slot: self.slot,
                parent: None,
                status: SlotStatus::FirstShredReceived,
            };
            assert_eq!(feed.send(shred), Ok(()));
            // Bounded: the test cancels at once; a second at most.
            for _ in 0..1_000 {
                if stop.is_cancelled() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        });
        Ok(Some(thread))
    }
}

fn slots_only() -> Provides {
    Provides {
        slots: true,
        ..Provides::default()
    }
}

#[test]
fn a_source_sends_only_what_it_declared() {
    let (sender, _receiver) = feed::channel(Arc::new(Watch::default()));
    let handle = SourceFeed::new(sender, 1, slots_only());
    let write = FeedEvent::Account(AccountWrite {
        slot: 1,
        address: [1; 32],
        owner: [2; 32],
        lamports: 0,
        data: Vec::new(),
        write_version: 0,
    });
    assert_eq!(handle.send(write), Err(Refusal::Undeclared));
    let tape = crate::live::tape::TapeTransaction {
        slot: 1,
        signature: [0; 64],
        calls: Vec::new(),
    };
    assert_eq!(handle.tape(tape), Err(Refusal::Undeclared));
    assert_eq!(handle.stats().undeclared.load(Ordering::Relaxed), 2);
    let block = FeedEvent::Block {
        slot: 1,
        blockhash: "synthetic".into(),
        block_time_unix: None,
        block_height: None,
    };
    assert_eq!(handle.send(block), Ok(()));
}

#[test]
fn the_first_source_to_tell_of_a_shred_wins_it() {
    let (sender, receiver) = feed::channel(Arc::new(Watch::default()));
    let mut started = start(
        vec![Box::new(Shreds {
            slot: 40,
            provides: slots_only(),
        })],
        &sender,
    )
    .unwrap();
    // The operator source's notice arrives before the geyser's.
    while receiver.progress().clocks().get(40).is_none() {
        std::thread::yield_now();
    }
    sender.send(FeedEvent::Slot {
        slot: 40,
        parent: None,
        status: SlotStatus::FirstShredReceived,
    });
    started.stop();
    let clocks = receiver.progress();
    assert_eq!(clocks.clocks().get(40).unwrap().first_shred_source, Some(1));
    let wins = clocks.clocks().first_shred_wins();
    assert_eq!((wins[0], wins[1]), (0, 1));
}

#[test]
fn sources_that_would_send_accounts_or_crowd_the_feed_are_refused() {
    let (sender, _receiver) = feed::channel(Arc::new(Watch::default()));
    let accounts = Provides {
        accounts: true,
        ..slots_only()
    };
    let refused = start(
        vec![Box::new(Shreds {
            slot: 1,
            provides: accounts,
        })],
        &sender,
    );
    assert!(refused.unwrap_err().contains("geyser only"));
    let crowd: Vec<Box<dyn FeedSource>> = (0..=OPERATOR_SOURCES_MAX as u64)
        .map(|slot| {
            Box::new(Shreds {
                slot,
                provides: slots_only(),
            }) as Box<dyn FeedSource>
        })
        .collect();
    assert!(start(crowd, &sender).is_err());
}
