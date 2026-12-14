//! Kani proofs of the sheet's promises, over every own market and every
//! sequence of lines a strategy can add. Run with
//! `cargo kani -p mtx-addon-kit --no-default-features`.
//!
//! The market's lists (venues, tape, statuses) stay empty: the promises are
//! about a venue's ledger, which only its position, resting orders and cap
//! set, and symbolic lists would make the solver range over what no promise
//! reads.

use super::*;

/// The lines a proof adds before checking: three is a quote, or a take, a
/// rest and a cancel in any order. Each further line is the same arithmetic
/// on a ledger already proved to stay in range.
const OPERATIONS_MAX: usize = 3;

/// Anything a strategy can do to the own market's ledger.
#[derive(Clone, Copy, kani::Arbitrary)]
enum Operation {
    Take {
        side: Side,
        size: Size,
        limit: Price,
        reduce_only: bool,
    },
    Rest {
        side: Side,
        price: Price,
        size: Size,
        ioc: bool,
    },
    Quote {
        bid: Price,
        ask: Price,
        size: Size,
    },
    CancelAll,
    Swap {
        side: Side,
        size: Size,
        limit: Price,
    },
}

/// Any own market: the clock, prices, account and limits symbolic.
fn any_market() -> Snapshot {
    Snapshot {
        clock: kani::any(),
        prices: kani::any(),
        account: kani::any(),
        limits: kani::any(),
        ..Snapshot::default()
    }
}

fn apply(sheet: &mut Intents, operation: Operation) {
    let before = *sheet;
    let own = PerpId::unchecked(VenueId::OWN);
    let refused = match operation {
        Operation::Take {
            side,
            size,
            limit,
            reduce_only,
        } => {
            let draft = if reduce_only {
                sheet.on(own).reduce_only()
            } else {
                sheet.on(own)
            };
            let sent = draft.take(side, size, limit);
            if let Ok(sent) = sent.checked() {
                assert!(sent <= size, "a take is cut, never grown");
            }
            sent.refused().is_some()
        }
        Operation::Rest {
            side,
            price,
            size,
            ioc,
        } => {
            let draft = if ioc {
                sheet.on(own).ioc()
            } else {
                sheet.on(own)
            };
            let sent = draft.rest(side, price, size);
            if let Ok(sent) = sent.checked() {
                assert!(sent <= size, "a rest is cut, never grown");
            }
            sent.refused().is_some()
        }
        Operation::Quote { bid, ask, size } => sheet
            .on(PerpId::unchecked(VenueId::OWN))
            .quote(bid, ask, size)
            .refused()
            .is_some(),
        Operation::CancelAll => sheet
            .on(PerpId::unchecked(VenueId::OWN))
            .cancel_all()
            .refused()
            .is_some(),
        // A swap on the own market's ledger: the proofs range over every
        // line kind against one ledger, whatever kind the market is.
        Operation::Swap { side, size, limit } => sheet
            .on(PoolId::unchecked(own.venue()))
            .swap(side, SwapAmount::Base(size), limit)
            .refused()
            .is_some(),
    };
    if refused {
        assert!(
            *sheet == before,
            "a refused line leaves the sheet as it was"
        );
    }
}

/// Whatever the market and whatever the strategy adds, the own market's
/// worst case each way never grows past the cap, or past where it started
/// if the market was already beyond it.
#[kani::proof]
#[kani::unwind(34)]
fn a_sheet_never_passes_the_cap() {
    let market = any_market();
    let mut sheet = Intents::for_snapshot(&market);
    let own = PerpId::unchecked(VenueId::OWN);
    let cap = market.limits.cap.get() as i128;
    let long_bound = cap.max(sheet.worst_long(own.venue()).expect("the own ledger"));
    let short_bound = cap.max(sheet.worst_short(own.venue()).expect("the own ledger"));
    for _ in 0..OPERATIONS_MAX {
        apply(&mut sheet, kani::any());
        assert!(
            sheet.worst_long(own.venue()).expect("the own ledger") <= long_bound,
            "never longer than the cap allows"
        );
        assert!(
            sheet.worst_short(own.venue()).expect("the own ledger") <= short_bound,
            "never shorter than the cap allows"
        );
        assert!(sheet.len() <= LINES_MAX);
    }
}

/// A reduce-only take, filled with every earlier take on its side and every
/// order resting there, leaves the position on its side of flat.
#[kani::proof]
#[kani::unwind(34)]
fn a_reduce_only_take_never_passes_flat() {
    let market = any_market();
    let mut sheet = Intents::for_snapshot(&market);
    for _ in 0..2 {
        apply(&mut sheet, kani::any());
    }
    let side: Side = kani::any();
    let own = PerpId::unchecked(VenueId::OWN);
    let (bought, sold) = taken(&sheet);
    let start = market.account.position.get() as i128;
    let position = sheet.position(own.venue()).expect("the own ledger");
    let bids = sheet.worst_long(own.venue()).expect("the own ledger") - position;
    let asks = sheet.worst_short(own.venue()).expect("the own ledger") + position;
    if let Ok(sent) = sheet
        .on(PerpId::unchecked(VenueId::OWN))
        .reduce_only()
        .take(side, kani::any(), kani::any())
        .checked()
    {
        let sent = sent.get() as i128;
        match side {
            Side::Bid => assert!(start + bought + bids + sent <= 0),
            Side::Ask => assert!(start - sold - asks - sent >= 0),
        }
    }
}

/// A target never trades past itself, and trades toward it.
#[kani::proof]
#[kani::unwind(34)]
fn a_target_never_passes_itself() {
    let market = any_market();
    let mut sheet = Intents::for_snapshot(&market);
    let position: Position = kani::any();
    let from = market.account.position.get() as i128;
    // One order: slicing repeats the same take on a ledger proved in range.
    let pace = Pace {
        slice: None,
        participation: None,
        ..kani::any()
    };
    if let Ok(sent) = sheet
        .on(PerpId::unchecked(VenueId::OWN))
        .target_with(position, pace)
        .checked()
    {
        let to = position.get() as i128;
        let sent = sent.get() as i128;
        assert!(sent > 0);
        if to > from {
            assert!(from + sent <= to, "a buy toward a target stops at it");
        } else {
            assert!(from - sent >= to, "a sell toward a target stops at it");
        }
    }
}

/// A limit moved by a share never moves further than the share allows, and
/// never the wrong way.
#[kani::proof]
fn a_band_never_rounds_looser() {
    let mark: Price = kani::any();
    let share: Bps = kani::any();
    let (mark_wide, share_wide) = (mark.get() as u128, share.get() as u128);
    let up = mark.up_by_floor(share).get() as u128;
    let down = mark.down_by_ceil(share).get() as u128;
    assert!(up >= mark_wide && up * 10_000 <= mark_wide * (10_000 + share_wide));
    assert!(down <= mark_wide && down * 10_000 >= mark_wide * (10_000 - share_wide));
}

/// A fraction of an amount rounded down is never more than the exact
/// product, and rounded up never less; the two differ by at most a lot.
#[kani::proof]
fn a_fraction_rounds_the_way_it_says() {
    let fraction: Fraction = kani::any();
    let amount: Size = kani::any();
    let exact = fraction.bits() as u128 * amount.get() as u128;
    let scale = 1u128 << units::FRACTION_BITS;
    let floor = fraction.of_lots_floor(amount).get() as u128;
    let ceil = fraction.of_lots_ceil(amount).get() as u128;
    assert!(floor <= ceil && ceil <= floor + 1);
    if exact / scale <= units::SIZE_MAX as u128 {
        assert!(floor * scale <= exact && exact < (floor + 1) * scale);
    }
}

/// What the sheet's takes bought and sold, from its lines.
fn taken(sheet: &Intents) -> (i128, i128) {
    let (mut bought, mut sold) = (0, 0);
    for line in sheet.lines() {
        let side_size = match line.intent {
            Intent::Take { side, size, .. } => Some((side, size)),
            Intent::Swap {
                side,
                amount: SwapAmount::Base(size),
                ..
            } => Some((side, size)),
            Intent::Rest { side, size, .. } if line.options.time_in_force == TimeInForce::Ioc => {
                Some((side, size))
            }
            // Resting orders may never trade; a quote-sized swap names no
            // base size; the rest trade no base at all.
            Intent::Rest { .. }
            | Intent::Swap {
                amount: SwapAmount::Quote(_),
                ..
            }
            | Intent::CancelAll
            | Intent::Cancel { .. }
            | Intent::AddLiquidity { .. }
            | Intent::RemoveLiquidity { .. }
            | Intent::Deposit { .. }
            | Intent::Withdraw { .. }
            | Intent::Borrow { .. }
            | Intent::Repay { .. }
            | Intent::Liquidate { .. }
            | Intent::Flash { .. }
            | Intent::PushPrice
            | Intent::Respond { .. }
            | Intent::Cycle { .. } => None,
        };
        if let Some((side, size)) = side_size {
            match side {
                Side::Bid => bought += size.get() as i128,
                Side::Ask => sold += size.get() as i128,
            }
        }
    }
    (bought, sold)
}
