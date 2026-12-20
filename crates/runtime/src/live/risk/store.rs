//! Bounded atomic snapshots with a lifetime process lock.
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

/// Bound 4,096 receipts plus 128 scopes of 64 retained accounts and asset flows.
// Checkpoint well before the 16,384-frame recovery bound, amortizing snapshots.
const CHECKPOINT_EVENTS: u32 = 1_024;
pub(super) const SNAPSHOT_BYTES_MAX: u64 = 32 * 1024 * 1024;
/// Checkpoint before the 32 MiB physical WAL bound, even for large settlements.
const CHECKPOINT_BYTES: u64 = 8 * 1024 * 1024;
/// Past these, the send path checkpoints itself: the background checkpoint
/// runs four times a second, so it is behind by this much only if it
/// failed or stalled, and the log's 16,384-event and 32 MiB bounds still
/// have room.
const CHECKPOINT_EVENTS_OVERDUE: u32 = 4 * CHECKPOINT_EVENTS;
const CHECKPOINT_BYTES_OVERDUE: u64 = 2 * CHECKPOINT_BYTES;

pub(super) struct Store {
    path: PathBuf,
    // Lock a separate inode: replacing the snapshot must not release ownership.
    _lock: File,
    failed: bool,
    created: bool,
    sequence: u64,
    events_since_checkpoint: u32,
    bytes_since_checkpoint: u64,
    /// The log open for appends, from the first append after it was read
    /// or replaced.
    log: Option<super::wal::Log>,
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
            events_since_checkpoint: 0,
            bytes_since_checkpoint: 0,
            log: None,
        })
    }

    pub fn is_failed(&self) -> bool {
        self.failed
    }

    pub fn read(&self) -> Result<Option<Vec<u8>>, String> {
        self.read_bounded(SNAPSHOT_BYTES_MAX)
    }

    pub fn read_bounded(&self, limit: u64) -> Result<Option<Vec<u8>>, String> {
        if limit == 0 || limit > SNAPSHOT_BYTES_MAX {
            return Err("invalid risk snapshot read bound".into());
        }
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
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > limit {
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

    pub fn events(&mut self, checkpoint: u64) -> Result<Vec<Vec<u8>>, String> {
        let events = super::wal::read(&self.path.with_extension("wal"), checkpoint)?;
        self.sequence = checkpoint
            .checked_add(events.len() as u64)
            .ok_or("risk sequence exhausted")?;
        // Recovery may have skipped a previous checkpoint's retained prefix.
        // Checkpoint on the first subsequent mutation to bound the physical log.
        self.events_since_checkpoint = if self.sequence == 0 {
            0
        } else {
            CHECKPOINT_EVENTS
        };
        Ok(events)
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Whether the log is past what a checkpoint off the send path should
    /// have kept it under: the send path then checkpoints itself, so the
    /// log stays bounded however the background one fares.
    pub fn checkpoint_overdue(&self) -> bool {
        self.events_since_checkpoint >= CHECKPOINT_EVENTS_OVERDUE
            || self.bytes_since_checkpoint >= CHECKPOINT_BYTES_OVERDUE
    }

    /// Where the snapshot is: a checkpoint off the lock writes it there
    /// ([`write_snapshot`]).
    pub fn snapshot_path(&self) -> &Path {
        &self.path
    }

    pub fn is_writable(&self) -> bool {
        !self.failed
    }

    /// A snapshot written off the lock failed: the store refuses every
    /// later write until a restart reads the disk, as an inline failure does.
    pub fn fail(&mut self) {
        self.failed = true;
    }

    /// Finish a checkpoint whose snapshot at `sequence` is already on disk
    /// ([`write_snapshot`]): replace the log with one holding only the
    /// events from `sequence` on, those appended while the snapshot was
    /// written. Either log is valid against the snapshot on a crash: the
    /// old one holds every event, the new one those the snapshot lacks.
    pub fn rotate(&mut self, sequence: u64) -> Result<(), String> {
        if self.failed {
            return Err("risk storage fault requires restart".into());
        }
        assert!(sequence <= self.sequence, "a snapshot of events appended");
        let log_path = self.path.with_extension("wal");
        let tail = match self.log.as_ref() {
            Some(log) => log.tail_from(sequence),
            None => super::wal::Log::open(&log_path, self.sequence)
                .and_then(|log| log.tail_from(sequence)),
        };
        let tail = match tail {
            Ok(tail) => tail,
            Err(error) => {
                self.failed = true;
                return Err(error);
            }
        };
        let temporary = self.path.with_extension("wal.pending");
        self.log = None;
        let result = (|| -> std::io::Result<()> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temporary)?;
            std::os::unix::fs::FileExt::write_all_at(&file, &tail, 0)?;
            let end = tail.len() as u64;
            super::wal::preallocate(&file, end, end + super::wal::PREALLOCATE_BYTES)?;
            std::fs::rename(&temporary, &log_path)?;
            File::open(self.path.parent().unwrap_or(Path::new(".")))?.sync_all()
        })();
        if let Err(error) = result {
            self.failed = true;
            return Err(error.to_string());
        }
        self.events_since_checkpoint = u32::try_from(self.sequence - sequence).unwrap_or(u32::MAX);
        self.bytes_since_checkpoint = tail.len() as u64;
        Ok(())
    }

    pub fn checkpoint_due(&self) -> bool {
        self.events_since_checkpoint >= CHECKPOINT_EVENTS
            || self.bytes_since_checkpoint >= CHECKPOINT_BYTES
    }

    pub fn checkpoint(&mut self, bytes: &[u8]) -> Result<(), String> {
        if let Err(error) = File::open(self.path.with_extension("wal")) {
            self.failed = true;
            return Err(format!("risk event log: {error}"));
        }
        self.write(bytes)?;
        // The snapshot is durable before removing its WAL prefix. On a crash,
        // either old or empty WAL is valid against the published sequence.
        let temporary = self.path.with_extension("wal.pending");
        // The replaced log's handle goes: the next append opens the new one.
        self.log = None;
        let result = (|| -> std::io::Result<()> {
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temporary)?;
            super::wal::preallocate(&file, 0, super::wal::PREALLOCATE_BYTES)?;
            std::fs::rename(&temporary, self.path.with_extension("wal"))?;
            File::open(self.path.parent().unwrap_or(Path::new(".")))?.sync_all()
        })();
        if let Err(error) = result {
            self.failed = true;
            return Err(error.to_string());
        }
        self.events_since_checkpoint = 0;
        self.bytes_since_checkpoint = 0;
        Ok(())
    }

    pub fn append(&mut self, event: &[u8]) -> Result<(), String> {
        self.sequence
            .checked_add(1)
            .ok_or("risk sequence exhausted")?;
        if self.failed {
            return Err("risk storage fault requires restart".into());
        }
        let appended = match self.log.as_mut() {
            Some(log) => log.append(self.sequence, event),
            None => super::wal::Log::open(&self.path.with_extension("wal"), self.sequence)
                .and_then(|log| self.log.insert(log).append(self.sequence, event)),
        };
        if let Err(error) = appended {
            self.failed = true;
            return Err(error);
        }
        self.sequence = self
            .sequence
            .checked_add(1)
            .expect("sequence checked before append");
        self.events_since_checkpoint += 1;
        self.bytes_since_checkpoint = self
            .bytes_since_checkpoint
            .checked_add(event.len() as u64)
            .expect("bounded WAL bytes");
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

impl Drop for Store {
    /// A clean stop cuts the log's preallocated zeros, so a runtime from
    /// before preallocation can read it. A failed store is left as it is.
    fn drop(&mut self) {
        if self.failed {
            return;
        }
        let log = match self.log.as_mut() {
            Some(log) => Ok(log),
            None => super::wal::Log::open(&self.path.with_extension("wal"), self.sequence)
                .map(|log| self.log.insert(log)),
        };
        let trimmed = log.and_then(|log| log.trim().map_err(|error| error.to_string()));
        if let Err(error) = trimmed {
            // The log stays valid with its zeros; only an older runtime
            // would refuse it.
            tracing::warn!(%error, "the risk event log's preallocation wasn't cut");
        }
    }
}

/// Write `bytes` as the snapshot at `path`, atomically and durably: what a
/// checkpoint off the authority's lock does before [`Store::rotate`].
pub(super) fn write_snapshot(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() as u64 > SNAPSHOT_BYTES_MAX {
        return Err("risk snapshot too large".into());
    }
    let temporary = path.with_extension("pending");
    (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .mode(0o600)
            .truncate(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(parent)?.sync_all()
    })()
    .map_err(|error| error.to_string())
}
