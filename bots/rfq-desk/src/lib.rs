//! The RFQ desk check's bot: it answers every request for a quote one cent
//! either side of the mark, where clients take some of them, and never
//! trades the perp. Its account changes only by its desk's fills and the
//! desk's asset moving with the index.

use mtx_kit::prelude::*;

/// A cent, in quote units: the desk's spread either side of the mark.
const CENT_USD: f64 = 0.01;

#[derive(Clone, Copy, Default)]
struct Desk {
    /// A cent, in the perp's ticks: at least one.
    cent: Price,
}

impl Strategy for Desk {
    type Watch = Perp;

    // The task's own perp: a check's bot, run on whichever perp its check
    // names.
    fn start(&mut self, session: &Session) -> Result<VenueId, Unresolved> {
        let perp = session.task_market();
        self.cent = at_least_a_tick(perp.at_price(CENT_USD));
        Ok(perp.id)
    }

    fn step(&mut self, now: &Now, perp: &Perp, orders: &mut Orders) {
        let bid = on_grid(perp.mark.saturating_sub(self.cent), self.cent);
        let ask = on_grid(
            perp.mark.checked_add(self.cent).unwrap_or(Price::MAX),
            self.cent,
        );
        for rfq in now.rfqs.iter() {
            orders
                .on(rfq.venue)
                .respond(rfq.id, Some(bid), Some(ask), None);
        }
    }

    fn holds(&self) -> bool {
        !self.cent.is_zero()
    }
}

/// `price`, or a tick if it rounded to none: a tick coarser than a cent is
/// the finest the venue prices.
fn at_least_a_tick(price: Price) -> Price {
    price.max(Price::new(1).expect("one tick is in range"))
}

/// `price` to the nearest multiple of `grid`.
fn on_grid(price: Price, grid: Price) -> Price {
    assert!(!grid.is_zero(), "a grid is at least a tick");
    let steps = (price.get() + grid.get() / 2) / grid.get();
    Price::new(steps * grid.get()).unwrap_or(Price::MAX)
}

mtx_kit::export!(Desk);
