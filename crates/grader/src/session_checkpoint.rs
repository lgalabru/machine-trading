//! Private, atomic per-session checkpoints for component-only grades.
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    Error, Result,
    error::io_error,
    saved_anchors::{self, SavedSession},
    session::SessionReport,
};

// A session includes a full timeline. Bound reads before deserialization.
const RECORD_BYTES_MAX: u64 = 64 << 20;
const LOG_BYTES_MAX: u64 = 16 << 20;

#[derive(Clone)]
pub(crate) struct Checkpoint {
    directory: PathBuf,
    _lock: std::sync::Arc<File>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    identity: String,
    session: SavedSession,
    log: Vec<u8>,
}

impl Checkpoint {
    pub(crate) fn open(root: &Path, identity: &[u8]) -> Result<Self> {
        fs::create_dir_all(root).map_err(io_error(root))?;
        let metadata = fs::symlink_metadata(root).map_err(io_error(root))?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(Error::Checkpoint(
                "directory must be private, mode 0700".into(),
            ));
        }
        let identity = format!("{:x}", Sha256::digest(identity));
        let directory = root.join(identity);
        fs::create_dir_all(&directory).map_err(io_error(&directory))?;
        if !fs::symlink_metadata(&directory)
            .map_err(io_error(&directory))?
            .is_dir()
        {
            return Err(Error::Checkpoint(
                "identity directory must not be a link".into(),
            ));
        }
        // A grade has 72 scenarios today. Bound stale records from changed draws.
        for (index, entry) in fs::read_dir(&directory)
            .map_err(io_error(&directory))?
            .take(8193)
            .enumerate()
        {
            entry.map_err(io_error(&directory))?;
            if index >= 8192 {
                return Err(Error::Checkpoint(
                    "checkpoint directory exceeds 8192 entries".into(),
                ));
            }
        }
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .map_err(io_error(&directory))?;
        let lock_path = directory.join("writer.lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&lock_path)
            .map_err(io_error(&lock_path))?;
        lock.try_lock()
            .map_err(|error| Error::Checkpoint(format!("checkpoint is already in use: {error}")))?;
        assert!(directory.starts_with(root));
        Ok(Self {
            directory,
            _lock: std::sync::Arc::new(lock),
        })
    }

    pub(crate) fn identity(
        snapshot: &Path,
        bot: &Path,
        keys: &str,
        rules: bool,
    ) -> Result<Vec<u8>> {
        let executable = std::env::current_exe().map_err(io_error("grader executable"))?;
        serde_json::to_vec(&(
            1_u32,
            saved_anchors::file_sha256(&executable, saved_anchors::EXECUTABLE_BYTES_MAX)?,
            saved_anchors::tree_sha256(snapshot)?,
            saved_anchors::component_sha256(bot)?,
            keys,
            rules,
        ))
        .map_err(Into::into)
    }

    pub(crate) fn load(&self, identity: &str, log: &Path) -> Result<Option<SessionReport>> {
        let path = self.path(identity);
        let bytes = match bounded_read(&path, RECORD_BYTES_MAX) {
            Ok(bytes) => bytes,
            Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let record: Record = serde_json::from_slice(&bytes)?;
        if record.identity != identity || record.log.len() as u64 > LOG_BYTES_MAX {
            return Err(Error::Checkpoint("record identity or size mismatch".into()));
        }
        fs::write(log, &record.log).map_err(io_error(log))?;
        Ok(Some(record.session.into_report()))
    }

    pub(crate) fn save(&self, identity: &str, report: &SessionReport, log: &Path) -> Result<()> {
        let bytes = match bounded_read(log, LOG_BYTES_MAX) {
            Ok(bytes) => bytes,
            Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                Vec::new()
            }
            Err(error) => return Err(error),
        };
        let record = Record {
            identity: identity.to_owned(),
            session: SavedSession::of(report),
            log: bytes,
        };
        let bytes = serde_json::to_vec(&record)?;
        if bytes.len() as u64 > RECORD_BYTES_MAX {
            return Err(Error::Checkpoint("record exceeds bound".into()));
        }
        atomic_write(&self.path(identity), &bytes)?;
        assert!(self.path(identity).is_file());
        Ok(())
    }

    fn path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{:x}.json", Sha256::digest(identity.as_bytes())))
    }
}

fn bounded_read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path).map_err(io_error(path))?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(Error::Checkpoint(
            "record is not a bounded regular file".into(),
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(io_error(path))?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error(path))?;
    if bytes.len() as u64 > limit {
        return Err(Error::Checkpoint("record grew beyond bound".into()));
    }
    Ok(bytes)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let staged = path.with_extension(format!("{}.staging", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&staged)
        .map_err(io_error(&staged))?;
    file.write_all(bytes).map_err(io_error(&staged))?;
    file.sync_all().map_err(io_error(&staged))?;
    fs::rename(&staged, path).map_err(io_error(path))?;
    let parent = path.parent().expect("checkpoint has a directory");
    File::open(parent)
        .map_err(io_error(parent))?
        .sync_all()
        .map_err(io_error(parent))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_write_is_not_a_completed_record_and_corruption_fails() {
        let root = std::env::temp_dir().join(format!("mtx-checkpoint-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let checkpoint = Checkpoint::open(&root, b"synthetic identity").unwrap();
        let path = checkpoint.path("session");
        fs::write(path.with_extension("staging"), b"partial").unwrap();
        assert!(
            checkpoint
                .load("session", &root.join("log"))
                .unwrap()
                .is_none()
        );
        atomic_write(&path, b"corrupt").unwrap();
        assert!(checkpoint.load("session", &root.join("log")).is_err());
        let other = Checkpoint::open(&root, b"changed grader or bot").unwrap();
        assert!(other.load("session", &root.join("log")).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn completed_report_restores_timeline_and_logs_without_running_the_bot() {
        let root = std::env::temp_dir().join(format!("mtx-checkpoint-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let checkpoint = Checkpoint::open(&root, b"identity").unwrap();
        assert!(Checkpoint::open(&root, b"identity").is_err());
        let report = crate::grade::tests::session(17.0);
        let log = root.join("bot.log");
        fs::write(&log, b"original trajectory").unwrap();
        checkpoint.save("session", &report, &log).unwrap();
        fs::remove_file(&log).unwrap();
        drop(checkpoint);
        let resumed = Checkpoint::open(&root, b"identity").unwrap();
        let restored = resumed.load("session", &log).unwrap().unwrap();
        assert_eq!(restored.pnl_usd, report.pnl_usd);
        assert_eq!(
            restored.timeline.start_mark_usd,
            report.timeline.start_mark_usd
        );
        assert_eq!(fs::read(&log).unwrap(), b"original trajectory");
        assert_eq!(
            serde_json::to_value(SavedSession::of(&restored)).unwrap(),
            serde_json::to_value(SavedSession::of(&report)).unwrap()
        );
        drop(resumed);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn public_directory_and_oversized_records_are_rejected() {
        let root = std::env::temp_dir().join(format!("mtx-checkpoint-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Checkpoint::open(&root, b"identity").is_err());
        let path = root.join("large");
        File::create(&path).unwrap().set_len(5).unwrap();
        assert!(bounded_read(&path, 4).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
