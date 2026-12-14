//! PumpSwap (`pAMMBay6oceH9fJKBRHGP5D4bD4sWpmSwMn52FMfXEA`), the constant
//! product AMM Pump coins migrate to (feature `pumpswap`): pool, global
//! config and fee schedule decoding, an exact swap quote, and the v2 trade
//! instructions.
//!
//! | PumpSwap | Here |
//! |----------|------|
//! | `Pool`, `GlobalConfig`, Pump Fees `FeeConfig` | [`Pool`], [`GlobalConfig`], [`FeeConfig`] |
//! | the curve, fees and tiers a trade pays | [`quote_exact_in`], [`quote_buy_exact_out`] → [`Quote`] |
//! | `sell_v2`, `buy_exact_quote_in_v2`, `buy_v2` | [`ix::trade_v2`] |
//!
//! To swap: read the pool, the global config ([`ix::global_config_address`]),
//! the fee schedule ([`ix::fee_config_address`]), the base mint (its
//! supply sizes the market cap the schedule keys on) and both vaults; quote;
//! then send [`ix::trade_v2`] with a threshold from the quote.
//!
//! A pool is named by its address on the venue `pump` (`pump:amm:<pool>`,
//! [`VENUE`]); its base is the coin, its quote what it trades against
//! (wrapped SOL for most). Token-2022 coins trade like classic ones (37 of
//! the 60 trades below are on Token-2022 coins); a mint with a transfer fee
//! or an extension a swap can't honour is refused ([`check_mint`]). Not
//! modelled: the Pump bonding curves before migration, and
//! `multi_hop_swap`.
//!
//! # Exactness
//!
//! - **The curve and fees**, against 60 mainnet trades (27 `sell`, 3
//!   `sell_v2`, 14 `buy_exact_quote_in`, 6 `buy_exact_quote_in_v2`, 10
//!   `buy`; slots 479,887,564–566): each trade's event gives the reserves
//!   before it and the fee rates it paid, and every quote moved the
//!   amounts and fees the program did, to the atom (`tests/pumpswap.rs`,
//!   `quotes_match_mainnet_trades_to_the_atom`).
//! - **The fee schedule**: the rates of 56 of those trades are the live
//!   Pump Fees schedule's entry for their quote mint and market cap, or
//!   its flat fees.
//! - **The builder, against the program**, on a Surfpool 1.6.1 fork of
//!   mainnet (slot 479,891,229, 2026-12-10): 20 v2 trades on three SOL
//!   pools and one USDC pool, sells, exact-in buys and exact-out buys of
//!   0.05% to 3% of a reserve, each with the quote's own amount as its
//!   threshold. Every trade moved the trader's accounts by exactly the
//!   quoted amounts and left the pool's effective reserves where
//!   [`advance`] put them; every trade one atom past its quote failed
//!   (`trades_on_a_mainnet_fork_move_exactly_the_quoted_amounts`, which
//!   says how to run it).

pub mod ix;
mod quote;
mod state;

pub use quote::{
    Direction, Quote, Reserves, advance, effective_quote_reserve, fee_bps, is_pump_pool,
    quote_buy_exact_out, quote_exact_in, real_quote_reserve,
};
use solana_pubkey::Pubkey;
pub use state::{
    BUYBACK_FEE_RECIPIENTS, FEE_CONFIG_DISCRIMINATOR, FEE_TIERS_MAX, FeeConfig, FeeTier, Fees,
    GLOBAL_CONFIG_DISCRIMINATOR, GlobalConfig, POOL_DISCRIMINATOR, Pool,
};

/// The venue every PumpSwap pool trades on.
/// `pump`, as the venue profile (`specs/venues/pump.md`) and the mandate
/// parser name it.
pub const VENUE: &str = "pump";

pub const PROGRAM_ID: Pubkey =
    solana_pubkey::pubkey!("pAMMBay6oceH9fJKBRHGP5D4bD4sWpmSwMn52FMfXEA");
/// The Pump bonding-curve program, whose `pool-authority` PDA creates the
/// pools a coin migrates to (`idl/pump.json`).
pub const PUMP_PROGRAM_ID: Pubkey =
    solana_pubkey::pubkey!("6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P");
/// The Pump Fees program, which keeps the fee schedule
/// (`pump-rust-client` 0.4.1, `constants.rs`).
pub const FEE_PROGRAM_ID: Pubkey =
    solana_pubkey::pubkey!("pfeeUxB6jkeY1Hxd7CsFCAjcbHA9rWtchMGdZ6VojVZ");
pub const WRAPPED_SOL_MINT: Pubkey =
    solana_pubkey::pubkey!("So11111111111111111111111111111111111111112");
pub const USDC_MINT: Pubkey =
    solana_pubkey::pubkey!("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v");
/// Compute units one trade may need: the most of 20 mainnet trades
/// (2026-12-10, v1 and v2, SPL and Token-2022 coins) was 97,728, so half
/// again for headroom.
pub const COMPUTE_UNIT_LIMIT: u32 = 150_000;

/// Checks a pool's mint is one a quote is exact for. A Token-2022 transfer
/// fee is refused, in either of its configs: how the program accounts
/// for it on each side of a trade wasn't established against mainnet
/// trades (2026-12-10). So are the extensions no venue honours
/// ([`mtx_addon_kit::solana::token::Mint::swap_refusal`]).
pub fn check_mint(mint: &mtx_addon_kit::solana::token::Mint) -> Result<(), Error> {
    if mint.swap_refusal().is_some() {
        return Err(Error::Unsupported);
    }
    let charges = mint
        .transfer_fee
        .is_some_and(|fee| fee.older.basis_points != 0 || fee.newer.basis_points != 0);
    if charges {
        return Err(Error::Unsupported);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("pool, config or token mode this adapter doesn't support")]
    Unsupported,
    #[error("the side is disabled")]
    Inactive,
    #[error("not enough liquidity for the swap")]
    Liquidity,
    #[error("checked arithmetic failed")]
    Arithmetic,
    #[error("amount too small or past a bound")]
    Limit,
}
