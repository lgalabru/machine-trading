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

/// The same step without its log lines, to measure what formatting costs
/// the solver.
#[derive(Clone, Copy, Default)]
struct QuietDip {
    start: Price,
}

impl kani::Arbitrary for QuietDip {
    fn any() -> Self {
        QuietDip { start: kani::any() }
    }
}

impl Strategy for QuietDip {
    type Watch = Perp;

    fn start(&mut self, _: &Session) -> Result<PerpId, Unresolved> {
        Err(Unresolved::Other(String::new()))
    }

    fn step(&mut self, _now: &Now, perp: &Perp, intents: &mut Intents) {
        if perp.flat() && perp.mark.below(self.start, pct(1)) {
            intents.on(perp).target(perp.cap.half());
        } else if perp.long() && perp.mark >= self.start {
            intents.on(perp).target(Position::FLAT);
        }
    }
}

mtx_kit::prove_step! {
    fn quiet_never_panics_and_keeps_its_band for QuietDip,
    domain: Domain::default(),
    rules: Rules { band: Some(pct(5)), ..Rules::default() },
}
