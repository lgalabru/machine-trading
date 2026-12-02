//! Exact receipt accounting. Flows are not valuations or a complete wallet scan.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Solana transactions address at most 256 accounts. Keep receipt accounting
/// bounded independently of a reader's decoding and RPC response limits.
pub const ACCOUNTS_MAX: usize = 256;
/// Match the shared authority's maximum configured wallet/strategy scopes.
pub const SCOPES_MAX: usize = 128;
/// Bound retained assets and wallet accounts inside the 32 MiB authority snapshot.
pub const HOLDINGS_MAX: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Asset {
    Native,
    Token { mint: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BalanceChange {
    pub account: String,
    pub asset: Asset,
    pub before: u64,
    pub after: u64,
}

/// A trusted reader supplies all wallet-owned token accounts touched by the
/// receipt, plus the payer's native balance. Native rent on token accounts is
/// separate from token inventory and must not be counted as liquid native SOL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settlement {
    pub slot: u64,
    pub network_fee_lamports: u64,
    pub succeeded: bool,
    pub changes: Vec<BalanceChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    pub credits: u64,
    pub debits: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Totals {
    pub receipts: u64,
    pub failed_receipts: u64,
    pub network_fee_lamports: u64,
    /// Gross native movement excluding the network fee. This includes transfers,
    /// deposits, tips and rent; calling all of it trading cost would be false.
    pub native_before_fee: Flow,
    pub tokens: BTreeMap<String, Flow>,
}

/// A last receipt balance is evidence only for that account at that slot. It is
/// never presented as a complete wallet snapshot, nor used as spendable credit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountBalance {
    pub asset: Asset,
    pub slot: u64,
    pub atoms: u64,
    /// Multiple transactions in one slot have no ordering in an RPC receipt.
    /// Conflicting observations require a bank snapshot to establish inventory.
    pub ambiguous: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wallet {
    pub totals: Totals,
    pub accounts: BTreeMap<String, AccountBalance>,
}

/// Receipt identity/deduplication and persistence belong to the enclosing durable
/// authority. This ledger is updated in the same event as fee reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    pub totals: Totals,
    pub wallets: BTreeMap<String, Wallet>,
    pub strategies: BTreeMap<String, Totals>,
}

impl Settlement {
    pub fn validate(&self, wallet: &str) -> Result<(), &'static str> {
        if self.slot == 0 || self.changes.is_empty() || self.changes.len() > ACCOUNTS_MAX {
            return Err("invalid accounting receipt bounds");
        }
        let payer = &self.changes[0];
        if payer.account != wallet || payer.asset != Asset::Native {
            return Err("accounting receipt payer mismatch");
        }
        let mut accounts = std::collections::BTreeSet::new();
        for change in &self.changes {
            valid_id(&change.account)?;
            if !accounts.insert((&change.account, &change.asset)) {
                return Err("duplicate accounting balance");
            }
            match &change.asset {
                Asset::Native if change.account != wallet => {
                    return Err("only payer native balance is liquid inventory");
                }
                Asset::Native => {}
                Asset::Token { mint } => valid_id(mint)?,
            }
        }
        Ok(())
    }
}

impl Ledger {
    /// Produce a fully validated next state without partially mutating the
    /// current ledger when a scope, counter or balance overflows.
    pub fn settled(
        &self,
        wallet: &str,
        strategy: &str,
        receipt: &Settlement,
    ) -> Result<Self, &'static str> {
        valid_id(wallet)?;
        valid_id(strategy)?;
        receipt.validate(wallet)?;
        let mut next = self.clone();
        if !next.wallets.contains_key(wallet) && next.wallets.len() >= SCOPES_MAX {
            return Err("accounting wallet capacity");
        }
        if !next.strategies.contains_key(strategy) && next.strategies.len() >= SCOPES_MAX {
            return Err("accounting strategy capacity");
        }
        next.totals.apply(receipt)?;
        next.strategies
            .entry(strategy.into())
            .or_default()
            .apply(receipt)?;
        let scoped = next.wallets.entry(wallet.into()).or_default();
        scoped.totals.apply(receipt)?;
        for change in &receipt.changes {
            scoped.observe(change, receipt.slot)?;
        }
        assert_eq!(next.totals.receipts, self.totals.receipts + 1);
        assert!(next.wallets.len() <= SCOPES_MAX);
        Ok(next)
    }
}

impl Totals {
    fn apply(&mut self, receipt: &Settlement) -> Result<(), &'static str> {
        self.receipts = add(self.receipts, 1)?;
        self.failed_receipts = add(self.failed_receipts, u64::from(!receipt.succeeded))?;
        self.network_fee_lamports = add(self.network_fee_lamports, receipt.network_fee_lamports)?;
        for change in &receipt.changes {
            let mut delta = i128::from(change.after) - i128::from(change.before);
            let flow = match &change.asset {
                Asset::Native => {
                    delta += i128::from(receipt.network_fee_lamports);
                    &mut self.native_before_fee
                }
                Asset::Token { mint } => {
                    if !self.tokens.contains_key(mint) && self.tokens.len() >= HOLDINGS_MAX {
                        return Err("accounting asset capacity");
                    }
                    self.tokens.entry(mint.clone()).or_default()
                }
            };
            if delta >= 0 {
                flow.credits = add(
                    flow.credits,
                    u64::try_from(delta).map_err(|_| "credit overflow")?,
                )?;
            } else {
                flow.debits = add(
                    flow.debits,
                    u64::try_from(-delta).map_err(|_| "debit overflow")?,
                )?;
            }
        }
        Ok(())
    }
}

impl Wallet {
    fn observe(&mut self, change: &BalanceChange, slot: u64) -> Result<(), &'static str> {
        if let Some(previous) = self.accounts.get_mut(&change.account) {
            if previous.asset != change.asset {
                return Err("accounting account changed asset");
            }
            if slot > previous.slot {
                *previous = AccountBalance {
                    asset: change.asset.clone(),
                    slot,
                    atoms: change.after,
                    ambiguous: false,
                };
            } else if slot == previous.slot && previous.atoms != change.after {
                previous.ambiguous = true;
            }
            return Ok(());
        }
        if self.accounts.len() >= HOLDINGS_MAX {
            return Err("accounting account capacity");
        }
        self.accounts.insert(
            change.account.clone(),
            AccountBalance {
                asset: change.asset.clone(),
                slot,
                atoms: change.after,
                ambiguous: false,
            },
        );
        Ok(())
    }
}

fn valid_id(value: &str) -> Result<(), &'static str> {
    // Addresses and existing runtime strategy identifiers fit in 128 UTF-8 bytes.
    if value.is_empty() || value.len() > 128 {
        return Err("invalid accounting identifier");
    }
    Ok(())
}
fn add(left: u64, right: u64) -> Result<u64, &'static str> {
    left.checked_add(right).ok_or("accounting total overflow")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub totals: Totals,
    pub wallets: u32,
    pub strategies: u32,
    pub accounts: u32,
    pub ambiguous_accounts: u32,
}
impl Ledger {
    pub fn summary(&self) -> Summary {
        Summary {
            totals: self.totals.clone(),
            wallets: self.wallets.len() as u32,
            strategies: self.strategies.len() as u32,
            accounts: self.wallets.values().map(|w| w.accounts.len() as u32).sum(),
            ambiguous_accounts: self
                .wallets
                .values()
                .flat_map(|w| w.accounts.values())
                .filter(|a| a.ambiguous)
                .count() as u32,
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.wallets.len() > SCOPES_MAX || self.strategies.len() > SCOPES_MAX {
            return Err("accounting scope capacity");
        }
        let mut wallets = Totals::default();
        for (name, wallet) in &self.wallets {
            valid_id(name)?;
            if wallet.accounts.len() > HOLDINGS_MAX {
                return Err("accounting account capacity");
            }
            for (account, balance) in &wallet.accounts {
                valid_id(account)?;
                if balance.slot == 0 {
                    return Err("accounting slot missing");
                }
                match &balance.asset {
                    Asset::Native if account != name => {
                        return Err("native inventory owner mismatch");
                    }
                    Asset::Native => {}
                    Asset::Token { mint } => valid_id(mint)?,
                }
            }
            wallets.accumulate(&wallet.totals)?;
        }
        let mut strategies = Totals::default();
        for (name, totals) in &self.strategies {
            valid_id(name)?;
            strategies.accumulate(totals)?;
        }
        if self.totals != wallets || self.totals != strategies {
            return Err("accounting scope totals disagree");
        }
        Ok(())
    }
}
impl Totals {
    fn accumulate(&mut self, other: &Self) -> Result<(), &'static str> {
        if other.tokens.len() > HOLDINGS_MAX || other.failed_receipts > other.receipts {
            return Err("invalid accounting totals");
        }
        self.receipts = add(self.receipts, other.receipts)?;
        self.failed_receipts = add(self.failed_receipts, other.failed_receipts)?;
        self.network_fee_lamports = add(self.network_fee_lamports, other.network_fee_lamports)?;
        self.native_before_fee.credits = add(
            self.native_before_fee.credits,
            other.native_before_fee.credits,
        )?;
        self.native_before_fee.debits = add(
            self.native_before_fee.debits,
            other.native_before_fee.debits,
        )?;
        for (mint, flow) in &other.tokens {
            valid_id(mint)?;
            let total = self.tokens.entry(mint.clone()).or_default();
            total.credits = add(total.credits, flow.credits)?;
            total.debits = add(total.debits, flow.debits)?;
        }
        if self.tokens.len() > HOLDINGS_MAX {
            return Err("accounting asset capacity");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn receipt(slot: u64) -> Settlement {
        Settlement {
            slot,
            network_fee_lamports: 5,
            succeeded: true,
            changes: vec![
                BalanceChange {
                    account: "wallet".into(),
                    asset: Asset::Native,
                    before: 100,
                    after: 85,
                },
                BalanceChange {
                    account: "token-account".into(),
                    asset: Asset::Token {
                        mint: "mint".into(),
                    },
                    before: 10,
                    after: 12,
                },
            ],
        }
    }
    #[test]
    fn shared_wallet_is_counted_once_and_costs_are_not_principal() {
        let ledger = Ledger::default()
            .settled("wallet", "one", &receipt(10))
            .unwrap()
            .settled("wallet", "two", &receipt(11))
            .unwrap();
        ledger.validate().unwrap();
        assert_eq!(ledger.wallets.len(), 1);
        assert_eq!(ledger.strategies.len(), 2);
        assert_eq!(ledger.totals.network_fee_lamports, 10);
        assert_eq!(ledger.totals.native_before_fee.debits, 20);
        assert_eq!(ledger.totals.tokens["mint"].credits, 4);
        assert_eq!(ledger.wallets["wallet"].accounts["token-account"].atoms, 12);
        let encoded = serde_json::to_vec(&ledger).unwrap();
        let restored: Ledger = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(restored, ledger);
    }
    #[test]
    fn same_slot_ordering_is_unknown_and_old_receipts_do_not_roll_back_inventory() {
        let mut newer = receipt(10);
        newer.changes[1].after = 20;
        let ledger = Ledger::default()
            .settled("wallet", "one", &receipt(10))
            .unwrap()
            .settled("wallet", "one", &newer)
            .unwrap();
        assert_eq!(ledger.summary().ambiguous_accounts, 1);
        let ledger = ledger.settled("wallet", "one", &receipt(9)).unwrap();
        assert_eq!(ledger.wallets["wallet"].accounts["token-account"].slot, 10);
        assert!(ledger.wallets["wallet"].accounts["token-account"].ambiguous);
        let ledger = ledger.settled("wallet", "one", &receipt(11)).unwrap();
        assert_eq!(ledger.summary().ambiguous_accounts, 0);
    }
    #[test]
    fn invalid_and_overflowing_receipts_leave_original_unchanged() {
        let ledger = Ledger::default()
            .settled("wallet", "one", &receipt(10))
            .unwrap();
        let before = ledger.clone();
        let mut bad = receipt(11);
        bad.changes.push(bad.changes[0].clone());
        assert!(ledger.settled("wallet", "one", &bad).is_err());
        bad = receipt(0);
        assert!(ledger.settled("wallet", "one", &bad).is_err());
        bad = receipt(11);
        bad.network_fee_lamports = u64::MAX;
        assert!(ledger.settled("wallet", "one", &bad).is_err());
        bad = receipt(11);
        bad.changes[1].asset = Asset::Token {
            mint: "different".into(),
        };
        assert!(ledger.settled("wallet", "one", &bad).is_err());
        assert_eq!(ledger, before);
        let mut corrupt = ledger;
        corrupt.totals.network_fee_lamports += 1;
        assert!(corrupt.validate().is_err());
    }
    #[test]
    fn failed_transactions_and_account_closure_are_accounted() {
        let mut failed = receipt(10);
        failed.succeeded = false;
        failed.changes.truncate(1);
        failed.changes[0].after = 95;
        let ledger = Ledger::default().settled("wallet", "one", &failed).unwrap();
        assert_eq!(ledger.totals.failed_receipts, 1);
        assert_eq!(ledger.totals.native_before_fee.debits, 0);
        let mut closed = receipt(11);
        closed.changes[1].after = 0;
        let ledger = ledger.settled("wallet", "one", &closed).unwrap();
        assert_eq!(ledger.wallets["wallet"].accounts["token-account"].atoms, 0);
        assert_eq!(ledger.totals.tokens["mint"].debits, 10);
    }
    #[test]
    fn account_capacity_is_bounded() {
        let mut ledger = Ledger::default();
        for index in 0..HOLDINGS_MAX - 1 {
            let mut change = receipt(index as u64 + 1);
            change.changes[1].account = format!("token-{index}");
            ledger = ledger.settled("wallet", "one", &change).unwrap();
        }
        assert_eq!(ledger.summary().accounts, HOLDINGS_MAX as u32);
        assert!(ledger.settled("wallet", "one", &receipt(100)).is_err());
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenHolding {
    pub account: String,
    pub mint: String,
    pub atoms: u64,
    pub frozen: bool,
    pub native_backing_and_rent_lamports: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InventorySnapshot {
    pub owner: String,
    pub slot: u64,
    pub native_lamports: u64,
    pub tokens: Vec<TokenHolding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InventoryStatus {
    /// Exact native amount for clients whose JSON numbers cannot hold every u64.
    #[serde(default)]
    pub native_lamports_exact: String,
    /// Finalized declared token accounts, retained with freshness/error evidence.
    #[serde(default)]
    pub tokens: Vec<InventoryTokenStatus>,
    pub observed_ms: u64,
    pub slot: u64,
    pub native_lamports: u64,
    pub token_accounts: u32,
    pub error: Option<String>,
}

/// Wire balances are decimal strings, preserving every atom in browser clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InventoryTokenStatus {
    pub account: String,
    pub mint: String,
    pub atoms: String,
    pub frozen: bool,
}
