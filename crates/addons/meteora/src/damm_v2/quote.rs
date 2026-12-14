use mtx_addon_kit::solana::wide::U256;

use super::{CollectFee, Error, Pool, fee};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    AToB,
    BToA,
}
impl Direction {
    pub fn input_index(self) -> usize {
        match self {
            Self::AToB => 0,
            Self::BToA => 1,
        }
    }
    pub fn output_index(self) -> usize {
        1 - self.input_index()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quote {
    pub amount_in: u64,
    pub amount_out: u64,
    /// In the input mint for B-to-A OnlyB/Compounding; output mint otherwise.
    pub trading_fee: u64,
    pub fee_on_input: bool,
    pub fee_numerator: u64,
}
/// Pure local quote. The snapshot layer also checks mint behavior and vault liquidity.
pub fn quote_exact_in(
    pool: &Pool,
    direction: Direction,
    amount_in: u64,
    slot: u64,
    timestamp_s: u64,
) -> Result<Quote, Error> {
    if amount_in == 0 {
        return Err(Error::Limit);
    }
    let point = pool.current_point(slot, timestamp_s)?;
    let numerator = pool.fees.numerator(pool, point)?;
    let fee_on_input = pool.collect_fee != CollectFee::Output && direction == Direction::BToA;
    let (net_in, input_fee) = if fee_on_input {
        fee::subtract(amount_in, numerator)?
    } else {
        (amount_in, 0)
    };
    let gross_out = match pool.collect_fee {
        CollectFee::Compounding => constant_product(pool, direction, net_in)?,
        CollectFee::Output | CollectFee::TokenB => concentrated(pool, direction, net_in)?,
    };
    let (amount_out, output_fee) = if fee_on_input {
        (gross_out, 0)
    } else {
        fee::subtract(gross_out, numerator)?
    };
    if amount_out == 0 {
        return Err(Error::Liquidity);
    }
    let trading_fee = input_fee.checked_add(output_fee).ok_or(Error::Arithmetic)?;
    assert!(amount_out <= gross_out);
    assert!(numerator < fee::DENOMINATOR);
    Ok(Quote {
        amount_in,
        amount_out,
        trading_fee,
        fee_on_input,
        fee_numerator: numerator,
    })
}
fn constant_product(pool: &Pool, direction: Direction, amount: u64) -> Result<u64, Error> {
    let input = pool.reserves[direction.input_index()];
    let output = pool.reserves[direction.output_index()];
    if input == 0 || output == 0 {
        return Err(Error::Liquidity);
    }
    let divisor = input.checked_add(amount).ok_or(Error::Arithmetic)?;
    u64::try_from(u128::from(output) * u128::from(amount) / u128::from(divisor))
        .map_err(|_| Error::Arithmetic)
}
fn concentrated(pool: &Pool, direction: Direction, amount: u64) -> Result<u64, Error> {
    let price = pool.sqrt_price;
    let liquidity = pool.liquidity;
    let next = next_sqrt_price(pool, direction, amount)?;
    let result = match direction {
        Direction::AToB => U256::mul_u128(liquidity, price - next).shr(128),
        Direction::BToA => U256::mul_u128(liquidity, next - price)
            .div_round(U256::mul_u128(price, next), false)
            .ok_or(Error::Arithmetic)?,
    };
    result.to_u64().ok_or(Error::Arithmetic)
}
/// Where a concentrated pool's price ends after `amount` net of fees goes
/// in: the program's own rounding, which favours the pool.
fn next_sqrt_price(pool: &Pool, direction: Direction, amount: u64) -> Result<u128, Error> {
    let price = pool.sqrt_price;
    let liquidity = pool.liquidity;
    let next = match direction {
        Direction::AToB => {
            let denominator = U256::mul_u128(u128::from(amount), price)
                .checked_add(U256::from_u128(liquidity))
                .ok_or(Error::Arithmetic)?;
            U256::mul_u128(liquidity, price)
                .div_round(denominator, true)
                .and_then(U256::to_u128)
                .ok_or(Error::Arithmetic)?
        }
        Direction::BToA => {
            let delta = U256::from_u64(amount)
                .shl(128)
                .div_round(U256::from_u128(liquidity), false)
                .and_then(U256::to_u128)
                .ok_or(Error::Arithmetic)?;
            price.checked_add(delta).ok_or(Error::Arithmetic)?
        }
    };
    if next < pool.sqrt_min || next > pool.sqrt_max {
        return Err(Error::Liquidity);
    }
    Ok(next)
}
/// `pool` once `quote`, an exact-in quote on it, has executed: a
/// concentrated pool's price moves to where the swap ends. For predicting
/// the next swap in the same block only: fee accrual and the dynamic fee's
/// volatility tracker are not advanced, and a compounding pool, whose
/// reserves the fee split also moves, is refused.
pub fn advance(pool: &mut Pool, direction: Direction, quote: &Quote) -> Result<(), Error> {
    if pool.collect_fee == CollectFee::Compounding {
        return Err(Error::Unsupported);
    }
    let net_in = if quote.fee_on_input {
        quote
            .amount_in
            .checked_sub(quote.trading_fee)
            .ok_or(Error::Arithmetic)?
    } else {
        quote.amount_in
    };
    let next = next_sqrt_price(pool, direction, net_in)?;
    match direction {
        Direction::AToB => assert!(next <= pool.sqrt_price, "paying A lowers the price"),
        Direction::BToA => assert!(next >= pool.sqrt_price, "paying B raises the price"),
    }
    pool.sqrt_price = next;
    Ok(())
}
