//! Receipt flows and fee settlement are one durable, idempotent event.
use mtx_core::risk::accounting::Settlement;
use sha2::{Digest, Sha256};
use solana_transaction::Signature;

use super::{Authority, Event, State};

impl Authority {
    #[cfg(test)]
    pub(super) fn settle(
        &mut self,
        signature: Signature,
        receipt: Settlement,
    ) -> Result<(), String> {
        self.settle_with_error(signature, receipt, None, None)
    }
    pub(super) fn settle_with_error(
        &mut self,
        signature: Signature,
        receipt: Settlement,
        error: Option<String>,
        failure: Option<mtx_core::failure::Failure>,
    ) -> Result<(), String> {
        let key = signature.to_string();
        let record = self
            .state
            .records
            .get(&key)
            .ok_or("unreserved settlement")?;
        let digest = digest(&receipt)?;
        if let Some(previous) = record.settlement_digest {
            return if previous == digest {
                Ok(())
            } else {
                Err("conflicting accounting receipt".into())
            };
        }
        if record.fee_paid_lamports.is_some() {
            return Err("legacy fee settlement cannot establish economic provenance".into());
        }
        let atomic_validation = record
            .atomic
            .as_ref()
            .map_or(Ok(()), |contract| contract.check(&record.wallet, &receipt));
        let validation = atomic_validation.map_err(str::to_string).and_then(|()| {
            self.state.settled_cycle(&key, &receipt).and_then(|_| {
                self.state
                    .check_receipt(&key, consumed_lamports(record, &receipt)?)
                    .and_then(|()| {
                        self.state
                            .accounting
                            .settled(&record.wallet, &record.strategy, &receipt)
                            .map(|_| ())
                            .map_err(str::to_string)
                    })
            })
        });
        if let Err(error) = validation {
            self.persist(Event::Fault)?;
            return Err(error);
        }
        self.persist(Event::Settlement {
            at_ms: super::super::roundtrip::now_ms()?,
            error: error.map(|e| e.chars().take(256).collect()),
            failure,
            signature: key,
            receipt,
        })
    }
}

impl State {
    pub(super) fn apply_settlement(
        &mut self,
        signature: &str,
        receipt: &Settlement,
    ) -> Result<(), String> {
        let record = self.records.get(signature).ok_or("unreserved settlement")?;
        if record.fee_paid_lamports.is_some() || record.settlement_digest.is_some() {
            return Err("duplicate settlement in journal".into());
        }
        if let Some(contract) = &record.atomic {
            contract.check(&record.wallet, receipt)?;
        }
        let cycle = self.settled_cycle(signature, receipt)?;
        let wallet = record.wallet.clone();
        let next = self
            .accounting
            .settled(&record.wallet, &record.strategy, receipt)?;
        let digest = digest(receipt)?;
        let consumed = consumed_lamports(record, receipt)?;
        self.apply_receipt(signature, consumed)?;
        self.accounting = next;
        if let Some(cycle) = cycle {
            self.cycles.insert(wallet, cycle);
        }
        self.records
            .get_mut(signature)
            .expect("settled record")
            .settlement_digest = Some(digest);
        Ok(())
    }
}
/// What a settled send consumed of its reservation: its network fee, plus
/// its tip if it tipped and succeeded. A tipped send's payer must have moved
/// exactly that: a round trip touches native lamports only to pay them.
fn consumed_lamports(record: &super::Record, receipt: &Settlement) -> Result<u64, String> {
    if record.tip_lamports == 0 {
        return Ok(receipt.network_fee_lamports);
    }
    let tip = if receipt.succeeded {
        record.tip_lamports
    } else {
        0
    };
    let consumed = receipt
        .network_fee_lamports
        .checked_add(tip)
        .ok_or("fee and tip overflow")?;
    let payer = receipt
        .changes
        .first()
        .filter(|change| {
            change.account == record.wallet
                && change.asset == mtx_core::risk::accounting::Asset::Native
        })
        .ok_or("a tipped receipt without its payer's native balance")?;
    if payer.before.checked_sub(payer.after) != Some(consumed) {
        return Err("a tipped receipt's native movement differs from its fee and tip".into());
    }
    Ok(consumed)
}

fn digest(receipt: &Settlement) -> Result<[u8; 32], String> {
    let bytes = serde_json::to_vec(receipt).map_err(|error| error.to_string())?;
    Ok(Sha256::digest(bytes).into())
}
