//! Ephemeral exact-message proofs and durable economic contracts for routed cycles.
use mtx_core::roundtrip::receipt::Contract;
use mtx_kit::{
    chain::TransactionPlan,
    protocols::{USDC_MINT, propamm::router},
    token::{TOKEN_PROGRAM_ID, associated_token_address},
};
use solana_pubkey::Pubkey;
use solana_transaction::{Signature, versioned::VersionedTransaction};

use super::{Authority, Event, TransactionIdentity};

/// A trusted host guard supplies this only after fresh exact simulation. Guest
/// instructions and API responses cannot create a proof directly.
#[derive(Clone)]
pub struct AtomicPlan {
    pub plan: TransactionPlan,
    pub contract: Contract,
    pub quoted_ms: u64,
}

pub(super) struct Reservation {
    pub signature: Signature,
    pub identity: TransactionIdentity,
    pub fee_lamports: u64,
    pub balance_lamports: u64,
}

impl AtomicPlan {
    fn validate(&self, wallet: Pubkey) -> Result<(), String> {
        self.contract.validate(&wallet.to_string())?;
        let intermediate = super::super::roundtrip::WRAPPED_SOL_MINT;
        if self.contract.settlement_mint != USDC_MINT.to_string()
            || self.contract.intermediate_mint != intermediate.to_string()
            || self.contract.settlement_account
                != associated_token_address(&wallet, &USDC_MINT, &TOKEN_PROGRAM_ID).to_string()
            || self.contract.intermediate_account
                != associated_token_address(&wallet, &intermediate, &TOKEN_PROGRAM_ID).to_string()
        {
            return Err("atomic settlement requires canonical USDC and WSOL accounts".into());
        }
        // The route builder emits one instruction. Four lookup tables match
        // Policy, and all instruction data must fit a v1 transaction's
        // 4,096 bytes (SIMD-0385).
        if self.plan.instructions.len() != 1
            || self.plan.lookup_tables.len() > 4
            || self
                .plan
                .lookup_tables
                .iter()
                .any(|table| table.addresses.len() > 256)
            || !(1..=mtx_kit::chain::tx::COMPUTE_UNIT_LIMIT_MAX)
                .contains(&self.plan.compute_unit_limit)
        {
            return Err("atomic plan exceeds execution bounds".into());
        }
        let instruction = &self.plan.instructions[0];
        if instruction.program_id != router::PROGRAM
            || instruction.data.len() < 34
            || instruction.data.len() > mtx_kit::chain::MAX_TRANSACTION_SIZE
            || instruction.accounts.len() < 17
            || instruction.accounts.len() > 256
            || instruction.data[..8] != [187, 100, 250, 204, 49, 196, 175, 20]
            || instruction.data[24..30] != [0; 6]
            || instruction.data[30..34] != 2_u32.to_le_bytes()
            || instruction.accounts[0].pubkey != wallet
            || instruction.accounts[1].pubkey.to_string() != self.contract.settlement_account
            || instruction.accounts[2] != instruction.accounts[1]
            || instruction.data[8..16] != self.contract.bounds.input_units.to_le_bytes()
            || instruction.data[16..24] != self.contract.bounds.return_units_min.to_le_bytes()
        {
            return Err("atomic message differs from settlement contract".into());
        }
        Ok(())
    }
}

impl Authority {
    /// Losing these proofs on restart removes send permission. The persisted
    /// receipt contract survives independently for already-admitted signatures.
    pub fn stage_atomic_plan(
        &mut self,
        wallet: Pubkey,
        strategy: &str,
        proof: AtomicPlan,
    ) -> Result<(), String> {
        self.check_scope(strategy, wallet)?;
        proof.validate(wallet)?;
        if !self.serial_wallets.contains_key(&wallet)
            || self.state.cycles.contains_key(&wallet.to_string())
        {
            return Err("atomic route requires a registered round trip wallet".into());
        }
        if self.staged_atomic.len() >= super::SCOPES_MAX
            && !self.staged_atomic.contains_key(&wallet)
        {
            return Err("atomic proof capacity exceeded".into());
        }
        self.staged_atomic.insert(wallet, (strategy.into(), proof));
        assert!(self.staged_atomic.len() <= super::SCOPES_MAX);
        Ok(())
    }

    pub(super) fn reserve_atomic(
        &mut self,
        wallet: Pubkey,
        strategy: &str,
        transaction: &VersionedTransaction,
        reservation: Reservation,
    ) -> Result<(), String> {
        let now_ms = super::super::roundtrip::now_ms()?;
        let contract = self.atomic_contract(wallet, strategy, transaction, now_ms)?;
        if !matches!(reservation.identity.purpose, super::exits::Purpose::Orders) {
            return Err("atomic route cannot spend the host exit reserve".into());
        }
        self.state.preflight(
            strategy,
            &wallet,
            reservation.signature,
            reservation.fee_lamports,
            reservation.balance_lamports,
            reservation.identity.purpose,
        )?;
        let run = self
            .next_roundtrip(&wallet, now_ms)?
            .ok_or("atomic route missing run policy")?;
        self.persist(Event::Reserve {
            atomic: Some(contract),
            at_ms: now_ms,
            inventory: None,
            roundtrip: Some(Box::new(run)),
            strategy: strategy.into(),
            wallet: wallet.to_string(),
            signature: reservation.signature.to_string(),
            digest: reservation.identity.digest,
            blockhash: reservation.identity.blockhash,
            purpose: reservation.identity.purpose,
            role: reservation.identity.role,
            fee: reservation.fee_lamports,
            balance_lamports: reservation.balance_lamports,
            tip_lamports: 0,
            last_valid_block_height: reservation.identity.last_valid_block_height,
            legs: reservation.identity.legs,
        })?;
        self.staged_atomic.remove(&wallet);
        Ok(())
    }

    fn atomic_contract(
        &self,
        wallet: Pubkey,
        strategy: &str,
        transaction: &VersionedTransaction,
        now_ms: u64,
    ) -> Result<Contract, String> {
        let (owner, proof) = self
            .staged_atomic
            .get(&wallet)
            .ok_or("atomic route has no host simulation proof")?;
        if owner != strategy {
            return Err("atomic route proof belongs to another strategy".into());
        }
        proof.validate(wallet)?;
        let expected = proof
            .plan
            .versioned_message(&wallet, *transaction.message.recent_blockhash())
            .map_err(|error| error.to_string())?;
        if expected != transaction.message {
            return Err("signed atomic message differs from host proof".into());
        }
        let policy = self
            .serial_wallets
            .get(&wallet)
            .ok_or("atomic policy not registered")?;
        let inventory = self.pool_inventory(wallet, now_ms)?;
        // Require evidence at least as recent as the last reconciled receipt.
        // The canonical ATA amount above is the spendable amount; an unrelated
        // token account must never increase it.
        let all_settlement = self.inventory_balance(wallet, USDC_MINT, now_ms)?;
        if all_settlement < inventory[1] {
            return Err("atomic inventory observations disagree".into());
        }
        policy.check_settlement(proof.contract.bounds, inventory[1], proof.quoted_ms, now_ms)?;
        Ok(proof.contract.clone())
    }
}

pub(super) fn is_routed(transaction: &VersionedTransaction) -> Result<bool, &'static str> {
    let mut routed = false;
    for instruction in transaction.message.instructions() {
        // Our compiler keeps invoked programs static. A program resolved only
        // through an ALT cannot bypass classification as an ordinary transfer.
        let program = transaction
            .message
            .static_account_keys()
            .get(usize::from(instruction.program_id_index))
            .ok_or("invoked program is not a verified static account")?;
        routed |= *program == router::PROGRAM;
    }
    Ok(routed)
}

#[cfg(test)]
mod tests {
    use mtx_core::{
        risk::accounting::{Asset, BalanceChange, InventorySnapshot, Settlement, TokenHolding},
        roundtrip::{Policy, SettlementBounds},
    };
    use mtx_kit::chain::InstructionGroup;
    use solana_transaction::{AccountMeta, Hash, Instruction};

    use super::*;

    fn policy() -> Policy {
        Policy {
            lookup_tables: vec![],
            submissions_max: 2,
            duration_ms_max: Some(10000),
            input_atoms_max: 100,
            cost_atoms_max: 2,
            profit_atoms_min: 1,
            quote_age_ms_max: 1000,
            settlement_mint: None,
            intermediate_mint: None,
            blockhash: Default::default(),
        }
    }
    fn proof() -> AtomicPlan {
        let wallet = Pubkey::default();
        let intermediate = super::super::super::roundtrip::WRAPPED_SOL_MINT;
        let settlement_account = associated_token_address(&wallet, &USDC_MINT, &TOKEN_PROGRAM_ID);
        let intermediate_account =
            associated_token_address(&wallet, &intermediate, &TOKEN_PROGRAM_ID);
        let contract = Contract {
            settlement_account: settlement_account.to_string(),
            settlement_mint: USDC_MINT.to_string(),
            intermediate_account: intermediate_account.to_string(),
            intermediate_mint: intermediate.to_string(),
            bounds: SettlementBounds {
                input_units: 100,
                return_units_min: 103,
            },
        };
        // This is a risk-boundary fixture, not evidence of a real venue fill.
        // Actual program replay lives in grader/tests/propamm_router.rs.
        let mut data = vec![0; 34];
        data[..8].copy_from_slice(&[187, 100, 250, 204, 49, 196, 175, 20]);
        data[8..16].copy_from_slice(&100_u64.to_le_bytes());
        data[16..24].copy_from_slice(&103_u64.to_le_bytes());
        data[30..34].copy_from_slice(&2_u32.to_le_bytes());
        let mut accounts = vec![AccountMeta::new_readonly(wallet, true); 17];
        accounts[1] = AccountMeta::new(settlement_account, false);
        accounts[2] = accounts[1].clone();
        let plan = TransactionPlan::from_group(
            &InstructionGroup {
                label: "cycle".into(),
                instructions: vec![Instruction {
                    program_id: router::PROGRAM,
                    accounts,
                    data,
                }],
            },
            100000,
        );
        AtomicPlan {
            plan,
            contract,
            quoted_ms: super::super::super::roundtrip::now_ms().unwrap(),
        }
    }
    fn inventory(ledger: &mut Authority) {
        let wallet = Pubkey::default();
        let tokens = [super::super::super::roundtrip::WRAPPED_SOL_MINT, USDC_MINT]
            .map(|mint| TokenHolding {
                account: associated_token_address(&wallet, &mint, &TOKEN_PROGRAM_ID).to_string(),
                mint: mint.to_string(),
                atoms: 100,
                frozen: false,
                native_backing_and_rent_lamports: 0,
            })
            .to_vec();
        ledger.record_inventory(
            wallet,
            Ok(InventorySnapshot {
                owner: wallet.to_string(),
                slot: 10,
                native_lamports: 100,
                tokens,
            }),
        );
    }
    fn transaction(proof: &AtomicPlan) -> VersionedTransaction {
        VersionedTransaction {
            signatures: vec![Signature::from([71; 64])],
            message: proof
                .plan
                .versioned_message(&Pubkey::default(), Hash::new_unique())
                .unwrap(),
        }
    }
    fn reserve(ledger: &mut Authority, transaction: &VersionedTransaction) -> Result<(), String> {
        ledger.reserve_atomic(
            Pubkey::default(),
            "first",
            transaction,
            Reservation {
                signature: transaction.signatures[0],
                identity: TransactionIdentity {
                    legs: vec![],
                    purpose: super::super::exits::Purpose::Orders,
                    role: mtx_core::execution::Role::Trade,
                    digest: [7; 32],
                    blockhash: Some(*transaction.message.recent_blockhash()),
                    last_valid_block_height: None,
                },
                fee_lamports: 5,
                balance_lamports: 100,
            },
        )
    }
    fn receipt(contract: &Contract) -> Settlement {
        Settlement {
            slot: 11,
            network_fee_lamports: 3,
            succeeded: true,
            changes: vec![
                BalanceChange {
                    account: Pubkey::default().to_string(),
                    asset: Asset::Native,
                    before: 100,
                    after: 97,
                },
                BalanceChange {
                    account: contract.settlement_account.clone(),
                    asset: Asset::Token {
                        mint: contract.settlement_mint.clone(),
                    },
                    before: 100,
                    after: 103,
                },
                BalanceChange {
                    account: contract.intermediate_account.clone(),
                    asset: Asset::Token {
                        mint: contract.intermediate_mint.clone(),
                    },
                    before: 100,
                    after: 100,
                },
            ],
        }
    }
    #[test]
    fn missing_stale_changed_and_cross_strategy_proofs_do_not_reserve() {
        let authority = Authority::open(super::super::tests::config()).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger
            .serialize_wallet(Pubkey::default(), policy())
            .unwrap();
        inventory(&mut ledger);
        let proof = proof();
        let transaction = transaction(&proof);
        let sequence = ledger.state.sequence;
        assert!(reserve(&mut ledger, &transaction).is_err());
        ledger
            .stage_atomic_plan(Pubkey::default(), "second", proof.clone())
            .unwrap();
        assert!(reserve(&mut ledger, &transaction).is_err());
        let mut stale = proof.clone();
        stale.quoted_ms = 0;
        ledger
            .stage_atomic_plan(Pubkey::default(), "first", stale)
            .unwrap();
        assert!(reserve(&mut ledger, &transaction).is_err());
        ledger
            .stage_atomic_plan(Pubkey::default(), "first", proof.clone())
            .unwrap();
        let mut changed = proof;
        changed.plan.compute_unit_price = Some(1);
        assert!(reserve(&mut ledger, &self::transaction(&changed)).is_err());
        assert_eq!(ledger.state.sequence, sequence);
        assert_eq!(ledger.state.portfolio.pending_count(), 0);
    }
    #[test]
    fn contracts_survive_restart_but_unsubmitted_proofs_do_not() {
        let config = super::super::tests::config();
        let authority = Authority::open(config.clone()).unwrap();
        let proof = proof();
        let transaction = transaction(&proof);
        let signature = transaction.signatures[0];
        {
            let mut ledger = authority.lock().unwrap();
            ledger
                .serialize_wallet(Pubkey::default(), policy())
                .unwrap();
            inventory(&mut ledger);
            ledger
                .stage_atomic_plan(Pubkey::default(), "first", proof.clone())
                .unwrap();
            reserve(&mut ledger, &transaction).unwrap();
            assert!(ledger.staged_atomic.is_empty());
            assert!(reserve(&mut ledger, &transaction).is_err());
        }
        drop(authority);
        let restored = Authority::open(config).unwrap();
        let mut ledger = restored.lock().unwrap();
        assert!(ledger.staged_atomic.is_empty());
        assert_eq!(
            ledger.state.records[&signature.to_string()].atomic.as_ref(),
            Some(&proof.contract)
        );
        assert!(ledger.reconcile(signature, 3).is_err());
        ledger.settle(signature, receipt(&proof.contract)).unwrap();
        let sequence = ledger.state.sequence;
        ledger.settle(signature, receipt(&proof.contract)).unwrap();
        assert_eq!(ledger.state.sequence, sequence);
        assert_eq!(ledger.state.portfolio.budget().committed, 3);
        assert_eq!(ledger.state.portfolio.pending_count(), 0);
    }
    #[test]
    fn return_floor_violation_holds_authority_without_releasing_the_lease() {
        let authority = Authority::open(super::super::tests::config()).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger
            .serialize_wallet(Pubkey::default(), policy())
            .unwrap();
        inventory(&mut ledger);
        let proof = proof();
        let transaction = transaction(&proof);
        ledger
            .stage_atomic_plan(Pubkey::default(), "first", proof.clone())
            .unwrap();
        reserve(&mut ledger, &transaction).unwrap();
        let mut bad = receipt(&proof.contract);
        bad.changes[1].after = 102;
        assert!(ledger.settle(transaction.signatures[0], bad).is_err());
        assert!(ledger.state.portfolio.is_held());
        assert_eq!(ledger.state.portfolio.pending_count(), 1);
    }
}
