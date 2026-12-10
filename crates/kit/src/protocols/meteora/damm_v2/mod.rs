//! DAMM v2 bounded swap execution, without strategy selection or signing keys.
//!
//! Layout and math are pinned to MeteoraAg/damm-v2 revision
//! ca5cc75a691520751e0942808a2ec02602ce5380. Quotes include protocol trading
//! fees. Only classic tokens and Token-2022 metadata-only mints are accepted;
//! transfer fees, hooks and unknown extensions fail closed. No referral.
//! Use a coherent bank snapshot, validate it, then build a bounded plan.
//! Execute through the existing chain simulation/signing/confirmation path.
mod exact_out;
mod fee;
pub use exact_out::quote_exact_out;
pub mod ix;
mod quote;
#[cfg(feature = "meteora-damm-v2")]
pub mod read;
mod snapshot;
mod state;

pub use quote::{Direction, Quote, advance, quote_exact_in};
pub use snapshot::{AccountView, ExactOutputPlan, Limits, Observation, Plan, Snapshot};
use solana_pubkey::Pubkey;
pub use state::{Activation, CollectFee, Pool};

pub const PROGRAM_ID: Pubkey =
    solana_pubkey::pubkey!("cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG");
/// Program account size including Anchor's discriminator, pinned above.
pub const POOL_BYTES: usize = 1112;
/// Bound mint metadata before parsing. Larger mints require explicit support.
pub const TOKEN_DATA_BYTES_MAX: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid account owner, address or layout")]
    Account,
    #[error("unsupported pool or token mode")]
    Unsupported,
    #[error("pool is disabled or not activated")]
    Inactive,
    #[error("quote observation is stale, future-dated or incoherent")]
    Observation,
    #[error("insufficient executable liquidity or price range exceeded")]
    Liquidity,
    #[error("checked arithmetic failed")]
    Arithmetic,
    #[error("amount, fee, inventory or slippage limit exceeded")]
    Limit,
}
