//! Protocol adapters: one module per venue, one submodule per program, each
//! behind a Cargo feature.
//!
//! | Venue | Program | Trades through | Holds | Measured by |
//! |-------|---------|----------------|-------|-------------|
//! | [`phoenix`] | [`phoenix::eternal`] | `PhoenixDriver` | perp `Position` | `PhoenixEternalMeter` |
//! | [`phoenix`] | [`phoenix::v1`] | `PhoenixV1Driver` | `SpotBalances` | `PhoenixV1Meter` |
//! | [`openbook`] | [`openbook::v2`] | `OpenBookV2Driver` | `SpotBalances` | `OpenBookV2Meter` |
//! | `orca` | `orca::whirlpool` (feature `orca-whirlpool`) | `swap_v2` instructions from an exact quote | wallet tokens | — |
//! | `raydium` | `raydium::clmm` (feature `raydium-clmm`) | `swap_v2` instructions from an exact quote | wallet tokens | — |
//!
//! | `meteora` | `meteora::damm_v2` | validated `swap2` exact-input plans | wallet tokens | — |
//! | `meteora-dlmm` | `meteora::dlmm` (feature `meteora-dlmm`) | `swap2` instructions from an exact-in quote | wallet tokens | — |
//! | `pump` | [`pumpswap`] (feature `pumpswap`) | v2 trade instructions from an exact quote | wallet tokens | — |
//!
//! The two concentrated-liquidity adapters are building blocks for atomic
//! arbitrage (`docs/adr/0002-shared-trading-contracts.md`): each decodes its
//! pool and tick arrays, quotes a swap exactly as its program executes it,
//! and builds the swap instruction. Neither is an `ExecutionDriver` yet: a
//! route is several swaps in one transaction, which the instrument model
//! doesn't have (`specs/markets/amm.md`).
//!
//! An adapter maps its program onto the [`core`](crate::core) model, as
//! `docs/adr/0002-shared-trading-contracts.md` lays out: its markets become
//! [`Instrument`](crate::core::Instrument)s named by the mandate's reference
//! (`venue:kind:symbol`), its books [`OrderBook`](crate::core::OrderBook)s,
//! its order flow an [`ExecutionDriver`](crate::core::ExecutionDriver), what
//! an account holds a [`Holding`](crate::core::Holding), and what an
//! enforcer reads an [`AccountMeter`](crate::core::AccountMeter), through the
//! enforcer's own [`ChainClient`](crate::chain::ChainClient). A program's
//! trader and its meter read the account with the same function.
//! Transactions go through [`chain`](crate::chain).

#[cfg(any(feature = "meteora-damm-v2-venue", feature = "meteora-dlmm-venue"))]
pub use mtx_addon_meteora as meteora;
#[cfg(feature = "openbook-v2-venue")]
pub use mtx_addon_openbook as openbook;
#[cfg(feature = "orca-whirlpool-venue")]
pub use mtx_addon_orca as orca;
/// Phoenix, the venue: Phoenix Eternal's perpetuals (feature `phoenix`) and
/// Phoenix v1's spot books (feature `phoenix-v1`), from `mtx-addon-phoenix`.
#[cfg(any(feature = "phoenix", feature = "phoenix-v1-venue"))]
pub mod phoenix {
    pub use mtx_addon_phoenix::VENUE;
    #[cfg(feature = "phoenix")]
    pub use mtx_addon_phoenix::eternal;
    #[cfg(feature = "phoenix-v1-venue")]
    pub use mtx_addon_phoenix::v1;
}
/// The fills every order-book venue records ([`mtx_addon_kit::solana::fills`]).
pub use mtx_addon_kit::solana::fills;
pub use mtx_addon_kit::solana::{DecodeError, NamedMarket, USDC_MINT, WRAPPED_SOL_MINT};
#[cfg(feature = "propamm-venue")]
pub use mtx_addon_propamm as propamm;
#[cfg(feature = "pumpswap-venue")]
pub use mtx_addon_pumpswap as pumpswap;
#[cfg(feature = "pyth")]
pub use mtx_addon_pyth as pyth;
#[cfg(any(feature = "openbook-v2", feature = "phoenix-v1"))]
pub use mtx_addon_pyth::spot;
#[cfg(feature = "raydium-clmm-venue")]
pub use mtx_addon_raydium as raydium;
