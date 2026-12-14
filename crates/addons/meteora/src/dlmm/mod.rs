//! Meteora DLMM (`LBUZKhRxPF3XUpBCjp4YzTKgLccjZhTSDM9YuVaPwxo`, feature
//! `meteora-dlmm`): liquidity in bins of fixed price, with a base fee and a
//! volatility-driven variable fee. Pair, bin array and bitmap extension
//! decoding, an exact-in swap quote, advancing a pair through it, and the
//! `swap2` instruction.
//!
//! This is an independent implementation from the program's published IDL
//! and its observed behaviour on mainnet; no SDK code is ported.
//!
//! A pair is named by its address on the venue `meteora-dlmm`
//! (`meteora-dlmm:amm:<pair>`); its base is token X, its quote token Y.
//! Refused before quoting: pairs with a fee collection mode other than the
//! default (`collect_fee_mode`), pairs not enabled or not yet activated,
//! any bin on the swap's path holding or filling limit orders (the
//! program's 0.12 limit orders, not modelled), and mints with an extension
//! a swap can't honour ([`check_mint`]). A Token-2022 transfer fee is
//! quoted ([`quote_exact_in`] takes the fees in force): the program swaps
//! what arrives after the input's fee, reports the bins' output before the
//! output's fee, and compares the minimum with what the trader receives.
//! Not modelled: host fees (a swap
//! built here passes no host account) and swaps past the bin arrays the
//! caller provides. `function_type` is not refused: pairs with 0 and 2
//! swap alike.
//!
//! # Exactness
//!
//! - **Quotes, against 96 mainnet swaps** (2026-12-10), each quoted from the
//!   pair's accounts read just before it at the swap's own block time: every
//!   output, total fee, protocol fee and end bin matched the program's
//!   `Swap2Evt` to the atom (`tests/meteora_dlmm.rs`,
//!   `quotes_match_mainnet_swaps_to_the_atom`). They cover 26 swaps across
//!   several bins, 72 with a variable fee, 89 with a protocol fee, 49 paying
//!   X and 47 paying Y, and every volatility branch: 37 within the filter
//!   period, 40 decayed, 19 reset. Eleven more are refused as above.
//! - **Token-2022 transfer fees, against 110 more mainnet swaps** on pairs
//!   with a transfer-fee mint (2026-12-10, `token-2022.json.gz`), quoted
//!   the same way with the fee config at each swap's epoch: 25 paid a fee
//!   (16 on the input, 9 on the output) and every output, fee and end bin
//!   matched. With them the test quotes 146 swaps exactly and refuses 71
//!   (52 for a mint's extensions, 12 for a fee collection mode, 7 for
//!   limit-order bins). No mainnet case hit a fee's maximum; unit tests
//!   cover the cap.
//! - **Token-2022 swaps through the builder**: 24 `swap2`s on six
//!   transfer-fee pairs on a Surfpool fork, both ways, moved the trader's
//!   accounts by exactly the quote (the gross input out, the output after
//!   its fee in), and every swap whose minimum was one atom above what the
//!   trader receives failed.
//! - **The builder, against the program**, on a Surfpool 1.6.1 fork of
//!   mainnet: 16 `swap2`s on four pairs, both ways, inside the active bin and
//!   across up to four bins, each with the quote's own output as its
//!   minimum. Every swap moved the trader's accounts by exactly the quote and
//!   left the pair's active bin, volatility accumulator and walked bins where
//!   [`advance`] put them; every swap one atom tighter failed
//!   (`fork_swaps_move_exactly_the_quoted_amounts`, which says how to run it).

pub mod ix;
mod quote;
mod state;

pub use quote::{
    BINS_WALKED_MAX, BinFill, Bins, Direction, FEE_PRECISION, MAX_FEE_RATE, Quote, advance,
    base_fee_rate, bin_array_addresses, bin_arrays_around, check_mint, check_supported,
    quote_exact_in, total_fee_rate, update_references, variable_fee_rate,
};
use solana_pubkey::Pubkey;
pub use state::{
    BIN_ARRAY_BYTES, BINS_PER_ARRAY, Bin, BinArray, BitmapExtension, LB_PAIR_BYTES, LbPair,
    StaticParameters, VariableParameters, bin_array_index,
};

/// The venue every DLMM pair trades on.
pub const VENUE: &str = "meteora-dlmm";

pub const PROGRAM_ID: Pubkey =
    solana_pubkey::pubkey!("LBUZKhRxPF3XUpBCjp4YzTKgLccjZhTSDM9YuVaPwxo");
/// Bin arrays one swap carries at most: the active one and three each side
/// is what a caller reads ([`bin_arrays_around`] with 3).
pub const SWAP_BIN_ARRAYS_MAX: usize = 7;
/// Compute units one swap may need: the most of 20 mainnet swaps
/// (2026-12-10, up to three bins each) was 56,101, so about two and a half
/// times that for walks across more bins and bin arrays.
pub const COMPUTE_UNIT_LIMIT: u32 = 150_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("pair mode or bin this adapter doesn't support")]
    Unsupported,
    #[error("the pair is disabled or not activated")]
    Inactive,
    #[error("not enough liquidity in the bins provided")]
    Liquidity,
    #[error("bin array {0} wasn't provided")]
    MissingBinArray(i64),
    #[error("checked arithmetic failed")]
    Arithmetic,
    #[error("amount too small or past a bound")]
    Limit,
}
