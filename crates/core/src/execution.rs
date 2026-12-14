//! Durable submission and finalized outcome evidence, independent of event delivery.
use serde::{Deserialize, Serialize};

/// Fits comfortably within the control socket's 1 MiB response bound.
pub const PAGE_MAX: u32 = 64;
/// Preserve common swap flows without allowing large receipts to inflate telemetry.
pub const FLOWS_MAX: usize = 8;
/// The most swaps one execution records: a round trip has two, and a
/// concentrated-liquidity swap names some fifteen accounts, so a v1
/// transaction's 64 accounts hold four at most.
pub const LEGS_MAX: usize = 4;
/// A Solana address in base58 is at most 44 characters.
const ADDRESS_CHARS_MAX: usize = 44;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Durable reservation exists. A crash may have preceded the transport call.
    Admitted,
    /// Transport accepted the signed transaction, not a confirmation of landing.
    Submitted,
    /// Transport could not establish an outcome. Reservation remains charged.
    Unconfirmed,
    Finalized,
    FinalizedFailed,
    Expired,
    /// Older fee-only records cannot establish execution success.
    SettledUnclassified,
}
impl Phase {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Finalized | Self::FinalizedFailed | Self::Expired | Self::SettledUnclassified
        )
    }
}

/// Why an execution was sent: results count trades as trading and funding
/// as capital (`crate::results`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Trade,
    /// Converting or moving a wallet's assets before it trades: capital,
    /// never profit.
    Funding,
}
impl Role {
    pub fn is_trade(&self) -> bool {
        *self == Self::Trade
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flow {
    pub asset: crate::risk::accounting::Asset,
    /// Integer native token units; native SOL includes the network fee.
    #[serde(with = "decimal")]
    pub delta: i128,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub revision: u64,
    pub signature: String,
    pub strategy: String,
    pub phase: Phase,
    /// What the execution was for: a strategy's own trade, or funding its
    /// wallet (deployment setup). Absent on records written before roles,
    /// and on trades.
    #[serde(default, skip_serializing_if = "Role::is_trade")]
    pub role: Role,
    /// Missing for reservations written by older runtimes.
    pub admitted_ms: Option<u64>,
    pub updated_ms: Option<u64>,
    pub slot: Option<u64>,
    pub fee_lamports: Option<u64>,
    /// The last block height that can include it: past it, it can't land
    /// (`crate::blockhash`). Absent when the runtime didn't know it, and on
    /// older records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_valid_block_height: Option<u64>,
    pub error: Option<String>,
    /// Why it failed, decoded from the receipt; absent for older records and
    /// failures the receipt didn't explain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Decoded>,
    pub flows: Vec<Flow>,
    /// False means consumers must not infer total profit from these flows.
    pub flows_complete: bool,
    /// The swaps it was sent to make, in order, as the host quoted them when
    /// it admitted the send: what the execution was for, whether or not it
    /// landed. Empty when the host didn't build its swaps, and on older
    /// records.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legs: Vec<Leg>,
}

/// One swap an execution was sent to make, on one pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Leg {
    pub protocol: crate::failure::Protocol,
    pub pool: String,
    pub input_mint: String,
    pub output_mint: String,
    /// Which side the swap fixes: the other is what the pool quoted.
    pub mode: Mode,
    /// Atoms paid in: exact for [`Mode::ExactIn`], quoted otherwise.
    pub input_units: u64,
    /// Atoms received: exact for [`Mode::ExactOut`], quoted otherwise.
    pub output_units: u64,
    /// Each mint's decimals, so a reader can show whole tokens. Absent on
    /// legs recorded before them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_decimals: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_decimals: Option<u8>,
}

/// Which side of a swap is fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    ExactIn,
    ExactOut,
}

impl Leg {
    pub fn validate(&self) -> Result<(), &'static str> {
        let addresses = [&self.pool, &self.input_mint, &self.output_mint];
        if addresses
            .iter()
            .any(|address| address.is_empty() || address.len() > ADDRESS_CHARS_MAX)
        {
            return Err("a leg names its pool and mints by address");
        }
        if self.input_mint == self.output_mint {
            return Err("a leg swaps one mint for another");
        }
        if self.input_units == 0 || self.output_units == 0 {
            return Err("a leg moves atoms both ways");
        }
        let decimals = [self.input_decimals, self.output_decimals];
        if decimals
            .iter()
            .flatten()
            .any(|decimals| *decimals > crate::asset::MAX_DECIMALS)
        {
            return Err("a leg's mint has at most MAX_DECIMALS decimals");
        }
        Ok(())
    }
}

/// `legs` as an execution may record them: at most [`LEGS_MAX`], each valid.
pub fn validate_legs(legs: &[Leg]) -> Result<(), &'static str> {
    if legs.len() > LEGS_MAX {
        return Err("an execution records at most LEGS_MAX legs");
    }
    legs.iter().try_for_each(Leg::validate)
}

/// A receipt's failure and, when the catalog knows its program and code,
/// what it means (`crate::failure`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decoded {
    #[serde(flatten)]
    pub failure: crate::failure::Failure,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<crate::failure::Protocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<crate::failure::Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meaning: Option<String>,
    /// The logged amount the program checked, and the limit it held it to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

impl Decoded {
    /// `failure`, read against the catalog as it stands.
    pub fn new(failure: crate::failure::Failure) -> Self {
        let explained = crate::failure::explain(&failure);
        let ordered = match (explained.and_then(|e| e.actual_is_left), failure.logged) {
            (Some(true), Some([left, right])) => (Some(left), Some(right)),
            (Some(false), Some([left, right])) => (Some(right), Some(left)),
            _ => (None, None),
        };
        Self {
            protocol: explained.map(|e| e.protocol),
            name: explained.map(|e| e.name.to_string()),
            kind: explained.map(|e| e.kind),
            meaning: explained.map(|e| e.meaning.to_string()),
            actual: ordered.0,
            limit: ordered.1,
            failure,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub records: Vec<Record>,
    pub next_revision: u64,
    pub latest_revision: u64,
    /// A consumer fell behind bounded retention, or its cursor is from another ledger.
    pub gap: bool,
}

// Decimal strings preserve integer balances in JavaScript clients.
pub(crate) mod decimal {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(value: &i128, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_string())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i128, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::failure::{Failure, Kind, Protocol, RAYDIUM_CLMM};

    fn leg() -> Leg {
        Leg {
            protocol: Protocol::RaydiumClmm,
            pool: "Pool111111111111111111111111111111111111111".into(),
            input_mint: "So11111111111111111111111111111111111111112".into(),
            output_mint: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".into(),
            mode: Mode::ExactIn,
            input_units: 12_500_000,
            output_units: 1_700_000,
            input_decimals: Some(9),
            output_decimals: Some(6),
        }
    }

    #[test]
    fn a_leg_needs_its_addresses_two_mints_and_amounts_both_ways() {
        leg().validate().unwrap();
        let same = Leg {
            output_mint: leg().input_mint,
            ..leg()
        };
        assert!(same.validate().is_err());
        assert!(
            Leg {
                pool: String::new(),
                ..leg()
            }
            .validate()
            .is_err()
        );
        assert!(
            Leg {
                pool: "x".repeat(45),
                ..leg()
            }
            .validate()
            .is_err()
        );
        assert!(
            Leg {
                output_units: 0,
                ..leg()
            }
            .validate()
            .is_err()
        );
        let too_fine = Leg {
            output_decimals: Some(crate::asset::MAX_DECIMALS + 1),
            ..leg()
        };
        assert!(too_fine.validate().is_err());
        let older = Leg {
            input_decimals: None,
            output_decimals: None,
            ..leg()
        };
        older.validate().unwrap();
        let json = serde_json::to_value(&older).unwrap();
        assert!(
            json.get("input_decimals").is_none(),
            "absent, as legs before them"
        );
        assert_eq!(serde_json::from_value::<Leg>(json).unwrap(), older);
        assert!(validate_legs(&vec![leg(); LEGS_MAX]).is_ok());
        assert!(validate_legs(&vec![leg(); LEGS_MAX + 1]).is_err());
    }

    #[test]
    fn a_leg_names_its_mode_and_protocol_in_snake_case() {
        let json = serde_json::to_value(leg()).unwrap();
        assert_eq!(json["mode"], "exact_in");
        assert_eq!(json["protocol"], "raydium_clmm");
        let back: Leg = serde_json::from_value(json).unwrap();
        assert_eq!(back, leg());
    }

    #[test]
    fn a_decoded_failure_orders_its_amounts_by_the_catalog() {
        let on = |code, logged| Failure {
            instruction: 2,
            program: Some(RAYDIUM_CLMM.into()),
            code,
            logged,
        };
        // TooLittleOutputReceived logs the output, then the minimum.
        let short = Decoded::new(on(6018, Some([24_832_414, 24_914_595])));
        assert_eq!(
            (short.actual, short.limit),
            (Some(24_832_414), Some(24_914_595))
        );
        assert_eq!(
            (short.protocol, short.kind),
            (Some(Protocol::RaydiumClmm), Some(Kind::Slippage))
        );
        // TooMuchInputPaid logs the maximum, then what the swap needed.
        let dear = Decoded::new(on(6019, Some([24_899_997, 24_955_459])));
        assert_eq!(
            (dear.actual, dear.limit),
            (Some(24_955_459), Some(24_899_997))
        );
        // An uncatalogued code keeps the raw facts and claims no meaning.
        let unknown = Decoded::new(on(1, Some([1, 2])));
        assert_eq!((unknown.name.as_deref(), unknown.actual), (None, None));
        assert_eq!(unknown.failure.logged, Some([1, 2]));
        // On the wire the raw facts sit beside the meaning; absent parts are left out.
        let line = serde_json::to_value(&short).unwrap();
        assert_eq!(line["code"], 6018);
        assert_eq!(line["name"], "TooLittleOutputReceived");
        assert!(
            serde_json::to_value(&unknown)
                .unwrap()
                .get("name")
                .is_none()
        );
        assert_eq!(serde_json::from_value::<Decoded>(line).unwrap(), short);
    }
}
