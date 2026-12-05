//! Bounded, causal market preparation. Reports are observations, never trade authority.
use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

pub mod stress;
/// Seven days of minute closes plus the opening close. Other intervals are caller-selected.
pub const OBSERVATIONS_MAX: usize = 10_081;
/// A checkpoint includes at most the bounded window and its configuration.
pub const CHECKPOINT_BYTES_MAX: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    pub interval_ms: u64,
    pub observations: u32,
    pub active_observations_min: u32,
    pub age_ms_max: u64,
}
impl Requirements {
    pub fn validate(self) -> Result<(), Error> {
        if self.interval_ms == 0
            || self.interval_ms > 86_400_000
            || !(3..=OBSERVATIONS_MAX as u32).contains(&self.observations)
            || self.active_observations_min > self.observations
            || self.age_ms_max == 0
            || self.age_ms_max > 86_400_000
        {
            return Err(Error::Requirements);
        }
        Ok(())
    }
    /// The extra interval allows the provider to supply an opening price.
    pub fn backfill_start_ms(self, end_ms: u64) -> Result<u64, Error> {
        self.validate()?;
        end_ms
            .checked_sub(self.interval_ms * u64::from(self.observations))
            .ok_or(Error::Clock)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub end_ms: u64,
    pub close: u64,
    /// Caller-supplied fixed valuation units; exclude the operator's own volume.
    pub external_volume: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Readiness {
    Warming,
    Inactive,
    Stale,
    Ready,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurningKind {
    Minimum,
    Maximum,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurningPoint {
    pub kind: TurningKind,
    pub at_ms: u64,
    pub confirmed_ms: u64,
    pub close: u64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub through_ms: Option<u64>,
    pub observations: u32,
    pub active_observations: u32,
    pub readiness: Readiness,
    pub return_fraction: f64,
    pub volatility_per_interval: f64,
    pub drawdown_fraction_max: f64,
    pub minimum_close: Option<u64>,
    pub maximum_close: Option<u64>,
    /// Most recent strict three-close turning point, confirmed one interval later.
    pub turning_point: Option<TurningPoint>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid preparation requirements")]
    Requirements,
    #[error("invalid or future observation")]
    Observation,
    #[error("observation is duplicate or out of order")]
    Order,
    #[error("invalid preparation clock")]
    Clock,
    #[error("invalid or oversized checkpoint")]
    Checkpoint,
    #[error("invalid simulation configuration or input")]
    Simulation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    version: u32,
    market: [u8; 32],
    requirements: Requirements,
    observations: VecDeque<Observation>,
}
#[derive(Debug, Clone)]
pub struct Series {
    state: Checkpoint,
}
impl Series {
    pub fn new(market: [u8; 32], requirements: Requirements) -> Result<Self, Error> {
        requirements.validate()?;
        Ok(Self {
            state: Checkpoint {
                version: 1,
                market,
                requirements,
                observations: VecDeque::with_capacity(requirements.observations as usize),
            },
        })
    }
    /// Adapter must supply finalized, contiguous coverage. Zero volume is not missing coverage.
    /// A forward gap resets warmup; invalid/out-of-order input leaves state unchanged.
    pub fn push(&mut self, observation: Observation, now_ms: u64) -> Result<(), Error> {
        let interval = self.state.requirements.interval_ms;
        if observation.close == 0
            || observation.end_ms < interval
            || !observation.end_ms.is_multiple_of(interval)
            || observation.end_ms > now_ms
        {
            return Err(Error::Observation);
        }
        if let Some(previous) = self.state.observations.back() {
            if observation.end_ms <= previous.end_ms {
                return Err(Error::Order);
            }
            if observation.end_ms - previous.end_ms != interval {
                self.state.observations.clear();
            }
        }
        if self.state.observations.len() == self.state.requirements.observations as usize {
            self.state.observations.pop_front();
        }
        self.state.observations.push_back(observation);
        assert!(self.state.observations.len() <= self.state.requirements.observations as usize);
        assert_eq!(self.state.observations.back(), Some(&observation));
        Ok(())
    }
    pub fn observations(&self) -> impl ExactSizeIterator<Item = &Observation> {
        self.state.observations.iter()
    }
    pub fn checkpoint(&self) -> Result<Vec<u8>, Error> {
        let bytes = serde_json::to_vec(&self.state).map_err(|_| Error::Checkpoint)?;
        assert!(bytes.len() <= CHECKPOINT_BYTES_MAX);
        Ok(bytes)
    }
    pub fn restore(
        bytes: &[u8],
        market: [u8; 32],
        requirements: Requirements,
        now_ms: u64,
    ) -> Result<Self, Error> {
        if bytes.len() > CHECKPOINT_BYTES_MAX {
            return Err(Error::Checkpoint);
        }
        let state: Checkpoint = serde_json::from_slice(bytes).map_err(|_| Error::Checkpoint)?;
        if state.version != 1
            || state.market != market
            || state.requirements != requirements
            || state.observations.len() > requirements.observations as usize
        {
            return Err(Error::Checkpoint);
        }
        let mut restored = Self::new(market, requirements)?;
        for observation in &state.observations {
            restored.push(*observation, now_ms)?;
        }
        // A corrupt gap must not silently truncate a persisted window.
        if restored.state.observations != state.observations {
            return Err(Error::Checkpoint);
        }
        Ok(restored)
    }
    pub fn profile(&self, now_ms: u64) -> Result<Profile, Error> {
        let bars = &self.state.observations;
        let through_ms = bars.back().map(|b| b.end_ms);
        if through_ms.is_some_and(|end| end > now_ms) {
            return Err(Error::Clock);
        }
        let active = bars.iter().filter(|b| b.external_volume > 0).count() as u32;
        let mut result = Profile {
            through_ms,
            observations: bars.len() as u32,
            active_observations: active,
            readiness: self.readiness(now_ms, active),
            return_fraction: 0.0,
            volatility_per_interval: 0.0,
            drawdown_fraction_max: 0.0,
            minimum_close: bars.iter().map(|b| b.close).min(),
            maximum_close: bars.iter().map(|b| b.close).max(),
            turning_point: None,
        };
        let Some(first) = bars.front() else {
            return Ok(result);
        };
        let mut peak = first.close;
        let (mut mean, mut deviation) = (0.0, 0.0);
        for index in 1..bars.len() {
            let close = bars[index].close;
            peak = peak.max(close);
            result.drawdown_fraction_max = result
                .drawdown_fraction_max
                .max(1.0 - close as f64 / peak as f64);
            let value = (close as f64 / bars[index - 1].close as f64).ln();
            let delta = value - mean;
            mean += delta / index as f64;
            deviation += delta * (value - mean);
            if index >= 2
                && let Some(point) = turning(bars[index - 2], bars[index - 1], bars[index])
            {
                result.turning_point = Some(point);
            }
            result.return_fraction = close as f64 / first.close as f64 - 1.0;
        }
        if bars.len() > 2 {
            result.volatility_per_interval = (deviation.max(0.0) / (bars.len() - 2) as f64).sqrt();
        }
        assert!(result.volatility_per_interval.is_finite());
        assert!((0.0..=1.0).contains(&result.drawdown_fraction_max));
        Ok(result)
    }
    fn readiness(&self, now_ms: u64, active: u32) -> Readiness {
        let requirements = self.state.requirements;
        let Some(last) = self.state.observations.back() else {
            return Readiness::Warming;
        };
        if now_ms - last.end_ms > requirements.age_ms_max {
            return Readiness::Stale;
        }
        if self.state.observations.len() < requirements.observations as usize {
            return Readiness::Warming;
        }
        if active < requirements.active_observations_min {
            return Readiness::Inactive;
        }
        Readiness::Ready
    }
}
/// Replay the observed closes in order. A point is emitted only at its confirmation time.
/// This descriptive shape is not a buy/sell signal or an executable-price history.
pub fn turning_points(
    observations: &[Observation],
    now_ms: u64,
) -> Result<Vec<TurningPoint>, Error> {
    if observations.len() > OBSERVATIONS_MAX {
        return Err(Error::Observation);
    }
    let mut points = Vec::with_capacity(observations.len().saturating_sub(2));
    for (index, observation) in observations.iter().enumerate() {
        if observation.close == 0 || observation.end_ms > now_ms {
            return Err(Error::Observation);
        }
        if index > 0 && observation.end_ms <= observations[index - 1].end_ms {
            return Err(Error::Order);
        }
        if index >= 2 {
            let left = observations[index - 2];
            let middle = observations[index - 1];
            // Do not interpolate a turning point across missing intervals.
            if middle.end_ms - left.end_ms == observation.end_ms - middle.end_ms
                && let Some(point) = turning(left, middle, *observation)
            {
                points.push(point);
            }
        }
    }
    assert!(points.len() <= observations.len().saturating_sub(2));
    assert!(points.iter().all(|point| point.at_ms < point.confirmed_ms));
    Ok(points)
}

fn turning(left: Observation, middle: Observation, right: Observation) -> Option<TurningPoint> {
    let kind = if middle.close > left.close && middle.close > right.close {
        TurningKind::Maximum
    } else if middle.close < left.close && middle.close < right.close {
        TurningKind::Minimum
    } else {
        return None;
    };
    assert!(middle.end_ms < right.end_ms);
    Some(TurningPoint {
        kind,
        at_ms: middle.end_ms,
        confirmed_ms: right.end_ms,
        close: middle.close,
    })
}

#[cfg(test)]
mod tests;
