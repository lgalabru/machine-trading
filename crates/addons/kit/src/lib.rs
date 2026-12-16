//! mtx-addon-kit: what every mtx strategy needs, and nothing that talks to a
//! protocol or a node.
//!
//! - [`decide`]: the strategy interface. A [`Strategy`] watches the venues
//!   it trades ([`decide::Watch`]) and fills in the step's
//!   [`Intents`](decide::Intents); a [`Driver`] runs it in a host's session,
//!   in exact units. The general watches are here: a perp, any venue, the
//!   session's reference price, the tape, raw accounts, holdings, signatures
//!   and the chain's clock. Watches of one protocol's accounts live in that
//!   protocol's crate.
//! - [`core`]: the trading model on `mtx-core`'s vocabulary: assets,
//!   instruments, books, orders, fills, positions, risk, simulation. Pure
//!   data, no I/O.
//! - [`features`], [`trees`] and, with `candle`, [`nn`]: a model's inputs
//!   and the models a strategy embeds.
//! - [`prove`] and [`verify`]: a strategy's step proved with Kani, or
//!   checked on drawn markets.
//! - [`component`] (feature `component`): the strategy as the WebAssembly
//!   component the grader calls, and [`export!`].
//!
//! It depends on no protocol crate, no RPC client and no async runtime, and
//! builds for `wasm32-wasip2`. Strategies depend on `mtx-kit`, the facade
//! that re-exports this crate with the protocol crates behind features.
//!
//! # Features
//!
//! | Feature | Adds |
//! |---------|------|
//! | `component` | [`component`] and [`export!`]: the WIT world `mtx:strategy`, for `wasm32-wasip2` |
//! | `candle` | `candle`, `candle_nn` and `nn`: small neural networks from embedded weights, for `wasm32-wasip2` too |

pub mod base58;
pub mod core;
pub mod decide;
/// The strategy interface ([`decide::Strategy`]), and how the hosts drive
/// one through a session.
pub use decide::{Driver, Strategy, step_offline};
pub mod features;
mod inputs;
pub mod making;
#[cfg(feature = "candle")]
pub mod nn;
pub mod prove;
pub mod raw;
#[cfg(feature = "solana")]
pub mod solana;
mod strategy;
pub mod trees;
pub mod verify;

#[cfg(feature = "component")]
pub mod component;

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
    InstrumentKind, Mandate, Step, dec, mandate, roundtrip,
    rust_decimal::{self, Decimal},
    turns,
};
pub use raw::{RawReceipt, RawTransaction, send_raw};
/// The JSON the session speaks (a venue's metadata, the mandate, an RPC
/// answer), so a strategy reads it with the kit's own version.
pub use serde_json;
#[doc(hidden)]
pub use strategy::set_process_rpc;
pub use strategy::{
    ACCOUNT_READS_MAX, AccountRead, AccountReads, Action, AmountUnit, Book, BookAction, BotResult,
    Execution, FeeView, Intent, InterfaceKind, LendingAction, LendingPosition, LineOptions,
    LiquidityPosition, LiquidityShape, MAX_TARGET_ORDERS, Market, OpenOrder, Orders, OwnFill,
    Planned, PoolAction, Position, PriceRange, RPC_METHODS, Reports, Rfq, RfqAction, Role, Route,
    RpcAccountSnapshot, RpcSnapshotAccount, SESSION_VARS, SNAPSHOT_ACCOUNT_BYTES_MAX, SendSource,
    SendState, SendStatus, Session, Side, TimeInForce, TxOptions, VenueInfo, VenueView,
    account_reads, account_reads_of, log, plan, plan_sheet, plan_sheet_under, plan_sheet_with,
    resting_after, rpc, rpc_account, rpc_account_snapshot, rpc_accounts, venue_views,
};

/// What a strategy needs: `use mtx_addon_kit::prelude::*;`.
pub mod prelude {
    pub use crate::{decide::*, log, watches};
}
