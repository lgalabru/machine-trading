use mtx_kit::{Driver, Intent, Side as OrderSide, step_offline};
use proptest::prelude::*;

use super::*;

/// A tenth of a SOL cap, in lots of a thousandth and ticks of a cent:
/// Phoenix's SOL.
const CAP: f64 = 0.1;

/// The main market's name in the session.
const MAIN: &str = "phoenix:perp:SOL";

fn session(with_reference: bool) -> mtx_kit::Session {
    let venue = |id: &str, kind| mtx_kit::VenueInfo {
        id: id.into(),
        kind,
        address: None,
        tradable: true,
    };
    let mut venues = vec![venue(MAIN, mtx_kit::InterfaceKind::Perp)];
    if with_reference {
        venues.push(venue(REFERENCE, mtx_kit::InterfaceKind::Spot));
    }
    mtx_kit::Session {
        steps: 100,
        slots_per_step: 1,
        start_slot: 0,
        end_slot: 100,
        symbol: "SOL".into(),
        start_mark: 69.0,
        start_oracle: 69.0,
        cap: CAP,
        max_drawdown: 50.0,
        mandate: mtx_kit::Mandate::perp("phoenix", "SOL", CAP, 50.0),
        venue: String::new(),
        authority: String::new(),
        vars: Vec::new(),
        seed: 0,
        venues,
        reports: mtx_kit::Reports::default(),
        applies_tx_options: false,
    }
}

fn maker(with_reference: bool) -> Driver<LeadMaker> {
    let scale = Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap();
    let mut driver = Driver::with_scale(LeadMaker::default(), scale);
    driver.start(&session(with_reference)).unwrap();
    driver
}

/// Phoenix's book at 69.00/69.01, and the reference's mid, a cent wide, if
/// it has one.
fn market(slot: u64, reference: Option<f64>) -> mtx_kit::Market {
    let mut venues = vec![mtx_kit::VenueView {
        id: MAIN.into(),
        best_bid: Some(69.00),
        best_ask: Some(69.01),
        ..Default::default()
    }];
    if let Some(mid) = reference {
        venues.push(mtx_kit::VenueView {
            id: REFERENCE.into(),
            best_bid: Some(mid - 0.005),
            best_ask: Some(mid + 0.005),
            ..Default::default()
        });
    }
    mtx_kit::Market {
        slot,
        mark: 69.0,
        oracle: 69.0,
        index: 69.0,
        best_bid: Some(69.00),
        best_ask: Some(69.01),
        cap: CAP,
        venues,
        ..mtx_kit::Market::default()
    }
}

/// The sides a step rested.
fn sides(driver: &mut Driver<LeadMaker>, market: &mtx_kit::Market) -> Vec<OrderSide> {
    step_offline(driver, market)
        .unwrap()
        .into_iter()
        .filter_map(|intent| match intent {
            Intent::Limit { side, .. } => Some(side),
            _ => None,
        })
        .collect()
}

/// The exchange rising a tick pulls the asks, falling pulls the bids, and
/// both come back once the hold is over.
#[test]
fn an_exchange_move_pulls_the_side_it_runs_into() {
    let mut driver = maker(true);
    for slot in 100..106 {
        sides(&mut driver, &market(slot, Some(69.00)));
    }
    assert_eq!(
        sides(&mut driver, &market(106, Some(69.02))),
        vec![OrderSide::Bid]
    );
    let mut driver = maker(true);
    for slot in 100..106 {
        sides(&mut driver, &market(slot, Some(69.00)));
    }
    assert_eq!(
        sides(&mut driver, &market(106, Some(68.98))),
        vec![OrderSide::Ask]
    );
    // Flat after: the pull holds 3 slots, then both sides come back.
    for slot in 107..109 {
        sides(&mut driver, &market(slot, Some(68.98)));
    }
    let back = sides(&mut driver, &market(115, Some(68.98)));
    assert_eq!(back.len(), 2, "{back:?}");
}

/// No reference: it quotes as the flow maker, both sides.
#[test]
fn without_a_reference_it_quotes_both_sides() {
    assert_eq!(sides(&mut maker(true), &market(100, None)).len(), 2);
    let mut unlisted = maker(false);
    for slot in 100..106 {
        sides(&mut unlisted, &market(slot, Some(69.00)));
    }
    let moved = sides(&mut unlisted, &market(106, Some(69.20)));
    // The listed maker pulls its asks here; this one keeps its quotes, so
    // nothing is due.
    assert!(
        moved.is_empty(),
        "a reference the session doesn't list isn't seen: {moved:?}"
    );
}

proptest! {
    /// Whatever the exchange does, it never quotes across Phoenix's book and
    /// never sends anything but post-only rests and cancels.
    #[test]
    fn it_never_crosses_whatever_the_exchange_does(path in prop::collection::vec(prop::option::of(6_850u64..6_950), 1..30)) {
        let mut driver = maker(true);
        for (i, cents) in path.iter().enumerate() {
            let market = market(100 + i as u64, cents.map(|cents| cents as f64 / 100.0));
            for intent in step_offline(&mut driver, &market).unwrap() {
                match intent {
                    Intent::Limit { side: OrderSide::Bid, price, .. } => prop_assert!(price < 69.01 - 1e-9),
                    Intent::Limit { side: OrderSide::Ask, price, .. } => prop_assert!(price > 69.00 + 1e-9),
                    Intent::CancelAll => {}
                    other => prop_assert!(false, "it sent {other:?}"),
                }
            }
        }
    }
}
