//! Watches on Phoenix: a perp market's recent traders and how big they are
//! ([`PhoenixTraders`]), and a spot book in exact units ([`SpotBook`]). Each
//! is a feed whose source is the market's typed id (a perp's
//! [`PerpId`](mtx_addon_kit::decide::PerpId), a book's
//! [`BookId`](mtx_addon_kit::decide::BookId)): the kit reads the accounts and
//! transactions it needs, and the strategy reads a plain value.
//!
//! ```
//! # #[cfg(feature = "venue")] {
//! use mtx_addon_kit::prelude::*;
//! use mtx_addon_phoenix::watch::PhoenixTraders;
//!
//! // Watch the SOL perp's recent traders.
//! #[derive(Clone, Copy, Default)]
//! struct Follow;
//!
//! impl Strategy for Follow {
//!     type Watch = PhoenixTraders<32>;
//!
//!     fn start(&mut self, session: &Session) -> Result<PerpId, Unresolved> {
//!         Ok(session.perp("phoenix:perp:SOL")?.id)
//!     }
//!
//!     fn step(&mut self, now: &Now, traders: &PhoenixTraders<32>, _intents: &mut Intents) {
//!         // Who traded in the last 150 slots, and the biggest of them.
//!         let biggest = traders
//!             .since(now.slot.saturating_sub(150))
//!             .filter_map(|trader| trader.position)
//!             .map(|position| position.size)
//!             .max_by_key(|size| size.magnitude());
//!         log(&format!("biggest recent position: {biggest:?}"));
//!     }
//! }
//! # }
//! ```

#[cfg(all(feature = "phoenix-v1-venue", feature = "openbook-v2-venue"))]
pub use spot::{SPOT_LEVELS_MAX, SpotBook, SpotProgram};
#[cfg(feature = "venue")]
pub use traders::{
    PerpPositions, PhoenixTrader, PhoenixTraders, PositionSource, TRADERS_MAX, TraderPosition,
};

/// The perp market's address and symbol, from the session's venue: the
/// symbol is the third part of its name (`phoenix:perp:SOL`), before any
/// `@<address>`.
#[cfg(any(
    feature = "venue",
    all(feature = "phoenix-v1-venue", feature = "openbook-v2-venue")
))]
fn venue_address_and_symbol(
    reader: &mtx_addon_kit::decide::Reader<'_>,
    venue: mtx_addon_kit::decide::VenueId,
) -> Result<(mtx_addon_kit::decide::Address, String), mtx_addon_kit::decide::FeedError> {
    use mtx_addon_kit::decide::FeedError;
    let info = reader
        .session()
        .venues
        .iter()
        .find(|info| info.id == venue)
        .ok_or(FeedError::Missing)?;
    let address = info.address.ok_or(FeedError::Missing)?;
    let symbol = info.name.split(':').nth(2).ok_or(FeedError::Undecodable)?;
    let symbol = symbol.split('@').next().unwrap_or(symbol);
    Ok((address, symbol.to_string()))
}

#[cfg(feature = "venue")]
mod traders {
    use mtx_addon_kit::decide::{
        Address, Feed, FeedError, PerpId, Position, Price, Reader, TransactionInfo, Window,
    };
    use phoenix_rise::accounts::trader::Trader;
    use solana_pubkey::Pubkey;

    use super::venue_address_and_symbol;
    use crate::venue::ActiveTraders;

    /// The most transactions a [`PhoenixTraders`] reads: each is one host
    /// call, and a step has `READ_CALLS_MAX` (96) for every feed together.
    pub const TRADERS_MAX: usize = 64;

    /// Who traded on a Phoenix perp market lately, and how big each is: its
    /// newest successful transactions' fee payers, up to `N`, newest first,
    /// each with its trader account and its position on that market.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct PhoenixTraders<const N: usize> {
        pub list: Window<PhoenixTrader, N>,
    }

    /// One recent trader.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct PhoenixTrader {
        /// Who signed: the transaction's fee payer.
        pub authority: Address,
        /// The slot of its oldest transaction among those read.
        pub first_slot: u64,
        /// The Phoenix trader account the transaction named, if it named one
        /// in Phoenix's trader index.
        pub trader: Option<Address>,
        /// Its position on this market, if it could be read.
        pub position: Option<TraderPosition>,
    }

    /// A trader's position on one market, in the market's lots and ticks.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct TraderPosition {
        /// Positive is long.
        pub size: Position,
        /// Phoenix's own entry, rounded down to a tick; `None` when flat.
        pub entry: Option<Price>,
        pub source: PositionSource,
    }

    /// Where a position was read.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PositionSource {
        /// Phoenix's active trader buffer: the matching engine's live view.
        Live,
        /// The trader account: its position as of its last settlement.
        Settled,
    }

    impl<const N: usize> PhoenixTraders<N> {
        pub fn iter(&self) -> impl Iterator<Item = &PhoenixTrader> + '_ {
            self.list.iter()
        }

        /// Those whose oldest transaction read is at or after `slot`.
        pub fn since(&self, slot: u64) -> impl Iterator<Item = &PhoenixTrader> + '_ {
            self.iter().filter(move |trader| trader.first_slot >= slot)
        }

        /// The one holding the biggest position either way.
        pub fn largest(&self) -> Option<&PhoenixTrader> {
            self.iter()
                .filter(|trader| trader.position.is_some())
                .max_by_key(|trader| trader.position.map_or(0, |p| p.size.magnitude().get()))
        }

        /// What they hold together, long minus short, in lots.
        pub fn net(&self) -> i128 {
            self.iter()
                .filter_map(|trader| trader.position)
                .map(|position| position.size.get() as i128)
                .sum()
        }
    }

    /// How to read traders' positions on one perp market from Phoenix's
    /// accounts, as [`PhoenixTraders`] reads them: live from the trader
    /// arenas where the matching engine holds them, otherwise as the trader
    /// account settled. A small `Copy` value, built once in `start` from the
    /// session's metadata, so a strategy that reads accounts it names itself
    /// (told wallets) keeps it in its state.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct PerpPositions {
        asset_id: u32,
        tick_size: u64,
    }

    impl PerpPositions {
        /// The decoder for `symbol`'s perp in the venue's metadata.
        pub fn of(metadata: &str, symbol: &str) -> Result<PerpPositions, FeedError> {
            let config = market_config(metadata, symbol)?;
            Ok(PerpPositions {
                asset_id: config.asset_id,
                tick_size: config.tick_size,
            })
        }

        /// Each trader account's position, in order: `traders` pairs a trader
        /// account's address with its bytes (`None` for one that doesn't
        /// exist yet, which holds nothing). `index` and `buffer` are every
        /// account of the trader index and the active trader buffer.
        pub fn read(
            &self,
            traders: &[(Address, Option<&[u8]>)],
            index: &[&[u8]],
            buffer: &[&[u8]],
        ) -> Result<Vec<Option<TraderPosition>>, FeedError> {
            let active =
                ActiveTraders::decode(index, buffer).map_err(|_| FeedError::Undecodable)?;
            let live = |trader: &Address| {
                let held = active.position(&Pubkey::new_from_array(trader.0), self.asset_id)?;
                Some(position(
                    held.base_lot_position.as_inner(),
                    held.virtual_quote_lot_position.as_inner(),
                    self.tick_size,
                    PositionSource::Live,
                ))
            };
            traders
                .iter()
                .map(|(address, account)| match (live(address), account) {
                    (Some(position), _) => Ok(Some(position)),
                    (None, Some(data)) => self.settled(data).map(Some),
                    (None, None) => Ok(None),
                })
                .collect()
        }

        /// The position a trader account settled at: flat if it holds none
        /// on this market.
        fn settled(&self, data: &[u8]) -> Result<TraderPosition, FeedError> {
            let trader =
                Trader::try_from_account_bytes(data).map_err(|_| FeedError::Undecodable)?;
            let held = trader
                .positions()
                .find(|(asset, _)| *asset == u64::from(self.asset_id))
                .map(|(_, held)| held.to_position());
            Ok(held.map_or(
                position(0, 0, self.tick_size, PositionSource::Settled),
                |held| {
                    position(
                        held.base_lot_position.as_inner(),
                        held.virtual_quote_lot_position.as_inner(),
                        self.tick_size,
                        PositionSource::Settled,
                    )
                },
            ))
        }
    }

    /// The market's configuration from the session's Phoenix metadata.
    struct MarketConfig {
        asset_id: u32,
        tick_size: u64,
        index: Vec<Address>,
        buffer: Vec<Address>,
    }

    fn market_config(metadata: &str, symbol: &str) -> Result<MarketConfig, FeedError> {
        let market =
            crate::metadata::markets(metadata, &[symbol])[0].ok_or(FeedError::Undecodable)?;
        let addresses = |keys: &[&str]| -> Result<Vec<Address>, FeedError> {
            keys.iter().map(|key| Address::from_base58(key)).collect()
        };
        let keys = &crate::metadata::keys(metadata).ok_or(FeedError::Undecodable)?;
        Ok(MarketConfig {
            asset_id: market.asset_id,
            tick_size: market.tick_size,
            index: addresses(&keys.global_trader_index)?,
            buffer: addresses(&keys.active_trader_buffer)?,
        })
    }

    impl<const N: usize> Feed for PhoenixTraders<N> {
        type Source = PerpId;

        fn read(venue: &PerpId, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
            const {
                assert!(
                    N <= TRADERS_MAX,
                    "a Phoenix traders watch reads at most TRADERS_MAX transactions"
                )
            };
            let (market, symbol) = venue_address_and_symbol(reader, venue.venue())?;
            let config = market_config(&reader.session().metadata, &symbol)?;
            let transactions = recent_transactions::<N>(reader, &market)?;
            let index_data = owned_accounts(reader, &config.index)?;
            let buffer_data = owned_accounts(reader, &config.buffer)?;
            let (index, buffer): (Vec<&[u8]>, Vec<&[u8]>) = (
                index_data.iter().map(Vec::as_slice).collect(),
                buffer_data.iter().map(Vec::as_slice).collect(),
            );
            let active =
                ActiveTraders::decode(&index, &buffer).map_err(|_| FeedError::Undecodable)?;
            let mut list = signers(&transactions, &active);
            let live = |trader: &Address| {
                let held = active.position(&Pubkey::new_from_array(trader.0), config.asset_id)?;
                Some(position(
                    held.base_lot_position.as_inner(),
                    held.virtual_quote_lot_position.as_inner(),
                    config.tick_size,
                    PositionSource::Live,
                ))
            };
            for trader in &mut list {
                trader.position = trader.trader.as_ref().and_then(live);
            }
            settle(reader, &mut list, &config)?;
            Ok(PhoenixTraders {
                list: Window::of(list),
            })
        }
    }

    /// The market's newest successful transactions, up to `N`, newest first.
    fn recent_transactions<const N: usize>(
        reader: &mut Reader<'_>,
        market: &Address,
    ) -> Result<Vec<TransactionInfo>, FeedError> {
        let limit = u16::try_from(N).expect("TRADERS_MAX fits a u16");
        let mut found = Vec::with_capacity(N);
        for info in reader.signatures(market, limit)? {
            if info.failed {
                continue;
            }
            if let Some(transaction) = reader.transaction(&info.signature)?
                && !transaction.failed
            {
                found.push(transaction);
            }
        }
        Ok(found)
    }

    /// Each fee payer once, newest first, with the oldest slot it appears
    /// at and the trader account its transactions named: the first of their
    /// keys in Phoenix's trader index (a subaccount as well as the main one).
    fn signers(transactions: &[TransactionInfo], active: &ActiveTraders<'_>) -> Vec<PhoenixTrader> {
        let mut signers: Vec<PhoenixTrader> = Vec::new();
        for transaction in transactions {
            let Some(authority) = transaction.payer() else {
                continue;
            };
            let trader = transaction
                .keys
                .iter()
                .copied()
                .find(|key| active.contains(&Pubkey::new_from_array(key.0)));
            match signers
                .iter_mut()
                .find(|known| known.authority == authority)
            {
                Some(known) => {
                    // Newest first: an older appearance moves its first slot back.
                    known.first_slot = known.first_slot.min(transaction.slot);
                    known.trader = known.trader.or(trader);
                }
                None => signers.push(PhoenixTrader {
                    authority,
                    first_slot: transaction.slot,
                    trader,
                    position: None,
                }),
            }
        }
        signers
    }

    /// For traders the live buffer doesn't hold on this market, the position
    /// their trader accounts settled at, read in one batch: flat if the
    /// account holds none there, unknown if it can't be read.
    fn settle(
        reader: &mut Reader<'_>,
        list: &mut [PhoenixTrader],
        config: &MarketConfig,
    ) -> Result<(), FeedError> {
        let unsettled: Vec<Address> = list
            .iter()
            .filter(|trader| trader.position.is_none())
            .filter_map(|trader| trader.trader)
            .collect();
        if unsettled.is_empty() {
            return Ok(());
        }
        let accounts = reader.accounts(&unsettled)?;
        for (address, account) in unsettled.iter().zip(accounts) {
            let Some(account) = account else { continue };
            let Ok(trader) = Trader::try_from_account_bytes(&account.data) else {
                continue;
            };
            let held = trader
                .positions()
                .find(|(asset, _)| *asset == u64::from(config.asset_id))
                .map(|(_, held)| held.to_position());
            let settled = held.map_or(
                position(0, 0, config.tick_size, PositionSource::Settled),
                |held| {
                    position(
                        held.base_lot_position.as_inner(),
                        held.virtual_quote_lot_position.as_inner(),
                        config.tick_size,
                        PositionSource::Settled,
                    )
                },
            );
            for entry in list
                .iter_mut()
                .filter(|entry| entry.trader == Some(*address))
            {
                entry.position = Some(settled);
            }
        }
        Ok(())
    }

    /// A position from Phoenix's base lots and virtual quote lots: the entry
    /// is the quote lots per base lot, in ticks of `tick_size` quote lots per
    /// base lot, rounded down.
    pub(super) fn position(
        base_lots: i64,
        quote_lots: i64,
        tick_size: u64,
        source: PositionSource,
    ) -> TraderPosition {
        let size = Position::new(base_lots).unwrap_or(if base_lots < 0 {
            Position::short(mtx_addon_kit::decide::Size::MAX)
        } else {
            Position::long(mtx_addon_kit::decide::Size::MAX)
        });
        let entry = (base_lots != 0 && tick_size > 0).then(|| {
            let per_lot = quote_lots.unsigned_abs() / base_lots.unsigned_abs();
            Price::new(per_lot / tick_size).unwrap_or(Price::MAX)
        });
        TraderPosition {
            size,
            entry,
            source,
        }
    }

    /// Accounts' bytes, every one of which must exist.
    fn owned_accounts(
        reader: &mut Reader<'_>,
        addresses: &[Address],
    ) -> Result<Vec<Vec<u8>>, FeedError> {
        reader
            .accounts(addresses)?
            .into_iter()
            .map(|account| {
                account
                    .map(|account| account.data)
                    .ok_or(FeedError::Missing)
            })
            .collect()
    }
}

#[cfg(all(feature = "phoenix-v1-venue", feature = "openbook-v2-venue"))]
mod spot {
    use mtx_addon_kit::{
        core::{OrderBook, PriceLevel},
        decide::{
            Address, BookId, ChainClock, Decode, Feed, FeedError, Level, Price, Reader, Rounding,
            Scale, Size, Window,
        },
    };
    use mtx_addon_openbook::v2::{
        self as openbook, MarketAccount, OpenBookV2Market, book_side_orders,
    };
    use rust_decimal::prelude::ToPrimitive;
    use solana_pubkey::Pubkey;

    use super::venue_address_and_symbol;
    use crate::v1::{self as phoenix, MarketState, PhoenixV1Market};

    /// The most levels a [`SpotBook`] keeps each way: the top of a book is
    /// what a strategy prices against.
    pub const SPOT_LEVELS_MAX: usize = 8;

    /// A spot venue's book, from its own accounts: the top levels each way,
    /// best first, and the market's lot and tick, all in the venue's units.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct SpotBook {
        pub program: SpotProgram,
        pub bids: Window<Level, SPOT_LEVELS_MAX>,
        pub asks: Window<Level, SPOT_LEVELS_MAX>,
        /// The market's smallest size and price step.
        pub lot: Size,
        pub tick: Price,
    }

    /// The program the book belongs to, read from its account's owner.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SpotProgram {
        PhoenixV1,
        OpenBookV2,
    }

    impl SpotBook {
        pub fn best_bid(&self) -> Option<Level> {
            self.bids.iter().next().copied()
        }

        pub fn best_ask(&self) -> Option<Level> {
            self.asks.iter().next().copied()
        }
    }

    impl Feed for SpotBook {
        type Source = BookId;

        /// The clock, which every book's expiries are measured against: one
        /// account, read once a step for every feed that asks.
        fn prefetch(_: &BookId, visit: &mut dyn FnMut(Address)) {
            visit(Address::CLOCK);
        }

        fn read(book: &BookId, reader: &mut Reader<'_>) -> Result<Self, FeedError> {
            let venue = &book.venue();
            let (address, symbol) = venue_address_and_symbol(reader, *venue)?;
            let scale = reader
                .session()
                .venues
                .iter()
                .find(|info| info.id == *venue)
                .map(|info| info.scale)
                .ok_or(FeedError::Missing)?;
            let (base, quote) = symbol.split_once('-').unwrap_or((symbol.as_str(), "QUOTE"));
            let account = reader.account(address)?.ok_or(FeedError::Missing)?;
            let key = Pubkey::new_from_array(address.0);
            let owner = Pubkey::new_from_array(account.owner.0);
            // An order past its last valid slot or second doesn't count.
            let (slot, unix_timestamp) = (reader.slot(), chain_unix_timestamp(reader));
            let (program, book, tick, lot) = if owner == phoenix::PROGRAM_ID {
                let market = PhoenixV1Market::decode(key, &account.data, base, quote)
                    .map_err(|_| FeedError::Undecodable)?;
                let state =
                    MarketState::decode(&account.data).map_err(|_| FeedError::Undecodable)?;
                let (tick, lot) = (market.instrument.tick_size, market.instrument.lot_size);
                (
                    SpotProgram::PhoenixV1,
                    market.order_book(&state, slot, unix_timestamp),
                    tick,
                    lot,
                )
            } else if owner == openbook::PROGRAM_ID {
                let market = OpenBookV2Market::decode(key, &account.data, base, quote)
                    .map_err(|_| FeedError::Undecodable)?;
                let sides =
                    MarketAccount::decode(&account.data).map_err(|_| FeedError::Undecodable)?;
                let found = reader.accounts(&[
                    Address(sides.bids.to_bytes()),
                    Address(sides.asks.to_bytes()),
                ])?;
                let side = |at: usize| -> Result<_, FeedError> {
                    let account = found[at].as_ref().ok_or(FeedError::Missing)?;
                    book_side_orders(&account.data).map_err(|_| FeedError::Undecodable)
                };
                let (tick, lot) = (market.instrument.tick_size, market.instrument.lot_size);
                (
                    SpotProgram::OpenBookV2,
                    market.order_book(&side(0)?, &side(1)?, unix_timestamp, Some(slot)),
                    tick,
                    lot,
                )
            } else {
                return Err(FeedError::WrongOwner);
            };
            book_in_units(program, &book, &scale, tick, lot)
        }
    }

    /// The chain's Unix time, from the clock sysvar: 0 if it can't be read,
    /// which leaves orders that expire by time counted, and only those that
    /// expire by slot left out.
    fn chain_unix_timestamp(reader: &mut Reader<'_>) -> u64 {
        let clock = reader
            .account(Address::CLOCK)
            .ok()
            .flatten()
            .and_then(|account| <ChainClock as Decode>::decode(&account.owner, &account.data).ok());
        clock.map_or(0, |clock| u64::try_from(clock.unix_timestamp).unwrap_or(0))
    }

    /// The decoded book in the venue's units.
    fn book_in_units(
        program: SpotProgram,
        book: &OrderBook,
        scale: &Scale,
        tick: rust_decimal::Decimal,
        lot: rust_decimal::Decimal,
    ) -> Result<SpotBook, FeedError> {
        let number = |value: rust_decimal::Decimal| value.to_f64().ok_or(FeedError::Undecodable);
        let level = |level: &PriceLevel| -> Result<Level, FeedError> {
            let size = level.quantity.ok_or(FeedError::Undecodable)?;
            Ok(Level {
                price: scale
                    .ticks(number(level.price)?)
                    .map_err(|_| FeedError::Undecodable)?,
                size: scale
                    .lots(number(size)?, Rounding::Nearest)
                    .map_err(|_| FeedError::Undecodable)?,
            })
        };
        let side = |levels: &[PriceLevel]| -> Result<Window<Level, SPOT_LEVELS_MAX>, FeedError> {
            Ok(Window::of(
                levels
                    .iter()
                    .take(SPOT_LEVELS_MAX)
                    .map(level)
                    .collect::<Result<Vec<_>, _>>()?,
            ))
        };
        Ok(SpotBook {
            program,
            bids: side(&book.bids)?,
            asks: side(&book.asks)?,
            lot: scale
                .lots(number(lot)?, Rounding::Nearest)
                .map_err(|_| FeedError::Undecodable)?,
            tick: scale
                .ticks(number(tick)?)
                .map_err(|_| FeedError::Undecodable)?,
        })
    }
}

/// A session of one Phoenix venue named `name` at `address`, with
/// `metadata`, in the units the driver gives it.
#[cfg(all(
    test,
    any(
        feature = "venue",
        all(feature = "phoenix-v1-venue", feature = "openbook-v2-venue")
    )
))]
fn test_session(
    name: &str,
    kind: mtx_addon_kit::InterfaceKind,
    address: &str,
    metadata: String,
) -> mtx_addon_kit::decide::Session {
    let host = mtx_addon_kit::Session {
        steps: 10,
        slots_per_step: 1,
        start_slot: 0,
        end_slot: 10,
        symbol: name.split(':').nth(2).unwrap_or_default().into(),
        start_mark: 100.0,
        start_oracle: 100.0,
        cap: 10.0,
        max_drawdown: 50.0,
        mandate: mtx_addon_kit::Mandate::perp("phoenix", "SOL", 10.0, 50.0),
        venue: metadata,
        authority: String::new(),
        vars: Vec::new(),
        seed: 0,
        venues: vec![mtx_addon_kit::VenueInfo {
            id: name.into(),
            kind,
            address: Some(address.into()),
            tradable: true,
        }],
        reports: mtx_addon_kit::Reports::default(),
        applies_tx_options: false,
    };
    mtx_addon_kit::decide::exact_session::<crate::PhoenixUnits>(&host, None)
        .expect("a session the edge reads")
}

#[cfg(all(test, feature = "venue"))]
mod traders_tests {
    use std::{io::Read, path::PathBuf};

    use mtx_addon_kit::decide::{
        Address, ChainAccount, FakeHost, Feed, FeedError, PerpId, Reader, Signature, SignatureInfo,
        TransactionInfo, VenueId, Window,
    };
    use phoenix_rise::accounts::{
        active_trader_buffer::ActiveTraderBuffer,
        global_trader_index::GlobalTraderIndex,
        orderbook::{NodePointer, TraderPositionId},
    };

    use super::*;

    /// A sample of mainnet's SOL perp (`crates/kit/tests/fixtures`).
    fn fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../kit/tests/fixtures/phoenix-sol")
    }

    fn gunzip(path: PathBuf) -> Vec<u8> {
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(path).expect("the fixture"))
            .read_to_end(&mut bytes)
            .expect("a gzipped file");
        bytes
    }

    /// The exchange's metadata, and an account of the sample by address.
    fn exchange() -> String {
        String::from_utf8(gunzip(fixtures().join("exchange.json.gz"))).expect("utf-8")
    }

    fn sample(address: &str) -> Vec<u8> {
        gunzip(fixtures().join(format!("471817075/{address}.bin.gz")))
    }

    fn address(text: &str) -> Address {
        Address::from_base58(text).unwrap()
    }

    /// The sample's market, trader index and buffer, and its SOL asset id.
    struct Sample {
        metadata: String,
        market: String,
        index: (String, Vec<u8>),
        buffer: (String, Vec<u8>),
        asset_id: u32,
    }

    fn load() -> Sample {
        let metadata = exchange();
        let venue = crate::venue::PhoenixVenue::from_json(&metadata).unwrap();
        let market = venue.market("SOL").unwrap();
        let keys = &venue.exchange().keys;
        let (index, buffer) = (
            keys.global_trader_index[0].clone(),
            keys.active_trader_buffer[0].clone(),
        );
        Sample {
            market: market.market_pubkey.clone(),
            asset_id: market.asset_id,
            index: (index.clone(), sample(&index)),
            buffer: (buffer.clone(), sample(&buffer)),
            metadata,
        }
    }

    /// Two traders of the sample's index: one with a live SOL position, and
    /// one without (its position is in its own account, which the sample
    /// doesn't hold).
    fn traders(sample: &Sample) -> ((Address, i64), Address) {
        let index =
            GlobalTraderIndex::try_from_account_buffers([sample.index.1.as_slice()]).unwrap();
        let buffer =
            ActiveTraderBuffer::try_from_account_buffers([sample.buffer.1.as_slice()]).unwrap();
        let held = |node: u32| {
            let id = TraderPositionId::new(NodePointer::new(node), sample.asset_id);
            buffer
                .get_position(&id)
                .map(|entry| entry.position.base_lot_position.as_inner())
        };
        let mut live = None;
        let mut idle = None;
        for (node, key, _) in index.iter_with_indices() {
            match held(node) {
                Some(lots) if lots != 0 && live.is_none() => {
                    live = Some((Address(key.to_bytes()), lots))
                }
                None if idle.is_none() => idle = Some(Address(key.to_bytes())),
                _ => {}
            }
        }
        (
            live.expect("a live SOL position in the sample"),
            idle.expect("a trader without one"),
        )
    }

    fn signature(byte: u8) -> Signature {
        Signature([byte; 64])
    }

    fn transaction(slot: u64, keys: &[Address]) -> TransactionInfo {
        TransactionInfo {
            slot,
            failed: false,
            keys: Window::of(keys.iter().copied()),
        }
    }

    #[test]
    fn recent_traders_come_with_their_live_positions_in_lots() {
        let sample = load();
        let ((trader, lots), idle) = traders(&sample);
        let market = address(&sample.market);
        let (a, b, c) = (Address([1; 32]), Address([2; 32]), Address([3; 32]));
        let info = |byte, slot, failed| SignatureInfo {
            signature: signature(byte),
            slot,
            failed,
        };
        let mut host = FakeHost {
            slot: 471_817_075,
            ..FakeHost::default()
        };
        host.signatures.insert(
            market,
            vec![
                info(1, 110, false),
                info(2, 108, true),
                info(3, 105, false),
                info(4, 104, false),
                info(5, 101, false),
            ],
        );
        host.transactions = vec![
            (signature(1), transaction(110, &[a, trader, market])),
            (signature(3), transaction(105, &[b, market])),
            (signature(4), transaction(104, &[c, idle, market])),
            (signature(5), transaction(101, &[a, trader, market])),
        ];
        let owner = Address([9; 32]);
        for (key, data) in [&sample.index, &sample.buffer] {
            host.accounts.insert(
                address(key),
                ChainAccount {
                    owner,
                    data: data.clone(),
                },
            );
        }
        let session = test_session(
            "phoenix:perp:SOL",
            mtx_addon_kit::InterfaceKind::Perp,
            &sample.market,
            sample.metadata.clone(),
        );
        let mut reader = Reader::new(&mut host, &session, 471_817_075);
        let watched =
            PhoenixTraders::<8>::read(&PerpId::unchecked(VenueId::OWN), &mut reader).unwrap();
        let list: Vec<&PhoenixTrader> = watched.iter().collect();
        assert_eq!(
            list.len(),
            3,
            "each signer once, the failed transaction left out"
        );
        assert_eq!(
            (list[0].authority, list[0].first_slot, list[0].trader),
            (a, 101, Some(trader))
        );
        let position = list[0].position.unwrap();
        assert_eq!(
            (position.size.get(), position.source),
            (lots, PositionSource::Live)
        );
        assert!(position.entry.is_some());
        assert_eq!(
            (list[1].authority, list[1].trader, list[1].position),
            (b, None, None),
            "no trader account named"
        );
        assert_eq!(
            (list[2].trader, list[2].position),
            (Some(idle), None),
            "its account isn't in the sample"
        );
        assert_eq!(watched.largest().map(|t| t.authority), Some(a));
        assert_eq!(watched.net(), i128::from(lots));
        assert_eq!(
            watched.since(105).count(),
            1,
            "only b's oldest transaction is at or after 105"
        );
    }

    #[test]
    fn perp_positions_read_live_or_settled_as_the_watch_does() {
        let sample = load();
        let ((live, lots), idle) = traders(&sample);
        let positions = PerpPositions::of(&sample.metadata, "SOL").unwrap();
        let read = positions
            .read(
                &[(live, None), (idle, None)],
                &[sample.index.1.as_slice()],
                &[sample.buffer.1.as_slice()],
            )
            .unwrap();
        let held = read[0].expect("held live");
        assert_eq!((held.size.get(), held.source), (lots, PositionSource::Live));
        assert_eq!(
            read[1], None,
            "no live position and no account: nothing known"
        );
        assert!(PerpPositions::of(&sample.metadata, "NOPE").is_err());
        let refused = positions.read(
            &[(idle, Some(&[0u8; 8][..]))],
            &[sample.index.1.as_slice()],
            &[sample.buffer.1.as_slice()],
        );
        assert_eq!(
            refused,
            Err(FeedError::Undecodable),
            "an account that isn't a trader"
        );
    }

    #[test]
    fn a_session_without_the_venue_or_its_metadata_says_so() {
        let sample = load();
        let mut host = FakeHost::default();
        let session = test_session(
            "phoenix:perp:SOL",
            mtx_addon_kit::InterfaceKind::Perp,
            &sample.market,
            sample.metadata.clone(),
        );
        let missing = PhoenixTraders::<8>::read(
            &PerpId::unchecked(VenueId::new(3).unwrap()),
            &mut Reader::new(&mut host, &session, 1),
        );
        assert_eq!(missing, Err(FeedError::Missing));
        let unknown = test_session(
            "phoenix:perp:NOPE",
            mtx_addon_kit::InterfaceKind::Perp,
            &sample.market,
            sample.metadata,
        );
        let read = PhoenixTraders::<8>::read(
            &PerpId::unchecked(VenueId::OWN),
            &mut Reader::new(&mut host, &unknown, 1),
        );
        assert_eq!(
            read,
            Err(FeedError::Undecodable),
            "a symbol the metadata doesn't list"
        );
    }

    #[test]
    fn the_entry_is_quote_lots_per_base_lot_in_ticks_rounded_down() {
        use super::traders::position;
        let short = position(-4, -1_003, 50, PositionSource::Settled);
        assert_eq!(
            (short.size.get(), short.entry.map(|t| t.get())),
            (-4, Some(5))
        );
        assert_eq!(
            position(0, 0, 50, PositionSource::Settled).entry,
            None,
            "flat has no entry"
        );
    }
}

#[cfg(all(test, feature = "phoenix-v1-venue", feature = "openbook-v2-venue"))]
mod spot_tests {
    use mtx_addon_kit::decide::{
        Address, BookId, ChainAccount, FakeHost, Feed, FeedError, Reader, VenueId,
    };
    use mtx_addon_openbook::v2 as openbook;
    use solana_pubkey::Pubkey;

    use super::*;
    use crate::v1::{self as phoenix, state::testing::MarketSpec};

    const MARKET: Pubkey = Pubkey::new_from_array([7; 32]);

    fn host_with(owner: Pubkey, data: Vec<u8>) -> FakeHost {
        let mut host = FakeHost::default();
        host.accounts.insert(
            Address(MARKET.to_bytes()),
            ChainAccount {
                owner: Address(owner.to_bytes()),
                data,
            },
        );
        host
    }

    fn read(host: &mut FakeHost, name: &str) -> Result<SpotBook, FeedError> {
        let session = test_session(
            name,
            mtx_addon_kit::InterfaceKind::Spot,
            &MARKET.to_string(),
            String::new(),
        );
        SpotBook::read(
            &BookId::unchecked(VenueId::OWN),
            &mut Reader::new(host, &session, 1),
        )
    }

    #[test]
    fn a_phoenix_book_is_read_in_the_pools_units() {
        // 0.001 SOL lots and a 0.001 USDC tick: 1,500 ticks is 1.5 USDC.
        let spec = MarketSpec {
            bids: vec![(1_500, 1, 0, 3), (1_490, 2, 0, 5)],
            asks: vec![(1_510, 3, 0, 4)],
            ..MarketSpec::default()
        };
        let mut host = host_with(
            phoenix::PROGRAM_ID,
            phoenix::state::testing::market_bytes(&spec),
        );
        let book = read(&mut host, "phoenix:spot:SOL-USDC").unwrap();
        assert_eq!(book.program, SpotProgram::PhoenixV1);
        // In billionths: 1.5 USDC is 1.5e9 ticks, 3 lots of 0.001 SOL 3e6 lots.
        let best = book.best_bid().unwrap();
        assert_eq!(
            (best.price.get(), best.size.get()),
            (1_500_000_000, 3_000_000)
        );
        assert_eq!(book.bids.len(), 2);
        assert_eq!(
            book.best_ask().map(|level| level.price.get()),
            Some(1_510_000_000)
        );
        assert_eq!((book.lot.get(), book.tick.get()), (1_000_000, 1_000_000));
    }

    #[test]
    fn an_openbook_book_reads_its_sides() {
        let keys: [Pubkey; 8] = std::array::from_fn(|i| Pubkey::new_from_array([i as u8 + 20; 32]));
        let mut host = host_with(
            openbook::PROGRAM_ID,
            openbook::state::testing::market_bytes(&keys),
        );
        let owner = Address(openbook::PROGRAM_ID.to_bytes());
        let side = |leaves: &[openbook::state::testing::Leaf]| ChainAccount {
            owner,
            data: openbook::state::testing::book_side_bytes(leaves),
        };
        let trader = Pubkey::new_from_array([9; 32]);
        host.accounts
            .insert(Address(keys[1].to_bytes()), side(&[(150, 1, 2, trader, 0)]));
        host.accounts
            .insert(Address(keys[2].to_bytes()), side(&[(151, 2, 3, trader, 0)]));
        let book = read(&mut host, "openbook:spot:SOL-USDC").unwrap();
        assert_eq!(book.program, SpotProgram::OpenBookV2);
        assert_eq!(book.bids.len(), 1);
        assert!(book.best_bid().unwrap().price < book.best_ask().unwrap().price);
        // 2 base lots of 0.001 SOL.
        assert_eq!(book.best_bid().unwrap().size.get(), 2_000_000);
        assert_eq!(book.lot.get(), 1_000_000);
        host.accounts.remove(&Address(keys[2].to_bytes()));
        assert_eq!(
            read(&mut host, "openbook:spot:SOL-USDC"),
            Err(FeedError::Missing),
            "a side not read"
        );
    }

    /// The clock sysvar at `unix_timestamp`.
    fn with_clock(host: &mut FakeHost, unix_timestamp: i64) {
        let mut data = vec![0u8; 40];
        data[32..40].copy_from_slice(&unix_timestamp.to_le_bytes());
        let owner = Address::from_base58("Sysvar1111111111111111111111111111111111111").unwrap();
        host.accounts
            .insert(Address::CLOCK, ChainAccount { owner, data });
    }

    fn read_at(host: &mut FakeHost, name: &str, slot: u64) -> Result<SpotBook, FeedError> {
        let session = test_session(
            name,
            mtx_addon_kit::InterfaceKind::Spot,
            &MARKET.to_string(),
            String::new(),
        );
        SpotBook::read(
            &BookId::unchecked(VenueId::OWN),
            &mut Reader::new(host, &session, slot),
        )
    }

    #[test]
    fn expired_phoenix_orders_are_left_out() {
        use phoenix::{BookSide, state::testing::expire};
        let spec = MarketSpec {
            bids: vec![(1_500, 1, 0, 3), (1_490, 2, 0, 5), (1_480, 3, 0, 1)],
            asks: vec![(1_510, 4, 0, 4)],
            ..MarketSpec::default()
        };
        let mut data = phoenix::state::testing::market_bytes(&spec);
        // The best bid lasts until slot 9, the next until second 1,000.
        expire(&mut data, BookSide::Bid, 0, 9, 0);
        expire(&mut data, BookSide::Bid, 1, 0, 1_000);
        let mut host = host_with(phoenix::PROGRAM_ID, data);
        with_clock(&mut host, 999);
        let price = |book: SpotBook| book.best_bid().map(|level| level.price.get());
        let at_9 = read_at(&mut host, "phoenix:spot:SOL-USDC", 9).unwrap();
        assert_eq!(price(at_9), Some(1_500_000_000), "valid in its last slot");
        let at_10 = read_at(&mut host, "phoenix:spot:SOL-USDC", 10).unwrap();
        assert_eq!(price(at_10), Some(1_490_000_000), "past its last slot");
        with_clock(&mut host, 1_001);
        let later = read_at(&mut host, "phoenix:spot:SOL-USDC", 10).unwrap();
        assert_eq!(
            (price(later), later.bids.len()),
            (Some(1_480_000_000), 1),
            "past its last second"
        );
        host.accounts.remove(&Address::CLOCK);
        let unclocked = read_at(&mut host, "phoenix:spot:SOL-USDC", 10).unwrap();
        assert_eq!(
            unclocked.bids.len(),
            2,
            "without a clock, only slot expiries count"
        );
    }

    #[test]
    fn expired_openbook_orders_are_left_out() {
        use openbook::state::testing::{book_side_bytes, expiring_book_side_bytes, market_bytes};
        let keys: [Pubkey; 8] = std::array::from_fn(|i| Pubkey::new_from_array([i as u8 + 20; 32]));
        let mut host = host_with(openbook::PROGRAM_ID, market_bytes(&keys));
        let owner = Address(openbook::PROGRAM_ID.to_bytes());
        let trader = Pubkey::new_from_array([9; 32]);
        // A bid placed at second 100 for 10 seconds, and one with no expiry.
        let bids = expiring_book_side_bytes(&[(150, 1, 2, trader, 100)], 10);
        host.accounts.insert(
            Address(keys[1].to_bytes()),
            ChainAccount { owner, data: bids },
        );
        let asks = book_side_bytes(&[(151, 2, 3, trader, 100)]);
        host.accounts.insert(
            Address(keys[2].to_bytes()),
            ChainAccount { owner, data: asks },
        );
        with_clock(&mut host, 109);
        let live = read_at(&mut host, "openbook:spot:SOL-USDC", 1).unwrap();
        assert_eq!((live.bids.len(), live.asks.len()), (1, 1));
        with_clock(&mut host, 110);
        let expired = read_at(&mut host, "openbook:spot:SOL-USDC", 1).unwrap();
        assert_eq!(
            (expired.bids.len(), expired.asks.len()),
            (0, 1),
            "the bid lapsed at 110"
        );
    }

    #[test]
    fn a_book_of_another_program_is_refused() {
        let mut host = host_with(Pubkey::new_from_array([5; 32]), vec![0; 64]);
        assert_eq!(
            read(&mut host, "phoenix:spot:SOL-USDC"),
            Err(FeedError::WrongOwner)
        );
        let mut empty = FakeHost::default();
        assert_eq!(
            read(&mut empty, "phoenix:spot:SOL-USDC"),
            Err(FeedError::Missing)
        );
    }
}
