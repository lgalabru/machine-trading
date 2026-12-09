//! Read-only prediction evidence shared by Studio and the scenario viewer.
use std::{io::Read, path::Path, sync::Arc};

use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    response::{Html, IntoResponse},
    routing::get,
};
use mtx_core::prediction::Replay;
use serde_json::{Value, json};

/// 4096 frames plus metadata fit comfortably; refuse larger untrusted artifacts.
const FILE_BYTES_MAX: u64 = 4 * 1024 * 1024;
const PAGE: &str = include_str!("prediction.html");
const WIDGET: &str = include_str!("studio/prediction.js");
/// The probability chart the widget imports.
const CHART: &str = include_str!("studio/prediction-chart.js");

pub fn read(path: &Path) -> Result<Value> {
    let replay: Replay =
        serde_json::from_slice(&bytes(path)?).context("reading prediction replay")?;
    replay.validate().map_err(anyhow::Error::msg)?;
    let audit = match replay.audit() {
        Ok(outcome) => serde_json::to_value(outcome)?,
        Err(reason) => json!({"outcome": "unverifiable", "reason": reason}),
    };
    Ok(json!({"replay": replay, "audit": audit}))
}

pub async fn play(path: &Path, port: u16, open: bool) -> Result<Value> {
    let evidence = Arc::new(read(path)?);
    let app = Router::new()
        .route("/", get(|| async { Html(PAGE) }))
        .route(
            "/studio/prediction.js",
            get(|| async {
                ([("content-type", "text/javascript; charset=utf-8")], WIDGET).into_response()
            }),
        )
        .route(
            "/studio/prediction-chart.js",
            get(|| async {
                ([("content-type", "text/javascript; charset=utf-8")], CHART).into_response()
            }),
        )
        .route(
            "/api/prediction",
            get(move || {
                let evidence = Arc::clone(&evidence);
                async move { Json((*evidence).clone()) }
            }),
        );
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    crate::ui::done(format!(
        "Recorded prediction replay at {url}; Ctrl-C to stop"
    ));
    if open {
        crate::play::open_browser(&url);
    }
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            if let Err(error) = tokio::signal::ctrl_c().await {
                tracing::warn!(%error, "could not listen for viewer shutdown");
            }
        })
        .await?;
    Ok(json!({"source": path, "mode": "recorded_prediction", "url": url}))
}

pub fn scenario(path: &Path) -> Result<mtx_core::prediction::scenario::Scenario> {
    let scenario: mtx_core::prediction::scenario::Scenario =
        serde_json::from_slice(&bytes(path)?).context("reading authored prediction scenario")?;
    validate_scenario(&scenario)?;
    Ok(scenario)
}

// One local fixture runner per MTX process bounds build and Surfpool resources.
static RUNNER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
const EXECUTION_TIMEOUT_SECONDS: u64 = 1800;
// A cold build emits hundreds of compiler lines; retain a bounded diagnostic stream.
const ERROR_BYTES_MAX: u64 = 256 * 1024;

pub async fn execute(path: &Path, output: &Path) -> Result<Value> {
    use tokio::io::AsyncReadExt;
    let _permit = RUNNER
        .try_acquire()
        .context("a prediction scenario is already running")?;
    let plan = scenario(path)?;
    let adapter = Adapter::from_venue(&plan.venue)?;
    if output.exists() {
        bail!("prediction output already exists");
    }
    // Freeze the validated plan so an editor cannot change authority during a run.
    let input = output.with_extension("scenario.json");
    let mut snapshot = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&input)?;
    std::io::Write::write_all(&mut snapshot, &serde_json::to_vec(&plan)?)?;
    let root = crate::bot::repo(None)?;
    let mut child = tokio::process::Command::new("uv")
        .arg("run")
        .arg(adapter.script(&root))
        .arg("--scenario")
        .arg(input.canonicalize()?)
        .arg("--output")
        .arg(std::path::absolute(output)?)
        .arg("--mtx")
        .arg(std::env::current_exe()?)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("starting local Forecast runner; install uv")?;
    let stderr = child.stderr.take().context("runner has no error stream")?;
    let operation = async {
        let mut diagnostic = Vec::new();
        stderr
            .take(ERROR_BYTES_MAX + 1)
            .read_to_end(&mut diagnostic)
            .await?;
        if diagnostic.len() as u64 > ERROR_BYTES_MAX {
            child.kill().await?;
            bail!("prediction runner diagnostic limit exceeded");
        }
        let status = child.wait().await?;
        if !status.success() {
            // Keep full diagnostics beside the requested artifact, not in a UI toast.
            let log = output.with_extension("error.log");
            std::fs::write(&log, &diagnostic)?;
            bail!("prediction execution failed; inspect {}", log.display());
        }
        let result = read(output)?;
        let returned: Replay = serde_json::from_value(result["replay"].clone())?;
        if returned.mandate != plan.mandate || result["audit"]["outcome"] != "compliant" {
            bail!("prediction output does not satisfy the frozen mandate");
        }
        Ok(result)
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(EXECUTION_TIMEOUT_SECONDS),
        operation,
    )
    .await
    .context("prediction execution exceeded 30 minutes")?
}

pub fn validate_scenario(plan: &mtx_core::prediction::scenario::Scenario) -> Result<()> {
    plan.validate().map_err(anyhow::Error::msg)?;
    match Adapter::from_venue(&plan.venue)? {
        Adapter::Forecast => validate_forecast(plan),
    }
}

enum Adapter {
    Forecast,
}
impl Adapter {
    fn script(self, root: &Path) -> std::path::PathBuf {
        match self {
            Self::Forecast => root.join("ops/research/jupiter-forecast/execute.py"),
        }
    }

    fn from_venue(venue: &mtx_core::venue::VenueId) -> Result<Self> {
        match venue.0.as_str() {
            "forecast-pmm" => Ok(Self::Forecast),
            other => bail!("no local prediction execution adapter for {other}"),
        }
    }
}

fn validate_forecast(plan: &mtx_core::prediction::scenario::Scenario) -> Result<()> {
    // These are fixture capabilities, not universal prediction-market limits.
    for step in &plan.steps {
        if !(100_000..=900_000).contains(&step.yes_price_ppm)
            || step.amount_atoms > 5_000_000
            || step.minimum_output_atoms > 100_000_000
        {
            bail!(
                "Forecast fixture supports 10–90% quotes, input up to 5 units and minimum output up to 100 units"
            );
        }
    }
    let mut replay: Replay = serde_json::from_str(include_str!(
        "../../core/src/prediction/fixtures/forecast.json"
    ))?;
    for allowance in &plan.mandate.universe {
        if allowance.min_sell_price.is_some() || allowance.max_buy_price.is_some() {
            bail!("price limits need worst-level evidence not supplied by this adapter");
        }
        if allowance.instrument != replay.listing.yes && allowance.instrument != replay.listing.no {
            bail!("mandate references must name the synthetic fixture's outcome mints");
        }
    }
    replay.mandate = plan.mandate.clone();
    replay.frames.truncate(1);
    if !replay.audit().map_err(anyhow::Error::msg)?.is_compliant() {
        bail!("initial fixture account violates the mandate");
    }
    Ok(())
}

fn bytes(path: &Path) -> Result<Vec<u8>> {
    let metadata = std::fs::metadata(path).context("finding prediction replay")?;
    if !metadata.is_file() || metadata.len() > FILE_BYTES_MAX {
        bail!("prediction replay must be a regular file no larger than 4 MiB");
    }
    let file = std::fs::File::open(path).context("opening prediction replay")?;
    let mut bytes = Vec::new();
    file.take(FILE_BYTES_MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FILE_BYTES_MAX {
        bail!("prediction replay exceeds 4 MiB");
    }
    Ok(bytes)
}

#[cfg(test)]
mod scenario_tests {
    use super::*;
    fn plan() -> mtx_core::prediction::scenario::Scenario {
        serde_json::from_str(include_str!(
            "../../core/src/prediction/fixtures/scenario.json"
        ))
        .expect("public scenario")
    }

    #[test]
    fn unsupported_venue_fails_in_adapter_dispatch_not_the_common_model() {
        let mut plan = plan();
        plan.venue = mtx_core::venue::VenueId::new("other-venue");
        assert!(plan.validate().is_ok());
        assert!(validate_scenario(&plan).is_err());
    }

    #[test]
    fn adapter_refuses_unproved_capabilities_and_live_mints() {
        assert!(validate_scenario(&plan()).is_ok());
        let mut value = plan();
        value.steps[0].yes_price_ppm = 1;
        assert!(validate_scenario(&value).is_err());
        let mut value = plan();
        value.mandate.universe[0].instrument.symbol = "unrelated-mint".into();
        assert!(validate_scenario(&value).is_err());
        let mut value = plan();
        value.mandate.universe[0].max_buy_price = Some(0.5);
        assert!(validate_scenario(&value).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("mtx-prediction-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).expect("create test directory");
        path
    }

    #[test]
    fn reader_distinguishes_policy_violation_from_invalid_evidence() {
        let directory = directory();
        let path = directory.join("replay.json");
        let fixture = include_str!("../../core/src/prediction/fixtures/forecast.json");
        std::fs::write(&path, fixture).expect("write fixture");
        assert_eq!(read(&path).expect("read")["audit"]["outcome"], "compliant");
        let mut value: Value = serde_json::from_str(fixture).expect("fixture JSON");
        value["mandate"]["universe"][0]["max_position"] = json!(9);
        std::fs::write(&path, value.to_string()).expect("write violation");
        assert_eq!(read(&path).expect("read")["audit"]["outcome"], "violated");
        value["frames"][1]["cash_atoms"] = json!(0);
        std::fs::write(&path, value.to_string()).expect("write invalid evidence");
        assert!(read(&path).is_err());
        std::fs::remove_dir_all(directory).expect("remove test directory");
    }

    #[test]
    fn reader_refuses_large_files_and_directories() {
        let directory = directory();
        assert!(read(&directory).is_err());
        let path = directory.join("large.json");
        std::fs::File::create(&path)
            .expect("create")
            .set_len(FILE_BYTES_MAX + 1)
            .expect("set length");
        assert!(read(&path).is_err());
        std::fs::remove_dir_all(directory).expect("remove test directory");
    }
}
