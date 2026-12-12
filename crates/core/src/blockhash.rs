//! How long a transaction may land: the recent blockhash it is signed on
//! decides, to the block.
//!
//! Agave keeps one blockhash per produced block (skipped slots add none) and
//! accepts a transaction while its blockhash is at most
//! [`PROCESSING_AGE_BLOCKS`] entries behind the newest one in the processing
//! bank's queue (`BlockhashQueue::is_hash_index_valid`:
//! `last_hash_index - hash_index <= max_age`, with `max_age` the bank's
//! `max_processing_age`, `solana_clock::MAX_PROCESSING_AGE`). A bank registers
//! its own blockhash at its last tick, after its transactions
//! (`Bank::register_tick`), so while the block at height `H` runs, the newest
//! entry is its parent's, at `H - 1`. A transaction signed on the blockhash
//! of the block at height `h` can therefore land in blocks of height
//! `h + 1` through `h + 151`, and in none after: [`last_valid_block_height`].
//!
//! RPC's `getLatestBlockhash` reports `lastValidBlockHeight` as `h + 150`,
//! computed on a frozen bank whose own hash is already its newest entry
//! (`Bank::get_blockhash_last_valid_block_height`). That's one block short of
//! what the processing bank accepts. mtx uses the processing rule: it is the
//! bound past which a transaction provably can't land.

use serde::{Deserialize, Serialize};

/// The most entries a blockhash may sit behind the processing bank's newest:
/// `solana_clock::MAX_PROCESSING_AGE`.
pub const PROCESSING_AGE_BLOCKS: u64 = 150;
/// The fewest blocks [`BlockhashLifetime::ExpiresWithin`] may leave a
/// transaction: the runtime's newest block can trail the leader's working
/// bank by one, so one block could expire before the leader sees it.
pub const EXPIRES_WITHIN_BLOCKS_MIN: u8 = 2;
/// The most blocks [`BlockhashLifetime::ExpiresWithin`] may ask for: a
/// blockhash one block behind the newest. Past that, [`BlockhashLifetime::Latest`].
pub const EXPIRES_WITHIN_BLOCKS_MAX: u8 = 150;

/// The last block height that can include a transaction signed on the
/// blockhash of the block at `blockhash_height` (see the module docs).
pub const fn last_valid_block_height(blockhash_height: u64) -> u64 {
    blockhash_height + PROCESSING_AGE_BLOCKS + 1
}

/// Which recent blockhash a transaction is signed on, and so how long it
/// may land.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BlockhashLifetime {
    /// The newest blockhash: about 150 blocks (about 30 s) to land.
    #[default]
    Latest,
    /// A blockhash old enough that the transaction can land only in the
    /// next `blocks` blocks after the newest one the runtime has seen, and
    /// expires after: a time-sensitive send never lands late.
    ExpiresWithin { blocks: u8 },
    /// A blockhash whose last valid block height is `block_height`.
    ExpiresBy { block_height: u64 },
}

impl BlockhashLifetime {
    /// For `skip_serializing_if`: the default writes nothing, so configs and
    /// journals without the field stay readable by older runtimes.
    pub fn is_latest(&self) -> bool {
        *self == Self::Latest
    }

    pub fn validate(self) -> Result<(), String> {
        match self {
            Self::Latest | Self::ExpiresBy { .. } => Ok(()),
            Self::ExpiresWithin { blocks } => {
                if (EXPIRES_WITHIN_BLOCKS_MIN..=EXPIRES_WITHIN_BLOCKS_MAX).contains(&blocks) {
                    Ok(())
                } else {
                    Err(format!(
                        "blockhash.expires_within: {EXPIRES_WITHIN_BLOCKS_MIN} to {EXPIRES_WITHIN_BLOCKS_MAX} blocks"
                    ))
                }
            }
        }
    }

    /// The height of the block whose blockhash gives this lifetime, when the
    /// newest block the runtime has seen is at `tip_height`: `None` for
    /// [`Self::Latest`], or when the lifetime can't be met (a deadline already
    /// past, or one further than the newest blockhash allows).
    pub fn blockhash_height(self, tip_height: u64) -> Option<u64> {
        let last_valid = match self {
            Self::Latest => return None,
            Self::ExpiresWithin { blocks } => tip_height.checked_add(u64::from(blocks))?,
            Self::ExpiresBy { block_height } => block_height,
        };
        let height = last_valid.checked_sub(PROCESSING_AGE_BLOCKS + 1)?;
        // Valid now (the next block, `tip_height + 1`, still accepts it) and
        // not newer than the newest blockhash there is.
        (height <= tip_height && last_valid > tip_height).then_some(height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_valid_height_is_the_processing_rule() {
        // Signed on block 1,000's hash: blocks 1,001 to 1,151 may include it.
        assert_eq!(last_valid_block_height(1_000), 1_151);
    }

    #[test]
    fn expires_within_picks_the_blockhash_that_leaves_exactly_k_blocks() {
        let tip = 10_000;
        for blocks in [2u8, 5, 150] {
            let lifetime = BlockhashLifetime::ExpiresWithin { blocks };
            let height = lifetime.blockhash_height(tip).unwrap();
            assert_eq!(last_valid_block_height(height), tip + u64::from(blocks));
            assert!(height <= tip);
        }
        // Two blocks: the blockhash is 149 behind the newest.
        assert_eq!(
            BlockhashLifetime::ExpiresWithin { blocks: 2 }.blockhash_height(tip),
            Some(tip - 149)
        );
    }

    #[test]
    fn a_lifetime_outside_its_bounds_is_refused() {
        assert!(
            BlockhashLifetime::ExpiresWithin { blocks: 1 }
                .validate()
                .is_err()
        );
        assert!(
            BlockhashLifetime::ExpiresWithin { blocks: 151 }
                .validate()
                .is_err()
        );
        assert!(
            BlockhashLifetime::ExpiresWithin { blocks: 2 }
                .validate()
                .is_ok()
        );
        // A deadline past, or beyond the newest blockhash's reach, can't be met.
        assert_eq!(
            BlockhashLifetime::ExpiresBy { block_height: 100 }.blockhash_height(100),
            None
        );
        assert_eq!(
            BlockhashLifetime::ExpiresBy { block_height: 252 }.blockhash_height(100),
            None
        );
        assert_eq!(
            BlockhashLifetime::ExpiresBy { block_height: 251 }.blockhash_height(100),
            Some(100)
        );
        assert_eq!(BlockhashLifetime::Latest.blockhash_height(100), None);
    }

    #[test]
    fn it_reads_as_tagged_json() {
        let lifetime: BlockhashLifetime =
            serde_json::from_str(r#"{"kind":"expires_within","blocks":2}"#).unwrap();
        assert_eq!(lifetime, BlockhashLifetime::ExpiresWithin { blocks: 2 });
        let latest: BlockhashLifetime = serde_json::from_str(r#"{"kind":"latest"}"#).unwrap();
        assert_eq!(latest, BlockhashLifetime::Latest);
    }
}
