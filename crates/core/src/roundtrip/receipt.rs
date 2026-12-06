//! Economic receipt checks for a two-hop cycle with no retained intermediate inventory.
use serde::{Deserialize, Serialize};

use super::SettlementBounds;
use crate::risk::accounting::{Asset, BalanceChange, Settlement};

/// Host-derived identities and on-chain return floor, persisted with admission.
/// The trusted receipt reader must identify every wallet-owned account touched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contract {
    pub settlement_account: String,
    pub settlement_mint: String,
    pub intermediate_account: String,
    pub intermediate_mint: String,
    pub bounds: SettlementBounds,
}

impl Contract {
    pub fn validate(&self, wallet: &str) -> Result<(), &'static str> {
        // Solana public keys have at most 44 base58 characters. Parsing into a
        // chain-specific key remains the host's responsibility.
        const ADDRESS_BYTES_MAX: usize = 44;
        let identities = [
            wallet,
            self.settlement_account.as_str(),
            self.settlement_mint.as_str(),
            self.intermediate_account.as_str(),
            self.intermediate_mint.as_str(),
        ];
        for (index, identity) in identities.iter().enumerate() {
            if identity.is_empty()
                || identity.len() > ADDRESS_BYTES_MAX
                || identities[..index].contains(identity)
            {
                return Err("invalid cycle receipt identities");
            }
        }
        if self.bounds.input_units == 0 || self.bounds.return_units_min <= self.bounds.input_units {
            return Err("invalid cycle receipt return floor");
        }
        Ok(())
    }

    /// A failed transaction may consume its network fee only. A successful
    /// transaction must meet its admitted net return and leave intermediate
    /// holdings untouched. Missing evidence never counts as zero movement.
    pub fn check(&self, wallet: &str, receipt: &Settlement) -> Result<(), &'static str> {
        self.validate(wallet)?;
        receipt.validate(wallet)?;
        // This profile performs no setup, account closure, tip or native swap:
        // only the payer and the two existing associated token accounts change.
        if receipt.changes.len() != 3 {
            return Err("cycle receipt must contain exactly three wallet balances");
        }
        let payer = &receipt.changes[0];
        if payer.before.checked_sub(receipt.network_fee_lamports) != Some(payer.after) {
            return Err("cycle native movement differs from its network fee");
        }
        let settlement = token(receipt, &self.settlement_account, &self.settlement_mint)?;
        let intermediate = token(receipt, &self.intermediate_account, &self.intermediate_mint)?;
        if intermediate.before != intermediate.after {
            return Err("cycle retained or consumed intermediate inventory");
        }
        if receipt.succeeded {
            let profit = self.bounds.return_units_min - self.bounds.input_units;
            if settlement
                .after
                .checked_sub(settlement.before)
                .is_none_or(|net| net < profit)
            {
                return Err("cycle receipt violates its admitted return floor");
            }
        } else if settlement.before != settlement.after {
            return Err("failed cycle changed settlement inventory");
        }
        assert_eq!(intermediate.before, intermediate.after);
        assert_eq!(payer.before - payer.after, receipt.network_fee_lamports);
        Ok(())
    }
}

fn token<'a>(
    receipt: &'a Settlement,
    address: &str,
    mint: &str,
) -> Result<&'a BalanceChange, &'static str> {
    receipt
        .changes
        .iter()
        .find(|change| {
            change.account == address
                && matches!(&change.asset,
        Asset::Token { mint: actual } if actual == mint)
        })
        .ok_or("cycle token receipt missing or mismatched")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn contract() -> Contract {
        Contract {
            settlement_account: "settlement".into(),
            settlement_mint: "usd".into(),
            intermediate_account: "intermediate".into(),
            intermediate_mint: "wrapped".into(),
            bounds: SettlementBounds {
                input_units: 100,
                return_units_min: 103,
            },
        }
    }
    fn receipt() -> Settlement {
        Settlement {
            slot: 20,
            network_fee_lamports: 5,
            succeeded: true,
            changes: vec![
                BalanceChange {
                    account: "wallet".into(),
                    asset: Asset::Native,
                    before: 50,
                    after: 45,
                },
                BalanceChange {
                    account: "settlement".into(),
                    asset: Asset::Token { mint: "usd".into() },
                    before: 1000,
                    after: 1003,
                },
                BalanceChange {
                    account: "intermediate".into(),
                    asset: Asset::Token {
                        mint: "wrapped".into(),
                    },
                    before: 37,
                    after: 37,
                },
            ],
        }
    }
    #[test]
    fn return_floor_and_failed_transaction_accounting_are_exact() {
        let contract = contract();
        let mut receipt = receipt();
        assert_eq!(contract.check("wallet", &receipt), Ok(()));
        receipt.changes[1].after = 1002;
        assert!(contract.check("wallet", &receipt).is_err());
        receipt.succeeded = false;
        receipt.changes[1].after = 1000;
        assert_eq!(contract.check("wallet", &receipt), Ok(()));
        receipt.changes[1].after = 999;
        assert!(contract.check("wallet", &receipt).is_err());
        receipt.changes[1].after = 1001;
        assert!(contract.check("wallet", &receipt).is_err());
    }
    #[test]
    fn missing_aliased_and_unexpected_balance_evidence_is_refused() {
        let contract = contract();
        for index in 0..3 {
            let mut changed = receipt();
            changed.changes.remove(index);
            assert!(contract.check("wallet", &changed).is_err());
            let mut changed = receipt();
            changed.changes[index].account = "other".into();
            assert!(contract.check("wallet", &changed).is_err());
            for delta in [-1_i64, 1] {
                let mut changed = receipt();
                if index == 1 {
                    continue;
                } // The successful return may exceed the floor.
                changed.changes[index].after = changed.changes[index]
                    .after
                    .checked_add_signed(delta)
                    .unwrap();
                assert!(contract.check("wallet", &changed).is_err());
            }
        }
        let mut changed = receipt();
        changed.changes.push(changed.changes[1].clone());
        assert!(contract.check("wallet", &changed).is_err());
        let mut aliased = contract;
        aliased.intermediate_account = aliased.settlement_account.clone();
        assert!(aliased.validate("wallet").is_err());
    }
}
