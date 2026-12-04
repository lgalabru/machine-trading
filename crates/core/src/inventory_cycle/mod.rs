//! Exact-input inventory cycles, with caller-supplied limits and receipt identity.
//! This is a transition kernel, not a signer or durable store. Persist a returned
//! successor before transmission or publication. Unknown outcomes remain pending.
mod recovery;
pub use recovery::CHECKPOINT_BYTES_MAX;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

/// Match the existing durable authority's bounded admission record capacity.
const BUY_ATTEMPTS_MAX: u32 = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub wallet: [u8; 32],
    pub inventory_mint: [u8; 32],
    pub settlement_mint: [u8; 32],
    pub buy_input_units_max: u64,
    pub buy_reserved_units_max: u64,
    pub buy_attempts_max: u32,
    pub quote_age_ms_max: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Buy,
    Sell,
}

/// Exact-output bridge routes cap the source spend; receipts record actual spend.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputMode {
    #[default]
    Exact,
    UpTo,
}

/// Provenance of the declared opening basis, never inferred from a deposit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BasisKind {
    AcquisitionCost,
    AdoptionValue,
}

/// Explicit inherited exposure. The host verifies quantity against finalized
/// custody inventory; the caller supplies and audits the basis evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpeningPosition {
    pub inventory_units: u64,
    pub basis_settlement_units: u64,
    pub basis_kind: BasisKind,
    pub evidence_digest: [u8; 32],
    pub finalized_slot: u64,
}

impl OpeningPosition {
    pub fn validate(self) -> Result<(), Error> {
        if self.inventory_units == 0
            || self.basis_settlement_units == 0
            || self.evidence_digest == [0; 32]
            || self.finalized_slot == 0
        {
            return Err(Error::Inventory);
        }
        Ok(())
    }
}

/// Identity is the hash of the exact signed transaction bytes, supplied by the
/// trusted host. Route verification, signer binding and fees are separate checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub sequence: u64,
    pub transaction_digest: [u8; 32],
    pub side: Side,
    pub input_units: u64,
    #[serde(default)]
    pub input_mode: InputMode,
    pub output_units_min: u64,
    pub quoted_ms: u64,
    pub last_valid_block_height: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Filled {
        input_units: u64,
        output_units: u64,
    },
    /// A finalized failed transaction, not a send error or an RPC timeout.
    Failed,
    /// Trusted receipt reader verified absence after recent-blockhash expiry.
    /// A timeout or an unavailable/pruned history source cannot establish this.
    Expired {
        finalized_block_height: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub sequence: u64,
    pub transaction_digest: [u8; 32],
    pub finalized_slot: u64,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid inventory-cycle policy")]
    Policy,
    #[error("invalid inventory-cycle state")]
    State,
    #[error("inventory-cycle transaction already pending")]
    Pending,
    #[error("inventory-cycle intent identity or bounds invalid")]
    Intent,
    #[error("inventory-cycle quote stale or in the future")]
    Quote,
    #[error("inventory-cycle buy budget exhausted")]
    Budget,
    #[error("inventory-cycle quantity or available balance mismatch")]
    Inventory,
    #[error("inventory-cycle receipt does not match pending transaction")]
    Receipt,
    #[error("inventory-cycle arithmetic overflow")]
    Overflow,
    #[error("invalid inventory-cycle checkpoint")]
    Checkpoint,
}

/// Read-only durable position view. A pending proposal never changes holdings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub policy: Policy,
    pub opening: Option<OpeningPosition>,
    pub inventory_units: u64,
    pub basis_settlement_units: u64,
    #[serde(with = "decimal_i128")]
    pub realized_settlement_units: i128,
    pub buy_reserved_units: u64,
    pub buy_attempts: u32,
    pub sequence: u64,
    pub pending: Option<Intent>,
    pub last_intent: Option<Intent>,
    pub last_receipt: Option<Receipt>,
}

/// Deserialization is available only through bounded, policy-bound recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State(Record);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    policy: Policy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opening: Option<OpeningPosition>,
    inventory_units: u64,
    cost_basis_settlement_units: u64,
    realized_settlement_units: i128,
    buy_reserved_units: u64,
    buy_attempts: u32,
    sequence: u64,
    pending: Option<Intent>,
    last_intent: Option<Intent>,
    last_receipt: Option<Receipt>,
}

impl Policy {
    pub fn validate(&self) -> Result<(), Error> {
        if self.wallet == [0; 32]
            || self.inventory_mint == [0; 32]
            || self.settlement_mint == [0; 32]
            || self.inventory_mint == self.settlement_mint
            || self.buy_input_units_max == 0
            || self.buy_reserved_units_max < self.buy_input_units_max
            || !(1..=BUY_ATTEMPTS_MAX).contains(&self.buy_attempts_max)
            || !(1..=1000).contains(&self.quote_age_ms_max)
        {
            return Err(Error::Policy);
        }
        Ok(())
    }
}

impl State {
    pub fn policy(&self) -> &Policy {
        &self.0.policy
    }
    /// Existing inventory is not implicitly adopted. Initialize flat with no authority to send.
    pub fn new(policy: Policy) -> Result<Self, Error> {
        policy.validate()?;
        Ok(Self(Record {
            version: 1,
            policy,
            opening: None,
            inventory_units: 0,
            cost_basis_settlement_units: 0,
            realized_settlement_units: 0,
            buy_reserved_units: 0,
            buy_attempts: 0,
            sequence: 0,
            pending: None,
            last_intent: None,
            last_receipt: None,
        }))
    }

    /// This is an explicit opening balance, not a synthetic buy receipt.
    pub fn adopted(policy: Policy, opening: OpeningPosition) -> Result<Self, Error> {
        opening.validate()?;
        let mut state = Self::new(policy)?;
        state.0.opening = Some(opening);
        state.0.inventory_units = opening.inventory_units;
        state.0.cost_basis_settlement_units = opening.basis_settlement_units;
        state.validate()?;
        assert_eq!(state.buy_attempts(), 0);
        assert_eq!(state.buy_reserved_units(), 0);
        Ok(state)
    }

    pub fn opening(&self) -> Option<OpeningPosition> {
        self.0.opening
    }

    pub fn status(&self) -> Status {
        Status {
            policy: self.0.policy.clone(),
            opening: self.0.opening,
            inventory_units: self.0.inventory_units,
            basis_settlement_units: self.0.cost_basis_settlement_units,
            realized_settlement_units: self.0.realized_settlement_units,
            buy_reserved_units: self.0.buy_reserved_units,
            buy_attempts: self.0.buy_attempts,
            sequence: self.0.sequence,
            pending: self.0.pending,
            last_intent: self.0.last_intent,
            last_receipt: self.0.last_receipt,
        }
    }

    pub fn inventory_units(&self) -> u64 {
        self.0.inventory_units
    }
    pub fn cost_basis_settlement_units(&self) -> u64 {
        self.0.cost_basis_settlement_units
    }
    /// Excludes native fees, which stay in the enclosing fee/accounting authority.
    pub fn realized_settlement_units(&self) -> i128 {
        self.0.realized_settlement_units
    }
    pub fn buy_attempts(&self) -> u32 {
        self.0.buy_attempts
    }
    pub fn buy_reserved_units(&self) -> u64 {
        self.0.buy_reserved_units
    }
    pub fn pending(&self) -> Option<Intent> {
        self.0.pending
    }
    pub fn last_intent(&self) -> Option<Intent> {
        self.0.last_intent
    }
    pub fn next_sequence(&self) -> Result<u64, Error> {
        self.0.sequence.checked_add(1).ok_or(Error::Overflow)
    }

    /// `available_input_units` comes from a fresh coherent wallet snapshot.
    /// No buy quota is refunded after failure/expiry: repeated retries cannot spend more.
    pub fn reserved(
        &self,
        intent: Intent,
        available_input_units: u64,
        now_ms: u64,
    ) -> Result<Self, Error> {
        if self.0.pending.is_some() {
            return Err(Error::Pending);
        }
        self.validate_intent(intent)?;
        let age = now_ms.checked_sub(intent.quoted_ms).ok_or(Error::Quote)?;
        if age > self.0.policy.quote_age_ms_max {
            return Err(Error::Quote);
        }
        if intent.input_units > available_input_units {
            return Err(Error::Inventory);
        }
        let mut next = self.clone();
        match intent.side {
            Side::Buy => {
                if self.0.inventory_units != 0 {
                    return Err(Error::Inventory);
                }
                next.0.buy_attempts = self.0.buy_attempts.checked_add(1).ok_or(Error::Overflow)?;
                next.0.buy_reserved_units = self
                    .0
                    .buy_reserved_units
                    .checked_add(intent.input_units)
                    .ok_or(Error::Overflow)?;
                if intent.input_units > self.0.policy.buy_input_units_max
                    || next.0.buy_attempts > self.0.policy.buy_attempts_max
                    || next.0.buy_reserved_units > self.0.policy.buy_reserved_units_max
                {
                    return Err(Error::Budget);
                }
            }
            Side::Sell => {
                if intent.input_units > self.0.inventory_units {
                    return Err(Error::Inventory);
                }
            }
        }
        next.0.pending = Some(intent);
        assert_eq!(next.0.inventory_units, self.0.inventory_units);
        assert_eq!(next.0.sequence, self.0.sequence);
        Ok(next)
    }

    /// The trusted reader binds finalized deltas to the exact signed transaction.
    /// Mismatched evidence leaves the original pending reservation intact.
    pub fn settled(&self, receipt: Receipt) -> Result<Self, Error> {
        if self.0.last_receipt == Some(receipt) {
            return Ok(self.clone());
        }
        let intent = self.0.pending.ok_or(Error::Receipt)?;
        if receipt.sequence != intent.sequence
            || receipt.transaction_digest != intent.transaction_digest
            || receipt.finalized_slot == 0
            || self
                .0
                .opening
                .is_some_and(|opening| receipt.finalized_slot <= opening.finalized_slot)
            || self
                .0
                .last_receipt
                .is_some_and(|previous| receipt.finalized_slot <= previous.finalized_slot)
        {
            return Err(Error::Receipt);
        }
        let mut next = self.clone();
        match receipt.outcome {
            Outcome::Filled {
                input_units,
                output_units,
            } => {
                if !intent.accepts_input(input_units) || output_units < intent.output_units_min {
                    return Err(Error::Receipt);
                }
                next.apply_fill(intent.side, input_units, output_units)?;
            }
            Outcome::Failed => {}
            Outcome::Expired {
                finalized_block_height,
            } => {
                if finalized_block_height <= intent.last_valid_block_height {
                    return Err(Error::Receipt);
                }
            }
        }
        next.0.sequence = receipt.sequence;
        next.0.pending = None;
        next.0.last_intent = Some(intent);
        next.0.last_receipt = Some(receipt);
        assert!(next.0.pending.is_none());
        assert_eq!(next.0.buy_reserved_units, self.0.buy_reserved_units);
        Ok(next)
    }

    fn validate_intent(&self, intent: Intent) -> Result<(), Error> {
        if intent.sequence != self.next_sequence()?
            || intent.transaction_digest == [0; 32]
            || intent.input_units == 0
            || intent.output_units_min == 0
            || intent.last_valid_block_height == 0
            || self
                .0
                .last_receipt
                .is_some_and(|receipt| receipt.transaction_digest == intent.transaction_digest)
        {
            return Err(Error::Intent);
        }
        Ok(())
    }

    fn apply_fill(&mut self, side: Side, input: u64, output: u64) -> Result<(), Error> {
        match side {
            Side::Buy => {
                assert_eq!(self.0.inventory_units, 0);
                self.0.inventory_units = output;
                self.0.cost_basis_settlement_units = input;
            }
            Side::Sell => {
                assert!(input <= self.0.inventory_units);
                // Floor partial cost allocation; the last sale consumes all residual basis.
                let basis = (u128::from(self.0.cost_basis_settlement_units) * u128::from(input)
                    / u128::from(self.0.inventory_units)) as u64;
                self.0.inventory_units -= input;
                self.0.cost_basis_settlement_units -= basis;
                self.0.realized_settlement_units = self
                    .0
                    .realized_settlement_units
                    .checked_add(i128::from(output) - i128::from(basis))
                    .ok_or(Error::Overflow)?;
            }
        }
        assert!(self.0.inventory_units != 0 || self.0.cost_basis_settlement_units == 0);
        Ok(())
    }
}

impl Intent {
    pub(super) fn accepts_input(self, actual: u64) -> bool {
        actual > 0
            && match self.input_mode {
                InputMode::Exact => actual == self.input_units,
                InputMode::UpTo => actual <= self.input_units,
            }
    }
}

// JSON numbers cannot preserve every cumulative i128 result in generic Value
// consumers. The read-only status carries this signed amount as decimal text.
mod decimal_i128 {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(value: &i128, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_string())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i128, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.len() > 40 {
            return Err(serde::de::Error::custom("signed amount exceeds bound"));
        }
        value.parse().map_err(serde::de::Error::custom)
    }
}
