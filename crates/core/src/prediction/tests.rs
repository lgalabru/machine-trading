use super::*;

fn fixture() -> Replay {
    serde_json::from_str(include_str!("fixtures/forecast.json")).expect("checked public replay")
}

#[test]
fn measured_forecast_replay_conserves_collateral_and_audits() {
    let replay = fixture();
    assert!(replay.validate().is_ok());
    assert_eq!(replay.audit(), Ok(AuditOutcome::Compliant));
    assert_eq!(
        replay.frames.last().expect("frames").cash_atoms,
        102_500_000
    );
    assert_eq!(
        replay.frames.last().expect("frames").treasury_atoms,
        997_500_000
    );
}

#[test]
fn another_venue_uses_the_same_contract_without_an_adapter_branch() {
    let mut replay = fixture();
    replay.listing.venue = "synthetic-other-venue".into();
    replay.listing.yes.venue = replay.listing.venue.clone();
    replay.listing.no.venue = replay.listing.venue.clone();
    for allowance in &mut replay.mandate.universe {
        allowance.instrument.venue = replay.listing.venue.clone();
    }
    assert!(replay.validate().is_ok());
    assert_eq!(replay.audit(), Ok(AuditOutcome::Compliant));
    replay.listing.no.venue = "wrong-venue".into();
    assert!(replay.validate().is_err());
}

#[test]
fn position_and_side_violations_use_the_existing_auditor() {
    let mut replay = fixture();
    replay.mandate.universe[0].max_position = 9.0;
    assert!(matches!(replay.audit(), Ok(AuditOutcome::Violated(_))));
    let mut replay = fixture();
    replay.mandate.universe[0].sides = Some(vec![Side::Sell]);
    assert!(matches!(replay.audit(), Ok(AuditOutcome::Violated(_))));
}

#[test]
fn missing_evidence_never_passes() {
    let mut replay = fixture();
    replay.mandate.universe[0].max_buy_price = Some(0.6);
    assert!(replay.audit().is_err());
    let mut replay = fixture();
    replay.mandate.limits.max_drawdown_usd = Some(20.0);
    assert!(replay.audit().is_err());
}

#[test]
fn swapped_outcomes_and_losing_redemption_are_rejected() {
    let mut replay = fixture();
    std::mem::swap(&mut replay.listing.yes, &mut replay.listing.no);
    assert!(replay.validate().is_err());
    let mut replay = fixture();
    replay.frames[5].yes_atoms = 0;
    assert!(replay.validate().is_err());
}

#[test]
fn forged_observation_and_bad_collateral_are_rejected() {
    let mut replay = fixture();
    replay.frames[1].action = Action::Observe;
    assert!(replay.validate().is_err());
    let mut replay = fixture();
    replay.frames[1].cash_atoms += 1;
    assert!(replay.validate().is_err());
}

#[test]
fn bounds_and_future_quotes_are_rejected() {
    let mut replay = fixture();
    replay.frames[1].quote_slot = Some(replay.frames[1].slot + 1);
    assert!(replay.validate().is_err());
    let mut replay = fixture();
    replay
        .frames
        .resize(FRAMES_MAX + 1, replay.frames[0].clone());
    assert!(replay.validate().is_err());
    let mut replay = fixture();
    replay.contract.question = "x".repeat(TEXT_BYTES_MAX + 1);
    assert!(replay.validate().is_err());
}

#[test]
fn incompatible_versions_and_unknown_fields_are_refused() {
    let mut value = serde_json::to_value(fixture()).expect("serialize");
    value["schema"] = "mtx-prediction-replay-2".into();
    assert!(serde_json::from_value::<Replay>(value).is_err());
    let mut value = serde_json::to_value(fixture()).expect("serialize");
    value["live_authorized"] = true.into();
    assert!(serde_json::from_value::<Replay>(value).is_err());
}

#[test]
fn mislabeled_trade_direction_is_rejected_before_rendering() {
    let mut replay = fixture();
    replay.frames[1].action = Action::SellYes;
    assert!(replay.validate().is_err());
    replay.frames[1].action = Action::BuyNo;
    assert!(replay.validate().is_err());
}
