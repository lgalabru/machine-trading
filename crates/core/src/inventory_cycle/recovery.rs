use super::{Error, Outcome, Policy, Record, Side, State};

/// A single policy, intent and receipt fit comfortably in this fixed record budget.
pub const CHECKPOINT_BYTES_MAX: usize = 8192;

impl State {
    pub fn checkpoint(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let bytes = serde_json::to_vec(&self.0).map_err(|_| Error::Checkpoint)?;
        if bytes.len() > CHECKPOINT_BYTES_MAX {
            return Err(Error::Checkpoint);
        }
        Ok(bytes)
    }

    pub fn restore(bytes: &[u8], policy: &Policy) -> Result<Self, Error> {
        if bytes.len() > CHECKPOINT_BYTES_MAX {
            return Err(Error::Checkpoint);
        }
        let record: Record = serde_json::from_slice(bytes).map_err(|_| Error::Checkpoint)?;
        if &record.policy != policy {
            return Err(Error::Policy);
        }
        let state = Self(record);
        state.validate()?;
        assert_eq!(&state.0.policy, policy);
        assert!(bytes.len() <= CHECKPOINT_BYTES_MAX);
        Ok(state)
    }

    pub(super) fn validate(&self) -> Result<(), Error> {
        let record = &self.0;
        record.policy.validate()?;
        let opening_basis = record
            .opening
            .map_or(0, |opening| opening.basis_settlement_units);
        if let Some(opening) = record.opening {
            opening.validate()?;
        }
        if record.version != 1
            || record.buy_attempts > record.policy.buy_attempts_max
            || record.buy_reserved_units > record.policy.buy_reserved_units_max
            || (record.inventory_units == 0) != (record.cost_basis_settlement_units == 0)
            || record.cost_basis_settlement_units
                > record.policy.buy_input_units_max.max(opening_basis)
            || u128::from(record.cost_basis_settlement_units)
                > u128::from(record.buy_reserved_units) + u128::from(opening_basis)
            || u64::from(record.buy_attempts) > record.buy_reserved_units
            || u128::from(record.buy_reserved_units)
                > u128::from(record.buy_attempts) * u128::from(record.policy.buy_input_units_max)
            || u64::from(record.buy_attempts)
                > record
                    .sequence
                    .saturating_add(u64::from(record.pending.is_some()))
        {
            return Err(Error::State);
        }
        if record.buy_attempts == 0
            && record.opening.is_none()
            && (record.inventory_units != 0 || record.realized_settlement_units != 0)
        {
            return Err(Error::State);
        }
        if record.sequence == 0 {
            let opening_units = record.opening.map_or(0, |opening| opening.inventory_units);
            if record.inventory_units != opening_units
                || record.cost_basis_settlement_units != opening_basis
                || record.realized_settlement_units != 0
            {
                return Err(Error::State);
            }
        }
        validate_receipt(record)?;
        if let Some(intent) = record.pending {
            self.validate_intent(intent)?;
            match intent.side {
                Side::Buy => {
                    if record.inventory_units != 0
                        || record.buy_attempts == 0
                        || intent.input_units > record.buy_reserved_units
                        || intent.input_units > record.policy.buy_input_units_max
                    {
                        return Err(Error::State);
                    }
                }
                Side::Sell => {
                    if intent.input_units > record.inventory_units {
                        return Err(Error::State);
                    }
                }
            }
        }
        Ok(())
    }
}

fn validate_receipt(record: &Record) -> Result<(), Error> {
    let (intent, receipt) = match (record.last_intent, record.last_receipt) {
        (Some(intent), Some(receipt)) => (intent, receipt),
        (None, None) if record.sequence == 0 => return Ok(()),
        (None, None) | (Some(_), None) | (None, Some(_)) => return Err(Error::State),
    };
    if receipt.sequence != record.sequence
        || receipt.sequence == 0
        || receipt.finalized_slot == 0
        || record
            .opening
            .is_some_and(|opening| receipt.finalized_slot <= opening.finalized_slot)
        || receipt.transaction_digest == [0; 32]
        || intent.sequence != receipt.sequence
        || intent.transaction_digest != receipt.transaction_digest
        || intent.input_units == 0
        || intent.output_units_min == 0
        || intent.last_valid_block_height == 0
    {
        return Err(Error::State);
    }
    match receipt.outcome {
        Outcome::Filled {
            input_units,
            output_units,
        } => {
            if !intent.accepts_input(input_units) || output_units < intent.output_units_min {
                return Err(Error::State);
            }
        }
        Outcome::Expired {
            finalized_block_height,
        } => {
            if finalized_block_height <= intent.last_valid_block_height {
                return Err(Error::State);
            }
        }
        Outcome::Failed => {} // Atomic failure leaves inventory unchanged; fees live in the parent authority.
    }
    Ok(())
}
