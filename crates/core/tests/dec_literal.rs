//! What `dec!` makes of every literal form the workspace writes: the value
//! and the scale (`to_string` shows both), in a `const` too.

use mtx_core::dec;
use rust_decimal::Decimal;

/// A `dec!` is a constant: it must evaluate at compile time.
const HALF: Decimal = dec!(0.5);

#[test]
fn every_literal_form_keeps_its_value_and_scale() {
    let table: [(Decimal, &str); 17] = [
        (dec!(0), "0"),
        (dec!(7), "7"),
        (dec!(1.5), "1.5"),
        (dec!(1.50), "1.50"),
        (dec!(0.001), "0.001"),
        (dec!(-2), "-2"),
        (dec!(-0.25), "-0.25"),
        (dec!(1_000), "1000"),
        (dec!(1_000_000.5), "1000000.5"),
        (dec!(1e-9), "0.000000001"),
        (dec!(2.5e-3), "0.0025"),
        (dec!(-1e-6), "-0.000001"),
        (dec!(1e3), "1000"),
        (
            dec!(79228162514264337593543950335),
            "79228162514264337593543950335",
        ),
        (
            dec!(-79228162514264337593543950335),
            "-79228162514264337593543950335",
        ),
        (
            dec!(0.0000000000000000000000000001),
            "0.0000000000000000000000000001",
        ),
        (HALF, "0.5"),
    ];
    for (value, text) in table {
        assert_eq!(value.to_string(), text);
        assert_eq!(value, text.parse::<Decimal>().unwrap(), "{text}");
    }
    assert_eq!(dec!(79228162514264337593543950335), Decimal::MAX);
    assert_eq!(dec!(-79228162514264337593543950335), Decimal::MIN);
}
