//! The spot session smoke bot as a strategy component: on its first step
//! it sells 1 SOL at any price on the venue its orders go to. Built with
//! feature `buy`, it also buys 0.1 SOL there, which a sell-only mandate
//! forbids; with `accumulate`, it buys 1 SOL instead of selling. With
//! `rest`, it rests a 0.1 SOL post-only bid at the best bid on each of its
//! first six steps, logging what became of each, then cancels them. Every
//! step it reads the book of each spot market the session names through the
//! kit's spot watch (`SpotBook`, which decodes Phoenix v1 and OpenBook v2 in
//! the component), and logs the market and the books.

use mtx_kit::{decide::watch::phoenix::SpotBook, prelude::*};

/// What it trades, in base units: a whole SOL, and a tenth of one.
const ONE_UNIT: f64 = 1.0;
const TENTH_UNIT: f64 = 0.1;
/// The steps the `rest` probe bids on, before it cancels.
const REST_STEPS: u64 = 6;
/// Without a best bid, the `rest` probe bids this far under the mark.
const REST_BELOW_MARK: Bps = Bps::of(500);
/// "At any price": a sell's limit, in quote units, and a buy's, as a
/// share above the mark.
const ANY_SELL_PRICE: f64 = 0.01;
const ANY_BUY_SHARE_ABOVE_MARK: Bps = Bps::of(10_000);

/// The most spot markets it reads: a spot session names one per venue, and
/// there are two (Phoenix v1, OpenBook v2).
const BOOKS_MAX: usize = 2;

mtx_kit::feeds! {
    /// The book of each spot market the session names. A session with
    /// fewer reads the first again, which the reader serves from its cache.
    pub struct Books, sources BooksSources {
        first: SpotBook,
        second: SpotBook,
    }
}

#[derive(Default)]
pub struct SpotSmoke;

/// Its sizes and limit in the session's units, the spot markets it reads,
/// and whether it has sent its one trade.
#[derive(Clone, Copy)]
pub struct Smoke {
    one: Size,
    tenth: Size,
    any_sell: Price,
    books: [Option<VenueId>; BOOKS_MAX],
    sent: bool,
}

impl Invariant for Smoke {
    fn holds(&self) -> bool {
        self.tenth <= self.one
    }
}

impl Strategy for SpotSmoke {
    type State = Smoke;
    type Feeds = Books;

    fn init(&self, session: &Session) -> (Smoke, BooksSources) {
        let books = spot_venues(session);
        let names: Vec<&str> = session
            .venues
            .iter()
            .map(|venue| venue.name.as_str())
            .collect();
        log(&format!(
            "start: {} steps, venues {names:?}, books {books:?}",
            session.steps
        ));
        let first = books[0].unwrap_or(VenueId::OWN);
        let sources = BooksSources {
            first,
            second: books[1].unwrap_or(first),
        };
        let scale = session.scale;
        let size = |units| {
            scale
                .lots(units, Rounding::Nearest)
                .expect("a smoke size is in range")
        };
        let smoke = Smoke {
            one: size(ONE_UNIT),
            tenth: size(TENTH_UNIT),
            any_sell: scale
                .ticks(ANY_SELL_PRICE)
                .expect("a smoke price is in range"),
            books,
            sent: false,
        };
        (smoke, sources)
    }

    fn decide(&self, smoke: &Smoke, market: &Market, books: &Books, sheet: &mut Sheet) -> Smoke {
        log_step(smoke, market, books);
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

/// The session's spot markets, the first BOOKS_MAX of them.
fn spot_venues(session: &Session) -> [Option<VenueId>; BOOKS_MAX] {
    let mut books = [None; BOOKS_MAX];
    let spot = session
        .venues
        .iter()
        .filter(|venue| venue.kind == VenueKind::Book);
    for (slot, venue) in books.iter_mut().zip(spot) {
        *slot = Some(venue.id);
    }
    books
}

/// The `rest` probe: a post-only bid at the best bid on each of the first
/// steps, then a cancel.
fn rest(smoke: &Smoke, market: &Market, sheet: &mut Sheet) {
    for sent in market.sends.iter() {
        let reason = sent
            .reason
            .as_ref()
            .map(|reason| String::from_utf8_lossy(reason.as_slice()).into_owned());
        log(&format!(
            "sent {:?} {:?}: {:?} {reason:?}",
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

fn log_step(smoke: &Smoke, market: &Market, books: &Books) {
    let tops: Vec<String> = smoke
        .books
        .iter()
        .zip([&books.first, &books.second])
        .filter_map(|(venue, book)| Some(((*venue)?, book)))
        .map(|(venue, book)| match &book.value {
            Ok(book) => format!(
                "{venue:?} {:?} {:?}/{:?}",
                book.program,
                book.best_bid().map(|level| level.price),
                book.best_ask().map(|level| level.price)
            ),
            Err(why) => format!("{venue:?} unread: {why}"),
        })
        .collect();
    log(&format!(
        "step {}: price {:?} bid {:?} ask {:?} position {:?} pnl {:?} books [{}]",
        market.clock.step,
        market.prices.mark,
        market.prices.best_bid,
        market.prices.best_ask,
        market.account.position,
        market.account.pnl,
        tops.join(", ")
    ));
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(SpotSmoke);
