//! [`variants!`](crate::variants): every variant of a closed set, as a
//! constant the compiler holds complete.
//!
//! A lookup over a closed set (a name to its variant, an id to its client)
//! walks every variant. Listing them by hand goes stale the day someone adds
//! one. The macro writes the list and, from the same names, an exhaustive
//! `match`: a variant added to the enum but not to the list stops the build.

/// Declares `Enum::CONSTANT`, a slice of the listed variants in the order
/// given, and checks at compile time that the list, with the variants named
/// after `except`, covers the enum. An `except` variant may carry fields;
/// the listed ones are unit variants.
///
/// ```
/// #[derive(Debug, Clone, Copy, PartialEq)]
/// enum Route {
///     Tpu,
///     Rpc,
///     Operator(u8),
/// }
/// mtx_core::variants!(Route::BUILTIN = [Tpu, Rpc] except [Operator]);
/// assert_eq!(Route::BUILTIN, [Route::Tpu, Route::Rpc]);
/// ```
///
/// Leaving a variant out fails to compile:
///
/// ```compile_fail
/// #[derive(Debug, Clone, Copy, PartialEq)]
/// enum Route {
///     Tpu,
///     Rpc,
/// }
/// mtx_core::variants!(Route::ALL = [Tpu]);
/// ```
#[macro_export]
macro_rules! variants {
    (
        $name:ident :: $constant:ident = [$($variant:ident),+ $(,)?]
        $(except [$($other:ident),+ $(,)?])?
    ) => {
        impl $name {
            #[doc = concat!("The listed `", stringify!($name), "` variants, in order.")]
            pub const $constant: &'static [$name] = &[$($name::$variant),+];
        }

        const _: () = {
            // Never called: it exists so the compiler checks that the list
            // and the exceptions name every variant.
            #[allow(dead_code)]
            fn every_variant_is_listed(value: $name) {
                match value {
                    $($name::$variant)|+ => {}
                    $($($name::$other { .. })|+ => {})?
                }
            }
        };
    };
}

#[cfg(test)]
mod tests {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Light {
        Red,
        Amber,
        Green,
        Custom(u8),
    }
    crate::variants!(Light::STANDARD = [Red, Amber, Green] except [Custom]);

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Coin {
        Heads,
        Tails,
    }
    crate::variants!(Coin::ALL = [Tails, Heads]);

    #[test]
    fn the_constant_holds_the_listed_variants_in_the_listed_order() {
        assert_eq!(Light::STANDARD, [Light::Red, Light::Amber, Light::Green]);
        assert_eq!(Coin::ALL, [Coin::Tails, Coin::Heads]);
    }

    #[test]
    fn an_excepted_variant_is_never_listed() {
        assert!(!Light::STANDARD.contains(&Light::Custom(0)));
        assert_eq!(Light::STANDARD.len(), 3);
    }
}
