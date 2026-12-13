//! The spot session smoke bot as a strategy component: on its first step
//! it sells 1 SOL at any price on the venue its orders go to. Built with
//! feature `buy`, it also buys 0.1 SOL there, which a sell-only mandate
//! forbids; with `accumulate`, it buys 1 SOL instead of selling. With
//! `rest`, it rests a 0.1 SOL post-only bid at the best bid on each of its
//! first six steps, logging what became of each, then cancels them. Every
//! step it reads each market the session names through its feeds, decodes
//! its book with the kit's venue decoders, and logs the market and the
//! books.

use mtx_kit::{
    Pubkey,
    core::PriceLevel,
    prelude::*,
    protocols::{
        openbook::v2::{MarketAccount, OpenBookV2Market, book_side_orders},
        phoenix::v1::{MarketState, PhoenixV1Market},
    },
    serde_json,
};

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

/// The most markets a spot session names: one per spot venue, and there
/// are two (Phoenix v1, OpenBook v2), with room.
const MARKETS_MAX: usize = 4;
/// An OpenBook market's two book sides each.
const SIDES_MAX: usize = 2 * MARKETS_MAX;

/// A book account in full: a Phoenix v1 market holds its book, hundreds
/// of kilobytes.
type BookAccount = RawAccount<RAW_BYTES_MAX>;

mtx_kit::feeds! {
    /// Each named market's account, and each OpenBook market's two book
    /// sides, read once its market says where they are.
    pub struct Books, sources BooksSources {
        markets: Accounts<BookAccount, MARKETS_MAX>,
        sides: Accounts<BookAccount, SIDES_MAX>,
    }
}

/// A spot venue the smoke decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BookVenue {
    Phoenix,
    OpenBook,
}

/// A market the session names, as its metadata lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Named {
    venue: BookVenue,
    market: Address,
}

#[derive(Default)]
pub struct SpotSmoke;

/// Its sizes and limit in the session's units, the markets it reads, and
/// whether it has sent its one trade.
#[derive(Clone, Copy)]
pub struct Smoke {
    one: Lots,
    tenth: Lots,
    any_sell: Ticks,
    markets: [Option<Named>; MARKETS_MAX],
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
        let markets = named_markets(&session.metadata);
        log(&format!(
            "start: {} steps, markets {markets:?}",
            session.steps
        ));
        let mut sources = BooksSources {
            markets: AccountsSource::default(),
            sides: AccountsSource::default(),
        };
        for (index, named) in markets.iter().enumerate() {
            // Within MARKETS_MAX by construction.
            let _ = sources.markets.set(index, named.map(|named| named.market));
        }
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
            markets,
            sent: false,
        };
        (smoke, sources)
    }

    /// Once the markets are read, point the book-side feeds at each OpenBook
    /// market's bids and asks.
    fn follow(&self, smoke: &Smoke, _: &Market, books: &Books, sources: &mut BooksSources) -> bool {
        let before = *sources;
        let Ok(markets) = &books.markets.value else {
            return false;
        };
        for (index, named) in smoke.markets.iter().enumerate() {
            let Some(Named {
                venue: BookVenue::OpenBook,
                ..
            }) = named
            else {
                continue;
            };
            let Some(Ok(account)) = markets.get(index) else {
                continue;
            };
            let Ok(market) = MarketAccount::decode(account.data()) else {
                continue;
            };
            let _ = sources
                .sides
                .set(2 * index, Some(Address(market.bids.to_bytes())));
            let _ = sources
                .sides
                .set(2 * index + 1, Some(Address(market.asks.to_bytes())));
        }
        *sources != before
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

/// The markets the session's metadata names (`{"markets": [{"venue",
/// "market"}]}`), the first MARKETS_MAX of the venues it decodes.
fn named_markets(metadata: &str) -> [Option<Named>; MARKETS_MAX] {
    let mut named = [None; MARKETS_MAX];
    let Ok(metadata) = serde_json::from_str::<serde_json::Value>(metadata) else {
        log("the session's metadata isn't JSON: no books to read");
        return named;
    };
    let listed = metadata["markets"].as_array().into_iter().flatten();
    let decoded = listed.filter_map(|market| {
        let venue = match market["venue"].as_str()? {
            "phoenix" => BookVenue::Phoenix,
            "openbook" => BookVenue::OpenBook,
            _ => return None,
        };
        let market = Address::from_base58(market["market"].as_str()?).ok()?;
        Some(Named { venue, market })
    });
    for (slot, market) in named.iter_mut().zip(decoded) {
        *slot = Some(market);
    }
    named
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
        .markets
        .iter()
        .enumerate()
        .filter_map(|(index, named)| Some((index, (*named)?)))
        .map(|(index, named)| match top(index, named, books) {
            Ok((bid, ask)) => format!("{:?} {bid:?}/{ask:?}", named.venue),
            Err(why) => format!("{:?} unread: {why}", named.venue),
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

/// The bytes of the account at `at` of a read, or why there are none.
fn account<const N: usize>(
    accounts: &Result<Accounts<BookAccount, N>, FeedError>,
    at: usize,
) -> Result<Vec<u8>, String> {
    let accounts = accounts.as_ref().map_err(|why| format!("{why}"))?;
    match accounts.get(at) {
        Some(Ok(account)) => Ok(account.data().to_vec()),
        Some(Err(why)) => Err(format!("{why}")),
        None => Err("not read yet".into()),
    }
}

/// A market's best bid and ask, decoded from its feeds in the component.
fn top(
    index: usize,
    named: Named,
    books: &Books,
) -> Result<(Option<String>, Option<String>), String> {
    let address = Pubkey::new_from_array(named.market.0);
    let data = account(&books.markets.value, index)?;
    let book = match named.venue {
        BookVenue::Phoenix => {
            let market = PhoenixV1Market::decode(address, &data, "SOL", "USDC")
                .map_err(|e| e.to_string())?;
            market.order_book(
                &MarketState::decode(&data).map_err(|e| e.to_string())?,
                0,
                0,
            )
        }
        BookVenue::OpenBook => {
            let market = OpenBookV2Market::decode(address, &data, "SOL", "USDC")
                .map_err(|e| e.to_string())?;
            let side = |at| -> Result<_, String> {
                book_side_orders(&account(&books.sides.value, at)?).map_err(|e| e.to_string())
            };
            market.order_book(&side(2 * index)?, &side(2 * index + 1)?, 0, None)
        }
    };
    let price = |levels: &[PriceLevel]| levels.first().map(|level| level.price.to_string());
    Ok((price(&book.bids), price(&book.asks)))
}

#[cfg(target_arch = "wasm32")]
mtx_kit::export!(SpotSmoke);

#[cfg(test)]
mod tests {
    use super::*;

    const PHOENIX_SOL: &str = "4DoNfFBfF7UokCC2FQzriy7yHK6DY6NVdYpuekQ5pRgg";

    #[test]
    fn the_metadata_names_the_markets_to_read() {
        let metadata = format!(
            r#"{{"markets": [{{"venue": "phoenix", "market": "{PHOENIX_SOL}"}},
                             {{"venue": "raydium", "market": "{PHOENIX_SOL}"}},
                             {{"venue": "openbook", "market": "not an address"}}]}}"#
        );
        let named = named_markets(&metadata);
        let phoenix = Address::from_base58(PHOENIX_SOL).unwrap();
        assert_eq!(
            named[0],
            Some(Named {
                venue: BookVenue::Phoenix,
                market: phoenix
            })
        );
        assert_eq!(
            named[1], None,
            "a venue it can't decode, and a bad address, are left out"
        );
        assert_eq!(named_markets("not json"), [None; MARKETS_MAX]);
    }
}
