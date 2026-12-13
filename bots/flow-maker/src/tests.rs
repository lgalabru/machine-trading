use mtx_kit::{Driver, Intent, Side as OrderSide, step_offline};
use proptest::prelude::*;

use super::*;

/// A tenth of a SOL cap, in lots of a thousandth and ticks of a cent:
/// Phoenix's SOL.
const CAP: f64 = 0.1;

fn session() -> mtx_kit::Session {
    mtx_kit::Session {
        steps: 100,
        slots_per_step: 2,
        start_slot: 0,
        end_slot: 200,
        symbol: "SOL".into(),
        start_mark: 70.8,
        start_oracle: 70.8,
        cap: CAP,
        max_drawdown: 50.0,
        mandate: mtx_kit::Mandate::perp("phoenix", "SOL", CAP, 50.0),
        venue: String::new(),
        authority: String::new(),
        vars: Vec::new(),
        seed: 0,
        venues: Vec::new(),
        reports: mtx_kit::Reports::default(),
        applies_tx_options: false,
    }
}

fn maker() -> Driver<FlowMaker> {
    let scale = Scale::new(1_000.0, 100.0, 1_000_000.0).unwrap();
    let mut driver = Driver::with_scale(FlowMaker::default(), scale);
    driver.start(&session()).unwrap();
    driver
}

/// A taker's trade of `units` SOL: buying if `buy`.
fn trade(slot: u64, buy: bool, units: f64) -> mtx_kit::turns::Trade {
    mtx_kit::turns::Trade {
        venue: String::new(),
        market: None,
        side: if buy {
            mtx_kit::core::Side::Buy
        } else {
            mtx_kit::core::Side::Sell
        },
        price: 70.8,
        base: units,
        slot,
        taker: None,
        maker: None,
        own: None,
    }
}

/// A host market at 70.80/70.81 with this tape on the main market.
fn market(slot: u64, tape: Vec<mtx_kit::turns::Trade>, held: f64) -> mtx_kit::Market {
    mtx_kit::Market {
        slot,
        mark: 70.8,
        oracle: 70.8,
        index: 70.8,
        best_bid: Some(70.80),
        best_ask: Some(70.81),
        cap: CAP,
        position: mtx_kit::Position {
            size: held,
            entry_usd: 70.8,
        },
        venues: vec![mtx_kit::VenueView {
            id: String::new(),
            best_bid: Some(70.80),
            best_ask: Some(70.81),
            tape: Some(tape),
            ..Default::default()
        }],
        ..mtx_kit::Market::default()
    }
}

/// The resting orders a step sent: (side, price, size).
fn rests(driver: &mut Driver<FlowMaker>, market: &mtx_kit::Market) -> Vec<(OrderSide, f64, f64)> {
    step_offline(driver, market)
        .unwrap()
        .into_iter()
        .filter_map(|intent| match intent {
            Intent::Limit { side, price, size } => Some((side, price, size)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_quiet_tape_quotes_both_sides_at_the_touch() {
    let sent = rests(&mut maker(), &market(100, Vec::new(), 0.0));
    assert_eq!(
        sent,
        vec![(OrderSide::Bid, 70.80, 0.05), (OrderSide::Ask, 70.81, 0.05)]
    );
}

#[test]
fn takers_buying_pull_the_asks_and_selling_the_bids() {
    let buying = vec![trade(98, true, 2.0), trade(99, true, 1.0)];
    let sent = rests(&mut maker(), &market(100, buying, 0.0));
    assert_eq!(
        sent.iter().map(|s| s.0).collect::<Vec<_>>(),
        vec![OrderSide::Bid]
    );
    let selling = vec![trade(99, false, 3.0)];
    let sent = rests(&mut maker(), &market(100, selling, 0.0));
    assert_eq!(
        sent.iter().map(|s| s.0).collect::<Vec<_>>(),
        vec![OrderSide::Ask]
    );
}

#[test]
fn a_pull_holds_then_both_sides_come_back() {
    let mut driver = maker();
    rests(&mut driver, &market(100, vec![trade(99, true, 3.0)], 0.0));
    // Still held, nothing new on the tape: no requote (targets unchanged).
    assert!(rests(&mut driver, &market(102, Vec::new(), 0.0)).is_empty());
    let back = rests(
        &mut driver,
        &market(100 + GUARD_HOLD_SLOTS, Vec::new(), 0.0),
    );
    assert_eq!(back.len(), 2);
}

#[test]
fn a_trickle_mixed_flow_or_its_own_taking_pulls_nothing() {
    let trickle = vec![trade(99, true, 0.2)];
    assert_eq!(rests(&mut maker(), &market(100, trickle, 0.0)).len(), 2);
    let mixed = vec![trade(98, true, 2.0), trade(99, false, 1.5)];
    assert_eq!(rests(&mut maker(), &market(100, mixed, 0.0)).len(), 2);
    let mine = mtx_kit::turns::Trade {
        own: Some(mtx_kit::turns::Role::Taker),
        ..trade(99, true, 3.0)
    };
    assert_eq!(rests(&mut maker(), &market(100, vec![mine], 0.0)).len(), 2);
}

proptest! {
    /// Whatever the takers did and whatever it holds, it never quotes
    /// across the book, never adds past the cap, and never takes.
    #[test]
    fn it_never_crosses_takes_or_overfills(
        trades in prop::collection::vec((90u64..101, any::<bool>(), 0.001f64..20.0), 0..30),
        held_lots in -120i64..120,
    ) {
        let tape = trades.into_iter().map(|(slot, buy, units)| trade(slot, buy, (units * 1_000.0).round() / 1_000.0)).collect();
        let held = held_lots as f64 / 1_000.0;
        let mut driver = maker();
        for intent in step_offline(&mut driver, &market(100, tape, held)).unwrap() {
            match intent {
                Intent::Limit { side: OrderSide::Bid, price, size } => {
                    prop_assert!(price < 70.81 - 1e-9);
                    prop_assert!(held + size <= CAP + 1e-9);
                }
                Intent::Limit { side: OrderSide::Ask, price, size } => {
                    prop_assert!(price > 70.80 + 1e-9);
                    prop_assert!(held - size >= -CAP - 1e-9);
                }
                Intent::CancelAll => {}
                other => prop_assert!(false, "it sent {other:?}"),
            }
        }
    }
}
