//! Meteora protocol adapters. DAMM v2 is distinct from DBC and DLMM.
#[cfg(feature = "meteora-damm-v2-venue")]
pub mod damm_v2;
#[cfg(feature = "meteora-dlmm-venue")]
pub mod dlmm;
/// Market references use `meteora:amm:<pool address>` for DAMM v2 and
/// `meteora-dlmm:amm:<pair address>` for DLMM ([`dlmm::VENUE`]).
pub const VENUE: &str = "meteora";
