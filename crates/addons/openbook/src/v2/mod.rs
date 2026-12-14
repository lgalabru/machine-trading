//! OpenBook v2 spot markets on Solana (feature `openbook-v2`), as the
//! OpenBook venue profile (`specs/venues/openbook.md`) defines them.
//! Feature `openbook-v2-venue` alone builds what needs no chain, for a
//! strategy component: [`state`], [`OpenBookV2Market`] and [`ix`].
//!
//! Anyone can create a market, so a market is named by its address, or by
//! a symbol the profile gives it ([`MARKETS`]); instruments are
//! `openbook:spot:<SYMBOL>`. A market's own `name` field is not a symbol.
//!
//! | OpenBook v2 | Core |
//! |-------------|------|
//! | the `Market` account | [`MarketAccount`] → [`OpenBookV2Market`] → [`Instrument`](mtx_addon_kit::core::Instrument) (spot) |
//! | price lots, base lots | exact [`Decimal`](rust_decimal::Decimal) conversions on [`OpenBookV2Market`] |
//! | the two `BookSide` accounts | [`LeafOrder`]s with owners and placement times; [`OrderBook`](mtx_addon_kit::core::OrderBook) with sizes |
//! | an `OpenOrdersAccount` | [`OpenOrdersPosition`] (free and locked funds, maker volume) |
//! | the account (wallet token accounts and every open orders account the `OpenOrdersIndexer` lists) | [`SpotBalances`](mtx_addon_kit::core::SpotBalances) from `holdings()`; its base's total is the profile's position |
//! | take-only (`place_take_order`), post-only and limit orders, cancel all, settle | [`OpenBookV2Trader`] plans, [`chain::execute`](mtx_addon_kit::solana::chain::execute) or [`chain::fire_and_forget`](mtx_addon_kit::solana::chain::fire_and_forget) sends |
//! | order flow | [`OpenBookV2Driver`] → [`ExecutionDriver`](mtx_addon_kit::core::ExecutionDriver) |
//!
//! Instructions follow the program's IDL ([`ix`]). A maker's fills settle
//! into its open orders account when `consume_events` processes the event
//! heap, which this adapter does not run.

#[cfg(feature = "chain")]
mod driver;
#[cfg(feature = "chain")]
mod error;
#[cfg(feature = "chain")]
pub mod fills;
pub mod ix;
mod market;
#[cfg(feature = "chain")]
mod meter;
pub mod state;
#[cfg(feature = "chain")]
mod trader;

#[cfg(feature = "chain")]
pub use driver::OpenBookV2Driver;
#[cfg(feature = "chain")]
pub use error::OpenBookV2Error;
pub use market::{MarketKeys, OpenBookV2Market};
#[cfg(feature = "chain")]
pub use meter::{OpenBookV2Meter, balances};
use mtx_addon_kit::solana::{NamedMarket, USDC_MINT, WRAPPED_SOL_MINT};
use solana_pubkey::Pubkey;
pub use state::{
    LeafOrder, MarketAccount, OpenOrdersIndexer, OpenOrdersPosition, book_side_orders,
};
#[cfg(feature = "chain")]
pub use trader::{ACCOUNT_NUMBER, Book, MATCH_LIMIT, OpenBookV2Order, OpenBookV2Trader, read_book};

pub use super::VENUE;

/// The OpenBook v2 program.
pub const PROGRAM_ID: Pubkey =
    solana_pubkey::pubkey!("opnb2LAfJYbRMAHHvqjCwQxanZn7ReEHp1k81EohpZb");

/// The markets the OpenBook venue profile names.
pub const MARKETS: &[NamedMarket] = &[NamedMarket {
    symbol: "SOL-USDC",
    address: solana_pubkey::pubkey!("CFSMrBssNG8Ud1edW59jNLnq2cwrQ9uY5cM3wXmqRJj3"),
    base_mint: WRAPPED_SOL_MINT,
    quote_mint: USDC_MINT,
}];

/// Compute-unit limit for OpenBook v2 transactions.
pub const COMPUTE_UNIT_LIMIT: u32 = 400_000;
