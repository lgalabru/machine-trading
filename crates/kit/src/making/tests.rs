use proptest::prelude::*;

use super::*;
use crate::decide::{Line, Order, Role, TimeInForce, Window};

fn ticks(count: u64) -> Price {
    Price::new(count).unwrap()
}

fn lots(count: u64) -> Size {
    Size::new(count).unwrap()
}

fn held(count: i64) -> Position {
    Position::new(count).unwrap()
}

fn mid(bid: u64, ask: u64) -> Mid {
    Mid::of(ticks(bid), ticks(ask)).unwrap()
}

fn trade(slot: u64, side: Side, size: u64) -> Trade {
    Trade {
        venue: VenueId::OWN,
        slot,
        taker_side: side,
        price: ticks(7_080),
        size: lots(size),
        own: None,
    }
}

/// A view of a book `width` ticks wide at `bid`, `held` of a 1,000-lot cap,
/// with the oracle `gap_ppm` off the mid.
fn view(bid: u64, width: u64, held_lots: i64, momentum_ppm: i64, gap_ppm: i64) -> View {
    let mid_doubled = (2 * bid + width) as i128;
    let oracle =
        (mid_doubled * (PPM_WHOLE as i128 + gap_ppm as i128) / (2 * PPM_WHOLE as i128)) as u64;
    View {
        best_bid: ticks(bid),
        best_ask: ticks(bid + width),
        oracle: ticks(oracle),
        held: held(held_lots),
        cap: lots(1_000),
        momentum_ppm,
    }
}

fn views() -> impl Strategy<Value = View> {
    (
        6_000u64..7_000,
        1u64..8,
        -1_000i64..=1_000,
        -2_000i64..2_000,
        -3_000i64..3_000,
    )
        .prop_map(|(bid, width, held, momentum, gap)| view(bid, width, held, momentum, gap))
}

fn tapes() -> impl Strategy<Value = Vec<Trade>> {
    prop::collection::vec(
        (0u64..100, any::<bool>(), 1u64..50_000).prop_map(|(slot, buy, size)| {
            trade(slot, if buy { Side::Bid } else { Side::Ask }, size)
        }),
        0..60,
    )
}

proptest! {
    /// Whatever the view, the quotes stay off the book's far side and
    /// apart, and the side that adds goes past the inventory limit.
    #[test]
    fn touch_never_crosses(view in views()) {
        let config = TouchConfig::default();
        let t = touch_targets(&view, &config);
        prop_assert!(t.bid.is_none_or(|b| b < view.best_ask));
        prop_assert!(t.ask.is_none_or(|a| a > view.best_bid));
        if let (Some(b), Some(a)) = (t.bid, t.ask) { prop_assert!(b < a); }
        let inventory = view.held.get() * PPM_WHOLE / 1_000;
        prop_assert_eq!(t.bid.is_none(), inventory >= config.inventory_limit_ppm);
        prop_assert_eq!(t.ask.is_none(), inventory <= -config.inventory_limit_ppm);
    }

    /// A bid never improves on the touch by more than a tick, nor an ask: a
    /// maker joins or betters the book, it doesn't jump ahead.
    #[test]
    fn touch_stays_near_the_book(view in views()) {
        let t = touch_targets(&view, &TouchConfig::default());
        prop_assert!(t.bid.is_none_or(|b| b.get() <= view.best_bid.get() + 1));
        prop_assert!(t.ask.is_none_or(|a| a.get() + 1 >= view.best_ask.get()));
    }

    /// Pulling only ever removes a side.
    #[test]
    fn pulling_removes_and_never_adds(view in views()) {
        let t = touch_targets(&view, &TouchConfig::default());
        for pull in [Pull::Neither, Pull::Bids, Pull::Asks] {
            let p = t.without(pull);
            prop_assert!(p.bid.is_none() || p.bid == t.bid);
            prop_assert!(p.ask.is_none() || p.ask == t.ask);
        }
        prop_assert_eq!(t.without(Pull::Neither), t);
    }

    /// The flow is a share, its volume the window's, and mirroring the
    /// takers' sides mirrors it.
    #[test]
    fn flow_is_a_share_that_mirrors(tape in tapes(), slot in 0u64..110, window in 1u64..30) {
        let in_window: Vec<&Trade> = tape.iter().filter(|t| t.slot + window > slot && t.slot <= slot).collect();
        let flow = taker_flow(tape.iter(), VenueId::OWN, slot, window);
        prop_assert_eq!(flow.is_some(), !in_window.is_empty());
        let mirrored: Vec<Trade> = tape.iter().map(|t| Trade { taker_side: t.taker_side.opposite(), ..*t }).collect();
        if let (Some(f), Some(m)) = (flow, taker_flow(mirrored.iter(), VenueId::OWN, slot, window)) {
            prop_assert!((-PPM_WHOLE..=PPM_WHOLE).contains(&f.share_ppm));
            prop_assert_eq!(f.share_ppm, -m.share_ppm);
            let volume: u64 = in_window.iter().map(|t| t.size.get()).sum();
            prop_assert_eq!(f.volume.get(), volume);
        }
    }

    /// A guard pulls only past its threshold and enough volume, holds a pull
    /// exactly its hold, and quiet flow releases it after.
    #[test]
    fn the_guard_pulls_past_the_threshold_and_holds(
        share in -PPM_WHOLE..=PPM_WHOLE, volume in 0u64..10_000, slot in 0u64..1000, hold in 1u64..20,
    ) {
        let config = GuardConfig { threshold_ppm: 600_000, volume_min: lots(1_000), hold_slots: hold };
        let mut guard = Guard::new(config);
        let pull = guard.update(slot, Some(Flow { share_ppm: share, volume: lots(volume) }));
        let expected = match (volume >= 1_000, share) {
            (true, s) if s >= 600_000 => Pull::Asks,
            (true, s) if s <= -600_000 => Pull::Bids,
            _ => Pull::Neither,
        };
        prop_assert_eq!(pull, expected);
        for later in 1..hold {
            prop_assert_eq!(guard.update(slot + later, None), expected);
        }
        prop_assert_eq!(guard.update(slot + hold, None), Pull::Neither);
    }

    /// The momentum is the move from the window's first mid: zero for a
    /// flat market, and it forgets what left the window.
    #[test]
    fn momentum_is_the_move_over_its_window(bids in prop::collection::vec(100u64..20_000, 1..40), steps in 1usize..8) {
        let mids: Vec<Mid> = bids.iter().map(|&bid| mid(bid, bid + 1)).collect();
        let mut momentum = Momentum::new(steps);
        let mut last = 0;
        for &m in &mids { last = momentum.push(m); }
        let first = mids[mids.len().saturating_sub(steps + 1)];
        prop_assert_eq!(last, first.move_ppm(mids[mids.len() - 1]));
        let mut flat = Momentum::new(steps);
        for _ in 0..10 { prop_assert_eq!(flat.push(mid(6_650, 6_651)), 0); }
    }

    /// A requote is due for new prices or sizes, or once the quotes are old,
    /// and not otherwise.
    #[test]
    fn requotes_come_when_quotes_change_or_age(every in 1u64..50, gap in 0u64..100, bid in 2u64..10, moved in any::<bool>(), resized in any::<bool>()) {
        let mut requote = Requote::new(every);
        let first = Quotes { bid: Some((ticks(bid), lots(10))), ask: Some((ticks(bid + 2), lots(10))) };
        prop_assert!(requote.due(100, first));
        let mut next = first;
        if moved { next.bid = Some((ticks(bid - 1), lots(10))); }
        if resized { next.ask = Some((ticks(bid + 2), lots(5))); }
        prop_assert_eq!(requote.due(100 + gap, next), moved || resized || gap >= every);
    }

    /// Seen a step late, with every resting quote filling at random between
    /// steps, the position never passes the cap.
    #[test]
    fn a_position_seen_late_never_passes_the_cap(fills in prop::collection::vec((any::<bool>(), any::<bool>()), 1..200), size in 50u64..1_000) {
        let sizing = Sizing { size: lots(size), cap: lots(1_000), size_min: lots(1) };
        let (mut position, mut seen) = (0i64, 0i64);
        let mut resting = Quotes { bid: None, ask: None };
        for (bid_fills, ask_fills) in fills {
            // The step decides on what it saw; then the trades since fill
            // what rested, and only after that does it see them.
            let placed = quotes(Targets { bid: Some(ticks(6_654)), ask: Some(ticks(6_655)) }, held(seen), sizing);
            let before = resting;
            resting = placed;
            if bid_fills && let Some((_, s)) = before.bid { position += s.get() as i64; }
            if ask_fills && let Some((_, s)) = before.ask { position -= s.get() as i64; }
            prop_assert!(position.abs() <= 1_000, "held {position}");
            seen = position;
        }
    }

    /// The lead is the move since the newest mid at least the window back,
    /// it waits for the window, and a gap forgets the history.
    #[test]
    fn the_lead_is_the_move_over_its_window(bids in prop::collection::vec(6_850u64..6_950, 1..30), window in 1u64..8) {
        let mids: Vec<Mid> = bids.iter().map(|&bid| mid(bid, bid + 1)).collect();
        let mut lead = Lead::new(window);
        let mut last = None;
        for (i, &m) in mids.iter().enumerate() {
            last = lead.push(i as u64, Some(m));
        }
        let n = mids.len() as u64;
        match last {
            Some(moved) => {
                prop_assert!(n > window);
                let first = mids[(n - 1 - window) as usize];
                prop_assert_eq!(moved, first.move_ppm(mids[mids.len() - 1]));
            }
            None => prop_assert!(n <= window),
        }
        prop_assert_eq!(lead.push(n, None), None);
        prop_assert_eq!(lead.push(n + 1, Some(mid(7_000, 7_001))), None);
    }

    /// A call is symmetric, and nothing under the threshold calls.
    #[test]
    fn lead_calls_are_symmetric(m in -1_000i64..1_000, threshold in 10i64..500) {
        let up = lead_call(Some(m), threshold);
        let down = lead_call(Some(-m), threshold);
        match up {
            Some(Pull::Asks) => prop_assert_eq!(down, Some(Pull::Bids)),
            Some(Pull::Bids) => prop_assert_eq!(down, Some(Pull::Asks)),
            _ => { prop_assert_eq!(up, None); prop_assert_eq!(down, None); prop_assert!(m.abs() < threshold); }
        }
        prop_assert_eq!(lead_call(None, threshold), None);
    }
}

/// A lead whose slots outrun its capacity keeps the window it needs.
#[test]
fn a_long_lead_keeps_its_window() {
    let mut lead = Lead::new(5);
    for slot in 0..200 {
        let moved = lead.push(slot, Some(mid(6_900, 6_901)));
        assert_eq!(moved, (slot >= 5).then_some(0));
    }
}

/// Found by the property test: a position already past the cap (a forced
/// fill) is only quoted back, never further.
#[test]
fn past_the_cap_only_the_way_back_is_quoted() {
    let sizing = Sizing {
        size: lots(500),
        cap: lots(1_000),
        size_min: lots(1),
    };
    let both = Targets {
        bid: Some(ticks(6_654)),
        ask: Some(ticks(6_655)),
    };
    let long = quotes(both, held(1_200), sizing);
    assert_eq!(
        (long.bid, long.ask),
        (None, Some((ticks(6_655), lots(500))))
    );
    let short = quotes(both, held(-1_200), sizing);
    assert_eq!(
        (short.bid, short.ask),
        (Some((ticks(6_654), lots(500))), None)
    );
}

#[test]
fn place_cancels_then_rests_post_only() {
    let market = crate::decide::Snapshot {
        limits: crate::decide::Limits {
            cap: lots(10_000),
            ..Default::default()
        },
        ..crate::decide::Snapshot::default()
    };
    let mut sheet = crate::decide::Orders::for_snapshot(&market);
    place(
        &mut sheet,
        Quotes {
            bid: None,
            ask: Some((ticks(6_655), lots(500))),
        },
    );
    let lines: Vec<Line> = sheet.lines().collect();
    assert_eq!(lines.len(), 2, "a cancel and the ask");
    assert_eq!(lines[0].order, Order::CancelAll);
    assert_eq!(lines[1].options.time_in_force, TimeInForce::PostOnly);
}

#[test]
fn a_venue_mid_needs_both_sides() {
    let reference = crate::decide::VenueView {
        id: VenueId::new(1).unwrap(),
        best_bid: Some(ticks(69_040)),
        best_ask: Some(ticks(69_060)),
        depth: None,
        position: None,
        cap: Size::ZERO,
        orders: Window::new(),
        liquidity: Window::new(),
        lending: None,
        pool_units: false,
        scale: crate::decide::Scale::POOL,
    };
    assert_eq!(
        venue_mid(&crate::decide::Venue(reference)),
        Some(mid(69_040, 69_060))
    );
    let one_sided = crate::decide::VenueView {
        best_ask: None,
        ..reference
    };
    assert_eq!(venue_mid(&crate::decide::Venue(one_sided)), None);
}

#[test]
fn own_taker_trades_are_left_out() {
    let mine = Trade {
        own: Some(Role::Taker),
        ..trade(10, Side::Bid, 5)
    };
    let tape = [mine, trade(10, Side::Ask, 1)];
    let flow = taker_flow(tape.iter(), VenueId::OWN, 10, 4).unwrap();
    assert_eq!(flow.share_ppm, -PPM_WHOLE);
    assert_eq!(flow.volume, lots(1));
    // A trade where the strategy made is still the taker's flow.
    let made = Trade {
        own: Some(Role::Maker),
        ..trade(10, Side::Bid, 2)
    };
    assert_eq!(
        taker_flow([made].iter(), VenueId::OWN, 10, 4)
            .unwrap()
            .share_ppm,
        PPM_WHOLE
    );
    // Another venue's trades are its own flow.
    let elsewhere = Trade {
        venue: VenueId::new(1).unwrap(),
        ..trade(10, Side::Bid, 2)
    };
    assert_eq!(taker_flow([elsewhere].iter(), VenueId::OWN, 10, 4), None);
}

#[test]
fn a_turn_in_the_flow_turns_the_pull_at_once() {
    let mut guard = Guard::new(GuardConfig {
        threshold_ppm: 600_000,
        volume_min: Size::ZERO,
        hold_slots: 10,
    });
    let buying = Some(Flow {
        share_ppm: 900_000,
        volume: lots(3),
    });
    let selling = Some(Flow {
        share_ppm: -900_000,
        volume: lots(3),
    });
    assert_eq!(guard.update(1, buying), Pull::Asks);
    assert_eq!(guard.update(2, selling), Pull::Bids);
    assert_eq!(guard.update(11, None), Pull::Bids);
    assert_eq!(guard.update(12, None), Pull::Neither);
}

/// The book maker's own cases, in ticks of a cent.
#[test]
fn the_book_makers_cases_hold() {
    let config = TouchConfig::default();
    let at = |bid: u64, ask: u64| View {
        best_bid: ticks(bid),
        best_ask: ticks(ask),
        oracle: ticks((bid + ask) / 2),
        held: Position::ZERO,
        cap: lots(1_000),
        momentum_ppm: 0,
    };
    let t = |v: View| touch_targets(&v, &config);
    let targets = |bid: u64, ask: u64| Targets {
        bid: Some(ticks(bid)),
        ask: Some(ticks(ask)),
    };
    assert_eq!(t(at(6_654, 6_655)), targets(6_654, 6_655));
    assert_eq!(t(at(6_650, 6_655)), targets(6_651, 6_654));
    assert_eq!(t(at(6_650, 6_652)), targets(6_650, 6_652));
    // The oracle at 66.445 is 15 bp under the mid: both sides step back.
    assert_eq!(
        t(View {
            oracle: ticks(6_644),
            ..at(6_654, 6_655)
        }),
        targets(6_653, 6_656)
    );
    assert_eq!(
        t(View {
            held: held(400),
            ..at(6_654, 6_655)
        }),
        targets(6_652, 6_655)
    );
    assert_eq!(
        t(View {
            momentum_ppm: 400,
            ..at(6_654, 6_655)
        }),
        targets(6_654, 6_657)
    );
}

/// A session with nothing in it, for a reader.
fn bare_session() -> crate::decide::Session {
    crate::decide::Session {
        steps: 1,
        slots_per_step: 1,
        start_slot: 0,
        end_slot: 1,
        reports: crate::Reports::default(),
        symbol: String::new(),
        start_mark: Price::ZERO,
        start_oracle: Price::ZERO,
        limits: crate::decide::Limits::default(),
        seed: 0,
        scale: crate::decide::Scale::POOL,
        venues: Vec::new(),
        mandate: crate::Mandate::perp("phoenix", "SOL", 1.0, 1.0),
        authority: None,
        metadata: String::new(),
        vars: Vec::new(),
        applies_tx_options: false,
    }
}

#[test]
fn a_tape_watch_keeps_its_venues_trades() {
    use crate::decide::{FakeHost, Feed, Reader, Snapshot};
    let other = VenueId::new(1).unwrap();
    let elsewhere = Trade {
        venue: other,
        ..trade(10, Side::Ask, 7)
    };
    let snapshot = Snapshot {
        tape: Window::of([trade(9, Side::Bid, 2), elsewhere, trade(10, Side::Bid, 3)]),
        ..Snapshot::default()
    };
    let session = bare_session();
    let mut host = FakeHost::default();
    let mut reader = Reader::new(&mut host, &session, 10).with_snapshot(&snapshot);
    let tape = Tape::read(&VenueId::OWN, &mut reader).unwrap();
    assert_eq!(tape.trades.len(), 2, "the other venue's trade is its own");
    let flow = tape.flow(10, 4).unwrap();
    assert_eq!((flow.share_ppm, flow.volume.get()), (PPM_WHOLE, 5));
    let mut unread = Reader::new(&mut host, &session, 10);
    assert_eq!(
        Tape::read(&VenueId::OWN, &mut unread),
        Err(crate::decide::FeedError::Unavailable)
    );
}
