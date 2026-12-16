//! Transport observations, never proof that a transaction executed.
use serde::{Deserialize, Serialize};

/// The most routes an operator may add to a runtime (`docs/rfd/0006`): a
/// handful of relays and senders; past that, a send only costs bandwidth.
pub const OPERATOR_ROUTES_MAX: usize = 8;

/// The route a delivery attempt took.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Tpu,
    Rpc,
    IndependentRpc,
    Jito,
    /// A one-transaction bundle to Harmonic's block engine: a builder that
    /// drops a bundle whose transaction reverts, so a stale send costs nothing.
    /// A reader older than this variant fails on the line, and only runtimes
    /// with a Harmonic bundle endpoint write it.
    HarmonicBundle,
    /// A one-transaction bundle to Jito's block engine (`sendBundle`), the
    /// only route of a transaction that tips a Jito tip account: the engine
    /// lands it whole or not at all, so a lost race costs nothing. A reader
    /// older than this variant fails on the line, and only runtimes with a
    /// Jito bundle endpoint write it.
    JitoBundle,
    /// An operator's route, by its index among the operator routes (below
    /// [`OPERATOR_ROUTES_MAX`]). Its label stays in the operator's logs. A
    /// reader older than this variant fails on the line, and only runtimes
    /// with operator routes write it.
    Operator(u8),
}

crate::variants!(Transport::BUILTIN = [Tpu, Rpc, IndependentRpc, Jito, HarmonicBundle, JitoBundle] except [Operator]);

impl Transport {
    /// The name a configuration gives a built-in route, as serde writes
    /// it; `None` for an operator's route, which a configuration names by
    /// its label instead.
    pub fn builtin_name(self) -> Option<&'static str> {
        match self {
            Self::Tpu => Some("tpu"),
            Self::Rpc => Some("rpc"),
            Self::IndependentRpc => Some("independent_rpc"),
            Self::Jito => Some("jito"),
            Self::HarmonicBundle => Some("harmonic_bundle"),
            Self::JitoBundle => Some("jito_bundle"),
            Self::Operator(_) => None,
        }
    }

    /// The built-in route `name` names.
    pub fn builtin(name: &str) -> Option<Self> {
        Self::BUILTIN
            .iter()
            .copied()
            .find(|transport| transport.builtin_name() == Some(name))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttemptResult {
    Accepted,
    Rejected,
    TimedOut,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Observations {
    pub missing: u32,
    pub processed: u32,
    pub confirmed: u32,
    pub status_errors: u32,
    pub status_timeouts: u32,
    pub validity_errors: u32,
    pub invalid_blockhash: bool,
}

/// Host-measured monotonic durations. Absent phases were not instrumented.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct PipelineTiming {
    pub quote_age_us: u64,
    pub simulation_us: Option<u64>,
    pub signing_us: Option<u64>,
    pub admission_us: Option<u64>,
}

/// At most one prepared record and two records per bounded delivery attempt.
/// Signed bytes are operator evidence: consumers must protect these like logs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum Trace {
    FirstObserved {
        slot: u64,
        confirmed: bool,
        after_us: u64,
    },
    ObservationSummary {
        counts: Observations,
    },
    Prepared {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timing: Option<PipelineTiming>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        leader_context: Option<crate::leader::LeaderContext>,
        /// Latest locally observed leader-tracker slot, not an inclusion slot.
        feed_slot: Option<u64>,
        packet_base64: String,
        recent_blockhash: String,
        compute_unit_limit: Option<u32>,
        /// Legacy and v0 sends' price per unit.
        compute_unit_price_micro_lamports: Option<u64>,
        /// A v1 send's priority fee, from its config (SIMD-0385).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority_fee_lamports: Option<u64>,
        leader_fanout: u8,
        configured_identity: bool,
    },
    AttemptStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        leader_context: Option<crate::leader::LeaderContext>,
        attempt: u16,
        transport: Transport,
        feed_slot: Option<u64>,
    },
    AttemptFinished {
        attempt: u16,
        transport: Transport,
        result: AttemptResult,
        /// Bounded transport-owned diagnostic; never an RPC URL or credential.
        diagnostic: Option<String>,
        elapsed_us: u64,
    },
    /// The successful transactions that wrote this send's writable accounts
    /// after its decision and before it ran, as the host executed them.
    /// Evidence only: rivals executed before the send was registered are
    /// missed.
    Rivals {
        /// The send's own slot and index in its block, when it ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ours: Option<(u64, u32)>,
        rivals: Vec<Rival>,
        /// Rivals beyond the kept bound, counted only.
        more: u32,
    },
}

/// One transaction that wrote a send's accounts before it ([`Trace::Rivals`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rival {
    pub slot: u64,
    /// Its index in its block.
    pub index: u32,
    pub signature: String,
    pub signer: String,
    /// Fee paid, base and priority.
    pub fee_lamports: u64,
    /// Lamports moved to a Jito tip account.
    pub tip_lamports: u64,
    pub compute_units: u64,
    /// Priority per consumed compute unit, in micro-lamports.
    pub priority_micro_lamports_per_cu: u64,
    /// The signer's lamport change with fees and tips added back: positive
    /// when it came out ahead in SOL. Token gains are not counted.
    pub signer_gain_lamports: i64,
    /// How many of the send's writable accounts it wrote.
    pub accounts_shared: u32,
}

#[cfg(test)]
mod tests {
    #[test]
    fn builtin_names_resolve_to_their_routes_and_nothing_else() {
        let table = [
            ("tpu", Transport::Tpu),
            ("rpc", Transport::Rpc),
            ("independent_rpc", Transport::IndependentRpc),
            ("jito", Transport::Jito),
            ("harmonic_bundle", Transport::HarmonicBundle),
            ("jito_bundle", Transport::JitoBundle),
        ];
        for (name, transport) in table {
            assert_eq!(Transport::builtin(name), Some(transport));
        }
        for name in ["", "operator", "Tpu", "TPU", "jito-bundle"] {
            assert_eq!(Transport::builtin(name), None);
        }
    }
    use super::*;

    #[test]
    fn builtin_route_names_are_their_serde_names() {
        let mut named = 0;
        for transport in Transport::BUILTIN.iter().copied() {
            let Some(name) = transport.builtin_name() else {
                continue;
            };
            named += 1;
            assert_eq!(serde_json::to_value(transport).unwrap(), name);
            assert_eq!(Transport::builtin(name), Some(transport));
        }
        assert_eq!(named, 6);
        assert_eq!(Transport::builtin("operator"), None);
        assert_eq!(Transport::builtin("unknown"), None);
    }
}
