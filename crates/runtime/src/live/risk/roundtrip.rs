//! Durable run limits, shared by setup and execution in one allocated wallet.
use mtx_core::roundtrip::Policy;
use serde::{Deserialize, Serialize};
use solana_pubkey::Pubkey;

use super::Authority;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Run {
    policy: Policy,
    started_ms: u64,
    submissions: u32,
}

impl Run {
    pub(super) fn validate_successor(&self, previous: Option<&Self>) -> Result<(), String> {
        self.policy.validate()?;
        if self.started_ms == 0
            || self.submissions == 0
            || self.submissions > self.policy.submissions_max
        {
            return Err("invalid round trip run bounds".into());
        }
        match previous {
            Some(previous)
                if self.policy == previous.policy
                    && self.started_ms == previous.started_ms
                    && previous.submissions.checked_add(1) == Some(self.submissions) =>
            {
                Ok(())
            }
            None if self.submissions == 1 => Ok(()),
            _ => Err("round trip run cannot reset or change its limits".into()),
        }
    }
}

impl Authority {
    pub fn serialize_wallet(&mut self, wallet: Pubkey, policy: Policy) -> Result<(), String> {
        policy.validate()?;
        let key = wallet.to_string();
        if !self.state.config.wallets.contains_key(&key) {
            return Err("round trip wallet has no risk allocation".into());
        }
        if self
            .state
            .roundtrip_runs
            .get(&key)
            .is_some_and(|run| run.policy != policy)
            || self
                .serial_wallets
                .get(&wallet)
                .is_some_and(|previous| *previous != policy)
        {
            return Err("round trip wallet already has different limits".into());
        }
        self.serial_wallets.insert(wallet, policy);
        assert!(self.serial_wallets.len() <= super::SCOPES_MAX);
        Ok(())
    }

    pub(super) fn next_roundtrip(
        &self,
        wallet: &Pubkey,
        now_ms: u64,
    ) -> Result<Option<Run>, String> {
        let previous = self.state.roundtrip_runs.get(&wallet.to_string());
        let Some(policy) = self
            .serial_wallets
            .get(wallet)
            .or_else(|| previous.map(|run| &run.policy))
        else {
            return Ok(None);
        };
        let started_ms = previous.map_or(now_ms, |run| run.started_ms);
        let elapsed_ms = now_ms
            .checked_sub(started_ms)
            .ok_or("round trip clock regressed")?;
        if elapsed_ms >= policy.duration_ms_max {
            return Err("round trip run duration exhausted".into());
        }
        let submissions = previous
            .map_or(0, |run| run.submissions)
            .checked_add(1)
            .ok_or("round trip submission count overflow")?;
        let next = Run {
            policy: policy.clone(),
            started_ms,
            submissions,
        };
        next.validate_successor(previous)?;
        Ok(Some(next))
    }
}

impl super::State {
    pub(super) fn validate_roundtrip_runs(&self) -> Result<(), String> {
        if self.roundtrip_runs.len() > self.config.wallets.len() {
            return Err("round trip run scope overflow".into());
        }
        for (wallet, run) in &self.roundtrip_runs {
            run.policy.validate()?;
            if !self.config.wallets.contains_key(wallet)
                || run.started_ms == 0
                || run.submissions == 0
                || run.submissions > run.policy.submissions_max
            {
                return Err("invalid persisted round trip run".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_time_and_attempts_cannot_reset_after_restart() {
        let config = super::super::tests::config();
        let wallet = Pubkey::default();
        let policy = Policy {
            lookup_tables: Vec::new(),
            input_atoms_max: 100,
            cost_atoms_max: 2,
            profit_atoms_min: 1,
            quote_age_ms_max: 1000,
            submissions_max: 2,
            duration_ms_max: 100,
        };
        let authority = Authority::open(config).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger.serialize_wallet(wallet, policy).unwrap();
        let first = ledger.next_roundtrip(&wallet, 1_000).unwrap().unwrap();
        ledger
            .state
            .roundtrip_runs
            .insert(wallet.to_string(), first);
        assert!(ledger.next_roundtrip(&wallet, 999).is_err());
        assert!(ledger.next_roundtrip(&wallet, 1_100).is_err());
        let second = ledger.next_roundtrip(&wallet, 1_099).unwrap().unwrap();
        ledger
            .state
            .roundtrip_runs
            .insert(wallet.to_string(), second);
        // Simulate a restored authority before pool seats register: persisted
        // limits must still govern every sender sharing the same wallet.
        ledger.serial_wallets.clear();
        assert!(ledger.next_roundtrip(&wallet, 1_099).is_err());
        let encoded = serde_json::to_vec(&ledger.state).unwrap();
        let restored: super::super::State = serde_json::from_slice(&encoded).unwrap();
        restored.validate_roundtrip_runs().unwrap();
        assert_eq!(restored.roundtrip_runs[&wallet.to_string()].submissions, 2);
    }
}
