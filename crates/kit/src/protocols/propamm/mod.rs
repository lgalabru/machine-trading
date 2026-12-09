//! BisonFi v3 and HumidiFi v9 and legacy v8 market intake.
//!
//! These protocols do not expose a constant-product curve. A fresh, funded
//! observation is not an executable quote. The router module assembles validated
//! instruction templates, but provides no submission authority or price model.
//! Market layout evidence is pinned to Surfpool revision
//! 2d45b5a7a515212ab2263027006983a2ab38a66e, tests/{bisonfi,humidifi}.
mod market;
#[cfg(feature = "propamm")]
pub mod read;
pub mod router;
mod snapshot;

pub use market::{Market, Publication, Venue};
pub use snapshot::{AccountView, Clock, Screening, Snapshot};
use solana_pubkey::Pubkey;

pub const BISONFI_PROGRAM: Pubkey =
    solana_pubkey::pubkey!("BiSoNHVpsVZW2F7rx2eQ59yQwKxzU5NvBcmKshCSUypi");
pub const HUMIDIFI_PROGRAM: Pubkey =
    solana_pubkey::pubkey!("9H6tua7jkLhdm3w8BvgpTn5LZNU7g4ZynDmCiNN3q6Rp");
pub const BISONFI_MARKET_TICK: Pubkey =
    solana_pubkey::pubkey!("4cG31VNF9TzFinNc7BmnjhFvGjxkY3sCETVMtMgbrhPs");
pub const BISONFI_TICK_PROGRAM: Pubkey =
    solana_pubkey::pubkey!("tickUcsEQegChaAuo9VYQQztB4ZGApY6ZT4FkULWY6N");
pub const CLOCK: Pubkey = solana_pubkey::pubkey!("SysvarC1ock11111111111111111111111111111111");
const SYSVAR_PROGRAM: Pubkey =
    solana_pubkey::pubkey!("Sysvar1111111111111111111111111111111111111");

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("required account is absent from the snapshot")]
    Missing,
    #[error("invalid market owner, size or layout tag")]
    Market,
    #[error("unsupported {venue:?} schema {version}")]
    UnsupportedVersion { venue: Venue, version: u64 },
    #[error("market accounts changed, alias or do not match their declared identities")]
    Identity,
    #[error("invalid mint or vault; only initialized classic SPL tokens are supported")]
    Token,
    #[error("accounts do not share a valid bank and Clock")]
    Context,
    #[error("missing or invalid BisonFi market tick")]
    Tick,
}

#[cfg(test)]
mod tests;
