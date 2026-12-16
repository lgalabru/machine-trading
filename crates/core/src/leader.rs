//! Leader identity is observed evidence, not proof of a validator's scheduler.
use serde::{Deserialize, Serialize};

/// Registry from Agave `version/src/client_ids.rs` at the revision below.
/// Unknown and unreported identities never inherit another client's policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Client {
    SolanaLabs,
    JitoLabs,
    Frankendancer,
    Agave,
    AgavePaladin,
    Firedancer,
    AgaveBam,
    Sig,
    Rakurai,
    HarmonicFiredancer,
    HarmonicAgave,
    HarmonicFrankendancer,
    FireBAM,
    Raiku,
    Unknown,
}

crate::variants!(
    Client::ALL = [
        SolanaLabs,
        JitoLabs,
        Frankendancer,
        Agave,
        AgavePaladin,
        Firedancer,
        AgaveBam,
        Sig,
        Rakurai,
        HarmonicFiredancer,
        HarmonicAgave,
        HarmonicFrankendancer,
        FireBAM,
        Raiku,
        Unknown
    ]
);

impl Client {
    /// The client's entry in Agave's registry: its id, and the name a node
    /// reports. One exhaustive match, so both lookups below agree.
    pub fn registry(self) -> Option<(u16, &'static str)> {
        match self {
            Self::SolanaLabs => Some((0, "SolanaLabs")),
            Self::JitoLabs => Some((1, "JitoLabs")),
            Self::Frankendancer => Some((2, "Frankendancer")),
            Self::Agave => Some((3, "Agave")),
            Self::AgavePaladin => Some((4, "AgavePaladin")),
            Self::Firedancer => Some((5, "Firedancer")),
            Self::AgaveBam => Some((6, "AgaveBam")),
            Self::Sig => Some((7, "Sig")),
            Self::Rakurai => Some((8, "Rakurai")),
            Self::HarmonicFiredancer => Some((9, "HarmonicFiredancer")),
            Self::HarmonicAgave => Some((10, "HarmonicAgave")),
            Self::HarmonicFrankendancer => Some((11, "HarmonicFrankendancer")),
            Self::FireBAM => Some((12, "FireBAM")),
            Self::Raiku => Some((13, "Raiku")),
            Self::Unknown => None,
        }
    }

    pub fn from_reported(value: &str) -> Self {
        Self::find(|(_, name)| name == value)
    }

    pub fn from_id(value: u16) -> Self {
        Self::find(|(id, _)| id == value)
    }

    fn find(matches: impl Fn((u16, &'static str)) -> bool) -> Self {
        Self::ALL
            .iter()
            .copied()
            .find(|client| client.registry().is_some_and(&matches))
            .unwrap_or(Self::Unknown)
    }
}

/// How a leader takes in transactions, which decides the route that reaches
/// it. From the clients' public code: a Jito validator advertises its relayer
/// and drops packets sent to its own TPU, a BAM one its BAM node, and a
/// Harmonic one executes the blocks Harmonic's builder streams to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ingress {
    /// Its own TPU, scheduled by fee per unit of cost.
    Native,
    /// Jito's relayer in front of the TPU; bundles through the block engine.
    Jito,
    /// A BAM node in front of the TPU, auctioning by fee and tip per unit.
    Bam,
    /// Harmonic's relayer and builder: batches ordered by priority fee.
    Harmonic,
    /// A client this registry doesn't know: no route is assumed for it.
    Unknown,
}

impl Ingress {
    /// Whether a leader behind this ingress takes Jito block-engine bundles
    /// from this sender. A Jito relayer's does. A BAM node's sequences Jito
    /// bundles, but takes them only from a whitelisted block-engine access
    /// key (or its own allowlisted Direct Bundle Ingest), so it counts only
    /// when the sender is `authenticated` (`docs.bam.dev`, Direct Bundle
    /// Ingest). A native TPU, Harmonic's builder and a client nobody
    /// classified don't.
    pub const fn takes_jito_bundles(self, authenticated: bool) -> bool {
        match self {
            Self::Jito => true,
            Self::Bam => authenticated,
            Self::Native | Self::Harmonic | Self::Unknown => false,
        }
    }

    /// Whether a leader behind this ingress takes Harmonic block-engine
    /// bundles: Harmonic's builder does, and only it.
    pub const fn takes_harmonic_bundles(self) -> bool {
        match self {
            Self::Harmonic => true,
            Self::Jito | Self::Bam | Self::Native | Self::Unknown => false,
        }
    }
}

impl Client {
    pub const fn ingress(self) -> Ingress {
        match self {
            Self::SolanaLabs
            | Self::Frankendancer
            | Self::Agave
            | Self::AgavePaladin
            | Self::Firedancer
            | Self::Sig
            | Self::Rakurai
            | Self::Raiku => Ingress::Native,
            Self::JitoLabs => Ingress::Jito,
            Self::AgaveBam | Self::FireBAM => Ingress::Bam,
            Self::HarmonicFiredancer | Self::HarmonicAgave | Self::HarmonicFrankendancer => {
                Ingress::Harmonic
            }
            Self::Unknown => Ingress::Unknown,
        }
    }
}

impl LeaderContext {
    /// The leader producing `slot`, as the schedule observed it.
    pub fn leader_at(&self, slot: u64) -> Option<&LeaderWindow> {
        self.leaders
            .iter()
            .find(|window| (window.first_slot..=window.last_slot).contains(&slot))
    }

    /// The ingress of the leader producing `slot`: none when the schedule
    /// doesn't place it or its client went unreported.
    pub fn ingress_at(&self, slot: u64) -> Option<Ingress> {
        Some(self.leader_at(slot)?.client.as_ref()?.client.ingress())
    }
}

pub const AGAVE_REVISION: &str = "67e3306a9456589499fb6f2f99c26e5c128fcb3a";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientObservation {
    pub client: Client,
    /// Retain unrecognized names for future classification, without guessing.
    pub reported_client: Option<String>,
    pub version: Option<String>,
    pub feature_set: Option<u32>,
    pub observed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaderWindow {
    /// Bounds within the observed schedule, not necessarily a full leader window.
    pub first_slot: u64,
    pub last_slot: u64,
    pub identity: String,
    pub client: Option<ClientObservation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaderContext {
    pub schedule_observed_ms: u64,
    pub feed_slot: u64,
    /// Intended leaders from the schedule, never acknowledgments from peers.
    pub leaders: Vec<LeaderWindow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scheduler {
    Unknown,
    AgaveCentral,
    FiredancerPack,
    HarmonicSalsa(SalsaStrategy),
    JitoCentral,
    JitoBundle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ordering {
    Unknown,
    RewardPerCostThenArrival,
    RewardCostRatio,
    /// The remote block engine supplies task order; local fee scoring is insufficient.
    ExternalBlockEngine,
    /// Local bundle deque order, after external auction selection.
    ReceivedBundleOrder,
}

/// Configured Salsa block-builder strategy, not inferred from gossip or version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SalsaStrategy {
    Fifo,
    Fba,
    Mrev,
}

/// Source-defined stage thresholds, not observed wall-clock delivery guarantees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotStages {
    pub block_wait_end_percent: u8,
    pub vote_stage_start_percent: u8,
    pub pre_leader_hold_slots: u64,
}

/// Source revision and scheduler configuration require evidence beyond gossip.
/// The runtime never fabricates these fields from a reported client/version.
pub struct BehaviorEvidence<'a> {
    pub client: Client,
    pub version: Option<&'a str>,
    pub feature_set: Option<u32>,
    pub source_revision: Option<&'a str>,
    pub scheduler: Scheduler,
}

#[derive(Debug, Clone, Copy)]
pub struct PriorityInputs {
    pub validator_reward_lamports: u64,
    pub transaction_cost: u64,
}

/// Operator implementations can add source-reviewed, version-specific models.
/// Unknown behavior is the safe default, not FIFO or highest-fee-first.
pub trait ClientBehavior: Send + Sync {
    fn slot_stages(&self, _evidence: &BehaviorEvidence<'_>) -> Option<SlotStages> {
        None
    }

    /// Compare queue priority only, not final block order or admission eligibility.
    fn compare_priority(
        &self,
        evidence: &BehaviorEvidence<'_>,
        left: PriorityInputs,
        right: PriorityInputs,
    ) -> Option<std::cmp::Ordering> {
        let left = self.priority_score(
            evidence,
            left.validator_reward_lamports,
            left.transaction_cost,
        )?;
        let right = self.priority_score(
            evidence,
            right.validator_reward_lamports,
            right.transaction_cost,
        )?;
        Some(left.cmp(&right))
    }

    fn ordering(&self, _evidence: &BehaviorEvidence<'_>) -> Ordering {
        Ordering::Unknown
    }

    /// Caller supplies bank-derived validator reward and full transaction cost,
    /// not the raw CU price or observed compute consumption alone.
    fn priority_score(
        &self,
        _evidence: &BehaviorEvidence<'_>,
        _validator_reward_lamports: u64,
        _transaction_cost: u64,
    ) -> Option<u64> {
        None
    }
}

#[derive(Debug, Default)]
pub struct GenericClientBehavior;
impl ClientBehavior for GenericClientBehavior {}

/// Exact source model, not an assertion about any remotely observed validator.
/// Agave `core/src/transaction_priority.rs` and
/// `core/src/banking_stage/transaction_scheduler/transaction_priority_id.rs`.
#[derive(Debug, Default)]
pub struct AgaveCentralBehavior;
impl ClientBehavior for AgaveCentralBehavior {
    fn ordering(&self, evidence: &BehaviorEvidence<'_>) -> Ordering {
        if evidence.client == Client::Agave
            && evidence.source_revision == Some(AGAVE_REVISION)
            && evidence.scheduler == Scheduler::AgaveCentral
        {
            Ordering::RewardPerCostThenArrival
        } else {
            Ordering::Unknown
        }
    }

    fn priority_score(
        &self,
        evidence: &BehaviorEvidence<'_>,
        validator_reward_lamports: u64,
        transaction_cost: u64,
    ) -> Option<u64> {
        if self.ordering(evidence) == Ordering::Unknown {
            return None;
        }
        Some(reward_per_cost_score(
            validator_reward_lamports,
            transaction_cost,
        ))
    }
}

/// Reviewed Jito source. The client label does not identify the active path.
pub const JITO_REVISION: &str = "411c96d44b1914b1aac7d5ab853ff34591ad8fb3";

#[derive(Debug, Default)]
pub struct JitoBehavior;
impl ClientBehavior for JitoBehavior {
    fn ordering(&self, evidence: &BehaviorEvidence<'_>) -> Ordering {
        if evidence.client != Client::JitoLabs || evidence.source_revision != Some(JITO_REVISION) {
            return Ordering::Unknown;
        }
        match evidence.scheduler {
            Scheduler::JitoCentral => Ordering::RewardPerCostThenArrival,
            Scheduler::JitoBundle => Ordering::ReceivedBundleOrder,
            // A reported Jito identity does not prove which scheduler is active.
            Scheduler::Unknown
            | Scheduler::AgaveCentral
            | Scheduler::FiredancerPack
            | Scheduler::HarmonicSalsa(_) => Ordering::Unknown,
        }
    }

    fn priority_score(
        &self,
        evidence: &BehaviorEvidence<'_>,
        validator_reward_lamports: u64,
        transaction_cost: u64,
    ) -> Option<u64> {
        if self.ordering(evidence) != Ordering::RewardPerCostThenArrival {
            return None;
        }
        Some(reward_per_cost_score(
            validator_reward_lamports,
            transaction_cost,
        ))
    }
}

// Both pinned implementations use this exact saturating integer expression.
// Bank reward excludes burned fees; cost includes more than consumed compute.
fn reward_per_cost_score(validator_reward_lamports: u64, transaction_cost: u64) -> u64 {
    validator_reward_lamports
        .saturating_mul(1_000_000)
        .saturating_div(transaction_cost.saturating_add(1))
}

/// Exact normal-pack comparator from `src/disco/pack/fd_pack.c::COMPARE_WORSE`.
/// Bundle reprioritization, lock conflicts and capacity are separate constraints.
pub const FIREDANCER_REVISION: &str = "439e17fb7e7f3a3cce897534fd12e34a537c9f2d";
#[derive(Debug, Default)]
pub struct FiredancerPackBehavior;
impl ClientBehavior for FiredancerPackBehavior {
    fn ordering(&self, evidence: &BehaviorEvidence<'_>) -> Ordering {
        if matches!(evidence.client, Client::Firedancer | Client::Frankendancer)
            && evidence.source_revision == Some(FIREDANCER_REVISION)
            && evidence.scheduler == Scheduler::FiredancerPack
        {
            Ordering::RewardCostRatio
        } else {
            Ordering::Unknown
        }
    }

    fn compare_priority(
        &self,
        evidence: &BehaviorEvidence<'_>,
        left: PriorityInputs,
        right: PriorityInputs,
    ) -> Option<std::cmp::Ordering> {
        if self.ordering(evidence) == Ordering::Unknown {
            return None;
        }
        // The upstream queue stores rewards and compute_est as uint. Outside this
        // domain, inventing a wider or saturated comparator would change its model.
        for input in [left, right] {
            if input.validator_reward_lamports > u64::from(u32::MAX)
                || input.transaction_cost == 0
                || input.transaction_cost > u64::from(u32::MAX)
            {
                return None;
            }
        }
        let left_cross = left
            .validator_reward_lamports
            .checked_mul(right.transaction_cost)
            .expect("u32 product fits u64");
        let right_cross = right
            .validator_reward_lamports
            .checked_mul(left.transaction_cost)
            .expect("u32 product fits u64");
        Some(left_cross.cmp(&right_cross))
    }
}

/// Salsa reports HarmonicAgave. Its external block engine receives the selected
/// strategy; that service's auction implementation is not present in this source.
pub const SALSA_REVISION: &str = "07ca7751e83fb3c5c01aebafae5539cfb723ccf3";

#[derive(Debug, Default)]
pub struct SalsaBehavior;
impl ClientBehavior for SalsaBehavior {
    fn ordering(&self, evidence: &BehaviorEvidence<'_>) -> Ordering {
        if evidence.client == Client::HarmonicAgave
            && evidence.source_revision == Some(SALSA_REVISION)
            && matches!(evidence.scheduler, Scheduler::HarmonicSalsa(_))
        {
            Ordering::ExternalBlockEngine
        } else {
            Ordering::Unknown
        }
    }

    fn slot_stages(&self, evidence: &BehaviorEvidence<'_>) -> Option<SlotStages> {
        if self.ordering(evidence) == Ordering::Unknown {
            return None;
        }
        // harmonic-scheduler/src/validator/scheduler.rs at SALSA_REVISION.
        // Missing a block before 75% selects fallback, not the normal block path.
        Some(SlotStages {
            block_wait_end_percent: 75,
            vote_stage_start_percent: 94,
            pre_leader_hold_slots: 2,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_client_has_one_ingress_and_unknowns_assume_none() {
        assert_eq!(Client::from_id(3).ingress(), Ingress::Native);
        assert_eq!(Client::from_id(5).ingress(), Ingress::Native);
        assert_eq!(Client::from_id(1).ingress(), Ingress::Jito);
        assert_eq!(Client::from_id(6).ingress(), Ingress::Bam);
        assert_eq!(Client::from_id(12).ingress(), Ingress::Bam);
        // A Jito bundle for a Jito relayer, and for BAM only with a
        // whitelisted block-engine key; a Harmonic bundle for Harmonic's.
        for ingress in [
            Ingress::Native,
            Ingress::Jito,
            Ingress::Bam,
            Ingress::Harmonic,
            Ingress::Unknown,
        ] {
            assert_eq!(ingress.takes_jito_bundles(false), ingress == Ingress::Jito);
            assert_eq!(
                ingress.takes_jito_bundles(true),
                matches!(ingress, Ingress::Jito | Ingress::Bam)
            );
            assert_eq!(
                ingress.takes_harmonic_bundles(),
                ingress == Ingress::Harmonic
            );
        }
        for harmonic in [9, 10, 11] {
            assert_eq!(Client::from_id(harmonic).ingress(), Ingress::Harmonic);
        }
        assert_eq!(Client::from_id(999).ingress(), Ingress::Unknown);
        assert_eq!(
            serde_json::to_string(&Ingress::Harmonic).unwrap(),
            "\"harmonic\""
        );
    }

    #[test]
    fn the_leader_at_a_slot_is_the_window_that_holds_it() {
        let window = |first, last, identity: &str| LeaderWindow {
            first_slot: first,
            last_slot: last,
            identity: identity.into(),
            client: None,
        };
        let context = LeaderContext {
            schedule_observed_ms: 0,
            feed_slot: 10,
            leaders: vec![window(8, 11, "a"), window(12, 15, "b")],
        };
        assert_eq!(
            context.leader_at(11).map(|w| w.identity.as_str()),
            Some("a")
        );
        assert_eq!(
            context.leader_at(12).map(|w| w.identity.as_str()),
            Some("b")
        );
        assert!(
            context.leader_at(16).is_none(),
            "outside the observed schedule: no leader is guessed"
        );
    }

    #[test]
    fn jito_keeps_bundle_auctions_separate_from_normal_priority() {
        let model = JitoBehavior;
        let mut evidence = BehaviorEvidence {
            client: Client::JitoLabs,
            version: None,
            feature_set: None,
            source_revision: Some(JITO_REVISION),
            scheduler: Scheduler::JitoCentral,
        };
        assert_eq!(
            model.ordering(&evidence),
            Ordering::RewardPerCostThenArrival
        );
        for (reward, cost, expected) in [
            (5_000, 199_999, 25_000),
            (0, 0, 0),
            (1, 0, 1_000_000),
            (u64::MAX, 0, u64::MAX),
            (u64::MAX, u64::MAX, 1),
            (1, u64::MAX, 0),
        ] {
            assert_eq!(
                model.priority_score(&evidence, reward, cost),
                Some(expected)
            );
        }
        evidence.scheduler = Scheduler::JitoBundle;
        assert_eq!(model.ordering(&evidence), Ordering::ReceivedBundleOrder);
        assert_eq!(model.priority_score(&evidence, 100_000, 200_000), None);
        let input = PriorityInputs {
            validator_reward_lamports: 1,
            transaction_cost: 1,
        };
        assert_eq!(model.compare_priority(&evidence, input, input), None);
        for scheduler in [
            Scheduler::Unknown,
            Scheduler::AgaveCentral,
            Scheduler::FiredancerPack,
        ] {
            evidence.scheduler = scheduler;
            assert_eq!(model.ordering(&evidence), Ordering::Unknown);
            assert_eq!(model.priority_score(&evidence, 5_000, 200_000), None);
        }
        evidence.scheduler = Scheduler::JitoCentral;
        evidence.source_revision = None;
        assert_eq!(model.ordering(&evidence), Ordering::Unknown);
        evidence.source_revision = Some(AGAVE_REVISION);
        assert_eq!(model.ordering(&evidence), Ordering::Unknown);
        evidence.source_revision = Some(JITO_REVISION);
        evidence.client = Client::Agave;
        assert_eq!(model.ordering(&evidence), Ordering::Unknown);
    }

    #[test]
    fn salsa_requires_exact_source_and_explicit_configuration() {
        let model = SalsaBehavior;
        let mut evidence = BehaviorEvidence {
            client: Client::HarmonicAgave,
            version: Some("4.5.0-alpha.2"),
            feature_set: None,
            source_revision: Some(SALSA_REVISION),
            scheduler: Scheduler::Unknown,
        };
        assert_eq!(model.ordering(&evidence), Ordering::Unknown);
        assert_eq!(model.slot_stages(&evidence), None);
        for strategy in [SalsaStrategy::Fifo, SalsaStrategy::Fba, SalsaStrategy::Mrev] {
            evidence.scheduler = Scheduler::HarmonicSalsa(strategy);
            assert_eq!(model.ordering(&evidence), Ordering::ExternalBlockEngine);
            assert_eq!(model.priority_score(&evidence, 5_003, 200_000), None);
            assert_eq!(
                model.slot_stages(&evidence),
                Some(SlotStages {
                    block_wait_end_percent: 75,
                    vote_stage_start_percent: 94,
                    pre_leader_hold_slots: 2,
                })
            );
            let wire = serde_json::to_string(&evidence.scheduler).expect("serialize scheduler");
            assert_eq!(
                serde_json::from_str::<Scheduler>(&wire).expect("parse scheduler"),
                evidence.scheduler
            );
        }
        evidence.source_revision = Some(AGAVE_REVISION);
        assert_eq!(model.ordering(&evidence), Ordering::Unknown);
        assert_eq!(model.slot_stages(&evidence), None);
        evidence.source_revision = Some(SALSA_REVISION);
        evidence.client = Client::HarmonicFiredancer;
        assert_eq!(model.ordering(&evidence), Ordering::Unknown);
        assert_eq!(model.slot_stages(&evidence), None);
    }

    #[test]
    fn registry_retains_distinct_harmonic_variants_and_unknowns() {
        let names = [
            "SolanaLabs",
            "JitoLabs",
            "Frankendancer",
            "Agave",
            "AgavePaladin",
            "Firedancer",
            "AgaveBam",
            "Sig",
            "Rakurai",
            "HarmonicFiredancer",
            "HarmonicAgave",
            "HarmonicFrankendancer",
            "FireBAM",
            "Raiku",
        ];
        for (id, name) in names.iter().enumerate() {
            assert_eq!(Client::from_id(id as u16), Client::from_reported(name));
            assert_ne!(Client::from_reported(name), Client::Unknown);
        }
        assert_eq!(Client::from_id(u16::MAX), Client::Unknown);
        assert_eq!(Client::from_reported("Unknown"), Client::Unknown);
        // Every client but Unknown has one distinct registry entry.
        let entries: Vec<_> = Client::ALL
            .iter()
            .copied()
            .filter_map(Client::registry)
            .collect();
        assert_eq!(entries.len(), names.len());
        assert_eq!(Client::ALL.len(), names.len() + 1);
        assert_eq!(Client::from_reported("Agave-next"), Client::Unknown);
        assert_eq!(Client::from_reported(""), Client::Unknown);
    }

    #[test]
    fn reported_family_is_not_scheduler_evidence() {
        let mut evidence = BehaviorEvidence {
            client: Client::Agave,
            version: Some("4.5.0-alpha.2"),
            feature_set: None,
            source_revision: None,
            scheduler: Scheduler::Unknown,
        };
        assert_eq!(
            AgaveCentralBehavior.priority_score(&evidence, 5000, 200000),
            None
        );
        evidence.source_revision = Some(AGAVE_REVISION);
        assert_eq!(AgaveCentralBehavior.ordering(&evidence), Ordering::Unknown);
        evidence.scheduler = Scheduler::AgaveCentral;
        assert_eq!(
            AgaveCentralBehavior.priority_score(&evidence, 5000, 200000),
            Some(24999)
        );
        assert_eq!(
            GenericClientBehavior.priority_score(&evidence, 5000, 200000),
            None
        );
        assert_eq!(
            AgaveCentralBehavior.priority_score(&evidence, u64::MAX, u64::MAX),
            Some(1)
        );
        evidence.client = Client::HarmonicAgave;
        assert_eq!(AgaveCentralBehavior.ordering(&evidence), Ordering::Unknown);
    }
    #[test]
    fn firedancer_ratio_comparison_has_no_integer_score_quantization() {
        let evidence = BehaviorEvidence {
            client: Client::Firedancer,
            version: None,
            feature_set: None,
            source_revision: Some(FIREDANCER_REVISION),
            scheduler: Scheduler::FiredancerPack,
        };
        let left = PriorityInputs {
            validator_reward_lamports: 1,
            transaction_cost: 3_000_000,
        };
        let right = PriorityInputs {
            validator_reward_lamports: 1,
            transaction_cost: 4_000_000,
        };
        assert_eq!(
            FiredancerPackBehavior.compare_priority(&evidence, left, right),
            Some(std::cmp::Ordering::Greater)
        );
        assert_eq!(
            FiredancerPackBehavior.compare_priority(&evidence, left, left),
            Some(std::cmp::Ordering::Equal)
        );
        assert_eq!(
            FiredancerPackBehavior.compare_priority(
                &evidence,
                left,
                PriorityInputs {
                    transaction_cost: 0,
                    ..right
                }
            ),
            None
        );
        assert_eq!(
            FiredancerPackBehavior.compare_priority(
                &evidence,
                left,
                PriorityInputs {
                    validator_reward_lamports: u64::MAX,
                    ..right
                }
            ),
            None
        );
        assert_eq!(
            FiredancerPackBehavior.priority_score(&evidence, 1, 3_000_000),
            None
        );
    }
    #[test]
    fn largest_leader_context_fits_the_existing_trace_record_limit() {
        let leaders = (0..8)
            .map(|index| LeaderWindow {
                first_slot: u64::MAX - index,
                last_slot: u64::MAX - index,
                identity: "A".repeat(44),
                client: Some(ClientObservation {
                    client: Client::Unknown,
                    reported_client: Some("\\".repeat(128)),
                    version: Some("\\".repeat(128)),
                    feature_set: Some(u32::MAX),
                    observed_ms: u64::MAX,
                }),
            })
            .collect();
        let trace = crate::delivery::Trace::Prepared {
            timing: None,
            leader_context: Some(LeaderContext {
                schedule_observed_ms: u64::MAX,
                feed_slot: u64::MAX,
                leaders,
            }),
            feed_slot: Some(u64::MAX),
            packet_base64: "A".repeat(1644),
            recent_blockhash: "A".repeat(44),
            compute_unit_limit: Some(u32::MAX),
            compute_unit_price_micro_lamports: Some(u64::MAX),
            priority_fee_lamports: Some(u64::MAX),
            leader_fanout: 8,
            configured_identity: true,
        };
        let encoded = serde_json::to_vec(&trace).unwrap();
        assert!(encoded.len() <= 8192, "trace bytes {}", encoded.len());
        assert_eq!(
            serde_json::from_slice::<crate::delivery::Trace>(&encoded).unwrap(),
            trace
        );
    }
}
