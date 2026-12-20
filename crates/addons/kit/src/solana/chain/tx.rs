//! Transaction plans: packing, simulation, execution.
//!
//! **Providers describe; the kit acts.** A protocol adapter hands back
//! [`InstructionGroup`]s: bundles that must land in the same transaction (a
//! refresh and the deposit that depends on it). [`pack`] fits groups into as
//! few transactions as the wire limit allows, never splitting a group. The
//! result is an [`ExecutionPlan`]: an ordered list of transactions, each with
//! a compute budget, all paid by one payer.
//!
//! Transactions are v1 (SIMD-0385, active on mainnet since slot 447,120,000):
//! up to 4,096 bytes, the compute budget in the message's config rather
//! than in ComputeBudget instructions. v1 has no address lookup tables and
//! holds at most 64 accounts, so a plan packed with tables
//! ([`pack_with_lookup_tables`]) falls back to v0, limited to 1,232 bytes,
//! only for a transaction v1 can't hold.
//!
//! Then **plan → preview → execute**:
//!
//! 1. [`preview`] simulates every step against current state, for a human or
//!    a strategy to inspect. Nothing is signed.
//! 2. [`execute`] re-simulates each step right before signing it. A step that
//!    would fail is never signed, and nothing after it is sent. Steps run in
//!    order because later ones usually depend on accounts earlier ones create.

use std::time::Duration;

use solana_compute_budget_interface::ComputeBudgetInstruction;
pub use solana_message::AddressLookupTableAccount;
use solana_message::{VersionedMessage, v0, v1};
use solana_pubkey::Pubkey;
use solana_transaction::{Hash, Instruction, Signature, versioned::VersionedTransaction};

use crate::solana::chain::{
    client::{ChainClient, SimulationOutcome, TransactionSummary},
    error::{ChainError, PlanError, SignerError},
    signer::{TransactionSigner, is_fully_signed},
};

/// Compute-unit limit requested for every transaction unless a plan says
/// otherwise. Operations with on-chain refreshes and CPIs run well above the
/// 200k default; over-requesting costs nothing without a priority fee.
pub const DEFAULT_COMPUTE_UNIT_LIMIT: u32 = 600_000;

/// Largest serialized v1 transaction a node accepts (SIMD-0385,
/// `solana_message::v1::MAX_TRANSACTION_SIZE`): the size every plan packs to.
pub const MAX_TRANSACTION_SIZE: usize = v1::MAX_TRANSACTION_SIZE;

/// The most instructions a v1 transaction holds (`v1::MAX_INSTRUCTIONS`).
pub const MAX_TRANSACTION_INSTRUCTIONS: usize = v1::MAX_INSTRUCTIONS as usize;

/// The most accounts a v1 transaction names (`v1::MAX_ADDRESSES`): it has no
/// lookup tables to name more.
pub const MAX_TRANSACTION_ACCOUNTS: usize = v1::MAX_ADDRESSES as usize;

/// Largest serialized legacy or v0 transaction: an IPv6 MTU minus the IP and
/// UDP headers (`1280 − 40 − 8`, `solana_packet::PACKET_DATA_SIZE`).
pub const MAX_LEGACY_TRANSACTION_SIZE: usize = 1232;

/// The account data a v1 transaction may load. v1 reads an unset limit as
/// zero, where legacy and v0 get the chain's ceiling: so it is set to that
/// ceiling, 64 MiB (agave's `MAX_LOADED_ACCOUNTS_DATA_SIZE_BYTES`).
pub const LOADED_ACCOUNTS_DATA_BYTES_MAX: u32 = 64 * 1024 * 1024;

/// How a plan's transaction goes on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionFormat {
    /// SIMD-0385: the compute budget in the message's config, no lookup
    /// tables, at most 64 accounts and [`MAX_TRANSACTION_SIZE`] bytes.
    V1,
    /// Lookup tables and ComputeBudget instructions, at most
    /// [`MAX_LEGACY_TRANSACTION_SIZE`] bytes: only for a transaction with
    /// tables whose accounts v1 can't hold.
    V0,
}

impl TransactionFormat {
    /// The largest serialized transaction of this format.
    pub const fn size_max(self) -> usize {
        match self {
            Self::V1 => MAX_TRANSACTION_SIZE,
            Self::V0 => MAX_LEGACY_TRANSACTION_SIZE,
        }
    }
}

/// Instructions that must execute atomically, in one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionGroup {
    /// Short description, e.g. `"wrap SOL"` or `"limit order"`.
    pub label: String,
    /// The instructions, in order.
    pub instructions: Vec<Instruction>,
}

impl InstructionGroup {
    /// Creates a group.
    pub fn new(label: impl Into<String>, instructions: Vec<Instruction>) -> Self {
        Self {
            label: label.into(),
            instructions,
        }
    }
}

/// Monotonic host evidence. It is never supplied by guest order fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmissionContext {
    /// A host economic bound, checked against the final signed transaction fee.
    pub fee_lamports_max: Option<u64>,
    /// The most priority fee the final transaction may pay. The plan's price
    /// is the bid; it is capped against the compute limit simulation sets,
    /// not the plan's placeholder limit, so a floor survives the tightening.
    pub priority_fee_lamports_max: Option<u64>,
    pub quote_started: std::time::Instant,
    pub timing: mtx_core::delivery::PipelineTiming,
    pub broadcast_until: std::time::Instant,
    /// The one route every attempt takes, past the delivery policy: a
    /// transaction that tips a bundle auction must never also travel as a
    /// plain transaction, which would land and fail, or pay the tip outside
    /// the auction. `None`: the policy chooses.
    pub only_route: Option<mtx_core::delivery::Transport>,
    /// A bundle tip paid as priority fee (Harmonic's auction: the tip is
    /// what goes to the validator, not a transfer). Once simulation sets the
    /// compute limit, the price is raised so the priority fee covers it, and
    /// the cap is `priority_fee_lamports_max`, which already includes it.
    /// `None`: an ordinary bid.
    pub priority_tip_lamports: Option<u64>,
    /// The tip a bundle pays, either way it's paid: logged per compute unit
    /// once simulation sets the limit, to compare bids across engines.
    pub bundle_tip_lamports: Option<u64>,
    /// Whether the node simulates the transaction before it is signed.
    pub simulation: Simulation,
    /// Which recent blockhash it is signed on, and so how long it may land
    /// (`mtx_core::blockhash`): a time-sensitive send expires within a few
    /// blocks rather than landing late.
    pub blockhash: mtx_core::blockhash::BlockhashLifetime,
    /// The last block height that can include the signed transaction, once
    /// its blockhash is chosen and the chooser knows it: senders stop
    /// retrying past it.
    pub last_valid_block_height: Option<u64>,
    /// The inclusion plan it was admitted on (`mtx_core::inclusion`), so
    /// its fate reaches the policy that planned it. `None`: no policy
    /// planned it.
    pub inclusion: Option<mtx_core::inclusion::Sent>,
    /// Whether the send may return once the transaction is dispatched,
    /// before its transport's first answer: the host records that answer,
    /// and every later one, on its own. `false`: the send returns with the
    /// first answer.
    pub returns_at_dispatch: bool,
}

/// Whether a send is simulated on the node's bank first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Simulation {
    /// Simulated, and refused with the program's reason if it fails; the
    /// compute limit is tightened to what the simulation used.
    #[default]
    Required,
    /// Not simulated: the transaction was built on a predicted state the
    /// bank doesn't hold yet (a swap seen before it ran), so a simulation
    /// would refuse exactly the trade it exists for. Its final minimum
    /// return makes the chain refuse it unless it clears its costs, and its
    /// compute limit stays the plan's.
    SkippedForPredictedState,
}

impl SubmissionContext {
    pub fn is_expired(self) -> bool {
        std::time::Instant::now() >= self.broadcast_until
    }
}

/// The most a transaction's compute-unit price may be (micro-lamports per
/// unit) for its priority fee over `units` to stay within `cap_lamports`:
/// `price` itself when it fits.
pub fn cap_compute_unit_price(
    price: u64,
    units: u32,
    cap_lamports: u64,
) -> Result<u64, &'static str> {
    if units == 0 || units > 1_400_000 {
        return Err("priority price requires a compute limit within 1..=1,400,000");
    }
    let ceiling = u128::from(cap_lamports) * 1_000_000 / u128::from(units);
    let capped = u128::from(price).min(ceiling);
    assert!((capped * u128::from(units)).div_ceil(1_000_000) <= u128::from(cap_lamports));
    u64::try_from(capped).map_err(|_| "priority price overflow")
}

/// The compute-unit price (micro-lamports per unit) whose priority fee over
/// `units` pays at least `lamports`, and at least `price`.
pub fn price_for_priority_fee(price: u64, units: u32, lamports: u64) -> Result<u64, &'static str> {
    if units == 0 || units > 1_400_000 {
        return Err("priority price requires a compute limit within 1..=1,400,000");
    }
    let needed = (u128::from(lamports) * 1_000_000).div_ceil(u128::from(units));
    let raised = u128::from(price).max(needed);
    assert!(raised * u128::from(units) / 1_000_000 >= u128::from(lamports));
    u64::try_from(raised).map_err(|_| "priority price overflow")
}

/// Keep a 20% compute margin plus 1,000 units for budget-instruction variation.
/// Never increase the caller's original cap or accept a simulation over it.
pub fn bounded_compute_limit(consumed: u64, original_limit: u32) -> Result<u32, &'static str> {
    if consumed == 0 || consumed > u64::from(original_limit) {
        return Err("invalid simulated compute consumption");
    }
    let margin = consumed
        .checked_mul(6)
        .and_then(|v| v.checked_add(4))
        .map(|v| v / 5)
        .and_then(|v| v.checked_add(1_000))
        .ok_or("compute margin overflow")?;
    let limit = u32::try_from(margin.min(u64::from(original_limit)))
        .map_err(|_| "compute limit overflow")?;
    assert!(u64::from(limit) >= consumed);
    assert!(limit <= original_limit);
    Ok(limit)
}

/// One transaction of a plan, before blockhash and signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionPlan {
    /// Labels of the groups packed into this transaction.
    pub labels: Vec<String>,
    pub submission_context: Option<SubmissionContext>,
    /// Instructions, excluding the compute-budget prefix.
    pub instructions: Vec<Instruction>,
    /// Compute-unit limit requested.
    pub compute_unit_limit: u32,
    /// The priority fee, micro-lamports per compute unit, if the
    /// transaction sets one.
    pub compute_unit_price: Option<u64>,
    /// Address lookup tables its accounts may come from: with any, it is a
    /// v0 transaction.
    pub lookup_tables: Vec<AddressLookupTableAccount>,
    /// How the strategy asked it to land, from its sheet's options
    /// (`mtx_core::inclusion::requested`): a live host admits it against the
    /// strategy's delivery in place of the delivery's policy. `None`: the
    /// strategy didn't ask.
    pub inclusion: Option<mtx_core::inclusion::Plan>,
}

impl TransactionPlan {
    /// A transaction holding one group.
    pub fn from_group(group: &InstructionGroup, compute_unit_limit: u32) -> Self {
        Self {
            inclusion: None,
            labels: vec![group.label.clone()],
            submission_context: None,
            instructions: group.instructions.clone(),
            compute_unit_limit,
            compute_unit_price: None,
            lookup_tables: Vec::new(),
        }
    }

    /// The same transaction, paying `price` micro-lamports per compute
    /// unit: a second compute-budget instruction, after the limit.
    pub fn with_compute_unit_price(mut self, price: u64) -> Self {
        self.compute_unit_price = Some(price);
        self
    }

    /// The same transaction, its accounts looked up in `tables` if v1 can't
    /// hold them (a v0 transaction then).
    pub fn with_lookup_tables(mut self, tables: &[AddressLookupTableAccount]) -> Self {
        self.lookup_tables = tables.to_vec();
        self
    }

    /// The format it goes out in: v1, unless it has lookup tables and v1
    /// can't hold it (over 64 accounts or [`MAX_TRANSACTION_SIZE`] bytes).
    pub fn format(&self, payer: &Pubkey) -> TransactionFormat {
        if self.lookup_tables.is_empty() {
            return TransactionFormat::V1;
        }
        match self.v1_message(payer, Hash::default()) {
            Ok(message) if v1_wire_size(&message) <= MAX_TRANSACTION_SIZE => TransactionFormat::V1,
            _ => TransactionFormat::V0,
        }
    }

    /// How many compute-budget instructions come before
    /// [`TransactionPlan::instructions`] on chain: the index of the first of
    /// them. None in v1, whose budget is in the message's config.
    pub fn budget_len(&self, payer: &Pubkey) -> usize {
        match self.format(payer) {
            TransactionFormat::V1 => 0,
            TransactionFormat::V0 => 1 + usize::from(self.compute_unit_price.is_some()),
        }
    }

    /// The priority fee, in lamports, its price pays over its compute limit:
    /// what a v1 transaction's config carries.
    pub fn priority_fee_lamports(&self) -> Result<Option<u64>, PlanError> {
        let Some(price) = self.compute_unit_price else {
            return Ok(None);
        };
        let lamports =
            (u128::from(price) * u128::from(self.compute_unit_limit)).div_ceil(1_000_000);
        u64::try_from(lamports)
            .map(Some)
            .map_err(|_| PlanError::Compile {
                label: self.label(),
                detail: "priority fee overflows u64".into(),
            })
    }

    fn with_group(&self, group: &InstructionGroup) -> Self {
        let mut next = self.clone();
        next.labels.push(group.label.clone());
        next.instructions.extend(group.instructions.iter().cloned());
        next
    }

    /// Human-readable label joining the packed groups.
    pub fn label(&self) -> String {
        self.labels.join(" + ")
    }

    /// The instructions as they run on chain for `payer`: in v0 the
    /// compute-budget prefix (the limit, then the price if there is one)
    /// comes first; v1 carries the budget in its config instead.
    pub fn all_instructions(&self, payer: &Pubkey) -> Vec<Instruction> {
        self.instructions_with_budget(self.budget_len(payer))
    }

    /// The instructions behind a compute-budget prefix of `budget` of them:
    /// none for v1, the limit then the price for v0.
    fn instructions_with_budget(&self, budget: usize) -> Vec<Instruction> {
        let mut all = Vec::with_capacity(self.instructions.len() + budget);
        if budget > 0 {
            all.push(ComputeBudgetInstruction::set_compute_unit_limit(
                self.compute_unit_limit,
            ));
        }
        if let (true, Some(price)) = (budget > 1, self.compute_unit_price) {
            all.push(ComputeBudgetInstruction::set_compute_unit_price(price));
        }
        assert_eq!(all.len(), budget, "the budget comes first");
        all.extend(self.instructions.iter().cloned());
        all
    }

    /// The v1 message for `payer` at `blockhash`: its compute limit, priority
    /// fee and account-data limit in the config.
    fn v1_message(&self, payer: &Pubkey, blockhash: Hash) -> Result<v1::Message, PlanError> {
        let mut config = v1::TransactionConfig::empty()
            .with_compute_unit_limit(self.compute_unit_limit)
            .with_loaded_accounts_data_size_limit(LOADED_ACCOUNTS_DATA_BYTES_MAX);
        if let Some(fee) = self.priority_fee_lamports()? {
            config = config.with_priority_fee(fee);
        }
        let compile_error = |detail: String| PlanError::Compile {
            label: self.label(),
            detail,
        };
        let message =
            v1::Message::try_compile_with_config(payer, &self.instructions, blockhash, config)
                .map_err(|e| compile_error(e.to_string()))?;
        message
            .validate()
            .map_err(|e| compile_error(e.to_string()))?;
        assert_eq!(
            message.config.compute_unit_limit,
            Some(self.compute_unit_limit)
        );
        Ok(message)
    }

    /// The message for `payer` at `blockhash`, in [`TransactionPlan::format`]:
    /// compiled once as v1, and once more as v0 only when it has tables and
    /// v1 can't hold it. A host's send path compiles here, so it compiles
    /// no message twice to learn its format.
    pub fn versioned_message(
        &self,
        payer: &Pubkey,
        blockhash: Hash,
    ) -> Result<VersionedMessage, PlanError> {
        let v1 = self.v1_message(payer, blockhash);
        if self.lookup_tables.is_empty() {
            return v1.map(VersionedMessage::V1);
        }
        if let Ok(message) = v1
            && v1_wire_size(&message) <= MAX_TRANSACTION_SIZE
        {
            return Ok(VersionedMessage::V1(message));
        }
        let budget = 1 + usize::from(self.compute_unit_price.is_some());
        v0::Message::try_compile(
            payer,
            &self.instructions_with_budget(budget),
            &self.lookup_tables,
            blockhash,
        )
        .map(VersionedMessage::V0)
        .map_err(|e| PlanError::Compile {
            label: self.label(),
            detail: e.to_string(),
        })
    }

    /// An unsigned transaction for `payer` at `blockhash`, as
    /// [`TransactionPlan::versioned_message`] makes it.
    pub fn versioned(
        &self,
        payer: &Pubkey,
        blockhash: Hash,
    ) -> Result<VersionedTransaction, PlanError> {
        let message = self.versioned_message(payer, blockhash)?;
        Ok(VersionedTransaction {
            signatures: vec![
                Signature::default();
                usize::from(message.header().num_required_signatures)
            ],
            message,
        })
    }

    /// The transaction for `payer` at `blockhash`, signed by `signers`: for
    /// callers that sign with keys in hand rather than a [`TransactionSigner`].
    pub fn signed<S: solana_signer::signers::Signers + ?Sized>(
        &self,
        payer: &Pubkey,
        blockhash: Hash,
        signers: &S,
    ) -> Result<VersionedTransaction, PlanError> {
        let message = self.versioned_message(payer, blockhash)?;
        VersionedTransaction::try_new(message, signers).map_err(|e| PlanError::Compile {
            label: self.label(),
            detail: e.to_string(),
        })
    }

    /// Serialized size in bytes once signed, independent of the blockhash.
    /// A transaction whose accounts don't compile counts as too large.
    pub fn serialized_size(&self, payer: &Pubkey) -> usize {
        self.versioned_message(payer, Hash::default())
            .map_or(usize::MAX, |message| wire_size(&message))
    }

    /// Whether it fits its format's wire limit: one compile, its format the
    /// message's own.
    pub fn fits(&self, payer: &Pubkey) -> bool {
        self.compiled(payer).is_some_and(|compiled| compiled.fits())
    }

    /// Its message for `payer`, compiled once at the default blockhash: a
    /// host checks its size and signs it at the blockhash it chooses
    /// (`VersionedMessage::set_recent_blockhash`). `None` when it doesn't
    /// compile.
    pub fn compiled(&self, payer: &Pubkey) -> Option<CompiledPlan> {
        self.versioned_message(payer, Hash::default())
            .ok()
            .map(|message| CompiledPlan { message })
    }
}

/// A compute limit no request may exceed (agave's `MAX_COMPUTE_UNIT_LIMIT`).
pub const COMPUTE_UNIT_LIMIT_MAX: u32 = 1_400_000;

/// What a legacy transaction gets per instruction when it asks for no limit
/// (agave's `DEFAULT_INSTRUCTION_COMPUTE_UNIT_LIMIT`): v1 has no such default,
/// so a lifted budget sets it explicitly.
const INSTRUCTION_COMPUTE_UNITS_DEFAULT: u32 = 200_000;

/// The compute budget program, whose instructions v1 ignores (SIMD-0385).
const COMPUTE_BUDGET_PROGRAM: Pubkey = solana_compute_budget_interface::id();

/// `instructions` without their ComputeBudget instructions, and what those
/// asked for as a v1 config: a legacy transaction's budget, kept when it
/// goes out as v1 (which ignores the instructions, but still runs and
/// charges them). An absent limit is the legacy default, so the transaction
/// gets the compute it would have had.
pub fn lift_compute_budget(
    instructions: &[Instruction],
) -> Result<(Vec<Instruction>, v1::TransactionConfig), PlanError> {
    let refuse = |detail: &str| PlanError::Compile {
        label: "compute budget".into(),
        detail: detail.into(),
    };
    let mut rest = Vec::with_capacity(instructions.len());
    let mut asked: [Option<u64>; 5] = [None; 5];
    for instruction in instructions {
        // A budget request names no accounts; one that does is kept as
        // written, a no-op that still loads them.
        if instruction.program_id != COMPUTE_BUDGET_PROGRAM || !instruction.accounts.is_empty() {
            rest.push(instruction.clone());
            continue;
        }
        let (tag, value) = match instruction.data.as_slice() {
            [tag @ (1 | 2 | 4), a, b, c, d] => {
                (*tag, u64::from(u32::from_le_bytes([*a, *b, *c, *d])))
            }
            [3, value @ ..] if value.len() == 8 => (
                3,
                u64::from_le_bytes(value.try_into().expect("eight bytes")),
            ),
            _ => return Err(refuse("an unknown or malformed ComputeBudget instruction")),
        };
        let slot = &mut asked[usize::from(tag)];
        if slot.replace(value).is_some() {
            return Err(refuse("a ComputeBudget request appears twice"));
        }
    }
    let default_limit = u32::try_from(rest.len())
        .unwrap_or(u32::MAX)
        .saturating_mul(INSTRUCTION_COMPUTE_UNITS_DEFAULT)
        .min(COMPUTE_UNIT_LIMIT_MAX);
    let as_u32 = |value: u64| u32::try_from(value).expect("decoded from four bytes");
    let limit = asked[2]
        .map_or(default_limit, as_u32)
        .min(COMPUTE_UNIT_LIMIT_MAX);
    let mut config = v1::TransactionConfig::empty()
        .with_compute_unit_limit(limit)
        .with_loaded_accounts_data_size_limit(
            asked[4].map_or(LOADED_ACCOUNTS_DATA_BYTES_MAX, as_u32),
        );
    if let Some(price) = asked[3] {
        let fee = (u128::from(price) * u128::from(limit)).div_ceil(1_000_000);
        config = config.with_priority_fee(
            u64::try_from(fee).map_err(|_| refuse("priority fee overflows u64"))?,
        );
    }
    if let Some(heap) = asked[1] {
        config = config.with_heap_size(as_u32(heap));
    }
    assert!(
        rest.iter()
            .all(|i| i.program_id != COMPUTE_BUDGET_PROGRAM || !i.accounts.is_empty())
    );
    assert!(rest.len() <= instructions.len());
    Ok((rest, config))
}

/// The message for instructions a caller wrote itself, budget instructions
/// and all: v1 with the budget lifted into its config, or v0 with `tables`
/// when v1 can't hold it (over 64 accounts or [`MAX_TRANSACTION_SIZE`]).
pub fn compile_message(
    payer: &Pubkey,
    instructions: &[Instruction],
    tables: &[AddressLookupTableAccount],
    blockhash: Hash,
) -> Result<VersionedMessage, PlanError> {
    let compile_error = |detail: String| PlanError::Compile {
        label: "raw transaction".into(),
        detail,
    };
    let (rest, config) = lift_compute_budget(instructions)?;
    let v1 = v1::Message::try_compile_with_config(payer, &rest, blockhash, config)
        .map_err(|e| compile_error(e.to_string()))
        .and_then(|m| {
            m.validate()
                .map(|()| m)
                .map_err(|e| compile_error(e.to_string()))
        });
    match v1 {
        Ok(message) if tables.is_empty() || v1_wire_size(&message) <= MAX_TRANSACTION_SIZE => {
            Ok(VersionedMessage::V1(message))
        }
        Err(error) if tables.is_empty() => Err(error),
        _ => v0::Message::try_compile(payer, instructions, tables, blockhash)
            .map(VersionedMessage::V0)
            .map_err(|e| compile_error(e.to_string())),
    }
}

/// A plan's message, compiled ([`TransactionPlan::compiled`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledPlan {
    pub message: VersionedMessage,
}

impl CompiledPlan {
    /// Its format: v1, or v0 with lookup tables.
    pub fn format(&self) -> TransactionFormat {
        match self.message {
            VersionedMessage::V1(_) => TransactionFormat::V1,
            _ => TransactionFormat::V0,
        }
    }

    /// Its size on the wire once signed.
    pub fn wire_size(&self) -> usize {
        wire_size(&self.message)
    }

    /// Whether it fits its format's wire limit.
    pub fn fits(&self) -> bool {
        self.wire_size() <= self.format().size_max()
    }
}

/// A message's transaction's size on the wire once signed.
fn wire_size(message: &VersionedMessage) -> usize {
    match message {
        VersionedMessage::V1(message) => v1_wire_size(message),
        other => {
            let signatures = usize::from(other.header().num_required_signatures);
            // compact-u16 signature count (1 byte below 128) + 64 bytes each.
            1 + 64 * signatures + other.serialize().len()
        }
    }
}

/// A v1 transaction's wire size: its version byte, the message, then its
/// signatures, with no count before them (SIMD-0385). `size` leaves out the
/// version byte.
fn v1_wire_size(message: &v1::Message) -> usize {
    1 + message.size() + v1::SIGNATURE_SIZE * usize::from(message.header.num_required_signatures)
}

/// An ordered list of transactions that together perform one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionPlan {
    /// Fee payer and sole signer.
    pub payer: Pubkey,
    /// Transactions in execution order.
    pub steps: Vec<TransactionPlan>,
}

impl ExecutionPlan {
    /// Number of transactions.
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    /// `true` when there is nothing to execute.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Total number of instructions across all steps, excluding
    /// compute-budget prefixes.
    pub fn instruction_count(&self) -> usize {
        self.steps.iter().map(|s| s.instructions.len()).sum()
    }
}

/// Packs groups into transactions greedily, preserving order and never
/// splitting a group. Empty groups are dropped.
pub fn pack(
    payer: &Pubkey,
    groups: &[InstructionGroup],
    compute_unit_limit: u32,
) -> Result<ExecutionPlan, PlanError> {
    pack_with_lookup_tables(payer, groups, compute_unit_limit, &[])
}

/// [`pack`] into v0 transactions whose accounts may come from `tables`
/// (legacy ones if `tables` is empty). Read the tables with
/// [`lookup_table`](crate::solana::chain::lookup::lookup_table).
pub fn pack_with_lookup_tables(
    payer: &Pubkey,
    groups: &[InstructionGroup],
    compute_unit_limit: u32,
    tables: &[AddressLookupTableAccount],
) -> Result<ExecutionPlan, PlanError> {
    let mut steps = Vec::new();
    let mut current: Option<TransactionPlan> = None;
    let fresh = |group: &InstructionGroup| {
        TransactionPlan::from_group(group, compute_unit_limit).with_lookup_tables(tables)
    };

    for group in groups.iter().filter(|g| !g.instructions.is_empty()) {
        let candidate = match &current {
            Some(plan) => plan.with_group(group),
            None => fresh(group),
        };
        if candidate.fits(payer) {
            current = Some(candidate);
            continue;
        }
        if let Some(full) = current.take() {
            steps.push(full);
        }
        let alone = fresh(group);
        if !alone.fits(payer) {
            return Err(PlanError::GroupTooLarge {
                label: group.label.clone(),
                size: alone.serialized_size(payer),
                limit: alone.format(payer).size_max(),
            });
        }
        current = Some(alone);
    }
    if let Some(last) = current {
        steps.push(last);
    }
    if steps.is_empty() {
        return Err(PlanError::Empty);
    }
    Ok(ExecutionPlan {
        payer: *payer,
        steps,
    })
}

/// Simulation result for one step of a preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepPreview {
    /// The step's label.
    pub label: String,
    /// Simulation against the *current* chain state.
    pub outcome: SimulationOutcome,
    /// `true` for every step after the first: its simulation ran without the
    /// effects of earlier steps, so a failure here is advisory. Each step is
    /// re-simulated with real state right before it is signed.
    pub depends_on_previous: bool,
}

impl StepPreview {
    /// `true` if the simulation reported no error.
    pub fn succeeded(&self) -> bool {
        self.outcome.error.is_none()
    }
}

/// Simulates every step against the current chain state.
///
/// The first step's result is authoritative; later steps may fail only
/// because they depend on earlier ones. Nothing is signed or sent.
pub async fn preview(
    plan: &ExecutionPlan,
    client: &dyn ChainClient,
    watch: &[Pubkey],
) -> Result<Vec<StepPreview>, ChainError> {
    let blockhash = client.get_latest_blockhash().await?;
    let mut previews = Vec::with_capacity(plan.steps.len());
    for (index, step) in plan.steps.iter().enumerate() {
        let tx = step.versioned(&plan.payer, blockhash)?;
        let outcome = client.simulate(&tx, watch).await?;
        previews.push(StepPreview {
            label: step.label(),
            outcome,
            depends_on_previous: index > 0,
        });
    }
    Ok(previews)
}

/// What one executed step did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionReceipt {
    /// The step's label.
    pub label: String,
    /// Signature of the confirmed transaction.
    pub signature: Signature,
    /// Pre-flight simulation that preceded signing.
    pub simulation: SimulationOutcome,
    /// Balance effects, when receipts were requested and the node returned
    /// the record in time.
    pub summary: Option<TransactionSummary>,
}

/// Knobs for [`execute`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecuteOptions {
    /// How many times to poll for the confirmed transaction record. Zero
    /// skips receipts entirely, saving a round trip per step.
    pub receipt_attempts: u32,
    /// Delay between polls.
    pub receipt_delay: Duration,
}

impl ExecuteOptions {
    /// Confirm each step, but do not fetch its record. For latency-sensitive
    /// callers that read state back some other way.
    pub const fn without_receipts() -> Self {
        Self {
            receipt_attempts: 0,
            receipt_delay: Duration::ZERO,
        }
    }
}

impl Default for ExecuteOptions {
    fn default() -> Self {
        Self {
            receipt_attempts: 10,
            receipt_delay: Duration::from_secs(1),
        }
    }
}

/// Executes a plan step by step: simulate, sign, send, confirm, fetch receipt.
///
/// Stops at the first failure; earlier steps stay on chain. `watch` accounts
/// are included in each simulation's post-state for reporting.
pub async fn execute(
    plan: &ExecutionPlan,
    signer: &dyn TransactionSigner,
    client: &dyn ChainClient,
    watch: &[Pubkey],
    options: ExecuteOptions,
) -> Result<Vec<ExecutionReceipt>, ChainError> {
    if signer.address() != plan.payer {
        return Err(ChainError::PayerMismatch {
            expected: plan.payer,
            actual: signer.address(),
        });
    }
    if plan.is_empty() {
        return Err(PlanError::Empty.into());
    }

    let mut receipts = Vec::with_capacity(plan.steps.len());
    for step in &plan.steps {
        let label = step.label();
        let blockhash = client.get_latest_blockhash().await?;
        let mut tx = step.versioned(&plan.payer, blockhash)?;

        let simulation = client.simulate(&tx, watch).await?;
        if let Some(error) = simulation.error.clone() {
            return Err(ChainError::Simulation {
                label,
                error,
                logs: simulation.logs,
            });
        }

        signer.sign_transaction(&mut tx).await?;
        if !is_fully_signed(&tx) {
            let required = usize::from(tx.message.header().num_required_signatures);
            let present = tx
                .signatures
                .iter()
                .filter(|s| **s != Signature::default())
                .count();
            return Err(SignerError::Incomplete {
                missing: required.saturating_sub(present),
                required,
            }
            .into());
        }

        let signature = client.send_and_confirm(&tx).await.map_err(|e| match e {
            ChainError::Failed {
                signature, error, ..
            } => ChainError::Failed {
                label: label.clone(),
                signature,
                error,
            },
            other => other,
        })?;
        tracing::info!(%signature, label, "transaction confirmed");

        let summary = fetch_receipt(client, &signature, options).await?;
        if let Some(error) = summary.as_ref().and_then(|s| s.error.clone()) {
            return Err(ChainError::Failed {
                label,
                signature,
                error,
            });
        }

        receipts.push(ExecutionReceipt {
            label,
            signature,
            simulation,
            summary,
        });
    }
    Ok(receipts)
}

/// Knobs for [`fire_and_forget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FireAndForgetOptions {
    /// Simulate each step against current state before signing it, and
    /// refuse to sign one that would fail. Turn it off only where current
    /// state is not the state the transaction will meet: in a lockstep world
    /// whose next block lands it after other traders have moved, a failed
    /// simulation says nothing about the landing.
    pub simulate: bool,
}

impl Default for FireAndForgetOptions {
    fn default() -> Self {
        Self { simulate: true }
    }
}

/// How a plan reaches the chain: [`execute`] or [`fire_and_forget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendMode {
    /// Simulate, sign, send and wait for each transaction to land.
    Confirm(ExecuteOptions),
    /// Send and return without waiting: for worlds that land a transaction
    /// after the sender's turn.
    FireAndForget(FireAndForgetOptions),
}

impl Default for SendMode {
    fn default() -> Self {
        Self::Confirm(ExecuteOptions::without_receipts())
    }
}

impl SendMode {
    /// Sends `plan` this way. Returns each step's signature, in order.
    pub async fn send(
        self,
        plan: &ExecutionPlan,
        signer: &dyn TransactionSigner,
        client: &dyn ChainClient,
    ) -> Result<Vec<Signature>, ChainError> {
        match self {
            Self::Confirm(options) => Ok(execute(plan, signer, client, &[], options)
                .await?
                .into_iter()
                .map(|r| r.signature)
                .collect()),
            Self::FireAndForget(options) => fire_and_forget(plan, signer, client, options).await,
        }
    }
}

/// Sends a plan step by step without waiting for any step to land: fetch a
/// blockhash, simulate (unless [`FireAndForgetOptions::simulate`] is off), sign,
/// send. Returns each step's signature, in order.
///
/// The counterpart of [`execute`] for worlds that land transactions after
/// the sender's turn (see [`ChainClient::send`]). Steps are not confirmed,
/// so a later step cannot rely on an earlier one having landed: put
/// dependent instructions in one [`InstructionGroup`]. Stops at the first
/// step the node refuses; earlier steps are already sent.
pub async fn fire_and_forget(
    plan: &ExecutionPlan,
    signer: &dyn TransactionSigner,
    client: &dyn ChainClient,
    options: FireAndForgetOptions,
) -> Result<Vec<Signature>, ChainError> {
    if signer.address() != plan.payer {
        return Err(ChainError::PayerMismatch {
            expected: plan.payer,
            actual: signer.address(),
        });
    }
    if plan.is_empty() {
        return Err(PlanError::Empty.into());
    }
    let mut signatures = Vec::with_capacity(plan.steps.len());
    for step in &plan.steps {
        let blockhash = client.get_latest_blockhash().await?;
        let signature =
            fire_and_forget_step(step, &plan.payer, blockhash, signer, client, options).await?;
        signatures.push(signature);
    }
    Ok(signatures)
}

/// Sends one transaction of a plan on `blockhash` without waiting for it:
/// simulate (unless [`FireAndForgetOptions::simulate`] is off), sign, send.
///
/// For callers that manage blockhashes themselves, such as a bot that
/// rebuilds a transaction on a fresh blockhash when the node no longer knows
/// the one it signed with.
pub async fn fire_and_forget_step(
    step: &TransactionPlan,
    payer: &Pubkey,
    blockhash: Hash,
    signer: &dyn TransactionSigner,
    client: &dyn ChainClient,
    options: FireAndForgetOptions,
) -> Result<Signature, ChainError> {
    let label = step.label();
    let mut tx = step.versioned(payer, blockhash)?;
    if options.simulate {
        let simulation = client.simulate(&tx, &[]).await?;
        if let Some(error) = simulation.error {
            return Err(ChainError::Simulation {
                label,
                error,
                logs: simulation.logs,
            });
        }
    }
    signer.sign_transaction(&mut tx).await?;
    if !is_fully_signed(&tx) {
        let required = usize::from(tx.message.header().num_required_signatures);
        let present = tx
            .signatures
            .iter()
            .filter(|s| **s != Signature::default())
            .count();
        return Err(SignerError::Incomplete {
            missing: required.saturating_sub(present),
            required,
        }
        .into());
    }
    if step
        .submission_context
        .is_some_and(SubmissionContext::is_expired)
    {
        return Err(ChainError::NotSubmitted(
            "quote expired before submission".into(),
        ));
    }
    let signature = client
        .send_with_context(&tx, step.submission_context)
        .await?;
    tracing::info!(%signature, label, "transaction sent");
    Ok(signature)
}

/// The most polls for a transaction's record: a minute of one-second polls,
/// a blockhash's life; past it a transaction that hasn't shown won't.
pub const RECEIPT_ATTEMPTS_MAX: u32 = 60;

async fn fetch_receipt(
    client: &dyn ChainClient,
    signature: &Signature,
    options: ExecuteOptions,
) -> Result<Option<TransactionSummary>, ChainError> {
    assert!(
        options.receipt_attempts <= RECEIPT_ATTEMPTS_MAX,
        "receipt polls are bounded: {} asked",
        options.receipt_attempts
    );
    for attempt in 0..options.receipt_attempts {
        if let Some(summary) = client.get_transaction(signature).await? {
            return Ok(Some(summary));
        }
        if attempt + 1 < options.receipt_attempts && !options.receipt_delay.is_zero() {
            tokio::time::sleep(options.receipt_delay).await;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use solana_keypair::Keypair;
    use solana_signer::Signer as _;
    use solana_system_interface::instruction as system_instruction;
    use solana_transaction::TransactionError;

    use super::*;
    use crate::solana::chain::mock::MockChainClient;

    fn transfer(from: &Pubkey) -> Instruction {
        system_instruction::transfer(from, &Pubkey::new_unique(), 1)
    }

    fn group(label: &str, payer: &Pubkey, n: usize) -> InstructionGroup {
        InstructionGroup::new(label, (0..n).map(|_| transfer(payer)).collect())
    }

    #[tokio::test]
    async fn lookup_tables_pack_v0_transactions_that_sign_and_send() {
        let payer = Keypair::new();
        let recipients: Vec<Pubkey> = (0..70).map(|_| Pubkey::new_unique()).collect();
        // One instruction over 70 accounts: v0 names each in a byte.
        let wide = InstructionGroup::new(
            "wide",
            vec![Instruction::new_with_bytes(
                Pubkey::new_unique(),
                &[1],
                recipients
                    .iter()
                    .map(|key| solana_transaction::AccountMeta::new(*key, false))
                    .collect(),
            )],
        );
        // 70 recipients' keys are more than a v1 transaction holds.
        assert!(matches!(
            pack(&payer.pubkey(), std::slice::from_ref(&wide), 200_000),
            Err(PlanError::GroupTooLarge { .. })
        ));
        let table = AddressLookupTableAccount {
            key: Pubkey::new_unique(),
            addresses: recipients.clone(),
        };
        let plan = pack_with_lookup_tables(
            &payer.pubkey(),
            std::slice::from_ref(&wide),
            200_000,
            std::slice::from_ref(&table),
        )
        .unwrap();
        assert_eq!(plan.len(), 1);
        let step = &plan.steps[0];
        let mut tx = step.versioned(&payer.pubkey(), Hash::new_unique()).unwrap();
        let VersionedMessage::V0(message) = &tx.message else {
            panic!("not a v0 message")
        };
        assert_eq!(message.address_table_lookups.len(), 1);
        assert_eq!(message.address_table_lookups[0].writable_indexes.len(), 70);
        assert_eq!(step.format(&payer.pubkey()), TransactionFormat::V0);
        assert_eq!(
            step.budget_len(&payer.pubkey()),
            1,
            "v0 keeps its budget instruction"
        );
        payer.sign_transaction(&mut tx).await.unwrap();
        assert!(tx.verify_with_results().iter().all(|ok| *ok));
        assert_eq!(
            wincode::serialize(&tx).unwrap().len(),
            step.serialized_size(&payer.pubkey())
        );
        assert!(step.serialized_size(&payer.pubkey()) <= MAX_LEGACY_TRANSACTION_SIZE);

        // Tables v1 doesn't need are left out: a few recipients go as v1.
        let narrow = InstructionGroup::new(
            "narrow",
            recipients[..3]
                .iter()
                .map(|to| system_instruction::transfer(&payer.pubkey(), to, 1))
                .collect(),
        );
        let small = pack_with_lookup_tables(
            &payer.pubkey(),
            std::slice::from_ref(&narrow),
            200_000,
            std::slice::from_ref(&table),
        )
        .unwrap();
        assert_eq!(
            small.steps[0].format(&payer.pubkey()),
            TransactionFormat::V1
        );

        // Sending goes out as v0, simulated first.
        let client = MockChainClient::new();
        let signatures = fire_and_forget(&plan, &payer, &client, FireAndForgetOptions::default())
            .await
            .unwrap();
        assert_eq!(signatures.len(), 1);
        let sent = client.sent();
        assert!(matches!(sent[0].message, VersionedMessage::V0(_)));
        assert_eq!(client.simulated().len(), 1);

        // Without tables a plan is v1, never legacy.
        let plain = TransactionPlan::from_group(&group("g", &payer.pubkey(), 2), 200_000);
        assert!(matches!(
            plain
                .versioned(&payer.pubkey(), Hash::default())
                .unwrap()
                .message,
            VersionedMessage::V1(_)
        ));
        // A signer never comes from a table: it stays a static key.
        let signer_in_table = TransactionPlan::from_group(&group("g", &payer.pubkey(), 1), 200_000)
            .with_lookup_tables(&[AddressLookupTableAccount {
                key: Pubkey::new_unique(),
                addresses: vec![payer.pubkey()],
            }]);
        let tx = signer_in_table
            .versioned(&payer.pubkey(), Hash::default())
            .unwrap();
        assert_eq!(tx.message.static_account_keys()[0], payer.pubkey());
    }

    #[test]
    fn a_raw_budget_is_lifted_into_the_v1_config() {
        let payer = Pubkey::new_unique();
        let transfer = transfer(&payer);
        let price = ComputeBudgetInstruction::set_compute_unit_price(5_000);
        let limit = ComputeBudgetInstruction::set_compute_unit_limit(300_000);
        let heap = ComputeBudgetInstruction::request_heap_frame(64 * 1024);
        let (rest, config) =
            lift_compute_budget(&[limit.clone(), price.clone(), heap, transfer.clone()]).unwrap();
        assert_eq!(rest, vec![transfer.clone()]);
        assert_eq!(config.compute_unit_limit, Some(300_000));
        assert_eq!(
            config.priority_fee,
            Some(1_500),
            "5,000 µ-lamports × 300,000 units"
        );
        assert_eq!(config.heap_size, Some(64 * 1024));
        assert_eq!(
            config.loaded_accounts_data_size_limit,
            Some(LOADED_ACCOUNTS_DATA_BYTES_MAX)
        );
        // No limit asked: the legacy default, 200,000 per instruction.
        let (_, config) =
            lift_compute_budget(&[price.clone(), transfer.clone(), transfer.clone()]).unwrap();
        assert_eq!(config.compute_unit_limit, Some(400_000));
        assert_eq!(config.priority_fee, Some(2_000));
        // A request twice, or one the program doesn't define, is refused.
        assert!(lift_compute_budget(&[price.clone(), price.clone()]).is_err());
        let unknown = Instruction::new_with_bytes(COMPUTE_BUDGET_PROGRAM, &[9, 0, 0, 0, 0], vec![]);
        assert!(lift_compute_budget(&[unknown]).is_err());
        let short = Instruction::new_with_bytes(COMPUTE_BUDGET_PROGRAM, &[3, 1], vec![]);
        assert!(lift_compute_budget(&[short]).is_err());
        // One that names accounts isn't a request: it stays, as written.
        let loader = Instruction::new_with_bytes(
            COMPUTE_BUDGET_PROGRAM,
            &[2, 0, 0, 0, 0],
            vec![solana_transaction::AccountMeta::new_readonly(
                Pubkey::new_unique(),
                false,
            )],
        );
        let (rest, config) = lift_compute_budget(std::slice::from_ref(&loader)).unwrap();
        assert_eq!(rest, vec![loader]);
        assert_eq!(
            config.compute_unit_limit,
            Some(200_000),
            "the legacy default"
        );

        let message =
            compile_message(&payer, &[limit, price, transfer], &[], Hash::default()).unwrap();
        let VersionedMessage::V1(message) = message else {
            panic!("not v1")
        };
        assert_eq!(
            message.instructions.len(),
            1,
            "the budget left the instructions"
        );
        assert_eq!(message.config.priority_fee, Some(1_500));
    }

    #[test]
    fn compute_margin_preserves_cap_and_rejects_invalid_measurements() {
        assert_eq!(bounded_compute_limit(100_000, 400_000), Ok(121_000));
        assert_eq!(bounded_compute_limit(399_999, 400_000), Ok(400_000));
        assert!(bounded_compute_limit(0, 400_000).is_err());
        assert!(bounded_compute_limit(400_001, 400_000).is_err());
        assert!(bounded_compute_limit(u64::MAX, 400_000).is_err());
    }

    #[test]
    fn serialized_size_matches_wire_encoding_of_signed_transaction() {
        let payer = Pubkey::new_unique();
        let plan = TransactionPlan::from_group(&group("g", &payer, 3), DEFAULT_COMPUTE_UNIT_LIMIT);
        let tx = plan.versioned(&payer, Hash::default()).unwrap();
        assert!(matches!(tx.message, VersionedMessage::V1(_)));
        let wire = wincode::serialize(&tx).unwrap();
        assert_eq!(plan.serialized_size(&payer), wire.len());
        assert_eq!(
            wire[0],
            v1::V1_PREFIX,
            "a v1 transaction leads with its message"
        );
        let priced = plan.with_compute_unit_price(1_000_000);
        let wire = wincode::serialize(&priced.versioned(&payer, Hash::default()).unwrap()).unwrap();
        assert_eq!(priced.serialized_size(&payer), wire.len());
    }

    #[test]
    fn a_v1_transaction_carries_its_budget_in_its_config() {
        let payer = Pubkey::new_unique();
        let plan = TransactionPlan::from_group(&group("g", &payer, 2), 200_000)
            .with_compute_unit_price(5_000);
        let VersionedMessage::V1(message) =
            plan.versioned_message(&payer, Hash::default()).unwrap()
        else {
            panic!("not a v1 message")
        };
        assert_eq!(message.config.compute_unit_limit, Some(200_000));
        // 5,000 µ-lamports over 200,000 units is a 1,000-lamport priority fee.
        assert_eq!(message.config.priority_fee, Some(1_000));
        assert_eq!(
            message.config.loaded_accounts_data_size_limit,
            Some(LOADED_ACCOUNTS_DATA_BYTES_MAX)
        );
        assert_eq!(
            message.instructions.len(),
            2,
            "no ComputeBudget instructions"
        );
        assert_eq!(plan.budget_len(&payer), 0);
        assert_eq!(plan.all_instructions(&payer), plan.instructions);
        // A fee past u64 is refused, not wrapped.
        let mut absurd = plan.clone().with_compute_unit_price(u64::MAX);
        absurd.compute_unit_limit = 1_400_000;
        assert!(absurd.versioned_message(&payer, Hash::default()).is_err());
    }

    #[test]
    fn pack_merges_small_groups_into_one_transaction() {
        let payer = Pubkey::new_unique();
        let groups = vec![
            group("a", &payer, 1),
            group("b", &payer, 2),
            group("c", &payer, 1),
        ];
        let plan = pack(&payer, &groups, DEFAULT_COMPUTE_UNIT_LIMIT).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan.steps[0].labels, vec!["a", "b", "c"]);
        assert_eq!(plan.steps[0].instructions.len(), 4);
        assert_eq!(plan.steps[0].label(), "a + b + c");
        assert_eq!(plan.instruction_count(), 4);
        // v1: the compute budget is the config's, not a prefix.
        assert_eq!(plan.steps[0].all_instructions(&payer).len(), 4);
    }

    #[test]
    fn pack_splits_when_limit_exceeded_and_keeps_groups_atomic() {
        let payer = Pubkey::new_unique();
        // Each transfer adds a fresh account; v1 holds at most 64 accounts,
        // so 40 transfers fit and 80 do not.
        let groups = vec![
            group("a", &payer, 40),
            group("b", &payer, 40),
            group("c", &payer, 1),
        ];
        let plan = pack(&payer, &groups, DEFAULT_COMPUTE_UNIT_LIMIT).unwrap();
        assert!(plan.len() >= 2, "{} steps", plan.len());
        for step in &plan.steps {
            assert!(step.serialized_size(&payer) <= MAX_TRANSACTION_SIZE);
        }
        // Groups are never split: every label appears exactly once, in order.
        let labels: Vec<&String> = plan.steps.iter().flat_map(|s| s.labels.iter()).collect();
        assert_eq!(labels, vec!["a", "b", "c"]);
    }

    #[test]
    fn pack_rejects_oversized_group_and_empty_plan() {
        let payer = Pubkey::new_unique();
        // 70 fresh accounts: more than v1's 64.
        let huge = group("huge", &payer, 70);
        let err = pack(&payer, &[huge], DEFAULT_COMPUTE_UNIT_LIMIT).unwrap_err();
        assert!(matches!(err, PlanError::GroupTooLarge { label, .. } if label == "huge"));

        assert_eq!(
            pack(
                &payer,
                &[InstructionGroup::new("empty", vec![])],
                DEFAULT_COMPUTE_UNIT_LIMIT
            )
            .unwrap_err(),
            PlanError::Empty
        );
        assert_eq!(
            pack(&payer, &[], DEFAULT_COMPUTE_UNIT_LIMIT).unwrap_err(),
            PlanError::Empty
        );
    }

    fn fast_options() -> ExecuteOptions {
        ExecuteOptions {
            receipt_attempts: 2,
            receipt_delay: Duration::ZERO,
        }
    }

    #[tokio::test]
    async fn execute_simulates_signs_sends_and_collects_receipts() {
        let signer = Keypair::new();
        let payer = signer.pubkey();
        let client = MockChainClient::new();
        let groups = vec![group("a", &payer, 40), group("b", &payer, 40)];
        let plan = pack(&payer, &groups, DEFAULT_COMPUTE_UNIT_LIMIT).unwrap();
        assert_eq!(plan.len(), 2);

        client.push_simulation(SimulationOutcome {
            units_consumed: Some(1234),
            ..Default::default()
        });

        let receipts = execute(&plan, &signer, &client, &[payer], fast_options())
            .await
            .unwrap();
        assert_eq!(receipts.len(), 2);
        assert_eq!(receipts[0].label, "a");
        assert_eq!(receipts[0].simulation.units_consumed, Some(1234));
        assert!(
            receipts[0].summary.is_none(),
            "mock has no receipt registered"
        );

        let sent = client.sent();
        assert_eq!(sent.len(), 2);
        for tx in &sent {
            assert!(
                tx.verify_and_hash_message().is_ok(),
                "transaction must be fully signed"
            );
            assert_eq!(tx.message.static_account_keys()[0], payer);
        }
    }

    #[tokio::test]
    async fn fire_and_forget_signs_and_sends_without_waiting() {
        let signer = Keypair::new();
        let payer = signer.pubkey();
        let client = MockChainClient::new();
        let plan = pack(
            &payer,
            &[group("a", &payer, 40), group("b", &payer, 40)],
            DEFAULT_COMPUTE_UNIT_LIMIT,
        )
        .unwrap();
        let signatures = fire_and_forget(&plan, &signer, &client, FireAndForgetOptions::default())
            .await
            .unwrap();
        assert_eq!(signatures.len(), 2);
        assert_eq!(client.simulated().len(), 2, "simulated before signing");
        let sent = client.sent();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].signatures[0], signatures[0]);
        assert!(sent.iter().all(|tx| tx.verify_and_hash_message().is_ok()));
        assert_eq!(client.receipt_requests(), 0, "nothing waits for a landing");
    }

    #[tokio::test]
    async fn fire_and_forget_can_skip_the_simulation_and_refuses_a_failing_one() {
        let signer = Keypair::new();
        let payer = signer.pubkey();
        let client = MockChainClient::new();
        let plan = pack(&payer, &[group("a", &payer, 1)], DEFAULT_COMPUTE_UNIT_LIMIT).unwrap();
        fire_and_forget(
            &plan,
            &signer,
            &client,
            FireAndForgetOptions { simulate: false },
        )
        .await
        .unwrap();
        assert!(client.simulated().is_empty());
        assert_eq!(client.sent().len(), 1);

        client.push_simulation(SimulationOutcome {
            error: Some(TransactionError::AccountNotFound),
            ..Default::default()
        });
        let err = fire_and_forget(&plan, &signer, &client, FireAndForgetOptions::default())
            .await
            .unwrap_err();
        assert!(matches!(err, ChainError::Simulation { .. }));
        assert_eq!(client.sent().len(), 1, "a failing step is never sent");

        let other = Keypair::new();
        let err = fire_and_forget(&plan, &other, &client, FireAndForgetOptions::default())
            .await
            .unwrap_err();
        assert!(matches!(err, ChainError::PayerMismatch { .. }));
    }

    #[tokio::test]
    async fn execute_without_receipts_never_asks_for_them() {
        let signer = Keypair::new();
        let payer = signer.pubkey();
        let client = MockChainClient::new();
        let plan = pack(&payer, &[group("a", &payer, 1)], DEFAULT_COMPUTE_UNIT_LIMIT).unwrap();
        let receipts = execute(
            &plan,
            &signer,
            &client,
            &[],
            ExecuteOptions::without_receipts(),
        )
        .await
        .unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(client.receipt_requests(), 0);
    }

    #[tokio::test]
    async fn execute_stops_before_signing_when_simulation_fails() {
        let signer = Keypair::new();
        let payer = signer.pubkey();
        let client = MockChainClient::new();
        // Two large groups cannot share a transaction, so the plan has two steps.
        let plan = pack(
            &payer,
            &[group("a", &payer, 40), group("b", &payer, 40)],
            DEFAULT_COMPUTE_UNIT_LIMIT,
        )
        .unwrap();
        assert_eq!(plan.len(), 2);
        client.push_simulation(SimulationOutcome::default());
        client.push_simulation(SimulationOutcome {
            error: Some(TransactionError::InsufficientFundsForFee),
            logs: vec!["Program log: nope".into()],
            ..Default::default()
        });

        let err = execute(&plan, &signer, &client, &[], fast_options())
            .await
            .unwrap_err();
        match err {
            ChainError::Simulation { label, error, logs } => {
                assert_eq!(label, plan.steps.last().unwrap().label());
                assert_eq!(error, TransactionError::InsufficientFundsForFee);
                assert_eq!(logs, vec!["Program log: nope"]);
            }
            other => panic!("unexpected {other}"),
        }
        assert_eq!(
            client.sent().len(),
            plan.len() - 1,
            "only the steps before the failure were sent"
        );
    }

    #[tokio::test]
    async fn execute_reports_on_chain_failure() {
        let signer = Keypair::new();
        let payer = signer.pubkey();
        let client = MockChainClient::new();
        let plan = pack(&payer, &[group("a", &payer, 1)], DEFAULT_COMPUTE_UNIT_LIMIT).unwrap();
        client.push_send_failure(TransactionError::AccountNotFound);

        let err = execute(&plan, &signer, &client, &[], fast_options())
            .await
            .unwrap_err();
        assert!(
            matches!(err, ChainError::Failed { label, error: TransactionError::AccountNotFound, .. } if label == "a")
        );
    }

    #[tokio::test]
    async fn execute_rejects_wrong_payer() {
        let signer = Keypair::new();
        let payer = Pubkey::new_unique();
        let client = MockChainClient::new();
        let plan = pack(&payer, &[group("a", &payer, 1)], DEFAULT_COMPUTE_UNIT_LIMIT).unwrap();
        let err = execute(&plan, &signer, &client, &[], fast_options())
            .await
            .unwrap_err();
        assert!(matches!(err, ChainError::PayerMismatch { .. }));
        assert!(client.sent().is_empty());
    }

    #[tokio::test]
    async fn preview_marks_dependent_steps() {
        let payer = Pubkey::new_unique();
        let client = MockChainClient::new();
        let plan = pack(
            &payer,
            &[group("a", &payer, 40), group("b", &payer, 40)],
            DEFAULT_COMPUTE_UNIT_LIMIT,
        )
        .unwrap();
        client.push_simulation(SimulationOutcome::default());
        client.push_simulation(SimulationOutcome {
            error: Some(TransactionError::AccountNotFound),
            ..Default::default()
        });
        let previews = preview(&plan, &client, &[]).await.unwrap();
        assert_eq!(previews.len(), 2);
        assert!(previews[0].succeeded());
        assert!(!previews[0].depends_on_previous);
        assert!(!previews[1].succeeded());
        assert!(previews[1].depends_on_previous);
        assert!(client.sent().is_empty());
    }
}
