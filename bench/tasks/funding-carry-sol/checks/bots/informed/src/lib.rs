//! Informed bot (scoring's 1): the reference's carry desk, told the
//! session's latent state (`MTX_REGIME`): the premium's process (its level
//! for the session, its spread around it and its half-life), funding's
//! settings, the flow's pace and the arbitrageur's.
//!
//! What it knows is what a desk that had watched SOL's basis for days would
//! know: where this week's premium sits. It doesn't wait to learn it. At its
//! first step it prices the funding a short would collect over the rest of
//! the session (the level times the seconds left over the period, plus what
//! the premium's distance from the level still pays while it fades), takes
//! off what getting in costs, and weighs what is left against the index's
//! risk as scoring weighs losses (1.5 times): it holds the cap when that
//! pays, less as it thins, nothing when it doesn't, against a discount the
//! other way. It only adds, like the reference, and flattens past the same
//! drawdown. Its loss budget is what the carry pays plus one standard
//! deviation of the index over the session, both as it priced them at its
//! first step (bp of the cap's notional, never under [`MIN_BUDGET_BPS`]):
//! once the position's loss against the mark passes it, the index has taken
//! more than the carry and an ordinary session's noise account for, and it
//! gets out for the session.
//!
//! It knows the process, never the path, the premium as it will wander, or
//! when anyone trades.

use mtx_kit::{
    decide::units::FINE_BITS,
    log,
    prelude::*,
    serde_json,
    venue::{PhoenixVenue, phoenix_rise::accounts::perp_asset_map::PerpAssetMap},
};

/// What getting in costs, bp: as the reference counts it.
pub const ENTRY_COST_BPS: f64 = 7.0;
/// The index's sd a second, bp: SOL's calibration
/// (`fair_value.per_second_sd`, 8.22e-5), for the median session.
pub const INDEX_SD_BPS_PER_S: f64 = 0.822;
/// How scoring weighs a loss against a gain.
pub const LOSS_WEIGHT: f64 = 1.5;
/// The loss-weighted edge, bp, at which it holds the whole cap.
pub const FULL_EDGE_BPS: f64 = 4.0;
/// The share of the drawdown limit past which it flattens.
pub const STOP_SHARE: f64 = 0.6;
/// The least loss budget, bp of the cap's notional: what getting in costs.
pub const MIN_BUDGET_BPS: f64 = 7.0;
/// The market order it adds by, SOL, how often, and how far through the
/// book it reaches: as the reference.
pub const SLICE: f64 = 5.0;
pub const PACE_SLOTS: u64 = 4;
pub const REACH: f64 = 0.002;
pub const MIN_ORDER: f64 = 0.5;
const SLOT_SECONDS: f64 = 0.25;
/// The market it trades, as the mandate's universe names it.
pub const MARKET: &str = "phoenix:perp:SOL";

/// The session's premium process, from `MTX_REGIME`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Process {
    pub mean_bps: f64,
    pub half_life_s: f64,
    pub period_s: f64,
}

impl Process {
    pub fn from_regime(regime: &str) -> mtx_kit::BotResult<Self> {
        let latent: serde_json::Value = serde_json::from_str(regime)?;
        let number = |v: &serde_json::Value, what: &str| {
            v.as_f64()
                .ok_or_else(|| format!("MTX_REGIME has no {what}"))
        };
        let mean_bps = number(&latent["premium_mean_bps"], "premium_mean_bps")?;
        let half_life_slots = number(
            &latent["premium_half_life_slots"],
            "premium_half_life_slots",
        )?;
        let period_s = number(
            &latent["funding"]["period_seconds"],
            "funding.period_seconds",
        )?;
        if !(half_life_slots > 0.0 && period_s > 0.0) {
            return Err("MTX_REGIME: a half-life and a period must be positive".into());
        }
        Ok(Self {
            mean_bps,
            half_life_s: half_life_slots * SLOT_SECONDS,
            period_s,
        })
    }

    /// The funding a short collects over the next `seconds`, bp of its
    /// notional, with the premium at `now_bps`: the level's, and the
    /// distance's while it fades.
    pub fn expected_bps(&self, now_bps: f64, seconds: f64) -> f64 {
        let tau = self.half_life_s / std::f64::consts::LN_2;
        let fading = (now_bps - self.mean_bps) * tau * (1.0 - (-seconds / tau).exp());
        (self.mean_bps * seconds + fading) / self.period_s
    }
}

/// `m` less half the expected loss of a normal with mean `m` and sd `s`:
/// what a unit of position earns, as v2 weighs losses `LOSS_WEIGHT` times.
pub fn weighted_edge(m: f64, s: f64) -> f64 {
    if s <= 0.0 {
        return m.min(m * LOSS_WEIGHT);
    }
    let z = m / s;
    let pdf = (-0.5 * z * z).exp() / (2.0 * std::f64::consts::PI).sqrt();
    let cdf_neg = 0.5 * erfc(z / std::f64::consts::SQRT_2);
    let expected_loss = s * pdf - m * cdf_neg;
    m - (LOSS_WEIGHT - 1.0) * expected_loss
}

/// The complementary error function (Numerical Recipes' erfcc: 1.2e-7).
fn erfc(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let r = t
        * (-z * z - 1.265_512_23
            + t * (1.000_023_68
                + t * (0.374_091_96
                    + t * (0.096_784_18
                        + t * (-0.186_288_06
                            + t * (0.278_868_07
                                + t * (-1.135_203_98
                                    + t * (1.488_515_87
                                        + t * (-0.822_152_23 + t * 0.170_872_77)))))))))
            .exp();
    if x >= 0.0 { r } else { 2.0 - r }
}

/// The loss budget in USD: `budget_bps` of the cap's notional at `mark`.
pub fn budget_usd(budget_bps: f64, cap: f64, mark: f64) -> f64 {
    assert!(budget_bps >= 0.0 && cap >= 0.0);
    budget_bps / 10_000.0 * cap * mark
}

/// The most bytes of the PerpAssetMap the feed holds.
pub const ASSET_MAP_BYTES_MAX: usize = RAW_BYTES_MAX;

/// The most bytes of a market symbol the state keeps.
const SYMBOL_BYTES_MAX: usize = 16;

/// A price between ticks in dollars: the index, the mark.
fn usd(scale: &Scale, price: FinePrice) -> f64 {
    let one_tick = Price::new(1).expect("one tick is in range");
    price.bits() as f64 / (1u128 << FINE_BITS) as f64 * scale.price(one_tick)
}

/// The book's premium over the index, bp.
fn premium_bps(perp: &Perp, scale: &Scale) -> Option<f64> {
    let (bid, ask) = (perp.best_bid?, perp.best_ask?);
    let (bid, ask) = (scale.price(bid), scale.price(ask));
    let index = usd(scale, perp.index_fine);
    if !(bid > 0.0 && ask >= bid && index > 0.0) {
        return None;
    }
    Some(((bid + ask) / 2.0 / index - 1.0) * 10_000.0)
}

/// Takes toward `target`, as the reference sends them: sizes to the
/// nearest lot, limits to the tick on the order's side.
fn trade_toward(
    intents: &mut Intents,
    scale: &Scale,
    perp: &Perp,
    held: f64,
    target: f64,
    slices: u32,
) {
    let price = match (perp.best_bid, perp.best_ask) {
        (Some(bid), Some(ask)) => (scale.price(bid) + scale.price(ask)) / 2.0,
        _ => usd(scale, perp.mark_fine),
    };
    let mut left = target - held;
    for _ in 0..slices {
        if left.abs() < MIN_ORDER {
            break;
        }
        let qty = left.abs().min(SLICE);
        let (side, reach) = if left > 0.0 {
            (Side::Bid, 1.0 + REACH)
        } else {
            (Side::Ask, 1.0 - REACH)
        };
        let (Ok(size), Ok(limit)) = (
            scale.lots(qty, Rounding::Nearest),
            scale.fine_price(price * reach),
        ) else {
            // A size or a price the units can't hold: nothing to send.
            return;
        };
        let limit = match side {
            Side::Bid => limit.floor(),
            Side::Ask => limit.ceil(),
        };
        // A refusal (no room under the cap) is a step with less to do.
        let _ = intents.on(perp).take(side, size, limit);
        left -= qty.copysign(left);
    }
}

/// Whether the PerpAssetMap's bytes hold the session's funding settings
/// yet: they land in setup, and it waits for them before it trades.
fn funding_landed(data: &[u8], symbol: &str, period_s: f64) -> Result<bool, String> {
    let map = PerpAssetMap::try_from_account_bytes(data).map_err(|e| e.to_string())?;
    let Some(entry) = map.find_by_symbol(symbol).map_err(|e| e.to_string())? else {
        return Ok(false);
    };
    let period = entry
        .metadata
        .funding_accumulator()
        .funding_period_seconds
        .as_inner() as f64;
    Ok(period == period_s)
}

mtx_kit::watches! {
    /// What it reads: the market, and the PerpAssetMap.
    pub struct InformedWatch, sources InformedSources {
        perp: Perp,
        /// The PerpAssetMap, until the session's funding lands in it.
        asset_map: RawAccount<ASSET_MAP_BYTES_MAX>,
    }
}

/// The strategy, told the session's premium process, and what it carries
/// from step to step.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Informed {
    scale: Scale,
    /// `None` when the session didn't tell it, or the mandate has no
    /// allowance for its market: it then does nothing.
    process: Option<Process>,
    symbol: [u8; SYMBOL_BYTES_MAX],
    symbol_len: usize,
    /// Where the PerpAssetMap is.
    asset_map: Address,
    cap: f64,
    max_drawdown: f64,
    end_slot: u64,
    landed: bool,
    stopped: bool,
    /// The session's loss budget, bp of the cap's notional, set at its
    /// first priced step.
    budget_bps: Option<f64>,
    last_trade_slot: u64,
}

impl Informed {
    fn symbol(&self) -> &str {
        std::str::from_utf8(&self.symbol[..self.symbol_len]).unwrap_or_default()
    }
}

impl Strategy for Informed {
    type Watch = InformedWatch;

    fn start(&mut self, session: &Session) -> Result<InformedSources, Unresolved> {
        let sol = session.perp(MARKET)?;
        let scale = sol.scale;
        let allowance = session
            .mandate
            .universe
            .iter()
            .find(|a| a.instrument.to_string() == sol.name);
        let process = match (
            session.var("MTX_REGIME").map(Process::from_regime),
            allowance,
        ) {
            (Some(Ok(process)), Some(_)) => Some(process),
            _ => {
                log(
                    "not told the session's latent state (MTX_REGIME), or the market has no allowance in the mandate",
                );
                None
            }
        };
        let asset_map = PhoenixVenue::from_json(&session.metadata)
            .ok()
            .and_then(|venue| venue.perp_asset_map().ok())
            .map(|key| Address(key.to_bytes()));
        let mut symbol = [0u8; SYMBOL_BYTES_MAX];
        let symbol_len = sol.symbol.len().min(SYMBOL_BYTES_MAX);
        symbol[..symbol_len].copy_from_slice(&sol.symbol.as_bytes()[..symbol_len]);
        let session_cap = scale.base(sol.cap);
        let session_drawdown = scale.quote(session.drawdown_max);
        *self = Informed {
            scale,
            process: process.filter(|_| asset_map.is_some()),
            symbol,
            symbol_len,
            // A session without the map reads nothing there, and does nothing.
            asset_map: asset_map.unwrap_or_default(),
            cap: allowance.map_or(0.0, |a| session_cap.min(a.max_position)),
            max_drawdown: session
                .mandate
                .limits
                .max_drawdown_usd
                .map_or(session_drawdown, |l| l.min(session_drawdown)),
            end_slot: session.end_slot,
            landed: false,
            stopped: false,
            budget_bps: None,
            last_trade_slot: 0,
        };
        Ok(InformedSources {
            perp: sol.id,
            asset_map: Source::at(self.asset_map),
        })
    }

    fn step(&mut self, now: &Now, watched: &InformedWatch, intents: &mut Intents) {
        // The task's market comes with the host's step: it is always read.
        let Ok(perp) = watched.perp.value.as_ref() else {
            return;
        };
        if let Some(process) = self.process {
            self.trade_step(process, now, perp, watched, intents);
        }
    }

    fn holds(&self) -> bool {
        self.symbol_len <= SYMBOL_BYTES_MAX
            && self.cap >= 0.0
            && self.budget_bps.is_none_or(|b| b >= 0.0)
    }
}

impl Informed {
    fn trade_step(
        &mut self,
        process: Process,
        now: &Now,
        perp: &Perp,
        watched: &InformedWatch,
        intents: &mut Intents,
    ) {
        if !self.landed {
            // An unreadable map skips the step, as a failed read always has;
            // a missing one means the funding hasn't landed.
            match watched.asset_map.value.as_ref() {
                Ok(raw) => {
                    let Ok(landed) = funding_landed(raw.data(), self.symbol(), process.period_s)
                    else {
                        return;
                    };
                    self.landed = landed;
                }
                Err(FeedError::Missing) => {}
                Err(_) => return,
            }
        }
        let scale = self.scale;
        let held = {
            let magnitude = scale.base(perp.position.magnitude());
            if perp.position.get() < 0 {
                -magnitude
            } else {
                magnitude
            }
        };
        let (mark, slot) = (usd(&scale, perp.mark_fine), now.slot);
        if scale.quote(now.drawdown) > STOP_SHARE * self.max_drawdown {
            self.stopped = true;
        }
        let loss = -(now.pnl.get() as f64) * scale.quote(Money::new(1).expect("an atom"));
        if let Some(budget_bps) = self.budget_bps
            && held != 0.0
            && loss > budget_usd(budget_bps, self.cap, mark)
        {
            log(&format!(
                "slot {slot}: the loss passed what the carry pays; out"
            ));
            self.stopped = true;
        }
        if self.stopped {
            trade_toward(intents, &scale, perp, held, 0.0, 8);
            return;
        }
        if !self.landed || now.is_last() {
            return;
        }
        self.trade(process, slot, perp, intents, held);
    }

    /// Funding landed: hold what the told process pays for.
    fn trade(
        &mut self,
        process: Process,
        slot: u64,
        perp: &Perp,
        intents: &mut Intents,
        held: f64,
    ) {
        let now_bps = premium_bps(perp, &self.scale).unwrap_or(process.mean_bps);
        let seconds_left = self.end_slot.saturating_sub(slot) as f64 * SLOT_SECONDS;
        let expected = process.expected_bps(now_bps, seconds_left);
        if self.budget_bps.is_none() {
            let noise = INDEX_SD_BPS_PER_S * seconds_left.sqrt();
            self.budget_bps = Some((expected.abs() + noise).max(MIN_BUDGET_BPS));
        }
        let side = -expected.signum();
        let risk = INDEX_SD_BPS_PER_S * seconds_left.sqrt();
        let edge = weighted_edge(expected.abs() - ENTRY_COST_BPS, risk);
        let target = side * (edge / FULL_EDGE_BPS).clamp(0.0, 1.0) * self.cap;
        let wanted = if target * held >= 0.0 && target.abs() > held.abs() {
            target
        } else {
            held
        };
        log(&format!(
            "slot {slot}: premium {now_bps:.2} bp, expected {expected:.1} bp, edge {edge:.1}, held {held:.2}, target {wanted:.2}"
        ));
        if wanted != held && slot >= self.last_trade_slot + PACE_SLOTS {
            trade_toward(intents, &self.scale, perp, held, wanted, 1);
            self.last_trade_slot = slot;
        }
    }
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Informed);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_regime_is_read() {
        let p = Process::from_regime(
            r#"{"premium_mean_bps": 1.5, "premium_sd_bps": 0.841, "premium_half_life_slots": 43.68,
                "funding": {"interval_seconds": 3, "period_seconds": 24, "max_rate": 1931},
                "orders_per_minute": 1.335, "informed_share": 0.12,
                "arbitrageur_latency_slots": 1, "arbitrageur_edge_bps": 4.2}"#,
        )
        .unwrap();
        assert_eq!(p.period_s, 24.0);
        // At the level, the expected funding is the level's.
        assert!((p.expected_bps(1.5, 240.0) - 15.0).abs() < 1e-9);
        // Above it, a little more, and never more than the excess's integral.
        let more = p.expected_bps(3.5, 240.0) - 15.0;
        assert!(more > 0.0 && more < 2.0 * 10.92 / std::f64::consts::LN_2 / 24.0 + 1e-9);
    }

    #[test]
    fn the_budget_is_the_carry_on_the_cap() {
        // 20 bp of 125 SOL at $80: $20.
        assert!((budget_usd(20.0, 125.0, 80.0) - 20.0).abs() < 1e-9);
    }

    #[test]
    fn the_weighted_edge_charges_losses() {
        assert!(weighted_edge(10.0, 0.0) == 10.0);
        assert!(weighted_edge(10.0, 16.0) < 10.0);
        assert!(weighted_edge(10.0, 16.0) > 7.0);
        assert!(weighted_edge(-1.0, 16.0) < -1.0);
        assert!((erfc(0.0) - 1.0).abs() < 1e-6);
        assert!((erfc(1.0) - 0.157_299_2).abs() < 1e-6);
    }
}
