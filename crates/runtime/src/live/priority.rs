//! Bounded background fee observations; caller-supplied caps remain authoritative.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde::Deserialize;
use solana_pubkey::Pubkey;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(deserialize_with = "deserialize_accounts")]
    pub writable_accounts: Vec<Pubkey>,
    /// The percentile of `getRecentPrioritizationFees` samples to bid. Each
    /// sample is a slot's *lowest* fee among landed transactions locking these
    /// accounts, so even a high percentile reads below what contested
    /// transactions pay: the floor below is the operator's bid.
    pub percentile: u8,
    /// The least the bid may be, micro-lamports per compute unit, whatever
    /// the samples say. Still capped by `priority_fee_lamports_max`.
    #[serde(default)]
    pub compute_unit_price_floor_micro_lamports: u64,
    pub priority_fee_lamports_max: u64,
    /// Conservative settlement units per native token. Required for economic caps.
    pub native_price_settlement_units_max: u64,
    pub base_fee_lamports_max: u64,
}

fn deserialize_accounts<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Pubkey>, D::Error> {
    struct Accounts;
    impl<'de> serde::de::Visitor<'de> for Accounts {
        type Value = Vec<Pubkey>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("at most 128 base58 account keys")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Self::Value, A::Error> {
            let mut accounts = Vec::new();
            while let Some(value) = sequence.next_element::<String>()? {
                if accounts.len() == 128 || value.len() > 44 {
                    return Err(serde::de::Error::custom("fee account bounds exceeded"));
                }
                let key = value
                    .parse()
                    .map_err(|_| serde::de::Error::custom("invalid fee account"))?;
                if accounts.contains(&key) {
                    return Err(serde::de::Error::custom("duplicate fee account"));
                }
                accounts.push(key);
            }
            Ok(accounts)
        }
    }
    deserializer.deserialize_seq(Accounts)
}

impl Config {
    pub fn validate(&self) -> Result<(), String> {
        if self.writable_accounts.is_empty()
            || self.writable_accounts.len() > 128
            || self.percentile > 100
            || self.priority_fee_lamports_max == 0
            || self.native_price_settlement_units_max == 0
            || self.base_fee_lamports_max == 0
        {
            return Err("invalid priority fee observation or budget bounds".into());
        }
        self.base_fee_lamports_max
            .checked_add(self.priority_fee_lamports_max)
            .ok_or("priority budget overflow")?;
        Ok(())
    }
    pub fn check_cost(&self, settlement_cost_max: u64) -> Result<(), String> {
        self.validate()?;
        let native = self.base_fee_lamports_max + self.priority_fee_lamports_max;
        let cost = (u128::from(native) * u128::from(self.native_price_settlement_units_max))
            .div_ceil(1_000_000_000);
        if cost > u128::from(settlement_cost_max) {
            return Err("priority budget exceeds round-trip cost allowance".into());
        }
        Ok(())
    }
}

pub struct Prices {
    pub config: Config,
    latest: Mutex<Option<(Instant, u64)>>,
}

impl Prices {
    pub fn start(
        config: Config,
        rpc_url: &str,
        cancel: CancellationToken,
        feed_slot: Arc<AtomicU64>,
    ) -> Result<Arc<Self>, String> {
        config.validate()?;
        let prices = Arc::new(Self {
            config,
            latest: Mutex::new(None),
        });
        let task = prices.clone();
        let rpc = super::leaders::rpc::Reader::new(rpc_url)?;
        tokio::spawn(async move {
            // One poll per second, independent of strategy evaluations and sends.
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! { biased;
                    () = cancel.cancelled() => return,
                    _ = interval.tick() => {}
                }
                let request = rpc.priority_fees(&task.config.writable_accounts);
                let result = tokio::select! { biased;
                    () = cancel.cancelled() => return,
                    result = tokio::time::timeout(Duration::from_millis(800), request) => result,
                };
                let value = match result {
                    Ok(Ok(samples))
                        if !samples.is_empty()
                            && samples.len() <= 150
                            && samples.iter().map(|sample| sample.slot).max().is_some_and(
                                |slot| {
                                    slot > 0
                                        && slot.abs_diff(feed_slot.load(Ordering::Relaxed)) <= 150
                                },
                            ) =>
                    {
                        let mut values: Vec<u64> = samples
                            .into_iter()
                            .map(|sample| sample.prioritization_fee)
                            .collect();
                        values.sort_unstable();
                        let index = (values.len() - 1) * usize::from(task.config.percentile) / 100;
                        Some((Instant::now(), values[index]))
                    }
                    // Failure invalidates the quote; it never silently becomes a zero bid.
                    _ => None,
                };
                *task.latest.lock().expect("priority cache poisoned") = value;
            }
        });
        Ok(prices)
    }
    pub fn cost(&self, compute_unit_limit: u32) -> Result<mtx_core::roundtrip::Cost, String> {
        let compute_unit_price = self.price(compute_unit_limit)?;
        let priority =
            (u128::from(compute_unit_price) * u128::from(compute_unit_limit)).div_ceil(1_000_000);
        let fee_lamports_max = self
            .config
            .base_fee_lamports_max
            .checked_add(u64::try_from(priority).map_err(|_| "priority fee overflow")?)
            .ok_or("fee bound overflow")?;
        let settlement = (u128::from(fee_lamports_max)
            * u128::from(self.config.native_price_settlement_units_max))
        .div_ceil(1_000_000_000);
        let settlement_units_max =
            u64::try_from(settlement).map_err(|_| "settlement cost overflow")?;
        assert!(priority <= u128::from(self.config.priority_fee_lamports_max));
        Ok(mtx_core::roundtrip::Cost {
            compute_unit_limit,
            compute_unit_price,
            fee_lamports_max,
            settlement_units_max,
        })
    }
    pub fn price(&self, compute_unit_limit: u32) -> Result<u64, String> {
        let latest = *self.latest.lock().expect("priority cache poisoned");
        let (observed, price) = latest.ok_or("priority fee evidence unavailable")?;
        if observed.elapsed() > Duration::from_secs(3) {
            return Err("priority fee evidence stale".into());
        }
        capped_price(
            price.max(self.config.compute_unit_price_floor_micro_lamports),
            compute_unit_limit,
            self.config.priority_fee_lamports_max,
        )
    }
}

fn capped_price(market: u64, units: u32, cap_lamports: u64) -> Result<u64, String> {
    if units == 0 || units > 1_400_000 {
        return Err("priority price requires positive compute limit".into());
    }
    let ceiling = u128::from(cap_lamports) * 1_000_000 / u128::from(units);
    let price = u128::from(market).min(ceiling);
    assert!((price * u128::from(units)).div_ceil(1_000_000) <= u128::from(cap_lamports));
    u64::try_from(price).map_err(|_| "priority price overflow".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config() -> Config {
        Config {
            writable_accounts: vec![Pubkey::new_unique()],
            percentile: 75,
            priority_fee_lamports_max: 5_000,
            native_price_settlement_units_max: 500_000_000,
            base_fee_lamports_max: 5_000,
            compute_unit_price_floor_micro_lamports: 0,
        }
    }
    #[test]
    fn transaction_cost_uses_cached_bid_and_rounds_both_conversions_up() {
        let prices = Prices {
            config: config(),
            latest: Mutex::new(Some((Instant::now(), 1))),
        };
        let cost = prices.cost(200_000).unwrap();
        assert_eq!(cost.fee_lamports_max, 5_001);
        assert_eq!(cost.settlement_units_max, 2_501);
        assert_eq!(cost.compute_unit_price, 1);
        *prices.latest.lock().unwrap() = Some((Instant::now(), u64::MAX));
        let cost = prices.cost(1_400_000).unwrap();
        assert!(cost.fee_lamports_max <= 10_000);
        assert!(prices.cost(1_400_001).is_err());
        *prices.latest.lock().unwrap() = None;
        assert!(prices.cost(200_000).is_err());
    }

    #[test]
    fn configuration_accepts_operator_base58_accounts() {
        let value = serde_json::json!({
            "writable_accounts":[Pubkey::new_from_array([7;32]).to_string()],
            "percentile":75,"priority_fee_lamports_max":10000,
            "native_price_settlement_units_max":500000000,"base_fee_lamports_max":5000
        });
        let config: Config = serde_json::from_value(value).unwrap();
        config.validate().unwrap();
        assert_eq!(config.writable_accounts[0], Pubkey::new_from_array([7; 32]));
    }

    #[test]
    fn economic_conversion_rounds_up_and_stale_evidence_never_becomes_zero() {
        let config = config();
        assert!(config.check_cost(5_000).is_ok());
        assert!(config.check_cost(4_999).is_err());
        let prices = Prices {
            config,
            latest: Mutex::new(None),
        };
        assert!(prices.price(100_000).is_err());
        *prices.latest.lock().unwrap() = Some((Instant::now() - Duration::from_secs(4), 1));
        assert!(prices.price(100_000).is_err());
        *prices.latest.lock().unwrap() = Some((Instant::now(), 1));
        assert_eq!(prices.price(100_000), Ok(1));
    }

    #[test]
    fn fee_cap_holds_at_integer_boundaries() {
        assert_eq!(capped_price(15_000, 200_000, 1_000), Ok(5_000));
        assert_eq!(capped_price(450, 200_000, 1_000), Ok(450));
        assert_eq!(capped_price(u64::MAX, 1, 0), Ok(0));
        assert!(capped_price(1, 0, 1).is_err());
        for units in [1, 199_999, 1_400_000] {
            let price = capped_price(u64::MAX, units, 5_000).unwrap();
            assert!((u128::from(price) * u128::from(units)).div_ceil(1_000_000) <= 5_000);
        }
    }

    #[test]
    fn the_floor_raises_a_low_market_bid_and_the_cap_still_holds() {
        let prices = Prices {
            config: Config {
                compute_unit_price_floor_micro_lamports: 20_000,
                ..config()
            },
            latest: Mutex::new(Some((Instant::now(), 1))),
        };
        // A market of minimums (1 µL/CU) bids the floor instead.
        assert_eq!(prices.price(100_000), Ok(20_000));
        // A market above the floor bids the market.
        *prices.latest.lock().unwrap() = Some((Instant::now(), 30_000));
        assert_eq!(prices.price(100_000), Ok(30_000));
        // The lamport cap (5,000 here) wins over the floor: 5,000 lamports over 1M CU is 5,000 µL/CU.
        *prices.latest.lock().unwrap() = Some((Instant::now(), 1));
        assert_eq!(prices.price(1_000_000), Ok(5_000));
        // No evidence is still no bid: the floor never stands in for a stale market.
        *prices.latest.lock().unwrap() = None;
        assert!(prices.price(100_000).is_err());
        // An absent floor reads as none.
        let parsed: Config = serde_json::from_value(serde_json::json!({
            "writable_accounts": [Pubkey::new_unique().to_string()], "percentile": 75,
            "priority_fee_lamports_max": 5_000, "native_price_settlement_units_max": 1, "base_fee_lamports_max": 5_000
        })).unwrap();
        assert_eq!(parsed.compute_unit_price_floor_micro_lamports, 0);
    }
}
