//! What a session's transaction layer reports: each slot's block in order,
//! what became of each of the bot's sends, and what it paid. The blocks are
//! in the session report, so a replay compares ordering too.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{RouteKind, fees::FeeLedger};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TxLayerReport {
    pub calibration: String,
    /// The slots where something landed or was refused, or the leader
    /// skipped, in order.
    pub blocks: Vec<BlockRecord>,
    /// Each of the bot's entries, in the order sent.
    pub sends: Vec<SendRecord>,
    pub fees: FeeLedger,
    /// Entries still pending when the session ended: they never landed.
    pub pending_at_end: usize,
    /// What became of the actors' sends, by sender: each competed in the
    /// same blocks as the bot's (see `specs/reference/tx-layer.md`, "Actors'
    /// sends"). Empty where no actor sends through the layer.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub senders: BTreeMap<String, SenderRecord>,
}

/// One actor's sends, counted by what became of them, and what its landed
/// transactions paid, in lamports.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SenderRecord {
    pub sends: u64,
    /// Landed and ran, landed and failed (paying its fee), failed without
    /// running, expired, or still pending at the end.
    pub landed: u64,
    pub failed_on_chain: u64,
    pub refused: u64,
    pub expired: u64,
    pub pending: u64,
    pub fees: u64,
    pub tips: u64,
}

/// One slot's block.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BlockRecord {
    /// Slots from the session's start.
    pub at: u64,
    pub regime: String,
    /// What the block cleared at, in micro-lamports per compute unit.
    pub price: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub jito: bool,
    /// What landed, in order.
    pub landed: Vec<Landed>,
    /// Bundles refused or not committed, with why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<Refused>,
}

/// One transaction of a block.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Landed {
    pub sender: String,
    /// Lamports: its fee and tip; its requested compute units.
    pub fee: u64,
    pub tip: u64,
    pub cu: u64,
    pub ok: bool,
    /// Which bundle of the block it belongs to, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Refused {
    pub sender: String,
    pub reason: String,
}

/// Terminal or pending state of a transaction-layer send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendRecordState {
    Landed,
    Failed,
    Expired,
    Lost,
    Pending,
    Merged,
}

impl SendRecordState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Landed => "landed",
            Self::Failed => "failed",
            Self::Expired => "expired",
            Self::Lost => "lost",
            Self::Pending => "pending",
            Self::Merged => "merged",
        }
    }
}

/// One of the bot's entries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SendRecord {
    /// The step it was sent in, and its sequence in the step.
    pub step: u64,
    pub seq: u64,
    pub route: RouteKind,
    pub transactions: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bundle: bool,
    /// `landed`, `failed`, `expired`, `lost`, `pending`, or `merged` (signed
    /// again into another of its sends).
    pub state: SendRecordState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    pub fee: u64,
    pub tip: u64,
    pub attempts: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub resigned: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_states_preserve_wire_values_and_reject_unknown_states() {
        for state in [
            SendRecordState::Landed,
            SendRecordState::Failed,
            SendRecordState::Expired,
            SendRecordState::Lost,
            SendRecordState::Pending,
            SendRecordState::Merged,
        ] {
            let json = serde_json::to_string(&state).unwrap();
            assert_eq!(json, format!("\"{}\"", state.as_str()));
            assert_eq!(
                serde_json::from_str::<SendRecordState>(&json).unwrap(),
                state
            );
        }
        assert!(serde_json::from_str::<SendRecordState>("\"executed\"").is_err());
    }

    /// A grade's report reads back (see [`crate::grade::rescore`]), fields
    /// it leaves out included.
    #[test]
    fn the_report_reads_back_what_it_wrote() {
        let report = TxLayerReport {
            calibration: "fixture".into(),
            blocks: vec![BlockRecord {
                at: 3,
                regime: "calm".into(),
                price: 0,
                skipped: false,
                jito: false,
                landed: vec![Landed {
                    sender: "bot".into(),
                    fee: 5_000,
                    tip: 0,
                    cu: 10_000,
                    ok: true,
                    bundle: None,
                }],
                refused: Vec::new(),
            }],
            sends: vec![SendRecord {
                step: 1,
                seq: 0,
                route: RouteKind::Rpc,
                transactions: 1,
                bundle: false,
                state: SendRecordState::Landed,
                at: Some(3),
                fee: 5_000,
                tip: 0,
                attempts: 1,
                resigned: 0,
                reason: None,
            }],
            fees: FeeLedger::default(),
            pending_at_end: 0,
            senders: BTreeMap::new(),
        };
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("refused") && !json.contains("resigned"));
        assert!(!json.contains("senders"), "no actor sent");
        assert_eq!(
            serde_json::from_str::<TxLayerReport>(&json).unwrap(),
            report
        );
    }
}
