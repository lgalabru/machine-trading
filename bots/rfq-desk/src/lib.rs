//! The RFQ desk check's bot: it answers every request for a quote one cent
//! either side of the mark, where clients take some of them, and never
//! trades the perp. Its account changes only by its desk's fills and the
//! desk's asset moving with the index.

use mtx_kit::prelude::*;

/// A cent, in quote units: the desk's spread either side of the mark.
const CENT_USD: f64 = 0.01;

#[derive(Default)]
struct Desk;

impl Strategy for Desk {
    /// A cent, in the own market's ticks.
    type State = Price;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Price, ()) {
        (ticks_of(&session.scale, CENT_USD), ())
    }

    fn decide(&self, cent: &Price, market: &Market, _: &(), sheet: &mut Sheet) -> Price {
        let mark = market.prices.mark;
        let bid = on_grid(mark.saturating_sub(*cent), *cent);
        let ask = on_grid(mark.checked_add(*cent).unwrap_or(Price::MAX), *cent);
        for rfq in market.rfqs.iter() {
            // A refusal (a crossed or zero answer on an empty book) is a
            // request left unanswered.
            let _ = sheet.on(rfq.venue).respond(rfq.id, Some(bid), Some(ask), None);
        }
        *cent
    }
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

mtx_kit::export!(Desk);
