//! Inclusion policies (`docs/rfd/0013-inclusion-policies.md`): what plans
//! how each competitive send tries to land, before it is signed.
//!
//! mtx's own policy ([`DefaultPolicy`]) is always registered first. An
//! operator registers its own beside it ([`super::extensions::Extensions::inclusion`])
//! and a strategy chooses one by label in its bundle delivery
//! (`BundleDelivery::inclusion`). Whatever a policy plans, the delivery's
//! bounds admit or refuse it ([`mtx_core::inclusion::admit`]) before
//! anything is signed, and each send's fate comes back to the policy that
//! planned it ([`InclusionPolicy::observe`]).

use std::sync::Arc;

use mtx_core::{
    inclusion::{self, Candidate, DEFAULT_LABEL, Market, Outcome, POLICIES_MAX, Plan},
    roundtrip::BundleDelivery,
};

/// Plans how a send tries to land: skip it, send it plain, or tip it in
/// one auction.
///
/// Called on the desk's hot path, once per candidate, so it must return in
/// microseconds and never block: read what it learns from shared state,
/// don't fetch it. `observe` is called from the delivery task that watched
/// the send, so a policy that learns keeps its state behind a lock.
pub trait InclusionPolicy: Send + Sync + 'static {
    /// The label a strategy chooses it by, unique among a runtime's
    /// policies, 1 to [`inclusion::LABEL_BYTES_MAX`] bytes.
    fn label(&self) -> &str;

    /// What to do with `candidate` given `market`. `delivery` holds the
    /// strategy's bounds the plan will be admitted against, and its tip
    /// policies, which [`inclusion::default_plan`] applies.
    fn plan(&self, delivery: &BundleDelivery, candidate: &Candidate, market: &Market) -> Plan;

    /// What became of a send this policy planned.
    fn observe(&self, _outcome: &Outcome<'_>) {}
}

/// mtx's own policy: each auction's tip policy, applied to the first
/// leader in reach whose auction the delivery enters.
pub struct DefaultPolicy;

impl InclusionPolicy for DefaultPolicy {
    fn label(&self) -> &str {
        DEFAULT_LABEL
    }

    fn plan(&self, delivery: &BundleDelivery, candidate: &Candidate, market: &Market) -> Plan {
        inclusion::default_plan(delivery, candidate, market)
    }
}

/// A runtime's policies: mtx's first, then the operator's, in the order
/// they were registered.
#[derive(Clone)]
pub struct Policies {
    list: Arc<[Arc<dyn InclusionPolicy>]>,
}

impl Default for Policies {
    fn default() -> Self {
        Self::new(Vec::new()).expect("mtx's policy alone fits")
    }
}

/// A policy a strategy chose, and its place in the runtime's list, which
/// each send carries so its outcome finds it.
#[derive(Clone)]
pub struct Chosen {
    pub index: u8,
    pub policy: Arc<dyn InclusionPolicy>,
}

impl Policies {
    /// mtx's policy and `operator`'s. Refused past [`POLICIES_MAX`], or
    /// when two share a label or one's label is empty or too long.
    pub fn new(operator: Vec<Arc<dyn InclusionPolicy>>) -> Result<Self, String> {
        let mut list: Vec<Arc<dyn InclusionPolicy>> = Vec::with_capacity(operator.len() + 1);
        list.push(Arc::new(DefaultPolicy));
        list.extend(operator);
        if list.len() > POLICIES_MAX {
            return Err(format!(
                "at most {} operator inclusion policies",
                POLICIES_MAX - 1
            ));
        }
        for (at, policy) in list.iter().enumerate() {
            let label = policy.label();
            if label.is_empty() || label.len() > inclusion::LABEL_BYTES_MAX {
                return Err(format!(
                    "an inclusion policy's label is 1 to {} bytes: {label:?}",
                    inclusion::LABEL_BYTES_MAX
                ));
            }
            if list[..at].iter().any(|other| other.label() == label) {
                return Err(format!("two inclusion policies are labelled {label}"));
            }
        }
        assert!(u8::try_from(list.len()).is_ok(), "an index fits a byte");
        Ok(Self { list: list.into() })
    }

    /// The policy labelled `label`, mtx's own when `None`.
    pub fn choose(&self, label: Option<&str>) -> Result<Chosen, String> {
        let label = label.unwrap_or(DEFAULT_LABEL);
        let index = self
            .list
            .iter()
            .position(|policy| policy.label() == label)
            .ok_or_else(|| format!("no inclusion policy {label}"))?;
        Ok(Chosen {
            index: u8::try_from(index).expect("bounded by POLICIES_MAX"),
            policy: self.list[index].clone(),
        })
    }

    /// Hand `outcome` to the policy that planned its send, if one did: a
    /// strategy's own request learns from its sends' fates instead.
    pub fn observe(&self, outcome: &Outcome<'_>) {
        let Some(index) = outcome.sent.policy else {
            return;
        };
        let policy = self
            .list
            .get(usize::from(index))
            .expect("a send names a policy of its runtime");
        policy.observe(outcome);
    }

    /// How many the operator registered.
    pub fn operator_count(&self) -> usize {
        self.list.len() - 1
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use mtx_core::{
        inclusion::{Admitted, Landing, Origin, Sent},
        roundtrip::NonBundleLeader,
        tip::TipMarket,
    };

    use super::*;

    struct Counting {
        label: &'static str,
        landed: Mutex<u32>,
    }

    impl InclusionPolicy for Counting {
        fn label(&self) -> &str {
            self.label
        }

        fn plan(&self, _: &BundleDelivery, _: &Candidate, _: &Market) -> Plan {
            Plan::Plain
        }

        fn observe(&self, outcome: &Outcome<'_>) {
            if matches!(outcome.landing, Landing::Landed { .. }) {
                *self.landed.lock().expect("never poisoned") += 1;
            }
        }
    }

    fn counting(label: &'static str) -> Arc<Counting> {
        Arc::new(Counting {
            label,
            landed: Mutex::new(0),
        })
    }

    #[test]
    fn a_strategy_chooses_mtx_s_policy_or_an_operator_s_by_label() {
        let operator = counting("patient");
        let policies = Policies::new(vec![operator.clone()]).expect("valid");
        assert_eq!(policies.choose(None).expect("default").index, 0);
        assert_eq!(policies.choose(Some("default")).expect("default").index, 0);
        let chosen = policies.choose(Some("patient")).expect("registered");
        assert_eq!(chosen.index, 1);
        let delivery = BundleDelivery {
            jito: None,
            harmonic: None,
            otherwise: NonBundleLeader::Plain,
            blockhash: None,
            inclusion: Some("patient".into()),
        };
        let candidate = Candidate {
            origin: Origin::RoundTrip,
            surplus_units: 0,
            profit_units_min: 0,
            native_price_units_max: 1,
        };
        let market = Market {
            slot: 0,
            leaders: [None, None],
            jito_authenticated: false,
            tip: TipMarket::default(),
        };
        assert_eq!(
            chosen.policy.plan(&delivery, &candidate, &market),
            Plan::Plain
        );
        assert!(policies.choose(Some("eager")).is_err());
    }

    #[test]
    fn an_outcome_reaches_the_policy_that_planned_its_send() {
        let first = counting("first");
        let second = counting("second");
        let policies = Policies::new(vec![first.clone(), second.clone()]).expect("valid");
        let outcome = |policy| Outcome {
            strategy: "s",
            sent: Sent {
                policy: Some(policy),
                origin: Origin::Reactive,
                admitted: Admitted::Plain,
                slot: 1,
            },
            landing: Landing::Landed { slot: 2 },
            position: Some((2, 0)),
            rivals: &[],
            rivals_more: 0,
        };
        policies.observe(&outcome(2));
        policies.observe(&outcome(2));
        policies.observe(&outcome(0));
        let mut requested = outcome(1);
        requested.sent.policy = None;
        policies.observe(&requested);
        assert_eq!(*first.landed.lock().expect("never poisoned"), 0);
        assert_eq!(*second.landed.lock().expect("never poisoned"), 2);
    }

    #[test]
    fn labels_are_unique_bounded_and_the_list_is_bounded() {
        assert!(Policies::new(vec![counting("default")]).is_err());
        assert!(Policies::new(vec![counting("a"), counting("a")]).is_err());
        assert!(Policies::new(vec![counting("")]).is_err());
        let full: Vec<Arc<dyn InclusionPolicy>> = ["a", "b", "c", "d", "e", "f", "g"]
            .into_iter()
            .map(|label| counting(label) as Arc<dyn InclusionPolicy>)
            .collect();
        assert_eq!(
            Policies::new(full.clone())
                .expect("seven fit")
                .operator_count(),
            7
        );
        let mut over = full;
        over.push(counting("h"));
        assert!(Policies::new(over).is_err());
    }
}
