//! Convert verified finalized receipts into exact owned-account flows.
use mtx_core::risk::accounting::{ACCOUNTS_MAX, Asset, BalanceChange, Settlement};
use solana_pubkey::Pubkey;

use super::TransactionSummary;

/// The caller verifies commitment and reserved signature. Missing owner metadata
/// and malformed balance vectors are refused, never silently treated as zero.
pub fn settlement(
    receipt: &TransactionSummary,
    wallet: Pubkey,
) -> Result<Settlement, &'static str> {
    let count = receipt.account_keys.len();
    if count == 0 || count > ACCOUNTS_MAX || receipt.token_balance_changes.len() >= ACCOUNTS_MAX {
        return Err("receipt account bounds");
    }
    if receipt.account_keys[0] != wallet
        || receipt.pre_balances.len() != count
        || receipt.post_balances.len() != count
    {
        return Err("receipt balance shape or payer mismatch");
    }
    let mut changes = vec![BalanceChange {
        account: wallet.to_string(),
        asset: Asset::Native,
        before: receipt.pre_balances[0],
        after: receipt.post_balances[0],
    }];
    for token in &receipt.token_balance_changes {
        let owner = token.owner.ok_or("token owner evidence missing")?;
        if !receipt.account_keys.contains(&token.account) {
            return Err("token account missing from receipt keys");
        }
        if owner == wallet {
            changes.push(BalanceChange {
                account: token.account.to_string(),
                asset: Asset::Token {
                    mint: token.mint.to_string(),
                },
                before: token.pre_amount,
                after: token.post_amount,
            });
        }
    }
    let result = Settlement {
        slot: receipt.slot,
        network_fee_lamports: receipt.fee_lamports,
        succeeded: receipt.error.is_none(),
        changes,
    };
    result.validate(&wallet.to_string())?;
    assert!(result.changes.len() <= ACCOUNTS_MAX);
    assert_eq!(result.network_fee_lamports, receipt.fee_lamports);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use solana_transaction::Signature;

    use super::*;
    use crate::solana::chain::TokenBalanceChange;
    fn receipt(wallet: Pubkey) -> TransactionSummary {
        TransactionSummary {
            signature: Signature::default(),
            slot: 1,
            block_time: None,
            fee_lamports: 5,
            error: None,
            logs: vec![],
            account_keys: vec![wallet],
            pre_balances: vec![100],
            post_balances: vec![90],
            token_balance_changes: vec![],
            inner_instructions: vec![],
        }
    }
    #[test]
    fn receipt_shapes_and_owner_provenance_fail_closed() {
        let wallet = Pubkey::new_unique();
        let mut receipt = receipt(wallet);
        let native = settlement(&receipt, wallet).unwrap();
        assert_eq!(native.changes[0].after, 90);
        assert!(settlement(&receipt, Pubkey::new_unique()).is_err());
        receipt.post_balances.clear();
        assert!(settlement(&receipt, wallet).is_err());
        receipt.post_balances.push(90);
        let account = Pubkey::new_unique();
        receipt.token_balance_changes.push(TokenBalanceChange {
            account,
            mint: Pubkey::new_unique(),
            owner: None,
            pre_amount: 1,
            post_amount: 0,
        });
        assert!(settlement(&receipt, wallet).is_err());
        receipt.token_balance_changes[0].owner = Some(wallet);
        assert!(settlement(&receipt, wallet).is_err());
        receipt.account_keys.push(account);
        receipt.pre_balances.push(1);
        receipt.post_balances.push(0);
        assert_eq!(settlement(&receipt, wallet).unwrap().changes.len(), 2);
        receipt
            .token_balance_changes
            .push(receipt.token_balance_changes[0].clone());
        assert!(settlement(&receipt, wallet).is_err());
    }
}
