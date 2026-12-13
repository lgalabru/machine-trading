use mtx_kit::{
    Strategy as _,
    decide::{Account, Clock, Limits, Order, Prices, Role, TimeInForce, Trade, Window},
};
use proptest::prelude::*;

use super::*;

/// A thousand lots a SOL and a tenth of a SOL cap: Phoenix's SOL.
const LOTS_PER_UNIT: u64 = 1_000;
const CAP: u64 = 100;

fn ticks(count: u64) -> Ticks {
    Ticks::new(count).unwrap()
}

fn lots(count: u64) -> Lots {
    Lots::new(count).unwrap()
}

fn minding() -> Minding {
    Minding::new(lots(CAP), lots(LOTS_PER_UNIT))
}

/// A taker's trade of `units` SOL.
fn trade(slot: u64, side: Side, units: f64) -> Trade {
    Trade {
        venue: VenueId::OWN,
        slot,
        taker_side: side,
        price: ticks(7_080),
        size: lots((units * LOTS_PER_UNIT as f64).round() as u64),
        own: None,
    }
}

/// A book at 70.80/70.81, in ticks of a cent.
fn market(slot: u64, tape: Vec<Trade>, held: i64) -> Market {
    Market {
        clock: Clock {
            slot,
            ..Clock::default()
        },
        prices: Prices {
            best_bid: Some(ticks(7_080)),
            best_ask: Some(ticks(7_081)),
            oracle: ticks(7_080),
            ..Prices::default()
        },
        account: Account {
            position: SignedLots::new(held).unwrap(),
            ..Account::default()
        },
        limits: Limits {
            cap: lots(CAP),
            ..Limits::default()
        },
        tape: Window::of(tape),
        ..Market::default()
    }
}

/// The resting orders a step sent, after which `state` is the next state.
fn rests(state: &mut Minding, market: &Market) -> Vec<(Side, Ticks, Lots)> {
    let mut sheet = Sheet::for_market(market);
    *state = FlowMaker.decide(state, market, &(), &mut sheet);
    sheet
        .lines()
        .filter_map(|line| match line.order {
            Order::Rest { side, price, size } => Some((side, price, size)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_quiet_tape_quotes_both_sides_at_the_touch() {
    let sent = rests(&mut minding(), &market(100, Vec::new(), 0));
    assert_eq!(
        sent,
        vec![
            (Side::Bid, ticks(7_080), lots(50)),
            (Side::Ask, ticks(7_081), lots(50))
        ]
    );
}

#[test]
fn takers_buying_pull_the_asks_and_selling_the_bids() {
    let buying = vec![trade(98, Side::Bid, 2.0), trade(99, Side::Bid, 1.0)];
    let sent = rests(&mut minding(), &market(100, buying, 0));
    assert_eq!(
        sent.iter().map(|s| s.0).collect::<Vec<_>>(),
        vec![Side::Bid]
    );
    let selling = vec![trade(99, Side::Ask, 3.0)];
    let sent = rests(&mut minding(), &market(100, selling, 0));
    assert_eq!(
        sent.iter().map(|s| s.0).collect::<Vec<_>>(),
        vec![Side::Ask]
    );
}

#[test]
fn a_pull_holds_then_both_sides_come_back() {
    let mut state = minding();
    rests(&mut state, &market(100, vec![trade(99, Side::Bid, 3.0)], 0));
    // Still held, nothing new on the tape: no requote (targets unchanged).
    assert!(rests(&mut state, &market(102, Vec::new(), 0)).is_empty());
    let back = rests(&mut state, &market(100 + GUARD_HOLD_SLOTS, Vec::new(), 0));
    assert_eq!(back.len(), 2);
}

#[test]
fn a_trickle_mixed_flow_or_its_own_taking_pulls_nothing() {
    let trickle = vec![trade(99, Side::Bid, 0.2)];
    assert_eq!(rests(&mut minding(), &market(100, trickle, 0)).len(), 2);
    let mixed = vec![trade(98, Side::Bid, 2.0), trade(99, Side::Ask, 1.5)];
    assert_eq!(rests(&mut minding(), &market(100, mixed, 0)).len(), 2);
    let mine = Trade {
        own: Some(Role::Taker),
        ..trade(99, Side::Bid, 3.0)
    };
    assert_eq!(rests(&mut minding(), &market(100, vec![mine], 0)).len(), 2);
}

proptest! {
    /// Whatever the takers did and whatever it holds, it never quotes
    /// across the book, never adds past the cap, and never takes.
    #[test]
    fn it_never_crosses_takes_or_overfills(
        trades in prop::collection::vec((90u64..101, any::<bool>(), 0.001f64..20.0), 0..30),
        held in -120i64..120,
    ) {
        let tape = trades
            .into_iter()
            .map(|(slot, buy, units)| trade(slot, if buy { Side::Bid } else { Side::Ask }, units))
            .collect();
        let market = market(100, tape, held);
        let mut sheet = Sheet::for_market(&market);
        FlowMaker.decide(&minding(), &market, &(), &mut sheet);
        for line in sheet.lines() {
            match line.order {
                Order::Rest { side: Side::Bid, price, size } => {
                    prop_assert_eq!(line.options.time_in_force, TimeInForce::PostOnly);
                    prop_assert!(price < ticks(7_081));
                    prop_assert!(held + size.get() as i64 <= CAP as i64);
                }
                Order::Rest { side: Side::Ask, price, size } => {
                    prop_assert_eq!(line.options.time_in_force, TimeInForce::PostOnly);
                    prop_assert!(price > ticks(7_080));
                    prop_assert!(held - size.get() as i64 >= -(CAP as i64));
                }
                Order::CancelAll => {}
                other => prop_assert!(false, "it sent {other:?}"),
            }
        }
    }
}
