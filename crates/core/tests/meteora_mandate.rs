//! Synthetic caller-supplied mandate, with no operator identifiers.
use mtx_core::{
    Side,
    mandate::{Mandate, Observed, ObservedFill},
};
#[test]
fn documented_exit_mandate_rejects_buys_and_wrong_pools() {
    let mandate: Mandate =
        serde_json::from_str(include_str!("../../../specs/examples/meteora-exit.json")).unwrap();
    mandate.validate().unwrap();
    let mut observed = Observed::default();
    observed.fills.push(ObservedFill {
        instrument: mandate.universe[0].instrument.clone(),
        side: Side::Sell,
        price: 0.5,
        worst_price: 0.5,
    });
    assert!(mandate.audit(&observed).failure().is_none());
    observed.fills[0].side = Side::Buy;
    assert!(mandate.audit(&observed).failure().is_some());
    observed.fills[0].side = Side::Sell;
    observed.fills[0].instrument.symbol = "11111111111111111111111111111115".into();
    assert!(mandate.audit(&observed).failure().is_some());
}
