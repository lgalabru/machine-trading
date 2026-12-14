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
/// trigger's state reads; 256 tokens of 6 pools is 1,536 addresses, well
/// under the plugin watch set's 16,384. A scanner needs the breadth: the
/// small cross-listed cycles it takes are spread over a hundred or more
/// tokens a day, and 64 at once left most of them unwatched.
pub const TOKENS_MAX: u32 = 256;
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
/// The least share of the venues' compute budgets a cycle may request:
/// two-swap cycles on mainnet used up to about a quarter of them (December
/// 2026), so a tenth would fail on compute before price.
pub const COMPUTE_BUDGET_BPS_MIN: u32 = 2_000;
/// The steepest share a bid curve may pay above its threshold: half the
/// surplus, so a send that lands always keeps at least as much as it bids.
pub const BID_CURVE_BPS_MAX: u32 = 5_000;
/// The highest threshold a bid curve may start at: 1 SOL of surplus is
/// already far past any opportunity a single round trip of these sizes
/// sees.
pub const BID_CURVE_THRESHOLD_LAMPORTS_MAX: u64 = 1_000_000_000;
/// Bridge pools at most: each adds a three-pool route shape per token, and
/// a few bridges (USDC, USDT) carry nearly all long-tail liquidity that
/// isn't paired with SOL.
pub const BRIDGES_MAX: usize = 2;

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
    /// A steeper share for the surplus above a threshold ([`BidCurve`]):
    /// large opportunities draw competing bids many times a small one's,
    /// and a flat share loses them. Flat when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bid_curve: Option<BidCurve>,
    /// The share, in bps, of each venue's round-trip compute budget a cycle
    /// requests, the overhead aside. Leaders rank by priority per requested
    /// unit, so a limit far above what a cycle uses divides its bid; the
    /// default budgets are the 99th percentile of all arbitrage through each
    /// venue, heavier than a two-swap cycle. All of it when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_budget_bps: Option<u32>,
    /// Simulate each sent cycle again, off its send path, in a surfnet's
    /// SVM warmed from the node's RPC, so every swap in it teaches its
    /// venue's compute even when the cycle loses on chain. Needs a runtime
    /// built with the `estimator` feature. Off when absent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub estimate_compute: bool,
    /// Send cycles as tipped, revert-protected bundles where the leader in
    /// reach takes them (`crate::roundtrip::BundleDelivery`): a cycle that
    /// loses its race lands nowhere and pays nothing, so the tip, paid only
    /// on a win, can be a large share of the surplus. Plain sends when
    /// absent. Settling in WSOL only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<crate::roundtrip::BundleDelivery>,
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
    /// quote). By default such a leg is ignored when it can't touch a
    /// watched pool: it names none of the pools' state accounts.
    #[serde(default, skip_serializing_if = "UnmodelledTriggers::is_default")]
    pub unmodelled_triggers: UnmodelledTriggers,
    /// How often triggers like this one have landed, and what that means
    /// for acting on them ([`TriggerReliability`]).
    #[serde(default, skip_serializing_if = "TriggerReliability::is_default")]
    pub trigger_reliability: TriggerReliability,
    /// Pools pairing the settlement token with a bridge token (e.g.
    /// `orca:amm:<SOL/USDC pool>`), at most [`BRIDGES_MAX`]: a watched
    /// token's pools paired with a bridge token then join three-pool
    /// cycles, settlement → token → bridge → settlement and the reverse.
    /// None when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bridges: Vec<String>,
    /// Scanning ([`ScanSpec`]): besides reacting to pending swaps, re-price
    /// a watched token's cycles each time one of its pools is written, for
    /// mispricings that persist across slots. Off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan: Option<ScanSpec>,
    /// Decide and log every candidate, and send none: the desk then also
    /// evaluates while its strategy is paused, so its evidence keeps
    /// coming with nothing sent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub evidence_only: bool,
    /// Probing prop AMMs for lag against the curve AMMs ([`PropProbeSpec`]):
    /// evidence only, never a send. Off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prop_probe: Option<PropProbeSpec>,
}

/// Probing prop AMMs (oracle- and maker-priced venues with no public curve)
/// for lag against the curve AMMs: on a fixed pace, each probed token's
/// cycle through a prop AMM and back through a curve AMM, both ways, is
/// built from a router's swap instructions as one transaction and
/// simulated against the node's bank. The settlement account's change is
/// the cycle's exact result at that bank (the venues' programs execute
/// themselves); it is logged, and never sent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PropProbeSpec {
    /// The router's swap API base (`…/quote` and `…/swap-instructions`),
    /// https only. It only shapes the instructions; the node's simulation is
    /// the evidence.
    pub router_url: String,
    /// The router's labels of the prop AMMs to probe (e.g. `HumidiFi`), at
    /// most [`PROP_VENUES_MAX`].
    pub prop_venues: Vec<String>,
    /// The router's labels of the curve AMMs the cycle closes through, at
    /// most [`PROP_VENUES_MAX`].
    pub curve_venues: Vec<String>,
    /// Mints probed every pass (e.g. a bridge token), at most
    /// [`PROP_TOKENS_MAX`], besides the busiest watched tokens.
    #[serde(default)]
    pub tokens: Vec<String>,
    /// The busiest watched tokens probed a pass, at most [`PROP_TOKENS_MAX`].
    #[serde(default)]
    pub watched_tokens_max: u32,
    /// The settlement input each cycle starts from, at most
    /// [`PROP_INPUT_LAMPORTS_MAX`].
    pub input_lamports: u64,
    /// The pause between passes, at least [`PROP_EVERY_MS_MIN`].
    pub every_ms: u64,
}

/// Venues of each kind a probe names at most: the router's dex filter takes a
/// short list, and a dozen prop AMMs trade on mainnet in 2026-12.
pub const PROP_VENUES_MAX: usize = 12;
/// Tokens a pass probes at most, of each source: each costs four router
/// calls a direction, and the public router allows about 60 a minute.
pub const PROP_TOKENS_MAX: usize = 4;
/// The largest probe input: 1 SOL, past which a simulation stops saying
/// anything a small strategy can use.
pub const PROP_INPUT_LAMPORTS_MAX: u64 = 1_000_000_000;
/// The shortest pause between passes: 10 s keeps a pass's router calls under
/// the public rate limit.
pub const PROP_EVERY_MS_MIN: u64 = 10_000;

impl PropProbeSpec {
    pub fn validate(&self) -> Result<(), String> {
        if !self.router_url.starts_with("https://") {
            return Err("reactive.prop_probe.router_url: https only".into());
        }
        if self.prop_venues.is_empty() || self.prop_venues.len() > PROP_VENUES_MAX {
            return Err(format!(
                "reactive.prop_probe.prop_venues: 1 to {PROP_VENUES_MAX}"
            ));
        }
        if self.curve_venues.is_empty() || self.curve_venues.len() > PROP_VENUES_MAX {
            return Err(format!(
                "reactive.prop_probe.curve_venues: 1 to {PROP_VENUES_MAX}"
            ));
        }
        if self.tokens.len() > PROP_TOKENS_MAX
            || usize::try_from(self.watched_tokens_max).unwrap_or(usize::MAX) > PROP_TOKENS_MAX
            || (self.tokens.is_empty() && self.watched_tokens_max == 0)
        {
            return Err(format!(
                "reactive.prop_probe: 1 to {PROP_TOKENS_MAX} tokens of each source, some token"
            ));
        }
        if !(1..=PROP_INPUT_LAMPORTS_MAX).contains(&self.input_lamports) {
            return Err(format!(
                "reactive.prop_probe.input_lamports: 1 to {PROP_INPUT_LAMPORTS_MAX}"
            ));
        }
        if self.every_ms < PROP_EVERY_MS_MIN {
            return Err(format!(
                "reactive.prop_probe.every_ms: at least {PROP_EVERY_MS_MIN}"
            ));
        }
        Ok(())
    }
}

/// Re-pricing a watched token's cycles whenever the bank writes one of its
/// pools, on the bank's own state (nothing predicted): the persistent
/// mispricings a reaction to pending swaps never sees because no single
/// trigger opened them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanSpec {
    /// Decide and log each opportunity, but never send: evidence before
    /// funds.
    pub evidence_only: bool,
    /// Whether the desk still reacts to pending swaps alongside the scan.
    #[serde(default = "default_true")]
    pub pending: bool,
    /// Tokens re-priced a slot at most, at most [`SCAN_TOKENS_PER_SLOT_MAX`].
    pub tokens_per_slot_max: u32,
    /// Send a cycle only once it has paid for this many slots in a row, at
    /// most [`SCAN_SEND_AFTER_SLOTS_MAX`]; 0 sends on first sight. A cycle
    /// seen in one slot is often a block's intermediate state that a later
    /// transaction in the same block already closes; one that survives a
    /// slot is the persistent mispricing a scan is for.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub send_after_slots: u32,
}

/// The most slots a scan may wait for a cycle to persist: about 12 s, past
/// which a mispricing that still pays is rare and the wait only loses it.
pub const SCAN_SEND_AFTER_SLOTS_MAX: u32 = 30;

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// Tokens re-priced a slot at most: each costs a read of its pools (a few
/// accounts each) and a bounded route search, about 4 ms together; 32 keep
/// a slot's scan to about 130 ms, inside a ~210 ms slot.
pub const SCAN_TOKENS_PER_SLOT_MAX: u32 = 32;

fn default_true() -> bool {
    true
}

impl ScanSpec {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=SCAN_TOKENS_PER_SLOT_MAX).contains(&self.tokens_per_slot_max) {
            return Err(format!(
                "reactive.scan.tokens_per_slot_max: 1 to {SCAN_TOKENS_PER_SLOT_MAX}"
            ));
        }
        if self.send_after_slots > SCAN_SEND_AFTER_SLOTS_MAX {
            return Err(format!(
                "reactive.scan.send_after_slots: at most {SCAN_SEND_AFTER_SLOTS_MAX}"
            ));
        }
        Ok(())
    }
}

/// Whether a trigger with unmodelled legs is acted on.
///
/// A program can change a pool only through the pool's own account, or,
/// for a pool priced from its vaults' balances, by moving its vaults: so
/// an instruction that names none of a watched pool's state accounts (the
/// pool and its two vaults), even through the programs it calls, which can
/// see only the accounts it was given, can't move that pool. Nor can one
/// that names a state account but not the program owning the pool: only
/// that program writes the pool and signs for its vaults, so such an
/// instruction (a guard asserting on the pool's state, say) only reads it.
/// Its keys must be known: one that indexes past the transaction's keys
/// (an address lookup table the host didn't resolve) is treated as naming
/// anything.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnmodelledTriggers {
    /// Leave every trigger with an unmodelled leg.
    Refuse,
    /// Act on a trigger whose unmodelled legs can't change a watched pool
    /// (they name none of its state accounts, or name them without the
    /// pool's program), applying only its decoded swaps; leave the others.
    #[default]
    IgnoreDisjoint,
    /// Act on every trigger, unmodelled legs ignored even when they name a
    /// watched pool. Unsafe: a leg mtx can't see may move the pool it
    /// trades. For experiments.
    #[serde(alias = "accept")]
    IgnoreAll,
}

impl UnmodelledTriggers {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The least share of triggers of a kind that must land before the desk
/// acts on one, unless configured otherwise: a trigger that reverts moves
/// no pool, and a cycle sent on it reverts too, for its fee.
pub const SUCCESS_BPS_MIN_DEFAULT: u32 = 5_000;
/// What a kind of trigger never seen yet is assumed to land, in bps.
pub const PRIOR_SUCCESS_BPS_DEFAULT: u32 = 5_000;

/// What the desk requires of a trigger's kind (its transaction's set of
/// programs) from the outcomes of the triggers of that kind it saw land or
/// revert. A trigger of a kind landing at `p` is acted on only if `p` is at
/// least `success_bps_min`, and if the cycle's expected value stays
/// positive: `p * (gross - cost) - (1 - p) * cost`, a reverted cycle
/// paying its fee and bid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerReliability {
    /// The least landing rate acted on, in bps.
    pub success_bps_min: u32,
    /// The landing rate assumed for a kind with no outcomes yet, in bps.
    pub prior_success_bps: u32,
}

impl Default for TriggerReliability {
    fn default() -> Self {
        Self {
            success_bps_min: SUCCESS_BPS_MIN_DEFAULT,
            prior_success_bps: PRIOR_SUCCESS_BPS_DEFAULT,
        }
    }
}

impl TriggerReliability {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=BPS).contains(&self.success_bps_min) {
            return Err(format!(
                "reactive.trigger_reliability.success_bps_min: 1 to {BPS}"
            ));
        }
        if !(1..=BPS).contains(&self.prior_success_bps) {
            return Err(format!(
                "reactive.trigger_reliability.prior_success_bps: 1 to {BPS}"
            ));
        }
        Ok(())
    }

    /// Whether a cycle quoted to gross `gross` lamports over its input, for
    /// `cost` (fee and bid), on a trigger landing at `success_bps`, is worth
    /// sending.
    pub fn worth(&self, success_bps: u32, gross: u64, cost: u64) -> bool {
        assert!(success_bps <= BPS, "a rate is at most a whole");
        if success_bps < self.success_bps_min {
            return false;
        }
        let landed = u128::from(success_bps);
        let reverted = u128::from(BPS - success_bps);
        let gain = landed * u128::from(gross.saturating_sub(cost));
        let loss = reverted * u128::from(cost);
        gain > loss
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
        if let Some(curve) = &self.bid_curve {
            curve.validate(self.bid_bps_of_surplus)?;
        }
        if let Some(bundle) = &self.bundle {
            bundle
                .validate()
                .map_err(|e| format!("reactive.bundle: {e}"))?;
        }
        if let Some(share) = self.compute_budget_bps
            && !(COMPUTE_BUDGET_BPS_MIN..=BPS).contains(&share)
        {
            return Err(format!(
                "reactive.compute_budget_bps: {COMPUTE_BUDGET_BPS_MIN} to {BPS}"
            ));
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
        self.trigger_reliability.validate()?;
        if let Some(probe) = &self.prop_probe {
            probe.validate()?;
        }
        if let Some(scan) = &self.scan {
            scan.validate()?;
        }
        if self.bridges.len() > BRIDGES_MAX {
            return Err(format!("reactive.bridges: at most {BRIDGES_MAX}"));
        }
        for bridge in &self.bridges {
            let market: crate::mandate::MarketRef = bridge
                .parse()
                .map_err(|_| format!("reactive.bridges: {bridge} isn't a market"))?;
            if market.kind != crate::mandate::MarketKind::Amm {
                return Err(format!("reactive.bridges: {bridge} isn't a pool"));
            }
        }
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
    /// `surplus` pays: its share (steeper above the curve's threshold, if
    /// any), capped.
    pub fn bid(&self, surplus: u64) -> u64 {
        let portion = |amount: u64, bps: u32| -> u128 {
            u128::from(amount) * u128::from(bps) / u128::from(BPS)
        };
        let share = match self.bid_curve {
            Some(curve) if surplus > curve.threshold_lamports => {
                portion(curve.threshold_lamports, self.bid_bps_of_surplus)
                    + portion(surplus - curve.threshold_lamports, curve.bps_above)
            }
            _ => portion(surplus, self.bid_bps_of_surplus),
        };
        let share = u64::try_from(share).expect("a share of a u64 fits a u64");
        assert!(
            share <= surplus,
            "a bid never exceeds the surplus it shares"
        );
        share.min(self.bid_lamports_max)
    }
}

/// How the bid's share grows with the surplus: [`ReactiveSpec::bid_bps_of_surplus`]
/// of the surplus up to `threshold_lamports`, and `bps_above` of the part
/// above it. Progressive like a tax schedule, so a larger surplus never
/// pays a smaller bid, and a small trade's bid doesn't change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BidCurve {
    /// The surplus the steeper share starts at, in lamports.
    pub threshold_lamports: u64,
    /// The share of the surplus above the threshold, in bps, at least the
    /// base share and at most [`BID_CURVE_BPS_MAX`].
    pub bps_above: u32,
}

impl BidCurve {
    fn validate(&self, base_bps: u32) -> Result<(), String> {
        if !(1..=BID_CURVE_THRESHOLD_LAMPORTS_MAX).contains(&self.threshold_lamports) {
            return Err(format!(
                "reactive.bid_curve.threshold_lamports: 1 to {BID_CURVE_THRESHOLD_LAMPORTS_MAX}"
            ));
        }
        if !(base_bps..=BID_CURVE_BPS_MAX).contains(&self.bps_above) {
            return Err(format!(
                "reactive.bid_curve.bps_above: {base_bps} (the base share) to {BID_CURVE_BPS_MAX}"
            ));
        }
        Ok(())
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
            bid_curve: None,
            compute_budget_bps: None,
            estimate_compute: false,
            bundle: None,
            sends_per_minute_max: 6,
            candidates_per_slot_max: 32,
            blockhash: Default::default(),
            unmodelled_triggers: Default::default(),
            trigger_reliability: Default::default(),
            bridges: Vec::new(),
            scan: None,
            evidence_only: false,
            prop_probe: None,
        }
    }

    /// An edit to a valid spec, and whether the result is still valid.
    type Edge = (fn(&mut ReactiveSpec), bool);

    #[test]
    fn a_scan_is_bounded_and_reacts_to_pending_swaps_by_default() {
        let parsed: ScanSpec = serde_json::from_value(
            serde_json::json!({"evidence_only": true, "tokens_per_slot_max": 8}),
        )
        .expect("a scan spec parses");
        assert!(parsed.pending, "pending reactions stay on unless asked");
        let mut spec = spec();
        spec.scan = Some(parsed);
        assert_eq!(spec.validate(), Ok(()));
        for (n, ok) in [
            (0, false),
            (1, true),
            (SCAN_TOKENS_PER_SLOT_MAX, true),
            (SCAN_TOKENS_PER_SLOT_MAX + 1, false),
        ] {
            spec.scan = Some(ScanSpec {
                tokens_per_slot_max: n,
                ..parsed
            });
            assert_eq!(spec.validate().is_ok(), ok, "tokens_per_slot_max {n}");
        }
        assert_eq!(
            parsed.send_after_slots, 0,
            "sends on first sight unless asked"
        );
        for (n, ok) in [
            (0, true),
            (1, true),
            (SCAN_SEND_AFTER_SLOTS_MAX, true),
            (SCAN_SEND_AFTER_SLOTS_MAX + 1, false),
        ] {
            spec.scan = Some(ScanSpec {
                send_after_slots: n,
                ..parsed
            });
            assert_eq!(spec.validate().is_ok(), ok, "send_after_slots {n}");
        }
    }

    #[test]
    fn a_spec_is_bounded_at_its_edges() {
        assert_eq!(spec().validate(), Ok(()));
        let edges: [Edge; 15] = [
            (|s| s.tokens_max = TOKENS_MAX, true),
            (|s| s.tokens_max = TOKENS_MAX + 1, false),
            (
                |s| s.compute_budget_bps = Some(COMPUTE_BUDGET_BPS_MIN),
                true,
            ),
            (|s| s.compute_budget_bps = Some(BPS), true),
            (
                |s| s.compute_budget_bps = Some(COMPUTE_BUDGET_BPS_MIN - 1),
                false,
            ),
            (|s| s.compute_budget_bps = Some(BPS + 1), false),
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
            (
                |s| s.bridges = vec!["orca:amm:pool".into(); BRIDGES_MAX],
                true,
            ),
            (
                |s| s.bridges = vec!["orca:amm:pool".into(); BRIDGES_MAX + 1],
                false,
            ),
            (|s| s.bridges = vec!["orca:perp:SOL".into()], false),
        ];
        for (edit, valid) in edges {
            let mut s = spec();
            edit(&mut s);
            assert_eq!(s.validate().is_ok(), valid, "{s:?}");
        }
    }

    #[test]
    fn a_bid_curve_steepens_above_its_threshold_and_never_shrinks() {
        let mut s = spec();
        s.bid_lamports_max = 3_000_000;
        s.bid_curve = Some(BidCurve {
            threshold_lamports: 10_000_000,
            bps_above: 3_000,
        });
        assert!(s.validate().is_ok());
        // Small trades pay exactly what the flat share paid.
        assert_eq!(s.bid(1_000_000), 50_000);
        assert_eq!(s.bid(10_000_000), 500_000);
        // Above the threshold, 30% of the excess on top of 5% of the rest.
        assert_eq!(s.bid(12_000_000), 500_000 + 600_000);
        assert_eq!(s.bid(1_000_000_000), 3_000_000, "capped");
        let mut previous = 0;
        for surplus in (0..40_000_000).step_by(250_000) {
            let bid = s.bid(surplus);
            assert!(bid >= previous, "a larger surplus never bids less");
            assert!(bid <= surplus, "a bid never exceeds its surplus");
            previous = bid;
        }
    }

    #[test]
    fn a_bid_curve_is_bounded() {
        let edges: [(BidCurve, bool); 5] = [
            (
                BidCurve {
                    threshold_lamports: 1,
                    bps_above: 500,
                },
                true,
            ),
            (
                BidCurve {
                    threshold_lamports: 0,
                    bps_above: 3_000,
                },
                false,
            ),
            (
                BidCurve {
                    threshold_lamports: 10,
                    bps_above: 499,
                },
                false,
            ),
            (
                BidCurve {
                    threshold_lamports: 10,
                    bps_above: BID_CURVE_BPS_MAX + 1,
                },
                false,
            ),
            (
                BidCurve {
                    threshold_lamports: BID_CURVE_THRESHOLD_LAMPORTS_MAX + 1,
                    bps_above: 500,
                },
                false,
            ),
        ];
        for (curve, valid) in edges {
            let mut s = spec();
            s.bid_curve = Some(curve);
            assert_eq!(s.validate().is_ok(), valid, "{curve:?}");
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

    #[test]
    fn a_trigger_is_worth_acting_on_only_above_its_floor_and_in_expectation() {
        let r = TriggerReliability::default();
        assert!(
            !r.worth(4_999, 1_000_000, 10_000),
            "under the landing floor"
        );
        assert!(
            r.worth(5_000, 1_000_000, 10_000),
            "at the floor, expected gain"
        );
        // At 60%: gain 0.6 * (30,000 - 15,000) = 9,000 against a loss of
        // 0.4 * 15,000 = 6,000: worth it. At gross 25,000: 6,000 against
        // 6,000 is not.
        assert!(r.worth(6_000, 30_000, 15_000));
        assert!(!r.worth(6_000, 25_000, 15_000), "break-even isn't worth it");
        assert!(!r.worth(BPS, 10_000, 10_000), "no gain over cost");
        assert!(r.worth(BPS, 10_001, 10_000));
    }

    #[test]
    fn reliability_and_policy_have_defaults_and_bounds() {
        let parsed: ReactiveSpec = serde_json::from_value(serde_json::json!({
            "tokens_max": 8, "pools_per_token_max": 4, "depth_probe_lamports": 100000000,
            "round_trip_loss_bps_max": 300, "idle_seconds_max": 3600, "bid_bps_of_surplus": 500,
            "bid_lamports_max": 100000, "sends_per_minute_max": 4, "candidates_per_slot_max": 16
        }))
        .expect("a spec without the new fields");
        assert_eq!(
            parsed.unmodelled_triggers,
            UnmodelledTriggers::IgnoreDisjoint
        );
        assert_eq!(parsed.trigger_reliability, TriggerReliability::default());
        let accept: UnmodelledTriggers = serde_json::from_str("\"accept\"").unwrap();
        assert_eq!(
            accept,
            UnmodelledTriggers::IgnoreAll,
            "the old name still reads"
        );
        let mut s = spec();
        s.trigger_reliability.success_bps_min = 0;
        assert!(s.validate().is_err());
        s.trigger_reliability.success_bps_min = BPS + 1;
        assert!(s.validate().is_err());
        s.trigger_reliability = TriggerReliability {
            success_bps_min: BPS,
            prior_success_bps: 1,
        };
        assert!(s.validate().is_ok());
    }
    #[test]
    fn a_prop_probe_is_bounded_and_https_only() {
        let probe = PropProbeSpec {
            router_url: "https://router.example/swap/v1".into(),
            prop_venues: vec!["HumidiFi".into()],
            curve_venues: vec!["Whirlpool".into()],
            tokens: vec!["EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".into()],
            watched_tokens_max: 0,
            input_lamports: 50_000_000,
            every_ms: PROP_EVERY_MS_MIN,
        };
        assert_eq!(probe.validate(), Ok(()));
        let refused = |change: fn(&mut PropProbeSpec)| {
            let mut probe = probe.clone();
            change(&mut probe);
            probe.validate().is_err()
        };
        assert!(refused(|p| p.router_url = "http://router.example".into()));
        assert!(refused(|p| p.prop_venues.clear()));
        assert!(refused(
            |p| p.curve_venues = vec!["x".into(); PROP_VENUES_MAX + 1]
        ));
        assert!(refused(|p| p.tokens.clear()), "some token to probe");
        assert!(refused(
            |p| p.watched_tokens_max = u32::try_from(PROP_TOKENS_MAX).unwrap() + 1
        ));
        assert!(refused(|p| p.input_lamports = PROP_INPUT_LAMPORTS_MAX + 1));
        assert!(refused(|p| p.input_lamports = 0));
        assert!(refused(|p| p.every_ms = PROP_EVERY_MS_MIN - 1));
    }
}
