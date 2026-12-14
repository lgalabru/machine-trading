//! What a strategy watches on a market, read by the kit: the general
//! watches of `mtx-kit-core` ([`venue`], [`tape`]), a pool ready to quote
//! ([`pools`]), a lending reserve, its market and obligations, and Scope's
//! prices ([`lending`]), and a Phoenix market's traders or spot book
//! ([`phoenix`]).

pub use mtx_kit_core::decide::watch::*;
pub use mtx_kit_kamino as lending;
pub use mtx_kit_phoenix::watch as phoenix;
#[cfg(any(
    feature = "orca-whirlpool-venue",
    feature = "raydium-clmm-venue",
    feature = "meteora-dlmm-venue",
    feature = "meteora-damm-v2-venue",
    feature = "pumpswap-venue",
))]
pub use mtx_kit_pools as pools;
