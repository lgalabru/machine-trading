//! Host exits cannot turn an outdated position reading into reversed exposure.
use std::time::Duration;

use mtx_kit::Side;

use crate::venue::Seat;

// The confirmed transport allows 80 seconds; leave 40 seconds for bounded
// position, book and simulation reads. Timeout never establishes cancellation.
const EXIT_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) async fn cancel(seat: &dyn Seat) -> Result<(), String> {
    tokio::time::timeout(EXIT_TIMEOUT, seat.cancel_all())
        .await
        .map_err(|_| "cancellation deadline; outcome unknown".to_string())?
}

pub(super) async fn flatten(seat: &dyn Seat, slippage: f64) -> Result<(), String> {
    tokio::time::timeout(EXIT_TIMEOUT, flatten_inner(seat, slippage))
        .await
        .map_err(|_| "flatten deadline; outcome unknown".to_string())?
}

async fn flatten_inner(seat: &dyn Seat, slippage: f64) -> Result<(), String> {
    if !(slippage.is_finite() && (0.0..1.0).contains(&slippage)) {
        return Err("invalid flatten slippage".into());
    }
    let position = seat.position().await?;
    if !position.is_finite() {
        return Err("nonfinite position evidence".into());
    }
    if position == 0.0 {
        return seat.verify_flat().await;
    }
    let (bid, ask) = seat.top().await?;
    let (side, price, multiplier) = if position > 0.0 {
        (Side::Ask, bid.ok_or("no bid to sell into")?, 1.0 - slippage)
    } else {
        (Side::Bid, ask.ok_or("no ask to buy from")?, 1.0 + slippage)
    };
    let limit = price * multiplier;
    if !(price.is_finite() && price > 0.0 && limit.is_finite() && limit > 0.0) {
        return Err("invalid exit price evidence".into());
    }
    assert!(position.abs() > 0.0);
    assert!(limit > 0.0);
    seat.reduce_position(side, position.abs(), limit).await?;
    // An IOC can confirm with a partial or zero fill. A stale nonzero reading
    // is conservative: stay held and report that flattening is not established.
    let remaining = seat.position().await?;
    if !remaining.is_finite() {
        return Err("nonfinite position after reduction".into());
    }
    if remaining != 0.0 {
        return Err(format!(
            "position remains after confirmed reduction: {remaining}"
        ));
    }
    seat.verify_flat().await
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, sync::Mutex};

    use async_trait::async_trait;

    use super::*;

    struct TestSeat {
        positions: Mutex<VecDeque<Result<f64, String>>>,
        top: (Option<f64>, Option<f64>),
        reductions: Mutex<Vec<(Side, f64, f64)>>,
        fail: bool,
        hang: bool,
    }
    impl TestSeat {
        fn new(before: f64, after: f64) -> Self {
            Self {
                positions: Mutex::new([Ok(before), Ok(after)].into()),
                top: (Some(100.0), Some(101.0)),
                reductions: Mutex::new(Vec::new()),
                fail: false,
                hang: false,
            }
        }
    }
    #[async_trait]
    impl Seat for TestSeat {
        fn market(&self) -> &str {
            "synthetic"
        }
        fn executes(&self, _: &mtx_kit::Action) -> bool {
            false
        }
        async fn send(&self, _: &mtx_kit::Planned) -> mtx_kit::Sent {
            panic!("no strategy send")
        }
        async fn take(&self, _: Side, _: f64, _: f64) -> Result<(), String> {
            panic!("ordinary take is unsafe")
        }
        async fn cancel_all(&self) -> Result<(), String> {
            if self.hang {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
        async fn position(&self) -> Result<f64, String> {
            if self.hang {
                std::future::pending::<()>().await;
            }
            self.positions
                .lock()
                .unwrap()
                .pop_front()
                .expect("bounded position reads")
        }
        async fn top(&self) -> Result<(Option<f64>, Option<f64>), String> {
            Ok(self.top)
        }
        async fn verify_flat(&self) -> Result<(), String> {
            Ok(())
        }
        async fn reduce_position(&self, side: Side, size: f64, limit: f64) -> Result<(), String> {
            if self.fail {
                return Err("confirmation unavailable".into());
            }
            self.reductions.lock().unwrap().push((side, size, limit));
            Ok(())
        }
    }

    #[tokio::test]
    async fn reduction_is_opposite_sided_and_requires_flat_evidence() {
        for (position, side, limit) in [(2.0, Side::Ask, 99.0), (-2.0, Side::Bid, 102.01)] {
            let seat = TestSeat::new(position, 0.0);
            flatten(&seat, 0.01).await.unwrap();
            let calls = seat.reductions.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, side);
            assert_eq!(calls[0].1, 2.0);
            assert!((calls[0].2 - limit).abs() < 1e-10);
        }
        for remaining in [1.0, -1.0, f64::NAN, f64::INFINITY] {
            let seat = TestSeat::new(2.0, remaining);
            assert!(flatten(&seat, 0.01).await.is_err());
            assert_eq!(seat.reductions.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn invalid_inputs_and_failed_confirmation_do_not_claim_flat() {
        for position in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let seat = TestSeat::new(position, 0.0);
            assert!(flatten(&seat, 0.01).await.is_err());
            assert!(seat.reductions.lock().unwrap().is_empty());
        }
        for slippage in [f64::NAN, -0.1, 1.0] {
            let seat = TestSeat::new(2.0, 0.0);
            assert!(flatten(&seat, slippage).await.is_err());
            assert!(seat.reductions.lock().unwrap().is_empty());
        }
        let mut seat = TestSeat::new(2.0, 0.0);
        seat.top.0 = Some(f64::NAN);
        assert!(flatten(&seat, 0.01).await.is_err());
        let mut seat = TestSeat::new(2.0, 0.0);
        seat.top.0 = None;
        assert!(flatten(&seat, 0.01).await.is_err());
        let mut seat = TestSeat::new(2.0, 0.0);
        seat.fail = true;
        assert!(flatten(&seat, 0.01).await.is_err());
        assert_eq!(seat.positions.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn already_flat_does_not_submit() {
        let seat = TestSeat::new(0.0, 0.0);
        flatten(&seat, 0.01).await.unwrap();
        assert!(seat.reductions.lock().unwrap().is_empty());
    }
    #[tokio::test(start_paused = true)]
    async fn hung_reads_and_cancellations_have_a_deadline() {
        let mut seat = TestSeat::new(2.0, 0.0);
        seat.hang = true;
        assert!(flatten(&seat, 0.01).await.unwrap_err().contains("deadline"));
        assert!(cancel(&seat).await.unwrap_err().contains("deadline"));
        assert!(seat.reductions.lock().unwrap().is_empty());
    }
}
