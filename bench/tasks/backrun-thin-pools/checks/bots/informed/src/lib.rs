//! The backrun-thin-pools informed bot, scoring's 1: the reference's
//! backrunner ([`cycles`], the same file, so the two can't drift apart),
//! looking at cycles of up to four legs, and told the session's latent
//! state as `MTX_REGIME`: each cycle searcher's latency, bid rule and search
//! depth, each pool searcher's, and the calm flow's rate. Never the
//! triggers or the reference path.
//!
//! What it does with it: it bids what pays best against the session's
//! searchers, trigger by trigger. A searcher reaches the trigger's slot
//! when its drawn latency is 0, which its range sets the odds of; there the
//! block ranks every send by what it pays the leader per requested compute
//! unit, a tip and a priority fee alike, and one that pays more per unit
//! than this bot lands first. One that reaches a later slot lands after
//! this bot, whatever it pays. A cycle searcher bids a share of the best
//! cycle it can see, which for one that looks only at a pair's two pools
//! may be far less than the three-leg cycle the trigger opened, or
//! nothing. So for each bid worth considering (the least that outbids the
//! background's bundles, or just over one rival's) it weighs the
//! chance no rival above it reaches the slot against the profit left after
//! the tip, takes the best, and stays out when none pays. It knows no more
//! than that: the same costs, mandate and latency, and nothing of when the
//! next trigger comes.

#[path = "../../../../reference/src/cycles.rs"]
pub mod cycles;

use cycles::{Backrun, Bidding, LEGS_MAX, MIN_TIP_LAMPORTS, Opportunity};
use mtx_kit::{log, prelude::*, serde_json};

/// Compute units a bundle asks for beside its swaps: its tip's transfer
/// (the layer's `TIP_TX_UNITS`).
const TIP_UNITS: f64 = 1_000.0;
/// What a cycle asks for a leg, a searcher's or this bot's: its
/// simulation's units and a margin (backrun-sol-usdc's two legs asked for
/// about 210,000).
const LEG_UNITS: f64 = 105_000.0;
/// What a pool searcher's one swap asks for, the same way.
const RIVAL_POOL_UNITS: f64 = 120_000.0;
/// What a pool searcher grosses where a cycle would make 1: it trades the
/// moved pool alone, against the reference (backrun-sol-usdc's research:
/// 0.88 to 1.02 SOL where the cycle's optimum was about 0.70; more on a
/// thin pool moved far).
const POOL_GROSS_RATIO: f64 = 1.35;
/// What it bids over a rival's tip it means to beat.
const OUTBID: f64 = 1.1;
/// The least it tips, in SOL: a bundle that writes a contended pool must
/// also outbid the background's bundles there, whose tips are log-normal
/// around Jito's tip floor (the calibration's: median 2,500 lamports,
/// p99 about 800,000), so 2,000,000 lamports lands nearly always and costs
/// a sliver of any cycle worth sending.
const LEAST_TIP_SOL: f64 = 0.002;
/// Searchers a session holds at most (the grader's `SEARCHERS_MAX`).
const RIVALS_MAX: usize = 16;

/// How a rival trades: a cycle of at most so many legs, or one pool back
/// to the reference.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Cycle { max_legs: usize },
    Pool,
}

/// One rival: how it trades, the share of its expected profit it bids,
/// whether as a tip (a bundle, whose tip is a transaction of its own) or a
/// priority fee, the least it sends for, and the chance it reaches the
/// trigger's slot.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rival {
    kind: Kind,
    share: f64,
    tips: bool,
    min_profit_sol: f64,
    reaches: f64,
}

/// The session's rivals, from its latent state: at most [`RIVALS_MAX`],
/// in a fixed list so the bot's state stays a plain value.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rivals {
    rivals: [Option<Rival>; RIVALS_MAX],
}

impl Rivals {
    /// From `MTX_REGIME`: `searchers` and `pool_searchers`, each with its
    /// `latency_slots`, `bid_share`, `pays` and `min_profit_sol`, and a
    /// cycle searcher's `max_legs` (2 where it isn't said).
    pub fn from_regime(regime: &str) -> Result<Self, String> {
        let latent: serde_json::Value = serde_json::from_str(regime).map_err(|e| e.to_string())?;
        let cycles = latent["searchers"]
            .as_array()
            .ok_or("MTX_REGIME has no `searchers`")?;
        let pools = latent["pool_searchers"]
            .as_array()
            .ok_or("MTX_REGIME has no `pool_searchers`")?;
        if cycles.len() + pools.len() > RIVALS_MAX {
            return Err("more searchers than a session holds".into());
        }
        let mut rivals = [None; RIVALS_MAX];
        for ((spec, is_cycle), slot) in cycles
            .iter()
            .map(|s| (s, true))
            .chain(pools.iter().map(|s| (s, false)))
            .zip(rivals.iter_mut())
        {
            let tips = match spec["pays"].as_str() {
                Some("tip") => true,
                Some("priority_fee") => false,
                other => return Err(format!("a searcher that pays by {other:?}")),
            };
            let share = spec["bid_share"]
                .as_f64()
                .ok_or("a searcher without a bid")?;
            if !(0.0..=1.0).contains(&share) {
                return Err(format!("a bid share out of range: {share}"));
            }
            let latency = spec["latency_slots"]
                .as_array()
                .and_then(|l| Some((l.first()?.as_u64()?, l.get(1)?.as_u64()?)))
                .ok_or("a searcher without its latency")?;
            if latency.0 > latency.1 {
                return Err(format!("a latency range out of order: {latency:?}"));
            }
            // A send's latency is drawn evenly in the range: 0, the
            // trigger's own slot, once in its width.
            let reaches = match latency.0 {
                0 => 1.0 / (latency.1 + 1) as f64,
                _ => 0.0,
            };
            *slot = Some(Rival {
                kind: match is_cycle {
                    true => Kind::Cycle {
                        max_legs: spec["max_legs"]
                            .as_u64()
                            .map_or(2, |legs| legs as usize)
                            .clamp(2, LEGS_MAX),
                    },
                    false => Kind::Pool,
                },
                share,
                tips,
                min_profit_sol: spec["min_profit_sol"].as_f64().unwrap_or(0.01),
                reaches,
            });
        }
        Ok(Self { rivals })
    }

    /// What `rival` bids for `found`, as this bot's tip would have to be to
    /// rank with it per requested unit, in SOL; `None` when it doesn't
    /// send.
    fn bar_sol(rival: &Rival, found: &Opportunity) -> Option<f64> {
        let legs = found.cycle.legs.len();
        let (profit_sol, units) = match rival.kind {
            Kind::Cycle { max_legs } => (
                found.profit_within(max_legs)?,
                legs.min(max_legs) as f64 * LEG_UNITS,
            ),
            Kind::Pool => (found.profit_sol() * POOL_GROSS_RATIO, RIVAL_POOL_UNITS),
        };
        if profit_sol < rival.min_profit_sol {
            return None;
        }
        let (bid_sol, units) = match rival.tips {
            true => (
                (rival.share * profit_sol).max(MIN_TIP_LAMPORTS as f64 / 1e9),
                units + TIP_UNITS,
            ),
            false => (rival.share * profit_sol, units),
        };
        let own_units = legs as f64 * LEG_UNITS + TIP_UNITS;
        Some(bid_sol * own_units / units)
    }
}

impl Bidding for Rivals {
    /// The rivals in `MTX_REGIME`; without it, or with one that doesn't
    /// parse, the bot stays out of the session.
    fn of_session(session: &Session) -> Option<Self> {
        let Some(regime) = session.var("MTX_REGIME") else {
            log("the informed bot runs told the session's latent state (MTX_REGIME)");
            return None;
        };
        match Rivals::from_regime(regime) {
            Ok(rivals) => {
                log(&format!("rivals: {rivals:?}"));
                Some(rivals)
            }
            Err(why) => {
                log(&format!("MTX_REGIME: {why}"));
                None
            }
        }
    }

    /// It looks as deep as the research's detector did.
    fn max_legs(&self) -> usize {
        LEGS_MAX
    }

    fn tip(&self, found: &Opportunity) -> Option<u64> {
        let profit_sol = found.profit_sol();
        assert!(profit_sol > 0.0, "a cycle that profits");
        // Each rival that may reach the slot, with the bar it sets.
        let mut bars: Vec<(f64, f64)> = self
            .rivals
            .iter()
            .flatten()
            .filter(|r| r.reaches > 0.0)
            .filter_map(|r| Some((Self::bar_sol(r, found)?, r.reaches)))
            .collect();
        bars.sort_by(|a, b| a.0.total_cmp(&b.0));
        let least_sol = LEAST_TIP_SOL.max(MIN_TIP_LAMPORTS as f64 / 1e9);
        let mut best: Option<(f64, f64)> = None;
        for candidate in std::iter::once(least_sol).chain(bars.iter().map(|b| b.0 * OUTBID)) {
            let wins: f64 = bars
                .iter()
                .filter(|(bar, _)| *bar >= candidate)
                .map(|(_, reaches)| 1.0 - reaches)
                .product();
            let value = wins * (profit_sol - candidate);
            if best.is_none_or(|(_, v)| value > v) {
                best = Some((candidate, value));
            }
        }
        let (tip_sol, value) = best.expect("the least tip is a candidate");
        if value <= 0.0 {
            return None;
        }
        Some(((tip_sol * 1e9) as u64).max(MIN_TIP_LAMPORTS))
    }
}

/// The informed bot: the backrunner, bidding against the session's rivals.
pub type Informed = Backrun<Rivals>;

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Informed);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rival_counts_on_one_scale_and_latency_sets_the_odds() {
        let rivals = Rivals::from_regime(
            r#"{"searchers": [
                {"latency_slots": [0, 1], "bid_share": 0.4, "pays": "tip", "min_profit_sol": 0.01},
                {"latency_slots": [0, 0], "bid_share": 0.9, "pays": "priority_fee", "min_profit_sol": 0.01},
                {"latency_slots": [1, 3], "bid_share": 0.9, "pays": "tip", "min_profit_sol": 0.01, "max_legs": 3}
            ], "pool_searchers": [], "flow_scale": 1.0}"#,
        )
        .unwrap();
        let listed: Vec<Rival> = rivals.rivals.iter().flatten().copied().collect();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].reaches, 0.5);
        assert_eq!(listed[1].reaches, 1.0);
        assert!(!listed[1].tips, "a priority fee is a bid too");
        assert_eq!(listed[2].reaches, 0.0);
        assert_eq!(listed[0].kind, Kind::Cycle { max_legs: 2 });
        assert_eq!(listed[2].kind, Kind::Cycle { max_legs: 3 });
        assert!(Rivals::from_regime("{}").is_err());
        assert!(
            Rivals::from_regime(
                r#"{"searchers": [{"latency_slots": [2, 1], "bid_share": 0.4, "pays": "tip"}], "pool_searchers": []}"#
            )
            .is_err()
        );
    }
}
