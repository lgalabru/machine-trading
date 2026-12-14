//! Exact units: every quantity a decision reads or writes is a whole number
//! of the venue's smallest step, in a type of its own.
//!
//! - [`Size`]: a base quantity, never negative (an order's size, a cap).
//! - [`Position`]: a position, positive long.
//! - [`Price`]: a price.
//! - [`Money`] and [`Pnl`]: money, in the quote asset's
//!   smallest unit (a micro-USD for USDC).
//! - [`Bps`]: a share, in basis points.
//!
//! Each value is bounded by construction ([`SIZE_MAX`], [`PRICE_MAX`],
//! [`MONEY_MAX`], [`BPS_MAX`]), so every sum the kit makes of a few of them
//! fits in an `i128` and nothing overflows. Mixing them is a type error;
//! there is no conversion from `f64` here: [`Scale`](super::Scale) does that
//! at the edge, naming its rounding.

/// The largest count of lots: 2^62, so that a sum of three, signed, fits an
/// `i128` with room to spare and a position still fits an `i64`. A billion
/// base units at a million lots each is 2^50, far inside it.
pub const SIZE_MAX: u64 = 1 << 62;

/// The largest price in ticks: 2^56. A pool's tick is a billionth of the
/// quote asset, which puts the most at 72 million per base unit; a tick
/// times [`BPS_MAX`] plus ten thousand still fits a `u128` with room.
pub const PRICE_MAX: u64 = 1 << 56;

/// The largest amount of money in atoms: 2^62, about 4.6 trillion dollars
/// in micro-USD.
pub const MONEY_MAX: u64 = 1 << 62;

/// A whole share, in basis points.
pub const BPS_MAX: u16 = 10_000;

/// A value outside its unit's range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutOfRange;

impl std::fmt::Display for OutOfRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a value outside its unit's range")
    }
}

impl std::error::Error for OutOfRange {}

/// An unsigned unit: a `u64` from zero to `$max`.
macro_rules! unsigned_unit {
    ($(#[$doc:meta])* $name:ident, $max:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(u64);

        impl $name {
            pub const ZERO: $name = $name(0);
            pub const MAX: $name = $name($max);

            /// `value`, if it is within the unit's range.
            pub const fn new(value: u64) -> Result<$name, OutOfRange> {
                if value <= $max { Ok($name(value)) } else { Err(OutOfRange) }
            }

            pub const fn get(self) -> u64 {
                self.0
            }

            pub const fn is_zero(self) -> bool {
                self.0 == 0
            }

            /// The sum, if it is within range.
            pub fn checked_add(self, other: $name) -> Option<$name> {
                $name::new(self.0.checked_add(other.0)?).ok()
            }

            /// The difference, or zero below it.
            pub fn saturating_sub(self, other: $name) -> $name {
                $name(self.0.saturating_sub(other.0))
            }
        }

        #[cfg(kani)]
        impl kani::Arbitrary for $name {
            fn any() -> Self {
                let value: u64 = kani::any();
                kani::assume(value <= $max);
                $name(value)
            }
        }
    };
}

/// A signed unit: an `i64` from minus `$max` to `$max`.
macro_rules! signed_unit {
    ($(#[$doc:meta])* $name:ident, $magnitude:ident, $max:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(i64);

        impl $name {
            pub const ZERO: $name = $name(0);

            /// `value`, if its magnitude is within the unit's range.
            pub const fn new(value: i64) -> Result<$name, OutOfRange> {
                if value.unsigned_abs() <= $max { Ok($name(value)) } else { Err(OutOfRange) }
            }

            pub const fn get(self) -> i64 {
                self.0
            }

            /// How far from zero.
            pub const fn magnitude(self) -> $magnitude {
                // Within range by construction.
                $magnitude(self.0.unsigned_abs())
            }

        }

        #[cfg(kani)]
        impl kani::Arbitrary for $name {
            fn any() -> Self {
                let value: i64 = kani::any();
                kani::assume(value.unsigned_abs() <= $max);
                $name(value)
            }
        }
    };
}

unsigned_unit!(
    /// A base quantity in the venue's lots, never negative.
    Size,
    SIZE_MAX
);
unsigned_unit!(
    /// A price in the venue's ticks.
    Price,
    PRICE_MAX
);
unsigned_unit!(
    /// Money in the quote asset's smallest unit.
    Money,
    MONEY_MAX
);
signed_unit!(
    /// A position in lots: positive is long.
    Position,
    Size,
    SIZE_MAX
);
signed_unit!(
    /// Money that can be lost: a profit and loss, in atoms.
    Pnl,
    Money,
    MONEY_MAX
);

/// A long position of these lots: `sheet.target(cap.half())` goes long half
/// the cap.
impl From<Size> for Position {
    fn from(lots: Size) -> Position {
        Position::long(lots)
    }
}

impl Size {
    /// Half, rounded down.
    pub fn half(self) -> Size {
        self.div_floor(2)
    }

    /// This many lots split `parts` ways, rounded down: half a cap is
    /// `cap.div_floor(2)`.
    pub fn div_floor(self, parts: u64) -> Size {
        assert!(parts > 0, "a split is into at least one part");
        Size(self.0 / parts)
    }

    pub(crate) fn wide(self) -> i128 {
        self.0 as i128
    }

    /// Size from a wide intermediate: zero below zero, the most above it.
    pub(crate) fn clamped(value: i128) -> Size {
        Size(clamp(value, SIZE_MAX))
    }
}

impl Position {
    /// No position: what a target to close is.
    pub const FLAT: Position = Position::ZERO;

    /// A long position of `lots`.
    pub const fn long(lots: Size) -> Position {
        // Size and Position share their bound, so it fits.
        Position(lots.0 as i64)
    }

    /// A short position of `lots`.
    pub const fn short(lots: Size) -> Position {
        Position(-(lots.0 as i64))
    }

    pub(crate) fn wide(self) -> i128 {
        self.0 as i128
    }
}

/// `value` within `[0, max]`.
fn clamp(value: i128, max: u64) -> u64 {
    if value <= 0 {
        return 0;
    }
    if value >= max as i128 {
        return max;
    }
    value as u64
}

/// An amount of a token in its smallest unit: any `u64`, as the token
/// program counts it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct TokenAmount(u64);

impl TokenAmount {
    pub const ZERO: TokenAmount = TokenAmount(0);

    /// Every `u64` is an amount; `Result` keeps the units' one way to build.
    pub const fn new(value: u64) -> Result<TokenAmount, OutOfRange> {
        Ok(TokenAmount(value))
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// A non-negative ratio in Q32.32 fixed point: `bits / 2^32`. Its scale is
/// a power of two, so taking a fraction of an amount is a multiply and a
/// shift, which is exact to reason about and cheap for a proof (a decimal
/// scale needs a divider). Every product names its rounding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Fraction(u64);

/// The number of fractional bits in a [`Fraction`].
pub const FRACTION_BITS: u32 = 32;

impl Fraction {
    pub const ZERO: Fraction = Fraction(0);
    pub const ONE: Fraction = Fraction(1 << FRACTION_BITS);

    /// A fraction from its raw bits.
    pub const fn from_bits(bits: u64) -> Fraction {
        Fraction(bits)
    }

    pub const fn bits(self) -> u64 {
        self.0
    }

    /// `numerator / denominator`, rounded down; `None` for a zero
    /// denominator or a ratio of 2^32 or more.
    pub fn ratio_floor(numerator: u64, denominator: u64) -> Option<Fraction> {
        if denominator == 0 {
            return None;
        }
        let bits = ((numerator as u128) << FRACTION_BITS) / denominator as u128;
        u64::try_from(bits).ok().map(Fraction)
    }

    /// This fraction of `lots`, rounded down.
    pub fn of_lots_floor(self, lots: Size) -> Size {
        Size::clamped(((self.0 as u128 * lots.0 as u128) >> FRACTION_BITS) as i128)
    }

    /// This fraction of `lots`, rounded up.
    pub fn of_lots_ceil(self, lots: Size) -> Size {
        let product = self.0 as u128 * lots.0 as u128;
        let whole = product >> FRACTION_BITS;
        let rounded = if product & ((1 << FRACTION_BITS) - 1) == 0 {
            whole
        } else {
            whole + 1
        };
        Size::clamped(rounded.min(SIZE_MAX as u128) as i128)
    }

    /// Whether it is below one: a health below one is liquidatable.
    pub fn is_below_one(self) -> bool {
        self < Fraction::ONE
    }
}

/// A price finer than the venue's tick: ticks in Q96.32 fixed point. For
/// prices that are information rather than orders (a mark, an oracle, an
/// index), which a strategy compares in basis points and which rounding to
/// whole ticks would move by up to half a tick.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FinePrice(u128);

/// The fractional bits of a [`FinePrice`].
pub const FINE_BITS: u32 = 32;

impl FinePrice {
    /// A price from its raw bits, if it is within [`PRICE_MAX`] ticks.
    pub fn from_bits(bits: u128) -> Result<FinePrice, OutOfRange> {
        if bits <= (PRICE_MAX as u128) << FINE_BITS {
            Ok(FinePrice(bits))
        } else {
            Err(OutOfRange)
        }
    }

    pub const fn bits(self) -> u128 {
        self.0
    }

    /// The whole ticks at or below it.
    pub fn floor(self) -> Price {
        Price((self.0 >> FINE_BITS) as u64)
    }

    /// The whole ticks at or above it.
    pub fn ceil(self) -> Price {
        let whole = self.0 >> FINE_BITS;
        let fraction = self.0 & ((1u128 << FINE_BITS) - 1);
        Price::clamped(if fraction == 0 { whole } else { whole + 1 })
    }

    /// How far `self` is above `other`, in basis points, rounded toward
    /// zero; negative below. `None` against a zero price.
    pub fn bps_from(self, other: FinePrice) -> Option<i64> {
        if other.0 == 0 {
            return None;
        }
        let difference = self.0 as i128 - other.0 as i128;
        let bps = difference * BPS_MAX as i128 / other.0 as i128;
        i64::try_from(bps).ok()
    }
}

impl From<Price> for FinePrice {
    fn from(ticks: Price) -> Self {
        FinePrice((ticks.0 as u128) << FINE_BITS)
    }
}

#[cfg(kani)]
impl kani::Arbitrary for FinePrice {
    fn any() -> Self {
        let bits: u128 = kani::any();
        kani::assume(bits <= (PRICE_MAX as u128) << FINE_BITS);
        FinePrice(bits)
    }
}

/// A share in whole percent: `pct(1)` is 1%, a hundred basis points.
pub const fn pct(percent: u16) -> Bps {
    assert!(percent <= 100, "a share is at most a whole");
    Bps(percent * 100)
}

/// A share in basis points: `bps(50)` is 0.5%.
pub const fn bps(basis_points: u16) -> Bps {
    Bps::of(basis_points)
}

/// A share in basis points, from zero to a whole ([`BPS_MAX`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bps(u16);

impl Bps {
    pub const ZERO: Bps = Bps(0);

    pub const fn new(value: u16) -> Result<Bps, OutOfRange> {
        if value <= BPS_MAX {
            Ok(Bps(value))
        } else {
            Err(OutOfRange)
        }
    }

    /// A share written in the code: `const DIP: Bps = Bps::of(100);`. Past a
    /// whole it fails to compile in a `const`, and panics elsewhere.
    pub const fn of(value: u16) -> Bps {
        assert!(value <= BPS_MAX, "a share is at most a whole");
        Bps(value)
    }

    pub const fn get(self) -> u16 {
        self.0
    }
}

#[cfg(kani)]
impl kani::Arbitrary for Bps {
    fn any() -> Self {
        let value: u16 = kani::any();
        kani::assume(value <= BPS_MAX);
        Bps(value)
    }
}

impl Price {
    /// Whether this price is at least `share` below `reference`: a dip of
    /// at least that much. The threshold rounds toward the reference, so
    /// rounding never makes a smaller move count.
    pub fn below(self, reference: Price, share: Bps) -> bool {
        self <= reference.down_by_ceil(share)
    }

    /// Whether this price is at least `share` above `reference`.
    pub fn above(self, reference: Price, share: Bps) -> bool {
        self >= reference.up_by_floor(share)
    }

    /// Price from a wide intermediate: zero below zero, the most above it.
    fn clamped(value: u128) -> Price {
        Price(clamp(value.min(PRICE_MAX as u128) as i128, PRICE_MAX))
    }

    /// This price moved up by `share`, rounded down: a buy's limit, which
    /// rounding never loosens.
    pub fn up_by_floor(self, share: Bps) -> Price {
        let scaled = self.0 as u128 * (BPS_MAX as u128 + share.0 as u128) / BPS_MAX as u128;
        Price::clamped(scaled)
    }

    /// This price moved down by `share`, rounded up: a sell's limit, which
    /// rounding never loosens.
    pub fn down_by_ceil(self, share: Bps) -> Price {
        let numerator = self.0 as u128 * (BPS_MAX as u128 - share.0 as u128);
        Price::clamped(numerator.div_ceil(BPS_MAX as u128))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_refuse_what_is_out_of_range() {
        assert!(Size::new(SIZE_MAX).is_ok());
        assert_eq!(Size::new(SIZE_MAX + 1), Err(OutOfRange));
        assert_eq!(Price::new(PRICE_MAX + 1), Err(OutOfRange));
        assert_eq!(Position::new(i64::MIN), Err(OutOfRange));
        assert_eq!(Bps::new(BPS_MAX + 1), Err(OutOfRange));
        assert_eq!(Size::MAX.checked_add(Size::new(1).unwrap()), None);
    }

    #[test]
    fn a_band_never_rounds_looser() {
        let mark = Price::new(10_001).unwrap();
        let band = Bps::new(3).unwrap();
        // 10,001 · 1.0003 = 10,004.0003: a buy may pay 10,004, not 10,005.
        assert_eq!(mark.up_by_floor(band).get(), 10_004);
        // 10,001 · 0.9997 = 9,997.9997: a sell takes at least 9,998.
        assert_eq!(mark.down_by_ceil(band).get(), 9_998);
        assert_eq!(
            Price::MAX.up_by_floor(Bps::new(BPS_MAX).unwrap()),
            Price::MAX
        );
    }
}
