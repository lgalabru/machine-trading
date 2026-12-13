use mtx_kit::{
    Strategy as _,
    decide::{Account, Clock, Limits, Order, Prices, TimeInForce, VenueView, Window},
};
use proptest::prelude::*;

use super::*;

/// A thousand lots a SOL and a tenth of a SOL cap: Phoenix's SOL.
const LOTS_PER_UNIT: u64 = 1_000;
const CAP: u64 = 100;

/// The reference's place in the session.
fn reference() -> VenueId {
    VenueId::new(1).unwrap()
}

fn ticks(count: u64) -> Ticks {
    Ticks::new(count).unwrap()
}

fn watching() -> Watching {
    Watching::new(
        Lots::new(CAP).unwrap(),
        Lots::new(LOTS_PER_UNIT).unwrap(),
        Some(reference()),
    )
}

/// Phoenix's book at 69.00/69.01, and the reference's mid in cents, a cent
/// wide, if it has one.
fn market(slot: u64, reference_mid_cents: Option<u64>) -> Market {
    let views = reference_mid_cents.map(|mid| VenueView {
        id: reference(),
        best_bid: Some(ticks(2 * mid - 1)),
        best_ask: Some(ticks(2 * mid + 1)),
        depth: None,
        position: None,
        cap: Lots::ZERO,
        orders: Window::new(),
        liquidity: Window::new(),
        lending: None,
        pool_units: false,
    });
    Market {
        clock: Clock {
            slot,
            ..Clock::default()
        },
        prices: Prices {
            best_bid: Some(ticks(6_900)),
            best_ask: Some(ticks(6_901)),
            oracle: ticks(6_900),
            ..Prices::default()
        },
        account: Account::default(),
        limits: Limits {
            cap: Lots::new(CAP).unwrap(),
            ..Limits::default()
        },
        venues: Window::of(views),
        ..Market::default()
    }
}

/// The sides a step rested, after which `state` is the next state.
fn sides(state: &mut Watching, market: &Market) -> Vec<Side> {
    let mut sheet = Sheet::for_market(market);
    *state = LeadMaker.decide(state, market, &(), &mut sheet);
    sheet
        .lines()
        .filter_map(|line| match line.order {
            Order::Rest { side, .. } => Some(side),
            _ => None,
        })
        .collect()
}

/// The exchange rising a tick pulls the asks, falling pulls the bids, and
/// both come back once the hold is over.
#[test]
fn an_exchange_move_pulls_the_side_it_runs_into() {
    let mut state = watching();
    for slot in 100..106 {
        sides(&mut state, &market(slot, Some(6_900)));
    }
    assert_eq!(
        sides(&mut state, &market(106, Some(6_902))),
        vec![Side::Bid]
    );
    let mut state = watching();
    for slot in 100..106 {
        sides(&mut state, &market(slot, Some(6_900)));
    }
    assert_eq!(
        sides(&mut state, &market(106, Some(6_898))),
        vec![Side::Ask]
    );
    // Flat after: the pull holds 3 slots, then both sides come back.
    for slot in 107..109 {
        sides(&mut state, &market(slot, Some(6_898)));
    }
    let back = sides(&mut state, &market(115, Some(6_898)));
    assert_eq!(back.len(), 2, "{back:?}");
}

/// No reference: it quotes as the flow maker, both sides.
#[test]
fn without_a_reference_it_quotes_both_sides() {
    assert_eq!(sides(&mut watching(), &market(100, None)).len(), 2);
    let unknown = Watching::new(
        Lots::new(CAP).unwrap(),
        Lots::new(LOTS_PER_UNIT).unwrap(),
        None,
    );
    assert_eq!(sides(&mut { unknown }, &market(100, Some(6_900))).len(), 2);
}

proptest! {
    /// Whatever the exchange does, it never quotes across Phoenix's book and
    /// never sends anything but post-only rests and cancels.
    #[test]
    fn it_never_crosses_whatever_the_exchange_does(path in prop::collection::vec(prop::option::of(6_850u64..6_950), 1..30)) {
        let mut state = watching();
        for (i, mid) in path.iter().enumerate() {
            let market = market(100 + i as u64, *mid);
            let mut sheet = Sheet::for_market(&market);
            state = LeadMaker.decide(&state, &market, &(), &mut sheet);
            for line in sheet.lines() {
                match line.order {
                    Order::Rest { side: Side::Bid, price, .. } => {
                        prop_assert_eq!(line.options.time_in_force, TimeInForce::PostOnly);
                        prop_assert!(price < ticks(6_901));
                    }
                    Order::Rest { side: Side::Ask, price, .. } => {
                        prop_assert_eq!(line.options.time_in_force, TimeInForce::PostOnly);
                        prop_assert!(price > ticks(6_900));
                    }
                    Order::CancelAll => {}
                    other => prop_assert!(false, "it sent {other:?}"),
                }
            }
        }
    }
}
