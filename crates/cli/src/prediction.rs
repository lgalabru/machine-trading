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

pub fn read(path: &Path) -> Result<Value> {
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
    let replay: Replay = serde_json::from_slice(&bytes).context("reading prediction replay")?;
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
