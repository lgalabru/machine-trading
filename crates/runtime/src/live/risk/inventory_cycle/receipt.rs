use std::collections::BTreeMap;

use mtx_core::{
    inventory_cycle::{Intent, Outcome, Policy, Receipt, Side},
    risk::accounting::{Asset, Settlement},
};
use solana_pubkey::Pubkey;

pub(in crate::live::risk) fn convert(
    policy: &Policy,
    intent: Intent,
    digest: [u8; 32],
    settlement: &Settlement,
) -> Result<Receipt, String> {
    let wallet = Pubkey::new_from_array(policy.wallet).to_string();
    settlement.validate(&wallet)?;
    if intent.transaction_digest != digest {
        return Err("inventory receipt transaction mismatch".into());
    }
    let mut tokens = BTreeMap::<&str, i128>::new();
    for change in &settlement.changes {
        if let Asset::Token { mint } = &change.asset {
            let current = tokens.entry(mint.as_str()).or_default();
            *current = current
                .checked_add(i128::from(change.after) - i128::from(change.before))
                .ok_or("inventory receipt token delta overflow")?;
        }
    }
    let outcome = if settlement.succeeded {
        successful(policy, intent.side, &mut tokens)?
    } else {
        if tokens.values().any(|value| *value != 0) {
            return Err("failed inventory receipt changed token balances".into());
        }
        Outcome::Failed
    };
    assert!(tokens.len() <= mtx_core::risk::accounting::ACCOUNTS_MAX);
    Ok(Receipt {
        sequence: intent.sequence,
        transaction_digest: digest,
        finalized_slot: settlement.slot,
        outcome,
    })
}

fn successful(
    policy: &Policy,
    side: Side,
    tokens: &mut BTreeMap<&str, i128>,
) -> Result<Outcome, String> {
    let inventory = Pubkey::new_from_array(policy.inventory_mint).to_string();
    let settlement = Pubkey::new_from_array(policy.settlement_mint).to_string();
    let inventory_delta = tokens
        .remove(inventory.as_str())
        .ok_or("inventory receipt has no inventory delta")?;
    let settlement_delta = tokens
        .remove(settlement.as_str())
        .ok_or("inventory receipt has no settlement delta")?;
    // Intermediate tokens must actually settle. Residual inventory is not proceeds.
    if tokens.values().any(|value| *value != 0) {
        return Err("inventory receipt has an unaccounted token residual".into());
    }
    let (input, output) = match side {
        Side::Buy => (-settlement_delta, inventory_delta),
        Side::Sell => (-inventory_delta, settlement_delta),
    };
    let input_units = u64::try_from(input).map_err(|_| "inventory input delta invalid")?;
    let output_units = u64::try_from(output).map_err(|_| "inventory output delta invalid")?;
    if input_units == 0 || output_units == 0 {
        return Err("inventory receipt has no fill".into());
    }
    assert!(input > 0 && output > 0);
    Ok(Outcome::Filled {
        input_units,
        output_units,
    })
}

#[cfg(test)]
mod tests {
    use mtx_core::risk::accounting::BalanceChange;

    use super::*;

    fn fixtures() -> (Policy, Intent, Settlement) {
        let policy = Policy {
            wallet: [1; 32],
            inventory_mint: [2; 32],
            settlement_mint: [3; 32],
            buy_input_units_max: 100,
            buy_reserved_units_max: 300,
            buy_attempts_max: 3,
            quote_age_ms_max: 100,
        };
        let intent = Intent {
            sequence: 1,
            transaction_digest: [4; 32],
            side: Side::Buy,
            input_units: 100,
            input_mode: mtx_core::inventory_cycle::InputMode::Exact,
            output_units_min: 3,
            quoted_ms: 1000,
            last_valid_block_height: 10,
        };
        let receipt = Settlement {
            slot: 100,
            network_fee_lamports: 1,
            succeeded: true,
            changes: vec![
                BalanceChange {
                    account: Pubkey::new_from_array(policy.wallet).to_string(),
                    asset: Asset::Native,
                    before: 100,
                    after: 99,
                },
                BalanceChange {
                    account: "inventory".into(),
                    asset: Asset::Token {
                        mint: Pubkey::new_from_array(policy.inventory_mint).to_string(),
                    },
                    before: 0,
                    after: 3,
                },
                BalanceChange {
                    account: "settlement".into(),
                    asset: Asset::Token {
                        mint: Pubkey::new_from_array(policy.settlement_mint).to_string(),
                    },
                    before: 100,
                    after: 0,
                },
            ],
        };
        (policy, intent, receipt)
    }

    #[test]
    fn conversion_binds_digest_and_net_wallet_deltas() {
        let (policy, intent, mut receipt) = fixtures();
        assert_eq!(
            convert(&policy, intent, [4; 32], &receipt).unwrap().outcome,
            Outcome::Filled {
                input_units: 100,
                output_units: 3
            }
        );
        assert!(convert(&policy, intent, [5; 32], &receipt).is_err());
        // Movement among wallet-owned settlement accounts does not inflate spend.
        let asset = receipt.changes[2].asset.clone();
        receipt.changes[2].before = 150;
        receipt.changes.push(BalanceChange {
            account: "second-settlement".into(),
            asset,
            before: 0,
            after: 50,
        });
        assert_eq!(
            convert(&policy, intent, [4; 32], &receipt).unwrap().outcome,
            Outcome::Filled {
                input_units: 100,
                output_units: 3
            }
        );
    }

    #[test]
    fn finalized_accounting_reaches_durable_cycle_state() {
        let (policy, intent, receipt) = fixtures();
        let path = super::super::super::tests::config().state;
        let mut cycle = super::super::InventoryCycle::open(&path, policy.clone()).unwrap();
        cycle.reserve(intent, 100, 1000).unwrap();
        assert!(cycle.settle_accounting([5; 32], &receipt).is_err());
        assert_eq!(cycle.state().pending(), Some(intent));
        cycle.settle_accounting([4; 32], &receipt).unwrap();
        cycle.settle_accounting([4; 32], &receipt).unwrap();
        drop(cycle);
        let cycle = super::super::InventoryCycle::open(&path, policy).unwrap();
        assert_eq!(cycle.state().inventory_units(), 3);
        assert_eq!(cycle.state().cost_basis_settlement_units(), 100);
        drop(cycle);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn residuals_failed_token_movements_and_wrong_direction_fail_closed() {
        let (policy, intent, mut receipt) = fixtures();
        receipt.changes.push(BalanceChange {
            account: "intermediate".into(),
            asset: Asset::Token {
                mint: Pubkey::new_from_array([8; 32]).to_string(),
            },
            before: 0,
            after: 1,
        });
        assert!(convert(&policy, intent, [4; 32], &receipt).is_err());
        receipt.changes.last_mut().unwrap().after = 0;
        assert!(convert(&policy, intent, [4; 32], &receipt).is_ok());
        assert!(
            convert(
                &policy,
                Intent {
                    side: Side::Sell,
                    ..intent
                },
                [4; 32],
                &receipt
            )
            .is_err()
        );
        receipt.succeeded = false;
        assert!(convert(&policy, intent, [4; 32], &receipt).is_err());
        for change in &mut receipt.changes[1..] {
            change.after = change.before;
        }
        assert_eq!(
            convert(&policy, intent, [4; 32], &receipt).unwrap().outcome,
            Outcome::Failed
        );
    }
}
