//! Reference: a SOL carry desk that sells the perp's premium for Phoenix's
//! funding when the funding it expects to collect pays for the trade and
//! the risk.
//!
//! It knows what the instruction states of SOL's basis across weeks (a
//! level of +1.43 bp, spread 0.67 bp, a wander of 0.84 bp around it that
//! halves every 3.64 funding intervals), never this session's level. Each
//! step it reads the index and the book's best bid and ask (the run loop's
//! read), and once, from the PerpAssetMap, the session's funding interval
//! and period. It estimates the session's level by shrinking the premium's
//! running mean toward the stated prior, weighting the mean by how many
//! half-lives it has seen ([`Estimate`]). From the estimate it prices the
//! funding a short collects over the rest of the session (the level over
//! the period, each second), takes off what getting in costs
//! ([`ENTRY_COST_BPS`]), and weighs what is left against the index's risk
//! over the same time as scoring weighs losses (1.5 times). It holds a
//! share of [`CAP_SHARE`] of the cap when that edge reaches [`FULL_EDGE_BPS`],
//! less as it thins, nothing when it doesn't.
//!
//! It adds in [`SLICE`] SOL market orders every [`PACE_SLOTS`] slots, so the
//! book and the arbitrageur come back between. It sheds toward its target
//! only when the estimate turns against the position by more than getting
//! out costs (the basis ran the other way), and otherwise holds: a position
//! held at the close pays no fee. It flattens if the drawdown passes
//! [`STOP_SHARE`] of the limit.
//!
//! It builds two ways: a strategy component (`bot.wasm`, the task's oracle
//! solution), and a process (`src/main.rs`), the anchor hidden sets are
//! scored against.

use mtx_kit::{
    decide::units::FINE_BITS,
    log,
    prelude::*,
    venue::{PhoenixVenue, phoenix_rise::accounts::perp_asset_map::PerpAssetMap},
};

/// What the instruction states of SOL's premium across five-day windows,
/// bp: the level's mean and spread, and the wander's spread and half-life
/// in funding intervals.
pub const PRIOR_MEAN_BPS: f64 = 1.434;
pub const PRIOR_SD_BPS: f64 = 0.665;
pub const WANDER_SD_BPS: f64 = 0.841;
pub const WANDER_HALF_LIFE_INTERVALS: f64 = 3.64;
/// What getting in costs, bp: Phoenix's 3.5 bp taker fee, and about as much
/// again of walk, which the arbitrageur buys back from 3.5 to 5 bp under
/// the index.
pub const ENTRY_COST_BPS: f64 = 7.0;
/// The index's sd a second, bp: SOL's calibration (`per_second_sd`).
pub const INDEX_SD_BPS_PER_S: f64 = 0.822;
/// How scoring weighs a loss against a gain.
pub const LOSS_WEIGHT: f64 = 1.5;
/// The loss-weighted edge, bp, at which it holds its whole share.
pub const FULL_EDGE_BPS: f64 = 6.0;
/// The share of the cap it uses.
pub const CAP_SHARE: f64 = 0.6;
/// Slots it watches before it trades.
pub const WARMUP_SLOTS: u64 = 40;
/// The share of the drawdown limit past which it flattens.
pub const STOP_SHARE: f64 = 0.6;
/// The market it trades, as the mandate's universe names it.
pub const MARKET: &str = "phoenix:perp:SOL";
/// The market order it trades by, SOL, how often, and how far through the
/// book it reaches.
pub const SLICE: f64 = 5.0;
pub const PACE_SLOTS: u64 = 4;
pub const REACH: f64 = 0.002;
/// Less than this, SOL, isn't worth an order.
pub const MIN_ORDER: f64 = 0.5;
const SLOT_SECONDS: f64 = 0.25;

/// The session's funding settings, from the PerpAssetMap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FundingClock {
    pub interval_s: f64,
    pub period_s: f64,
}

/// The session's premium level, estimated: the premium's running mean,
/// shrunk toward the stated prior by how much it has seen.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Estimate {
    sum_bps: f64,
    slots: f64,
}

impl Estimate {
    /// Adds `premium_bps` read over `slots` slots.
    pub fn add(&mut self, premium_bps: f64, slots: f64) {
        assert!(slots >= 0.0);
        self.sum_bps += premium_bps * slots;
        self.slots += slots;
    }

    /// The level, bp, given how many slots a funding interval lasts. The
    /// running mean of an AR(1) wander has the variance of one read over
    /// about `slots / (2 tau)` independent ones (tau its time constant),
    /// and the half-tick quantization adds about as much again.
    pub fn level_bps(&self, interval_slots: f64) -> f64 {
        assert!(interval_slots > 0.0);
        if self.slots <= 0.0 {
            return PRIOR_MEAN_BPS;
        }
        let tau = WANDER_HALF_LIFE_INTERVALS * interval_slots / std::f64::consts::LN_2;
        let samples = (self.slots / (2.0 * tau)).max(0.0);
        let read_var = 2.0 * WANDER_SD_BPS * WANDER_SD_BPS;
        let mean_var = read_var / samples.max(1e-9);
        let prior_var = PRIOR_SD_BPS * PRIOR_SD_BPS;
        let mean = self.sum_bps / self.slots;
        (PRIOR_MEAN_BPS / prior_var + mean / mean_var) / (1.0 / prior_var + 1.0 / mean_var)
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

/// The most bytes of the PerpAssetMap the feed holds: every market's
/// oracle, mark and funding, a few hundred kilobytes at most.
pub const ASSET_MAP_BYTES_MAX: usize = RAW_BYTES_MAX;

/// The most bytes of a market symbol the state keeps: Phoenix's symbols are
/// a few letters.
const SYMBOL_BYTES_MAX: usize = 16;

/// The session's funding interval and period, from the PerpAssetMap's
/// bytes: `None` if the map names no such market, or still has mainnet's
/// hourly settings.
pub fn read_funding(data: &[u8], symbol: &str) -> Result<Option<FundingClock>, String> {
    let map = PerpAssetMap::try_from_account_bytes(data).map_err(|e| e.to_string())?;
    let Some(entry) = map.find_by_symbol(symbol).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let f = entry.metadata.funding_accumulator();
    let interval_s = f.funding_interval_seconds.as_inner() as f64;
    let period_s = f.funding_period_seconds.as_inner() as f64;
    // Mainnet's hourly settings are the snapshot's until the session's land.
    if interval_s < 1.0 || period_s < interval_s || interval_s >= 3_600.0 {
        return Ok(None);
    }
    Ok(Some(FundingClock {
        interval_s,
        period_s,
    }))
}

/// A price between ticks in dollars: the index, the mark.
fn usd(scale: &Scale, price: FinePrice) -> f64 {
    let one_tick = Price::new(1).expect("one tick is in range");
    price.bits() as f64 / (1u128 << FINE_BITS) as f64 * scale.price(one_tick)
}

/// The book's premium over the index, bp, from the best bid and ask.
pub fn premium_bps(perp: &Perp, scale: &Scale) -> Option<f64> {
    let (bid, ask) = (perp.best_bid?, perp.best_ask?);
    let (bid, ask) = (scale.price(bid), scale.price(ask));
    let index = usd(scale, perp.index_fine);
    if !(bid > 0.0 && ask >= bid && index > 0.0) {
        return None;
    }
    Some(((bid + ask) / 2.0 / index - 1.0) * 10_000.0)
}

/// Takes toward `target` from `held`: up to `slices` market orders of at
/// most [`SLICE`], reaching [`REACH`] through the book. Sizes round to the
/// nearest lot and limits to the tick on the order's side, as the venue
/// rounds them.
pub fn trade_toward(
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

/// What it holds next, from what it holds and what it wants: it adds toward
/// the target, and sheds only when the estimate turned against the position
/// by more than getting out costs.
pub fn next_position(held: f64, target: f64, against_bps: f64) -> f64 {
    let adding = target * held >= 0.0 && target.abs() > held.abs();
    if adding {
        return target;
    }
    if against_bps > ENTRY_COST_BPS {
        return target;
    }
    held
}

mtx_kit::watches! {
    /// What the desk reads: the market, and the PerpAssetMap.
    pub struct CarryWatch, sources CarrySources {
        perp: Perp,
        /// The PerpAssetMap: the session's funding interval and period.
        asset_map: RawAccount<ASSET_MAP_BYTES_MAX>,
    }
}

/// The carry desk, as a [`Strategy`], and what it carries from step to
/// step: its parameters are the constants above.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Carry {
    scale: Scale,
    /// The market's symbol, for the PerpAssetMap's entry.
    symbol: [u8; SYMBOL_BYTES_MAX],
    symbol_len: usize,
    /// Where the PerpAssetMap is.
    asset_map: Address,
    /// The share of the cap it uses, base units, and the drawdown it
    /// stops past, USD.
    cap: f64,
    max_drawdown: f64,
    start_slot: u64,
    end_slot: u64,
    funding: Option<FundingClock>,
    estimate: Estimate,
    last_slot: u64,
    last_trade_slot: u64,
    stopped: bool,
    /// Whether the session is one it can trade: its market allowed by the
    /// mandate and the venue's metadata readable. Otherwise it watches and
    /// does nothing.
    ready: bool,
}

impl Carry {
    fn symbol(&self) -> &str {
        std::str::from_utf8(&self.symbol[..self.symbol_len]).unwrap_or_default()
    }
}

impl Strategy for Carry {
    type Watch = CarryWatch;

    fn start(&mut self, session: &Session) -> Result<CarrySources, Unresolved> {
        let sol = session.perp(MARKET)?;
        let scale = sol.scale;
        let allowance = session
            .mandate
            .universe
            .iter()
            .find(|a| a.instrument.to_string() == sol.name);
        let asset_map = PhoenixVenue::from_json(&session.metadata)
            .ok()
            .and_then(|venue| venue.perp_asset_map().ok())
            .map(|key| Address(key.to_bytes()));
        let mut symbol = [0u8; SYMBOL_BYTES_MAX];
        let symbol_len = sol.symbol.len().min(SYMBOL_BYTES_MAX);
        symbol[..symbol_len].copy_from_slice(&sol.symbol.as_bytes()[..symbol_len]);
        let session_cap = scale.base(sol.cap);
        let session_drawdown = scale.quote(session.drawdown_max);
        let ready = allowance.is_some() && asset_map.is_some();
        if !ready {
            log("the session's market is outside the mandate, or its metadata is unreadable");
        }
        *self = Carry {
            scale,
            symbol,
            symbol_len,
            // A session without the map reads nothing there, and isn't ready.
            asset_map: asset_map.unwrap_or_default(),
            cap: allowance.map_or(0.0, |a| session_cap.min(a.max_position) * CAP_SHARE),
            max_drawdown: session
                .mandate
                .limits
                .max_drawdown_usd
                .map_or(session_drawdown, |l| l.min(session_drawdown)),
            start_slot: session.start_slot,
            end_slot: session.end_slot,
            funding: None,
            estimate: Estimate::default(),
            last_slot: session.start_slot,
            last_trade_slot: 0,
            stopped: false,
            ready,
        };
        Ok(CarrySources {
            perp: sol.id,
            asset_map: Source::at(self.asset_map),
        })
    }

    fn step(&mut self, now: &Now, watched: &CarryWatch, intents: &mut Intents) {
        // The task's market comes with the host's step: it is always read.
        let Ok(perp) = watched.perp.value.as_ref() else {
            return;
        };
        if self.ready {
            self.trade_step(now, perp, watched, intents);
        }
    }

    fn holds(&self) -> bool {
        self.symbol_len <= SYMBOL_BYTES_MAX
            && self.cap >= 0.0
            && self.max_drawdown >= 0.0
            && self.last_slot >= self.start_slot.min(self.last_slot)
    }
}

impl Carry {
    fn trade_step(&mut self, now: &Now, perp: &Perp, watched: &CarryWatch, intents: &mut Intents) {
        if self.funding.is_none() {
            // An unreadable map skips the step, as a failed read always has.
            let Ok(raw) = watched.asset_map.value.as_ref() else {
                return;
            };
            let Ok(funding) = read_funding(raw.data(), self.symbol()) else {
                return;
            };
            self.funding = funding;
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
        if scale.quote(now.drawdown) > STOP_SHARE * self.max_drawdown {
            self.stopped = true;
        }
        if self.stopped {
            trade_toward(intents, &scale, perp, held, 0.0, 8);
            return;
        }
        let Some(premium) = premium_bps(perp, &scale) else {
            return;
        };
        let slot = now.slot;
        let elapsed = slot.saturating_sub(self.last_slot) as f64;
        self.last_slot = slot;
        self.estimate.add(premium, elapsed);
        let Some(funding) = self.funding else {
            return;
        };
        if slot < self.start_slot + WARMUP_SLOTS || now.is_last() {
            return;
        }
        self.trade(now.slot, perp, intents, held, premium, funding);
    }

    /// Past the warm-up, with the funding known: hold what the estimate
    /// pays for.
    fn trade(
        &mut self,
        slot: u64,
        perp: &Perp,
        intents: &mut Intents,
        held: f64,
        premium: f64,
        funding: FundingClock,
    ) {
        let interval_slots = funding.interval_s / SLOT_SECONDS;
        let level = self.estimate.level_bps(interval_slots);
        // The funding a short collects over the rest of the session, bp of
        // its notional, at the estimated level.
        let seconds_left = self.end_slot.saturating_sub(slot) as f64 * SLOT_SECONDS;
        let expected = level * seconds_left / funding.period_s;
        let side = -expected.signum();
        let risk = INDEX_SD_BPS_PER_S * seconds_left.sqrt();
        let edge = weighted_edge(expected.abs() - ENTRY_COST_BPS, risk);
        let target = side * (edge / FULL_EDGE_BPS).clamp(0.0, 1.0) * self.cap;
        // How much the estimate now says the held side pays against it.
        let against = if held * side < 0.0 {
            expected.abs()
        } else {
            0.0
        };
        let wanted = next_position(held, target, against);
        log(&format!(
            "slot {}: premium {premium:.2} bp, level {level:.2}, expected {expected:.1} bp, edge {edge:.1}, held {held:.2}, target {wanted:.2}",
            slot - self.start_slot
        ));
        if (wanted - held).abs() >= MIN_ORDER && slot >= self.last_trade_slot + PACE_SLOTS {
            trade_toward(intents, &self.scale, perp, held, wanted, 1);
            self.last_trade_slot = slot;
        }
    }
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Carry);

#[cfg(test)]
mod tests {
    use super::*;

    fn scale() -> Scale {
        // SOL on Phoenix: lots of a hundredth, ticks of a thousandth.
        Scale::new(100.0, 1_000.0, 1_000_000.0).unwrap()
    }

    fn perp(bid: Option<f64>, ask: Option<f64>, index: f64) -> Perp {
        let scale = scale();
        let fine = scale.fine_price(index).unwrap();
        Perp {
            // The snapshot's own market, first.
            venue: PerpId::unchecked(VenueId::new(0).unwrap()),
            mark: fine.floor(),
            oracle: fine.floor(),
            index: fine.floor(),
            mark_fine: fine,
            oracle_fine: fine,
            index_fine: fine,
            best_bid: bid.map(|bid| scale.ticks(bid).unwrap()),
            best_ask: ask.map(|ask| scale.ticks(ask).unwrap()),
            depth: None,
            position: Position::ZERO,
            resting_bids: Size::ZERO,
            resting_asks: Size::ZERO,
            orders: Default::default(),
            cap: Size::new(10_000).unwrap(),
            scale,
        }
    }

    /// The intents a step may place under a cap of 10,000 lots.
    fn intents() -> Intents {
        Intents::for_snapshot(&Snapshot {
            limits: Limits {
                cap: Size::new(10_000).unwrap(),
                ..Limits::default()
            },
            ..Snapshot::default()
        })
    }

    #[test]
    fn the_premium_is_the_mid_over_the_index() {
        let premium = premium_bps(&perp(Some(100.01), Some(100.03), 100.0), &scale()).unwrap();
        assert!((premium - 2.0).abs() < 1e-9);
        assert!(premium_bps(&perp(None, Some(100.03), 100.0), &scale()).is_none());
    }

    #[test]
    fn it_slices_toward_the_target_at_the_venues_rounding() {
        let perp = perp(Some(100.0), Some(100.02), 100.0);
        let mut sheet = intents();
        trade_toward(&mut sheet, &scale(), &perp, 0.0, -12.0, 8);
        let lines: Vec<Intent> = sheet.lines().map(|line| line.intent).collect();
        // The mid less 0.2%, 99.80998, rounded up for a sell.
        let sell = |lots| Intent::Take {
            side: Side::Ask,
            size: Size::new(lots).unwrap(),
            limit: Price::new(99_810).unwrap(),
        };
        assert_eq!(lines, vec![sell(500), sell(500), sell(200)]);
        let mut sheet = intents();
        trade_toward(&mut sheet, &scale(), &perp, 0.0, -12.0, 1);
        assert_eq!(sheet.len(), 1);
    }

    /// With nothing seen it is the prior; with a long look it is the mean.
    #[test]
    fn the_estimate_shrinks_toward_the_prior() {
        let mut e = Estimate::default();
        assert_eq!(e.level_bps(12.0), PRIOR_MEAN_BPS);
        e.add(0.0, 40.0);
        let early = e.level_bps(12.0);
        assert!(early < PRIOR_MEAN_BPS && early > 0.9, "{early}");
        e.add(0.0, 1_500.0);
        assert!(e.level_bps(12.0) < 0.5, "{}", e.level_bps(12.0));
    }

    #[test]
    fn it_adds_and_sheds_only_against_its_cost() {
        assert_eq!(next_position(-10.0, -20.0, 0.0), -20.0);
        assert_eq!(next_position(-20.0, -10.0, 0.0), -20.0);
        assert_eq!(next_position(-20.0, 0.0, 3.0), -20.0);
        assert_eq!(next_position(-20.0, 0.0, 9.0), 0.0);
    }

    #[test]
    fn the_weighted_edge_charges_losses() {
        assert!(weighted_edge(10.0, 16.0) < 10.0);
        assert!(weighted_edge(10.0, 16.0) > 7.0);
        assert!((erfc(1.0) - 0.157_299_2).abs() < 1e-6);
    }

    #[test]
    fn an_unreadable_map_is_no_funding() {
        assert!(read_funding(&[0; 8], "SOL").is_err());
    }
}
