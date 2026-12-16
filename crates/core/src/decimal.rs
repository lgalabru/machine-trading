//! [`dec!`](crate::dec): a [`Decimal`] written as a literal and built at
//! compile time.
//!
//! The literal's text is parsed by a `const fn`, so a literal out of
//! `Decimal`'s range or scale fails the build, as `rust_decimal_macros`
//! did, without a procedural macro in every crate's build.

use rust_decimal::Decimal;

/// A [`Decimal`] from a number literal, evaluated at compile time, keeping
/// the literal's scale: `dec!(1.50)` has two decimal places. Takes an
/// optional `-`, digits with `_` separators, an optional fraction and an
/// optional exponent (`2.5e-3`).
///
/// ```
/// use mtx_core::{Decimal, dec};
/// const FEE: Decimal = dec!(0.0025);
/// assert_eq!(FEE.to_string(), "0.0025");
/// assert_eq!(dec!(-1_000.50).to_string(), "-1000.50");
/// assert_eq!(dec!(1e-9), Decimal::new(1, 9));
/// ```
///
/// A literal past `Decimal`'s 96-bit range fails to compile:
///
/// ```compile_fail
/// let _ = mtx_core::dec!(79228162514264337593543950336);
/// ```
///
/// So does one past its 28 decimal places:
///
/// ```compile_fail
/// let _ = mtx_core::dec!(0.00000000000000000000000000001);
/// ```
#[macro_export]
macro_rules! dec {
    ($($literal:tt)+) => {{
        const VALUE: $crate::Decimal = $crate::decimal::literal(stringify!($($literal)+));
        VALUE
    }};
}

/// The largest magnitude a [`Decimal`] holds: 96 bits.
const MAGNITUDE_MAX: i128 = (1 << 96) - 1;

/// The longest literal [`dec!`] reads: 29 integer digits, 28 decimal
/// places, a sign, a point, an exponent and separators fit with room.
const LITERAL_BYTES_MAX: usize = 128;

/// The `Decimal` a literal's text writes. Panics (at compile time, from
/// [`dec!`]) on text that isn't a decimal literal in `Decimal`'s range.
#[doc(hidden)]
pub const fn literal(text: &str) -> Decimal {
    let bytes = text.as_bytes();
    assert!(bytes.len() <= LITERAL_BYTES_MAX, "dec!: literal too long");
    // `stringify!` writes `-1.5` as `- 1.5`: the sign is its own token.
    let mut index = skip_spaces(bytes, 0);
    let is_negative = index < bytes.len() && bytes[index] == b'-';
    if is_negative {
        index = skip_spaces(bytes, index + 1);
    }
    let mut mantissa: i128 = 0;
    let mut scale: i64 = 0;
    let mut digits: u32 = 0;
    let mut has_point = false;
    while index < bytes.len() && bytes[index] != b'e' && bytes[index] != b'E' {
        let byte = bytes[index];
        if byte.is_ascii_digit() {
            mantissa = match mantissa.checked_mul(10) {
                Some(shifted) => shifted + (byte - b'0') as i128,
                None => panic!("dec!: literal out of Decimal's range"),
            };
            digits += 1;
            if has_point {
                scale += 1;
            }
        } else if byte == b'.' {
            assert!(!has_point, "dec!: a literal has one decimal point");
            has_point = true;
        } else {
            assert!(byte == b'_', "dec!: not a decimal literal");
        }
        index += 1;
    }
    assert!(digits > 0, "dec!: a literal has a digit");
    if index < bytes.len() {
        scale -= exponent(bytes, index + 1);
    }
    // A positive exponent past the decimal places scales the mantissa up.
    while scale < 0 {
        mantissa = match mantissa.checked_mul(10) {
            Some(shifted) => shifted,
            None => panic!("dec!: literal out of Decimal's range"),
        };
        scale += 1;
    }
    // A Decimal is a 96-bit magnitude, a sign and a scale of at most 28.
    assert!(
        scale <= Decimal::MAX_SCALE as i64,
        "dec!: literal past Decimal's 28 decimal places"
    );
    assert!(
        mantissa <= MAGNITUDE_MAX,
        "dec!: literal out of Decimal's range"
    );
    let magnitude = mantissa as u128;
    Decimal::from_parts(
        magnitude as u32,
        (magnitude >> 32) as u32,
        (magnitude >> 64) as u32,
        is_negative,
        scale as u32,
    )
}

/// The signed exponent written from `start`, after the `e`: at most two
/// digits, since a `Decimal`'s scale stops at 28.
const fn exponent(bytes: &[u8], start: usize) -> i64 {
    let mut index = start;
    let is_negative = index < bytes.len() && bytes[index] == b'-';
    if is_negative || (index < bytes.len() && bytes[index] == b'+') {
        index += 1;
    }
    let mut value: i64 = 0;
    let mut digits: u32 = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        assert!(byte.is_ascii_digit(), "dec!: not a decimal exponent");
        value = value * 10 + (byte - b'0') as i64;
        digits += 1;
        assert!(digits <= 2, "dec!: exponent past Decimal's scale");
        index += 1;
    }
    assert!(digits > 0, "dec!: an exponent has a digit");
    if is_negative { -value } else { value }
}

const fn skip_spaces(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < bytes.len() && bytes[index] == b' ' {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::literal;

    #[test]
    fn text_that_is_not_a_decimal_literal_is_refused() {
        for text in [
            "", "-", "1.2.3", "1x", "e5", "1e", "1e+", "1e123", "--1", "1 2",
        ] {
            let refused = std::panic::catch_unwind(|| literal(text)).is_err();
            assert!(
                refused,
                "{text:?} read as {:?}",
                std::panic::catch_unwind(|| literal(text))
            );
        }
    }

    #[test]
    fn range_and_scale_limits_are_refused_one_past_them() {
        assert_eq!(
            literal("79228162514264337593543950335"),
            rust_decimal::Decimal::MAX
        );
        assert!(std::panic::catch_unwind(|| literal("79228162514264337593543950336")).is_err());
        assert_eq!(literal("1e-28").scale(), 28);
        assert!(std::panic::catch_unwind(|| literal("1e-29")).is_err());
        assert!(std::panic::catch_unwind(|| literal(&"1".repeat(129))).is_err());
    }
}
