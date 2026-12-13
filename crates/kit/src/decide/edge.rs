//! The edge: where the host's floats become exact units and back. Every
//! conversion names its rounding, and the callers round toward the mandate:
//! a cap or a drawdown limit down, what rests or what was lost up. A value
//! that isn't a finite number in range refuses the step rather than
//! guessing.

use super::units::{FinePrice, Fraction, Money, OutOfRange, Pnl, Position, Price, Size};

/// How far a position read in base units may be from a whole number of
/// lots and still be that number, relative to its size: the host's
/// conversion to base units rounds by a few units in the last place.
const WHOLE_LOTS_TOLERANCE_RELATIVE: f64 = 1e-12;

/// The same, at least, for a small position.
const WHOLE_LOTS_TOLERANCE_MIN: f64 = 1e-6;

/// A venue's units: how many lots, ticks and atoms make one base unit, one
/// quote unit of price per base unit, and one quote unit of money.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scale {
    lots_per_base: f64,
    ticks_per_quote: f64,
    atoms_per_quote: f64,
}

/// The pools' units, the most general: what a market built in a test has.
impl Default for Scale {
    fn default() -> Self {
        Scale::POOL
    }
}

/// Size or ticks printed in the venue's own units, for a log line.
struct Shown {
    value: f64,
    decimals: usize,
    dollars: bool,
}

impl std::fmt::Display for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sign = if self.dollars { "$" } else { "" };
        write!(f, "{sign}{:.*}", self.decimals, self.value)
    }
}

/// The decimals that show one step of a unit: three for lots of a
/// thousandth, two for ticks of a cent.
fn decimals_of(steps_per_unit: f64) -> usize {
    // A scale is at most a billion steps a unit: nine decimals.
    (steps_per_unit.log10().ceil().max(0.0) as usize).min(9)
}

/// Why a host value has no exact unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeError {
    NotFinite,
    Negative,
    OutOfRange,
    /// A position that isn't a whole number of lots.
    NotWhole,
    /// The session's metadata names no units for its market.
    NoScale,
    /// A name (a venue, a request for a quote) the session doesn't know.
    Unknown,
}

impl std::fmt::Display for EdgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for EdgeError {}

impl From<OutOfRange> for EdgeError {
    fn from(_: OutOfRange) -> Self {
        EdgeError::OutOfRange
    }
}

/// Which way a conversion rounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rounding {
    Down,
    Up,
    Nearest,
}

/// Phoenix settles in USDC, whose smallest unit is a micro-USD.
#[cfg(feature = "venue")]
const MICRO_USD_PER_USD: f64 = 1_000_000.0;

impl Scale {
    /// The units of a venue that publishes none of its own (a pool, a
    /// lending reserve, a spot book read in base units): a billionth of the
    /// base asset per lot, which is exact for every SPL token (at most nine
    /// decimals); a billionth of the quote asset per tick, fine enough for
    /// a small-cap token's price; and a billionth of the quote asset per
    /// atom.
    pub const POOL: Scale = Scale {
        lots_per_base: 1e9,
        ticks_per_quote: 1e9,
        atoms_per_quote: 1e9,
    };

    /// A scale from the venue's units, each finite and above zero: for
    /// Phoenix, `10^base_lots_decimals` lots per base unit.
    pub fn new(
        lots_per_base: f64,
        ticks_per_quote: f64,
        atoms_per_quote: f64,
    ) -> Result<Scale, EdgeError> {
        for factor in [lots_per_base, ticks_per_quote, atoms_per_quote] {
            if !factor.is_finite() {
                return Err(EdgeError::NotFinite);
            }
            if factor <= 0.0 {
                return Err(EdgeError::OutOfRange);
            }
        }
        Ok(Scale {
            lots_per_base,
            ticks_per_quote,
            atoms_per_quote,
        })
    }

    /// The units of the Phoenix perp `symbol`, from the venue's metadata
    /// (its `/exchange` response): lots of `10^-base_lots_decimals` base
    /// units, its tick size, and micro-USD.
    #[cfg(feature = "venue")]
    pub fn phoenix(exchange: &str, symbol: &str) -> Result<Scale, EdgeError> {
        let venue =
            crate::venue::PhoenixVenue::from_json(exchange).map_err(|_| EdgeError::NoScale)?;
        let market = venue.market(symbol).map_err(|_| EdgeError::NoScale)?;
        let lots_per_base = 10f64.powi(i32::from(market.base_lots_decimals));
        let quote_per_tick = crate::venue::ticks_to_usd(market, 1);
        Scale::new(lots_per_base, 1.0 / quote_per_tick, MICRO_USD_PER_USD)
    }

    /// Without the venue's decoding there is no metadata to read a scale
    /// from: give one with [`Decided::with_scale`](super::Decided::with_scale).
    #[cfg(not(feature = "venue"))]
    pub fn phoenix(_exchange: &str, _symbol: &str) -> Result<Scale, EdgeError> {
        Err(EdgeError::NoScale)
    }

    /// Size in base units, for a log line.
    pub fn show(&self, lots: Size) -> impl std::fmt::Display {
        Shown {
            value: self.base(lots),
            decimals: decimals_of(self.lots_per_base),
            dollars: false,
        }
    }

    /// A price in quote units, for a log line.
    pub fn show_price(&self, ticks: Price) -> impl std::fmt::Display {
        Shown {
            value: self.price(ticks),
            decimals: decimals_of(self.ticks_per_quote),
            dollars: true,
        }
    }

    /// Money in quote units, for a log line.
    pub fn show_money(&self, money: Money) -> impl std::fmt::Display {
        Shown {
            value: self.quote(money),
            decimals: decimals_of(self.atoms_per_quote).min(2),
            dollars: true,
        }
    }

    /// Size for base units written in the strategy (a size, a threshold),
    /// rounded down; a value that isn't a finite number at least zero is
    /// none, and one past what lots count is the most.
    pub fn units(&self, base: f64) -> Size {
        match self.lots(base, Rounding::Down) {
            Ok(lots) => lots,
            Err(EdgeError::OutOfRange) => Size::MAX,
            Err(_) => Size::ZERO,
        }
    }

    /// Price for a price written in the strategy, to the nearest tick; a
    /// value that isn't a finite number at least zero is none, and one past
    /// what ticks count is the most.
    pub fn at_price(&self, price: f64) -> Price {
        match self.ticks(price) {
            Ok(ticks) => ticks,
            Err(EdgeError::OutOfRange) => Price::MAX,
            Err(_) => Price::ZERO,
        }
    }

    /// Base units for lots, as the venue reads them back: dividing, so the
    /// venue's rounding to lots recovers the count exactly.
    pub fn base(&self, lots: Size) -> f64 {
        lots.get() as f64 / self.lots_per_base
    }

    /// The price, in quote units per base unit, of `ticks`.
    pub fn price(&self, ticks: Price) -> f64 {
        ticks.get() as f64 / self.ticks_per_quote
    }

    /// Money in quote units for atoms.
    pub fn quote(&self, atoms: Money) -> f64 {
        atoms.get() as f64 / self.atoms_per_quote
    }

    /// Size for base units, rounded as asked: a strategy's own parameters,
    /// written in base units, converted once in `init`.
    pub fn lots(&self, base: f64, rounding: Rounding) -> Result<Size, EdgeError> {
        Ok(Size::new(scaled(base, self.lots_per_base, rounding)?)?)
    }

    /// A price to the nearest tick: a venue's prices are whole ticks, and a
    /// mark between two is information, not a limit.
    pub fn ticks(&self, price: f64) -> Result<Price, EdgeError> {
        Ok(Price::new(scaled(
            price,
            self.ticks_per_quote,
            Rounding::Nearest,
        )?)?)
    }

    /// A price finer than a tick, rounded to the nearest of its fixed-point
    /// steps.
    pub fn fine_price(&self, price: f64) -> Result<FinePrice, EdgeError> {
        let ticks = price * self.ticks_per_quote;
        if !ticks.is_finite() {
            return Err(EdgeError::NotFinite);
        }
        if ticks < 0.0 {
            return Err(EdgeError::Negative);
        }
        let bits = (ticks * (1u64 << super::units::FINE_BITS) as f64).round();
        // 2^120 is exact in f64; the bound is far below it.
        if bits >= 1.329_227_995_784_916e36 {
            return Err(EdgeError::OutOfRange);
        }
        Ok(FinePrice::from_bits(bits as u128)?)
    }

    /// Atoms for quote units, rounded as asked.
    pub fn atoms(&self, quote: f64, rounding: Rounding) -> Result<Money, EdgeError> {
        Ok(Money::new(scaled(quote, self.atoms_per_quote, rounding)?)?)
    }

    /// A position: whole lots, up to the host's rounding.
    pub fn position(&self, base: f64) -> Result<Position, EdgeError> {
        let lots = base * self.lots_per_base;
        if !lots.is_finite() {
            return Err(EdgeError::NotFinite);
        }
        let whole = lots.round();
        let tolerance = (lots.abs() * WHOLE_LOTS_TOLERANCE_RELATIVE).max(WHOLE_LOTS_TOLERANCE_MIN);
        if (lots - whole).abs() > tolerance {
            return Err(EdgeError::NotWhole);
        }
        Ok(Position::new(whole_to_i64(whole)?)?)
    }

    pub(crate) fn signed_atoms(&self, quote: f64) -> Result<Pnl, EdgeError> {
        let magnitude = scaled(quote.abs(), self.atoms_per_quote, Rounding::Nearest)?;
        let signed = i64::try_from(magnitude).map_err(|_| EdgeError::OutOfRange)?;
        Ok(Pnl::new(if quote < 0.0 { -signed } else { signed })?)
    }
}

/// A ratio as a [`Fraction`], rounded down.
pub(crate) fn fraction_floor(ratio: f64) -> Result<Fraction, EdgeError> {
    let bits = scaled(
        ratio,
        (1u64 << super::units::FRACTION_BITS) as f64,
        Rounding::Down,
    )?;
    Ok(Fraction::from_bits(bits))
}

/// `value · factor`, rounded as asked, as a count: refused if it isn't a
/// finite number at least zero that fits a `u64`.
pub(crate) fn scaled(value: f64, factor: f64, rounding: Rounding) -> Result<u64, EdgeError> {
    let product = value * factor;
    if !product.is_finite() {
        return Err(EdgeError::NotFinite);
    }
    if product < 0.0 {
        return Err(EdgeError::Negative);
    }
    let rounded = match rounding {
        Rounding::Down => product.floor(),
        Rounding::Up => product.ceil(),
        Rounding::Nearest => product.round(),
    };
    // 2^64 is exact in f64; anything at or past it doesn't fit.
    if rounded >= 18_446_744_073_709_551_616.0 {
        return Err(EdgeError::OutOfRange);
    }
    Ok(rounded as u64)
}

fn whole_to_i64(whole: f64) -> Result<i64, EdgeError> {
    // 2^63 is exact in f64; the range is [-2^63, 2^63).
    if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&whole) {
        return Err(EdgeError::OutOfRange);
    }
    Ok(whole as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scale() -> Scale {
        // Size of a thousandth, ticks of a cent, micro-USD.
        Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap()
    }

    #[test]
    fn conversions_round_as_asked() {
        let scale = scale();
        assert_eq!(scale.lots(1.6625, Rounding::Down).unwrap().get(), 1_662);
        assert_eq!(scale.lots(0.0001, Rounding::Up).unwrap().get(), 1);
        assert_eq!(
            scale.atoms(10.0000005, Rounding::Down).unwrap().get(),
            10_000_000
        );
        assert_eq!(scale.ticks(143.114).unwrap().get(), 14_311);
        assert_eq!(fraction_floor(1.5).unwrap(), Fraction::from_bits(3 << 31));
    }

    #[test]
    fn a_value_that_isnt_a_number_is_refused() {
        let scale = scale();
        assert_eq!(scale.ticks(f64::NAN), Err(EdgeError::NotFinite));
        assert_eq!(scale.lots(-1.0, Rounding::Down), Err(EdgeError::Negative));
        assert_eq!(scale.lots(1e30, Rounding::Down), Err(EdgeError::OutOfRange));
        assert_eq!(scale.position(0.0015), Err(EdgeError::NotWhole));
    }

    #[test]
    fn lots_round_trip_through_base_units() {
        for scale in [scale(), Scale::POOL] {
            for count in [0, 1, 1_662, 123_456_789, 987_654_321_012_345] {
                let lots = Size::new(count).unwrap();
                assert_eq!(
                    scale.position(scale.base(lots)).unwrap().get(),
                    count as i64
                );
            }
        }
        assert_eq!(scale().position(-1.5).unwrap().get(), -1_500);
    }

    #[test]
    fn a_scale_needs_positive_factors() {
        assert_eq!(Scale::new(0.0, 1.0, 1.0), Err(EdgeError::OutOfRange));
        assert_eq!(
            Scale::new(f64::INFINITY, 1.0, 1.0),
            Err(EdgeError::NotFinite)
        );
    }
}
