//! Ephemeral host route proofs. Losing a proof on restart removes permission to send.
use mtx_core::inventory_cycle::{InputMode, Intent, Side};
use mtx_kit::chain::TransactionPlan;
use solana_pubkey::Pubkey;
use solana_transaction::versioned::VersionedTransaction;

use super::{Authority, cycles::Admission};
// Match the route profile, the v1 transaction size and u8 account-index space.
const LOOKUP_TABLES_MAX: usize = 4;
const INSTRUCTION_BYTES_MAX: usize = mtx_kit::chain::MAX_TRANSACTION_SIZE;
const ACCOUNT_KEYS_MAX: usize = 256;

#[derive(Clone)]
pub struct InventoryPlan {
    pub plan: TransactionPlan,
    pub side: Side,
    pub input_units_max: u64,
    pub output_units_min: u64,
    pub quoted_ms: u64,
}

impl Authority {
    /// The caller is the trusted venue guard after matching complete host-built swaps.
    pub fn stage_inventory_plan(
        &mut self,
        wallet: Pubkey,
        strategy: &str,
        plan: InventoryPlan,
    ) -> Result<(), String> {
        self.check_scope(strategy, wallet)?;
        let cycle = self.inventory_cycle(wallet)?;
        if cycle.pending().is_some()
            || plan.plan.instructions.len() != 2
            || plan.plan.lookup_tables.len() > LOOKUP_TABLES_MAX
            || plan.plan.instructions.iter().any(|instruction| {
                instruction.data.len() > INSTRUCTION_BYTES_MAX
                    || instruction.accounts.len() > ACCOUNT_KEYS_MAX
            })
            || plan.input_units_max == 0
            || plan.output_units_min == 0
        {
            return Err("inventory route pending or invalid".into());
        }
        if self.staged_inventory.len() >= super::SCOPES_MAX
            && !self.staged_inventory.contains_key(&wallet)
        {
            return Err("inventory route proof capacity exceeded".into());
        }
        self.staged_inventory
            .insert(wallet, (strategy.into(), plan));
        assert!(self.staged_inventory.len() <= super::SCOPES_MAX);
        Ok(())
    }

    pub(super) fn inventory_admission(
        &self,
        wallet: Pubkey,
        strategy: &str,
        transaction: &VersionedTransaction,
        digest: [u8; 32],
        last_valid_block_height: u64,
        now_ms: u64,
    ) -> Result<Admission, String> {
        let (owner, staged) = self
            .staged_inventory
            .get(&wallet)
            .ok_or("inventory route has no host proof")?;
        if owner != strategy {
            return Err("inventory route belongs to another strategy".into());
        }
        let expected = staged
            .plan
            .versioned_message(&wallet, *transaction.message.recent_blockhash())
            .map_err(|error| error.to_string())?;
        if expected != transaction.message {
            return Err("signed inventory message differs from host route".into());
        }
        let cycle = self.inventory_cycle(wallet)?;
        let held = self.inventory_balance(
            wallet,
            Pubkey::new_from_array(cycle.policy().inventory_mint),
            now_ms,
        )?;
        if held != cycle.inventory_units() {
            return Err(
                "wallet inventory differs from tracked position; explicit reconciliation required"
                    .into(),
            );
        }
        let mint = match staged.side {
            Side::Buy => cycle.policy().settlement_mint,
            Side::Sell => cycle.policy().inventory_mint,
        };
        let available_input_units =
            self.inventory_balance(wallet, Pubkey::new_from_array(mint), now_ms)?;
        Ok(Admission {
            wallet: wallet.to_bytes(),
            available_input_units,
            now_ms,
            intent: Intent {
                sequence: cycle.next_sequence().map_err(|error| error.to_string())?,
                transaction_digest: digest,
                side: staged.side,
                input_units: staged.input_units_max,
                input_mode: InputMode::UpTo,
                output_units_min: staged.output_units_min,
                quoted_ms: staged.quoted_ms,
                last_valid_block_height,
            },
        })
    }
}
