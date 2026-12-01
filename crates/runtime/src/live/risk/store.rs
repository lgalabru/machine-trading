//! Bounded atomic snapshots with a lifetime process lock.
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

/// A full ledger is capped at 8 MiB, including completed signature evidence.
const SNAPSHOT_BYTES_MAX: u64 = 8 * 1024 * 1024;

pub(super) struct Store {
    path: PathBuf,
    // Lock a separate inode: replacing the snapshot must not release ownership.
    _lock: File,
    failed: bool,
    created: bool,
    sequence: u64,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, String> {
        let path_lock = path.with_extension("lock");
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path_lock);
        let (lock, created) = match opened {
            Ok(lock) => (lock, true),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path_lock)
                    .map_err(|error| error.to_string())?,
                false,
            ),
            Err(error) => return Err(error.to_string()),
        };
        lock.try_lock()
            .map_err(|error| format!("risk ledger already owned: {error}"))?;
        Ok(Self {
            path: path.into(),
            _lock: lock,
            failed: false,
            created,
            sequence: 0,
        })
    }

    pub fn is_failed(&self) -> bool {
        self.failed
    }

    pub fn read(&self) -> Result<Option<Vec<u8>>, String> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if self.created {
                    return Ok(None);
                }
                return Err(
                    "risk snapshot missing for an existing authority; refusing to reset accounting"
                        .into(),
                );
            }
            Err(error) => return Err(error.to_string()),
        };
        let mut bytes = Vec::new();
        file.take(SNAPSHOT_BYTES_MAX + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > SNAPSHOT_BYTES_MAX {
            return Err("risk snapshot too large".into());
        }
        Ok(Some(bytes))
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.failed {
            return Err("risk storage fault requires restart".into());
        }
        if bytes.len() as u64 > SNAPSHOT_BYTES_MAX {
            return Err("risk snapshot too large".into());
        }
        if let Err(error) = self.replace(bytes) {
            // Rename may have succeeded before a directory fsync failed. Stop
            // using the old in-memory state until disk is read on restart.
            self.failed = true;
            return Err(error.to_string());
        }
        Ok(())
    }

    pub fn initialize_log(&self) -> Result<(), String> {
        super::wal::initialize(&self.path.with_extension("wal"))
    }

    pub fn events(&mut self) -> Result<Vec<Vec<u8>>, String> {
        let events = super::wal::read(&self.path.with_extension("wal"))?;
        self.sequence = events.len() as u64;
        Ok(events)
    }

    pub fn append(&mut self, event: &[u8]) -> Result<(), String> {
        if self.failed {
            return Err("risk storage fault requires restart".into());
        }
        if let Err(error) =
            super::wal::append(&self.path.with_extension("wal"), self.sequence, event)
        {
            self.failed = true;
            return Err(error);
        }
        self.sequence += 1;
        Ok(())
    }

    fn replace(&self, bytes: &[u8]) -> std::io::Result<()> {
        let temporary = self.path.with_extension("pending");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .mode(0o600)
            .truncate(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, &self.path)?;
        let parent = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(parent)?.sync_all()
    }
}
