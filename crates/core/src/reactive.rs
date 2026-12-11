//! Same-slot reactive round trips (`docs/rfd/0008-same-slot-reactive-execution.md`):
//! what a pool strategy opts into with `pools.reactive`.
//!
//! The runtime discovers pools that pair the round trip's settlement token
//! with a long-tail token on several venues, watches them, and when a swap
//! on one is rebuilt from shreds before it runs, searches the two-pool
//! cycles through that token on the state the swap leaves. A profitable
//! cycle goes to the current leader at once, its exit's minimum return set
//! so the chain refuses it unless it clears its costs and the profit floor.
//!
//! Everything here is a bound the runtime enforces; the round trip's own
//! policy (`pools.roundtrip`) still bounds its input, cost, profit floor,
//! submissions and window, and the risk authority still admits every fee.

use serde::{Deserialize, Serialize};

/// Tokens watched at once at most. Each brings up to
/// [`POOLS_PER_TOKEN_MAX`] pools to the plugin's watch set and to every
/// trigger's state reads; 64 tokens of 6 pools is 384 addresses, well
/// under the plugin watch set's 16,384.
pub const TOKENS_MAX: u32 = 64;
/// Pools of one token searched at most: a trigger reads every pool of its
/// token, and the studied wallets' routes use two to four venues.
pub const POOLS_PER_TOKEN_MAX: u32 = 6;
/// The least probe a depth check may use: a few thousand lamports of input
/// would pass pools too thin to fill a trade.
pub const DEPTH_PROBE_LAMPORTS_MIN: u64 = 1_000_000;
/// The most a pool's buy-and-sell-back at the probe may lose before it is
/// too thin to watch: a whole probe.
pub const ROUND_TRIP_LOSS_BPS_MAX: u32 = 10_000;
/// The longest a token may go unseen before it leaves the watch set:
/// half of the studied tokens are traded only within 5 to 16 hours of
/// their first pool, so a day keeps every active one.
pub const IDLE_SECONDS_MAX: u64 = 86_400;
/// The most sends a minute the path may make at most: block engines and
/// leaders police revert rates, and the wallet's lease serialises sends.
pub const SENDS_PER_MINUTE_MAX: u32 = 60;
/// Cycles evaluated per slot at most: each is a handful of exact quotes.
pub const CANDIDATES_PER_SLOT_MAX: u32 = 256;
/// Basis points in a whole.
pub const BPS: u32 = 10_000;

/// A pool strategy's opt-in to discovered pools and same-slot round trips.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReactiveSpec {
    /// The venues discovery watches, by mandate name (`pump`, `meteora` for
    /// DAMM v2, `meteora-dlmm`, `orca`, `raydium`). All five when empty.
    #[serde(default)]
    pub venues: Vec<String>,
    /// Tokens watched at once, at most [`TOKENS_MAX`].
    pub tokens_max: u32,
    /// Pools of one token searched, at most [`POOLS_PER_TOKEN_MAX`].
    pub pools_per_token_max: u32,
    /// The settlement input a pool's depth check buys with and sells back.
    pub depth_probe_lamports: u64,
    /// The most that buy-and-sell-back may lose, in bps of the probe.
    pub round_trip_loss_bps_max: u32,
    /// A token unseen this long leaves the watch set.
    pub idle_seconds_max: u64,
    /// The share of a cycle's quoted surplus over the profit floor paid as
    /// priority fee, in bps.
    pub bid_bps_of_surplus: u32,
    /// The most one send's priority fee may be.
    pub bid_lamports_max: u64,
    /// Sends a minute at most.
    pub sends_per_minute_max: u32,
    /// Cycles evaluated a slot at most.
    pub candidates_per_slot_max: u32,
    /// Which recent blockhash a cycle is signed on (`crate::blockhash`):
    /// `expires_within` makes a send that missed its slot expire within a
    /// few blocks instead of landing late on a moved pool. Latest when absent.
    #[serde(
        default,
        skip_serializing_if = "crate::blockhash::BlockhashLifetime::is_latest"
    )]
    pub blockhash: crate::blockhash::BlockhashLifetime,
    /// What to do with a trigger whose transaction also calls programs no
    /// decoder models (an arbitrage's other leg on a venue mtx can't
    /// quote): such swaps are conditional on state the desk can't see, and
    /// revert often. Refused unless accepted.
    #[serde(default, skip_serializing_if = "UnmodelledTriggers::is_refuse")]
    pub unmodelled_triggers: UnmodelledTriggers,
}

/// Whether a trigger with unmodelled legs is acted on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnmodelledTriggers {
    /// Leave it: its swap may revert with the leg mtx can't see.
    #[default]
    Refuse,
    /// Predict its decoded swaps as if they land.
    Accept,
}

impl UnmodelledTriggers {
    pub fn is_refuse(&self) -> bool {
        *self == Self::Refuse
    }
}

impl ReactiveSpec {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=TOKENS_MAX).contains(&self.tokens_max) {
            return Err(format!("reactive.tokens_max: 1 to {TOKENS_MAX}"));
        }
        if !(2..=POOLS_PER_TOKEN_MAX).contains(&self.pools_per_token_max) {
            return Err(format!(
                "reactive.pools_per_token_max: 2 to {POOLS_PER_TOKEN_MAX}"
            ));
        }
        if self.depth_probe_lamports < DEPTH_PROBE_LAMPORTS_MIN {
            return Err(format!(
                "reactive.depth_probe_lamports: at least {DEPTH_PROBE_LAMPORTS_MIN}"
            ));
        }
        if !(1..=ROUND_TRIP_LOSS_BPS_MAX).contains(&self.round_trip_loss_bps_max) {
            return Err(format!(
                "reactive.round_trip_loss_bps_max: 1 to {ROUND_TRIP_LOSS_BPS_MAX}"
            ));
        }
        if !(1..=IDLE_SECONDS_MAX).contains(&self.idle_seconds_max) {
            return Err(format!(
                "reactive.idle_seconds_max: 1 to {IDLE_SECONDS_MAX}"
            ));
        }
        if self.bid_bps_of_surplus > BPS {
            return Err(format!("reactive.bid_bps_of_surplus: at most {BPS}"));
        }
        if !(1..=SENDS_PER_MINUTE_MAX).contains(&self.sends_per_minute_max) {
            return Err(format!(
                "reactive.sends_per_minute_max: 1 to {SENDS_PER_MINUTE_MAX}"
            ));
        }
        if !(1..=CANDIDATES_PER_SLOT_MAX).contains(&self.candidates_per_slot_max) {
            return Err(format!(
                "reactive.candidates_per_slot_max: 1 to {CANDIDATES_PER_SLOT_MAX}"
            ));
        }
        self.blockhash.validate()?;
        for venue in &self.venues {
            if !VENUES.contains(&venue.as_str()) {
                return Err(format!("reactive.venues: unknown venue {venue}"));
            }
        }
        Ok(())
    }

    /// The venues discovery watches: the listed ones, or all.
    pub fn watched_venues(&self) -> Vec<&str> {
        if self.venues.is_empty() {
            VENUES.to_vec()
        } else {
            self.venues.iter().map(String::as_str).collect()
        }
    }

    /// The priority fee a cycle whose quoted surplus over the floor is
    /// `surplus` pays: its share, capped.
    pub fn bid(&self, surplus: u64) -> u64 {
        let share = u128::from(surplus) * u128::from(self.bid_bps_of_surplus) / u128::from(BPS);
        let share = u64::try_from(share).expect("a share of a u64 fits a u64");
        assert!(
            share <= surplus,
            "a bid never exceeds the surplus it shares"
        );
        share.min(self.bid_lamports_max)
    }
}

/// The venues discovery knows, by mandate name.
pub const VENUES: [&str; 5] = ["pump", "meteora", "meteora-dlmm", "orca", "raydium"];

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> ReactiveSpec {
        ReactiveSpec {
            venues: vec![],
            tokens_max: 8,
            pools_per_token_max: 4,
            depth_probe_lamports: 100_000_000,
            round_trip_loss_bps_max: 300,
            idle_seconds_max: 3_600,
            bid_bps_of_surplus: 500,
            bid_lamports_max: 200_000,
            sends_per_minute_max: 6,
            candidates_per_slot_max: 32,
            blockhash: Default::default(),
            unmodelled_triggers: Default::default(),
        }
    }

    /// An edit to a valid spec, and whether the result is still valid.
    type Edge = (fn(&mut ReactiveSpec), bool);

    #[test]
    fn a_spec_is_bounded_at_its_edges() {
        assert_eq!(spec().validate(), Ok(()));
        let edges: [Edge; 8] = [
            (|s| s.tokens_max = TOKENS_MAX, true),
            (|s| s.tokens_max = TOKENS_MAX + 1, false),
            (|s| s.pools_per_token_max = 1, false),
            (
                |s| s.depth_probe_lamports = DEPTH_PROBE_LAMPORTS_MIN - 1,
                false,
            ),
            (|s| s.bid_bps_of_surplus = BPS + 1, false),
            (|s| s.sends_per_minute_max = 0, false),
            (
                |s| s.candidates_per_slot_max = CANDIDATES_PER_SLOT_MAX,
                true,
            ),
            (|s| s.venues = vec!["uniswap".into()], false),
        ];
        for (edit, valid) in edges {
            let mut s = spec();
            edit(&mut s);
            assert_eq!(s.validate().is_ok(), valid, "{s:?}");
        }
    }

    #[test]
    fn a_bid_is_a_capped_share_of_the_surplus() {
        let s = spec();
        assert_eq!(s.bid(0), 0);
        assert_eq!(s.bid(1_000_000), 50_000, "5% of the surplus");
        assert_eq!(s.bid(u64::MAX), 200_000, "capped");
        assert_eq!(
            spec().watched_venues().len(),
            VENUES.len(),
            "all when empty"
        );
    }
}
