//! Building blocks for a market maker, pure and composable, in the exact
//! units a [`Strategy`](crate::Strategy) decides in: where to quote off the
//! book ([`touch_targets`]), how one-sided the takers have been
//! ([`taker_flow`]), and when to stop quoting the side they hit
//! ([`Guard`]). A strategy composes them in its `step`; each is a
//! function of what it is given, or a small `Copy` value it keeps in its
//! struct, so each is tested on its own. [`Tape`] is the watch that hands a
//! strategy a venue's trades.
//!
//! Prices are ticks, sizes lots, and moves parts per million (a basis point
//! is 100 ppm), all integers: a quote is a whole tick and a threshold
//! compares exactly.
//!
//! - **Quote off the book, not the oracle.** On Phoenix the book leads and
//!   the oracle follows by seconds; a maker quoting around the oracle
//!   crosses the book and takes. [`touch_targets`] joins the touch, steps a
//!   tick inside only where the spread has room, skews against inventory,
//!   steps back from a moving book and a far oracle, and never crosses.
//! - **Watch the takers.** A maker is picked off by takers who know the
//!   next tick: their orders come one-sided just before it moves.
//!   [`taker_flow`] is the share of the recent taker volume that bought.
//! - **Watch the exchanges.** SOL's price is made off-chain and Phoenix
//!   follows about half a second later: a maker's fills right after the
//!   exchange moved against them are the worst. [`Lead`] tracks a reference
//!   venue's mid (an exchange, as the live runtime shows it in
//!   `market.venues`) and [`lead_call`] says which side its move runs into.
//! - **Keep transactions few.** [`Momentum`] tracks the mid's recent move,
//!   [`Requote`] says when quotes are worth replacing, and [`place`] sends
//!   them post-only, sized against the cap.
//! - **Stop quoting the side being hit.** When that share passes a
//!   threshold, [`Guard`] says which side to pull, and holds it a while:
//!   takers buying hard lift the asks before a rally, so the asks go.

use crate::{
    Side,
    decide::{
        Feed, FeedError, Orders, Position, Price, Reader, Size, TAPE_MAX, Trade, Venue, VenueId,
        Window,
    },
};

/// A whole share in parts per million: a basis point is 100 ppm.
pub const PPM_WHOLE: i64 = 1_000_000;

/// A venue's trades since the previous step, oldest first, as the host
/// read them: empty where the session reports no tape. Watch it by the
/// venue's id, beside the venue itself in a `watches!` struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tape {
    pub venue: VenueId,
    pub trades: Window<Trade, TAPE_MAX>,
}

impl Tape {
    /// The takers' flow on this venue in the `window_slots` up to `slot`
    /// ([`taker_flow`]).
    pub fn flow(&self, slot: u64, window_slots: u64) -> Option<Flow> {
        taker_flow(self.trades.iter(), self.venue, slot, window_slots)
    }
}

impl Feed for Tape {
    type Source = VenueId;

    /// The step's tape, which the host already read: no call.
    fn read(venue: &VenueId, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
        let snapshot = reader.snapshot().ok_or(FeedError::Unavailable)?;
        let trades = snapshot
            .tape
            .iter()
            .filter(|trade| trade.venue == *venue)
            .copied();
        Ok(Tape {
            venue: *venue,
            trades: Window::of(trades),
        })
    }
}

/// How [`touch_targets`] quotes. The defaults are the book maker's, fitted
/// on mainnet's SOL perp (`bots/book-maker`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchConfig {
    /// How far the inventory skew steps the adding side back at the cap,
    /// in ticks: a tick per fifth of the cap.
    pub skew_ticks_at_cap: u64,
    /// Past this share of the cap, in ppm, the side that adds isn't quoted.
    pub inventory_limit_ppm: i64,
    /// The mid's move past which the side it runs into steps back, and by
    /// how many ticks: 3 bps is two ticks on SOL at $66.
    pub momentum_ppm: i64,
    pub momentum_ticks: u64,
    /// The oracle gap past which both sides step back, and by how much:
    /// the live p95 is 11 bps.
    pub basis_wide_ppm: i64,
    pub basis_wide_ticks: u64,
}

impl Default for TouchConfig {
    fn default() -> Self {
        Self {
            skew_ticks_at_cap: 5,
            inventory_limit_ppm: 750_000,
            momentum_ppm: 300,
            momentum_ticks: 2,
            basis_wide_ppm: 1_200,
            basis_wide_ticks: 1,
        }
    }
}

/// The book, the oracle and the position at a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub best_bid: Price,
    pub best_ask: Price,
    pub oracle: Price,
    /// What is held, and the cap it is measured against.
    pub held: Position,
    pub cap: Size,
    /// The mid's move over the strategy's momentum window, in ppm.
    pub momentum_ppm: i64,
}

impl View {
    /// The position over the cap, in ppm, within a whole either way.
    fn inventory_ppm(&self) -> i64 {
        if self.cap.is_zero() {
            return 0;
        }
        let ratio = self.held.get() as i128 * PPM_WHOLE as i128 / self.cap.get() as i128;
        ratio.clamp(-(PPM_WHOLE as i128), PPM_WHOLE as i128) as i64
    }
}

/// Where to quote: `None` for a side not quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Targets {
    pub bid: Option<Price>,
    pub ask: Option<Price>,
}

impl Targets {
    /// These targets without the side `pull` names.
    pub fn without(self, pull: Pull) -> Self {
        match pull {
            Pull::Neither => self,
            Pull::Bids => Self { bid: None, ..self },
            Pull::Asks => Self { ask: None, ..self },
        }
    }
}

/// The quotes for a view: at the touch, a tick inside where the spread has
/// room, stepped back for inventory, momentum and a wide oracle gap, and
/// never crossing the book or each other.
pub fn touch_targets(view: &View, config: &TouchConfig) -> Targets {
    let (best_bid, best_ask) = (view.best_bid.get() as i128, view.best_ask.get() as i128);
    assert!(best_ask > best_bid, "a book that isn't crossed");
    // A tick inside each side only if the two can't meet.
    let room = i128::from(best_ask - best_bid >= 3);
    let (mut bid, mut ask) = (best_bid + room, best_ask - room);
    let inventory_ppm = view.inventory_ppm();
    // A tick per share of the cap, rounded to the nearest.
    let skew = (inventory_ppm.unsigned_abs() as i128 * config.skew_ticks_at_cap as i128
        + PPM_WHOLE as i128 / 2)
        / PPM_WHOLE as i128;
    if inventory_ppm > 0 {
        bid -= skew;
    } else {
        ask += skew;
    }
    if view.momentum_ppm > config.momentum_ppm {
        ask += config.momentum_ticks as i128;
    } else if view.momentum_ppm < -config.momentum_ppm {
        bid -= config.momentum_ticks as i128;
    }
    if basis_is_wide(view, config) {
        bid -= config.basis_wide_ticks as i128;
        ask += config.basis_wide_ticks as i128;
    }
    // Post-only refuses a crossing quote anyway; keep it off the book's far
    // side so it isn't refused.
    bid = bid.min(best_ask - 1);
    ask = ask.max(best_bid + 1);
    let targets = Targets {
        bid: (inventory_ppm < config.inventory_limit_ppm).then(|| ticks_clamped(bid)),
        ask: (inventory_ppm > -config.inventory_limit_ppm).then(|| ticks_clamped(ask)),
    };
    if let (Some(bid), Some(ask)) = (targets.bid, targets.ask) {
        assert!(bid < ask, "the quotes don't cross: {bid:?} {ask:?}");
    }
    targets
}

/// Whether the book's mid is further from the oracle than the config
/// allows. The mid may be half a tick, so both are doubled.
fn basis_is_wide(view: &View, config: &TouchConfig) -> bool {
    if view.oracle.is_zero() {
        return false;
    }
    let mid_doubled = view.best_bid.get() as i128 + view.best_ask.get() as i128;
    let oracle_doubled = 2 * view.oracle.get() as i128;
    let basis_ppm = (mid_doubled - oracle_doubled) * PPM_WHOLE as i128 / oracle_doubled;
    basis_ppm.abs() > config.basis_wide_ppm as i128
}

/// A price pushed past the book's end, kept at its end: a step back of any
/// size never wraps a quote to the other side.
fn ticks_clamped(price: i128) -> Price {
    Price::new(price.clamp(1, Price::MAX.get() as i128) as u64).expect("clamped into range")
}

/// The takers' recent flow: the share of their volume that bought, in ppm
/// from `-PPM_WHOLE` (all sold) to `PPM_WHOLE` (all bought), and how much
/// volume that is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flow {
    pub share_ppm: i64,
    pub volume: Size,
}

/// The takers' flow on `venue` in the `window_slots` up to and including
/// `slot`, from the tape, leaving out the strategy's own taking. `None` if
/// nothing else traded there then.
pub fn taker_flow<'a>(
    tape: impl Iterator<Item = &'a Trade>,
    venue: VenueId,
    slot: u64,
    window_slots: u64,
) -> Option<Flow> {
    let from = slot.saturating_sub(window_slots.saturating_sub(1));
    let (mut signed, mut volume) = (0i128, 0i128);
    for trade in tape {
        let theirs = trade.own != Some(crate::decide::Role::Taker);
        if !(theirs && trade.venue == venue && (from..=slot).contains(&trade.slot)) {
            continue;
        }
        let size = trade.size.get() as i128;
        volume += size;
        signed += match trade.taker_side {
            Side::Bid => size,
            Side::Ask => -size,
        };
    }
    if volume == 0 {
        return None;
    }
    Some(Flow {
        share_ppm: (signed * PPM_WHOLE as i128 / volume) as i64,
        volume: Size::new(volume.min(Size::MAX.get() as i128) as u64).expect("clamped into range"),
    })
}

/// Which side to stop quoting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pull {
    Neither,
    /// Takers are selling: the bids are hit before the price falls.
    Bids,
    /// Takers are buying: the asks are lifted before the price rises.
    Asks,
}

/// When [`Guard`] pulls a side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardConfig {
    /// The flow's share past which it pulls, in ppm: 600,000 is four fifths
    /// of the volume one way.
    pub threshold_ppm: i64,
    /// Less volume than this says nothing.
    pub volume_min: Size,
    /// How long a pull holds after the flow last passed the threshold.
    pub hold_slots: u64,
}

/// Pulls the side one-sided takers hit, and holds it for
/// [`GuardConfig::hold_slots`] after the flow last called for it. A flow
/// the other way past the threshold turns the pull at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guard {
    config: GuardConfig,
    pulled: Option<(Pull, u64)>,
}

impl Guard {
    pub fn new(config: GuardConfig) -> Self {
        assert!(
            (0..=PPM_WHOLE).contains(&config.threshold_ppm),
            "a threshold is a share: {}",
            config.threshold_ppm
        );
        Self {
            config,
            pulled: None,
        }
    }

    /// The side to pull at `slot`, given the flow then.
    pub fn update(&mut self, slot: u64, flow: Option<Flow>) -> Pull {
        let threshold = self.config.threshold_ppm;
        let called = flow
            .filter(|flow| flow.volume >= self.config.volume_min)
            .and_then(|flow| match flow.share_ppm {
                share if share >= threshold => Some(Pull::Asks),
                share if share <= -threshold => Some(Pull::Bids),
                _ => None,
            });
        self.hold(slot, called)
    }

    /// The side to pull at `slot`, given what some signal called for then
    /// (`None`: nothing new), held [`GuardConfig::hold_slots`] after the
    /// last call. A call the other way turns the pull at once.
    pub fn hold(&mut self, slot: u64, called: Option<Pull>) -> Pull {
        if let Some(pull) = called.filter(|pull| *pull != Pull::Neither) {
            self.pulled = Some((pull, slot.saturating_add(self.config.hold_slots)));
        }
        match self.pulled {
            Some((pull, until)) if slot < until => pull,
            _ => {
                self.pulled = None;
                Pull::Neither
            }
        }
    }
}

/// A book's mid, doubled so that a mid between two ticks is still whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mid(u64);

impl Mid {
    /// The mid of a book with both sides, if it isn't crossed.
    pub fn of(bid: Price, ask: Price) -> Option<Mid> {
        (!bid.is_zero() && ask >= bid).then(|| Mid(bid.get() + ask.get()))
    }

    /// The move from `self` to `to`, in ppm.
    pub fn move_ppm(self, to: Mid) -> i64 {
        assert!(self.0 > 0, "a mid is a price");
        ((to.0 as i128 - self.0 as i128) * PPM_WHOLE as i128 / self.0 as i128) as i64
    }
}

/// The mid of a watched venue's book, if it has both sides.
pub fn venue_mid(venue: &Venue) -> Option<Mid> {
    Mid::of(venue.0.best_bid?, venue.0.best_ask?)
}

/// The most mids [`Lead`] keeps: a mid per step at least a slot apart, so a
/// window of up to this many slots less one fits.
pub const LEAD_MIDS_MAX: usize = 64;

/// A reference venue's mid, and its move over the last `window_slots`
/// slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lead {
    window_slots: u64,
    mids: [(u64, Mid); LEAD_MIDS_MAX],
    len: usize,
}

impl Lead {
    pub fn new(window_slots: u64) -> Self {
        assert!(window_slots > 0, "a window of at least a slot");
        assert!(
            (window_slots as usize) < LEAD_MIDS_MAX,
            "a window of fewer than LEAD_MIDS_MAX slots"
        );
        Self {
            window_slots,
            mids: [(0, Mid(0)); LEAD_MIDS_MAX],
            len: 0,
        }
    }

    /// Take the reference's mid at `slot`; its move since the newest mid
    /// at least `window_slots` before, in ppm. `None` until the history
    /// covers the window, and for a slot without a reference (the stream
    /// down or stale), which also forgets what came before: a gap isn't a
    /// move.
    pub fn push(&mut self, slot: u64, mid: Option<Mid>) -> Option<i64> {
        let Some(mid) = mid else {
            self.len = 0;
            return None;
        };
        if self.len > 0 && self.mids[self.len - 1].0 >= slot {
            self.len -= 1;
        }
        if self.len == LEAD_MIDS_MAX {
            // Slots only grow, so the oldest beyond the window goes first.
            self.drop_front();
        }
        self.mids[self.len] = (slot, mid);
        self.len += 1;
        // The window's start; none yet this early in the chain's slots.
        let from = slot.checked_sub(self.window_slots)?;
        // Keep the newest mid at or before the window's start, and after.
        while self.len > 1 && self.mids[1].0 <= from {
            self.drop_front();
        }
        let (first_slot, first) = self.mids[0];
        (first_slot <= from).then(|| first.move_ppm(mid))
    }

    fn drop_front(&mut self) {
        self.mids.copy_within(1..self.len, 0);
        self.len -= 1;
    }
}

/// The side a reference's move runs into: a rise past `threshold_ppm`
/// lifts the asks before the book follows, a fall hits the bids.
pub fn lead_call(move_ppm: Option<i64>, threshold_ppm: i64) -> Option<Pull> {
    assert!(threshold_ppm > 0, "a threshold is a move");
    match move_ppm? {
        moved if moved >= threshold_ppm => Some(Pull::Asks),
        moved if moved <= -threshold_ppm => Some(Pull::Bids),
        _ => None,
    }
}

/// The most steps [`Momentum`] looks back.
pub const MOMENTUM_STEPS_MAX: usize = 16;

/// The mid's move over the last few steps, in ppm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Momentum {
    steps: usize,
    mids: [Mid; MOMENTUM_STEPS_MAX + 1],
    len: usize,
}

impl Momentum {
    /// The move over `steps` steps.
    pub fn new(steps: usize) -> Self {
        assert!(
            (1..=MOMENTUM_STEPS_MAX).contains(&steps),
            "a window of 1 to MOMENTUM_STEPS_MAX steps"
        );
        Self {
            steps,
            mids: [Mid(0); MOMENTUM_STEPS_MAX + 1],
            len: 0,
        }
    }

    /// Take this step's mid; the move from `steps` steps ago, in ppm.
    pub fn push(&mut self, mid: Mid) -> i64 {
        if self.len == self.steps + 1 {
            self.mids.copy_within(1..self.len, 0);
            self.len -= 1;
        }
        self.mids[self.len] = mid;
        self.len += 1;
        assert!(self.len <= self.steps + 1);
        self.mids[0].move_ppm(mid)
    }
}

/// When quotes are worth replacing: a price or a size changed (a fill
/// changes what a side may quote), or they are older than `every_slots` (a
/// quote the book refused as crossing comes back).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requote {
    every_slots: u64,
    last: Option<(u64, Quotes)>,
}

impl Requote {
    pub fn new(every_slots: u64) -> Self {
        Self {
            every_slots,
            last: None,
        }
    }

    /// Whether to replace what rests at `slot` with `quotes`; if so, they
    /// are taken as placed.
    pub fn due(&mut self, slot: u64, quotes: Quotes) -> bool {
        let due = self.last.is_none_or(|(at, placed)| {
            placed != quotes || slot >= at.saturating_add(self.every_slots)
        });
        if due {
            self.last = Some((slot, quotes));
        }
        due
    }
}

/// How [`quotes`] sizes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizing {
    /// Each quote's size.
    pub size: Size,
    /// The position cap.
    pub cap: Size,
    /// A quote under this isn't sent.
    pub size_min: Size,
}

/// What to rest: each side's price and size, `None` for a side not quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quotes {
    pub bid: Option<(Price, Size)>,
    pub ask: Option<(Price, Size)>,
}

/// `targets` sized against the cap. A strategy sees its position a step
/// late (the fills since its last step are applied after it decides), so
/// the quote resting on a side may have filled unseen: each side's size
/// leaves room for that one, and no unseen fill and new fill together can
/// take the position past the cap.
pub fn quotes(targets: Targets, held: Position, sizing: Sizing) -> Quotes {
    let (cap, held, in_flight) = (
        sizing.cap.get() as i128,
        held.get() as i128,
        sizing.size.get() as i128,
    );
    let room =
        |room: i128| Size::new(room.clamp(0, Size::MAX.get() as i128) as u64).expect("clamped");
    let side = |price: Option<Price>, room: Size| {
        let size = sizing.size.min(room);
        price
            .filter(|_| size >= sizing.size_min && !size.is_zero())
            .map(|price| (price, size))
    };
    let quotes = Quotes {
        bid: side(targets.bid, room(cap - held - in_flight)),
        ask: side(targets.ask, room(cap + held - in_flight)),
    };
    assert!(
        quotes
            .bid
            .is_none_or(|(_, size)| held + size.get() as i128 + in_flight <= cap)
    );
    assert!(
        quotes
            .ask
            .is_none_or(|(_, size)| held - size.get() as i128 - in_flight >= -cap)
    );
    quotes
}

/// Cancel what rests on the own market and rest `quotes`, post-only. A side
/// the sheet refuses (no room under the cap) is a quote on the other alone.
pub fn place(orders: &mut Orders, quotes: Quotes) {
    orders.cancel_all();
    if let Some((bid, size)) = quotes.bid {
        orders.on(VenueId::OWN).post_only().bid(bid, size);
    }
    if let Some((ask, size)) = quotes.ask {
        orders.on(VenueId::OWN).post_only().ask(ask, size);
    }
}

#[cfg(test)]
mod tests;
