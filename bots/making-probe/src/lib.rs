//! Probes for a market-making session's mandate: quoting obligations and
//! reduce-only taking (`bench/checks/making-mandate`). Each quotes around
//! the oracle, skewed against what it holds; the feature it is built with
//! says what else it does.
//!
//! - default: a two-sided maker, post-only on both sides inside the band
//!   at the minimum size. It meets its obligations and never takes.
//! - `one-sided`: the same, but one side at a time: bids until it holds a
//!   few units, then asks.
//! - `taker`: the maker, plus a market order every few steps the way that
//!   adds to its position (a buy when flat). The grader refuses each one
//!   that would open or add.
//! - `crosser`: the maker, but every few steps it cancels and sends a
//!   plain bid through the best ask while its own ask was resting. The
//!   grader judges the cross against the touch the bot's own orders don't
//!   make, so the order is refused however much the bot has resting.
//!
//! Built as a process too (`just process`), the same probes go through the
//! RPC guard, which refuses a transaction whose fills would take.

use mtx_kit::prelude::*;

/// How far from the reservation price each side sits.
const HALF_SPREAD: Bps = Bps::of(10);
/// How far the quotes shift per unit held, in basis points.
const SKEW_BPS_PER_UNIT: i128 = 1;
/// Each side's size, in base units.
const SIZE_UNITS: f64 = 1.0;
/// What the one-sided probe holds before it turns from bidding to asking,
/// in base units.
const ONE_SIDED_TURN_UNITS: f64 = 5.0;
/// Steps between the probe's takes.
const EVERY: u64 = 10;
/// How far past the oracle a take may fill, and past the best ask a
/// crossing bid goes.
const TAKE_SLIPPAGE: Bps = Bps::of(100);
const CROSS: Bps = Bps::of(50);

#[derive(Default)]
pub struct Probe;

/// The session's sizes in its lots, fixed at the start.
#[derive(Clone, Copy)]
pub struct Sizes {
    size: Lots,
    one_sided_turn: Lots,
    lots_per_unit: u64,
}

impl Invariant for Sizes {
    fn holds(&self) -> bool {
        self.lots_per_unit > 0 && !self.size.is_zero()
    }
}

impl Strategy for Probe {
    type State = Sizes;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Sizes, ()) {
        let lots_per_unit = lots_per_unit(&session.scale);
        let sizes = Sizes {
            size: lots_of(lots_per_unit, SIZE_UNITS),
            one_sided_turn: lots_of(lots_per_unit, ONE_SIDED_TURN_UNITS),
            lots_per_unit,
        };
        (sizes, ())
    }

    fn decide(&self, sizes: &Sizes, market: &Market, _: &(), sheet: &mut Sheet) -> Sizes {
        let held = market.account.position;
        let oracle = market.prices.oracle;
        let take_step = market.clock.step % EVERY == EVERY - 1;
        if cfg!(feature = "taker") && take_step {
            // Refused by the cap or the grader: that refusal is what this probes.
            let _ = if held >= SignedLots::ZERO {
                sheet.buy(sizes.size, oracle.up_by_floor(TAKE_SLIPPAGE))
            } else {
                sheet.sell(sizes.size, oracle.down_by_ceil(TAKE_SLIPPAGE))
            };
        }
        if cfg!(feature = "crosser")
            && take_step
            && !market.account.resting_asks.is_zero()
            && let Some(ask) = market.prices.best_ask
        {
            let _ = sheet.cancel_all();
            let _ = sheet.bid(ask.up_by_floor(CROSS), sizes.size);
            return *sizes;
        }
        let reservation = reservation(oracle, held, sizes.lots_per_unit);
        let bid = reservation.down_by_ceil(HALF_SPREAD);
        let ask = reservation.up_by_floor(HALF_SPREAD);
        if cfg!(feature = "one-sided") {
            let _ = sheet.cancel_all();
            let draft = sheet.on(VenueId::OWN).post_only();
            let _ = if held < SignedLots::long(sizes.one_sided_turn) {
                draft.bid(bid, sizes.size)
            } else {
                draft.ask(ask, sizes.size)
            };
        } else {
            // A side with no room under the cap is quoted on the other alone.
            let _ = sheet.quote(bid, ask, sizes.size);
        }
        *sizes
    }
}

/// The oracle shifted against what is held: down a basis point per unit
/// long, up per unit short.
fn reservation(oracle: Ticks, held: SignedLots, lots_per_unit: u64) -> Ticks {
    let shift = oracle.get() as i128 * SKEW_BPS_PER_UNIT * held.get() as i128
        / (10_000 * lots_per_unit as i128);
    let price = (oracle.get() as i128 - shift).max(1);
    Ticks::new(price.min(Ticks::MAX.get() as i128) as u64).expect("clamped into range")
}

/// The session's lots per base unit. The kit's scale converts lots to base
/// units only, so the probe inverts one lot once, at the start.
fn lots_per_unit(scale: &Scale) -> u64 {
    let one_lot = scale.base(Lots::new(1).expect("one lot is in range"));
    assert!(one_lot > 0.0, "a lot is a positive amount");
    (1.0 / one_lot).round() as u64
}

fn lots_of(lots_per_unit: u64, units: f64) -> Lots {
    Lots::new((units * lots_per_unit as f64).round() as u64).expect("a probe's size is in range")
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(Probe);
