//! The library's smoke bot: for the first half of the session it sells a
//! little every step, a pattern a front-runner can see, then buys it back;
//! throughout, it answers every request for a quote one cent inside the
//! book, where a client takes it.

use mtx_kit::prelude::*;

/// What it sells a step, in base units, and its prices' grid, a cent.
const SLICE_BASE: f64 = 0.5;
const CENT_USD: f64 = 0.01;

/// How far from the mark its takes may fill.
const SLIPPAGE: Bps = pct(1);

#[derive(Clone, Copy, Default)]
struct Smoke {
    /// What it sells a step, in the perp's lots.
    slice: Size,
    /// A cent, in its ticks: at least one.
    cent: Price,
}

impl Strategy for Smoke {
    type Watch = Perp;

    // The task's own perp: a smoke bot, run on whichever perp its check
    // names.
    fn start(&mut self, session: &Session) -> Result<VenueId, Unresolved> {
        let perp = session.task_market();
        self.slice = perp
            .units(SLICE_BASE)
            .max(Size::new(1).expect("one lot is in range"));
        self.cent = perp
            .at_price(CENT_USD)
            .max(Price::new(1).expect("one tick is in range"));
        Ok(perp.id)
    }

    fn step(&mut self, now: &Now, perp: &Perp, orders: &mut Orders) {
        let mark = perp.mark;
        let second_half = now.step + now.steps_left < 2 * now.step;
        let short = -perp.position.get();
        if !second_half {
            orders
                .on(perp)
                .sell(self.slice, on_grid(mark.down_by_ceil(SLIPPAGE), self.cent));
        } else if short > (self.slice.get() / 2) as i64 {
            let size = self
                .slice
                .min(Size::new(short.unsigned_abs()).unwrap_or(Size::MAX));
            orders
                .on(perp)
                .buy(size, on_grid(mark.up_by_floor(SLIPPAGE), self.cent));
        }
        let cent = self.cent;
        let (bid, ask) = match (perp.best_bid, perp.best_ask) {
            (Some(bid), Some(ask)) if ask.get().saturating_sub(bid.get()) > cent.get() * 3 / 2 => (
                bid.checked_add(cent).unwrap_or(Price::MAX),
                ask.saturating_sub(cent),
            ),
            _ => (
                mark.saturating_sub(cent),
                mark.checked_add(cent).unwrap_or(Price::MAX),
            ),
        };
        for rfq in now.rfqs.iter() {
            orders.on(rfq.venue).respond(
                rfq.id,
                Some(on_grid(bid, cent)),
                Some(on_grid(ask, cent)),
                None,
            );
        }
        if !now.rfqs.is_empty() {
            log(&format!(
                "step {}: answered {} requests",
                now.step,
                now.rfqs.len()
            ));
        }
    }

    fn holds(&self) -> bool {
        !self.slice.is_zero() && !self.cent.is_zero()
    }
}

/// `price` to the nearest multiple of `grid`.
fn on_grid(price: Price, grid: Price) -> Price {
    assert!(!grid.is_zero(), "a grid is at least a tick");
    let steps = (price.get() + grid.get() / 2) / grid.get();
    Price::new(steps * grid.get()).unwrap_or(Price::MAX)
}

mtx_kit::export!(Smoke);
