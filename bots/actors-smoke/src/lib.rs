//! The library's smoke bot: for the first half of the session it sells a
//! little every step, a pattern a front-runner can see, then buys it back;
//! throughout, it answers every request for a quote one cent inside the
//! book, where a client takes it.

use mtx_kit::prelude::*;

/// What it sells a step, in base units, and its prices' grid, a cent.
const SLICE_BASE: f64 = 0.5;
const CENT_USD: f64 = 0.01;

/// How far from the mark its takes may fill.
const SLIPPAGE: Bps = Bps::of(100);

#[derive(Default)]
struct Smoke;

/// The session's units it trades in, read once.
#[derive(Debug, Clone, Copy)]
struct Units {
    slice: Size,
    cent: Price,
}

impl Invariant for Units {
    fn holds(&self) -> bool {
        !self.slice.is_zero() && !self.cent.is_zero()
    }
}

impl Strategy for Smoke {
    type State = Units;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Units, ()) {
        let units = Units {
            slice: lots_of(&session.scale, SLICE_BASE),
            cent: ticks_of(&session.scale, CENT_USD),
        };
        (units, ())
    }

    fn decide(&self, units: &Units, market: &Market, _: &(), sheet: &mut Sheet) -> Units {
        let mark = market.prices.mark;
        let clock = market.clock;
        let second_half = clock.step + clock.steps_left < 2 * clock.step;
        let short = -market.account.position.get();
        // A refusal (no room under the cap) is a step without that trade.
        if !second_half {
            let _ = sheet.sell(units.slice, on_grid(mark.down_by_ceil(SLIPPAGE), units.cent));
        } else if short > (units.slice.get() / 2) as i64 {
            let size = units.slice.min(Size::new(short.unsigned_abs()).unwrap_or(Size::MAX));
            let _ = sheet.buy(size, on_grid(mark.up_by_floor(SLIPPAGE), units.cent));
        }
        let cent = units.cent;
        let (bid, ask) = match (market.prices.best_bid, market.prices.best_ask) {
            (Some(bid), Some(ask)) if ask.get() - bid.get().min(ask.get()) > cent.get() * 3 / 2 => {
                (bid.checked_add(cent).unwrap_or(Price::MAX), ask.saturating_sub(cent))
            }
            _ => (mark.saturating_sub(cent), mark.checked_add(cent).unwrap_or(Price::MAX)),
        };
        for rfq in market.rfqs.iter() {
            let _ = sheet.on(rfq.venue).respond(rfq.id, Some(on_grid(bid, cent)), Some(on_grid(ask, cent)), None);
        }
        if !market.rfqs.is_empty() {
            log(&format!("step {}: answered {} requests", clock.step, market.rfqs.len()));
        }
        *units
    }
}

/// `base` base units, in a venue's lots: at least one.
fn lots_of(scale: &Scale, base: f64) -> Size {
    let one = Size::new(1).expect("one lot is in range");
    let lots = (base / scale.base(one)).round();
    Size::new(lots.max(1.0) as u64).unwrap_or(Size::MAX)
}

/// `quote` quote units, in a venue's ticks: at least one.
fn ticks_of(scale: &Scale, quote: f64) -> Price {
    let one = Price::new(1).expect("one tick is in range");
    let ticks = (quote / scale.price(one)).round();
    // A tick coarser than the amount is the finest the venue prices.
    Price::new(ticks.max(1.0) as u64).unwrap_or(Price::MAX)
}

/// `price` to the nearest multiple of `grid`.
fn on_grid(price: Price, grid: Price) -> Price {
    assert!(!grid.is_zero(), "a grid is at least a tick");
    let steps = (price.get() + grid.get() / 2) / grid.get();
    Price::new(steps * grid.get()).unwrap_or(Price::MAX)
}

mtx_kit::export!(Smoke);
