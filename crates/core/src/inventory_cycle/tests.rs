use super::*;

fn policy() -> Policy {
    Policy {
        wallet: [1; 32],
        inventory_mint: [2; 32],
        settlement_mint: [3; 32],
        buy_input_units_max: 100,
        buy_reserved_units_max: 300,
        buy_attempts_max: 3,
        quote_age_ms_max: 100,
    }
}

fn intent(sequence: u64, side: Side, input_units: u64) -> Intent {
    Intent {
        sequence,
        transaction_digest: [sequence as u8; 32],
        side,
        input_units,
        input_mode: super::InputMode::Exact,
        output_units_min: 1,
        quoted_ms: 1000,
        last_valid_block_height: 10,
    }
}

fn receipt(intent: Intent, outcome: Outcome) -> Receipt {
    Receipt {
        sequence: intent.sequence,
        transaction_digest: intent.transaction_digest,
        finalized_slot: intent.sequence * 100,
        outcome,
    }
}

fn buy() -> State {
    let state = State::new(policy()).unwrap();
    let intent = intent(1, Side::Buy, 100);
    state
        .reserved(intent, 100, 1000)
        .unwrap()
        .settled(receipt(
            intent,
            Outcome::Filled {
                input_units: 100,
                output_units: 3,
            },
        ))
        .unwrap()
}

#[test]
fn partial_sales_conserve_cost_basis_without_rounding_profit() {
    let first = buy();
    assert_eq!(first.inventory_units(), 3);
    let sell = intent(2, Side::Sell, 1);
    let second = first
        .reserved(sell, 3, 1000)
        .unwrap()
        .settled(receipt(
            sell,
            Outcome::Filled {
                input_units: 1,
                output_units: 40,
            },
        ))
        .unwrap();
    assert_eq!(second.inventory_units(), 2);
    assert_eq!(second.cost_basis_settlement_units(), 67);
    assert_eq!(second.realized_settlement_units(), 7);
    let sell = intent(3, Side::Sell, 2);
    let flat = second
        .reserved(sell, 2, 1000)
        .unwrap()
        .settled(receipt(
            sell,
            Outcome::Filled {
                input_units: 2,
                output_units: 50,
            },
        ))
        .unwrap();
    assert_eq!(flat.inventory_units(), 0);
    assert_eq!(flat.cost_basis_settlement_units(), 0);
    assert_eq!(flat.realized_settlement_units(), -10);
    assert_eq!(flat.buy_reserved_units(), 100);
    assert!(flat.reserved(intent(4, Side::Buy, 100), 100, 1000).is_ok());
}

#[test]
fn pending_survives_recovery_and_blocks_every_new_intent() {
    let intent = intent(1, Side::Buy, 100);
    let pending = State::new(policy())
        .unwrap()
        .reserved(intent, 100, 1000)
        .unwrap();
    let bytes = pending.checkpoint().unwrap();
    let restored = State::restore(&bytes, &policy()).unwrap();
    assert_eq!(restored, pending);
    assert_eq!(restored.reserved(intent, 100, 1000), Err(Error::Pending));
    assert_eq!(restored.inventory_units(), 0);
    assert_eq!(restored.buy_attempts(), 1);
}

#[test]
fn invalid_receipt_preserves_pending_and_inventory() {
    let intent = intent(1, Side::Buy, 100);
    let pending = State::new(policy())
        .unwrap()
        .reserved(intent, 100, 1000)
        .unwrap();
    let good = receipt(
        intent,
        Outcome::Filled {
            input_units: 100,
            output_units: 3,
        },
    );
    for bad in [
        Receipt {
            transaction_digest: [7; 32],
            ..good
        },
        Receipt {
            sequence: 2,
            ..good
        },
        Receipt {
            finalized_slot: 0,
            ..good
        },
        receipt(
            intent,
            Outcome::Filled {
                input_units: 99,
                output_units: 3,
            },
        ),
        receipt(
            intent,
            Outcome::Filled {
                input_units: 100,
                output_units: 0,
            },
        ),
    ] {
        assert_eq!(pending.settled(bad), Err(Error::Receipt));
        assert_eq!(pending.pending(), Some(intent));
        assert_eq!(pending.inventory_units(), 0);
    }
    let settled = pending.settled(good).unwrap();
    assert_eq!(settled.settled(good).unwrap(), settled);
    let next = settled
        .reserved(super::tests::intent(2, Side::Sell, 3), 3, 1000)
        .unwrap();
    assert_eq!(next.settled(good).unwrap(), next);
}

#[test]
fn failed_and_expired_attempts_do_not_refund_buy_quota() {
    let mut state = State::new(policy()).unwrap();
    for sequence in 1..=3 {
        let intent = intent(sequence, Side::Buy, 100);
        state = state.reserved(intent, 100, 1000).unwrap();
        let outcome = if sequence == 1 {
            Outcome::Failed
        } else {
            Outcome::Expired {
                finalized_block_height: 11,
            }
        };
        if sequence > 1 {
            assert_eq!(
                state.settled(receipt(
                    intent,
                    Outcome::Expired {
                        finalized_block_height: 10
                    }
                )),
                Err(Error::Receipt)
            );
        }
        state = state.settled(receipt(intent, outcome)).unwrap();
    }
    assert_eq!(state.inventory_units(), 0);
    assert_eq!(state.buy_attempts(), 3);
    assert_eq!(state.buy_reserved_units(), 300);
    assert_eq!(
        state.reserved(intent(4, Side::Buy, 1), 100, 1000),
        Err(Error::Budget)
    );
}

#[test]
fn depleted_buy_budget_still_permits_inventory_exit() {
    let mut policy = policy();
    policy.buy_attempts_max = 1;
    let intent = intent(1, Side::Buy, 100);
    let held = State::new(policy)
        .unwrap()
        .reserved(intent, 100, 1000)
        .unwrap()
        .settled(receipt(
            intent,
            Outcome::Filled {
                input_units: 100,
                output_units: 3,
            },
        ))
        .unwrap();
    assert!(
        held.reserved(super::tests::intent(2, Side::Sell, 3), 3, 1000)
            .is_ok()
    );
    assert_eq!(
        held.reserved(super::tests::intent(2, Side::Buy, 1), 100, 1000),
        Err(Error::Inventory)
    );
}

#[test]
fn quote_balance_identity_and_quantity_boundaries() {
    let state = State::new(policy()).unwrap();
    let buy = intent(1, Side::Buy, 100);
    assert!(state.reserved(buy, 100, 1100).is_ok());
    assert_eq!(state.reserved(buy, 100, 1101), Err(Error::Quote));
    assert_eq!(state.reserved(buy, 100, 999), Err(Error::Quote));
    assert_eq!(state.reserved(buy, 99, 1000), Err(Error::Inventory));
    for bad in [
        Intent {
            input_units: 0,
            ..buy
        },
        Intent {
            output_units_min: 0,
            ..buy
        },
        Intent { sequence: 2, ..buy },
        Intent {
            transaction_digest: [0; 32],
            ..buy
        },
        Intent {
            last_valid_block_height: 0,
            ..buy
        },
    ] {
        assert_eq!(state.reserved(bad, 100, 1000), Err(Error::Intent));
    }
    assert_eq!(
        state.reserved(
            Intent {
                input_units: 101,
                ..buy
            },
            101,
            1000
        ),
        Err(Error::Budget)
    );
    assert_eq!(
        state.reserved(intent(1, Side::Sell, 1), 100, 1000),
        Err(Error::Inventory)
    );
}

#[test]
fn policy_and_checkpoint_tampering_are_rejected() {
    let state = buy();
    let bytes = state.checkpoint().unwrap();
    let mut other = policy();
    other.wallet = [4; 32];
    assert_eq!(State::restore(&bytes, &other), Err(Error::Policy));
    assert_eq!(
        State::restore(&vec![0; CHECKPOINT_BYTES_MAX + 1], &policy()),
        Err(Error::Checkpoint)
    );
    for (field, value) in [
        ("version", 2),
        ("buy_attempts", 0),
        ("buy_reserved_units", 0),
        ("cost_basis_settlement_units", 0),
        ("sequence", 0),
    ] {
        let mut wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        wire[field] = value.into();
        assert!(State::restore(&serde_json::to_vec(&wire).unwrap(), &policy()).is_err());
    }
    other = policy();
    other.inventory_mint = other.settlement_mint;
    assert_eq!(State::new(other), Err(Error::Policy));
}

#[test]
fn replayed_receipt_slot_cannot_settle_a_new_intent() {
    let state = buy();
    let sell = intent(2, Side::Sell, 3);
    let pending = state.reserved(sell, 3, 1000).unwrap();
    let mut old = receipt(
        sell,
        Outcome::Filled {
            input_units: 3,
            output_units: 100,
        },
    );
    old.finalized_slot = 100;
    assert_eq!(pending.settled(old), Err(Error::Receipt));
    assert_eq!(pending.inventory_units(), 3);
}

#[test]
fn integer_partial_exits_conserve_every_unit_of_basis() {
    // Exhaust the small-quantity rounding cases, including basis below quantity.
    for quantity in 1..=32 {
        for cost in 1..=32 {
            let buy = intent(1, Side::Buy, cost);
            let mut state = State::new(policy())
                .unwrap()
                .reserved(buy, cost, 1000)
                .unwrap()
                .settled(receipt(
                    buy,
                    Outcome::Filled {
                        input_units: cost,
                        output_units: quantity,
                    },
                ))
                .unwrap();
            for index in 0..quantity {
                let sell = intent(index + 2, Side::Sell, 1);
                state = state
                    .reserved(sell, quantity - index, 1000)
                    .unwrap()
                    .settled(receipt(
                        sell,
                        Outcome::Filled {
                            input_units: 1,
                            output_units: 1,
                        },
                    ))
                    .unwrap();
                state = State::restore(&state.checkpoint().unwrap(), &policy()).unwrap();
                assert_eq!(state.inventory_units(), quantity - index - 1);
            }
            assert_eq!(state.cost_basis_settlement_units(), 0);
            assert_eq!(
                state.realized_settlement_units(),
                i128::from(quantity) - i128::from(cost)
            );
        }
    }
}

#[test]
fn bounded_input_reserves_maximum_but_accounts_actual_spend() {
    let mut buy = intent(1, Side::Buy, 100);
    buy.input_mode = super::InputMode::UpTo;
    let initial = State::new(policy()).unwrap();
    let reserved = initial.reserved(buy, 100, buy.quoted_ms).unwrap();
    let receipt = Receipt {
        sequence: 1,
        transaction_digest: buy.transaction_digest,
        finalized_slot: 100,
        outcome: Outcome::Filled {
            input_units: 90,
            output_units: 10,
        },
    };
    let filled = reserved.settled(receipt).unwrap();
    assert_eq!(filled.cost_basis_settlement_units(), 90);
    assert_eq!(filled.buy_reserved_units(), 100);
    assert_eq!(filled.inventory_units(), 10);
    let bytes = filled.checkpoint().unwrap();
    assert_eq!(State::restore(&bytes, &policy()).unwrap(), filled);
    for actual in [0, 101] {
        assert!(
            reserved
                .settled(Receipt {
                    outcome: Outcome::Filled {
                        input_units: actual,
                        output_units: 10
                    },
                    ..receipt
                })
                .is_err()
        );
    }
}

#[test]
fn legacy_intents_restore_with_exact_input_semantics() {
    let initial = State::new(policy()).unwrap();
    let reserved = initial
        .reserved(intent(1, Side::Buy, 100), 100, 1000)
        .unwrap();
    let mut encoded: serde_json::Value =
        serde_json::from_slice(&reserved.checkpoint().unwrap()).unwrap();
    encoded["pending"]
        .as_object_mut()
        .unwrap()
        .remove("input_mode");
    let recovered = State::restore(&serde_json::to_vec(&encoded).unwrap(), &policy()).unwrap();
    assert_eq!(recovered, reserved);
    let receipt = receipt(
        intent(1, Side::Buy, 100),
        Outcome::Filled {
            input_units: 99,
            output_units: 3,
        },
    );
    assert!(recovered.settled(receipt).is_err());
}

#[test]
fn adopted_exposure_preserves_provenance_without_consuming_new_buy_budget() {
    let opening = OpeningPosition {
        inventory_units: 9,
        basis_settlement_units: 900,
        basis_kind: BasisKind::AdoptionValue,
        evidence_digest: [8; 32],
        finalized_slot: 10,
    };
    let state = State::adopted(policy(), opening).unwrap();
    assert_eq!(state.buy_reserved_units(), 0);
    assert_eq!(state.buy_attempts(), 0);
    assert_eq!(state.status().opening, Some(opening));
    let restored = State::restore(&state.checkpoint().unwrap(), &policy()).unwrap();
    assert_eq!(restored, state);
    assert!(state.reserved(intent(1, Side::Buy, 10), 100, 1000).is_err());
    let sell = intent(1, Side::Sell, 3);
    let pending = state.reserved(sell, 9, 1000).unwrap();
    let mut filled = receipt(
        sell,
        Outcome::Filled {
            input_units: 3,
            output_units: 330,
        },
    );
    filled.finalized_slot = opening.finalized_slot;
    assert!(pending.settled(filled).is_err());
    filled.finalized_slot += 1;
    let partial = pending.settled(filled).unwrap();
    assert_eq!(partial.inventory_units(), 6);
    assert_eq!(partial.cost_basis_settlement_units(), 600);
    assert_eq!(partial.realized_settlement_units(), 30);
    assert_eq!(
        State::restore(&partial.checkpoint().unwrap(), &policy()).unwrap(),
        partial
    );
    let sell = intent(2, Side::Sell, 6);
    let flat = partial
        .reserved(sell, 6, 1000)
        .unwrap()
        .settled(receipt(
            sell,
            Outcome::Filled {
                input_units: 6,
                output_units: 660,
            },
        ))
        .unwrap();
    assert_eq!(flat.cost_basis_settlement_units(), 0);
    assert_eq!(flat.realized_settlement_units(), 90);
    assert!(flat.reserved(intent(3, Side::Buy, 100), 100, 1000).is_ok());
    assert_eq!(
        State::restore(&flat.checkpoint().unwrap(), &policy()).unwrap(),
        flat
    );
}

#[test]
fn adoption_requires_evidence_and_rejects_corrupt_opening_balances() {
    let opening = OpeningPosition {
        inventory_units: 9,
        basis_settlement_units: 900,
        basis_kind: BasisKind::AcquisitionCost,
        evidence_digest: [8; 32],
        finalized_slot: 10,
    };
    for invalid in [
        OpeningPosition {
            inventory_units: 0,
            ..opening
        },
        OpeningPosition {
            basis_settlement_units: 0,
            ..opening
        },
        OpeningPosition {
            evidence_digest: [0; 32],
            ..opening
        },
        OpeningPosition {
            finalized_slot: 0,
            ..opening
        },
    ] {
        assert!(State::adopted(policy(), invalid).is_err());
    }
    let state = State::adopted(policy(), opening).unwrap();
    let mut wire: serde_json::Value = serde_json::from_slice(&state.checkpoint().unwrap()).unwrap();
    wire["inventory_units"] = 8.into();
    assert!(State::restore(&serde_json::to_vec(&wire).unwrap(), &policy()).is_err());
}

#[test]
fn status_preserves_signed_amounts_outside_json_number_range() {
    let mut status = State::new(policy()).unwrap().status();
    for amount in [i128::MIN, i128::MAX, -1, 0, 1] {
        status.realized_settlement_units = amount;
        let wire = serde_json::to_value(&status).unwrap();
        assert_eq!(wire["realized_settlement_units"], amount.to_string());
        let restored: Status = serde_json::from_value(wire).unwrap();
        assert_eq!(restored.realized_settlement_units, amount);
    }
    let mut wire = serde_json::to_value(&status).unwrap();
    wire["realized_settlement_units"] = "9".repeat(41).into();
    assert!(serde_json::from_value::<Status>(wire).is_err());
}
