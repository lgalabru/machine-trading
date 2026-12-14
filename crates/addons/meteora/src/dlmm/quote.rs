//! A DLMM exact-in swap, bin by bin.
//!
//! Written from the program's documented model and checked against its
//! mainnet behaviour (`tests/meteora_dlmm.rs`), not ported from any SDK:
//!
//! - **Bins.** Liquidity sits in bins of fixed price, `(1 + bin_step /
//!   10_000)^id` as a Q64.64 the bin stores. A swap for Y (paying X)
//!   walks down from the active bin, a swap for X walks up, taking each
//!   bin's output side until the input is spent.
//! - **Fees.** In billionths: a base fee of `base_factor * bin_step * 10 *
//!   10^base_fee_power_factor`, plus a variable fee of
//!   `variable_fee_control * (volatility_accumulator * bin_step)^2 / 10^11`
//!   rounded up, together at most 10%. The protocol takes
//!   `protocol_share` basis points of each fee.
//! - **Volatility.** At the start of a swap the references decay with the
//!   time since the pair last moved: past `filter_period` seconds the index
//!   reference becomes the active bin and the volatility reference the
//!   accumulator times `reduction_factor / 10_000`, past `decay_period` it
//!   resets to zero. In each bin the accumulator is the reference plus
//!   10,000 per bin between the reference index and the active bin,
//!   capped at `max_volatility_accumulator`.

use mtx_addon_kit::solana::{token::Transfers, wide::U256};
use solana_pubkey::Pubkey;

use super::{
    Error,
    state::{BINS_PER_ARRAY, Bin, BinArray, LbPair, VariableParameters, bin_array_index},
};

/// Fees are in billionths (`FEE_PRECISION`).
pub const FEE_PRECISION: u64 = 1_000_000_000;
/// The most a fee may be: 10% (`MAX_FEE_RATE`).
pub const MAX_FEE_RATE: u64 = 100_000_000;
/// Basis points in one whole, and the volatility one bin of distance adds.
const BASIS_POINT_MAX: u64 = 10_000;
/// Bins one quote walks at most: seven arrays' worth, as many as a swap
/// instruction carries here ([`super::SWAP_BIN_ARRAYS_MAX`]).
pub const BINS_WALKED_MAX: usize = super::SWAP_BIN_ARRAYS_MAX * BINS_PER_ARRAY;

/// Which way a swap goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Pays X, receives Y: walks the bins down.
    XToY,
    /// Pays Y, receives X: walks the bins up.
    YToX,
}

/// What one bin gave a swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BinFill {
    pub bin_id: i32,
    /// Input the bin received, its fee included.
    pub amount_in: u64,
    pub amount_out: u64,
    pub fee: u64,
    pub protocol_fee: u64,
}

/// A quoted exact-in swap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    pub direction: Direction,
    /// What the trader sends, its transfer fee included.
    pub amount_in: u64,
    /// What reaches the pair after the input's transfer fee: what the bins
    /// swap.
    pub amount_in_received: u64,
    /// What the trader receives, after the output's transfer fee: what a
    /// minimum output is compared with.
    pub amount_out: u64,
    /// What leaves the bins, before the output's transfer fee (the
    /// program's `Swap2Evt::amount_out`).
    pub amount_out_sent: u64,
    /// All fees, the protocol's share included.
    pub fee: u64,
    pub protocol_fee: u64,
    /// The bin the pair's active id ends on.
    pub end_bin_id: i32,
    pub fills: Vec<BinFill>,
    /// The pair's volatility state after the swap.
    pub v_parameters: VariableParameters,
    /// The bin arrays the swap walked through, in walking order: what its
    /// instruction must carry.
    pub bin_arrays: Vec<i64>,
}

/// The bin arrays a quote may walk: consecutive indexes, a missing account
/// standing in as an [`BinArray::empty`] one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bins {
    pub arrays: Vec<BinArray>,
}

impl Bins {
    fn bin(&self, bin_id: i32) -> Option<&Bin> {
        let index = bin_array_index(bin_id);
        let array = self.arrays.iter().find(|a| a.index == index)?;
        let offset = i64::from(bin_id) - index * BINS_PER_ARRAY as i64;
        array.bins.get(usize::try_from(offset).ok()?)
    }

    fn bin_mut(&mut self, bin_id: i32) -> Option<&mut Bin> {
        let index = bin_array_index(bin_id);
        let array = self.arrays.iter_mut().find(|a| a.index == index)?;
        let offset = i64::from(bin_id) - index * BINS_PER_ARRAY as i64;
        array.bins.get_mut(usize::try_from(offset).ok()?)
    }
}

/// The base fee rate, in billionths.
pub fn base_fee_rate(pair: &LbPair) -> u128 {
    u128::from(pair.parameters.base_factor)
        * u128::from(pair.bin_step)
        * 10
        * 10u128.pow(u32::from(pair.parameters.base_fee_power_factor))
}

/// The variable fee rate at `volatility_accumulator`, in billionths,
/// rounded up.
pub fn variable_fee_rate(pair: &LbPair, volatility_accumulator: u32) -> u128 {
    let control = u128::from(pair.parameters.variable_fee_control);
    if control == 0 {
        return 0;
    }
    let squared = (u128::from(volatility_accumulator) * u128::from(pair.bin_step)).pow(2);
    (control * squared).div_ceil(100_000_000_000)
}

/// The total fee rate at `volatility_accumulator`, capped at 10%.
pub fn total_fee_rate(pair: &LbPair, volatility_accumulator: u32) -> u64 {
    let rate = base_fee_rate(pair) + variable_fee_rate(pair, volatility_accumulator);
    u64::try_from(rate.min(u128::from(MAX_FEE_RATE))).expect("capped below u64")
}

/// The references a swap at `now_s` starts from.
pub fn update_references(pair: &LbPair, now_s: i64) -> VariableParameters {
    let mut v = pair.v_parameters;
    let elapsed = now_s.saturating_sub(v.last_update_timestamp);
    if elapsed >= i64::from(pair.parameters.filter_period) {
        v.index_reference = pair.active_id;
        v.volatility_reference = if elapsed < i64::from(pair.parameters.decay_period) {
            let reduced = u64::from(v.volatility_accumulator)
                * u64::from(pair.parameters.reduction_factor)
                / BASIS_POINT_MAX;
            u32::try_from(reduced).expect("a fraction of a u32")
        } else {
            0
        };
    }
    v
}

/// The accumulator in bin `active_id`.
fn volatility_accumulator(pair: &LbPair, v: &VariableParameters, active_id: i32) -> u32 {
    let distance =
        u64::from((i64::from(v.index_reference) - i64::from(active_id)).unsigned_abs() as u32);
    let accumulator = u64::from(v.volatility_reference) + distance * BASIS_POINT_MAX;
    u32::try_from(accumulator.min(u64::from(pair.parameters.max_volatility_accumulator)))
        .expect("capped at a u32")
}

/// The fee on `amount` before fees: `ceil(amount * rate / (1e9 - rate))`.
fn fee_on(amount: u64, rate: u64) -> Result<u64, Error> {
    let fee = (u128::from(amount) * u128::from(rate)).div_ceil(u128::from(FEE_PRECISION - rate));
    u64::try_from(fee).map_err(|_| Error::Arithmetic)
}

/// The fee within `amount`, fees included: `ceil(amount * rate / 1e9)`.
fn fee_within(amount: u64, rate: u64) -> u64 {
    let fee = (u128::from(amount) * u128::from(rate)).div_ceil(u128::from(FEE_PRECISION));
    u64::try_from(fee).expect("a fraction of a u64")
}

/// Output for `amount` in at `price`: X to Y is `amount * price >> 64`,
/// Y to X `(amount << 64) / price`, both rounded down.
fn amount_out(amount: u64, price: u128, direction: Direction) -> Result<u64, Error> {
    match direction {
        Direction::XToY => U256::mul_u128(u128::from(amount), price)
            .shr(64)
            .to_u64()
            .ok_or(Error::Arithmetic),
        Direction::YToX => {
            u64::try_from((u128::from(amount) << 64) / price).map_err(|_| Error::Arithmetic)
        }
    }
}

/// Input that takes `out` at `price`, rounded up.
fn amount_in_for(out: u64, price: u128, direction: Direction) -> Result<u64, Error> {
    match direction {
        Direction::XToY => {
            u64::try_from((u128::from(out) << 64).div_ceil(price)).map_err(|_| Error::Arithmetic)
        }
        Direction::YToX => U256::mul_u128(u128::from(out), price)
            .div_round(U256::from_u128(1 << 64), true)
            .and_then(U256::to_u64)
            .ok_or(Error::Arithmetic),
    }
}

/// Checks a pair can be swapped through at all: enabled, activated, and in
/// the fee and order modes this adapter models.
pub fn check_supported(pair: &LbPair, slot: u64, now_s: i64) -> Result<(), Error> {
    // `function_type` doesn't change a swap: pairs with 0 and 2 quote alike
    // (tests/meteora_dlmm.rs). A collection mode other than 0 does.
    if pair.parameters.collect_fee_mode != 0 {
        return Err(Error::Unsupported);
    }
    if pair.status != 0 {
        return Err(Error::Inactive);
    }
    let point = match pair.activation_type {
        0 => slot,
        1 => u64::try_from(now_s).map_err(|_| Error::Inactive)?,
        _ => return Err(Error::Unsupported),
    };
    if point < pair.activation_point {
        return Err(Error::Inactive);
    }
    Ok(())
}

/// Checks a pair's mint is one a quote is exact for: transfer fees are
/// quoted ([`Transfers`]); hooks, confidential transfers,
/// non-transferable, permanent-delegate, default-frozen and paused mints
/// are refused ([`mtx_addon_kit::solana::token::Mint::swap_refusal`]).
pub fn check_mint(mint: &mtx_addon_kit::solana::token::Mint) -> Result<(), Error> {
    match mint.swap_refusal() {
        Some(_) => Err(Error::Unsupported),
        None => Ok(()),
    }
}

/// The exact-in swap of `amount_in` through `pair`'s `bins`, at `now_s`,
/// with the mints' `transfers` (Token-2022 transfer fees at the current
/// epoch): the bins swap what arrives after the input's fee, and the trader
/// receives the output less the output's fee.
pub fn quote_exact_in(
    pair: &LbPair,
    bins: &Bins,
    direction: Direction,
    amount_in: u64,
    transfers: &Transfers,
    slot: u64,
    now_s: i64,
) -> Result<Quote, Error> {
    if amount_in == 0 {
        return Err(Error::Limit);
    }
    check_supported(pair, slot, now_s)?;
    let received = transfers.input_received(amount_in);
    if received == 0 {
        return Err(Error::Limit);
    }
    let mut v = update_references(pair, now_s);
    let mut active = pair.active_id;
    let mut left = received;
    let (mut total_out, mut total_fee, mut total_protocol) = (0u64, 0u64, 0u64);
    let mut fills = Vec::new();
    let mut bin_arrays: Vec<i64> = Vec::new();
    let step: i32 = match direction {
        Direction::XToY => -1,
        Direction::YToX => 1,
    };
    for _ in 0..BINS_WALKED_MAX {
        if active < pair.parameters.min_bin_id || active > pair.parameters.max_bin_id {
            return Err(Error::Liquidity);
        }
        let index = bin_array_index(active);
        let bin = bins.bin(active).ok_or(Error::MissingBinArray(index))?;
        if bin_arrays.last() != Some(&index) {
            bin_arrays.push(index);
        }
        if bin.has_limit_orders() {
            return Err(Error::Unsupported);
        }
        let available = match direction {
            Direction::XToY => bin.amount_y,
            Direction::YToX => bin.amount_x,
        };
        if available > 0 {
            v.volatility_accumulator = volatility_accumulator(pair, &v, active);
            let rate = total_fee_rate(pair, v.volatility_accumulator);
            let max_in = amount_in_for(available, bin.price, direction)?;
            let max_fee = fee_on(max_in, rate)?;
            let (paid, out, fee) = match max_in.checked_add(max_fee) {
                Some(whole) if left >= whole => (whole, available, max_fee),
                _ => {
                    let fee = fee_within(left, rate);
                    let out = amount_out(left - fee, bin.price, direction)?.min(available);
                    (left, out, fee)
                }
            };
            let protocol = u64::try_from(
                u128::from(fee) * u128::from(pair.parameters.protocol_share)
                    / u128::from(BASIS_POINT_MAX),
            )
            .expect("a fraction of the fee");
            left -= paid;
            total_out = total_out.checked_add(out).ok_or(Error::Arithmetic)?;
            total_fee = total_fee.checked_add(fee).ok_or(Error::Arithmetic)?;
            total_protocol += protocol;
            fills.push(BinFill {
                bin_id: active,
                amount_in: paid,
                amount_out: out,
                fee,
                protocol_fee: protocol,
            });
        }
        if left == 0 {
            if total_out == 0 {
                return Err(Error::Limit);
            }
            let amount_out = transfers.output_received(total_out);
            if amount_out == 0 {
                return Err(Error::Limit);
            }
            return Ok(Quote {
                direction,
                amount_in,
                amount_in_received: received,
                amount_out,
                amount_out_sent: total_out,
                fee: total_fee,
                protocol_fee: total_protocol,
                end_bin_id: active,
                fills,
                v_parameters: VariableParameters {
                    last_update_timestamp: now_s,
                    ..v
                },
                bin_arrays,
            });
        }
        active = active.checked_add(step).ok_or(Error::Liquidity)?;
    }
    Err(Error::Liquidity)
}

/// `pair` and `bins` once `quote` has executed: the active bin, the
/// volatility state and each bin it filled move as the program moves them.
/// For predicting the next swap in the same block only.
pub fn advance(pair: &mut LbPair, bins: &mut Bins, quote: &Quote) -> Result<(), Error> {
    for fill in &quote.fills {
        let bin = bins
            .bin_mut(fill.bin_id)
            .ok_or(Error::MissingBinArray(bin_array_index(fill.bin_id)))?;
        // The LP fee is tracked per share, not as bin liquidity, and the
        // protocol's fee leaves the bin: what the bin keeps of its input is
        // the input less the whole fee.
        let kept = fill.amount_in - fill.fee;
        match quote.direction {
            Direction::XToY => {
                bin.amount_x = bin.amount_x.checked_add(kept).ok_or(Error::Arithmetic)?;
                bin.amount_y = bin
                    .amount_y
                    .checked_sub(fill.amount_out)
                    .ok_or(Error::Arithmetic)?;
            }
            Direction::YToX => {
                bin.amount_y = bin.amount_y.checked_add(kept).ok_or(Error::Arithmetic)?;
                bin.amount_x = bin
                    .amount_x
                    .checked_sub(fill.amount_out)
                    .ok_or(Error::Arithmetic)?;
            }
        }
    }
    pair.active_id = quote.end_bin_id;
    pair.v_parameters = quote.v_parameters;
    Ok(())
}

/// The bin array a Q64.64 price walk starts in, for callers that only hold
/// the pair: the active bin's.
pub fn active_bin_array(pair: &LbPair) -> i64 {
    bin_array_index(pair.active_id)
}

/// The bin arrays to read for swaps either way from the active bin: the
/// active one and `each_side` on each side.
pub fn bin_arrays_around(pair: &LbPair, each_side: i64) -> Vec<i64> {
    let active = active_bin_array(pair);
    (active - each_side..=active + each_side).collect()
}

/// A quote's bin array addresses, for its instruction.
pub fn bin_array_addresses(lb_pair: &Pubkey, quote: &Quote) -> Vec<Pubkey> {
    quote
        .bin_arrays
        .iter()
        .map(|index| super::ix::bin_array_address(lb_pair, *index))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dlmm::state::StaticParameters;

    fn pair(active_id: i32) -> LbPair {
        LbPair {
            parameters: StaticParameters {
                base_factor: 10_000,
                filter_period: 30,
                decay_period: 600,
                reduction_factor: 5_000,
                variable_fee_control: 40_000,
                max_volatility_accumulator: 350_000,
                min_bin_id: -443_636,
                max_bin_id: 443_636,
                protocol_share: 1_000,
                base_fee_power_factor: 0,
                function_type: 0,
                collect_fee_mode: 0,
            },
            v_parameters: VariableParameters {
                volatility_accumulator: 20_000,
                volatility_reference: 0,
                index_reference: active_id,
                last_update_timestamp: 1_000,
            },
            active_id,
            bin_step: 10,
            status: 0,
            activation_type: 0,
            token_x_mint: Pubkey::new_unique(),
            token_y_mint: Pubkey::new_unique(),
            reserve_x: Pubkey::new_unique(),
            reserve_y: Pubkey::new_unique(),
            oracle: Pubkey::new_unique(),
            bin_array_bitmap: [0; 16],
            activation_point: 0,
            token_mint_x_program_flag: 0,
            token_mint_y_program_flag: 0,
        }
    }

    /// Bins 0 to 69 at price 1.0, each holding `y` of Y and `x` of X.
    fn bins(lb_pair: Pubkey, x: u64, y: u64) -> Bins {
        let mut array = BinArray::empty(lb_pair, 0);
        for bin in &mut array.bins {
            *bin = Bin {
                amount_x: x,
                amount_y: y,
                price: 1 << 64,
                ..Bin::default()
            };
        }
        Bins {
            arrays: vec![array],
        }
    }

    #[test]
    fn references_keep_decay_or_reset_with_time() {
        let p = pair(35);
        // Within the filter period: kept.
        assert_eq!(update_references(&p, 1_010), p.v_parameters);
        // Before the decay period: the reference is the reduced accumulator.
        let decayed = update_references(&p, 1_100);
        assert_eq!(decayed.volatility_reference, 10_000);
        assert_eq!(decayed.index_reference, 35);
        // Past it: reset.
        assert_eq!(update_references(&p, 1_600).volatility_reference, 0);
    }

    #[test]
    fn the_fee_rate_is_base_plus_variable_capped_at_ten_percent() {
        let p = pair(35);
        assert_eq!(base_fee_rate(&p), 1_000_000, "10_000 * 10 * 10: 0.1%");
        // (20_000 * 10)^2 * 40_000 / 1e11 = 16_000.
        assert_eq!(variable_fee_rate(&p, 20_000), 16_000);
        assert_eq!(total_fee_rate(&p, 20_000), 1_016_000);
        assert_eq!(total_fee_rate(&p, u32::MAX), MAX_FEE_RATE);
    }

    #[test]
    fn a_swap_walks_bins_and_advances_where_it_ends() {
        let mut p = pair(35);
        let address = Pubkey::new_unique();
        let mut b = bins(address, 1_000, 1_000);
        let quote = quote_exact_in(
            &p,
            &b,
            Direction::XToY,
            2_500,
            &Transfers::default(),
            0,
            1_010,
        )
        .unwrap();
        assert_eq!(quote.fills.len(), 3, "two whole bins and part of a third");
        assert_eq!(quote.end_bin_id, 33);
        assert_eq!(quote.fills.iter().map(|f| f.amount_in).sum::<u64>(), 2_500);
        // A 1% fee on each side: the bins swap 2_475, the trader gets 99%.
        let fee = mtx_addon_kit::solana::token::TransferFee {
            epoch: 0,
            maximum_fee: u64::MAX,
            basis_points: 100,
        };
        let charged = Transfers {
            input: Some(fee),
            output: Some(fee),
        };
        let taxed = quote_exact_in(&p, &b, Direction::XToY, 2_500, &charged, 0, 1_010).unwrap();
        assert_eq!(taxed.amount_in_received, 2_475);
        assert_eq!(taxed.fills.iter().map(|f| f.amount_in).sum::<u64>(), 2_475);
        assert_eq!(
            taxed.amount_out,
            taxed.amount_out_sent - taxed.amount_out_sent.div_ceil(100)
        );
        advance(&mut p, &mut b, &quote).unwrap();
        assert_eq!(p.active_id, 33);
        let next = quote_exact_in(
            &p,
            &b,
            Direction::XToY,
            100,
            &Transfers::default(),
            0,
            1_010,
        )
        .unwrap();
        assert_eq!(
            next.fills[0].bin_id, 33,
            "the next swap starts where this one left"
        );
    }

    #[test]
    fn limit_orders_modes_and_missing_arrays_are_refused() {
        let p = pair(35);
        let address = Pubkey::new_unique();
        let mut b = bins(address, 1_000, 1_000);
        b.arrays[0].bins[35].open_order_amount = 1;
        assert_eq!(
            quote_exact_in(&p, &b, Direction::XToY, 10, &Transfers::default(), 0, 1_010),
            Err(Error::Unsupported),
            "a bin with limit orders"
        );
        let mut mode = pair(35);
        mode.parameters.collect_fee_mode = 1;
        assert_eq!(
            quote_exact_in(
                &mode,
                &bins(address, 1_000, 1_000),
                Direction::XToY,
                10,
                &Transfers::default(),
                0,
                1_010
            ),
            Err(Error::Unsupported)
        );
        // A walk past the arrays provided says which one it needed.
        assert_eq!(
            quote_exact_in(
                &p,
                &bins(address, 1_000, 1_000),
                Direction::XToY,
                1_000_000,
                &Transfers::default(),
                0,
                1_010
            ),
            Err(Error::MissingBinArray(-1))
        );
        let mut later = pair(35);
        later.activation_point = 100;
        assert_eq!(
            quote_exact_in(
                &later,
                &bins(address, 1_000, 1_000),
                Direction::XToY,
                10,
                &Transfers::default(),
                99,
                1_010
            ),
            Err(Error::Inactive)
        );
    }
}
