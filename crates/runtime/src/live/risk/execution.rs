//! Bounded durable snapshots let sidecars recover from event-stream loss.
use std::collections::BTreeMap;

use mtx_core::{
    execution::{FLOWS_MAX, Flow, PAGE_MAX, Page, Phase, Record},
    risk::accounting::Settlement,
};
use serde::{Deserialize, Serialize};

use super::{Authority, State};

/// Twice the authority record bound leaves room to retain terminal observations.
const RECORDS_MAX: usize = 8192;
/// Keep provider diagnostics bounded independently of receipt size.
const ERROR_CHARS_MAX: usize = 256;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Book {
    revision: u64,
    dropped_through: u64,
    records: BTreeMap<String, Record>,
}
impl Book {
    pub(super) fn validate(&self) -> Result<(), String> {
        if self.records.len() > RECORDS_MAX || self.dropped_through > self.revision {
            return Err("invalid execution history bounds".into());
        }
        for (key, record) in &self.records {
            if key.is_empty()
                || record.strategy.is_empty()
                || key != &record.signature
                || key.len() > 88
                || record.strategy.len() > 128
                || record.revision == 0
                || record.revision > self.revision
                || record.flows.len() > FLOWS_MAX
                || record
                    .error
                    .as_ref()
                    .is_some_and(|e| e.chars().count() > ERROR_CHARS_MAX)
            {
                return Err("invalid execution history record".into());
            }
        }
        Ok(())
    }
    fn put(&mut self, mut record: Record) {
        assert!(
            self.revision < u64::MAX,
            "preflight checks execution revision capacity"
        );
        if self.records.len() == RECORDS_MAX && !self.records.contains_key(&record.signature) {
            let oldest = self
                .records
                .values()
                .filter(|r| r.phase.is_terminal())
                .min_by_key(|r| r.revision)
                .expect("history capacity exceeds active reservation bound");
            let key = oldest.signature.clone();
            self.dropped_through = self.dropped_through.max(oldest.revision);
            self.records.remove(&key).expect("selected retained record");
        }
        self.revision += 1;
        record.revision = self.revision;
        self.records.insert(record.signature.clone(), record);
        assert!(self.records.len() <= RECORDS_MAX);
    }
    pub(super) fn has_capacity(&self) -> bool {
        self.revision <= u64::MAX - RECORDS_MAX as u64
    }
    fn page(&self, after: u64, limit: u32) -> Result<Page, String> {
        if limit == 0 || limit > PAGE_MAX {
            return Err("execution page limit must be 1..=64".into());
        }
        let gap = after < self.dropped_through || after > self.revision;
        let cursor = if after > self.revision { 0 } else { after };
        let mut records: Vec<_> = self
            .records
            .values()
            .filter(|r| r.revision > cursor)
            .collect();
        records.sort_unstable_by_key(|r| r.revision);
        records.truncate(limit as usize);
        let next_revision = records.last().map_or(self.revision, |r| r.revision);
        Ok(Page {
            records: records.into_iter().cloned().collect(),
            next_revision,
            latest_revision: self.revision,
            gap,
        })
    }
}
impl Authority {
    pub fn executions(&self, after: u64, limit: u32) -> Result<Page, String> {
        self.state.execution.page(after, limit)
    }
    /// `strategy`'s results in `mint`, from its retained execution records
    /// and `wallet`'s latest inventory ([`mtx_core::results`]).
    pub fn results(
        &self,
        strategy: &str,
        wallet: solana_pubkey::Pubkey,
        mint: &str,
        funding_slot: Option<u64>,
    ) -> mtx_core::results::Results {
        let inventory = self.setup_inventory(wallet).map(|(snapshot, _)| snapshot);
        mtx_core::results::compute(
            mint,
            strategy,
            self.state.execution.records.values(),
            inventory.as_ref(),
            funding_slot,
        )
    }
    pub(super) fn delivery_observed(
        &mut self,
        signature: String,
        accepted: bool,
    ) -> Result<(), String> {
        let phase = if accepted {
            Phase::Submitted
        } else {
            Phase::Unconfirmed
        };
        if self
            .state
            .execution
            .records
            .get(&signature)
            .is_some_and(|r| r.phase.is_terminal() || r.phase == phase)
        {
            return Ok(());
        }
        if !self.state.records.contains_key(&signature) {
            return Err("delivery lacks reservation".into());
        }
        self.persist(super::Event::DeliveryObserved {
            signature,
            accepted,
            at_ms: super::super::roundtrip::now_ms()?,
        })
    }
}
impl State {
    pub(super) fn ensure_execution(&mut self, signature: &str, at_ms: u64) {
        if self.execution.records.contains_key(signature) {
            return;
        }
        let reserved = self
            .records
            .get(signature)
            .expect("execution has a durable reservation");
        let phase = if reserved.expiry_proof.is_some() {
            Phase::Expired
        } else if reserved.fee_paid_lamports.is_some() {
            Phase::SettledUnclassified
        } else {
            Phase::Admitted
        };
        self.execution.put(Record {
            revision: 0,
            signature: signature.into(),
            strategy: reserved.strategy.clone(),
            phase,
            role: reserved.role,
            admitted_ms: (at_ms != 0).then_some(at_ms),
            updated_ms: (at_ms != 0).then_some(at_ms),
            slot: None,
            fee_lamports: reserved.fee_paid_lamports,
            last_valid_block_height: reserved.last_valid_block_height,
            error: None,
            failure: None,
            flows: vec![],
            flows_complete: false,
            legs: reserved.legs.clone(),
        });
    }
    pub(super) fn backfill_executions(&mut self) -> bool {
        let missing: Vec<_> = self
            .records
            .keys()
            .filter(|key| !self.execution.records.contains_key(*key))
            .cloned()
            .collect();
        let changed = !missing.is_empty();
        for key in missing {
            self.ensure_execution(&key, 0);
        }
        changed
    }
    pub(super) fn observe_delivery(&mut self, signature: &str, accepted: bool, at_ms: u64) {
        self.ensure_execution(signature, 0);
        let mut record = self.execution.records[signature].clone();
        if record.phase.is_terminal() {
            return;
        }
        record.phase = if accepted {
            Phase::Submitted
        } else {
            Phase::Unconfirmed
        };
        record.updated_ms = Some(at_ms);
        self.execution.put(record);
    }
    pub(super) fn execution_settled(
        &mut self,
        signature: &str,
        receipt: &Settlement,
        at_ms: u64,
        error: Option<String>,
        failure: Option<mtx_core::failure::Failure>,
    ) {
        self.ensure_execution(signature, 0);
        let mut record = self.execution.records[signature].clone();
        record.phase = if receipt.succeeded {
            Phase::Finalized
        } else {
            Phase::FinalizedFailed
        };
        record.updated_ms = (at_ms != 0).then_some(at_ms);
        record.slot = Some(receipt.slot);
        record.fee_lamports = Some(receipt.network_fee_lamports);
        record.error = error.map(|e| e.chars().take(ERROR_CHARS_MAX).collect());
        record.failure = failure.map(mtx_core::execution::Decoded::new);
        let mut assets = BTreeMap::new();
        for change in &receipt.changes {
            let delta = i128::from(change.after) - i128::from(change.before);
            let total = assets.entry(change.asset.clone()).or_insert(0_i128);
            *total = total.checked_add(delta).expect("256 u64 balances fit i128");
        }
        record.flows_complete = assets.len() <= FLOWS_MAX;
        record.flows = assets
            .into_iter()
            .take(FLOWS_MAX)
            .map(|(asset, delta)| Flow { asset, delta })
            .collect();
        self.execution.put(record);
    }
    pub(super) fn execution_legacy(&mut self, signature: &str, fee: u64) {
        self.ensure_execution(signature, 0);
        let mut record = self.execution.records[signature].clone();
        record.phase = Phase::SettledUnclassified;
        record.fee_lamports = Some(fee);
        self.execution.put(record);
    }
    pub(super) fn execution_expired(&mut self, signature: &str, at_ms: u64) {
        self.ensure_execution(signature, 0);
        let mut record = self.execution.records[signature].clone();
        record.phase = Phase::Expired;
        record.updated_ms = (at_ms != 0).then_some(at_ms);
        record.fee_lamports = Some(0);
        record.error = None;
        record.flows.clear();
        record.flows_complete = true;
        self.execution.put(record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record(signature: &str, phase: Phase) -> Record {
        Record {
            legs: vec![],
            revision: 0,
            signature: signature.into(),
            strategy: "synthetic".into(),
            phase,
            role: Default::default(),
            admitted_ms: Some(1),
            updated_ms: Some(2),
            slot: None,
            fee_lamports: None,
            error: None,
            failure: None,
            flows: vec![],
            flows_complete: false,
            last_valid_block_height: None,
        }
    }
    #[test]
    fn pagination_replays_updates_and_survives_serialization() {
        let mut book = Book::default();
        book.put(record("a", Phase::Admitted));
        book.put(record("b", Phase::Submitted));
        let page = book.page(0, 1).unwrap();
        assert_eq!(page.records[0].signature, "a");
        book.put(record("a", Phase::FinalizedFailed));
        let book: Book = serde_json::from_slice(&serde_json::to_vec(&book).unwrap()).unwrap();
        book.validate().unwrap();
        let page = book.page(page.next_revision, 64).unwrap();
        assert_eq!(page.records.len(), 2);
        assert_eq!(page.records[1].phase, Phase::FinalizedFailed);
        assert!(
            book.page(page.next_revision, 64)
                .unwrap()
                .records
                .is_empty()
        );
        assert!(book.page(0, 0).is_err());
        assert!(book.page(0, PAGE_MAX + 1).is_err());
        assert!(book.page(u64::MAX, 1).unwrap().gap);
    }
    #[test]
    fn retention_never_evicts_pending_and_gap_pagination_progresses() {
        let mut book = Book::default();
        book.put(record("pending", Phase::Unconfirmed));
        for index in 1..RECORDS_MAX + 4 {
            book.put(record(&index.to_string(), Phase::Expired));
        }
        assert_eq!(book.records.len(), RECORDS_MAX);
        assert_eq!(book.records["pending"].phase, Phase::Unconfirmed);
        let first = book.page(0, 1).unwrap();
        assert!(first.gap);
        let second = book.page(first.next_revision, 1).unwrap();
        assert!(second.next_revision > first.next_revision);
        assert_ne!(second.records[0].signature, "pending");
        book.validate().unwrap();
    }
}
