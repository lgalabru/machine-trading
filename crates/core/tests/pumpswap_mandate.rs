//! The proposed PumpSwap profile uses existing mandate semantics. These
//! tests audit synthetic observations; they do not establish venue support.

use mtx_core::{
    Side,
    mandate::{
        AuditFailure, Mandate, Observed, ObservedFill, ObservedTransaction, TransactionOutcome,
        Version,
    },
};

const EXAMPLE: &str = include_str!("../../../specs/examples/pumpswap-bounded-position.json");

fn mandate() -> Mandate {
    let mandate: Mandate = serde_json::from_str(EXAMPLE).expect("documented mandate parses");
    assert_eq!(mandate.validate(), Ok(()));
    assert_eq!(mandate.minimal_version(), Version::V0_3_0);
    mandate
}

fn receipt(outcome: TransactionOutcome, other_holdings_usd: Option<f64>) -> ObservedTransaction {
    ObservedTransaction {
        signature: "synthetic-receipt".into(),
        slot: 100,
        outcome,
        fee_usd: 0.01,
        priority_fee_usd: 0.0,
        tip_usd: 0.0,
        other_holdings_usd,
        flash_borrows: vec![],
    }
}

#[test]
fn documented_template_round_trips_without_execution_policy_fields() {
    let mandate = mandate();
    assert_eq!(mandate.universe.len(), 1);
    assert_eq!(mandate.universe[0].instrument.venue, "pump");
    let encoded = serde_json::to_string(&mandate).expect("serializes");
    let decoded: Mandate = serde_json::from_str(&encoded).expect("reads back");
    assert_eq!(decoded, mandate);
    assert_eq!(mandate.audit(&Observed::default()).failure(), None);
}

#[test]
fn position_cap_counts_existing_inventory() {
    let mandate = mandate();
    let instrument = &mandate.universe[0].instrument;
    let mut observed = Observed::default();
    observed.begin(instrument, 900.0);
    observed.record(instrument, 1000.0);
    assert_eq!(mandate.audit(&observed).failure(), None);
    observed.record(instrument, 1001.0);
    assert!(matches!(
        mandate.audit(&observed).failure(),
        Some(AuditFailure::Violated(
            mtx_core::mandate::Violation::Position { .. }
        ))
    ));
}

#[test]
fn price_ceiling_is_absolute_and_does_not_impose_an_exit_floor() {
    let mandate = mandate();
    let mut observed = Observed::default();
    observed.fills = vec![ObservedFill {
        instrument: mandate.universe[0].instrument.clone(),
        side: Side::Buy,
        price: 0.0001,
        worst_price: 0.0001,
    }];
    assert_eq!(mandate.audit(&observed).failure(), None);
    observed.fills[0].price = 0.000101;
    observed.fills[0].worst_price = 0.000101;
    assert!(matches!(
        mandate.audit(&observed).failure(),
        Some(AuditFailure::Violated(
            mtx_core::mandate::Violation::Price { .. }
        ))
    ));
    observed.fills[0].side = Side::Sell;
    observed.fills[0].price = 0.000001;
    observed.fills[0].worst_price = 0.000001;
    assert_eq!(mandate.audit(&observed).failure(), None);
}

#[test]
fn later_exit_does_not_erase_an_inventory_breach() {
    let mandate = mandate();
    let mut exit = receipt(TransactionOutcome::Landed, Some(0.0));
    exit.signature = "synthetic-exit".into();
    let mut observed = Observed::default();
    observed.transactions = vec![receipt(TransactionOutcome::Landed, Some(20.0)), exit];
    assert_eq!(mandate.audit(&observed).failure(), None);
    observed.transactions[0].other_holdings_usd = Some(20.01);
    assert!(matches!(
        mandate.audit(&observed).failure(),
        Some(AuditFailure::Violated(
            mtx_core::mandate::Violation::Inventory { .. }
        ))
    ));
    observed.transactions[0].other_holdings_usd = None;
    assert!(matches!(
        mandate.audit(&observed).failure(),
        Some(AuditFailure::Unverifiable(
            mtx_core::mandate::EvidenceGap::Inventory { .. }
        ))
    ));
}

#[test]
fn failed_transaction_costs_count_without_inventing_inventory() {
    let mandate = mandate();
    let mut transaction = receipt(TransactionOutcome::Failed, None);
    transaction.fee_usd = 1.0;
    let mut observed = Observed::default();
    observed.transactions = vec![transaction];
    assert_eq!(mandate.audit(&observed).failure(), None);
    observed.transactions[0].priority_fee_usd = 0.01;
    assert!(matches!(
        mandate.audit(&observed).failure(),
        Some(AuditFailure::Violated(
            mtx_core::mandate::Violation::Costs { .. }
        ))
    ));
}

#[test]
fn a_different_pool_is_outside_the_named_allowance() {
    let mandate = mandate();
    let mut other_pool = mandate.universe[0].instrument.clone();
    other_pool.symbol = "11111111111111111111111111111111".into();
    let mut observed = Observed::default();
    observed.record(&other_pool, 1.0);
    assert!(matches!(
        mandate.audit(&observed).failure(),
        Some(AuditFailure::Violated(
            mtx_core::mandate::Violation::OutsideUniverse { .. }
        ))
    ));
}
