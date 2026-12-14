use mtx_addon_kit::solana::wide::U256;

use super::{
    Error, Pool,
    state::{u16_at, u32_at, u64_at, u128_at},
};
/// DAMM v2 fees use billionths, not basis points.
pub(super) const DENOMINATOR: u64 = 1_000_000_000;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    TimeLinear,
    TimeExponential,
    Flat,
    PriceLinear,
    PriceExponential,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fees {
    mode: Mode,
    cliff: u64,
    periods: u16,
    frequency: u64,
    reduction: u64,
    price_step: u32,
    expiry: u32,
    initial_price: u128,
    dynamic: bool,
    bin_step: u16,
    variable_control: u32,
    volatility: u128,
}
impl Fees {
    pub(super) fn decode(b: &[u8]) -> Result<Self, Error> {
        assert_eq!(b.len(), 160);
        let mode = match b[8] {
            0 => Mode::TimeLinear,
            1 => Mode::TimeExponential,
            2 => Mode::Flat,
            3 => Mode::PriceLinear,
            4 => Mode::PriceExponential,
            _ => return Err(Error::Unsupported),
        };
        if b[48] > 1 || b[40] > 100 || b[42] > 100 || u16_at(b, 46) > 10_000 {
            return Err(Error::Unsupported);
        }
        Ok(Self {
            mode,
            cliff: u64_at(b, 0),
            periods: u16_at(b, 14),
            frequency: u64_at(b, 16),
            reduction: u64_at(b, 24),
            price_step: u32_at(b, 16),
            expiry: u32_at(b, 20),
            initial_price: u128_at(b, 144),
            dynamic: b[48] == 1,
            bin_step: u16_at(b, 64),
            variable_control: u32_at(b, 60),
            volatility: u128_at(b, 112),
        })
    }
    pub(super) fn numerator(&self, pool: &Pool, point: u64) -> Result<u64, Error> {
        let period = self.period(pool, point)?;
        let base = match self.mode {
            Mode::Flat => self.cliff,
            Mode::TimeLinear | Mode::PriceLinear => self
                .reduction
                .checked_mul(period)
                .and_then(|v| self.cliff.checked_sub(v))
                .ok_or(Error::Arithmetic)?,
            Mode::TimeExponential | Mode::PriceExponential => {
                decay(self.cliff, self.reduction, period)?
            }
        };
        let dynamic = if self.dynamic {
            self.volatility
                .checked_mul(u128::from(self.bin_step))
                .and_then(|v| v.checked_mul(v))
                .and_then(|v| v.checked_mul(u128::from(self.variable_control)))
                .and_then(|v| v.checked_add(99_999_999_999))
                .ok_or(Error::Arithmetic)?
                / 100_000_000_000
        } else {
            0
        };
        let total = u128::from(base)
            .checked_add(dynamic)
            .ok_or(Error::Arithmetic)?;
        // The program casts before capping; do not accept its overflow cases.
        let total = u64::try_from(total).map_err(|_| Error::Arithmetic)?;
        let cap = match pool.fee_version {
            0 => 500_000_000,
            1 => 990_000_000,
            _ => return Err(Error::Unsupported),
        };
        Ok(total.min(cap))
    }
    fn period(&self, pool: &Pool, point: u64) -> Result<u64, Error> {
        let count = u64::from(self.periods);
        match self.mode {
            Mode::Flat => Ok(0),
            Mode::TimeLinear | Mode::TimeExponential => {
                if self.frequency == 0 {
                    return Ok(0);
                }
                Ok(((point - pool.activation_point) / self.frequency).min(count))
            }
            Mode::PriceLinear | Mode::PriceExponential => {
                let expiry = pool
                    .activation_point
                    .checked_add(u64::from(self.expiry))
                    .ok_or(Error::Arithmetic)?;
                if point > expiry {
                    return Ok(count);
                }
                if pool.sqrt_price <= self.initial_price {
                    return Ok(0);
                }
                if self.initial_price == 0 || self.price_step == 0 {
                    return Err(Error::Arithmetic);
                }
                let periods = U256::mul_u128(pool.sqrt_price - self.initial_price, 10_000)
                    .div_round(U256::from_u128(self.initial_price), false)
                    .ok_or(Error::Arithmetic)?
                    .div_round(U256::from_u64(u64::from(self.price_step)), false)
                    .ok_or(Error::Arithmetic)?;
                Ok(periods.to_u64().unwrap_or(u64::MAX).min(count))
            }
        }
    }
}
fn decay(cliff: u64, reduction: u64, period: u64) -> Result<u64, Error> {
    if reduction == 0 || period == 0 {
        return Ok(cliff);
    }
    let one = 1u128 << 64;
    let delta = (u128::from(reduction) << 64) / 10_000;
    let mut base = one.checked_sub(delta).ok_or(Error::Arithmetic)?;
    let mut result = one;
    // The on-chain exponent is u16. Sixteen bounded squarings suffice.
    if period > u64::from(u16::MAX) {
        return Err(Error::Arithmetic);
    }
    for bit in 0..16 {
        if period & (1 << bit) != 0 {
            result = result.checked_mul(base).ok_or(Error::Arithmetic)? >> 64;
        }
        if bit < 15 {
            base = base.checked_mul(base).ok_or(Error::Arithmetic)? >> 64;
        }
    }
    if result == 0 {
        return Err(Error::Arithmetic);
    }
    u64::try_from(
        result
            .checked_mul(u128::from(cliff))
            .ok_or(Error::Arithmetic)?
            >> 64,
    )
    .map_err(|_| Error::Arithmetic)
}
pub(super) fn subtract(amount: u64, numerator: u64) -> Result<(u64, u64), Error> {
    let fee = u64::try_from(
        (u128::from(amount) * u128::from(numerator)).div_ceil(u128::from(DENOMINATOR)),
    )
    .map_err(|_| Error::Arithmetic)?;
    Ok((amount.checked_sub(fee).ok_or(Error::Arithmetic)?, fee))
}
