use super::*;
fn requirements() -> Requirements {
    Requirements {
        interval_ms: 60_000,
        observations: 5,
        active_observations_min: 2,
        age_ms_max: 60_000,
    }
}
fn observation(index: u64, close: u64) -> Observation {
    Observation {
        end_ms: index * 60_000,
        close,
        external_volume: 1,
    }
}
fn series(prices: &[u64]) -> Series {
    let mut result = Series::new([1; 32], requirements()).unwrap();
    for (i, price) in prices.iter().enumerate() {
        let bar = observation(i as u64 + 1, *price);
        result.push(bar, bar.end_ms).unwrap();
    }
    result
}
#[test]
fn turning_points_have_a_confirmation_delay_and_no_repainting() {
    let mut s = series(&[100, 120]);
    let past = s.profile(120_000).unwrap();
    assert_eq!(past.turning_point, None);
    s.push(observation(3, 110), 180_000).unwrap();
    let confirmed = s.profile(180_000).unwrap().turning_point.unwrap();
    assert_eq!(confirmed.at_ms, 120_000);
    assert_eq!(confirmed.confirmed_ms, 180_000);
    assert_eq!(confirmed.kind, TurningKind::Maximum);
    assert_eq!(past, series(&[100, 120]).profile(120_000).unwrap());
    assert!(s.profile(120_000).is_err());
}
#[test]
fn gaps_staleness_and_empty_activity_are_distinct() {
    let mut s = series(&[100, 110, 105, 111, 112]);
    assert_eq!(s.profile(300_000).unwrap().readiness, Readiness::Ready);
    assert_eq!(s.profile(360_001).unwrap().readiness, Readiness::Stale);
    s.push(observation(7, 110), 420_000).unwrap();
    assert_eq!(s.profile(420_000).unwrap().readiness, Readiness::Warming);
    for i in 8..13 {
        let mut bar = observation(i, 110);
        bar.external_volume = 0;
        s.push(bar, bar.end_ms).unwrap();
    }
    assert_eq!(s.profile(720_000).unwrap().readiness, Readiness::Inactive);
}
#[test]
fn invalid_data_leaves_checkpoint_unchanged() {
    let mut s = series(&[100, 101, 102]);
    let before = s.checkpoint().unwrap();
    for invalid in [observation(3, 103), observation(4, 0), observation(5, 100)] {
        assert!(s.push(invalid, 240_000).is_err());
        assert_eq!(before, s.checkpoint().unwrap());
    }
}
#[test]
fn restart_replays_every_prefix_identically() {
    let mut live = Series::new([1; 32], requirements()).unwrap();
    for i in 1..=1000 {
        let now = i * 60_000;
        live.push(observation(i, 100 + i % 13), now).unwrap();
        let restored =
            Series::restore(&live.checkpoint().unwrap(), [1; 32], requirements(), now).unwrap();
        assert_eq!(live.profile(now).unwrap(), restored.profile(now).unwrap());
        assert_eq!(live.checkpoint().unwrap(), restored.checkpoint().unwrap());
    }
}
#[test]
fn corrupt_checkpoints_and_different_markets_are_rejected() {
    let s = series(&[100, 101, 102]);
    let bytes = s.checkpoint().unwrap();
    assert!(Series::restore(&bytes, [2; 32], requirements(), 180_000).is_err());
    assert!(Series::restore(&bytes, [1; 32], requirements(), 120_000).is_err());
    let mut wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    wire["observations"][2]["end_ms"] = serde_json::json!(240_000);
    assert!(
        Series::restore(
            &serde_json::to_vec(&wire).unwrap(),
            [1; 32],
            requirements(),
            240_000
        )
        .is_err()
    );
    assert!(
        Series::restore(
            &vec![0; CHECKPOINT_BYTES_MAX + 1],
            [1; 32],
            requirements(),
            240_000
        )
        .is_err()
    );
}
fn simulation() -> stress::Config {
    stress::Config {
        seed: 42,
        paths: 100,
        horizon_intervals: 20,
        block_intervals: 2,
        roundtrip_cost_basis_points: 100,
        shock_basis_points: 5000,
    }
}
#[test]
fn flat_market_loses_exact_cost_and_shocks_do_not_claim_liquidity() {
    let bars: Vec<_> = (1..=25).map(|i| observation(i, 100)).collect();
    let report = stress::simulate(&bars, simulation()).unwrap();
    assert!((report.return_fraction_p05 + 0.01).abs() < 1e-12);
    assert!((report.shocked_return_fraction_p05 + 0.505).abs() < 1e-12);
    assert!(!report.liquidity_loss_exit_available);
    assert_eq!(report, stress::simulate(&bars, simulation()).unwrap());
}
#[test]
fn stress_is_bounded_and_more_cost_cannot_improve_an_identical_path() {
    let bars: Vec<_> = (1..=25).map(|i| observation(i, 100 + i % 7)).collect();
    let base = stress::simulate(&bars, simulation()).unwrap();
    let expensive = stress::simulate(
        &bars,
        stress::Config {
            roundtrip_cost_basis_points: 500,
            ..simulation()
        },
    )
    .unwrap();
    assert!(expensive.return_fraction_p05 <= base.return_fraction_p05);
    assert!(expensive.drawdown_fraction_p95 >= base.drawdown_fraction_p95);
    assert!(
        stress::simulate(
            &bars,
            stress::Config {
                paths: stress::PATHS_MAX + 1,
                ..simulation()
            }
        )
        .is_err()
    );
    let mut broken = bars.clone();
    broken[4].close = 0;
    assert!(stress::simulate(&broken, simulation()).is_err());
    broken = bars;
    broken[4].end_ms += 1;
    assert!(stress::simulate(&broken, simulation()).is_err());
}
#[test]
fn requirements_bound_memory_and_backfill_clocks() {
    assert!(
        Series::new(
            [0; 32],
            Requirements {
                observations: u32::MAX,
                ..requirements()
            }
        )
        .is_err()
    );
    assert!(requirements().backfill_start_ms(1).is_err());
    assert_eq!(requirements().backfill_start_ms(600_000).unwrap(), 300_000);
}

#[test]
fn adversarial_prices_never_produce_a_nonfinite_report() {
    let mut bars: Vec<_> = (1..=30)
        .map(|i| observation(i, if i % 2 == 0 { u64::MAX } else { 1 }))
        .collect();
    let report = stress::simulate(&bars, simulation()).unwrap();
    assert!(report.return_fraction_p05.is_finite());
    assert!(report.worst_tail_mean_fraction.is_finite());
    for bar in &mut bars {
        bar.close = 1;
    }
    let loss = stress::simulate(
        &bars,
        stress::Config {
            roundtrip_cost_basis_points: 10_000,
            ..simulation()
        },
    )
    .unwrap();
    assert_eq!(loss.return_fraction_p05, -1.0);
    assert_eq!(loss.drawdown_fraction_p95, 1.0);
}

#[test]
#[ignore = "explicit background analytics latency measurement"]
fn background_profile_and_stress_latency() {
    let requirements = Requirements {
        observations: OBSERVATIONS_MAX as u32,
        ..requirements()
    };
    let mut s = Series::new([1; 32], requirements).unwrap();
    for i in 1..=OBSERVATIONS_MAX as u64 {
        s.push(observation(i, 1000 + i % 29), i * 60_000).unwrap();
    }
    let observations: Vec<_> = s.observations().copied().collect();
    let start = std::time::Instant::now();
    for _ in 0..20 {
        std::hint::black_box(s.profile(OBSERVATIONS_MAX as u64 * 60_000).unwrap());
        std::hint::black_box(
            stress::simulate(
                &observations,
                stress::Config {
                    paths: 512,
                    horizon_intervals: 120,
                    block_intervals: 10,
                    ..simulation()
                },
            )
            .unwrap(),
        );
    }
    eprintln!(
        "seven-day profile plus 512x120 stress mean_us={}",
        start.elapsed().as_micros() / 20
    );
}

#[test]
fn historical_shape_is_prefix_consistent_and_does_not_bridge_gaps() {
    let bars: Vec<_> = (1..=100).map(|i| observation(i, 100 + i % 7)).collect();
    let complete = turning_points(&bars, 6_000_000).unwrap();
    for count in 1..bars.len() {
        let now = bars[count - 1].end_ms;
        let prefix = turning_points(&bars[..count], now).unwrap();
        let expected: Vec<_> = complete
            .iter()
            .copied()
            .filter(|point| point.confirmed_ms <= now)
            .collect();
        assert_eq!(prefix, expected);
    }
    assert!(
        turning_points(
            &[observation(1, 1), observation(2, 3), observation(4, 2)],
            240_000
        )
        .unwrap()
        .is_empty()
    );
    assert!(turning_points(&bars, 60_000).is_err());
}
