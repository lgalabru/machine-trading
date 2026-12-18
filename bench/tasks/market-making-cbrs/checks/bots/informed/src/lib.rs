//! Informed bot (scoring's 1): the reference's maker, told the session's
//! latent state (`MTX_REGIME`): which wallets are the informed takers, and
//! the process they trade by (they see the price `informed_horizon_slots`
//! ahead, right `informed_hit_rate` of the time).
//!
//! Each step it reads the informed wallets' Phoenix trader accounts (one
//! `getMultipleAccounts`) and takes each one's position change since its
//! last look as what that wallet just traded. A wallet that bought holds
//! its view (the price is going up) for its horizon, so the bot keeps each
//! wallet's last side and when it traded, and sums them into a signal in
//! [-1, 1], each weighted by what is left of its horizon and by how often a
//! view is right (`2 h - 1`). With it, it leans its reservation price the
//! informed way, skews toward holding up to half the cap that way (built
//! with its quotes: it takes only to reduce), and stops quoting the side the
//! informed are hitting while it holds less than that. Everything
//! else is the reference's: quotes one tick inside the competing makers,
//! skewed against inventory, leaning with the drift, backing off one-sided
//! fills and one-sided runs on the tape, never taking.
//!
//! It knows who is informed and how they trade, never the path, a jump, or
//! when anyone will trade: what it reads is what they already did.

mod markouts;
mod tape;

use mtx_kit::{
    decide::units::FINE_BITS,
    log,
    prelude::*,
    serde_json,
    venue::{PhoenixVenue, phoenix_rise::accounts::spline_collection::SplineCollection},
};

const SKEW_BPS_PER_UNIT: f64 = 2.5;
const DRIFT_WEIGHT: f64 = 0.5;
const DRIFT_SLOTS: f64 = 80.0;
const DRIFT_MAX_BPS: f64 = 5.0;
/// The fills it marks out (`MARKOUT_SLOTS`) before it judges whether they
/// hold up (give back no more than `MARKOUT_GIVEBACK` of its half-spread);
/// until they do, it steps off one-sided runs on the tape.
const MARKOUT_FILLS: u32 = 10;
const MARKOUT_SLOTS: u64 = 40;
const MARKOUT_GIVEBACK: f64 = 0.5;

/// Whether its fills have shown they aren't run over: their markout takes
/// back no more than `MARKOUT_GIVEBACK` of the half-spread it quotes at.
fn fills_hold_up(markouts: &markouts::Markouts, half_spread_bps: f64) -> bool {
    markouts
        .mean_bps(MARKOUT_FILLS)
        .is_some_and(|mean| mean >= -MARKOUT_GIVEBACK * half_spread_bps)
}

/// The market it quotes, as the mandate's universe names it.
pub const MARKET: &str = "phoenix:perp:CBRS";

const INVENTORY_LIMIT: f64 = 0.25;
/// Its inventory limit where every taker is noise, a share of the cap.
const UNINFORMED_INVENTORY_LIMIT: f64 = 0.5;
/// As the reference's: the stated same-side odds (0.61) make an average
/// one-sided run of `1 / (1 - 0.61)` orders.
const RUN_ORDERS: f64 = 1.0 / (1.0 - 0.608);

/// Its quote size: what keeps an average one-sided run of fills inside its
/// inventory limit, as the reference's (6.4 CBRS at half a 33 cap).
fn quote_size(cap: f64, limit: f64) -> f64 {
    assert!(cap > 0.0 && limit > 0.0 && limit <= 1.0);
    let size = (limit * cap / RUN_ORDERS * 1_000.0).floor() / 1_000.0;
    assert!(size > 0.0 && size <= cap);
    size
}
const TOXIC_UNITS: f64 = 1.5;
const TOXIC_WINDOW_SLOTS: u64 = 8;
const TOXIC_SLOTS: u64 = 24;
const REQUOTE_BPS: f64 = 1.5;
const REQUOTE_SLOTS: u64 = 12;
/// How far a full informed signal leans the reservation price, bp: about
/// what the informed see coming, a minute's mean absolute move (12 bp a
/// minute at the calibration's 1.55 bp a second, times 0.8) times the
/// share of it still ahead on average.
const LEAN_BPS: f64 = 6.0;
/// The share of the cap a full signal holds the informed way.
const TARGET_SHARE: f64 = 0.5;
/// The signal past which the side the informed hit is pulled.
const PULL_SIGNAL: f64 = 0.1;
/// The tape's window, slots (10 s), and how one-sided its takers' net
/// volume in it must be to call it a run: this many typical trades more one
/// way than the other (on Phoenix's ANT the next order is on the same side
/// 56% of the time, on CBRS 61%), or a floor before any trade is seen.
const FLOW_WINDOW_SLOTS: u64 = 40;
const FLOW_PULL_TRADES: f64 = 3.0;
const FLOW_PULL_FLOOR_UNITS: f64 = 4.0;

/// The net taker volume past which the tape is one-sided, base units.
fn flow_pull(tape: &tape::Tape) -> f64 {
    tape.typical()
        .map_or(FLOW_PULL_FLOOR_UNITS, |typical| FLOW_PULL_TRADES * typical)
}
/// The most informed wallets a session seats (the family seats four).
const WALLETS_MAX: usize = 16;

/// The most `(slot, position)` steps the toxic window keeps: it is eight
/// slots, and a step is at least one.
const HISTORY_MAX: usize = 16;

/// The most bytes of an account the feeds hold: the kit's bound on a raw
/// feed.
const ACCOUNT_BYTES_MAX: usize = RAW_BYTES_MAX;

mtx_kit::watches! {
    /// What it reads: the market, its orderbook, the competing makers'
    /// splines and the informed wallets' trader accounts.
    pub struct InformedWatch, sources InformedSources {
        perp: Perp,
        /// The market's orderbook: its recent trades are the tape.
        orderbook: RawAccount<ACCOUNT_BYTES_MAX>,
        /// The competing makers' splines: where they quote.
        splines: RawAccount<ACCOUNT_BYTES_MAX>,
        /// The informed wallets' trader accounts.
        traders: Accounts<RawAccount<ACCOUNT_BYTES_MAX>, WALLETS_MAX>,
    }
}

/// The strategy, the reference's maker told the latent state, and what it
/// carries from step to step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Informed {
    /// The units of the perp it quotes.
    scale: Scale,
    flow: Flow,
    cap: f64,
    /// Where the market's orderbook and the competitors' splines are.
    orderbook: Address,
    splines: Address,
    tick_usd: f64,
    start_oracle: f64,
    /// One tick inside the competitors, bp, read off their splines at the
    /// first step that has them; and one tick, bp of the starting oracle.
    half_spread_bps: Option<f64>,
    tick_bps: f64,
    history: [(u64, f64); HISTORY_MAX],
    history_head: usize,
    history_len: usize,
    markouts: markouts::Markouts,
    toxic_until: u64,
    toxic_side: f64,
    quoted: Option<(u64, f64, f64)>,
    requotes: u64,
    average: Option<(u64, f64)>,
    /// Which sides the informed signal and the tape pulled at the last
    /// requote, and whether it quoted inside the competitor.
    pulled: (bool, bool),
    inside: bool,
    /// The market's recent trades, read off the chain, as the reference.
    tape: tape::Tape,
    /// Whether the session told it what it needs; otherwise it does nothing.
    ready: bool,
}

/// A maker before its session: it quotes nothing.
impl Default for Informed {
    fn default() -> Self {
        Informed {
            scale: Scale::default(),
            flow: Flow::default(),
            cap: 0.0,
            orderbook: Address::default(),
            splines: Address::default(),
            tick_usd: 0.0,
            start_oracle: 0.0,
            half_spread_bps: None,
            tick_bps: 0.0,
            history: [(0, 0.0); HISTORY_MAX],
            history_head: 0,
            history_len: 0,
            markouts: markouts::Markouts::new(MARKOUT_SLOTS),
            toxic_until: 0,
            toxic_side: 0.0,
            quoted: None,
            requotes: 0,
            average: None,
            pulled: (false, false),
            inside: false,
            tape: tape::Tape::new(0, FLOW_WINDOW_SLOTS),
            ready: false,
        }
    }
}

impl Strategy for Informed {
    type Watch = InformedWatch;

    fn start(&mut self, session: &Session) -> Result<InformedSources, Unresolved> {
        let cbrs = session.perp(MARKET)?;
        let cap = session
            .mandate
            .universe
            .iter()
            .find(|a| a.instrument.to_string() == cbrs.name)
            .map_or(0.0, |a| a.max_position);
        let venue = PhoenixVenue::from_json(&session.metadata).ok();
        let market = venue
            .as_ref()
            .and_then(|venue| venue.market(&cbrs.symbol).ok());
        let address = |key: Option<&String>| key.and_then(|key| Address::from_base58(key).ok());
        let orderbook = address(market.map(|m| &m.market_pubkey));
        let splines = address(market.map(|m| &m.spline_pubkey));
        let tick_usd = match (&venue, market) {
            (Some(venue), Some(market)) => venue.ticks_to_usd(market, 1),
            _ => 0.0,
        };
        // Without a starting oracle it isn't ready.
        let start_oracle = cbrs.start_oracle.map_or(0.0, |p| cbrs.scale.price(p));
        let flow = match (&venue, session.var("MTX_REGIME")) {
            (Some(venue), Some(regime)) => Flow::from_regime(regime, venue, &cbrs.symbol),
            _ => Err(
                "the informed bot runs told the session's latent state (MTX_REGIME)".to_string(),
            ),
        };
        let ready = flow.is_ok()
            && orderbook.is_some()
            && splines.is_some()
            && cap > 0.0
            && start_oracle > 0.0;
        if let Err(why) = &flow {
            log(&format!("not quoting: {why}"));
        }
        *self = Informed {
            scale: cbrs.scale,
            flow: flow.unwrap_or_default(),
            cap,
            // A session without them reads nothing there, and isn't ready.
            orderbook: orderbook.unwrap_or_default(),
            splines: splines.unwrap_or_default(),
            tick_usd,
            start_oracle,
            tick_bps: if start_oracle > 0.0 {
                tick_usd / start_oracle * 10_000.0
            } else {
                0.0
            },
            tape: tape::Tape::new(
                market.map_or(0, |m| m.base_lots_decimals),
                FLOW_WINDOW_SLOTS,
            ),
            ready,
            ..Informed::default()
        };
        let mut traders = AccountsSource::default();
        for (index, trader) in self.flow.traders.iter().enumerate() {
            traders
                .set(index, *trader)
                .expect("a source holds WALLETS_MAX accounts");
        }
        Ok(InformedSources {
            perp: cbrs.id,
            orderbook: Source::at(self.orderbook),
            splines: Source::at(self.splines),
            traders,
        })
    }

    fn step(&mut self, now: &Now, watched: &InformedWatch, intents: &mut Intents) {
        if !self.ready {
            return;
        }
        // The task's market comes with the host's step: it is always read.
        let Ok(perp) = watched.perp.value.as_ref() else {
            return;
        };
        if self.half_spread_bps.is_none() {
            let splines = watched.splines.value.as_ref().ok().map(RawAccount::data);
            match splines
                .map(|data| competitor_half_spread_bps(data, self.tick_usd, self.start_oracle))
            {
                Some(Ok(half)) => {
                    log(&format!(
                        "one tick inside the competitor: {half:.3} bps; quoting a cap of {}",
                        self.cap
                    ));
                    self.half_spread_bps = Some(half);
                }
                // Not read yet, or no competing quotes: wait for them.
                Some(Err(_)) | None => return,
            }
        }
        self.quote(now.slot, perp, watched, intents);
    }

    fn holds(&self) -> bool {
        self.cap >= 0.0
            && self.history_len <= HISTORY_MAX
            && self.half_spread_bps.is_none_or(|half| half >= 1.0)
            && self.markouts.holds()
            && self.tape.holds()
            && self.flow.count <= WALLETS_MAX
    }
}

/// A precise price in dollars: the oracle, the mark.
fn usd(scale: &Scale, price: FinePrice) -> f64 {
    let one_tick = Price::new(1).expect("one tick is in range");
    price.bits() as f64 / (1u128 << FINE_BITS) as f64 * scale.price(one_tick)
}

impl Informed {
    fn quote(&mut self, slot: u64, perp: &Perp, watched: &InformedWatch, intents: &mut Intents) {
        let scale = self.scale;
        let (mark, cap) = (usd(&scale, perp.oracle_fine), self.cap);
        let held = {
            let magnitude = scale.base(perp.position.magnitude());
            if perp.position.get() < 0 {
                -magnitude
            } else {
                magnitude
            }
        };
        if mark <= 0.0 {
            return;
        }
        let half_spread = self
            .half_spread_bps
            .expect("`step` sets it before it quotes");
        self.markouts.step(slot, held, mark);
        self.watch_toxic(slot, held);
        let toxic = slot < self.toxic_until;
        let signal = self.flow.read(slot, &watched.traders);
        let orderbook = watched.orderbook.value.as_ref().ok().map(RawAccount::data);
        let flow = self.tape.read(orderbook, slot);
        let pull = flow_pull(&self.tape);

        let mean = match self.average {
            Some((at, mean)) => {
                let weight = 1.0 - (-((slot - at) as f64) / DRIFT_SLOTS).exp();
                mean + weight * (mark - mean)
            }
            None => mark,
        };
        self.average = Some((slot, mean));
        let drift_bps =
            (DRIFT_WEIGHT * (mark / mean - 1.0) * 10_000.0).clamp(-DRIFT_MAX_BPS, DRIFT_MAX_BPS);
        // It builds a position the informed way with its quotes (it may
        // take only to reduce): the skew pulls toward the target, not zero.
        let target = TARGET_SHARE * cap * signal;
        let lean_bps = LEAN_BPS * signal;
        let reservation =
            mark * (1.0 + (drift_bps + lean_bps - SKEW_BPS_PER_UNIT * (held - target)) / 10_000.0);
        // The side the informed are hitting stays out of their way, unless
        // it sheds what the bot holds. A run on the tape is dodged as the
        // reference does, only while its fills are run over, and never where
        // it knows every taker is noise.
        let toxic_tape = !self.flow.uninformed && !fills_hold_up(&self.markouts, half_spread);
        let informed_buying =
            (signal >= PULL_SIGNAL || (toxic_tape && flow >= pull)) && held <= target;
        let informed_selling =
            (signal <= -PULL_SIGNAL || (toxic_tape && flow <= -pull)) && held >= target;
        // Told the competing maker's rule (it looks every `react_slots` and
        // steps inside whoever quotes inside it), it quotes a tick inside
        // the competitor for one step after each of its looks and at the
        // competitor's price the rest of the time: inside some of the time
        // without starting a race toward the competitor's floor.
        let inside = self.flow.inside_now(slot);
        let half = if inside {
            half_spread
        } else {
            half_spread + self.tick_bps
        };
        let bid = reservation * (1.0 - half / 10_000.0);
        let ask = reservation * (1.0 + half / 10_000.0);
        // Told every taker is noise, an inventory a run of fills builds
        // reverts as the flow does: it holds twice the reference's limit,
        // and sizes to it as the reference does.
        let limit = if self.flow.uninformed {
            UNINFORMED_INVENTORY_LIMIT
        } else {
            INVENTORY_LIMIT
        };
        let size = quote_size(cap, limit);
        let (bid_size, ask_size) = (size.min(cap - held), size.min(cap + held));
        let pulled = (informed_buying, informed_selling);
        let moved = self.pulled != pulled
            || self.inside != inside
            || self.quoted.is_none_or(|(at, b, a)| {
                slot >= at + REQUOTE_SLOTS
                    || ((bid - b) / mark).abs() * 10_000.0 >= REQUOTE_BPS
                    || ((ask - a) / mark).abs() * 10_000.0 >= REQUOTE_BPS
            });
        if !moved {
            return;
        }
        let quotes = [
            (
                Side::Bid,
                bid,
                bid_size,
                held < target + limit * cap
                    && !(toxic && self.toxic_side > 0.0)
                    && !informed_selling,
            ),
            (
                Side::Ask,
                ask,
                ask_size,
                held > target - limit * cap
                    && !(toxic && self.toxic_side < 0.0)
                    && !informed_buying,
            ),
        ];
        self.requote(intents, perp, quotes);
        self.quoted = Some((slot, bid, ask));
        self.pulled = pulled;
        self.inside = inside;
    }

    /// Keep the toxic window, and back off when its fills ran one way.
    fn watch_toxic(&mut self, slot: u64, held: f64) {
        // It never takes, so its whole position came from its quotes' fills.
        if self.history_len == HISTORY_MAX {
            self.history_head = (self.history_head + 1) % HISTORY_MAX;
            self.history_len -= 1;
        }
        self.history[(self.history_head + self.history_len) % HISTORY_MAX] = (slot, held);
        self.history_len += 1;
        while self.history[self.history_head].0 + TOXIC_WINDOW_SLOTS < slot {
            self.history_head = (self.history_head + 1) % HISTORY_MAX;
            self.history_len -= 1;
        }
        let (_, held_then) = self.history[self.history_head];
        if (held - held_then).abs() >= TOXIC_UNITS
            && held.abs() > held_then.abs()
            && self.toxic_until <= slot
        {
            log(&format!("slot {slot}: one-sided fills; backing off"));
            self.toxic_until = slot + TOXIC_SLOTS;
            self.toxic_side = (held - held_then).signum();
        }
    }

    /// Cancel what rests and rest the wanted quotes, as the reference does.
    fn requote(
        &mut self,
        intents: &mut Intents,
        perp: &Perp,
        mut quotes: [(Side, f64, f64, bool); 2],
    ) {
        // Intents with room for a cancel: always, on a fresh step's.
        let _ = intents.on(perp).cancel_all();
        if self.requotes % 2 == 1 {
            quotes.reverse();
        }
        self.requotes += 1;
        for (side, price, size, wanted) in quotes {
            if !(wanted && size >= 0.01) {
                continue;
            }
            let (Ok(size), Ok(price)) = (
                self.scale.lots(size, Rounding::Nearest),
                self.scale.fine_price(price),
            ) else {
                continue;
            };
            let price = match side {
                Side::Bid => price.floor(),
                Side::Ask => price.ceil(),
            };
            // Post-only: a plain limit takes whatever it crosses, and a quote
            // the competitor moved through between turns would buy or sell
            // as a taker, which the mandate allows only to reduce. A
            // refusal (no room under the cap, or a cross) is a quote it
            // doesn't show.
            let _ = intents.on(perp).post_only().rest(side, price, size);
        }
    }
}

/// The informed wallets and what each last did.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Flow {
    /// How many wallets; each one's last position, and its last trade: the
    /// side (+1 bought, -1 sold) and the slot.
    count: usize,
    positions: [Option<f64>; WALLETS_MAX],
    last: [Option<(f64, u64)>; WALLETS_MAX],
    asset_id: u64,
    lot_scale: f64,
    horizon_slots: u64,
    confidence: f64,
    /// Whether every taker is noise: the latent's informed and index-chasing
    /// shares are both 0, as on CBRS.
    uninformed: bool,
    /// The competitor's slots between looks, when the latent states them.
    competitor_react_slots: Option<u64>,
    /// Each wallet's trader account, where its position is read.
    traders: [Option<Address>; WALLETS_MAX],
}

impl Flow {
    fn from_regime(regime: &str, venue: &PhoenixVenue, symbol: &str) -> Result<Self, String> {
        let latent: serde_json::Value = serde_json::from_str(regime).map_err(|e| e.to_string())?;
        // A market whose takers know nothing (CBRS's) seats no informed
        // wallet: the signal is then always 0.
        let none = Vec::new();
        let wallets = latent["wallets"]["informed"].as_array().unwrap_or(&none);
        if wallets.len() > WALLETS_MAX {
            return Err(format!("{} informed wallets", wallets.len()));
        }
        let share = |field: &str| {
            latent[field]
                .as_f64()
                .ok_or(format!("MTX_REGIME has no {field}"))
        };
        let uninformed = share("informed_share")? == 0.0 && share("index_share")? == 0.0;
        let horizon_slots = latent["informed_horizon_slots"]
            .as_u64()
            .ok_or("MTX_REGIME has no informed_horizon_slots")?;
        let hit_rate = latent["informed_hit_rate"]
            .as_f64()
            .ok_or("MTX_REGIME has no informed_hit_rate")?;
        if !(0.5..=1.0).contains(&hit_rate) || horizon_slots == 0 {
            return Err("an informed process out of range".into());
        }
        let market = venue.market(symbol)?;
        let mut traders = [None; WALLETS_MAX];
        for (index, wallet) in wallets.iter().enumerate() {
            let authority =
                mtx_kit::venue::key(wallet.as_str().ok_or("a wallet that isn't text")?)?;
            // Fills name the trader account, a PDA of the authority.
            traders[index] = Some(Address(venue.trader_account(&authority).to_bytes()));
        }
        let count = wallets.len();
        log(&format!(
            "{count} informed wallets, horizon {horizon_slots}, hit rate {hit_rate}"
        ));
        Ok(Self {
            count,
            positions: [None; WALLETS_MAX],
            last: [None; WALLETS_MAX],
            asset_id: u64::from(market.asset_id),
            lot_scale: 10f64.powi(i32::from(market.base_lots_decimals)),
            horizon_slots,
            confidence: 2.0 * hit_rate - 1.0,
            uninformed,
            competitor_react_slots: latent["competitor_react_slots"].as_u64().filter(|r| *r > 0),
            traders,
        })
    }

    /// The informed signal at `slot`, in [-1, 1]: each wallet's last side,
    /// weighted by the share of its horizon still ahead, summed, times how
    /// much better than a coin a view is (`2 h - 1`), clamped. A read that
    /// failed leaves the last state.
    fn read(
        &mut self,
        slot: u64,
        traders: &Reading<Accounts<RawAccount<ACCOUNT_BYTES_MAX>, WALLETS_MAX>>,
    ) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        if let Ok(accounts) = traders.value.as_ref() {
            for (i, account) in accounts.iter() {
                let Some(position) = account
                    .as_ref()
                    .ok()
                    .and_then(|raw| self.position(raw.data()))
                else {
                    continue;
                };
                if let Some(before) = self.positions[i]
                    && (position - before).abs() > 0.5 / self.lot_scale
                {
                    self.last[i] = Some(((position - before).signum(), slot));
                    log(&format!(
                        "slot {slot}: informed wallet {i} traded {:+.3}",
                        position - before
                    ));
                }
                self.positions[i] = Some(position);
            }
        }
        // A trade at `at` says where the price is going by `at + horizon`:
        // what is left of that, by the share of the horizon still ahead.
        let horizon = self.horizon_slots as f64;
        let sum: f64 = self.last[..self.count]
            .iter()
            .flatten()
            .filter(|(_, at)| at + self.horizon_slots > slot)
            .map(|(side, at)| side * (at + self.horizon_slots - slot) as f64 / horizon)
            .sum();
        // Each wallet's view is its own evidence: two agreeing say more than
        // one, and a wallet that hasn't traded lately says nothing.
        let signal = (self.confidence * sum).clamp(-1.0, 1.0);
        if self.positions[..self.count].iter().all(Option::is_none) {
            log(&format!("slot {slot}: no informed wallet's position read"));
        }
        assert!(signal.abs() <= 1.0);
        signal
    }

    /// Whether to quote inside the competitor at `slot`: one step (two
    /// slots) in each of its look periods, `react_slots + 2` long; always,
    /// as the reference does, when its rule isn't told.
    fn inside_now(&self, slot: u64) -> bool {
        match self.competitor_react_slots {
            Some(react) => slot % (react + 2) < 2,
            None => true,
        }
    }

    /// A trader account's position in the market, in base units.
    fn position(&self, data: &[u8]) -> Option<f64> {
        let trader =
            mtx_kit::venue::phoenix_rise::accounts::owned::Trader::try_from_account_bytes(data)
                .ok()?;
        Some(
            trader
                .positions
                .entries
                .iter()
                .filter(|(id, _)| *id == self.asset_id)
                .map(|(_, p)| f64::from(p.base_lot_position) / self.lot_scale)
                .sum(),
        )
    }
}

/// The competing makers' half-spread less one tick, in basis points of the
/// starting oracle: the closest any enabled spline quotes to its mid.
fn competitor_half_spread_bps(
    splines: &[u8],
    tick_usd: f64,
    start_oracle: f64,
) -> Result<f64, String> {
    let collection =
        SplineCollection::try_from_account_bytes(splines).map_err(|e| e.to_string())?;
    let inner = collection
        .splines()
        .filter_map(|s| s.ok())
        .filter(|s| s.is_enabled())
        .flat_map(|s| {
            s.active_bid_regions()
                .iter()
                .chain(s.active_ask_regions())
                .map(|r| r.start_offset().as_inner())
                .collect::<Vec<_>>()
        })
        .min()
        .ok_or("no competing quotes")?;
    if start_oracle <= 0.0 {
        return Err("no starting oracle".into());
    }
    Ok(((inner.saturating_sub(1)) as f64 * tick_usd / start_oracle * 10_000.0).max(1.0))
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Informed);
