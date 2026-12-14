//! Phoenix Eternal perpetuals on Solana (feature `phoenix`), as the Phoenix
//! venue profile's perpetual markets define them.
//!
//! | Phoenix | Core |
//! |---------|------|
//! | `/exchange` metadata | [`PhoenixExchange`] |
//! | a perp market | [`PhoenixMarket`] → [`Instrument`](mtx_kit_core::core::Instrument) (perpetual, base = the asset, quote = USDC) |
//! | ticks, base lots, quote lots | exact [`Decimal`](rust_decimal::Decimal) conversions on [`PhoenixMarket`] |
//! | Hawkeye BBO view | [`OrderBook`](mtx_kit_core::core::OrderBook) (top of book, prices only) |
//! | Hawkeye margin view | [`Position`](mtx_kit_core::core::Position) |
//! | market events (`Log`) | [`MarketFill`](mtx_kit_solana::fills::MarketFill) → [`RecordedFill`](mtx_kit_core::core::RecordedFill), [`PerpOrderPlaced`], [`PerpPositionChange`] |
//! | limit / market order, cancel all | [`PhoenixTrader`] plans, [`chain::execute`](mtx_kit_solana::chain::execute) sends |
//! | order flow | [`PhoenixDriver`] → [`ExecutionDriver`](mtx_kit_core::core::ExecutionDriver) |
//!
//! The trader account is the authority's cross-margin account (PDA index 0,
//! subaccount 0). Phoenix's own SDK, `phoenix-rise`, is re-exported as
//! [`phoenix_rise`] for anything not wrapped here.

mod driver;
mod error;
mod exchange;
mod fills;
mod market;
mod meter;
mod trader;

pub use driver::PhoenixDriver;
pub use error::PhoenixError;
pub use exchange::{PhoenixExchange, load_exchange};
pub use fills::{
    PerpMarketRecords, PerpOrderPlaced, PerpPositionChange, PositionChangeKind, TraderRecords,
};
pub use market::{DEFAULT_QUOTE_LOT_DECIMALS, PhoenixMarket};
pub use meter::PhoenixEternalMeter;
/// Phoenix's SDK, re-exported so dependents do not have to pin it.
pub use phoenix_rise;
pub use trader::{Dispatch, PhoenixOrder, PhoenixOrderOptions, PhoenixTrader, RecoveryEvidence};

pub use super::VENUE;

/// Compute-unit limit for Phoenix transactions, which routinely exceed the
/// 200k default.
pub const COMPUTE_UNIT_LIMIT: u32 = 1_400_000;
