//! Seeded block bootstrap of marked prices, not a fill simulator or probability forecast.
use serde::{Deserialize, Serialize};

use super::{Error, OBSERVATIONS_MAX, Observation};
/// Keep each background report under 262,144 simulated intervals.
pub const PATHS_MAX: u32 = 1024;
pub const HORIZON_MAX: u32 = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub seed: u64,
    pub paths: u32,
    pub horizon_intervals: u32,
    pub block_intervals: u32,
    pub roundtrip_cost_basis_points: u32,
    /// An explicit adversarial terminal price shock. Not estimated from observed returns.
    pub shock_basis_points: u32,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub config: Config,
    pub sample_returns: u32,
    pub return_fraction_median: f64,
    pub return_fraction_p05: f64,
    pub worst_tail_mean_fraction: f64,
    pub drawdown_fraction_p95: f64,
    pub shocked_return_fraction_p05: f64,
    /// Lack of executable liquidity is an unavailable exit, never an assumed fill.
    pub liquidity_loss_exit_available: bool,
}

pub fn simulate(observations: &[Observation], config: Config) -> Result<Report, Error> {
    validate(observations, config)?;
    let returns: Vec<f64> = observations
        .windows(2)
        .map(|pair| (pair[1].close as f64 / pair[0].close as f64).ln())
        .collect();
    let mut random = Random(config.seed);
    let mut outcomes = Vec::with_capacity(config.paths as usize);
    let mut drawdowns = Vec::with_capacity(config.paths as usize);
    for _ in 0..config.paths {
        let (outcome, drawdown) = path(&returns, config, &mut random)?;
        outcomes.push(outcome);
        drawdowns.push(drawdown);
    }
    outcomes.sort_by(f64::total_cmp);
    drawdowns.sort_by(f64::total_cmp);
    let tail = (config.paths as usize).div_ceil(20);
    let p05 = outcomes[tail - 1];
    let report = Report {
        config,
        sample_returns: returns.len() as u32,
        return_fraction_median: outcomes[outcomes.len() / 2],
        return_fraction_p05: p05,
        worst_tail_mean_fraction: outcomes[..tail]
            .iter()
            .map(|value| value / tail as f64)
            .sum::<f64>(),
        drawdown_fraction_p95: drawdowns[(drawdowns.len() * 95).div_ceil(100) - 1],
        shocked_return_fraction_p05: (1.0 + p05)
            * (1.0 - f64::from(config.shock_basis_points) / 10_000.0)
            - 1.0,
        liquidity_loss_exit_available: false,
    };
    assert!(report.worst_tail_mean_fraction <= p05 + 1e-12);
    assert!((0.0..=1.0).contains(&report.drawdown_fraction_p95));
    Ok(report)
}
fn validate(observations: &[Observation], config: Config) -> Result<(), Error> {
    if !(3..=OBSERVATIONS_MAX).contains(&observations.len())
        || !(1..=PATHS_MAX).contains(&config.paths)
        || !(1..=HORIZON_MAX).contains(&config.horizon_intervals)
        || config.block_intervals == 0
        || config.block_intervals as usize >= observations.len()
        || config.block_intervals > config.horizon_intervals
        || config.roundtrip_cost_basis_points > 10_000
        || config.shock_basis_points > 10_000
    {
        return Err(Error::Simulation);
    }
    let interval = observations[1]
        .end_ms
        .checked_sub(observations[0].end_ms)
        .filter(|interval| *interval > 0)
        .ok_or(Error::Simulation)?;
    for (index, value) in observations.iter().enumerate() {
        if value.close == 0
            || (index > 0
                && value.end_ms.checked_sub(observations[index - 1].end_ms) != Some(interval))
        {
            return Err(Error::Simulation);
        }
    }
    Ok(())
}
fn path(returns: &[f64], config: Config, random: &mut Random) -> Result<(f64, f64), Error> {
    let mut wealth = 1.0 - f64::from(config.roundtrip_cost_basis_points) / 10_000.0;
    let (mut peak, mut drawdown) = (1.0_f64, 1.0 - wealth);
    let mut start = 0;
    for interval in 0..config.horizon_intervals {
        let offset = (interval % config.block_intervals) as usize;
        if offset == 0 {
            start = (random.next() % (returns.len() - config.block_intervals as usize + 1) as u64)
                as usize;
        }
        wealth *= returns[start + offset].exp();
        if !wealth.is_finite() {
            return Err(Error::Simulation);
        }
        peak = peak.max(wealth);
        drawdown = drawdown.max(1.0 - wealth / peak);
    }
    assert!(wealth >= 0.0);
    Ok((wealth - 1.0, drawdown))
}
struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        // SplitMix64 uses specified modular arithmetic. This is reproducibility, not cryptography.
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
        value ^ (value >> 31)
    }
}
