//! Solana for the kit's protocol crates, in two layers (features `solana`
//! and `chain`).
//!
//! With `solana`, what a decoder needs, which builds for `wasm32-wasip2`:
//! the token programs' addresses, associated token accounts and Token-2022
//! decoding ([`token`]), what a decoder reports ([`DecodeError`]), 256-bit
//! integers for the concentrated-liquidity math ([`wide`]), the fills every
//! order-book venue records ([`fills`]), and the spot markets the venue
//! profiles name ([`NamedMarket`]).
//!
//! With `chain`, everything that touches a node or a key: the
//! [`ChainClient`](chain::ChainClient), transactions planned, simulated,
//! signed and sent, tokens, lookup tables, inventory, accounting and
//! funding ([`chain`]); blocking RPC clients ([`tx`]); and the lending
//! provider contract and its risk checks ([`lending`]).
//!
//! The protocol crates (`mtx-addon-phoenix`, `mtx-addon-orca`, …) build on it;
//! strategies reach it through `mtx-kit`.
//!
//! # Features
//!
//! | Feature | Adds |
//! |---------|------|
//! | `solana` | this module: tokens and the decoders' shared pieces |
//! | `chain` | [`chain`], [`tx`] and [`lending`]: the RPC and transaction layer, host-side |
//! | `test-util` | `chain::mock::MockChainClient`, for tests in dependent crates |

#[cfg(feature = "chain")]
pub mod chain;
pub mod fills;
#[cfg(feature = "chain")]
pub mod lending;
pub mod pda;
pub mod token;
#[cfg(feature = "chain")]
pub mod tx;
pub mod wide;

/// The Solana types the kit's signatures use.
pub use solana_pubkey::{self, Pubkey};

/// Account data that didn't have the shape its program writes: what a
/// decoder that needs no chain reports. The chain's
/// [`ChainError::Decode`](crate::solana::chain::ChainError::Decode) carries the same.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("decode {what}: {detail}")]
pub struct DecodeError {
    pub what: &'static str,
    pub detail: String,
}

impl DecodeError {
    pub fn new(what: &'static str, detail: impl Into<String>) -> Self {
        Self {
            what,
            detail: detail.into(),
        }
    }
}

/// A spot market a venue profile in the repository's `specs/venues/` names
/// by symbol, such as `SOL-USDC`. Any other market on the venue is named by
/// its address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamedMarket {
    /// The profile's symbol, `BASE-QUOTE`.
    pub symbol: &'static str,
    /// The market account.
    pub address: Pubkey,
    /// The base asset's mint.
    pub base_mint: Pubkey,
    /// The quote asset's mint.
    pub quote_mint: Pubkey,
}

impl NamedMarket {
    /// The market `symbol` names among `markets`, or the one at `symbol`
    /// read as a base58 address.
    pub fn find<'a>(markets: &'a [NamedMarket], symbol: &str) -> Option<&'a NamedMarket> {
        markets
            .iter()
            .find(|m| m.symbol == symbol || m.address.to_string() == symbol)
    }

    /// The symbol a market's instrument reference uses: its name when
    /// `markets` names it, otherwise its address.
    pub fn symbol_of(markets: &[NamedMarket], address: &Pubkey) -> String {
        markets
            .iter()
            .find(|m| &m.address == address)
            .map_or_else(|| address.to_string(), |m| m.symbol.to_string())
    }
}

/// One asset's [`Holdings`](crate::core::Holdings) from its amounts
/// in atoms: in the wallet, free on the venue, and locked behind orders.
#[cfg(feature = "chain")]
pub fn holdings_from_atoms(
    asset: &crate::core::Asset,
    wallet: i128,
    free: i128,
    locked: i128,
) -> Result<crate::core::Holdings, chain::ChainError> {
    let units = |atoms: i128| {
        rust_decimal::Decimal::try_from_i128_with_scale(atoms, u32::from(asset.decimals)).map_err(
            |_| chain::ChainError::Decode {
                what: "holdings",
                detail: format!("{atoms} atoms of {} don't fit a decimal", asset.symbol),
            },
        )
    };
    Ok(crate::core::Holdings {
        base: asset.clone(),
        wallet: units(wallet)?,
        free: units(free)?,
        locked: units(locked)?,
    })
}

/// Wrapped SOL's mint. A profile counts SOL held in its token account, not
/// the wallet's native SOL, which pays the transaction fees.
pub const WRAPPED_SOL_MINT: Pubkey =
    solana_pubkey::pubkey!("So11111111111111111111111111111111111111112");

/// USDC's mint: the quote of every spot market the profiles name, and what
/// Phoenix Eternal's deposits are made from (Phoenix wraps it into its own
/// canonical mint).
pub const USDC_MINT: Pubkey =
    solana_pubkey::pubkey!("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v");
