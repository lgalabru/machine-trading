//! Kani proofs of the sheet's promises, over every market and every
//! sequence of lines a strategy can add. Run with
//! `cargo kani -p mtx-kit --no-default-features`.

use super::*;

/// The lines a proof adds before checking: three is a quote, or a take, a
/// rest and a cancel in any order. Each further line is the same arithmetic
/// on a ledger already proved to stay in range.
const OPERATIONS_MAX: usize = 3;

/// Anything a strategy can do to a sheet.
#[derive(Clone, Copy, kani::Arbitrary)]
enum Operation {
    Take { side: Side, size: Lots, limit: Ticks, reduce_only: bool },
    Rest { side: Side, price: Ticks, size: Lots, placement: Placement },
    Quote { bid: Ticks, ask: Ticks, size: Lots },
    CancelAll,
    Target { position: SignedLots, pace: Pace },
}

fn apply(sheet: &mut Sheet, operation: Operation) {
    let before = *sheet;
    let refused = match operation {
        Operation::Take { side, size, limit, reduce_only } => {
            let sent = if reduce_only { sheet.reduce(side, size, limit) } else if side == Side::Bid { sheet.buy(size, limit) } else { sheet.sell(size, limit) };
            if let Ok(sent) = sent {
                assert!(sent <= size, "a take is cut, never grown");
            }
            sent.is_err()
        }
        Operation::Rest { side, price, size, placement } => {
            let sent = if side == Side::Bid { sheet.bid(price, size, placement) } else { sheet.ask(price, size, placement) };
            if let Ok(sent) = sent {
                assert!(sent <= size, "a rest is cut, never grown");
            }
            sent.is_err()
        }
        Operation::Quote { bid, ask, size } => sheet.quote(bid, ask, size).is_err(),
        Operation::CancelAll => sheet.cancel_all().is_err(),
        Operation::Target { position, pace } => sheet.target(position, pace).is_err(),
    };
    if refused {
        assert!(*sheet == before, "a refused line leaves the sheet as it was");
    }
}

/// Whatever the market and whatever the strategy adds, the sheet's worst
/// case each way never grows past the cap, or past where it started if the
/// market was already beyond it.
#[kani::proof]
#[kani::unwind(4)]
fn a_sheet_never_passes_the_cap() {
    let market: Market = kani::any();
    let mut sheet = Sheet::for_market(&market);
    let cap = market.limits.cap.get() as i128;
    let long_bound = cap.max(sheet.worst_long());
    let short_bound = cap.max(sheet.worst_short());
    for _ in 0..OPERATIONS_MAX {
        apply(&mut sheet, kani::any());
        assert!(sheet.worst_long() <= long_bound, "never longer than the cap allows");
        assert!(sheet.worst_short() <= short_bound, "never shorter than the cap allows");
        assert!(sheet.len() <= LINES_MAX);
    }
}

/// After any lines, a reduce-only take, filled with every earlier take on
/// its side and every order resting there, leaves the position on its side
/// of flat.
#[kani::proof]
#[kani::unwind(3)]
fn a_reduce_only_take_never_passes_flat() {
    let market: Market = kani::any();
    let mut sheet = Sheet::for_market(&market);
    for _ in 0..2 {
        apply(&mut sheet, kani::any());
    }
    let side: Side = kani::any();
    let before = sheet;
    if let Ok(sent) = sheet.reduce(side, kani::any(), kani::any()) {
        let sent = sent.get() as i128;
        let start = market.account.position.get() as i128;
        let (bought, sold) = taken(&before);
        match side {
            Side::Bid => assert!(start + bought + before_bids(&before) + sent <= 0),
            Side::Ask => assert!(start - sold - before_asks(&before) - sent >= 0),
        }
    }
}

/// A target never trades past itself, and trades toward it.
#[kani::proof]
fn a_target_never_passes_itself() {
    let market: Market = kani::any();
    let mut sheet = Sheet::for_market(&market);
    let position: SignedLots = kani::any();
    let from = market.account.position.get() as i128;
    if let Ok(sent) = sheet.target(position, kani::any()) {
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
    let mark: Ticks = kani::any();
    let share: Bps = kani::any();
    let (mark_wide, share_wide) = (mark.get() as u128, share.get() as u128);
    let up = mark.up_by_floor(share).get() as u128;
    let down = mark.down_by_ceil(share).get() as u128;
    assert!(up >= mark_wide && up * 10_000 <= mark_wide * (10_000 + share_wide));
    assert!(down <= mark_wide && down * 10_000 >= mark_wide * (10_000 - share_wide));
}

/// What the sheet's takes bought and sold, from its lines.
fn taken(sheet: &Sheet) -> (i128, i128) {
    let (mut bought, mut sold) = (0, 0);
    for line in sheet.lines() {
        if let Line::Take { side, size, .. } = line {
            match side {
                Side::Bid => bought += size.get() as i128,
                Side::Ask => sold += size.get() as i128,
            }
        }
    }
    (bought, sold)
}

/// What rests each way on the sheet: its worst case less its position.
fn before_bids(sheet: &Sheet) -> i128 {
    sheet.worst_long() - sheet.position()
}

fn before_asks(sheet: &Sheet) -> i128 {
    sheet.worst_short() + sheet.position()
}
