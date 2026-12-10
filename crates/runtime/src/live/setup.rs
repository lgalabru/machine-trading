//! Bounded wallet preparation while a deployment is held. Never a strategy step.
mod store;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use mtx_core::{
    risk::accounting::InventorySnapshot,
    setup::{Policy, Status, Target},
};
use mtx_kit::chain::{ChainClient, InstructionGroup, TransactionPlan, TransactionSigner};
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_transaction::versioned::VersionedTransaction;

use crate::venue::amm::{self, Direction, Mode};

/// One acquisition per target, plus one retry per target after finalized failure.
const ATTEMPTS_MAX: u32 = 32;
/// Setup is slow-path work, bounded independently of trading deadlines.
pub const DEADLINE: Duration = Duration::from_secs(60);
/// Do not reuse quotes beyond one inventory refresh interval.
const QUOTE_AGE_MAX: Duration = Duration::from_secs(5);
/// A single pool swap fits below the chain's transaction compute ceiling.
const COMPUTE_MAX: u32 = 1_400_000;

pub fn path(directory: &Path, name: &str) -> PathBuf {
    directory.join(format!("{name}.setup.json"))
}

/// Pending evidence outranks balances: an external deposit cannot hide a send.
pub fn pending(path: &Path, policy: &Policy, wallet: &str) -> Result<Option<Status>, String> {
    let Some(state) = store::read(path)? else {
        if path.with_extension("setup-lock").exists() {
            return Err("setup ledger missing".into());
        }
        return Ok(None);
    };
    state.validate(policy, wallet)?;
    if let Some(why) = state.fault {
        return Ok(Some(Status::Blocked { why }));
    }
    Ok(state.pending.map(|pending| Status::Reconciling {
        signature: pending.signature,
    }))
}

/// The slot setup's last acquisition finalized in, if any: what tells an
/// execution recorded before roles existed apart as funding
/// ([`mtx_core::results::compute`]).
pub fn funding_slot(path: &Path) -> Option<u64> {
    // An unreadable or absent ledger just leaves older records unlabeled.
    let state = store::read(path).ok()??;
    (state.finalized_slot > 0).then_some(state.finalized_slot)
}

pub fn check_ready(path: &Path, slot: u64) -> Result<(), String> {
    if store::read(path)?.is_some_and(|state| state.finalized_slot > slot) {
        return Err("setup inventory predates its acquisition receipt".into());
    }
    Ok(())
}

/// The installed AMM seats spend from standard associated token accounts.
/// Other owner accounts remain inventory, but cannot satisfy this adapter.
pub(crate) fn associated_inventory(
    snapshot: &InventorySnapshot,
) -> Result<InventorySnapshot, String> {
    let owner: Pubkey = snapshot
        .owner
        .parse()
        .map_err(|_| "invalid setup inventory owner")?;
    let mut inventory = snapshot.clone();
    inventory.tokens.retain(|token| {
        let Ok(mint) = token.mint.parse::<Pubkey>() else {
            return false;
        };
        [
            mtx_kit::token::TOKEN_PROGRAM_ID,
            mtx_kit::token::TOKEN_2022_PROGRAM_ID,
        ]
        .iter()
        .any(|program| {
            token.account
                == mtx_kit::token::associated_token_address(&owner, &mint, program).to_string()
        })
    });
    Ok(inventory)
}

pub struct Request {
    pub term: Option<mtx_core::mandate::Term>,
    pub policy: Policy,
    pub path: PathBuf,
    pub rpc_url: String,
    pub inventory: Option<(InventorySnapshot, u64)>,
    pub signer: Arc<Keypair>,
    pub chain: Arc<dyn ChainClient>,
    pub cancelled: Arc<AtomicBool>,
}

impl Request {
    /// One acquisition at most. The next call reconciles it before planning more.
    pub async fn run(&self) -> Result<Status, String> {
        self.policy.validate()?;
        let owner = self.signer.address();
        let mut store = store::Store::open(&self.path, &self.policy, &owner.to_string())?;
        if let Some(why) = &store.state.fault {
            return Err(why.clone());
        }
        if let Some(status) = self.reconcile(&mut store).await? {
            return Ok(status);
        }
        let (snapshot, observed_ms) = self
            .inventory
            .as_ref()
            .ok_or("setup balance evidence unavailable")?;
        // Three active polling intervals, matching trading inventory admission.
        if now_ms()
            .checked_sub(*observed_ms)
            .is_none_or(|age| age > 15_000)
        {
            return Ok(Status::Checking);
        }
        if snapshot.owner != owner.to_string() {
            return Err("setup balance owner mismatch".into());
        }
        let inventory = associated_inventory(snapshot)?;
        if inventory.slot < store.state.finalized_slot {
            return Ok(Status::Checking);
        }
        let deficits = self.policy.deficits(&inventory)?;
        let native_deficit_lamports = self
            .policy
            .native_required(&deficits)?
            .saturating_sub(inventory.native_lamports);
        if native_deficit_lamports > 0 {
            return Ok(Status::FundingRequired {
                deficits,
                native_deficit_lamports,
            });
        }
        if deficits.is_empty() {
            return Ok(Status::Ready {
                slot: inventory.slot,
                observed_ms: now_ms(),
            });
        }
        let Some(target) = deficits
            .iter()
            .find(|target| target.mint != self.policy.funding_mint || target.atoms == 0)
        else {
            return Ok(Status::FundingRequired {
                deficits,
                native_deficit_lamports,
            });
        };
        self.acquire(&mut store, target, &inventory).await
    }

    async fn acquire(
        &self,
        store: &mut store::Store,
        target: &Target,
        inventory: &InventorySnapshot,
    ) -> Result<Status, String> {
        if store.state.attempts >= ATTEMPTS_MAX {
            return Err("setup attempt limit exhausted".into());
        }
        let rpc = mtx_kit::chain::RpcChainClient::new(self.rpc_url.clone());
        let rent = rpc
            .rpc()
            .get_minimum_balance_for_rent_exemption(mtx_kit::token::ACCOUNT_LEN)
            .await
            .map_err(|_| "setup rent quote unavailable")?;
        let (transaction, input, cost) = self.prepare(target, inventory, rent).await?;
        if self.cancelled.load(Ordering::Acquire) {
            return Err("setup cancelled".into());
        }
        if let Some(term) = self.term {
            let slot = self
                .chain
                .get_slot()
                .await
                .map_err(|error| error.to_string())?;
            if slot > term.until_slot || term.from_slot.is_some_and(|from| slot < from) {
                return Err("setup is outside its mandate term".into());
            }
        }
        let signature = transaction
            .signatures
            .first()
            .ok_or("unsigned setup")?
            .to_string();
        store.state.reserve(store::Pending {
            signature: signature.clone(),
            input_atoms_max: input,
            output: target.clone(),
            cost_lamports_max: cost,
        })?;
        store.save()?;
        tracing::info!(counter.mtx_setup_acquisitions = 1_u64, funding_mint = %self.policy.funding_mint,
            input_atoms_max = input, cost_lamports_max = cost, %signature, "setup acquisition reserved");
        submission_outcome(store, signature, self.chain.send(&transaction).await)
    }

    async fn reconcile(&self, store: &mut store::Store) -> Result<Option<Status>, String> {
        if let Some(pending) = &store.state.pending {
            let signature = pending
                .signature
                .parse()
                .map_err(|_| "invalid pending setup signature")?;
            let receipt = self
                .chain
                .finalized_transaction(&signature)
                .await
                .map_err(|e| e.to_string())?;
            let Some(receipt) = receipt else {
                return Ok(Some(Status::Reconciling {
                    signature: signature.to_string(),
                }));
            };
            if let Err(why) = check_receipt(&store.state, pending, &receipt) {
                tracing::warn!(counter.mtx_setup_faults = 1_u64, %why, %signature, "setup receipt refused");
                store.state.fault = Some(why.clone());
                store.save()?;
                return Err(why);
            }
            // Maximum spend stays consumed, including failed attempts. Conservative
            // accounting cannot replenish authority from incomplete token metadata.
            tracing::info!(counter.mtx_setup_finalized = 1_u64, fee_lamports = receipt.fee_lamports, %signature, "setup receipt reconciled");
            store.state.finalized_slot = store.state.finalized_slot.max(receipt.slot);
            store.state.pending = None;
            store.save()?;
        }
        Ok(None)
    }

    async fn prepare(
        &self,
        target: &Target,
        inventory: &InventorySnapshot,
        rent: u64,
    ) -> Result<(VersionedTransaction, u64, u64), String> {
        let quoted_at = std::time::Instant::now();
        let (instructions, input) = if target.atoms == 0 {
            (self.create_account(target).await?, 0)
        } else {
            self.acquisition_instructions(target, inventory).await?
        };
        let plan = TransactionPlan::from_group(
            &InstructionGroup::new("deployment setup", instructions),
            COMPUTE_MAX,
        );
        let owner = self.signer.address();
        if plan.serialized_size(&owner) > mtx_kit::chain::MAX_TRANSACTION_SIZE {
            return Err("setup transaction oversized".into());
        }
        let blockhash = self
            .chain
            .get_latest_blockhash()
            .await
            .map_err(|e| e.to_string())?;
        let mut transaction = plan
            .versioned(&owner, blockhash)
            .map_err(|e| e.to_string())?;
        let simulation = self
            .chain
            .simulate(&transaction, &[owner])
            .await
            .map_err(|e| e.to_string())?;
        if simulation.error.is_some() {
            return Err("setup simulation failed".into());
        }
        let after = simulation
            .lamports_of(&owner)
            .ok_or("setup simulation omitted payer")?;
        let fee = self
            .chain
            .transaction_fee(&transaction)
            .await
            .map_err(|e| e.to_string())?;
        // Reserve both possible ATA creations even if they already exist.
        // This bound is independent of deposits between inventory and simulation.
        let cost = rent
            .checked_mul(2)
            .and_then(|rent| rent.checked_add(fee))
            .ok_or("setup native cost overflow")?;
        if after < self.policy.native_reserve_lamports
            || inventory.native_lamports.saturating_sub(cost) < self.policy.native_reserve_lamports
        {
            return Err("setup would spend native reserve".into());
        }
        // Quotes are slow-path inputs, never indefinitely reusable instructions.
        if quoted_at.elapsed() > QUOTE_AGE_MAX {
            return Err("setup quote expired".into());
        }
        self.signer
            .sign_transaction(&mut transaction)
            .await
            .map_err(|e| e.to_string())?;
        Ok((transaction, input, cost))
    }

    /// Account installation grants no authority to acquire the asset.
    async fn create_account(
        &self,
        target: &Target,
    ) -> Result<Vec<solana_transaction::Instruction>, String> {
        assert_eq!(target.atoms, 0);
        let mint = target
            .mint
            .parse::<Pubkey>()
            .map_err(|_| "invalid account target mint")?;
        let account = self
            .chain
            .get_account(&mint)
            .await
            .map_err(|error| error.to_string())?
            .ok_or("account target mint missing")?;
        let decoded = mtx_kit::token::Mint::decode(&account.owner, &account.data)
            .map_err(|error| error.to_string())?;
        // Extension-specific rent and transfer behavior require explicit support.
        if !decoded.extensions.is_empty() || decoded.paused || decoded.frozen_by_default {
            return Err("account installation requires an extension-free mint".into());
        }
        let owner = self.signer.address();
        Ok(vec![mtx_kit::chain::token::create_ata_idempotent_for(
            &owner,
            &owner,
            &mint,
            &account.owner,
        )])
    }

    async fn acquisition_instructions(
        &self,
        target: &Target,
        inventory: &InventorySnapshot,
    ) -> Result<(Vec<solana_transaction::Instruction>, u64), String> {
        let (pool, state, quote) = self.quote(target).await?;
        let input = u128::from(quote.amount_in)
            .checked_mul(u128::from(10_000 + self.policy.slippage_bps_max))
            .ok_or("setup slippage overflow")?
            .div_ceil(10_000);
        let input = u64::try_from(input).map_err(|_| "setup input overflow")?;
        self.check_funding(inventory, input)?;
        let order = amm::SwapOrder {
            direction: quote.direction,
            mode: Mode::ExactOut,
            amount: target.atoms,
            other_amount_threshold: input,
        };
        let seat = amm::PoolSeat::new(pool, self.chain.clone(), self.signer.insecure_clone());
        let instructions = seat.swap_instructions(&state, &order, &quote)?;
        Ok((instructions, input))
    }

    async fn quote(&self, target: &Target) -> Result<(amm::Pool, amm::State, amm::Quoted), String> {
        let funding: Pubkey = self
            .policy
            .funding_mint
            .parse()
            .map_err(|_| "invalid funding mint")?;
        let output: Pubkey = target.mint.parse().map_err(|_| "invalid output mint")?;
        let mut best = None;
        for venue in &self.policy.venues {
            let pool = amm::Pool::read(self.chain.as_ref(), venue)
                .await
                .map_err(|e| e.to_string())?;
            let direction = if pool.base.mint == funding && pool.quote.mint == output {
                Direction::BaseIn
            } else if pool.quote.mint == funding && pool.base.mint == output {
                Direction::QuoteIn
            } else {
                continue;
            };
            if pool.base.token_program != mtx_kit::token::TOKEN_PROGRAM_ID
                || pool.quote.token_program != mtx_kit::token::TOKEN_PROGRAM_ID
            {
                return Err("setup requires standard SPL tokens".into());
            }
            let state = amm::State::read(self.chain.as_ref(), &pool)
                .await
                .map_err(|e| e.to_string())?;
            let quote = state.quote(&pool.address, direction, Mode::ExactOut, target.atoms)?;
            if best.as_ref().is_none_or(
                |(_, _, previous): &(amm::Pool, amm::State, amm::Quoted)| {
                    quote.amount_in < previous.amount_in
                },
            ) {
                best = Some((pool, state, quote));
            }
        }
        best.ok_or_else(|| "no permitted direct setup route".into())
    }

    fn check_funding(&self, inventory: &InventorySnapshot, input: u64) -> Result<(), String> {
        let available = inventory
            .tokens
            .iter()
            .filter(|t| !t.frozen && t.mint == self.policy.funding_mint)
            .try_fold(0u64, |sum, t| sum.checked_add(t.atoms))
            .ok_or("setup funding overflow")?;
        let retained = self
            .policy
            .targets
            .iter()
            .find(|t| t.mint == self.policy.funding_mint)
            .map_or(0, |t| t.atoms);
        if input
            .checked_add(retained)
            .is_none_or(|needed| needed > available)
        {
            return Err("setup requires additional funding".into());
        }
        Ok(())
    }
}

fn submission_outcome(
    store: &mut store::Store,
    signature: String,
    result: Result<solana_transaction::Signature, mtx_kit::chain::ChainError>,
) -> Result<Status, String> {
    assert_eq!(
        store.state.pending.as_ref().map(|p| &p.signature),
        Some(&signature)
    );
    match result {
        Ok(actual) if actual.to_string() == signature => Ok(Status::Reconciling { signature }),
        Ok(_) => Err("setup transport signature mismatch; reservation retained".into()),
        Err(mtx_kit::chain::ChainError::NotSubmitted(why)) => {
            store.state.cancel_not_submitted(&signature)?;
            assert!(store.state.pending.is_none());
            store.save()?;
            tracing::info!(counter.mtx_setup_refused = 1_u64, %signature, %why, "setup reservation released before submission");
            Err(format!("setup was not submitted: {why}"))
        }
        // Only a typed pre-send refusal can release this fresh reservation.
        // RPC diagnostics and transport failures have unknown outcomes.
        Err(error) => Err(error.to_string()),
    }
}

fn check_receipt(
    state: &store::State,
    pending: &store::Pending,
    receipt: &mtx_kit::chain::TransactionSummary,
) -> Result<(), String> {
    if pending.signature != receipt.signature.to_string() || receipt.slot == 0 {
        return Err("invalid setup receipt identity".into());
    }
    let owner: Pubkey = state.wallet.parse().map_err(|_| "invalid setup owner")?;
    let native = receipt
        .lamport_change(&owner)
        .ok_or("setup receipt omitted payer")?;
    if native < -i128::from(pending.cost_lamports_max) {
        return Err("setup native cost exceeded reservation".into());
    }
    if receipt.error.is_none() {
        let funding = state
            .policy
            .funding_mint
            .parse()
            .map_err(|_| "invalid funding mint")?;
        let output = pending
            .output
            .mint
            .parse()
            .map_err(|_| "invalid target mint")?;
        if receipt.token_change(&owner, &funding) < -i128::from(pending.input_atoms_max)
            || receipt.token_change(&owner, &output) < i128::from(pending.output.atoms)
        {
            return Err("setup receipt violated acquisition limits".into());
        }
    }
    Ok(())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use mtx_core::setup::Target;
    use mtx_kit::chain::{ChainError, SimulationOutcome, TokenBalanceChange, TransactionSummary};
    use solana_account::Account;
    use solana_rpc_client_api::filter::RpcFilterType;
    use solana_transaction::{Hash, Signature};

    use super::*;

    struct ReceiptOnly(Option<TransactionSummary>);
    #[async_trait::async_trait]
    impl ChainClient for ReceiptOnly {
        async fn get_token_accounts_by_owner(
            &self,
            _: &Pubkey,
            _: &Pubkey,
        ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
            panic!("recovery must not acquire")
        }
        async fn finalized_transaction(
            &self,
            _: &Signature,
        ) -> Result<Option<TransactionSummary>, ChainError> {
            Ok(self.0.clone())
        }
        async fn get_account(&self, _: &Pubkey) -> Result<Option<Account>, ChainError> {
            panic!("recovery must not acquire")
        }
        async fn get_multiple_accounts(
            &self,
            _: &[Pubkey],
        ) -> Result<Vec<Option<Account>>, ChainError> {
            panic!("recovery must not acquire")
        }
        async fn get_program_accounts(
            &self,
            _: &Pubkey,
            _: Vec<RpcFilterType>,
        ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
            panic!("recovery must not acquire")
        }
        async fn get_balance(&self, _: &Pubkey) -> Result<u64, ChainError> {
            panic!("recovery must not acquire")
        }
        async fn get_slot(&self) -> Result<u64, ChainError> {
            panic!("recovery must not acquire")
        }
        async fn get_latest_blockhash(&self) -> Result<Hash, ChainError> {
            panic!("recovery must not acquire")
        }
        async fn simulate(
            &self,
            _: &VersionedTransaction,
            _: &[Pubkey],
        ) -> Result<SimulationOutcome, ChainError> {
            panic!("recovery must not acquire")
        }
        async fn send_and_confirm(
            &self,
            _: &VersionedTransaction,
        ) -> Result<Signature, ChainError> {
            panic!("recovery must not acquire")
        }
        async fn get_transaction(
            &self,
            _: &Signature,
        ) -> Result<Option<TransactionSummary>, ChainError> {
            panic!("only finalized receipts establish setup")
        }
    }
    fn fixture() -> (Request, store::Store, TransactionSummary) {
        let signer = Arc::new(Keypair::new());
        let owner = signer.address();
        let output = Pubkey::new_unique();
        let funding = Pubkey::new_unique();
        let policy = Policy {
            funding_mint: funding.to_string(),
            spend_atoms_max: 100,
            cost_lamports_max: 10,
            native_reserve_lamports: 5,
            slippage_bps_max: 50,
            venues: vec![],
            targets: vec![Target {
                mint: output.to_string(),
                atoms: 20,
            }],
        };
        let directory = std::env::temp_dir().join(format!("mtx-setup-recovery-{owner}"));
        std::fs::create_dir(&directory).unwrap();
        let path = path(&directory, "synthetic");
        let mut store = store::Store::open(&path, &policy, &owner.to_string()).unwrap();
        let signature = Signature::from([7; 64]);
        store
            .state
            .reserve(store::Pending {
                signature: signature.to_string(),
                input_atoms_max: 100,
                output: policy.targets[0].clone(),
                cost_lamports_max: 10,
            })
            .unwrap();
        store.save().unwrap();
        let receipt = TransactionSummary {
            signature,
            slot: 10,
            block_time: None,
            fee_lamports: 2,
            error: None,
            logs: vec![],
            account_keys: vec![owner],
            pre_balances: vec![100],
            post_balances: vec![90],
            inner_instructions: vec![],
            token_balance_changes: vec![
                TokenBalanceChange {
                    account: Pubkey::new_unique(),
                    mint: funding,
                    owner: Some(owner),
                    pre_amount: 100,
                    post_amount: 0,
                },
                TokenBalanceChange {
                    account: Pubkey::new_unique(),
                    mint: output,
                    owner: Some(owner),
                    pre_amount: 0,
                    post_amount: 20,
                },
            ],
        };
        let request = Request {
            term: None,
            policy,
            path,
            rpc_url: "http://synthetic.invalid".into(),
            inventory: None,
            signer,
            chain: Arc::new(ReceiptOnly(None)),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        (request, store, receipt)
    }
    #[tokio::test]
    async fn account_installation_never_builds_a_swap_or_accepts_missing_mints() {
        let (mut request, _store, _) = fixture();
        let chain = Arc::new(mtx_kit::chain::mock::MockChainClient::new());
        request.chain = chain.clone();
        let mut target = request.policy.targets[0].clone();
        target.atoms = 0;
        assert!(request.create_account(&target).await.is_err());
        let mint = target.mint.parse::<Pubkey>().unwrap();
        let mut data = vec![0; mtx_kit::token::MINT_LEN];
        data[45] = 1;
        for program in [
            mtx_kit::token::TOKEN_PROGRAM_ID,
            mtx_kit::token::TOKEN_2022_PROGRAM_ID,
        ] {
            chain.set_account(
                mint,
                Account {
                    lamports: 1,
                    data: data.clone(),
                    owner: program,
                    executable: false,
                    rent_epoch: 0,
                },
            );
            let instructions = request.create_account(&target).await.unwrap();
            assert_eq!(instructions.len(), 1);
            let owner = request.signer.address();
            assert_eq!(
                instructions[0],
                mtx_kit::chain::token::create_ata_idempotent_for(&owner, &owner, &mint, &program)
            );
            assert!(chain.sent().is_empty());
        }
        chain.set_account(
            mint,
            Account {
                lamports: 1,
                data,
                owner: Pubkey::new_unique(),
                executable: false,
                rent_epoch: 0,
            },
        );
        assert!(request.create_account(&target).await.is_err());
    }

    #[test]
    fn only_associated_accounts_establish_spendable_setup_inventory() {
        use mtx_core::risk::accounting::TokenHolding;
        let owner = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let mut inventory = InventorySnapshot {
            owner: owner.to_string(),
            slot: 1,
            native_lamports: 5,
            tokens: vec![TokenHolding {
                account: Pubkey::new_unique().to_string(),
                mint: mint.to_string(),
                atoms: 100,
                frozen: false,
                native_backing_and_rent_lamports: 0,
            }],
        };
        assert!(associated_inventory(&inventory).unwrap().tokens.is_empty());
        inventory.tokens[0].account = mtx_kit::chain::token::ata(&owner, &mint).to_string();
        assert_eq!(associated_inventory(&inventory).unwrap().tokens.len(), 1);
    }

    #[tokio::test]
    async fn finalized_failure_preserves_spent_authority_without_requiring_output() {
        let (mut request, mut store, mut receipt) = fixture();
        receipt.error = Some(solana_transaction::TransactionError::AccountNotFound);
        receipt.token_balance_changes.clear();
        request.chain = Arc::new(ReceiptOnly(Some(receipt)));
        assert!(request.reconcile(&mut store).await.unwrap().is_none());
        assert!(store.state.pending.is_none());
        assert_eq!(
            (store.state.spent_atoms, store.state.spent_lamports),
            (100, 10)
        );
    }

    #[tokio::test]
    async fn unknown_outcomes_preserve_reservation_across_restart() {
        let (request, mut store, _) = fixture();
        assert!(matches!(
            request.reconcile(&mut store).await.unwrap(),
            Some(Status::Reconciling { .. })
        ));
        drop(store);
        let recovered = store::Store::open(
            &request.path,
            &request.policy,
            &request.signer.address().to_string(),
        )
        .unwrap();
        assert!(recovered.state.pending.is_some());
        assert_eq!(recovered.state.spent_atoms, 100);
    }
    #[test]
    fn proven_refusal_releases_the_fresh_reservation_durably() {
        let (request, mut store, receipt) = fixture();
        assert!(
            submission_outcome(
                &mut store,
                receipt.signature.to_string(),
                Err(ChainError::NotSubmitted("held".into()))
            )
            .is_err()
        );
        assert_eq!(
            (store.state.spent_atoms, store.state.spent_lamports),
            (0, 0)
        );
        assert_eq!(store.state.attempts, 1);
        drop(store);
        let recovered = store::Store::open(
            &request.path,
            &request.policy,
            &request.signer.address().to_string(),
        )
        .unwrap();
        assert!(recovered.state.pending.is_none());
        assert_eq!(recovered.state.spent_atoms, 0);
        assert_eq!(recovered.state.attempts, 1);
    }

    #[test]
    fn rpc_wording_cannot_release_an_unknown_submission() {
        let (request, mut store, receipt) = fixture();
        assert!(
            submission_outcome(
                &mut store,
                receipt.signature.to_string(),
                Err(ChainError::Rpc("not submitted".into()))
            )
            .is_err()
        );
        drop(store);
        let recovered = store::Store::open(
            &request.path,
            &request.policy,
            &request.signer.address().to_string(),
        )
        .unwrap();
        assert!(recovered.state.pending.is_some());
        assert_eq!(recovered.state.spent_atoms, 100);
        assert_eq!(recovered.state.spent_lamports, 10);
    }

    #[tokio::test]
    async fn finalized_success_requires_inventory_at_or_after_receipt() {
        let (mut request, mut store, receipt) = fixture();
        request.chain = Arc::new(ReceiptOnly(Some(receipt)));
        assert!(request.reconcile(&mut store).await.unwrap().is_none());
        assert!(store.state.pending.is_none());
        assert_eq!(store.state.spent_atoms, 100);
        assert!(check_ready(&request.path, 9).is_err());
        assert!(check_ready(&request.path, 10).is_ok());
    }
    #[tokio::test]
    async fn receipt_breaches_keep_the_deployment_quarantined() {
        for fault in 0..3 {
            let (mut request, mut store, mut receipt) = fixture();
            match fault {
                0 => receipt.post_balances[0] = 89,
                1 => receipt.token_balance_changes[0].pre_amount = 101,
                2 => receipt.token_balance_changes[1].post_amount = 19,
                _ => unreachable!(),
            }
            request.chain = Arc::new(ReceiptOnly(Some(receipt)));
            assert!(request.reconcile(&mut store).await.is_err());
            assert!(store.state.pending.is_some());
            assert!(matches!(
                pending(
                    &request.path,
                    &request.policy,
                    &request.signer.address().to_string()
                )
                .unwrap(),
                Some(Status::Blocked { .. })
            ));
        }
    }
}
