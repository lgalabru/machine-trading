//! Kani proofs of the dip buyer's step (`cargo kani -p mtx-bot-first-strategy`):
//! see `mtx_kit::prove`.

use mtx_kit::prove::Domain;

use super::*;

impl kani::Arbitrary for BuyTheDip {
    fn any() -> Self {
        BuyTheDip { start: kani::any() }
    }
}

// The kit's units carry `kani::Arbitrary` already: any start price.
mtx_kit::prove_step! {
    fn never_panics_and_keeps_its_band for BuyTheDip,
    domain: Domain::default(),
    rules: Rules { band: Some(pct(5)), ..Rules::default() },
}

mtx_kit::prove_step! {
    fn adds_no_risk_on_the_last_step for BuyTheDip,
    domain: Domain::default(),
    rules: Rules { no_new_risk_on_last_step: true, ..Rules::default() },
}

