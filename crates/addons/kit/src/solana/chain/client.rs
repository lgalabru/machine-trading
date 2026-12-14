//! Chain access behind a trait.
//!
//! [`ChainClient`] is the narrow set of node operations this crate needs. The
//! production implementation, [`RpcChainClient`], wraps the non-blocking RPC
//! client at `confirmed` commitment (account reads at `processed` behind a
//! shared floor with [`RpcChainClient::with_fresh_reads`]); tests use
//! [`MockChainClient`](crate::solana::chain::mock::MockChainClient). Keeping the
//! surface small is deliberate: every method here is something we have to be
//! able to fake deterministically.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use solana_account::Account;
use solana_account_decoder_client_types::{UiAccount, UiAccountData, UiAccountEncoding};
use solana_commitment_config::CommitmentConfig;
use solana_pubkey::Pubkey;
use solana_rpc_client::{
    nonblocking::rpc_client::RpcClient, rpc_client::GetConfirmedSignaturesForAddress2Config,
};
use solana_rpc_client_api::{
    client_error::Error as ClientError,
    config::{
        RpcAccountInfoConfig, RpcProgramAccountsConfig, RpcSendTransactionConfig,
        RpcSimulateTransactionAccountsConfig, RpcSimulateTransactionConfig, RpcTransactionConfig,
    },
    filter::RpcFilterType,
};
use solana_transaction::{Hash, Signature, TransactionError, versioned::VersionedTransaction};
use solana_transaction_status_client_types::{
    EncodedConfirmedTransactionWithStatusMeta, UiInstruction, UiTransactionEncoding,
    UiTransactionTokenBalance, option_serializer::OptionSerializer,
};

use crate::solana::chain::error::ChainError;

/// Result of simulating one transaction.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SimulationOutcome {
    /// Bank that evaluated this transaction. Absent evidence cannot authorize
    /// a balance-delta proof against a separately read account snapshot.
    pub context_slot: Option<u64>,
    /// Compute units the transaction consumed.
    pub units_consumed: Option<u64>,
    /// Program logs.
    pub logs: Vec<String>,
    /// The failure, if the transaction would fail.
    pub error: Option<TransactionError>,
    /// Post-simulation state of the watched accounts, in request order.
    /// `None` means the account would not exist after the transaction.
    pub accounts: Vec<(Pubkey, Option<Account>)>,
}

impl SimulationOutcome {
    /// Post-simulation lamports of a watched account, if it was watched.
    pub fn lamports_of(&self, key: &Pubkey) -> Option<u64> {
        self.accounts
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, acct)| acct.as_ref().map_or(0, |a| a.lamports))
    }
}

/// Token balance of one account before and after a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenBalanceChange {
    /// The token account.
    pub account: Pubkey,
    /// Its mint.
    pub mint: Pubkey,
    /// Its owner, when the node reports it.
    pub owner: Option<Pubkey>,
    /// Balance before, in native units. Zero if the account did not exist.
    pub pre_amount: u64,
    /// Balance after, in native units. Zero if the account was closed.
    pub post_amount: u64,
}

/// What a confirmed transaction did, as far as balances are concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionSummary {
    /// The transaction.
    pub signature: Signature,
    /// Slot it landed in.
    pub slot: u64,
    /// Block time, when the node reports it.
    pub block_time: Option<DateTime<Utc>>,
    /// Fee paid by the payer, in lamports.
    pub fee_lamports: u64,
    /// On-chain failure, if the transaction landed but failed.
    pub error: Option<TransactionError>,
    /// Program logs, when the node reports them.
    pub logs: Vec<String>,
    /// Every account the transaction touched, in index order.
    pub account_keys: Vec<Pubkey>,
    /// Lamports per account before.
    pub pre_balances: Vec<u64>,
    /// Lamports per account after.
    pub post_balances: Vec<u64>,
    /// Token balance changes.
    pub token_balance_changes: Vec<TokenBalanceChange>,
    /// Instructions programs invoked, in execution order, such as the log
    /// instructions programs call on themselves to record events.
    pub inner_instructions: Vec<InnerInstruction>,
}

/// One instruction a program invoked while the transaction ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InnerInstruction {
    /// The index of the transaction's instruction that invoked it.
    pub outer: u8,
    /// The invoked program.
    pub program: Pubkey,
    /// Its data.
    pub data: Vec<u8>,
}

impl TransactionSummary {
    /// `post − pre` lamports for `key`, if it was in the transaction.
    pub fn lamport_change(&self, key: &Pubkey) -> Option<i128> {
        let index = self.account_keys.iter().position(|k| k == key)?;
        let pre = *self.pre_balances.get(index)?;
        let post = *self.post_balances.get(index)?;
        Some(i128::from(post) - i128::from(pre))
    }

    /// Lamport change for the fee payer with the fee added back: what the
    /// transaction itself moved, independent of the cost of sending it.
    pub fn lamport_change_before_fee(&self, payer: &Pubkey) -> Option<i128> {
        Some(self.lamport_change(payer)? + i128::from(self.fee_lamports))
    }

    /// Net change of `mint` across all token accounts owned by `owner`.
    pub fn token_change(&self, owner: &Pubkey, mint: &Pubkey) -> i128 {
        self.token_balance_changes
            .iter()
            .filter(|c| c.owner.as_ref() == Some(owner) && &c.mint == mint)
            .map(|c| i128::from(c.post_amount) - i128::from(c.pre_amount))
            .sum()
    }
}

/// A single bank's account batch. The slot is the RPC context, not a second read.
#[derive(Debug, Clone)]
pub struct AccountSnapshot {
    pub slot: u64,
    pub accounts: Vec<Option<Account>>,
}
/// Solana getMultipleAccounts accepts at most 100 keys.
pub const SNAPSHOT_ACCOUNTS_MAX: usize = 100;

/// The node operations this crate depends on.
/// A recent blockhash chosen for a lifetime, and the last block height that
/// can include a transaction signed on it, when the chooser knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChosenBlockhash {
    pub hash: Hash,
    pub last_valid_block_height: Option<u64>,
}

#[async_trait]
pub trait ChainClient: Send + Sync {
    /// Fetches one account. `Ok(None)` if it does not exist.
    async fn get_account(&self, pubkey: &Pubkey) -> Result<Option<Account>, ChainError>;

    /// Fetches several accounts in one call, preserving order.
    async fn get_multiple_accounts(
        &self,
        pubkeys: &[Pubkey],
    ) -> Result<Vec<Option<Account>>, ChainError>;

    /// Read one coherent bank snapshot. Readers without context support refuse.
    async fn account_snapshot(&self, keys: &[Pubkey]) -> Result<AccountSnapshot, ChainError> {
        let _ = keys;
        Err(ChainError::Rpc(
            "coherent account snapshots unsupported".into(),
        ))
    }

    /// Fetches accounts owned by `program` matching `filters`.
    async fn get_program_accounts(
        &self,
        program: &Pubkey,
        filters: Vec<RpcFilterType>,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError>;

    /// Every SPL token account `owner` holds for `mint`, its associated
    /// account or not: an enforcer counts them all, or a balance moved out
    /// of the associated account would go unseen.
    async fn get_token_accounts_by_owner(
        &self,
        owner: &Pubkey,
        mint: &Pubkey,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError>;

    /// Lamport balance of an account (zero if it does not exist).
    async fn get_balance(&self, pubkey: &Pubkey) -> Result<u64, ChainError>;

    /// The current slot.
    async fn get_slot(&self) -> Result<u64, ChainError>;

    /// A recent blockhash for building transactions.
    async fn get_latest_blockhash(&self) -> Result<Hash, ChainError>;

    /// The recent blockhash that gives a transaction `lifetime`
    /// (`mtx_core::blockhash`). Readers that only know the newest blockhash
    /// serve [`BlockhashLifetime::Latest`] and refuse the others: signing on
    /// the newest instead would let a time-sensitive send land late.
    ///
    /// [`BlockhashLifetime::Latest`]: mtx_core::blockhash::BlockhashLifetime::Latest
    async fn blockhash_for(
        &self,
        lifetime: mtx_core::blockhash::BlockhashLifetime,
    ) -> Result<ChosenBlockhash, ChainError> {
        match lifetime {
            mtx_core::blockhash::BlockhashLifetime::Latest => {
                let hash = self.get_latest_blockhash().await?;
                Ok(ChosenBlockhash {
                    hash,
                    last_valid_block_height: None,
                })
            }
            _ => Err(ChainError::NotSubmitted(
                "this client can't choose a blockhash by lifetime".into(),
            )),
        }
    }

    /// A blockhash and its explicit last-valid height when the reader supplies it.
    /// Legacy readers report no expiry; inventory execution must refuse that case.
    async fn latest_blockhash_context(&self) -> Result<(Hash, Option<u64>), ChainError> {
        self.get_latest_blockhash().await.map(|hash| (hash, None))
    }

    /// Whether a recent blockhash remains valid in the finalized bank. Readers
    /// without this evidence refuse maintenance rather than infer expiry.
    async fn finalized_blockhash_valid(&self, blockhash: &Hash) -> Result<bool, ChainError> {
        let _ = blockhash;
        Err(ChainError::Rpc(
            "finalized blockhash evidence unsupported".into(),
        ))
    }

    /// Simulates a transaction without signature verification, against the
    /// latest blockhash, returning the post-state of `watch` accounts.
    async fn simulate(
        &self,
        transaction: &VersionedTransaction,
        watch: &[Pubkey],
    ) -> Result<SimulationOutcome, ChainError>;

    /// Sends a signed transaction and waits for confirmation.
    async fn send_and_confirm(
        &self,
        transaction: &VersionedTransaction,
    ) -> Result<Signature, ChainError>;

    /// Sends a signed transaction and returns as soon as the node accepts
    /// it, without waiting for it to land.
    ///
    /// For worlds where a transaction lands after the sender's turn, such as
    /// a lockstep simulator that executes what a bot sent in its next block:
    /// waiting there would wait out the turn. The default waits
    /// ([`send_and_confirm`](Self::send_and_confirm)); clients that can hand a
    /// transaction over without waiting override it.
    /// Host timing and expiry travel with a signed message, never in its bytes.
    /// Adapters that rebroadcast must override this method to honor the deadline.
    async fn send_with_context(
        &self,
        transaction: &VersionedTransaction,
        context: Option<super::tx::SubmissionContext>,
    ) -> Result<Signature, ChainError> {
        if context.is_some() {
            return Err(ChainError::NotSubmitted(
                "transport does not support quote expiry".into(),
            ));
        }
        self.send(transaction).await
    }

    async fn send(&self, transaction: &VersionedTransaction) -> Result<Signature, ChainError> {
        self.send_and_confirm(transaction).await
    }

    /// Exact network fee for this message and blockhash. Unsupported readers
    /// fail closed; this value excludes transfers, rent and trading losses.
    async fn transaction_fee(&self, transaction: &VersionedTransaction) -> Result<u64, ChainError> {
        let _ = transaction;
        Err(ChainError::Rpc("transaction fee quotes unsupported".into()))
    }

    /// Finalized receipts are required before releasing a durable reservation.
    async fn finalized_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        let _ = signature;
        Err(ChainError::Rpc("finalized receipts unsupported".into()))
    }

    /// Fetches a confirmed transaction's balance effects. `Ok(None)` if the
    /// node does not have it yet.
    async fn get_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError>;

    /// The confirmed transactions that touched `address` in slots after
    /// `after_slot`, oldest first, with the slot each landed in: how an
    /// enforcer finds every fill a market recorded. The default refuses, so
    /// clients that can't list them still compile.
    async fn signatures_for_address(
        &self,
        address: &Pubkey,
        after_slot: u64,
    ) -> Result<Vec<(Signature, u64)>, ChainError> {
        let _ = (address, after_slot);
        Err(ChainError::Rpc(
            "this client can't list an address's transactions".into(),
        ))
    }
}

/// The signatures one `getSignaturesForAddress` page holds: the RPC's own
/// limit.
const SIGNATURES_PER_PAGE: usize = 1_000;

/// The pages [`ChainClient::signatures_for_address`] reads at most: 100,000
/// signatures, far more than any market takes between two reads of its
/// fills; past it the read is refused rather than paged without end.
const SIGNATURE_PAGES_MAX: usize = 100;

/// [`ChainClient`] over JSON-RPC at `confirmed` commitment.
///
/// `confirmed` rather than the client default `finalized`: on a local test
/// validator or surfnet, waiting for finality costs seconds per transaction
/// for no added safety.
pub struct RpcChainClient {
    receipts: Option<Box<RpcChainClient>>,
    rpc: RpcClient,
    url: String,
    /// Account reads at `processed`, never older than this slot
    /// ([`RpcChainClient::with_fresh_reads`]); `None` reads at `confirmed`.
    fresh: Option<FreshReads>,
}

/// The newest bank a series of account reads has seen. Every read asks the
/// node for at least this slot (`minContextSlot`) and raises it to the
/// slot it answered from, so a later read never sees an older bank than an
/// earlier one did. Shared by everything that must quote on the same state:
/// a strategy's own reads and the host's checks of what it decided.
#[derive(Debug, Clone, Default)]
pub struct FreshReads {
    floor: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

/// Retries of a read the node can't answer at the floor yet. The node's
/// `processed` bank moves back only when it switches forks; a few
/// milliseconds settle it, and past that the read fails rather than wait.
pub const FRESH_READ_RETRIES_MAX: u32 = 3;
/// The wait between those retries.
pub const FRESH_READ_RETRY_WAIT: std::time::Duration = std::time::Duration::from_millis(2);

impl FreshReads {
    pub fn new() -> Self {
        Self::default()
    }

    /// The newest slot read so far; 0 before the first read.
    pub fn floor(&self) -> u64 {
        self.floor.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Record that a read answered from `slot`. The floor never falls.
    pub fn observed(&self, slot: u64) {
        self.floor
            .fetch_max(slot, std::sync::atomic::Ordering::AcqRel);
        assert!(self.floor() >= slot, "the floor holds every slot read");
    }
}

impl RpcChainClient {
    /// Connects to `url`.
    pub fn new(url: impl Into<String>) -> Self {
        let url = url.into();
        Self {
            receipts: None,
            rpc: RpcClient::new_with_commitment(url.clone(), CommitmentConfig::confirmed()),
            url,
            fresh: None,
        }
    }

    /// Connects to `url`, waiting up to `timeout` for each request (the
    /// default is 30 s).
    pub fn with_timeout(url: impl Into<String>, timeout: std::time::Duration) -> Self {
        let url = url.into();
        Self {
            receipts: None,
            rpc: RpcClient::new_with_timeout_and_commitment(
                url.clone(),
                timeout,
                CommitmentConfig::confirmed(),
            ),
            url,
            fresh: None,
        }
    }

    /// This client, its account reads (`get_account`,
    /// `get_multiple_accounts`, `account_snapshot`) at `processed` and never
    /// older than `fresh`'s floor. Everything else (simulation, sends,
    /// receipts, balances by owner) keeps `confirmed`.
    ///
    /// `confirmed` trails the node's newest bank by one to three slots: a
    /// state quoted there is a state the market has already left.
    pub fn with_fresh_reads(mut self, fresh: FreshReads) -> Self {
        self.fresh = Some(fresh);
        self
    }

    /// Accounts at `processed`, no older than the floor, with the slot they
    /// were read at.
    async fn fresh_accounts(
        &self,
        fresh: &FreshReads,
        pubkeys: &[Pubkey],
    ) -> Result<(u64, Vec<Option<Account>>), ChainError> {
        let mut attempt = 0_u32;
        loop {
            let floor = fresh.floor();
            let config = RpcAccountInfoConfig {
                encoding: Some(UiAccountEncoding::Base64),
                commitment: Some(CommitmentConfig::processed()),
                min_context_slot: (floor > 0).then_some(floor),
                ..RpcAccountInfoConfig::default()
            };
            match self
                .rpc
                .get_multiple_ui_accounts_with_config(pubkeys, config)
                .await
            {
                Ok(response) => {
                    let slot = response.context.slot;
                    if slot < floor || response.value.len() != pubkeys.len() {
                        return Err(ChainError::Rpc(format!(
                            "a fresh read answered from slot {slot}, below its floor {floor}"
                        )));
                    }
                    let mut accounts = Vec::with_capacity(pubkeys.len());
                    for ui in &response.value {
                        accounts.push(match ui {
                            None => None,
                            Some(ui) => Some(ui_to_account(ui).ok_or(ChainError::Decode {
                                what: "account",
                                detail: "a fresh read's data is not binary".into(),
                            })?),
                        });
                    }
                    fresh.observed(slot);
                    return Ok((slot, accounts));
                }
                Err(error)
                    if is_below_min_context_slot(&error) && attempt < FRESH_READ_RETRIES_MAX =>
                {
                    attempt += 1;
                    tokio::time::sleep(FRESH_READ_RETRY_WAIT).await;
                }
                Err(error) => return Err(self.rpc_err(error)),
            }
        }
    }

    /// Read transaction receipts from a history-capable endpoint. All account
    /// reads, simulation, and submission keep their original endpoint.
    pub fn with_receipt_endpoint(mut self, url: Option<&str>) -> Self {
        self.receipts =
            url.map(|url| Box::new(Self::with_timeout(url, std::time::Duration::from_secs(10))));
        self
    }

    /// The endpoint URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The underlying RPC client, for calls outside [`ChainClient`].
    pub fn rpc(&self) -> &RpcClient {
        &self.rpc
    }

    async fn transaction_at(
        &self,
        signature: &Signature,
        commitment: CommitmentConfig,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        let config = RpcTransactionConfig {
            encoding: Some(UiTransactionEncoding::Base64),
            commitment: Some(commitment),
            max_supported_transaction_version: Some(0),
        };
        match self
            .rpc
            .get_transaction_with_config(signature, config)
            .await
        {
            Ok(encoded) => summarize(*signature, encoded).map(Some),
            Err(err) => {
                // "not found" surfaces as an RPC error with a null result;
                // treat it as absence rather than failure.
                let text = err.to_string();
                if text.contains("not found") || text.contains("null") {
                    Ok(None)
                } else {
                    Err(self.rpc_err(err))
                }
            }
        }
    }

    /// Converts an RPC error, removing the endpoint URL (which often carries
    /// an API key) from its text.
    pub(super) fn rpc_err(&self, err: ClientError) -> ChainError {
        ChainError::Rpc(err.to_string().replace(&self.url, "<rpc>"))
    }
}

impl std::fmt::Debug for RpcChainClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The URL may carry an API key.
        f.debug_struct("RpcChainClient").finish_non_exhaustive()
    }
}

/// Whether the node refused a read because its bank is older than the
/// read's `minContextSlot` (JSON-RPC error -32016).
fn is_below_min_context_slot(error: &ClientError) -> bool {
    error
        .to_string()
        .contains("Minimum context slot has not been reached")
}

fn parse_pubkey(what: &'static str, value: &str) -> Result<Pubkey, ChainError> {
    value.parse().map_err(|e| ChainError::Decode {
        what,
        detail: format!("{value:?}: {e}"),
    })
}

/// Decodes an RPC account. `None` for JSON-parsed data, which carries no bytes.
pub(super) fn ui_to_account(ui: &UiAccount) -> Option<Account> {
    let data = match &ui.data {
        UiAccountData::Json(_) => return None,
        binary => binary.decode()?,
    };
    Some(Account {
        lamports: ui.lamports,
        data,
        owner: ui.owner.parse().ok()?,
        executable: ui.executable,
        rent_epoch: ui.rent_epoch,
    })
}

/// Turns the RPC's encoded transaction into our summary.
pub(crate) fn summarize(
    signature: Signature,
    encoded: EncodedConfirmedTransactionWithStatusMeta,
) -> Result<TransactionSummary, ChainError> {
    let decoded = encoded
        .transaction
        .transaction
        .decode()
        .ok_or(ChainError::Decode {
            what: "transaction",
            detail: "could not decode encoded transaction".into(),
        })?;
    let meta = encoded.transaction.meta.ok_or(ChainError::Decode {
        what: "transaction",
        detail: "missing meta".into(),
    })?;

    let mut account_keys: Vec<Pubkey> = decoded.message.static_account_keys().to_vec();
    if let OptionSerializer::Some(loaded) = &meta.loaded_addresses {
        for key in loaded.writable.iter().chain(loaded.readonly.iter()) {
            account_keys.push(parse_pubkey("loaded address", key)?);
        }
    }

    let pre_token: Vec<UiTransactionTokenBalance> =
        Option::from(meta.pre_token_balances).unwrap_or_default();
    let post_token: Vec<UiTransactionTokenBalance> =
        Option::from(meta.post_token_balances).unwrap_or_default();
    let token_balance_changes = merge_token_balances(&account_keys, &pre_token, &post_token)?;
    let mut inner_instructions = Vec::new();
    for group in Option::from(meta.inner_instructions).unwrap_or_else(Vec::new) {
        for instruction in group.instructions {
            let UiInstruction::Compiled(ix) = instruction else {
                return Err(ChainError::Decode {
                    what: "inner instruction",
                    detail: "not in compiled form".into(),
                });
            };
            let program =
                *account_keys
                    .get(usize::from(ix.program_id_index))
                    .ok_or(ChainError::Decode {
                        what: "inner instruction",
                        detail: format!("program index {} out of range", ix.program_id_index),
                    })?;
            let data = bs58::decode(&ix.data)
                .into_vec()
                .map_err(|e| ChainError::Decode {
                    what: "inner instruction",
                    detail: e.to_string(),
                })?;
            inner_instructions.push(InnerInstruction {
                outer: group.index,
                program,
                data,
            });
        }
    }

    Ok(TransactionSummary {
        signature,
        slot: encoded.slot,
        block_time: encoded
            .block_time
            .and_then(|t| DateTime::<Utc>::from_timestamp(t, 0)),
        fee_lamports: meta.fee,
        error: meta.err.map(Into::into),
        logs: Option::from(meta.log_messages).unwrap_or_default(),
        account_keys,
        pre_balances: meta.pre_balances,
        post_balances: meta.post_balances,
        token_balance_changes,
        inner_instructions,
    })
}

fn merge_token_balances(
    account_keys: &[Pubkey],
    pre: &[UiTransactionTokenBalance],
    post: &[UiTransactionTokenBalance],
) -> Result<Vec<TokenBalanceChange>, ChainError> {
    struct Side {
        amount: u64,
        mint: Pubkey,
        owner: Option<Pubkey>,
    }
    fn side(b: &UiTransactionTokenBalance) -> Result<(u8, Side), ChainError> {
        let amount = b
            .ui_token_amount
            .amount
            .parse::<u64>()
            .map_err(|e| ChainError::Decode {
                what: "token balance",
                detail: format!("amount {:?}: {e}", b.ui_token_amount.amount),
            })?;
        let owner = match &b.owner {
            OptionSerializer::Some(o) => Some(parse_pubkey("token owner", o)?),
            _ => None,
        };
        Ok((
            b.account_index,
            Side {
                amount,
                mint: parse_pubkey("token mint", &b.mint)?,
                owner,
            },
        ))
    }

    let mut indices: Vec<u8> = pre
        .iter()
        .chain(post.iter())
        .map(|b| b.account_index)
        .collect();
    indices.sort_unstable();
    indices.dedup();

    let mut changes = Vec::with_capacity(indices.len());
    for index in indices {
        let pre_side = pre
            .iter()
            .find(|b| b.account_index == index)
            .map(side)
            .transpose()?;
        let post_side = post
            .iter()
            .find(|b| b.account_index == index)
            .map(side)
            .transpose()?;
        if let (Some((_, before)), Some((_, after))) = (&pre_side, &post_side)
            && (before.mint != after.mint || before.owner != after.owner)
        {
            return Err(ChainError::Decode {
                what: "token balance",
                detail: "mint or owner changed within receipt".into(),
            });
        }
        let (mint, owner) = match (&pre_side, &post_side) {
            (_, Some((_, s))) | (Some((_, s)), None) => (s.mint, s.owner),
            (None, None) => unreachable!("index came from one of the lists"),
        };
        let account = *account_keys
            .get(usize::from(index))
            .ok_or(ChainError::Decode {
                what: "token balance",
                detail: format!("account index {index} out of range"),
            })?;
        changes.push(TokenBalanceChange {
            account,
            mint,
            owner,
            pre_amount: pre_side.map_or(0, |(_, s)| s.amount),
            post_amount: post_side.map_or(0, |(_, s)| s.amount),
        });
    }
    Ok(changes)
}

#[async_trait]
impl ChainClient for RpcChainClient {
    async fn finalized_blockhash_valid(&self, blockhash: &Hash) -> Result<bool, ChainError> {
        self.rpc
            .is_blockhash_valid(blockhash, CommitmentConfig::finalized())
            .await
            .map_err(|error| self.rpc_err(error))
    }

    async fn get_account(&self, pubkey: &Pubkey) -> Result<Option<Account>, ChainError> {
        if let Some(fresh) = &self.fresh {
            let (_, mut accounts) = self
                .fresh_accounts(fresh, std::slice::from_ref(pubkey))
                .await?;
            assert_eq!(accounts.len(), 1, "one answer for one key");
            return Ok(accounts.pop().flatten());
        }
        Ok(self
            .rpc
            .get_account_with_commitment(pubkey, CommitmentConfig::confirmed())
            .await
            .map_err(|e| self.rpc_err(e))?
            .value)
    }

    async fn get_multiple_accounts(
        &self,
        pubkeys: &[Pubkey],
    ) -> Result<Vec<Option<Account>>, ChainError> {
        if pubkeys.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(fresh) = &self.fresh {
            return Ok(self.fresh_accounts(fresh, pubkeys).await?.1);
        }
        self.rpc
            .get_multiple_accounts(pubkeys)
            .await
            .map_err(|e| self.rpc_err(e))
    }

    async fn account_snapshot(&self, keys: &[Pubkey]) -> Result<AccountSnapshot, ChainError> {
        if keys.is_empty() || keys.len() > SNAPSHOT_ACCOUNTS_MAX {
            return Err(ChainError::Rpc("account snapshot bounds".into()));
        }
        if let Some(fresh) = &self.fresh {
            let (slot, accounts) = self.fresh_accounts(fresh, keys).await?;
            return Ok(AccountSnapshot { slot, accounts });
        }
        let response = self
            .rpc
            .get_multiple_accounts_with_commitment(keys, CommitmentConfig::confirmed())
            .await
            .map_err(|error| self.rpc_err(error))?;
        if response.context.slot == 0 || response.value.len() != keys.len() {
            return Err(ChainError::Rpc("account snapshot shape".into()));
        }
        assert_eq!(response.value.len(), keys.len());
        Ok(AccountSnapshot {
            slot: response.context.slot,
            accounts: response.value,
        })
    }

    async fn get_program_accounts(
        &self,
        program: &Pubkey,
        filters: Vec<RpcFilterType>,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        let config = RpcProgramAccountsConfig {
            filters: Some(filters),
            account_config: RpcAccountInfoConfig {
                encoding: Some(UiAccountEncoding::Base64),
                commitment: Some(CommitmentConfig::confirmed()),
                ..RpcAccountInfoConfig::default()
            },
            ..RpcProgramAccountsConfig::default()
        };
        let accounts = self
            .rpc
            .get_program_ui_accounts_with_config(program, config)
            .await
            .map_err(|e| self.rpc_err(e))?;
        accounts
            .into_iter()
            .map(|(key, ui)| {
                ui_to_account(&ui)
                    .map(|account| (key, account))
                    .ok_or(ChainError::Decode {
                        what: "program account",
                        detail: format!("{key}: data is not binary"),
                    })
            })
            .collect()
    }

    async fn get_token_accounts_by_owner(
        &self,
        owner: &Pubkey,
        mint: &Pubkey,
    ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
        let response: solana_rpc_client_api::response::Response<
            Vec<solana_rpc_client_api::response::RpcKeyedAccount>,
        > = self
            .rpc
            .send(
                solana_rpc_client_api::request::RpcRequest::GetTokenAccountsByOwner,
                serde_json::json!([
                    owner.to_string(),
                    { "mint": mint.to_string() },
                    { "encoding": "base64", "commitment": "confirmed" },
                ]),
            )
            .await
            .map_err(|e| self.rpc_err(e))?;
        response
            .value
            .into_iter()
            .map(|keyed| {
                let key: Pubkey = keyed.pubkey.parse().map_err(|_| ChainError::Decode {
                    what: "token account",
                    detail: format!("{} is not a pubkey", keyed.pubkey),
                })?;
                ui_to_account(&keyed.account)
                    .map(|account| (key, account))
                    .ok_or(ChainError::Decode {
                        what: "token account",
                        detail: format!("{key}: data is not binary"),
                    })
            })
            .collect()
    }

    async fn get_balance(&self, pubkey: &Pubkey) -> Result<u64, ChainError> {
        self.rpc
            .get_balance(pubkey)
            .await
            .map_err(|e| self.rpc_err(e))
    }

    async fn get_slot(&self) -> Result<u64, ChainError> {
        self.rpc.get_slot().await.map_err(|e| self.rpc_err(e))
    }

    async fn get_latest_blockhash(&self) -> Result<Hash, ChainError> {
        self.rpc
            .get_latest_blockhash()
            .await
            .map_err(|e| self.rpc_err(e))
    }

    async fn latest_blockhash_context(&self) -> Result<(Hash, Option<u64>), ChainError> {
        self.rpc
            .get_latest_blockhash_with_commitment(CommitmentConfig::confirmed())
            .await
            .map(|(hash, height)| (hash, Some(height)))
            .map_err(|error| self.rpc_err(error))
    }

    async fn simulate(
        &self,
        transaction: &VersionedTransaction,
        watch: &[Pubkey],
    ) -> Result<SimulationOutcome, ChainError> {
        let config = RpcSimulateTransactionConfig {
            sig_verify: false,
            replace_recent_blockhash: true,
            commitment: Some(CommitmentConfig::confirmed()),
            encoding: Some(UiTransactionEncoding::Base64),
            accounts: (!watch.is_empty()).then(|| RpcSimulateTransactionAccountsConfig {
                encoding: Some(UiAccountEncoding::Base64),
                addresses: watch.iter().map(ToString::to_string).collect(),
            }),
            ..RpcSimulateTransactionConfig::default()
        };
        let response = self
            .rpc
            .simulate_transaction_with_config(transaction, config)
            .await
            .map_err(|e| self.rpc_err(e))?;
        let context_slot = response.context.slot;
        let result = response.value;
        let accounts = match result.accounts {
            Some(list) => {
                if list.len() != watch.len() {
                    return Err(ChainError::Rpc("simulation account count mismatch".into()));
                }
                watch
                    .iter()
                    .zip(list)
                    .map(|(key, ui)| {
                        let account = ui
                            .map(|ui| {
                                ui_to_account(&ui).ok_or_else(|| {
                                    ChainError::Rpc("simulation account decoding failed".into())
                                })
                            })
                            .transpose()?;
                        Ok((*key, account))
                    })
                    .collect::<Result<Vec<_>, ChainError>>()?
            }
            None => Vec::new(),
        };
        Ok(SimulationOutcome {
            context_slot: Some(context_slot),
            units_consumed: result.units_consumed,
            logs: result.logs.unwrap_or_default(),
            error: result.err.map(Into::into),
            accounts,
        })
    }

    async fn send_and_confirm(
        &self,
        transaction: &VersionedTransaction,
    ) -> Result<Signature, ChainError> {
        match self.rpc.send_and_confirm_transaction(transaction).await {
            Ok(signature) => Ok(signature),
            Err(error) => {
                // Repeated cancellation can have the same message and signature.
                // A send error alone does not establish that it failed to land.
                let Some(signature) = transaction.signatures.first() else {
                    return Err(self.rpc_err(error));
                };
                match self
                    .rpc
                    .confirm_transaction_with_commitment(signature, CommitmentConfig::confirmed())
                    .await
                {
                    Ok(response) if response.value => Ok(*signature),
                    // Keep the original send failure if success is not established.
                    Ok(_) | Err(_) => Err(self.rpc_err(error)),
                }
            }
        }
    }

    /// One `sendTransaction`, base64-encoded, with the node's pre-flight
    /// simulation skipped: [`chain::fire_and_forget`](crate::solana::chain::fire_and_forget) simulates
    /// before signing when asked to.
    async fn send(&self, transaction: &VersionedTransaction) -> Result<Signature, ChainError> {
        let config = RpcSendTransactionConfig {
            skip_preflight: true,
            encoding: Some(UiTransactionEncoding::Base64),
            ..RpcSendTransactionConfig::default()
        };
        self.rpc
            .send_transaction_with_config(transaction, config)
            .await
            .map_err(|e| self.rpc_err(e))
    }

    async fn transaction_fee(&self, transaction: &VersionedTransaction) -> Result<u64, ChainError> {
        use base64::Engine;
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(transaction.message.serialize());
        let response: solana_rpc_client_api::response::Response<Option<u64>> = self
            .rpc
            .send(
                solana_rpc_client_api::request::RpcRequest::GetFeeForMessage,
                serde_json::json!([encoded, CommitmentConfig::confirmed()]),
            )
            .await
            .map_err(|error| self.rpc_err(error))?;
        response
            .value
            .ok_or_else(|| ChainError::Rpc("fee quote unavailable or blockhash expired".into()))
    }

    async fn finalized_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        self.receipts
            .as_deref()
            .unwrap_or(self)
            .transaction_at(signature, CommitmentConfig::finalized())
            .await
    }

    async fn get_transaction(
        &self,
        signature: &Signature,
    ) -> Result<Option<TransactionSummary>, ChainError> {
        self.transaction_at(signature, CommitmentConfig::confirmed())
            .await
    }

    async fn signatures_for_address(
        &self,
        address: &Pubkey,
        after_slot: u64,
    ) -> Result<Vec<(Signature, u64)>, ChainError> {
        // Newest first, a page at a time, until a page reaches back to
        // `after_slot`: at most SIGNATURE_PAGES_MAX pages.
        let mut found = Vec::new();
        let mut before = None;
        for _ in 0..SIGNATURE_PAGES_MAX {
            let config = GetConfirmedSignaturesForAddress2Config {
                before,
                until: None,
                limit: Some(SIGNATURES_PER_PAGE),
                commitment: Some(CommitmentConfig::confirmed()),
            };
            let page = self
                .rpc
                .get_signatures_for_address_with_config(address, config)
                .await
                .map_err(|e| self.rpc_err(e))?;
            assert!(
                page.len() <= SIGNATURES_PER_PAGE,
                "a node answers at most the page it was asked"
            );
            let full = page.len() == SIGNATURES_PER_PAGE;
            let mut reached = false;
            for entry in &page {
                if entry.slot <= after_slot {
                    reached = true;
                    break;
                }
                let signature =
                    entry
                        .signature
                        .parse::<Signature>()
                        .map_err(|e| ChainError::Decode {
                            what: "signature",
                            detail: e.to_string(),
                        })?;
                found.push((signature, entry.slot));
            }
            match page.last() {
                // Every entry of a full page that didn't reach back parsed
                // above, its last too.
                Some(last) if full && !reached => before = last.signature.parse().ok(),
                _ => {
                    found.reverse();
                    return Ok(found);
                }
            }
        }
        Err(ChainError::Rpc(format!(
            "{address} has more than {} signatures since slot {after_slot}",
            SIGNATURE_PAGES_MAX * SIGNATURES_PER_PAGE
        )))
    }
}

#[cfg(test)]
mod tests {
    use solana_account_decoder_client_types::token::UiTokenAmount;

    use super::*;

    fn balance(
        index: u8,
        mint: &Pubkey,
        owner: Option<&Pubkey>,
        amount: u64,
    ) -> UiTransactionTokenBalance {
        UiTransactionTokenBalance {
            account_index: index,
            mint: mint.to_string(),
            ui_token_amount: UiTokenAmount {
                ui_amount: None,
                decimals: 9,
                amount: amount.to_string(),
                ui_amount_string: amount.to_string(),
            },
            owner: owner.map(ToString::to_string).into(),
            program_id: OptionSerializer::None,
        }
    }

    #[test]
    fn merge_token_balances_handles_created_and_closed_accounts() {
        let keys: Vec<Pubkey> = (0..4).map(|_| Pubkey::new_unique()).collect();
        let mint = Pubkey::new_unique();
        let owner = Pubkey::new_unique();
        let pre = vec![
            balance(1, &mint, Some(&owner), 100),
            balance(2, &mint, Some(&owner), 50),
        ];
        let post = vec![
            balance(1, &mint, Some(&owner), 70),
            balance(3, &mint, Some(&owner), 5),
        ];
        let changes = merge_token_balances(&keys, &pre, &post).unwrap();
        assert_eq!(changes.len(), 3);
        assert_eq!(
            changes[0],
            TokenBalanceChange {
                account: keys[1],
                mint,
                owner: Some(owner),
                pre_amount: 100,
                post_amount: 70
            }
        );
        assert_eq!(
            changes[1],
            TokenBalanceChange {
                account: keys[2],
                mint,
                owner: Some(owner),
                pre_amount: 50,
                post_amount: 0
            }
        );
        assert_eq!(
            changes[2],
            TokenBalanceChange {
                account: keys[3],
                mint,
                owner: Some(owner),
                pre_amount: 0,
                post_amount: 5
            }
        );

        let summary = TransactionSummary {
            inner_instructions: Vec::new(),
            signature: Signature::default(),
            slot: 1,
            block_time: None,
            fee_lamports: 5000,
            error: None,
            logs: vec![],
            account_keys: keys.clone(),
            pre_balances: vec![1_000_000, 0, 0, 0],
            post_balances: vec![900_000, 0, 0, 0],
            token_balance_changes: changes,
        };
        assert_eq!(summary.token_change(&owner, &mint), -75);
        assert_eq!(summary.token_change(&Pubkey::new_unique(), &mint), 0);
        assert_eq!(summary.lamport_change(&keys[0]), Some(-100_000));
        assert_eq!(summary.lamport_change_before_fee(&keys[0]), Some(-95_000));
        assert_eq!(summary.lamport_change(&Pubkey::new_unique()), None);
    }

    #[test]
    fn merge_token_balances_rejects_bad_index() {
        let keys = vec![Pubkey::new_unique()];
        let mint = Pubkey::new_unique();
        let err = merge_token_balances(&keys, &[balance(7, &mint, None, 1)], &[]).unwrap_err();
        assert!(matches!(err, ChainError::Decode { .. }));
    }

    #[test]
    fn simulation_outcome_lamports_of_watched_accounts() {
        let a = Pubkey::new_unique();
        let b = Pubkey::new_unique();
        let outcome = SimulationOutcome {
            accounts: vec![
                (
                    a,
                    Some(Account {
                        lamports: 42,
                        ..Account::default()
                    }),
                ),
                (b, None),
            ],
            ..SimulationOutcome::default()
        };
        assert_eq!(outcome.lamports_of(&a), Some(42));
        assert_eq!(outcome.lamports_of(&b), Some(0));
        assert_eq!(outcome.lamports_of(&Pubkey::new_unique()), None);
    }

    #[test]
    fn ui_accounts_decode_binary_data_only() {
        let owner = Pubkey::new_unique();
        let ui = UiAccount {
            lamports: 7,
            data: UiAccountData::Binary("AQID".into(), UiAccountEncoding::Base64),
            owner: owner.to_string(),
            executable: false,
            rent_epoch: 0,
            space: Some(3),
        };
        let account = ui_to_account(&ui).unwrap();
        assert_eq!(account.data, vec![1, 2, 3]);
        assert_eq!(account.owner, owner);
        assert_eq!(account.lamports, 7);
    }
}

#[cfg(test)]
mod funding_rpc_tests {
    use std::sync::{Arc, Mutex};

    use base64::Engine as _;
    use solana_rpc_client::{
        rpc_client::RpcClientConfig,
        rpc_sender::{RpcSender, RpcTransportStats},
    };
    use solana_rpc_client_api::request::RpcRequest;

    use super::*;
    use crate::solana::{
        chain::funding,
        token::{MINT_LEN, TOKEN_PROGRAM_ID},
    };

    const URL: &str = "http://read-only.test/private-api-token";

    #[derive(Clone, Copy)]
    enum Response {
        Valid,
        WrongCount,
        Unavailable,
    }

    struct ReadOnlyRpc {
        calls: Arc<Mutex<Vec<RpcRequest>>>,
        response: Response,
    }

    #[async_trait]
    impl RpcSender for ReadOnlyRpc {
        async fn send(
            &self,
            method: RpcRequest,
            params: serde_json::Value,
        ) -> solana_rpc_client_api::client_error::Result<serde_json::Value> {
            let mut calls = self.calls.lock().unwrap();
            assert!(calls.len() < 3, "a preflight makes at most three requests");
            calls.push(method);
            drop(calls);
            match method {
                RpcRequest::GetMinimumBalanceForRentExemption => {
                    Ok(serde_json::json!(if params[0] == 0 { 100 } else { 200 }))
                }
                RpcRequest::GetMultipleAccounts => {
                    assert_eq!(params[0].as_array().unwrap().len(), 3);
                    assert_eq!(
                        params[1]["dataSlice"],
                        serde_json::json!({"offset":0,"length":166})
                    );
                    assert_eq!(params[1]["commitment"], "confirmed");
                    match self.response {
                        Response::Valid => Ok(snapshot()),
                        Response::WrongCount => {
                            Ok(serde_json::json!({"context":{"slot":123},"value":[null]}))
                        }
                        Response::Unavailable => {
                            Err(std::io::Error::other(format!("request failed at {URL}")).into())
                        }
                    }
                }
                other => panic!("unexpected operation in a read-only preflight: {other}"),
            }
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        fn url(&self) -> String {
            URL.into()
        }
    }

    fn snapshot() -> serde_json::Value {
        let mut data = vec![0_u8; MINT_LEN];
        data[44] = 9;
        data[45] = 1;
        let mint = serde_json::json!({"lamports":200,"data":[base64::engine::general_purpose::STANDARD.encode(data),"base64"],"owner":TOKEN_PROGRAM_ID.to_string(),"executable":false,"rentEpoch":0,"space":MINT_LEN});
        serde_json::json!({"context":{"slot":123},"value":[null,mint,null]})
    }

    fn client(response: Response) -> (RpcChainClient, Arc<Mutex<Vec<RpcRequest>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let sender = ReadOnlyRpc {
            calls: calls.clone(),
            response,
        };
        let client = RpcChainClient {
            receipts: None,
            rpc: RpcClient::new_sender(sender, RpcClientConfig::default()),
            url: URL.into(),
            fresh: None,
        };
        (client, calls)
    }

    fn request() -> funding::Request {
        funding::Request {
            owner: Pubkey::new_unique(),
            native_reserve_lamports: 3,
            tokens: vec![funding::TokenRequirement {
                mint: Pubkey::new_unique(),
                atoms: 7,
            }],
        }
    }

    #[tokio::test]
    async fn funding_uses_only_bounded_reads_and_records_the_snapshot_slot() {
        let (client, calls) = client(Response::Valid);
        let report = funding::inspect(&client, &request()).await.unwrap();
        assert_eq!(report.slot, 123);
        assert_eq!(report.native.required_lamports, 303);
        assert_eq!(report.tokens[0].shortfall_atoms, 7);
        assert_eq!(calls.lock().unwrap().len(), 3);
        let invalid = funding::Request {
            native_reserve_lamports: 0,
            ..request()
        };
        assert!(funding::inspect(&client, &invalid).await.is_err());
        assert_eq!(
            calls.lock().unwrap().len(),
            3,
            "invalid inputs perform no RPC"
        );
    }

    #[tokio::test]
    async fn missing_evidence_is_an_error_and_rpc_credentials_are_not_exposed() {
        for response in [Response::WrongCount, Response::Unavailable] {
            let (client, _) = client(response);
            let error = funding::inspect(&client, &request()).await.unwrap_err();
            assert!(!error.to_string().contains("private-api-token"));
            assert!(matches!(error, funding::Error::Chain(_)));
        }
    }
}

#[cfg(test)]
mod risk_rpc_tests {
    use base64::Engine;
    use solana_rpc_client::{
        rpc_client::RpcClientConfig,
        rpc_sender::{RpcSender, RpcTransportStats},
    };
    use solana_rpc_client_api::request::RpcRequest;

    use super::*;

    struct Evidence {
        fee: Option<u64>,
    }
    #[async_trait]
    impl RpcSender for Evidence {
        async fn send(
            &self,
            method: RpcRequest,
            params: serde_json::Value,
        ) -> solana_rpc_client_api::client_error::Result<serde_json::Value> {
            match method {
                RpcRequest::GetFeeForMessage => {
                    assert_eq!(params[1]["commitment"], "confirmed");
                    let message = base64::engine::general_purpose::STANDARD
                        .decode(params[0].as_str().unwrap())
                        .unwrap();
                    assert!(!message.is_empty());
                    Ok(serde_json::json!({"context":{"slot":1},"value":self.fee}))
                }
                RpcRequest::GetTransaction => {
                    assert_eq!(params[1]["commitment"], "finalized");
                    assert_eq!(params[1]["maxSupportedTransactionVersion"], 0);
                    Err(std::io::Error::other("transaction not found").into())
                }
                other => panic!("risk evidence must not submit: {other}"),
            }
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        fn url(&self) -> String {
            "http://synthetic.invalid".into()
        }
    }
    struct History(std::sync::Arc<std::sync::atomic::AtomicU32>);
    #[async_trait]
    impl RpcSender for History {
        async fn send(
            &self,
            method: RpcRequest,
            params: serde_json::Value,
        ) -> solana_rpc_client_api::client_error::Result<serde_json::Value> {
            assert_eq!(method, RpcRequest::GetTransaction);
            assert_eq!(params[1]["commitment"], "finalized");
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(serde_json::Value::Null)
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        fn url(&self) -> String {
            "http://history.synthetic.invalid".into()
        }
    }
    #[tokio::test]
    async fn history_routing_does_not_move_fee_admission() {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let client = RpcChainClient {
            receipts: Some(Box::new(RpcChainClient {
                receipts: None,
                rpc: RpcClient::new_sender(History(calls.clone()), RpcClientConfig::default()),
                url: "http://history.synthetic.invalid".into(),
                fresh: None,
            })),
            rpc: RpcClient::new_sender(Evidence { fee: Some(42) }, RpcClientConfig::default()),
            url: "http://submission.synthetic.invalid".into(),
            fresh: None,
        };
        assert!(
            client
                .finalized_transaction(&Signature::default())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            client
                .transaction_fee(&VersionedTransaction::default())
                .await
                .unwrap(),
            42
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(client.url(), "http://submission.synthetic.invalid");
    }
    #[tokio::test]
    async fn fee_quotes_are_exact_and_absence_is_not_zero_cost() {
        for fee in [Some(1234), None] {
            let client = RpcChainClient {
                receipts: None,
                rpc: RpcClient::new_sender(Evidence { fee }, RpcClientConfig::default()),
                url: "http://synthetic.invalid".into(),
                fresh: None,
            };
            let transaction = VersionedTransaction::default();
            let quote = client.transaction_fee(&transaction).await;
            match fee {
                Some(fee) => assert_eq!(quote.unwrap(), fee),
                None => assert!(quote.is_err()),
            }
            assert!(
                client
                    .finalized_transaction(&Signature::default())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[cfg(test)]
mod send_recovery_tests {
    use solana_rpc_client::{
        rpc_client::RpcClientConfig,
        rpc_sender::{RpcSender, RpcTransportStats},
    };
    use solana_rpc_client_api::request::RpcRequest;

    use super::*;

    struct AlreadySent {
        receipt: serde_json::Value,
    }
    #[async_trait]
    impl RpcSender for AlreadySent {
        async fn send(
            &self,
            request: RpcRequest,
            _: serde_json::Value,
        ) -> Result<serde_json::Value, ClientError> {
            match request {
                RpcRequest::GetVersion => {
                    Ok(serde_json::json!({"solana-core":"4.3.0","feature-set":1}))
                }
                RpcRequest::SendTransaction => {
                    Err(std::io::Error::other("already processed").into())
                }
                RpcRequest::GetSignatureStatuses => {
                    Ok(serde_json::json!({"context":{"slot":9},"value":[self.receipt]}))
                }
                other => panic!("unexpected send recovery request: {other}"),
            }
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        fn url(&self) -> String {
            "http://synthetic.invalid".into()
        }
    }
    #[tokio::test]
    async fn a_send_error_requires_confirmed_success_for_the_exact_signature() {
        for (receipt, succeeds) in [
            (
                serde_json::json!({"slot":7,"confirmations":1,"status":{"Ok":null},"err":null,"confirmationStatus":"confirmed"}),
                true,
            ),
            (
                serde_json::json!({"slot":7,"confirmations":0,"status":{"Ok":null},"err":null,"confirmationStatus":"processed"}),
                false,
            ),
            (
                serde_json::json!({"slot":7,"confirmations":1,"status":{"Err":"AccountNotFound"},"err":"AccountNotFound","confirmationStatus":"confirmed"}),
                false,
            ),
            (serde_json::Value::Null, false),
        ] {
            let chain = RpcChainClient {
                receipts: None,
                rpc: RpcClient::new_sender(AlreadySent { receipt }, RpcClientConfig::default()),
                url: "http://synthetic.invalid".into(),
                fresh: None,
            };
            let signature = Signature::from([9; 64]);
            let transaction = VersionedTransaction {
                signatures: vec![signature],
                ..VersionedTransaction::default()
            };
            let result = chain.send_and_confirm(&transaction).await;
            assert_eq!(result.is_ok(), succeeds, "{result:?}");
            if succeeds {
                assert_eq!(result.unwrap(), signature);
            }
        }
    }
}

#[cfg(test)]
mod simulation_rpc_tests {
    use solana_rpc_client::{
        rpc_client::RpcClientConfig,
        rpc_sender::{RpcSender, RpcTransportStats},
    };
    use solana_rpc_client_api::request::RpcRequest;
    use solana_transaction::{Message, Transaction};

    use super::*;

    struct SimulationRpc(serde_json::Value);

    #[async_trait]
    impl RpcSender for SimulationRpc {
        async fn send(
            &self,
            method: RpcRequest,
            params: serde_json::Value,
        ) -> solana_rpc_client_api::client_error::Result<serde_json::Value> {
            assert_eq!(method, RpcRequest::SimulateTransaction);
            assert_eq!(params[1]["commitment"], "confirmed");
            assert_eq!(params[1]["sigVerify"], false);
            assert_eq!(
                params[1]["accounts"]["addresses"].as_array().unwrap().len(),
                1
            );
            Ok(self.0.clone())
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        fn url(&self) -> String {
            "http://simulation.test".into()
        }
    }

    async fn simulate(accounts: serde_json::Value) -> Result<SimulationOutcome, ChainError> {
        let response = serde_json::json!({
            "context": {"slot": 123},
            "value": {"err": null, "logs": [], "unitsConsumed": 500, "accounts": accounts}
        });
        let client = RpcChainClient {
            receipts: None,
            rpc: RpcClient::new_sender(SimulationRpc(response), RpcClientConfig::default()),
            url: "http://simulation.test".into(),
            fresh: None,
        };
        let payer = Pubkey::new_unique();
        let transaction =
            VersionedTransaction::from(Transaction::new_unsigned(Message::new(&[], Some(&payer))));
        client.simulate(&transaction, &[payer]).await
    }

    #[tokio::test]
    async fn simulation_preserves_bank_context_and_absent_accounts() {
        let outcome = simulate(serde_json::json!([null])).await.unwrap();
        assert_eq!(outcome.context_slot, Some(123));
        assert_eq!(outcome.units_consumed, Some(500));
        assert_eq!(outcome.accounts.len(), 1);
        assert!(outcome.accounts[0].1.is_none());
        assert_eq!(SimulationOutcome::default().context_slot, None);
    }

    #[tokio::test]
    async fn simulation_rejects_truncated_extra_or_undecodable_accounts() {
        for accounts in [
            serde_json::json!([]),
            serde_json::json!([null, null]),
            serde_json::json!([{
                "lamports": 1, "owner": Pubkey::default().to_string(),
                "data": ["not-base64!", "base64"], "executable": false, "rentEpoch": 0
            }]),
        ] {
            assert!(simulate(accounts).await.is_err());
        }
    }
}

#[cfg(test)]
mod fresh_read_tests {
    use std::sync::{Arc, Mutex};

    use solana_rpc_client::{
        rpc_client::RpcClientConfig,
        rpc_sender::{RpcSender, RpcTransportStats},
    };
    use solana_rpc_client_api::{client_error::ErrorKind, request::RpcRequest};

    use super::*;

    /// A node whose `processed` bank answers from `slots` in turn; a
    /// slot of 0 refuses the read as below its `minContextSlot`.
    struct Banks {
        slots: Mutex<Vec<u64>>,
        asked: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    #[async_trait]
    impl RpcSender for Banks {
        async fn send(
            &self,
            method: RpcRequest,
            params: serde_json::Value,
        ) -> solana_rpc_client_api::client_error::Result<serde_json::Value> {
            assert_eq!(method, RpcRequest::GetMultipleAccounts);
            self.asked.lock().unwrap().push(params[1].clone());
            let slot = self.slots.lock().unwrap().remove(0);
            if slot == 0 {
                return Err(ErrorKind::Custom(
                    "RPC response error -32016: Minimum context slot has not been reached".into(),
                )
                .into());
            }
            let accounts = params[0].as_array().unwrap().len();
            Ok(
                serde_json::json!({"context":{"slot":slot},"value":vec![serde_json::Value::Null; accounts]}),
            )
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        fn url(&self) -> String {
            "http://fresh.invalid".into()
        }
    }

    fn fresh_client(
        slots: Vec<u64>,
    ) -> (
        RpcChainClient,
        FreshReads,
        Arc<Mutex<Vec<serde_json::Value>>>,
    ) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let fresh = FreshReads::new();
        let client = RpcChainClient {
            receipts: None,
            rpc: RpcClient::new_sender(
                Banks {
                    slots: Mutex::new(slots),
                    asked: asked.clone(),
                },
                RpcClientConfig::default(),
            ),
            url: "http://fresh.invalid".into(),
            fresh: None,
        }
        .with_fresh_reads(fresh.clone());
        (client, fresh, asked)
    }

    #[tokio::test]
    async fn fresh_reads_are_processed_and_never_older_than_the_last() {
        let (client, fresh, asked) = fresh_client(vec![100, 102]);
        let key = Pubkey::new_unique();
        assert_eq!(client.account_snapshot(&[key]).await.unwrap().slot, 100);
        assert_eq!(fresh.floor(), 100);
        client.get_multiple_accounts(&[key, key]).await.unwrap();
        assert_eq!(fresh.floor(), 102);
        let asked = asked.lock().unwrap();
        assert_eq!(asked[0]["commitment"], "processed");
        assert!(
            asked[0]["minContextSlot"].is_null(),
            "no floor before the first read"
        );
        assert_eq!(
            asked[1]["minContextSlot"], 100,
            "the second read starts at the first"
        );
    }

    #[tokio::test]
    async fn a_read_below_the_floor_waits_a_bounded_number_of_times() {
        let (client, fresh, asked) = fresh_client(vec![100, 0, 0, 101]);
        let key = Pubkey::new_unique();
        client.get_account(&key).await.unwrap();
        client.get_account(&key).await.unwrap();
        assert_eq!(fresh.floor(), 101);
        assert_eq!(asked.lock().unwrap().len(), 4);

        let refused = vec![100]
            .into_iter()
            .chain(std::iter::repeat_n(0, 1 + FRESH_READ_RETRIES_MAX as usize));
        let (client, fresh, asked) = fresh_client(refused.collect());
        client.get_account(&key).await.unwrap();
        assert!(
            client.get_account(&key).await.is_err(),
            "past its retries a read fails"
        );
        assert_eq!(fresh.floor(), 100, "a failed read leaves the floor");
        assert_eq!(
            asked.lock().unwrap().len(),
            2 + FRESH_READ_RETRIES_MAX as usize
        );
    }

    #[tokio::test]
    async fn an_answer_older_than_the_floor_is_refused() {
        let (client, fresh, _) = fresh_client(vec![100, 99]);
        let key = Pubkey::new_unique();
        client.get_account(&key).await.unwrap();
        assert!(client.get_account(&key).await.is_err());
        assert_eq!(fresh.floor(), 100);
    }
}
