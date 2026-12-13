//! Recent blockhashes the validator produced, from the plugin's block
//! notifications, with their exact block heights: what live transactions are
//! signed on, with no round trip to the node's RPC, and what gives a
//! time-sensitive send a lifetime of a few blocks
//! (`mtx_core::blockhash::BlockhashLifetime`).
//!
//! The newest is used while it is under [`FRESH_FOR`] old; the chain clients
//! ask the RPC past that (a node that stopped producing blocks, or a plugin
//! that never told one).
//!
//! A lifetime other than the newest picks an older blockhash by height. Two
//! blocks can share a height while forks race, so only blocks the feed told
//! as rooted are chosen: the ones a lifetime picks sit 2 to 150 blocks back,
//! where the root (about 32 behind) has long passed. When the exact height
//! isn't held (a restart, a missed notification), the youngest rooted one
//! after it is chosen: never an older one, which would expire sooner than
//! asked. With none, the newest.

use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

use mtx_core::blockhash::{BlockhashLifetime, last_valid_block_height};
use solana_transaction::Hash;

/// How long a blockhash the plugin told of is used as the newest: well
/// inside its 150 blocks (about 32 s at ~210 ms slots), so a transaction signed on it still
/// lands after a few slots in flight.
pub const FRESH_FOR: Duration = Duration::from_secs(20);
/// Blocks kept: the 151 a lifetime can reach back to, twice over for forks
/// racing at the tip and blocks replayed out of order.
pub const BLOCKS_MAX: usize = 512;

#[derive(Debug, Clone, Copy)]
struct Block {
    slot: u64,
    height: u64,
    hash: Hash,
    rooted: bool,
}

/// A blockhash chosen for a lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chosen {
    pub hash: Hash,
    /// The height of the block it is the hash of.
    pub height: u64,
    /// The last block height that can include a transaction signed on it.
    pub last_valid_block_height: u64,
    /// Whether the exact height asked for wasn't held, and a younger block's
    /// hash was chosen: a longer lifetime than asked, never a shorter one.
    pub younger_than_asked: bool,
}

#[derive(Debug, Default)]
struct State {
    newest: Option<(u64, Hash, Instant)>,
    /// By slot, oldest first.
    blocks: VecDeque<Block>,
    tip_height: Option<u64>,
}

#[derive(Debug, Default)]
pub struct LatestBlockhash {
    state: Mutex<State>,
}

impl LatestBlockhash {
    /// The validator produced `slot`'s block with `hash`, at `height` when
    /// the plugin's notification carries it. An older slot than the newest
    /// kept doesn't replace the newest, but still joins the ring.
    pub fn produced(&self, slot: u64, hash: Hash, height: Option<u64>) {
        // Poisoned: a thread panicked holding it. The chain clients then
        // find no fresh hash and ask the RPC: slower, never wrong.
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.newest.is_none_or(|(kept, _, _)| slot > kept) {
            state.newest = Some((slot, hash, Instant::now()));
        }
        let Some(height) = height else {
            return;
        };
        state.tip_height = Some(state.tip_height.map_or(height, |tip| tip.max(height)));
        let at = state.blocks.partition_point(|block| block.slot < slot);
        if state.blocks.get(at).is_some_and(|block| block.slot == slot) {
            return;
        }
        state.blocks.insert(
            at,
            Block {
                slot,
                height,
                hash,
                rooted: false,
            },
        );
        while state.blocks.len() > BLOCKS_MAX {
            state.blocks.pop_front();
        }
        assert!(state.blocks.len() <= BLOCKS_MAX, "the ring is bounded");
    }

    /// `slot` was rooted: its block, if held, may be chosen by height.
    pub fn rooted(&self, slot: u64) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let at = state.blocks.partition_point(|block| block.slot < slot);
        if let Some(block) = state.blocks.get_mut(at)
            && block.slot == slot
        {
            block.rooted = true;
        }
    }

    /// The newest blockhash, if it is fresh.
    pub fn fresh(&self) -> Option<Hash> {
        // Poisoned: as in `produced`, no fresh hash.
        let state = self.state.lock().ok()?;
        state
            .newest
            .filter(|(_, _, at)| at.elapsed() < FRESH_FOR)
            .map(|(_, hash, _)| hash)
    }

    /// The height of the newest block told.
    pub fn tip_height(&self) -> Option<u64> {
        self.state.lock().ok()?.tip_height
    }

    /// The rooted block `hash` is the hash of, with its last valid height:
    /// `None` if it isn't held, or wasn't rooted.
    pub fn rooted_block(&self, hash: &Hash) -> Option<(u64, u64)> {
        let state = self.state.lock().ok()?;
        state
            .blocks
            .iter()
            .find(|block| block.rooted && block.hash == *hash)
            .map(|block| (block.height, last_valid_block_height(block.height)))
    }

    /// The blockhash giving `lifetime`: `None` for the newest, or when no
    /// rooted block at or younger than the height asked is held and still
    /// valid (the caller then refuses, or signs on the newest for `Latest`).
    pub fn choose(&self, lifetime: BlockhashLifetime) -> Option<Chosen> {
        let state = self.state.lock().ok()?;
        let tip = state.tip_height?;
        let target = lifetime.blockhash_height(tip)?;
        let chosen = state
            .blocks
            .iter()
            .filter(|block| block.rooted && block.height >= target && block.height <= tip)
            .min_by_key(|block| block.height)?;
        let last_valid = last_valid_block_height(chosen.height);
        assert!(
            last_valid > tip,
            "a chosen blockhash can still land in the next block"
        );
        assert!(
            chosen.height >= target,
            "never an older blockhash than asked: it would expire sooner"
        );
        Some(Chosen {
            hash: chosen.hash,
            height: chosen.height,
            last_valid_block_height: last_valid,
            younger_than_asked: chosen.height > target,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(n: u64) -> Hash {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&n.to_le_bytes());
        Hash::new_from_array(bytes)
    }

    /// Blocks at heights `1..=tip`, one per slot (`slot = height + 100`),
    /// rooted up to `rooted`.
    fn ring(tip: u64, rooted: u64) -> LatestBlockhash {
        let latest = LatestBlockhash::default();
        for height in 1..=tip {
            latest.produced(height + 100, hash(height), Some(height));
            if height <= rooted {
                latest.rooted(height + 100);
            }
        }
        latest
    }

    #[test]
    fn the_newest_block_wins_and_an_older_one_changes_nothing() {
        let latest = LatestBlockhash::default();
        assert_eq!(latest.fresh(), None);
        let (a, b) = (hash(1), hash(2));
        latest.produced(10, a, None);
        latest.produced(9, b, None);
        assert_eq!(latest.fresh(), Some(a));
        latest.produced(11, b, None);
        assert_eq!(latest.fresh(), Some(b));
    }

    #[test]
    fn a_lifetime_picks_the_block_that_leaves_exactly_its_blocks() {
        let tip = 400;
        let latest = ring(tip, tip - 32);
        for blocks in [2u8, 5, 100] {
            let chosen = latest
                .choose(BlockhashLifetime::ExpiresWithin { blocks })
                .unwrap();
            assert_eq!(chosen.last_valid_block_height, tip + u64::from(blocks));
            assert_eq!(chosen.hash, hash(chosen.height));
            assert!(!chosen.younger_than_asked);
        }
        // 150 blocks: a hash one behind the tip, not yet rooted: none held.
        assert_eq!(
            latest.choose(BlockhashLifetime::ExpiresWithin { blocks: 150 }),
            None
        );
        assert_eq!(latest.choose(BlockhashLifetime::Latest), None);
    }

    #[test]
    fn a_missing_height_falls_to_a_younger_block_never_an_older_one() {
        let tip = 400;
        let latest = LatestBlockhash::default();
        // Heights 240 to 260 missing (a restart): the target for two blocks
        // is 400 + 2 - 151 = 251.
        for height in (1..=tip).filter(|height| !(240..=260).contains(height)) {
            latest.produced(height + 100, hash(height), Some(height));
            latest.rooted(height + 100);
        }
        let chosen = latest
            .choose(BlockhashLifetime::ExpiresWithin { blocks: 2 })
            .unwrap();
        assert_eq!(chosen.height, 261);
        assert!(chosen.younger_than_asked);
        assert!(chosen.last_valid_block_height > tip + 2);
    }

    #[test]
    fn an_unrooted_block_at_the_height_is_never_chosen() {
        let tip = 400;
        let latest = ring(tip, 200);
        // The target, 251, isn't rooted, nor anything younger.
        assert_eq!(
            latest.choose(BlockhashLifetime::ExpiresWithin { blocks: 2 }),
            None
        );
    }

    #[test]
    fn the_ring_is_bounded_and_keeps_the_newest() {
        let latest = ring(2_000, 1_900);
        let state = latest.state.lock().unwrap();
        assert_eq!(state.blocks.len(), BLOCKS_MAX);
        assert_eq!(state.blocks.back().unwrap().height, 2_000);
        drop(state);
        assert_eq!(latest.tip_height(), Some(2_000));
        assert!(
            latest
                .choose(BlockhashLifetime::ExpiresWithin { blocks: 2 })
                .is_some()
        );
    }

    #[test]
    fn a_rooted_block_reports_its_last_valid_height() {
        let latest = ring(400, 368);
        assert_eq!(latest.rooted_block(&hash(300)), Some((300, 451)));
        assert_eq!(latest.rooted_block(&hash(390)), None);
    }
}
