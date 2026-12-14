//! Exact-output inverse math from the pinned DAMM v2 liquidity handlers.
use mtx_addon_kit::solana::wide::U256;

use super::{CollectFee, Direction, Error, Pool, Quote, fee};

pub fn quote_exact_out(
    pool: &Pool,
    direction: Direction,
    amount_out: u64,
    slot: u64,
    timestamp_s: u64,
) -> Result<Quote, Error> {
    if amount_out == 0 {
        return Err(Error::Limit);
    }
    let point = pool.current_point(slot, timestamp_s)?;
    let numerator = pool.fees.numerator(pool, point)?;
    let fee_on_input = pool.collect_fee != CollectFee::Output && direction == Direction::BToA;
    let gross_out = if fee_on_input {
        amount_out
    } else {
        include_fee(amount_out, numerator)?
    };
    let net_input = match pool.collect_fee {
        CollectFee::Compounding => {
            let input = pool.reserves[direction.input_index()];
            let remaining = pool.reserves[direction.output_index()]
                .checked_sub(gross_out)
                .ok_or(Error::Liquidity)?;
            if input == 0 || remaining == 0 {
                return Err(Error::Liquidity);
            }
            u64::try_from(
                (u128::from(input) * u128::from(gross_out)).div_ceil(u128::from(remaining)),
            )
            .map_err(|_| Error::Arithmetic)?
        }
        CollectFee::Output | CollectFee::TokenB => concentrated(pool, direction, gross_out)?,
    };
    let amount_in = if fee_on_input {
        include_fee(net_input, numerator)?
    } else {
        net_input
    };
    let trading_fee = if fee_on_input {
        amount_in - net_input
    } else {
        gross_out - amount_out
    };
    if amount_in == 0 {
        return Err(Error::Liquidity);
    }
    assert!(amount_in >= net_input);
    Ok(Quote {
        amount_in,
        amount_out,
        trading_fee,
        fee_on_input,
        fee_numerator: numerator,
    })
}

fn include_fee(net: u64, numerator: u64) -> Result<u64, Error> {
    let divisor = fee::DENOMINATOR
        .checked_sub(numerator)
        .filter(|value| *value > 0)
        .ok_or(Error::Arithmetic)?;
    u64::try_from((u128::from(net) * u128::from(fee::DENOMINATOR)).div_ceil(u128::from(divisor)))
        .map_err(|_| Error::Arithmetic)
}

fn concentrated(pool: &Pool, direction: Direction, output: u64) -> Result<u64, Error> {
    let price = pool.sqrt_price;
    let liquidity = pool.liquidity;
    let next = match direction {
        Direction::AToB => {
            let delta = U256::from_u64(output)
                .shl(128)
                .div_round(U256::from_u128(liquidity), true)
                .and_then(U256::to_u128)
                .ok_or(Error::Arithmetic)?;
            price.checked_sub(delta).ok_or(Error::Liquidity)?
        }
        Direction::BToA => {
            let consumed = U256::mul_u128(u128::from(output), price)
                .to_u128()
                .ok_or(Error::Liquidity)?;
            let divisor = liquidity
                .checked_sub(consumed)
                .filter(|value| *value > 0)
                .ok_or(Error::Liquidity)?;
            U256::mul_u128(liquidity, price)
                .div_round(U256::from_u128(divisor), true)
                .and_then(U256::to_u128)
                .ok_or(Error::Arithmetic)?
        }
    };
    if next < pool.sqrt_min || next > pool.sqrt_max || next == 0 {
        return Err(Error::Liquidity);
    }
    let input = match direction {
        Direction::AToB => U256::mul_u128(liquidity, price - next)
            .div_round(U256::mul_u128(price, next), true)
            .ok_or(Error::Arithmetic)?,
        Direction::BToA => U256::mul_u128(liquidity, next - price)
            .div_round(U256::from_u128(1).shl(128), true)
            .ok_or(Error::Arithmetic)?,
    };
    input.to_u64().ok_or(Error::Arithmetic)
}
