//! mtx-kit: trading on Solana, and the plumbing mtx bots are built on, in
//! one dependency.
//!
//! This crate is a facade. Its code lives in a minimal kit and one crate
//! per protocol (`crates/addons/`), and it re-exports them, each behind the
//! feature that always named it, at the paths strategies already use:
//! `mtx_kit::prelude::*`, `mtx_kit::decide::watch::pools::Pools`,
//! `mtx_kit::protocols::orca::whirlpool`, `mtx_kit::chain::ChainClient`.
//!
//! # Bots
//!
//! A bot is started by the grader with its environment described by
//! [`BotEnv`]: an RPC endpoint, a funded keypair whose Phoenix trader account
//! already holds collateral, the market to trade, the slot the session ends
//! at, and the [`Mandate`] it must stay within. The chain is an offline Solana
//! sandbox, so Phoenix's market metadata comes from a file instead of
//! Phoenix's HTTP API.
//!
//! Most bots write a [`Strategy`], and [`run`](fn@run) answers the grader,
//! reads the market every step, and sends the strategy's
//! [`Intents`](decide::Intents) inside the mandate.
//! See [`run`](mod@run) and the [`prelude`]. Below it, [`Trader`] has an
//! `f64` interface (`mark_usd`, `position`, `place_limit`, `place_market`,
//! `cancel_all`), and [`Turns`] speaks the turn protocol alone.
//!
//! # The crates
//!
//! Each crate depends only on the ones below it, on the vocabulary of
//! `mtx-core` (re-exported in [`core`]):
//!
//! ```text
//!  mtx-kit           this facade: one dependency line, every path, every feature
//!     │
//!  protocols         one crate each, behind its features:
//!     │              mtx-addon-phoenix   Phoenix Eternal and v1, the Phoenix watches,
//!     │                                a perp's units from the metadata, the process runner
//!     │              mtx-addon-orca · -raydium · -meteora · -pumpswap   pools, exact quotes
//!     │              mtx-addon-openbook  OpenBook v2 spot books
//!     │              mtx-addon-pyth      price feeds, spot holdings valued at them
//!     │              mtx-addon-propamm   proprietary market makers, read only
//!     │              mtx-addon-kamino    the Kamino reserve, market and obligation watches
//!     │              mtx-addon-pools     the pool watch, over the AMM crates
//!     ▼
//!  mtx-addon-kit      the strategy interface (Strategy, Driver, Session, Intents,
//!                    the general watches), the trading model (Asset · Instrument ·
//!                    Order · OrderBook · Fill · Position · RiskLimits · SimulatedExecution),
//!                    models, proofs and the component; with `solana`, tokens and
//!                    the decoders' shared pieces, and with `chain`, ChainClient ·
//!                    TransactionSigner · InstructionGroup → pack → preview →
//!                    execute (simulate before every signature) · lending. No
//!                    protocol; without `chain`, builds for wasm32-wasip2.
//! ```
//!
//! The core knows no venue. Where it needs one, a trait stands in: a
//! perp's units come from a [`decide::VenueUnits`] (this crate's
//! [`Driver`] and [`export!`] pass [`decide::PhoenixUnits`]), and a watched
//! market takes intents as its id does ([`decide::Watched`]).
//!
//! # Conventions
//!
//! - **Exact amounts.** Everything is a [`Decimal`]. Conversions to the
//!   integers venues use (native token units, ticks, lots) are exact or they
//!   fail; nothing rounds silently. Where rounding is wanted, the caller
//!   picks a direction ([`core::Rounding`]).
//! - **Providers describe; the kit acts.** A protocol adapter reads state into
//!   core types and turns an intent into
//!   [`InstructionGroup`](chain::InstructionGroup)s. Packing, simulation,
//!   signing and sending happen in [`chain`], under the caller's signer.
//!   Adapters never see a key.
//! - **Simulate before signing.** [`chain::execute`] simulates every
//!   transaction right before signing it and refuses to sign one that would
//!   fail. [`chain::fire_and_forget`], for worlds that land a transaction after the
//!   sender's turn, does too unless the caller turns it off.
//! - **One risk vocabulary.** Trading limits ([`core::RiskLimits`]) and
//!   lending checks ([`lending::risk`]) both report
//!   [`Pass / Warn / Reject`](core::RiskCheckResult); any rejection blocks.
//! - **Async I/O.** The chain layer and protocol adapters are async (tokio).
//!   [`core`] is synchronous and pure.
//!
//! # Features
//!
//! Each feature turns on the crate that holds its code.
//!
//! | Feature | Crate | Adds |
//! |---------|-------|------|
//! | `phoenix` (default) | `mtx-addon-phoenix` | [`protocols::phoenix`]: Phoenix Eternal perpetuals and Phoenix v1 spot order books; and the bot plumbing on them ([`run`](mod@run), [`Trader`]) |
//! | `venue-phoenix` | `mtx-addon-phoenix` | [`venue`]: Phoenix's metadata, conversions and decoding, its traders watch, and its spot books, for `wasm32-wasip2` |
//! | `venue-phoenix` | `mtx-addon-phoenix` | [`venue`]: Phoenix's metadata, conversions and decoding, its traders watch, and its spot books, for `wasm32-wasip2` |
//! | `openbook` | `mtx-addon-openbook` | [`protocols::openbook::v2`]: OpenBook spot order books |
//! | `venue-openbook` | `mtx-addon-openbook` | OpenBook's decoding, conversions and instructions alone, for `wasm32-wasip2` |
//! | `orca-whirlpool`, `venue-orca-whirlpool` | `mtx-addon-orca`, `mtx-addon-pools` | [`protocols::orca::whirlpool`]: Orca Whirlpool pools, exact quotes and `swap_v2`; the pool watch |
//! | `raydium-clmm`, `venue-raydium-clmm` | `mtx-addon-raydium`, `mtx-addon-pools` | [`protocols::raydium::clmm`]: Raydium CLMM pools, exact quotes and `swap_v2`; the pool watch |
//! | `meteora-damm`, `meteora-dlmm`, `venue-` each | `mtx-addon-meteora`, `mtx-addon-pools` | [`protocols::meteora`]: Meteora DAMM v2 and DLMM; the pool watch |
//! | `pumpswap`, `venue-pumpswap` | `mtx-addon-pumpswap`, `mtx-addon-pools` | [`protocols::pumpswap`]: PumpSwap pools; the pool watch |
//! | `propamm`, `venue-propamm` | `mtx-addon-propamm` | [`protocols::propamm`]: BisonFi and HumidiFi observations |
//! | `pyth` | `mtx-addon-pyth` | [`protocols::pyth`]: Pyth push-oracle price feeds |
//! | `chain` | `mtx-addon-kit` (`chain`) | [`chain`], [`lending`] and [`token`]: the RPC and transaction layer |
//! | `venue-spot` | `mtx-addon-kit` (`solana`) | [`token`] and [`protocols::NamedMarket`] without the chain |
//! | `venue-books` | | Every order book without the chain: `venue-phoenix` and `venue-openbook` |
//! | `venue-pools` | | Every pool the pool watch reads, without the chain: `venue-orca-whirlpool`, `venue-raydium-clmm`, `venue-meteora-damm`, `venue-meteora-dlmm` and `venue-pumpswap` |
//! | `host-probe` | `mtx-addon-phoenix` | [`probe`] and `run_probe`: probes of the host, not strategies |
//! | `test-util` | `mtx-addon-kit` (`test-util`) | [`chain::mock::MockChainClient`] for downstream tests |
//! | `component` | `mtx-addon-kit` | [`component`] and [`export!`]: the WIT world `mtx:strategy`, for `wasm32-wasip2` |
//! | `candle` | `mtx-addon-kit` | [`candle`], [`candle_nn`] and [`nn`]: small neural networks from embedded weights, for `wasm32-wasip2` too |
//!
//! Without features the kit is `mtx-addon-kit`, the Kamino watches
//! ([`decide::watch::lending`]) and a Phoenix perp's units from the
//! session's metadata, which every session needs.
//!
//! # Models
//!
//! A strategy that embeds a trained model builds its inputs with
//! [`features`] (rolling windows, returns, volatility, bars), and evaluates
//! either a tree ensemble with [`trees`] or, with the `candle` feature, a
//! small network with [`nn`]. All three build for `wasm32-wasip2`.

// The minimal kit: the strategy interface, the trading model, models and
// proofs. Its modules and items are this crate's, at the same paths.
#[cfg(feature = "chain")]
pub use mtx_addon_kit::solana::chain;
pub use mtx_addon_kit::*;
pub mod decide;
/// The strategy interface ([`decide::Strategy`]), and how the hosts drive
/// one through a session.
pub use decide::{Driver, Strategy, step_offline};
#[cfg(feature = "chain")]
pub use mtx_addon_kit::solana::lending;
#[cfg(feature = "host-probe")]
pub use mtx_addon_phoenix::probe;
#[cfg(feature = "phoenix")]
pub use mtx_addon_phoenix::run;
#[cfg(feature = "venue-phoenix")]
pub use mtx_addon_phoenix::venue;
#[cfg(any(feature = "chain", feature = "venue-spot"))]
pub mod protocols;
#[cfg(feature = "phoenix")]
pub use bot::*;
#[cfg(any(feature = "chain", feature = "venue-spot"))]
pub use mtx_addon_kit::solana::token;
pub use mtx_addon_phoenix::phoenix_market_address;
/// The Solana types the kit's signatures use, so callers need not pin
/// matching versions of the Solana crates themselves.
#[cfg(any(feature = "chain", feature = "venue-phoenix", feature = "venue-spot"))]
pub use solana_pubkey::Pubkey;
#[cfg(feature = "chain")]
pub use solana_transaction::{Hash, Instruction, Signature};

/// Exports a [`Strategy`] that is `Default` as the component's `start`,
/// `step` and `end`, with a Phoenix perp's units read from the session's
/// metadata and every other venue in the pools' units.
#[cfg(feature = "component")]
#[macro_export]
macro_rules! export {
    ($strategy:ty) => {
        $crate::__core::export!($strategy, $crate::decide::PhoenixUnits);
    };
}

#[doc(hidden)]
pub use mtx_addon_kit as __core;

#[cfg(feature = "phoenix")]
mod bot {
    pub use mtx_addon_kit::solana::tx::{rpc_client, rpc_client_with_timeout};
    pub use mtx_addon_phoenix::{
        BotEnv, Error, Phoenix, QUOTE_LOTS_PER_USD, Result, Sent, Top, Trader,
        eternal::{
            PhoenixDriver, PhoenixExchange, PhoenixMarket, PhoenixOrder, PhoenixTrader,
            phoenix_rise,
        },
        load_exchange, phoenix_side, send, sheet_side,
    };
    #[cfg(feature = "host-probe")]
    pub use mtx_addon_phoenix::{HostProbe, run_probe};
    pub use solana_keypair::Keypair;
    pub use solana_rpc_client::rpc_client::RpcClient;
    pub use solana_signer::Signer;

    pub use crate::core::{
        Asset, ExecutionDriver, Exposure, Fill, Instrument, InstrumentId, Order, OrderBook,
        Portfolio, RiskCheck, RiskCheckResult, RiskLimits, RiskReport, Rounding, TradeContext,
        Verdict,
    };
}

/// What a strategy needs: `use mtx_kit::prelude::*;`.
pub mod prelude {
    pub use crate::{decide::*, log, watches};
}
