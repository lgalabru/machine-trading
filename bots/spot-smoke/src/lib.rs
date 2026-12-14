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
const REST_BELOW_MARK: Bps = pct(5);
/// "At any price": a sell's limit, in quote units, and a buy's, as a
/// share above the mark.
const ANY_SELL_PRICE: f64 = 0.01;
const ANY_BUY_SHARE_ABOVE_MARK: Bps = pct(100);

/// The most spot markets it reads: a spot session names one per venue, and
/// there are two (Phoenix v1, OpenBook v2).
const BOOKS_MAX: usize = 2;

mtx_kit::watches! {
    /// The task's own spot market, where it trades, its mark, and the book
    /// of each spot market the session names. A session with fewer books
    /// reads the first again, which the reader serves from its cache.
    pub struct Watched, sources WatchedSources {
        market: Venue,
        mark: Reference,
        first: SpotBook,
        second: SpotBook,
    }
}

/// The smoke: its sizes and limit in the session's units, the spot markets
/// it reads, and whether it has sent its one trade.
#[derive(Clone, Copy, Default)]
pub struct SpotSmoke {
    one: Size,
    tenth: Size,
    any_sell: Price,
    /// The task's own spot market, where it trades.
    own: Option<BookId>,
    books: [Option<BookId>; BOOKS_MAX],
    sent: bool,
}

impl Strategy for SpotSmoke {
    type Watch = Watched;

    // The task's own market, a spot book: a smoke bot, run on whichever
    // spot session its check names.
    fn start(&mut self, session: &Session) -> Result<WatchedSources, Unresolved> {
        let own = session.book(&session.task_market().name)?;
        self.own = Some(own.id);
        self.books = spot_books(session)?;
        let names: Vec<&str> = session
            .venues
            .iter()
            .map(|venue| venue.name.as_str())
            .collect();
        log(&format!(
            "start: {} steps, venues {names:?}, books {:?}",
            session.steps, self.books
        ));
        self.one = own.units(ONE_UNIT);
        self.tenth = own.units(TENTH_UNIT);
        self.any_sell = own.at_price(ANY_SELL_PRICE);
        let first = self.books[0].unwrap_or(own.id);
        Ok(WatchedSources {
            market: own.id.venue(),
            mark: (),
            first,
            second: self.books[1].unwrap_or(first),
        })
    }

    fn step(&mut self, now: &Now, watched: &Watched, intents: &mut Intents) {
        let (Some(book), Ok(Venue(market)), Ok(mark)) =
            (self.own, &watched.market.value, &watched.mark.value)
        else {
            return;
        };
        let mark = mark.price;
        self.log_step(now, market, mark, watched);
        if cfg!(feature = "rest") {
            self.rest(now, book, market, mark, intents);
            return;
        }
        if self.sent {
            return;
        }
        self.sent = true;
        let any_buy = mark.up_by_floor(ANY_BUY_SHARE_ABOVE_MARK);
        // The grader refuses what the mandate forbids: that is what this probes.
        if cfg!(feature = "accumulate") {
            intents.on(book).buy(self.one, any_buy);
        } else {
            intents.on(book).sell(self.one, self.any_sell);
            if cfg!(feature = "buy") {
                intents.on(book).buy(self.tenth, any_buy);
            }
        }
    }

    fn holds(&self) -> bool {
        self.tenth <= self.one
    }
}

impl SpotSmoke {
    /// The `rest` probe: a post-only bid at the best bid on each of the
    /// first steps, then a cancel.
    fn rest(
        &self,
        now: &Now,
        book: BookId,
        market: &VenueView,
        mark: Price,
        intents: &mut Intents,
    ) {
        for sent in now.sends.iter() {
            let reason = sent
                .reason
                .as_ref()
                .map(|reason| String::from_utf8_lossy(reason.as_slice()).into_owned());
            log(&format!(
                "sent {:?} {:?}: {:?} {reason:?}",
                sent.source, sent.client_id, sent.state
            ));
        }
        if now.step < REST_STEPS {
            let price = market
                .best_bid
                .unwrap_or(mark.down_by_ceil(REST_BELOW_MARK));
            intents.on(book).post_only().bid(price, self.tenth);
        } else if now.step == REST_STEPS {
            intents.on(book).cancel_all();
        }
    }

    fn log_step(&self, now: &Now, market: &VenueView, mark: Price, watched: &Watched) {
        let tops: Vec<String> = self
            .books
            .iter()
            .zip([&watched.first, &watched.second])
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
            "step {}: price {} bid {:?} ask {:?} position {:?} pnl {:?} books [{}]",
            now.step,
            market.scale.show_price(mark),
            market.best_bid,
            market.best_ask,
            market.position,
            now.pnl,
            tops.join(", ")
        ));
    }
}

/// The session's spot markets, the first BOOKS_MAX of them.
fn spot_books(session: &Session) -> Result<[Option<BookId>; BOOKS_MAX], Unresolved> {
    let mut books = [None; BOOKS_MAX];
    let spot = session
        .venues
        .iter()
        .filter(|venue| venue.kind == VenueKind::Book);
    for (slot, venue) in books.iter_mut().zip(spot) {
        *slot = Some(session.book(&venue.name)?.id);
    }
    Ok(books)
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(SpotSmoke);
