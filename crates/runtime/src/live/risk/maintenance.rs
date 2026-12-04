//! Retire replay evidence only after final settlement and finalized-bank expiry.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use solana_transaction::{Hash, Signature};

use super::{
    Authority, Config, Event, State,
    transport::{GuardedChain, bounded, refused},
};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Archived {
    pub portfolio: u64,
    pub records: u64,
    pub wallets: BTreeMap<String, u64>,
    pub strategies: BTreeMap<String, u64>,
}

impl Archived {
    pub fn validate(&self, config: &Config) -> Result<(), String> {
        for (totals, limits) in [
            (&self.wallets, &config.wallets),
            (&self.strategies, &config.strategies),
        ] {
            let mut sum = 0_u64;
            for (name, paid) in totals {
                if !limits.contains_key(name) {
                    return Err("unknown archived risk scope".into());
                }
                sum = sum
                    .checked_add(*paid)
                    .ok_or("archived fee total overflow")?;
            }
            if sum != self.portfolio {
                return Err("archived fee totals disagree".into());
            }
        }
        Ok(())
    }
}

impl Authority {
    pub(super) fn checkpoint(&mut self) -> Result<(), String> {
        assert_eq!(self.state.sequence, self.store.sequence());
        self.state.validate(&self.state.config)?;
        let bytes = serde_json::to_vec(&self.state).map_err(|error| error.to_string())?;
        self.store.checkpoint(&bytes)
    }

    fn retirement_candidate(&mut self) -> Option<(Signature, Hash)> {
        // One scan and one network query per refresh, never one RPC per record.
        let count = self.state.records.len();
        if count == 0 {
            return None;
        }
        self.retirement_cursor %= count;
        let candidate = self.state.records.iter().nth(self.retirement_cursor);
        self.retirement_cursor += 1;
        let (signature, record) = candidate.expect("bounded retirement cursor");
        record.fee_paid_lamports?;
        // Keep explicit nonlanding evidence in the durable checkpoint.
        if record.expiry_proof.is_some() {
            return None;
        }
        Some((
            signature.parse().expect("validated signature"),
            record.blockhash?,
        ))
    }
}

impl State {
    pub(super) fn apply_retirement(&mut self, signature: &str) -> Result<(), String> {
        let record = self
            .records
            .get(signature)
            .ok_or("missing retirement record")?;
        let paid = record
            .fee_paid_lamports
            .ok_or("cannot retire unresolved transaction")?;
        if record.blockhash.is_none() {
            return Err("retirement lacks recent blockhash".into());
        }
        let portfolio = self
            .archived
            .portfolio
            .checked_add(paid)
            .ok_or("archive overflow")?;
        let wallet = self
            .archived
            .wallets
            .get(&record.wallet)
            .copied()
            .unwrap_or(0)
            .checked_add(paid)
            .ok_or("wallet archive overflow")?;
        let strategy = self
            .archived
            .strategies
            .get(&record.strategy)
            .copied()
            .unwrap_or(0)
            .checked_add(paid)
            .ok_or("strategy archive overflow")?;
        let records = self
            .archived
            .records
            .checked_add(1)
            .ok_or("retired record count overflow")?;
        self.archived.portfolio = portfolio;
        self.archived.records = records;
        self.archived.wallets.insert(record.wallet.clone(), wallet);
        self.archived
            .strategies
            .insert(record.strategy.clone(), strategy);
        self.records
            .remove(signature)
            .expect("retirement record exists");
        Ok(())
    }
}

impl GuardedChain {
    pub(super) async fn retire_settled(&self) -> Result<(), mtx_kit::chain::ChainError> {
        let candidate = self
            .authority
            .lock()
            .expect("risk authority poisoned")
            .retirement_candidate();
        let Some((signature, blockhash)) = candidate else {
            return Ok(());
        };
        if bounded(self.reader.finalized_blockhash_valid(&blockhash)).await? {
            return Ok(());
        }
        let mut authority = self.authority.lock().expect("risk authority poisoned");
        // Concurrent refreshers can observe the same settled candidate.
        let Some(record) = authority.state.records.get(&signature.to_string()) else {
            return Ok(());
        };
        if record.fee_paid_lamports.is_none() || record.blockhash != Some(blockhash) {
            return Ok(());
        }
        authority
            .persist(Event::Retire {
                signature: signature.to_string(),
            })
            .map_err(refused)
    }
}
