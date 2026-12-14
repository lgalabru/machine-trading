//! mtx-kit: trading on Solana, and the plumbing mtx bots are built on.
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
//! # The trading library
//!
//! Three layers, each depending only on the ones below it, on the vocabulary
//! of `mtx-core` (re-exported in [`core`]):
//!
//! ```text
//!  protocols   phoenix (feature "phoenix"): a Phoenix perp as an Instrument,
//!     │        exact tick/lot math, a trader that plans orders, an ExecutionDriver;
//!     │        phoenix::v1, openbook::v2 (spot books, the same pieces), pyth (prices)
//!     ▼
//!  chain       ChainClient · TransactionSigner · InstructionGroup → pack →
//!     │        preview → execute (simulate before every signature) · tokens
//!  lending     the LendingProvider contract, reserve math, lending risk checks
//!     ▼
//!  core        Asset · Instrument · Order · OrderBook · Fill · Position ·
//!              Portfolio · RiskLimits · ExecutionDriver · SimulatedExecution ·
//!              Yield · Strategy · Performance. Pure data, no I/O.
//! ```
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
//! | Feature | Adds |
//! |---------|------|
//! | `phoenix` (default) | [`protocols::phoenix`]: Phoenix Eternal perpetuals; and the bot plumbing on them |
//! | `phoenix-v1` | [`protocols::phoenix::v1`]: Phoenix v1 spot order books |
//! | `phoenix-v1-venue` | Phoenix v1's decoding, conversions and instructions alone, for `wasm32-wasip2` |
//! | `openbook-v2` | [`protocols::openbook::v2`]: OpenBook v2 spot order books |
//! | `openbook-v2-venue` | OpenBook v2's decoding, conversions and instructions alone, for `wasm32-wasip2` |
//! | `orca-whirlpool` | [`protocols::orca::whirlpool`]: Orca Whirlpool pools, exact quotes and `swap_v2` |
//! | `raydium-clmm` | [`protocols::raydium::clmm`]: Raydium CLMM pools, exact quotes and `swap_v2` |
//! | `pyth` | [`protocols::pyth`]: Pyth push-oracle price feeds |
//! | `test-util` | [`chain::mock::MockChainClient`] for downstream tests |
//! | `candle` | [`candle`], [`candle_nn`] and [`nn`]: small neural networks from embedded weights, for `wasm32-wasip2` too |
//!
//! # Models
//!
//! A strategy that embeds a trained model builds its inputs with
//! [`features`] (rolling windows, returns, volatility, bars), and evaluates
//! either a tree ensemble with [`trees`] or, with the `candle` feature, a
//! small network with [`nn`]. All three build for `wasm32-wasip2`.
// The minimal kit: the strategy interface, the trading model, models and
// proofs. Its modules and items are this crate's, at the same paths.
pub use mtx_kit_core::*;
#[cfg(feature = "chain")]
pub use mtx_kit_solana::chain;
pub mod decide;
/// The strategy interface ([`decide::Strategy`]), and how the hosts drive
/// one through a session.
pub use decide::{Driver, Strategy, step_offline};
#[cfg(feature = "chain")]
pub use mtx_kit_solana::lending;
#[cfg(any(feature = "chain", feature = "spot-venue"))]
pub mod protocols;
#[cfg(any(feature = "chain", feature = "spot-venue"))]
pub use mtx_kit_solana::token;
#[cfg(feature = "venue")]
pub mod venue;

#[cfg(feature = "phoenix")]
mod env;
#[cfg(feature = "phoenix")]
mod error;
#[cfg(feature = "phoenix")]
mod phoenix;
#[cfg(feature = "host-probe")]
pub mod probe;
#[cfg(feature = "phoenix")]
pub mod run;
#[cfg(feature = "phoenix")]
mod send;
#[cfg(feature = "phoenix")]
mod trader;

#[cfg(feature = "phoenix")]
pub use bot::*;
pub use decide::metadata::phoenix_market_address;
/// The Solana types the kit's signatures use, so callers need not pin
/// matching versions of the Solana crates themselves.
#[cfg(any(feature = "chain", feature = "venue", feature = "spot-venue"))]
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
pub use mtx_kit_core as __core;

#[cfg(feature = "phoenix")]
mod bot {
    pub use mtx_kit_solana::tx::{rpc_client, rpc_client_with_timeout};
    pub use solana_keypair::Keypair;
    pub use solana_rpc_client::rpc_client::RpcClient;
    pub use solana_signer::Signer;

    pub use crate::{
        core::{
            Asset, ExecutionDriver, Exposure, Fill, Instrument, InstrumentId, Order, OrderBook,
            Portfolio, RiskCheck, RiskCheckResult, RiskLimits, RiskReport, Rounding, TradeContext,
            Verdict,
        },
        env::BotEnv,
        error::{Error, Result},
        phoenix::{Phoenix, QUOTE_LOTS_PER_USD, load_exchange},
        protocols::phoenix::eternal::{
            PhoenixDriver, PhoenixExchange, PhoenixMarket, PhoenixOrder, PhoenixTrader,
            phoenix_rise,
        },
        run::run,
        send::send,
        trader::{Sent, Top, Trader},
    };
    #[cfg(feature = "host-probe")]
    pub use crate::{probe::HostProbe, run::run_probe};
}

/// What a strategy needs: `use mtx_kit::prelude::*;`.
pub mod prelude {
    pub use crate::{decide::*, log, watches};
}
