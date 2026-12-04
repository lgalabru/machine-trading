//! Operator input is bounded, short-lived and bound to the actual inventory sequence.
use std::{io::Read, path::Path};

use serde::Deserialize;

/// Context carries signals or a small route proposal, never a historical archive.
const CONTEXT_BYTES_MAX: u64 = 32 * 1024;
/// Operator decisions cannot survive more than one second of quote drift.
const CONTEXT_AGE_MS_MAX: u64 = 1000;
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Context {
    strategy: String,
    wallet: [u8; 32],
    sequence: u64,
    observed_ms: u64,
    expires_ms: u64,
    pub payload: serde_json::Value,
}
impl Context {
    pub fn validate(
        &self,
        strategy: &str,
        wallet: [u8; 32],
        sequence: u64,
        now_ms: u64,
    ) -> Result<(), String> {
        if self.strategy != strategy || self.wallet != wallet || self.sequence != sequence {
            return Err("operator context identity or inventory sequence differs".into());
        }
        if self.observed_ms > now_ms
            || self.expires_ms <= self.observed_ms
            || self.expires_ms - self.observed_ms > CONTEXT_AGE_MS_MAX
            || now_ms >= self.expires_ms
        {
            return Err("operator context is stale or has an invalid lifetime".into());
        }
        Ok(())
    }
}
pub(super) fn read(path: &Path) -> Result<Context, String> {
    if !path.is_absolute() || !path.is_file() {
        return Err("operator context requires an absolute regular file".into());
    }
    let mut bytes = Vec::new();
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("operator context is not a regular file".into());
    }
    file.take(CONTEXT_BYTES_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > CONTEXT_BYTES_MAX {
        return Err("operator context exceeds bound".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn context_files_are_bounded_and_cannot_follow_links() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("context.json");
        assert!(read(&path).is_err());
        std::fs::write(&path, vec![b' '; CONTEXT_BYTES_MAX as usize + 1]).unwrap();
        assert!(read(&path).unwrap_err().contains("exceeds bound"));
        std::fs::write(&path, b"{}").unwrap();
        assert!(read(&path).is_err());
        assert!(read(directory.path()).is_err());
        #[cfg(unix)]
        {
            let link = directory.path().join("link.json");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(read(&link).is_err());
        }
    }
    #[test]
    fn context_cannot_cross_wallet_sequence_or_expiry_boundaries() {
        let mut context = Context {
            strategy: "synthetic".into(),
            wallet: [1; 32],
            sequence: 3,
            observed_ms: 1000,
            expires_ms: 2000,
            payload: serde_json::json!({"signal": true}),
        };
        assert!(context.validate("synthetic", [1; 32], 3, 1999).is_ok());
        for (name, wallet, sequence, now) in [
            ("other", [1; 32], 3, 1000),
            ("synthetic", [2; 32], 3, 1000),
            ("synthetic", [1; 32], 4, 1000),
            ("synthetic", [1; 32], 3, 999),
            ("synthetic", [1; 32], 3, 2000),
        ] {
            assert!(context.validate(name, wallet, sequence, now).is_err());
        }
        context.expires_ms = 2001;
        assert!(context.validate("synthetic", [1; 32], 3, 1000).is_err());
    }
}
