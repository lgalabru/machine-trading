//! Kani proofs of the planner's promises
//! (`docs/rfd/0009-proving-strategy-invariants.md`).
//!
//! [`plan_sheet`](super::plan_sheet) promises that no order it plans can
//! take the position past the cap, even if every order resting fills, and
//! that a reduce-only line never grows or flips the position. Every order
//! the planner sends on a book or a pool is sized by [`Ledger::fit`], and
//! a target's market orders by [`target_slice`]; the planner then counts
//! what it sent in the ledger. So the promises hold for a sheet of any
//! length if they hold for one order against any ledger: these proofs
//! check exactly that, over every ledger in range and every size a sheet
//! can ask, NaN aside (the planner drops a line with a NaN first).
//!
//! Proving `plan_sheet` whole was tried first and given up: CBMC spent more
//! than twenty minutes unwinding the sheet's `Vec`s, strings and `BTreeMap`
//! for a single line without reaching the solver. Keeping the arithmetic
//! in small pure functions is what makes it provable.
//!
//! Run with `cargo kani -p mtx-addon-kit --no-default-features`.

use super::{Execution, Fit, Ledger, Side, target_slice};

/// The largest cap, position and count a symbolic ledger holds, in base
/// units: well past any mandate's cap, and far enough below `f64`'s range
/// that a sum of a few of them can't overflow.
const MAGNITUDE_MAX: f64 = 1.0e12;

/// How far a worst case may pass the cap. The planner sizes an order as the
/// room left, `cap − position − resting`, and adding the parts back rounds
/// by a few units in the last place of the largest of them, so the
/// tolerance is relative: 1e-12 is about 4,500 such units.
const TOLERANCE_RELATIVE: f64 = 1.0e-12;

fn any_in(min: f64, max: f64) -> f64 {
    let value: f64 = kani::any();
    kani::assume(value >= min && value <= max);
    value
}

/// Any ledger in range. Its fields are independent: the planner keeps
/// `position` and `start + bought − sold` apart, and each promise is about
/// the one the planner reads for it.
fn any_ledger() -> Ledger {
    Ledger {
        venue: None,
        cap: any_in(0.0, MAGNITUDE_MAX),
        position: any_in(-MAGNITUDE_MAX, MAGNITUDE_MAX),
        bids: any_in(0.0, MAGNITUDE_MAX),
        asks: any_in(0.0, MAGNITUDE_MAX),
        start: any_in(-MAGNITUDE_MAX, MAGNITUDE_MAX),
        bought: any_in(0.0, MAGNITUDE_MAX),
        sold: any_in(0.0, MAGNITUDE_MAX),
    }
}

fn any_side() -> Side {
    if kani::any() { Side::Bid } else { Side::Ask }
}

/// Any size a line can ask, the infinities and negatives included.
fn any_size() -> f64 {
    let size: f64 = kani::any();
    kani::assume(!size.is_nan());
    size
}

/// The tolerance for an inequality over `terms`: relative to their size,
/// as rounding is. Only the terms the inequality adds: each symbolic float
/// summed costs the solver.
fn tolerance(terms: &[f64]) -> f64 {
    let magnitude = terms.iter().fold(0.0, |sum, term| sum + term.abs());
    TOLERANCE_RELATIVE * magnitude.max(1.0)
}

/// What is sent is never more than asked, never unbounded, and never takes
/// the worst-case long past the cap: every resting bid counted as filled,
/// and this order too.
#[kani::proof]
fn a_buy_never_passes_the_cap() {
    let ledger = any_ledger();
    let size = any_size();
    let fit: Fit = ledger.fit(Side::Bid, size, kani::any());
    if fit.size > 0.0 {
        assert!(fit.size.is_finite(), "an order sent is bounded");
        assert!(fit.size <= size, "an order is cut, never grown");
        let worst = ledger.position + ledger.bids + fit.size;
        let tolerance = tolerance(&[ledger.cap, ledger.position, ledger.bids]);
        assert!(
            worst <= ledger.cap + tolerance,
            "no buy takes the worst-case long past the cap"
        );
    }
}

/// [`a_buy_never_passes_the_cap`], for a sell and the worst-case short.
#[kani::proof]
fn a_sell_never_passes_the_cap() {
    let ledger = any_ledger();
    let size = any_size();
    let fit: Fit = ledger.fit(Side::Ask, size, kani::any());
    if fit.size > 0.0 {
        assert!(fit.size.is_finite(), "an order sent is bounded");
        assert!(fit.size <= size, "an order is cut, never grown");
        let worst = -ledger.position + ledger.asks + fit.size;
        let tolerance = tolerance(&[ledger.cap, ledger.position, ledger.asks]);
        assert!(
            worst <= ledger.cap + tolerance,
            "no sell takes the worst-case short past the cap"
        );
    }
}

/// A reduce-only order, filled with every buy (or sell) before it and every
/// order resting on its side, still leaves the position on its side of
/// flat; the earlier orders that grow it count as not filled.
#[kani::proof]
fn a_reduce_only_order_never_passes_flat() {
    let ledger = any_ledger();
    let side = any_side();
    let fit = ledger.fit(side, any_size(), true);
    if fit.size > 0.0 {
        match side {
            Side::Bid => assert!(
                ledger.start + ledger.bought + ledger.bids + fit.size
                    <= tolerance(&[ledger.start, ledger.bought, ledger.bids]),
                "a reduce-only buy never takes the position past flat"
            ),
            Side::Ask => assert!(
                ledger.start - ledger.sold - ledger.asks - fit.size
                    >= -tolerance(&[ledger.start, ledger.sold, ledger.asks]),
                "a reduce-only sell never takes the position past flat"
            ),
        }
    }
}

/// A line that isn't reduce-only is cut to the cap and nothing else.
#[kani::proof]
fn only_reduce_only_orders_are_cut_to_flat() {
    let ledger = any_ledger();
    let size = any_size();
    let fit = ledger.fit(any_side(), size, false);
    assert!(!fit.cut_to_flat);
    assert!(fit.size == size || fit.size == fit.room);
}

/// The market orders a target sends add up to no more than it was fitted
/// to: each one is whole `min_trade`s of what is left, at most a slice, and
/// the loop sends one only while at least a `min_trade` is left.
#[kani::proof]
fn a_target_slice_never_overshoots() {
    let slice = any_in(f64::MIN_POSITIVE, MAGNITUDE_MAX);
    let min_trade = any_in(f64::MIN_POSITIVE, MAGNITUDE_MAX);
    let missing_abs = any_in(min_trade, MAGNITUDE_MAX);
    let execution = Execution {
        max_per_step: f64::INFINITY,
        slice,
        slippage_bps: 0.0,
        min_trade,
    };
    let size = target_slice(missing_abs, &execution);
    assert!(size > 0.0, "a slice sent trades something");
    assert!(size <= slice, "a slice is at most a slice");
    assert!(size <= missing_abs, "a slice never trades past the target");
}
