//! mtx-addon-phoenix: Phoenix, the venue (`specs/venues/phoenix.md`), for the
//! mtx kit: two programs, one venue.
//!
//! | Program | Markets | Module | Feature |
//! |---------|---------|--------|---------|
//! | Phoenix Eternal | perpetuals, cross-margin trader accounts | `eternal` | `phoenix` |
//! | Phoenix v1 | spot order books, one seat per trader per market | `v1` | `phoenix-v1` |
//!
//! Both trade through an
//! [`ExecutionDriver`](mtx_addon_kit::core::ExecutionDriver) and name their
//! instruments `phoenix:<kind>:<SYMBOL>`, on the same [`VENUE`]:
//! `phoenix:perp:SOL` is Eternal's, `phoenix:spot:SOL-USDC` is v1's. What an
//! account holds differs: a perp
//! [`Position`](mtx_addon_kit::core::Position) on Eternal,
//! [`SpotBalances`](mtx_addon_kit::core::SpotBalances) on v1.
//!
//! Beside the programs:
//!
//! - [`metadata`], always: a Phoenix perp's units from the session's
//!   metadata ([`PhoenixUnits`]), which `mtx-kit`'s `Driver` and `export!`
//!   read a perp's units with.
//! - `venue` (feature `venue`): the market metadata a session hands a
//!   strategy, with Phoenix's exact conversions.
//! - [`watch`]: a perp market's traders (feature `venue`) and a spot book
//!   (features `phoenix-v1-venue` and `openbook-v2-venue`).
//! - The process bot's plumbing (feature `phoenix`): `run`, the `Trader`,
//!   the bot's environment and errors; and, with `host-probe`, `probe`.
//!
//! Strategies reach all of it through `mtx-kit`, at its own paths.
//!
//! # Features
//!
//! | Feature | Adds |
//! |---------|------|
//! | `venue` | `venue`, Phoenix Eternal's decoding and the traders watch, for `wasm32-wasip2` |
//! | `phoenix` | `eternal` and the process bot's plumbing |
//! | `phoenix-v1-venue` | `v1`'s decoding, conversions and instructions, for `wasm32-wasip2` |
//! | `phoenix-v1` | `v1`'s trader, driver and meter |
//! | `openbook-v2-venue` | with `phoenix-v1-venue`, the spot book watch |
//! | `host-probe` | `probe` and `run_probe` |

#[cfg(feature = "phoenix")]
pub mod eternal;
pub mod metadata;
#[cfg(feature = "host-probe")]
pub mod probe;
#[cfg(feature = "phoenix")]
pub mod run;
#[cfg(feature = "phoenix-v1-venue")]
pub mod v1;
#[cfg(feature = "venue")]
pub mod venue;
pub mod watch;

#[cfg(feature = "phoenix")]
mod env;
#[cfg(feature = "phoenix")]
mod error;
#[cfg(feature = "phoenix")]
mod phoenix;
#[cfg(feature = "phoenix")]
mod send;
#[cfg(feature = "phoenix")]
mod trader;

pub use metadata::{PhoenixScale, PhoenixUnits, phoenix_market_address};
#[cfg(feature = "phoenix")]
pub use {
    env::BotEnv,
    error::{Error, Result},
    phoenix::{Phoenix, QUOTE_LOTS_PER_USD, load_exchange},
    run::run,
    send::send,
    trader::{Sent, Top, Trader, phoenix_side, sheet_side},
};
#[cfg(all(feature = "phoenix", feature = "host-probe"))]
pub use {probe::HostProbe, run::run_probe};

/// The venue every Phoenix instrument trades on, perpetual or spot.
pub const VENUE: &str = "phoenix";
