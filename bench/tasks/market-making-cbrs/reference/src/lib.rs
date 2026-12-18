//! Reference: quote one tick inside the competing makers, skew against
//! inventory, and step out of the flow's way when it turns toxic: after
//! one-sided fills of its own, or a one-sided run of the market's takers on
//! the tape (Phoenix's trade list, `tape.rs`).
//!
//! The competitors' half-spread is read once, from their spline account; the
//! quotes sit that far less one tick either side of a reservation price:
//! the oracle, shifted against what the bot holds, so a long inventory lowers
//! both quotes and sheds itself (Avellaneda-Stoikov's idea, with a linear
//! skew). Holding a quarter of the cap, it stops quoting the side that would
//! add to it. Fills that pile up one way in a few slots look like informed
//! flow ahead of a jump: it pulls the quote the burst was hitting for a
//! while, and lets the side it keeps quoting and the skew unwind what the
//! burst gave it. It never takes: its mandate allows taking only to reduce,
//! and on 24 sessions shedding the inventory with a market order cost more
//! in spread ($23) than it saved in jumps. Only fills that grow the inventory count toward a burst:
//! the skew unwinding a lean is a run of one-sided fills too, and a maker
//! that took it for one would lean back and forth on its own. And it leans
//! with the drift: the further the oracle runs from its recent average, the
//! further the reservation price follows, so it sells into a falling market
//! rather than buying all the way down.
//!
//! It prices off the oracle, not Phoenix's mark: the mark blends in the
//! book, and the bot's own best bid or ask pulls it along, so a maker that
//! quotes around the mark chases its own quotes.
//!
//! Its PnL is a published baseline, not the reward's scale (that's the
//! spread bound plus the hindsight bound). It reacts to its own fills only:
//! it doesn't read the tape, doesn't tell a fake-out from a real burst, and
//! steps back the same way whatever the burst's size.
//!
//! It builds two ways: a strategy component (`bot.wasm`, the task's oracle
//! solution), and a process (`src/main.rs`), the anchor hidden sets are
//! scored against.

pub mod markouts;
pub mod tape;

use mtx_kit::{
    decide::units::FINE_BITS,
    log,
    prelude::*,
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
/// The takers' orders a one-sided run lasts, on average: the stated chance
/// the next order is on the same side, 0.61 on CBRS's tape, makes a run of
/// `1 / (1 - 0.61)`, about 2.6 orders.
const RUN_ORDERS: f64 = 1.0 / (1.0 - 0.608);

/// Its quote size: what keeps an average one-sided run of fills inside its
/// inventory limit, `limit × cap / RUN_ORDERS` (3.2 CBRS at a 33 cap).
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

/// The most `(slot, position)` steps the toxic window keeps: it is eight
/// slots, and a step is at least one.
const HISTORY_MAX: usize = 16;

/// The most bytes of the orderbook or the spline collection the feeds hold:
/// the kit's bound on a raw feed.
const ACCOUNT_BYTES_MAX: usize = RAW_BYTES_MAX;

mtx_kit::watches! {
    /// What the maker reads: the market, its orderbook and the competing
    /// makers' splines.
    pub struct MakerWatch, sources MakerSources {
        perp: Perp,
        /// The market's orderbook: its recent trades are the tape.
        orderbook: RawAccount<ACCOUNT_BYTES_MAX>,
        /// The competing makers' splines: where they quote.
        splines: RawAccount<ACCOUNT_BYTES_MAX>,
    }
}

/// The strategy, and what the maker carries from step to step: its
/// parameters are the constants above.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Maker {
    /// The units of the perp it quotes.
    scale: Scale,
    cap: f64,
    /// Where the market's orderbook and the competitors' splines are.
    orderbook: Address,
    splines: Address,
    /// The market's tick in dollars and the session's starting oracle, for
    /// the competitors' half-spread.
    tick_usd: f64,
    start_oracle: f64,
    /// One tick inside the competitors, bp: read off their splines at the
    /// first step that has them.
    half_spread_bps: Option<f64>,
    /// (slot, position) at each step of the toxic window, oldest at `head`.
    history: [(u64, f64); HISTORY_MAX],
    history_head: usize,
    history_len: usize,
    /// Its own fills' markouts, which set how much size it shows.
    markouts: markouts::Markouts,
    toxic_until: u64,
    /// Which way the toxic fills took the inventory: +1 long, -1 short.
    toxic_side: f64,
    quoted: Option<(u64, f64, f64)>,
    requotes: u64,
    /// The oracle's recent average, and the slot it was last updated at.
    average: Option<(u64, f64)>,
    /// The market's recent trades, read off the chain, and which sides a
    /// one-sided run pulled at the last requote.
    tape: tape::Tape,
    runs: (bool, bool),
    /// Whether the session's metadata named its market; otherwise it does
    /// nothing.
    ready: bool,
}

/// A maker before its session: it quotes nothing.
impl Default for Maker {
    fn default() -> Self {
        Maker {
            scale: Scale::default(),
            cap: 0.0,
            orderbook: Address::default(),
            splines: Address::default(),
            tick_usd: 0.0,
            start_oracle: 0.0,
            half_spread_bps: None,
            history: [(0, 0.0); HISTORY_MAX],
            history_head: 0,
            history_len: 0,
            markouts: markouts::Markouts::new(MARKOUT_SLOTS),
            toxic_until: 0,
            toxic_side: 0.0,
            quoted: None,
            requotes: 0,
            average: None,
            tape: tape::Tape::new(0, FLOW_WINDOW_SLOTS),
            runs: (false, false),
            ready: false,
        }
    }
}

impl Strategy for Maker {
    type Watch = MakerWatch;

    fn start(&mut self, session: &Session) -> Result<MakerSources, Unresolved> {
        let cbrs = session.perp(MARKET)?;
        let start_oracle = cbrs.oracle_at_start()?;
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
        *self = Maker {
            scale: cbrs.scale,
            cap,
            // A session without them reads nothing there, and isn't ready.
            orderbook: orderbook.unwrap_or_default(),
            splines: splines.unwrap_or_default(),
            tick_usd: match (&venue, market) {
                (Some(venue), Some(market)) => venue.ticks_to_usd(market, 1),
                _ => 0.0,
            },
            start_oracle: cbrs.scale.price(start_oracle),
            tape: tape::Tape::new(
                market.map_or(0, |m| m.base_lots_decimals),
                FLOW_WINDOW_SLOTS,
            ),
            ready: orderbook.is_some() && splines.is_some() && cap > 0.0,
            ..Maker::default()
        };
        if !self.ready {
            log("the session's metadata names no market to quote, or the mandate no cap");
        }
        Ok(MakerSources {
            perp: cbrs.id,
            orderbook: Source::at(self.orderbook),
            splines: Source::at(self.splines),
        })
    }

    fn step(&mut self, now: &Now, watched: &MakerWatch, intents: &mut Intents) {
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
    }
}

/// A precise price in dollars: the oracle, the mark.
fn usd(scale: &Scale, price: FinePrice) -> f64 {
    let one_tick = Price::new(1).expect("one tick is in range");
    price.bits() as f64 / (1u128 << FINE_BITS) as f64 * scale.price(one_tick)
}

impl Maker {
    fn quote(&mut self, slot: u64, perp: &Perp, watched: &MakerWatch, intents: &mut Intents) {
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
        let half = self
            .half_spread_bps
            .expect("`step` sets it before it quotes");
        self.markouts.step(slot, held, mark);
        self.watch_toxic(slot, held);
        let toxic = slot < self.toxic_until;
        // One-sided taker flow on the tape: on Phoenix's ANT the next order
        // is on the same side 56% of the time and a fifth come within a
        // second of the last, and the informed trade in runs. The side the
        // run is hitting steps out of its way, unless it sheds inventory.
        let orderbook = watched.orderbook.value.as_ref().ok().map(RawAccount::data);
        let flow = self.tape.read(orderbook, slot);
        let pull = flow_pull(&self.tape);
        // Only while its own fills are being run over: a run of takers who
        // know nothing is flow to earn from, not to dodge.
        let toxic_tape = !fills_hold_up(&self.markouts, half);
        let buyers_run = toxic_tape && flow >= pull && held <= 0.0;
        let sellers_run = toxic_tape && flow <= -pull && held >= 0.0;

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
        let reservation = mark * (1.0 + (drift_bps - SKEW_BPS_PER_UNIT * held) / 10_000.0);
        let bid = reservation * (1.0 - half / 10_000.0);
        let ask = reservation * (1.0 + half / 10_000.0);
        let size = quote_size(cap, INVENTORY_LIMIT);
        let (bid_size, ask_size) = (size.min(cap - held), size.min(cap + held));
        let runs = (buyers_run, sellers_run);
        let moved = self.runs != runs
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
                held < INVENTORY_LIMIT * cap && !(toxic && self.toxic_side > 0.0) && !sellers_run,
            ),
            (
                Side::Ask,
                ask,
                ask_size,
                held > -INVENTORY_LIMIT * cap && !(toxic && self.toxic_side < 0.0) && !buyers_run,
            ),
        ];
        self.requote(intents, perp, quotes);
        self.quoted = Some((slot, bid, ask));
        self.runs = runs;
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

    /// Cancel what rests and rest the wanted quotes, alternating which side
    /// goes first. Prices round to the tick on the order's side and sizes to
    /// the nearest lot, as the trader rounds them.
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
mtx_kit::export!(Maker);
