//! Proving a strategy's step with [Kani](https://model-checking.github.io/kani/)
//! (`cfg(kani)`): not on the markets a test thought of, on every market a
//! [`Domain`] allows and from every state the strategy's
//! [`holds`](crate::Strategy::holds) admits.
//!
//! [`prove_step!`](crate::prove_step) writes the harness. One step, from any
//! state where `holds()` is true, on any perp and any moment of the session
//! in the domain, must:
//!
//! - not panic (an overflow, an `unwrap` on `None`, an index out of range);
//! - leave `holds()` true: with the first point, an inductive proof that the
//!   state stays sound for every step of every session;
//! - keep the author's [`Rules`](crate::decide::Rules) (a price band around the mark, no new risk
//!   on the last step or with no drawdown left).
//!
//! What every strategy gets from the kit without a proof of its own stays
//! the kit's: the intents keep each market's cap and a reduce-only line
//! within flat (`crates/addons/kit/src/decide/proofs.rs`).
//!
//! ```ignore
//! #[derive(Clone, Copy, Default)]
//! #[cfg_attr(kani, derive(kani::Arbitrary))]
//! struct BuyTheDip { start: Price }
//!
//! mtx_addon_kit::prove_step! {
//!     fn buy_the_dip_is_sound for BuyTheDip,
//!     domain: mtx_addon_kit::prove::Domain::default(),
//!     rules: Rules { band: Some(pct(5)), no_new_risk_on_last_step: true, ..Rules::default() },
//! }
//! ```
//!
//! Run it with `cargo kani` in the strategy's crate. A proof that finishes
//! holds for every input in the domain; one that times out says nothing.
//! Integer strategies prove in seconds to minutes; floating point
//! (`exp`, `ln`, a model's weights) is what a SAT solver handles worst.
//! The harness also reports whether a step can place intents and whether it
//! can place none (`kani::cover!`), so a proof that holds only because its
//! assumptions rule every step out shows as unreachable instead of passing.

#[cfg(kani)]
use crate::decide::{
    Account, Clock, FinePrice, Intents, Limits, Now, Perp, PerpId, Pnl, Position, Prices, Rules,
    Snapshot, Strategy, VenueId, Window, rules::Violation,
};
use crate::decide::{Money, Price, Scale, Size};

/// The most lines a proved step places: a quote is three, and a target or a
/// take one. Every loop over a step's intents is unrolled this far, which
/// is what bounds a proof's size; the harness checks no step places more.
pub const LINES_PROVED: usize = 4;

/// The markets and moments a proof ranges over. Every bound is inclusive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Domain {
    /// The mark, the oracle and the index, in ticks.
    pub price_min: Price,
    pub price_max: Price,
    /// The mandate's cap, in lots; the position and what rests each way are
    /// drawn within it.
    pub cap_min: Size,
    pub cap_max: Size,
    /// The most steps a session has: the step and the steps left are drawn
    /// up to it.
    pub steps_max: u64,
    /// The mandate's drawdown limit; the drawdown so far is drawn up to it,
    /// so a step with no room left is in the domain.
    pub drawdown_max: Money,
    /// Whether the book has a best bid and ask (each drawn in the price
    /// range, the bid at or below the ask), or may have none.
    pub book: bool,
    /// The perp's units, for what a strategy prints.
    pub scale: Scale,
}

impl Default for Domain {
    /// Any price up to a million ticks, any cap up to a million lots, a
    /// session of up to a thousand steps.
    fn default() -> Domain {
        Domain {
            price_min: Price::new(1).expect("in range"),
            price_max: Price::new(1_000_000).expect("in range"),
            cap_min: Size::new(1).expect("in range"),
            cap_max: Size::new(1_000_000).expect("in range"),
            steps_max: 1_000,
            drawdown_max: Money::new(1_000_000_000).expect("in range"),
            book: true,
            scale: Scale::POOL,
        }
    }
}

#[cfg(kani)]
/// One step of `S`, from any state where it holds, on any perp and moment
/// in `domain`: what [`prove_step!`](crate::prove_step) proves. `S` derives
/// `kani::Arbitrary` under `cfg(kani)`, and `Debug`, so a replayed
/// counterexample can show its state.
pub fn step<S>(domain: &Domain, rules: &Rules)
where
    S: Strategy<Watch = Perp> + kani::Arbitrary + core::fmt::Debug,
{
    let mut strategy: S = kani::any();
    kani::assume(strategy.holds());
    let before = strategy;
    let perp = perp(domain);
    let now = now(domain);
    let mut intents = Intents::for_snapshot(&snapshot(&perp, &now, domain));
    strategy.step(&now, &perp, &mut intents);
    // A proof unrolls every loop over the intents to their length: bounded
    // here, checked, so a step that places more fails here instead of the
    // solver running out of memory on lines no step places.
    let lines_fit = intents.len() <= LINES_PROVED;
    if !lines_fit {
        counterexample(&before, &strategy, &perp, &now, &intents, &"too many lines");
    }
    assert!(
        lines_fit,
        "mtx-verify: a step places at most LINES_PROVED lines"
    );
    kani::assume(lines_fit);
    let holds = strategy.holds();
    if !holds {
        counterexample(
            &before,
            &strategy,
            &perp,
            &now,
            &intents,
            &"holds() is false",
        );
    }
    assert!(holds, "mtx-verify: holds() after the step");
    let checked = rules.check(&now, &perp, &intents);
    if let Err(violation) = checked {
        counterexample(&before, &strategy, &perp, &now, &intents, &violation);
    }
    assert!(
        !matches!(checked, Err(Violation::OutsideBand { .. })),
        "mtx-verify: rule: every price within the band of the mark"
    );
    assert!(
        !matches!(checked, Err(Violation::NewRiskOnLastStep)),
        "mtx-verify: rule: no new risk on the last step"
    );
    assert!(
        !matches!(checked, Err(Violation::NewRiskWithoutDrawdownRoom)),
        "mtx-verify: rule: no new risk without drawdown room"
    );
    kani::cover!(
        !intents.is_empty(),
        "mtx-verify: cover: a step places intents"
    );
    kani::cover!(intents.is_empty(), "mtx-verify: cover: a step places none");
}

/// What a failing step saw and did, one `mtx-verify:` line each, for
/// `mtx bot verify` to read off a replay of the counterexample. Under Kani
/// `eprintln!` formats nothing (Kani overrides it), so a proof doesn't pay
/// for it; only the replay, which runs the step natively, prints.
#[cfg(kani)]
fn counterexample<S: core::fmt::Debug>(
    before: &S,
    after: &S,
    perp: &Perp,
    now: &Now,
    intents: &Intents,
    broken: &dyn core::fmt::Debug,
) {
    eprintln!("mtx-verify: broken {broken:?}");
    eprintln!("mtx-verify: state before {before:?}");
    eprintln!("mtx-verify: state after {after:?}");
    eprintln!("mtx-verify: now {now:?}");
    eprintln!("mtx-verify: perp {perp:?}");
    for line in intents.lines() {
        eprintln!("mtx-verify: intent {line:?}");
    }
}

#[cfg(kani)]
/// Any perp in `domain`: the task's own, as the host reads it.
pub fn perp(domain: &Domain) -> Perp {
    let cap = in_range(domain.cap_min.get(), domain.cap_max.get());
    let cap_lots = Size::new(cap).expect("the domain's caps are in range");
    let position: i64 = kani::any();
    kani::assume(position.unsigned_abs() <= cap);
    let resting_bids = in_range(0, cap);
    let resting_asks = in_range(0, cap);
    let (mark, mark_fine) = price(domain);
    let (oracle, oracle_fine) = price(domain);
    let (index, index_fine) = price(domain);
    let (best_bid, best_ask) = book(domain);
    Perp {
        venue: PerpId::unchecked(VenueId::new(0).expect("the first venue")),
        mark,
        oracle,
        index,
        mark_fine,
        oracle_fine,
        index_fine,
        best_bid,
        best_ask,
        depth: None,
        position: Position::new(position).expect("within the cap"),
        resting_bids: Size::new(resting_bids).expect("within the cap"),
        resting_asks: Size::new(resting_asks).expect("within the cap"),
        orders: Window::new(),
        cap: cap_lots,
        scale: domain.scale,
    }
}

#[cfg(kani)]
/// Any moment of a session in `domain`, with no orders reported back and
/// nothing woken by: the step a strategy decides most of its session in.
pub fn now(domain: &Domain) -> Now {
    let step = in_range(0, domain.steps_max);
    let steps_left = in_range(0, domain.steps_max - step);
    let drawdown = in_range(0, domain.drawdown_max.get());
    let pnl: i64 = kani::any();
    let peak_pnl: i64 = kani::any();
    kani::assume(pnl.unsigned_abs() <= domain.drawdown_max.get());
    kani::assume(peak_pnl.unsigned_abs() <= domain.drawdown_max.get());
    let snapshot = Snapshot {
        clock: Clock {
            step,
            steps_left,
            slot: kani::any(),
        },
        account: Account {
            pnl: Pnl::new(pnl).expect("within the domain"),
            peak_pnl: Pnl::new(peak_pnl).expect("within the domain"),
            drawdown: Money::new(drawdown).expect("within the domain"),
            ..Account::default()
        },
        limits: Limits {
            cap: Size::ZERO,
            drawdown_max: domain.drawdown_max,
        },
        scale: domain.scale,
        ..Snapshot::default()
    };
    snapshot.now()
}

#[cfg(kani)]
/// The market a step's intents are counted against: `perp`'s position,
/// resting orders, cap and mark, at `now`.
pub fn snapshot(perp: &Perp, now: &Now, domain: &Domain) -> Snapshot {
    Snapshot {
        clock: Clock {
            step: now.step,
            steps_left: now.steps_left,
            slot: now.slot,
        },
        prices: Prices {
            mark: perp.mark,
            oracle: perp.oracle,
            index: perp.index,
            best_bid: perp.best_bid,
            best_ask: perp.best_ask,
            mark_precise: perp.mark_fine,
            oracle_precise: perp.oracle_fine,
            index_precise: perp.index_fine,
        },
        account: Account {
            position: perp.position,
            resting_bids: perp.resting_bids,
            resting_asks: perp.resting_asks,
            pnl: now.pnl,
            peak_pnl: now.peak_pnl,
            drawdown: now.drawdown,
        },
        limits: Limits {
            cap: perp.cap,
            drawdown_max: domain.drawdown_max,
        },
        scale: domain.scale,
        ..Snapshot::default()
    }
}

#[cfg(kani)]
/// A price in the domain, in ticks and finer: the fine one is within the
/// tick it rounds down to.
fn price(domain: &Domain) -> (Price, FinePrice) {
    let ticks = in_range(domain.price_min.get(), domain.price_max.get());
    let fraction: u32 = kani::any();
    let fine = FinePrice::from_bits((u128::from(ticks) << 32) | u128::from(fraction))
        .expect("a price in range is a fine price in range");
    (Price::new(ticks).expect("in the domain's range"), fine)
}

#[cfg(kani)]
fn book(domain: &Domain) -> (Option<Price>, Option<Price>) {
    if !domain.book {
        return (None, None);
    }
    let side = |present: bool| {
        present.then(|| {
            Price::new(in_range(domain.price_min.get(), domain.price_max.get()))
                .expect("in the domain's range")
        })
    };
    let (bid, ask) = (side(kani::any()), side(kani::any()));
    if let (Some(bid), Some(ask)) = (bid, ask) {
        kani::assume(bid <= ask);
    }
    (bid, ask)
}

#[cfg(kani)]
/// Any `u64` from `min` to `max`, both included.
fn in_range(min: u64, max: u64) -> u64 {
    let value: u64 = kani::any();
    kani::assume(min <= value && value <= max);
    value
}

/// Write a Kani proof of one step of a strategy that watches a [`Perp`](crate::decide::Perp):
/// see [`prove`](crate::prove). Attributes before `fn` go on the harness
/// (`#[kani::solver(bitwuzla)]` for arithmetic-heavy steps).
///
/// ```ignore
/// mtx_addon_kit::prove_step! {
///     #[kani::solver(bitwuzla)]
///     fn the_dip_buyer_is_sound for BuyTheDip,
///     domain: mtx_addon_kit::prove::Domain::default(),
///     rules: Rules { no_new_risk_on_last_step: true, ..Rules::default() },
/// }
/// ```
#[macro_export]
macro_rules! prove_step {
    (
        $(#[$attribute:meta])*
        fn $name:ident for $strategy:ty,
        domain: $domain:expr,
        rules: $rules:expr $(,)?
    ) => {
        #[cfg(kani)]
        #[kani::proof]
        // A step's loops run over its lines, at most `LINES_PROVED`: the
        // iterator adapters over them need a few more passes to exit.
        // Unwinding assertions stay on, so a loop that needs more fails
        // instead of being cut.
        #[kani::unwind(8)]
        $(#[$attribute])*
        fn $name() {
            $crate::prove::step::<$strategy>(&$domain, &$rules);
        }
    };
}
