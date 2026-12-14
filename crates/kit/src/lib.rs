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

#[cfg(feature = "chain")]
pub mod chain;
pub mod core;
pub mod decide;
/// The strategy interface ([`decide::Strategy`]), and how the hosts drive
/// one through a session.
pub use decide::{Driver, Strategy, step_offline};
pub mod features;
mod inputs;
#[cfg(feature = "chain")]
pub mod lending;
pub mod making;
#[cfg(feature = "candle")]
pub mod nn;
#[cfg(any(feature = "chain", feature = "spot-venue"))]
pub mod protocols;
pub mod prove;
pub mod raw;
mod strategy;
#[cfg(any(feature = "chain", feature = "spot-venue"))]
pub mod token;
pub mod trees;
#[cfg(feature = "venue")]
pub mod venue;
pub mod verify;

#[cfg(feature = "component")]
pub mod component;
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
mod trader;
#[cfg(feature = "phoenix")]
mod tx;

#[cfg(feature = "phoenix")]
pub use bot::*;
/// [candle](https://github.com/huggingface/candle)'s tensors, CPU only: the
/// version [`nn`] is built on, so a strategy need not pin a matching one.
#[cfg(feature = "candle")]
pub use candle_core as candle;
/// candle's layers, optimizers and `VarBuilder`.
#[cfg(feature = "candle")]
pub use candle_nn;
pub use inputs::{
    BrokerHaircut, CloseOuts, PerpMarkets, SessionOrder, SessionVarError, StartPositions,
};
#[cfg(unix)]
pub use mtx_core::Turns;
/// Human interaction types shared with operator sidecars.
pub use mtx_core::inbox;
pub use mtx_core::{
    InstrumentKind, Mandate, Step, mandate, roundtrip,
    rust_decimal::{self, Decimal},
    turns,
};
pub use raw::{RawReceipt, RawTransaction, send_raw};
/// The JSON the session speaks (a venue's metadata, the mandate, an RPC
/// answer), so a strategy reads it with the kit's own version.
pub use serde_json;
/// The Solana types the kit's signatures use, so callers need not pin
/// matching versions of the Solana crates themselves.
#[cfg(any(feature = "chain", feature = "venue", feature = "spot-venue"))]
pub use solana_pubkey::Pubkey;
#[cfg(feature = "chain")]
pub use solana_transaction::{Hash, Instruction, Signature};
pub use strategy::{
    ACCOUNT_READS_MAX, AccountRead, AccountReads, Action, AmountUnit, Book, BookAction, BotResult,
    Execution, FeeView, Intent, InterfaceKind, LendingAction, LendingPosition, LineOptions,
    LiquidityPosition, LiquidityShape, MAX_TARGET_ORDERS, Market, OpenOrder, Orders, OwnFill,
    Planned, PoolAction, Position, PriceRange, RPC_METHODS, Reports, Rfq, RfqAction, Role, Route,
    RpcAccountSnapshot, RpcSnapshotAccount, SESSION_VARS, SNAPSHOT_ACCOUNT_BYTES_MAX, SendSource,
    SendState, SendStatus, Session, Side, TimeInForce, TxOptions, VenueInfo, VenueView,
    account_reads, account_reads_of, log, phoenix_market_address, plan, plan_sheet,
    plan_sheet_under, plan_sheet_with, resting_after, rpc, rpc_account, rpc_account_snapshot,
    rpc_accounts, venue_views,
};

#[cfg(feature = "phoenix")]
mod bot {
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
        trader::{Sent, Top, Trader},
        tx::{rpc_client, rpc_client_with_timeout, send},
    };
    #[cfg(feature = "host-probe")]
    pub use crate::{probe::HostProbe, run::run_probe};
}

/// What a strategy needs: `use mtx_kit::prelude::*;`.
pub mod prelude {
    pub use crate::{decide::*, log, watches};
}
