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
        compute_unit_price_micro_lamports: Option<u64>,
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
}
