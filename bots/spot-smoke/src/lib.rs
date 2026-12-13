//! The spot session smoke bot as a strategy component: on its first step
//! it sells 1 SOL at any price on the venue its orders go to. Built with
//! feature `buy`, it also buys 0.1 SOL there, which a sell-only mandate
//! forbids; with `accumulate`, it buys 1 SOL instead of selling. With
//! `rest`, it rests a 0.1 SOL post-only bid at the best bid on each of its
//! first six steps, logging what became of each, then cancels them. Every
//! step it logs the market and the top of each venue's book, as the host
//! read them.

use mtx_kit::prelude::*;

/// What it trades, in base units: a whole SOL, and a tenth of one.
const ONE_UNIT: f64 = 1.0;
const TENTH_UNIT: f64 = 0.1;
/// The steps the `rest` probe bids on, before it cancels.
const REST_STEPS: u64 = 6;
/// Without a best bid, the `rest` probe bids this far under the mark.
const REST_BELOW_MARK: Bps = Bps::of(500);
/// "At any price": a sell's limit, in quote units, and a buy's, as a
/// multiple of the mark.
const ANY_SELL_PRICE: f64 = 0.01;
const ANY_BUY_SHARE_ABOVE_MARK: Bps = Bps::of(10_000);

#[derive(Default)]
pub struct SpotSmoke;

/// Its sizes and limit in the session's units, and whether it has sent its
/// one trade.
#[derive(Clone, Copy)]
pub struct Smoke {
    one: Lots,
    tenth: Lots,
    any_sell: Ticks,
    sent: bool,
}

impl Invariant for Smoke {
    fn holds(&self) -> bool {
        self.tenth <= self.one
    }
}

impl Strategy for SpotSmoke {
    type State = Smoke;
    type Feeds = ();

    fn init(&self, session: &Session) -> (Smoke, ()) {
        let names: Vec<&str> = session
            .venues
            .iter()
            .map(|venue| venue.name.as_str())
            .collect();
        log(&format!("start: {} steps, venues {names:?}", session.steps));
        let scale = session.scale;
        let smoke = Smoke {
            one: lots_of(&scale, ONE_UNIT),
            tenth: lots_of(&scale, TENTH_UNIT),
            any_sell: ticks_of(&scale, ANY_SELL_PRICE),
            sent: false,
        };
        (smoke, ())
    }

    fn decide(&self, smoke: &Smoke, market: &Market, _: &(), sheet: &mut Sheet) -> Smoke {
        log_step(market);
        if cfg!(feature = "rest") {
            rest(smoke, market, sheet);
            return *smoke;
        }
        if smoke.sent {
            return *smoke;
        }
        let any_buy = market.prices.mark.up_by_floor(ANY_BUY_SHARE_ABOVE_MARK);
        // The grader refuses what the mandate forbids: that is what this probes.
        if cfg!(feature = "accumulate") {
            let _ = sheet.buy(smoke.one, any_buy);
        } else {
            let _ = sheet.sell(smoke.one, smoke.any_sell);
            if cfg!(feature = "buy") {
                let _ = sheet.buy(smoke.tenth, any_buy);
            }
        }
        Smoke {
            sent: true,
            ..*smoke
        }
    }
}

/// The `rest` probe: a post-only bid at the best bid on each of the first
/// steps, then a cancel.
fn rest(smoke: &Smoke, market: &Market, sheet: &mut Sheet) {
    for sent in market.sends.iter() {
        log(&format!(
            "sent {:?} {:?}: {:?}",
            sent.source, sent.client_id, sent.state
        ));
    }
    let step = market.clock.step;
    if step < REST_STEPS {
        let mark = market.prices.mark;
        let price = market
            .prices
            .best_bid
            .unwrap_or(mark.down_by_ceil(REST_BELOW_MARK));
        let _ = sheet.on(VenueId::OWN).post_only().bid(price, smoke.tenth);
    } else if step == REST_STEPS {
        let _ = sheet.cancel_all();
    }
}

fn log_step(market: &Market) {
    let books: Vec<String> = market
        .venues
        .iter()
        .map(|venue| format!("{:?} {:?}/{:?}", venue.id, venue.best_bid, venue.best_ask))
        .collect();
    log(&format!(
        "step {}: price {:?} bid {:?} ask {:?} position {:?} pnl {:?} books [{}]",
        market.clock.step,
        market.prices.mark,
        market.prices.best_bid,
        market.prices.best_ask,
        market.account.position,
        market.account.pnl,
        books.join(", ")
    ));
}

/// Lots for a size in base units. The kit's scale converts lots to base
/// units only, so this inverts one lot.
fn lots_of(scale: &Scale, units: f64) -> Lots {
    let one_lot = scale.base(Lots::new(1).expect("one lot is in range"));
    assert!(one_lot > 0.0, "a lot is a positive amount");
    Lots::new((units / one_lot).round() as u64).expect("a smoke size is in range")
}

/// Ticks for a price, the same way.
fn ticks_of(scale: &Scale, price: f64) -> Ticks {
    let one_tick = scale.price(Ticks::new(1).expect("one tick is in range"));
    assert!(one_tick > 0.0, "a tick is a positive price");
    Ticks::new((price / one_tick).round().max(1.0) as u64).expect("a smoke price is in range")
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(SpotSmoke);
