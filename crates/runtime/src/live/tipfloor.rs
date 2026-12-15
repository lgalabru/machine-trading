//! Jito's landed-tip distribution, read every [`READ_EVERY`] from its
//! `tip_floor` endpoint (`tpu.jito_tip_floor_url`, such as
//! `https://bundles.jito.wtf/api/v1/bundles/tip_floor`): what a
//! [`mtx_core::tip::TipStrategy::TipFloor`] tip aims from.
//!
//! The endpoint answers a one-element array of percentiles in SOL:
//! `[{"time": …, "landed_tips_25th_percentile": 1e-6, …,
//! "ema_landed_tips_50th_percentile": 1.6e-6}]`. A reading older than
//! [`STALE_AFTER`] is none: a tip aimed from a stale floor is a guess.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mtx_core::tip::TipFloor;
use tokio_util::sync::CancellationToken;

/// How often the floor is read: Jito refreshes it about once a minute, and
/// a read is one small HTTP request.
pub const READ_EVERY: Duration = Duration::from_secs(15);
/// A reading older than this is none: four reads missed.
pub const STALE_AFTER: Duration = Duration::from_secs(60);
/// The most of a response read: the array is a few hundred bytes.
const BODY_BYTES_MAX: usize = 16 * 1024;
/// How long one read may take.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Lamports per SOL, as the endpoint's amounts are in SOL.
const LAMPORTS_PER_SOL: f64 = 1_000_000_000.0;

/// The latest floor read, and when.
#[derive(Debug, Default)]
pub struct TipFloors {
    latest: Mutex<Option<(TipFloor, Instant)>>,
}

impl TipFloors {
    /// Read `url` every [`READ_EVERY`] until `cancel`.
    pub fn start(url: &str, cancel: CancellationToken) -> Result<Arc<TipFloors>, String> {
        let url = reqwest::Url::parse(url).map_err(|e| format!("tpu.jito_tip_floor_url: {e}"))?;
        if url.scheme() != "https" {
            return Err("tpu.jito_tip_floor_url must be https".into());
        }
        let client = reqwest::Client::builder()
            .timeout(READ_TIMEOUT)
            .build()
            .map_err(|e| format!("the tip floor's HTTP client: {e}"))?;
        let floors = Arc::new(TipFloors::default());
        let reading = floors.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(READ_EVERY);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = every.tick() => {}
                }
                match read(&client, &url).await {
                    Ok(floor) => reading.set(floor, Instant::now()),
                    Err(error) => tracing::warn!(%error, "Jito's tip floor wasn't read"),
                }
            }
        });
        Ok(floors)
    }

    /// The latest floor, unless it is older than [`STALE_AFTER`].
    pub fn latest(&self) -> Option<TipFloor> {
        self.latest_at(Instant::now())
    }

    fn latest_at(&self, now: Instant) -> Option<TipFloor> {
        let latest = self.latest.lock().expect("tip floor never poisoned");
        latest
            .filter(|(_, at)| now.saturating_duration_since(*at) < STALE_AFTER)
            .map(|(floor, _)| floor)
    }

    fn set(&self, floor: TipFloor, at: Instant) {
        *self.latest.lock().expect("tip floor never poisoned") = Some((floor, at));
    }
}

async fn read(client: &reqwest::Client, url: &reqwest::Url) -> Result<TipFloor, String> {
    let response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let body = response.bytes().await.map_err(|e| e.to_string())?;
    if body.len() > BODY_BYTES_MAX {
        return Err(format!("{} bytes, past {BODY_BYTES_MAX}", body.len()));
    }
    parse(&body)
}

/// One reading of the endpoint, its amounts converted to lamports.
fn parse(body: &[u8]) -> Result<TipFloor, String> {
    #[derive(serde::Deserialize)]
    struct Reading {
        landed_tips_25th_percentile: f64,
        landed_tips_50th_percentile: f64,
        landed_tips_75th_percentile: f64,
        landed_tips_95th_percentile: f64,
        landed_tips_99th_percentile: f64,
        ema_landed_tips_50th_percentile: f64,
    }
    let readings: Vec<Reading> = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let reading = readings.first().ok_or("an empty tip floor")?;
    let lamports = |sol: f64| -> Result<u64, String> {
        if !sol.is_finite() || !(0.0..=1_000.0).contains(&sol) {
            return Err(format!("a tip of {sol} SOL"));
        }
        // Bounded above: the cast can't overflow.
        Ok((sol * LAMPORTS_PER_SOL).round() as u64)
    };
    Ok(TipFloor {
        p25: lamports(reading.landed_tips_25th_percentile)?,
        p50: lamports(reading.landed_tips_50th_percentile)?,
        p75: lamports(reading.landed_tips_75th_percentile)?,
        p95: lamports(reading.landed_tips_95th_percentile)?,
        p99: lamports(reading.landed_tips_99th_percentile)?,
        ema50: lamports(reading.ema_landed_tips_50th_percentile)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_is_converted_to_lamports_and_goes_stale() {
        // As the endpoint answered on 2026-12-15.
        let body = br#"[{"time":"2026-12-15T01:45:03+00:00","landed_tips_25th_percentile":1.0000000000000002e-6,"landed_tips_50th_percentile":1.7225e-6,"landed_tips_75th_percentile":7.129750000000001e-6,"landed_tips_95th_percentile":0.0008110865499999994,"landed_tips_99th_percentile":0.00099494749,"ema_landed_tips_50th_percentile":1.6305101167517212e-6}]"#;
        let floor = parse(body).unwrap();
        assert_eq!(
            floor,
            TipFloor {
                p25: 1_000,
                p50: 1_723,
                p75: 7_130,
                p95: 811_087,
                p99: 994_947,
                ema50: 1_631,
            }
        );
        let floors = TipFloors::default();
        let at = Instant::now();
        assert_eq!(floors.latest_at(at), None, "nothing read yet");
        floors.set(floor, at);
        assert_eq!(floors.latest_at(at + STALE_AFTER / 2), Some(floor));
        assert_eq!(floors.latest_at(at + STALE_AFTER), None, "stale");
        assert!(parse(b"[]").is_err());
        assert!(parse(br#"[{"landed_tips_25th_percentile":-1}]"#).is_err());
    }
}
