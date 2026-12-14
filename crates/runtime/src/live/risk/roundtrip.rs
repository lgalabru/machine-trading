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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    renewal: Option<Renewal>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Renewal {
    started_ms: u64,
    expires_ms: u64,
}

impl Run {
    pub(super) fn check_contract(
        &self,
        wallet: &str,
        contract: &mtx_core::roundtrip::receipt::Contract,
    ) -> Result<(), String> {
        contract.validate(wallet)?;
        // Replay rechecks immutable limits, not elapsed quote age. Freshness
        // and actual inventory are checked before the reservation is written.
        self.policy
            .check_settlement(contract.bounds, contract.bounds.input_units, 0, 0)
            .map_err(str::to_string)
    }

    /// When the run's window closes, renewed or not; None when its policy
    /// gives it no window.
    fn expires_ms(&self) -> Result<Option<u64>, String> {
        let Some(original) = self.original_expires_ms()? else {
            assert!(
                self.renewal.is_none(),
                "a run without a window has no renewal"
            );
            return Ok(None);
        };
        Ok(Some(
            self.renewal
                .as_ref()
                .map_or(original, |renewal| renewal.expires_ms),
        ))
    }

    fn original_expires_ms(&self) -> Result<Option<u64>, String> {
        self.policy
            .duration_ms_max
            .map(|duration| {
                self.started_ms
                    .checked_add(duration)
                    .ok_or_else(|| "round trip deadline overflow".to_string())
            })
            .transpose()
    }

    fn validate_renewal(&self) -> Result<(), String> {
        let Some(original) = self.original_expires_ms()? else {
            return match self.renewal {
                Some(_) => Err("a run without a time window has no renewal".into()),
                None => Ok(()),
            };
        };
        if let Some(renewal) = &self.renewal {
            let duration = renewal
                .expires_ms
                .checked_sub(renewal.started_ms)
                .ok_or("renewal clock order")?;
            if renewal.started_ms < original
                || duration == 0
                || duration > mtx_core::roundtrip::RENEWAL_DURATION_MS_MAX
            {
                return Err("invalid renewed run window".into());
            }
        }
        Ok(())
    }
    pub(super) fn status(&self, now_ms: u64) -> Result<mtx_core::roundtrip::RunStatus, String> {
        use mtx_core::roundtrip::{RunPhase, RunStatus};
        let expires_ms = self.expires_ms()?;
        let phase = if self.submissions >= self.policy.submissions_max {
            RunPhase::SubmissionLimit
        } else if expires_ms.is_some_and(|expires_ms| now_ms >= expires_ms) {
            RunPhase::Expired
        } else {
            RunPhase::WindowOpen
        };
        Ok(RunStatus {
            started_ms: self.started_ms,
            expires_ms,
            submissions: self.submissions,
            submissions_max: self.policy.submissions_max,
            phase,
        })
    }

    pub(super) fn validate_successor(&self, previous: Option<&Self>) -> Result<(), String> {
        self.policy.validate()?;
        self.validate_renewal()?;
        if self.started_ms == 0
            || self.submissions == 0
            || self.submissions > self.policy.submissions_max
        {
            return Err("invalid round trip run bounds".into());
        }
        match previous {
            Some(previous)
                if self.policy == previous.policy
                    && self.renewal == previous.renewal
                    && self.started_ms == previous.started_ms
                    && previous.submissions.checked_add(1) == Some(self.submissions) =>
            {
                Ok(())
            }
            None if self.submissions == 1 && self.renewal.is_none() => Ok(()),
            _ => Err("round trip run cannot reset or change its limits".into()),
        }
    }
}

impl Run {
    /// The limits the run was admitted under.
    pub(super) fn policy(&self) -> &Policy {
        &self.policy
    }
}

impl Authority {
    pub fn serialize_wallet(&mut self, wallet: Pubkey, policy: Policy) -> Result<(), String> {
        policy.validate()?;
        let key = wallet.to_string();
        if self.state.cycles.contains_key(&key) {
            return Err("round trip wallet belongs to an inventory cycle".into());
        }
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
        self.ended_wallets.remove(&wallet);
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
        if previous
            .and_then(|run| run.renewal.as_ref())
            .is_some_and(|renewal| now_ms < renewal.started_ms)
        {
            return Err("renewed run clock regressed".into());
        }
        let expired = match previous {
            Some(run) => run
                .expires_ms()?
                .is_some_and(|expires_ms| now_ms >= expires_ms),
            None => policy
                .duration_ms_max
                .is_some_and(|duration| elapsed_ms >= duration),
        };
        if expired {
            return Err("round trip run duration exhausted".into());
        }
        if previous.is_some_and(|run| run.submissions >= run.policy.submissions_max) {
            return Err("round trip run submission limit reached".into());
        }
        let submissions = previous
            .map_or(0, |run| run.submissions)
            .checked_add(1)
            .ok_or("round trip submission count overflow")?;
        let next = Run {
            policy: policy.clone(),
            started_ms,
            submissions,
            renewal: previous.and_then(|run| run.renewal.clone()),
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
            run.validate_renewal()?;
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
            settlement_mint: None,
            intermediate_mint: None,
            submissions_max: 2,
            duration_ms_max: Some(100),
            blockhash: Default::default(),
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

impl Authority {
    pub fn renew_run(
        &mut self,
        expected_sequence: u64,
        wallet: Pubkey,
        duration_ms: u64,
        now_ms: u64,
    ) -> Result<(), String> {
        if self.state.sequence != expected_sequence {
            return Err("risk sequence changed; inspect before renewing".into());
        }
        if self.store.is_failed() {
            return Err("risk storage fault".into());
        }
        let wallet = wallet.to_string();
        let mut next = self.state.clone();
        next.apply_run_renewal(&wallet, now_ms, duration_ms)?;
        self.persist(super::Event::RenewRun {
            wallet,
            renewed_at_ms: now_ms,
            duration_ms,
        })
    }
}
impl Authority {
    /// End `wallet`'s run, so a strategy with other limits may start a new
    /// one on the same wallet. Its
    /// records, fees and accounting stay; only the run's window and
    /// submission count go.
    pub fn end_run(
        &mut self,
        expected_sequence: u64,
        wallet: Pubkey,
        now_ms: u64,
    ) -> Result<(), String> {
        if self.state.sequence != expected_sequence {
            return Err("risk sequence changed; inspect before ending a run".into());
        }
        if self.store.is_failed() {
            return Err("risk storage fault".into());
        }
        let key = wallet.to_string();
        if !self.state.roundtrip_runs.contains_key(&key)
            && self.serial_wallets.contains_key(&wallet)
        {
            // A strategy registered its limits but sent nothing yet: there is
            // no run to end, only the registration, which a strategy re-added
            // with other limits would otherwise collide with until a restart.
            self.state.run_end_allowed()?;
            self.serial_wallets.remove(&wallet);
            self.ended_wallets.insert(wallet);
            assert!(self.ended_wallets.len() <= super::SCOPES_MAX);
            return Ok(());
        }
        let mut next = self.state.clone();
        next.apply_run_end(&key, now_ms)?;
        self.persist(super::Event::EndRun {
            wallet: key,
            ended_at_ms: now_ms,
        })?;
        // A seat registered under the ended run's limits must register again,
        // and until it does its wallet sends nothing: a send without a run
        // would escape the run's window and submission limit.
        self.serial_wallets.remove(&wallet);
        self.ended_wallets.insert(wallet);
        assert!(self.ended_wallets.len() <= super::SCOPES_MAX);
        assert!(!self.state.roundtrip_runs.contains_key(&wallet.to_string()));
        Ok(())
    }
}

impl super::State {
    /// Whether a run, or a registration without one, may end now: held,
    /// nothing pending and accounting reconciled.
    pub(super) fn run_end_allowed(&self) -> Result<(), String> {
        if !self.portfolio.is_held()
            || self.portfolio.pending_count() != 0
            || self
                .records
                .values()
                .any(|record| record.fee_paid_lamports.is_none())
        {
            return Err("ending a run requires held risk and no pending receipts".into());
        }
        if self.accounting.summary().ambiguous_accounts != 0 {
            return Err("ending a run requires reconciled accounting".into());
        }
        Ok(())
    }

    pub(super) fn apply_run_end(&mut self, wallet: &str, now_ms: u64) -> Result<(), String> {
        self.run_end_allowed()?;
        // An open window may end too: it forfeits what's left of the window,
        // and the new run's limits are the operator's, as after an exhausted
        // one. Its status still has to read, so a corrupt run can't end.
        self.roundtrip_runs
            .get(wallet)
            .ok_or("wallet has no round-trip run to end")?
            .status(now_ms)?;
        self.roundtrip_runs.remove(wallet);
        Ok(())
    }

    pub(super) fn apply_run_renewal(
        &mut self,
        wallet: &str,
        now_ms: u64,
        duration_ms: u64,
    ) -> Result<(), String> {
        use mtx_core::roundtrip::RENEWAL_DURATION_MS_MAX;
        if !self.portfolio.is_held()
            || self.portfolio.pending_count() != 0
            || self
                .records
                .values()
                .any(|record| record.fee_paid_lamports.is_none())
        {
            return Err("run renewal requires held risk and no pending receipts".into());
        }
        if self.accounting.summary().ambiguous_accounts != 0 {
            return Err("run renewal requires reconciled accounting".into());
        }
        if self.config.wallets.get(wallet).copied().unwrap_or(0) == 0
            || self.config.portfolio_fee_lamports == 0
        {
            return Err("run renewal requires allocated wallet and portfolio".into());
        }
        if duration_ms == 0 || duration_ms > RENEWAL_DURATION_MS_MAX {
            return Err("renewal duration must be within one day".into());
        }
        let expires_ms = now_ms
            .checked_add(duration_ms)
            .ok_or("renewal deadline overflow")?;
        let run = self
            .roundtrip_runs
            .get_mut(wallet)
            .ok_or("wallet has no admitted run to renew")?;
        let Some(expires_ms_now) = run.expires_ms()? else {
            return Err("a run without a time window never expires, so it isn't renewed".into());
        };
        if now_ms < expires_ms_now {
            return Err("only expired runs can be renewed".into());
        }
        if run.submissions >= run.policy.submissions_max {
            return Err("renewal cannot reset the submission limit".into());
        }
        let mut renewed = run.clone();
        renewed.renewal = Some(Renewal {
            started_ms: now_ms,
            expires_ms,
        });
        renewed.validate_renewal()?;
        assert_eq!(renewed.submissions, run.submissions);
        assert_eq!(renewed.policy, run.policy);
        *run = renewed;
        Ok(())
    }
}

#[cfg(test)]
mod renewal_tests {
    use super::*;
    fn policy() -> Policy {
        Policy {
            lookup_tables: vec![],
            input_atoms_max: 100,
            cost_atoms_max: 2,
            profit_atoms_min: 1,
            quote_age_ms_max: 1000,
            settlement_mint: None,
            intermediate_mint: None,
            submissions_max: 2,
            duration_ms_max: Some(100),
            blockhash: Default::default(),
        }
    }
    #[test]
    fn a_run_without_a_window_never_expires_and_isn_t_renewed() {
        let run = Run {
            policy: Policy {
                duration_ms_max: None,
                ..policy()
            },
            started_ms: 1_000,
            submissions: 1,
            renewal: None,
        };
        assert_eq!(run.expires_ms(), Ok(None));
        let status = run.status(u64::MAX).unwrap();
        assert_eq!(status.phase, mtx_core::roundtrip::RunPhase::WindowOpen);
        assert_eq!(status.expires_ms, None);
        // Still bounded by its submissions.
        let spent = Run {
            submissions: 2,
            ..run.clone()
        };
        assert_eq!(
            spent.status(2_000).unwrap().phase,
            mtx_core::roundtrip::RunPhase::SubmissionLimit
        );
        let renewed = Run {
            renewal: Some(Renewal {
                started_ms: 2_000,
                expires_ms: 3_000,
            }),
            ..run
        };
        assert!(renewed.validate_renewal().is_err(), "nothing to renew");
    }

    #[test]
    fn renewal_is_durable_and_never_resets_costs_or_attempts() {
        let config = super::super::tests::config();
        let wallet = Pubkey::default();
        let authority = Authority::open(config.clone()).unwrap();
        let expired;
        {
            let mut ledger = authority.lock().unwrap();
            ledger.serialize_wallet(wallet, policy()).unwrap();
            let signature = super::super::Signature::from([77; 64]);
            ledger
                .reserve("first", &wallet, signature, [9; 32], 5, 100)
                .unwrap();
            expired = ledger.state.roundtrip_runs[&wallet.to_string()]
                .expires_ms()
                .unwrap()
                .expect("a policy with a window");
            let sequence = ledger.state.sequence;
            assert!(
                ledger.renew_run(sequence, wallet, 500, expired).is_err(),
                "unheld"
            );
            ledger.hold(true).unwrap();
            let sequence = ledger.state.sequence;
            assert!(
                ledger.renew_run(sequence, wallet, 500, expired).is_err(),
                "pending"
            );
            ledger.reconcile(signature, 3).unwrap();
            let sequence = ledger.state.sequence;
            for (expected, duration, now) in [
                (sequence - 1, 500, expired),
                (sequence, 0, expired),
                (sequence, 86_400_001, expired),
                (sequence, 500, expired - 1),
                (sequence, 500, u64::MAX),
            ] {
                assert!(ledger.renew_run(expected, wallet, duration, now).is_err());
                assert_eq!(
                    ledger.state.sequence, sequence,
                    "rejected command must not write"
                );
            }
            assert!(
                ledger
                    .renew_run(sequence, Pubkey::new_unique(), 500, expired)
                    .is_err()
            );
            ledger.renew_run(sequence, wallet, 500, expired).unwrap();
            assert_eq!(ledger.state.portfolio.budget().committed, 3);
            assert_eq!(
                ledger.state.wallets[&wallet.to_string()].budget().committed,
                3
            );
            assert_eq!(ledger.state.strategies["first"].budget().committed, 3);
            assert!(ledger.state.portfolio.is_held());
            assert!(
                ledger.renew_run(sequence, wallet, 500, expired).is_err(),
                "stale retry"
            );
            assert!(
                ledger.next_roundtrip(&wallet, expired - 1).is_err(),
                "clock regressed"
            );
        }
        drop(authority);
        let restored = Authority::open(config).unwrap();
        let mut ledger = restored.lock().unwrap();
        ledger.serialize_wallet(wallet, policy()).unwrap();
        let run = &ledger.state.roundtrip_runs[&wallet.to_string()];
        assert_eq!(run.submissions, 1);
        assert_eq!(run.expires_ms().unwrap(), Some(expired + 500));
        assert_eq!(ledger.state.portfolio.budget().committed, 3);
        assert!(ledger.state.portfolio.is_held());
        assert_eq!(
            ledger
                .next_roundtrip(&wallet, expired + 499)
                .unwrap()
                .unwrap()
                .submissions,
            2
        );
        assert!(ledger.next_roundtrip(&wallet, expired + 500).is_err());
        let next = ledger.next_roundtrip(&wallet, expired).unwrap().unwrap();
        ledger.state.roundtrip_runs.insert(wallet.to_string(), next);
        let sequence = ledger.state.sequence;
        assert!(
            ledger
                .renew_run(sequence, wallet, 500, expired + 500)
                .is_err(),
            "attempts exhausted"
        );
    }
    #[test]
    fn every_send_counts_against_the_run_and_one_past_its_limit_is_refused() {
        let config = super::super::tests::config();
        let wallet = Pubkey::default();
        let authority = Authority::open(config).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger.serialize_wallet(wallet, policy()).unwrap();
        for n in 0..policy().submissions_max {
            let signature = super::super::Signature::from([90 + n as u8; 64]);
            ledger
                .reserve("first", &wallet, signature, [9; 32], 1, 100)
                .unwrap();
            assert_eq!(
                ledger.state.roundtrip_runs[&wallet.to_string()].submissions,
                n + 1,
                "each send is a submission of the run"
            );
            ledger.reconcile(signature, 1).unwrap();
        }
        let past = super::super::Signature::from([99; 64]);
        let refusal = ledger
            .reserve("first", &wallet, past, [9; 32], 1, 100)
            .expect_err("a send past the submission limit is refused");
        assert!(
            refusal.contains("submission limit reached"),
            "the refusal names the limit, not a corrupt run: {refusal}"
        );
        assert_eq!(
            ledger.state.roundtrip_runs[&wallet.to_string()].submissions,
            policy().submissions_max,
            "a refused send isn't counted"
        );
    }

    #[test]
    fn a_registration_without_a_run_ends_so_other_limits_can_register() {
        let config = super::super::tests::config();
        let wallet = Pubkey::default();
        let authority = Authority::open(config).unwrap();
        let mut ledger = authority.lock().unwrap();
        ledger.serialize_wallet(wallet, policy()).unwrap();
        let other = Policy {
            submissions_max: policy().submissions_max + 1,
            ..policy()
        };
        assert!(
            ledger.serialize_wallet(wallet, other.clone()).is_err(),
            "a registration keeps its limits"
        );
        let sequence = ledger.state.sequence;
        assert!(ledger.end_run(sequence, wallet, 0).is_err(), "unheld");
        ledger.hold(true).unwrap();
        let sequence = ledger.state.sequence;
        assert!(
            ledger.end_run(sequence, Pubkey::new_unique(), 0).is_err(),
            "neither a run nor a registration"
        );
        ledger.end_run(sequence, wallet, 0).unwrap();
        assert_eq!(ledger.state.sequence, sequence, "nothing durable changed");
        let signature = super::super::Signature::from([77; 64]);
        assert!(
            ledger
                .reserve("first", &wallet, signature, [9; 32], 1, 100)
                .is_err(),
            "an ended registration sends nothing until it registers again"
        );
        ledger.serialize_wallet(wallet, other).unwrap();
    }

    #[test]
    fn an_ended_run_lets_new_limits_start_and_keeps_its_costs() {
        let config = super::super::tests::config();
        let wallet = Pubkey::default();
        let authority = Authority::open(config.clone()).unwrap();
        let expired;
        {
            let mut ledger = authority.lock().unwrap();
            ledger.serialize_wallet(wallet, policy()).unwrap();
            let signature = super::super::Signature::from([78; 64]);
            ledger
                .reserve("first", &wallet, signature, [9; 32], 5, 100)
                .unwrap();
            expired = ledger.state.roundtrip_runs[&wallet.to_string()]
                .expires_ms()
                .unwrap()
                .expect("a policy with a window");
            let sequence = ledger.state.sequence;
            assert!(ledger.end_run(sequence, wallet, expired).is_err(), "unheld");
            ledger.hold(true).unwrap();
            let sequence = ledger.state.sequence;
            assert!(
                ledger.end_run(sequence, wallet, expired).is_err(),
                "pending"
            );
            ledger.reconcile(signature, 3).unwrap();
            let sequence = ledger.state.sequence;
            assert!(
                ledger.end_run(sequence - 1, wallet, expired).is_err(),
                "stale sequence"
            );
            assert!(
                ledger
                    .end_run(sequence, Pubkey::new_unique(), expired)
                    .is_err(),
                "no run"
            );
            assert_eq!(
                ledger.state.sequence, sequence,
                "rejected commands write nothing"
            );
            let other = Policy {
                input_atoms_max: 50,
                ..policy()
            };
            assert!(
                ledger.serialize_wallet(wallet, other.clone()).is_err(),
                "a live run keeps its limits"
            );
            ledger.end_run(sequence, wallet, expired).unwrap();
            assert!(
                !ledger
                    .state
                    .roundtrip_runs
                    .contains_key(&wallet.to_string())
            );
            assert_eq!(ledger.state.portfolio.budget().committed, 3, "costs stay");
            let after = super::super::Signature::from([79; 64]);
            assert!(
                ledger
                    .reserve("first", &wallet, after, [9; 32], 1, 100)
                    .is_err(),
                "an ended run's seat sends nothing until it registers again"
            );
            ledger.hold(false).unwrap();
            assert!(
                ledger
                    .reserve("first", &wallet, after, [9; 32], 1, 100)
                    .is_err(),
                "released or not"
            );
            ledger.hold(true).unwrap();
            ledger.serialize_wallet(wallet, other).unwrap();
        }
        drop(authority);
        let restored = Authority::open(config).unwrap();
        let ledger = restored.lock().unwrap();
        assert!(
            !ledger
                .state
                .roundtrip_runs
                .contains_key(&wallet.to_string()),
            "the end is durable"
        );
        assert_eq!(ledger.state.portfolio.budget().committed, 3);
    }
    #[test]
    fn reservation_cannot_forge_a_renewal_and_legacy_runs_still_decode() {
        let original = Run {
            policy: policy(),
            started_ms: 1000,
            submissions: 1,
            renewal: None,
        };
        let bytes = serde_json::to_vec(&original).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("renewal"));
        let restored: Run = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored.expires_ms().unwrap(), Some(1100));
        let mut forged = restored.clone();
        forged.submissions = 2;
        forged.renewal = Some(Renewal {
            started_ms: 1100,
            expires_ms: 1600,
        });
        assert!(forged.validate_successor(Some(&restored)).is_err());
        forged.submissions = 1;
        assert!(forged.validate_successor(None).is_err());
        forged.renewal = Some(Renewal {
            started_ms: 1100,
            expires_ms: 1100,
        });
        assert!(forged.validate_renewal().is_err());
    }
}
