//! Meteora protocol adapters. DAMM v2 is distinct from DBC and DLMM.
#[cfg(feature = "damm-v2")]
pub mod damm_v2;
#[cfg(feature = "dlmm")]
pub mod dlmm;
/// Market references use `meteora:amm:<pool address>` for DAMM v2 and
/// `meteora-dlmm:amm:<pair address>` for DLMM ([`dlmm::VENUE`]).
pub const VENUE: &str = "meteora";
