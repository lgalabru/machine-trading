//! Slow supervisory proposals, separate from deterministic transaction admission.
//!
//! A checked proposal is not permission to sign or send. The host must persist
//! sequence consumption before acting and retain every execution risk check.
use std::{future::Future, pin::Pin};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Implementations may use models or remote services. Invoke them off the send
/// path with an operator-defined timeout and bounded observation input.
pub trait DecisionSource<Observation>: Send + Sync {
    type Error;
    /// Allocation is confined to the slow path. A boxed future permits runtime
    /// selection of different agents without changing the admission interface.
    fn propose<'a>(
        &'a self,
        observation: &'a Observation,
    ) -> Pin<Box<dyn Future<Output = Result<Proposal, Self::Error>> + Send + 'a>>;
}

/// Opaque operator-assigned identities keep public infrastructure independent
/// of wallet addresses, strategy names and proprietary policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Target {
    Portfolio,
    Wallet(Uuid),
    Strategy(Uuid),
}

/// No arbitrary transactions, budget increases, resumes or fault resets.
/// Cancellation and reduction still require host verification of venue semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Action {
    Observe,
    Hold,
    CancelOrders,
    ReduceExposure,
}

/// Fixed-size proposal. Digests refer to bounded, separately persisted artifacts.
/// The host computes the evidence digest; model-supplied evidence is untrusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub agent_id: Uuid,
    pub sequence: u64,
    pub evidence_digest: [u8; 32],
    pub policy_revision: u64,
    pub target: Target,
    pub action: Action,
    pub issued_ms: u64,
    pub expires_ms: u64,
}

/// Explicit permissions per agent and target. Defaults authorize nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    pub observe: bool,
    pub hold: bool,
    pub cancel_orders: bool,
    pub reduce_exposure: bool,
}

/// Constructed by the trusted host, never deserialized from an agent response.
/// Keep sequence, policy and target checks serialized with durable consumption.
pub struct DecisionContext {
    pub now_ms: u64,
    pub evidence_observed_ms: u64,
    pub evidence_digest: [u8; 32],
    pub policy_revision: u64,
    pub last_sequence: u64,
}

/// Explicit temporal bounds and permissions, configured by the operator.
pub struct ProposalGate {
    pub agent_id: Uuid,
    pub target: Target,
    pub permissions: Permissions,
    pub evidence_age_ms_max: u64,
    pub proposal_lifetime_ms_max: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecisionRejection {
    InvalidLimits,
    WrongAgent,
    WrongTarget,
    Replay,
    PolicyChanged,
    EvidenceChanged,
    EvidenceStale,
    ClockRegression,
    InvalidLifetime,
    Expired,
    Forbidden,
}

/// Cannot be constructed or deserialized by a decision source. This records a
/// successful supervisory check, not verified transaction or market semantics.
#[derive(Debug)]
pub struct CheckedProposal(Proposal);

impl CheckedProposal {
    pub fn proposal(&self) -> &Proposal {
        &self.0
    }
}

impl ProposalGate {
    pub fn check(
        &self,
        proposal: Proposal,
        context: &DecisionContext,
    ) -> Result<CheckedProposal, DecisionRejection> {
        use DecisionRejection::*;
        if self.evidence_age_ms_max == 0 || self.proposal_lifetime_ms_max == 0 {
            return Err(InvalidLimits);
        }
        if proposal.agent_id != self.agent_id {
            return Err(WrongAgent);
        }
        if proposal.target != self.target {
            return Err(WrongTarget);
        }
        if proposal.sequence <= context.last_sequence {
            return Err(Replay);
        }
        if proposal.policy_revision != context.policy_revision {
            return Err(PolicyChanged);
        }
        if proposal.evidence_digest != context.evidence_digest {
            return Err(EvidenceChanged);
        }
        self.check_time(&proposal, context)?;
        let permitted = match proposal.action {
            Action::Observe => self.permissions.observe,
            Action::Hold => self.permissions.hold,
            Action::CancelOrders => self.permissions.cancel_orders,
            Action::ReduceExposure => self.permissions.reduce_exposure,
        };
        if !permitted {
            return Err(Forbidden);
        }
        assert!(proposal.sequence > context.last_sequence);
        assert!(proposal.expires_ms > context.now_ms);
        Ok(CheckedProposal(proposal))
    }

    fn check_time(
        &self,
        proposal: &Proposal,
        context: &DecisionContext,
    ) -> Result<(), DecisionRejection> {
        use DecisionRejection::*;
        let age = context
            .now_ms
            .checked_sub(context.evidence_observed_ms)
            .ok_or(ClockRegression)?;
        if age >= self.evidence_age_ms_max {
            return Err(EvidenceStale);
        }
        if proposal.issued_ms > context.now_ms {
            return Err(ClockRegression);
        }
        let lifetime = proposal
            .expires_ms
            .checked_sub(proposal.issued_ms)
            .ok_or(InvalidLifetime)?;
        if lifetime == 0 || lifetime > self.proposal_lifetime_ms_max {
            return Err(InvalidLifetime);
        }
        if context.now_ms >= proposal.expires_ms {
            return Err(Expired);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (ProposalGate, Proposal, DecisionContext) {
        let agent_id = Uuid::from_u128(1);
        let gate = ProposalGate {
            agent_id,
            target: Target::Portfolio,
            permissions: Permissions {
                observe: true,
                ..Permissions::default()
            },
            evidence_age_ms_max: 100,
            proposal_lifetime_ms_max: 50,
        };
        let proposal = Proposal {
            agent_id,
            sequence: 1,
            evidence_digest: [7; 32],
            policy_revision: 2,
            target: Target::Portfolio,
            action: Action::Observe,
            issued_ms: 100,
            expires_ms: 150,
        };
        let context = DecisionContext {
            now_ms: 100,
            evidence_observed_ms: 99,
            evidence_digest: [7; 32],
            policy_revision: 2,
            last_sequence: 0,
        };
        (gate, proposal, context)
    }

    #[test]
    fn permissions_are_explicit_and_checks_do_not_consume_state() {
        let (gate, proposal, context) = fixture();
        assert_eq!(
            *gate.check(proposal, &context).unwrap().proposal(),
            proposal
        );
        assert_eq!(context.last_sequence, 0);
        for action in [Action::Hold, Action::CancelOrders, Action::ReduceExposure] {
            assert_eq!(
                gate.check(Proposal { action, ..proposal }, &context)
                    .unwrap_err(),
                DecisionRejection::Forbidden
            );
        }
        let disabled = ProposalGate {
            permissions: Permissions::default(),
            ..gate
        };
        assert_eq!(
            disabled.check(proposal, &context).unwrap_err(),
            DecisionRejection::Forbidden
        );
    }

    #[test]
    fn identity_revision_evidence_and_replay_are_bound() {
        let (gate, proposal, context) = fixture();
        for (changed, expected) in [
            (
                Proposal {
                    agent_id: Uuid::from_u128(2),
                    ..proposal
                },
                DecisionRejection::WrongAgent,
            ),
            (
                Proposal {
                    target: Target::Strategy(Uuid::nil()),
                    ..proposal
                },
                DecisionRejection::WrongTarget,
            ),
            (
                Proposal {
                    policy_revision: 3,
                    ..proposal
                },
                DecisionRejection::PolicyChanged,
            ),
            (
                Proposal {
                    evidence_digest: [8; 32],
                    ..proposal
                },
                DecisionRejection::EvidenceChanged,
            ),
            (
                Proposal {
                    sequence: 0,
                    ..proposal
                },
                DecisionRejection::Replay,
            ),
        ] {
            assert_eq!(gate.check(changed, &context).unwrap_err(), expected);
        }
        let consumed = DecisionContext {
            last_sequence: 1,
            ..context
        };
        assert_eq!(
            gate.check(proposal, &consumed).unwrap_err(),
            DecisionRejection::Replay
        );
    }

    #[test]
    fn time_boundaries_and_overflow_fail_closed() {
        let (gate, proposal, mut context) = fixture();
        context.now_ms = 149;
        assert!(gate.check(proposal, &context).is_ok());
        context.now_ms = 150;
        assert_eq!(
            gate.check(proposal, &context).unwrap_err(),
            DecisionRejection::Expired
        );
        context.now_ms = 199;
        assert_eq!(
            gate.check(proposal, &context).unwrap_err(),
            DecisionRejection::EvidenceStale
        );
        context.now_ms = 98;
        assert_eq!(
            gate.check(proposal, &context).unwrap_err(),
            DecisionRejection::ClockRegression
        );
        context.now_ms = 100;
        for expires_ms in [0, 100, 151, u64::MAX] {
            assert_eq!(
                gate.check(
                    Proposal {
                        expires_ms,
                        ..proposal
                    },
                    &context
                )
                .unwrap_err(),
                DecisionRejection::InvalidLifetime
            );
        }
        assert_eq!(
            gate.check(
                Proposal {
                    issued_ms: 101,
                    ..proposal
                },
                &context
            )
            .unwrap_err(),
            DecisionRejection::ClockRegression
        );
        let disabled = ProposalGate {
            evidence_age_ms_max: 0,
            ..gate
        };
        assert_eq!(
            disabled.check(proposal, &context).unwrap_err(),
            DecisionRejection::InvalidLimits
        );
    }

    #[test]
    fn wire_input_rejects_unknown_actions_and_fields() {
        let (_, proposal, _) = fixture();
        let mut value = serde_json::to_value(proposal).unwrap();
        value["action"] = "RaiseBudget".into();
        assert!(serde_json::from_value::<Proposal>(value).is_err());
        let mut value = serde_json::to_value(proposal).unwrap();
        value["bypass_risk"] = true.into();
        assert!(serde_json::from_value::<Proposal>(value).is_err());
    }
}
