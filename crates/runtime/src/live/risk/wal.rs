//! Framed append-only events. A torn or corrupt tail refuses recovery.
//!
//! The log is written in place into zeros already on disk, through one
//! handle kept open: a synced append then flushes only its data, never
//! the file's size or extents, which on a validator's busy disk cost a
//! journal commit each (a synced append took 45 µs at the median and 711 at
//! p99 on a mainnet node, written in place 21 and 85, 2026-12-20). The
//! zeros after the last event are its end; anything else that isn't a
//! whole event still refuses recovery. A clean stop cuts the zeros off.
use std::{
    fs::{File, OpenOptions},
    io::Read,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::Path,
};

use sha2::{Digest, Sha256};

/// More than three events per retained transaction, plus operator holds.
const EVENTS_MAX: u64 = 16_384;
/// A settlement contains at most 256 bounded account changes.
const EVENT_BYTES_MAX: usize = 128 * 1024;
const HEADER_BYTES: usize = 44; // Length, sequence, SHA-256 of sequence and payload.
/// Checkpoints at 8 MiB leave room for a bounded event and a retained prefix.
const LOG_BYTES_MAX: u64 = 32 * 1024 * 1024;
/// Zeros written ahead of the log's end at a time: about 1,700 typical
/// events, so extending it (and syncing its size) is rare. A bounded event
/// always fits in one extension.
pub(super) const PREALLOCATE_BYTES: u64 = 1024 * 1024;
/// Zeros written per call while preallocating.
const ZEROS_BYTES: usize = 64 * 1024;

pub(super) fn initialize(path: &Path) -> Result<(), String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| error.to_string())?;
    preallocate(&file, 0, PREALLOCATE_BYTES).map_err(|error| error.to_string())?;
    File::open(path.parent().unwrap_or(Path::new(".")))
        .and_then(|directory| directory.sync_all())
        .map_err(|error| error.to_string())
}

/// Write zeros over `[from, to)` and sync them with the file's size: the
/// region a later append writes in place.
pub(super) fn preallocate(file: &File, from: u64, to: u64) -> std::io::Result<()> {
    assert!(from <= to && to <= LOG_BYTES_MAX, "a bounded log");
    let zeros = [0_u8; ZEROS_BYTES];
    let mut at = from;
    while at < to {
        let len = usize::try_from((to - at).min(ZEROS_BYTES as u64)).expect("a chunk");
        file.write_all_at(&zeros[..len], at)?;
        at += len as u64;
    }
    file.sync_all()
}

pub(super) fn read(path: &Path, checkpoint: u64) -> Result<Vec<Vec<u8>>, String> {
    let file = File::open(path).map_err(|error| format!("risk event log: {error}"))?;
    let bytes = read_bounded(&file)?;
    scan(&bytes, checkpoint).map(|(records, _)| records)
}

fn read_bounded(file: &File) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    file.take(LOG_BYTES_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > LOG_BYTES_MAX {
        return Err("risk event log too large".into());
    }
    Ok(bytes)
}

/// The events of `bytes` from `checkpoint` on, and the offset its last one
/// ends at: where zeros, or the file, begin.
fn scan(bytes: &[u8], checkpoint: u64) -> Result<(Vec<Vec<u8>>, usize), String> {
    let mut records = Vec::new();
    let mut offset = 0_usize;
    let mut expected = None;
    // Only zeros left: the log's preallocated end, never a torn event, which
    // leaves a header or payload that isn't all zeros.
    let is_end = |offset: usize| bytes[offset..].iter().all(|byte| *byte == 0);
    for _ in 0..EVENTS_MAX {
        if is_end(offset) {
            if expected.is_some_and(|next| next < checkpoint) {
                return Err("risk event log ends before checkpoint".into());
            }
            return Ok((records, offset));
        }
        let header = bytes
            .get(offset..offset + HEADER_BYTES)
            .ok_or("torn risk event header")?;
        let size = u32::from_le_bytes(header[..4].try_into().expect("four bytes")) as usize;
        if size > EVENT_BYTES_MAX {
            return Err("risk event too large".into());
        }
        let recorded = u64::from_le_bytes(header[4..12].try_into().expect("eight bytes"));
        let sequence = expected.unwrap_or(recorded);
        if expected.is_none() && recorded > checkpoint {
            return Err("risk event checkpoint gap".into());
        }
        if recorded != sequence {
            return Err("risk event sequence mismatch".into());
        }
        offset += HEADER_BYTES;
        let payload = bytes
            .get(offset..offset + size)
            .ok_or("torn risk event payload")?;
        if checksum(sequence, payload).as_slice() != &header[12..44] {
            return Err("risk event checksum mismatch".into());
        }
        if sequence >= checkpoint {
            records.push(payload.to_vec());
        }
        expected = Some(sequence.checked_add(1).ok_or("risk sequence exhausted")?);
        offset += size;
    }
    if is_end(offset) {
        return Ok((records, offset));
    }
    Err("risk event count exceeded".into())
}

/// The log, open for appends in place: its handle, where its events end and
/// how far zeros run.
pub(super) struct Log {
    file: File,
    path: std::path::PathBuf,
    end: u64,
    capacity: u64,
}

impl Log {
    /// Open the log at `path` for appends after its last event. Never
    /// creates one: a lost log refuses.
    pub(super) fn open(path: &Path) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|error| format!("risk event log: {error}"))?;
        let bytes = read_bounded(&file)?;
        let (_, end) = scan(&bytes, 0)?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
            end: end as u64,
            capacity: bytes.len() as u64,
        })
    }

    /// Append one event in place and sync its data.
    pub(super) fn append(&mut self, sequence: u64, payload: &[u8]) -> Result<(), String> {
        if payload.len() > EVENT_BYTES_MAX {
            return Err("risk event capacity exceeded".into());
        }
        // Never write into a log that was removed or replaced at its path:
        // its events would be lost to a recovery reading the path.
        let held = self.file.metadata().map_err(|error| error.to_string())?;
        let at_path =
            std::fs::metadata(&self.path).map_err(|error| format!("risk event log: {error}"))?;
        if held.nlink() == 0 || (held.dev(), held.ino()) != (at_path.dev(), at_path.ino()) {
            return Err("risk event log was removed or replaced".into());
        }
        let mut frame = Vec::with_capacity(HEADER_BYTES + payload.len());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&sequence.to_le_bytes());
        frame.extend_from_slice(&checksum(sequence, payload));
        frame.extend_from_slice(payload);
        assert_eq!(frame.len(), HEADER_BYTES + payload.len());
        let end = self.end + frame.len() as u64;
        if end > LOG_BYTES_MAX {
            return Err("risk event log too large".into());
        }
        if end > self.capacity {
            let capacity = (end + PREALLOCATE_BYTES).min(LOG_BYTES_MAX);
            preallocate(&self.file, self.capacity, capacity).map_err(|error| error.to_string())?;
            self.capacity = capacity;
        }
        assert!(end <= self.capacity, "an append lands in zeros on disk");
        self.file
            .write_all_at(&frame, self.end)
            .and_then(|()| self.file.sync_data())
            .map_err(|error| error.to_string())?;
        self.end = end;
        Ok(())
    }

    /// Cut the zeros off after the last event, synced: a runtime before
    /// preallocation reads the log a clean stop leaves.
    pub(super) fn trim(&mut self) -> std::io::Result<()> {
        self.file.set_len(self.end)?;
        self.file.sync_all()?;
        self.capacity = self.end;
        Ok(())
    }
}

fn checksum(sequence: u64, payload: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(sequence.to_le_bytes());
    hash.update(payload);
    hash.finalize().into()
}

#[cfg(test)]
mod preallocation_tests {
    use super::*;

    fn log_path(name: &str) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "mtx-wal-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        directory.join("risk.wal")
    }

    #[test]
    fn events_written_in_place_read_back_and_zeros_end_the_log() {
        let path = log_path("in-place");
        initialize(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), PREALLOCATE_BYTES);
        let mut log = Log::open(&path).unwrap();
        for sequence in 0..3 {
            log.append(sequence, format!("event {sequence}").as_bytes())
                .unwrap();
        }
        assert_eq!(
            read(&path, 0).unwrap(),
            [
                b"event 0".to_vec(),
                b"event 1".to_vec(),
                b"event 2".to_vec()
            ]
        );
        // Reopened, the next append goes after the last event.
        let mut log = Log::open(&path).unwrap();
        log.append(3, b"event 3").unwrap();
        assert_eq!(read(&path, 2).unwrap().len(), 2, "from the checkpoint on");
        // A clean stop cuts the zeros: the log is exactly its events, as a
        // runtime before preallocation wrote it.
        log.trim().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_ne!(bytes.last(), Some(&0));
        assert_eq!(read(&path, 0).unwrap().len(), 4);
    }

    #[test]
    fn a_torn_event_amid_the_zeros_still_refuses_recovery() {
        let path = log_path("torn");
        initialize(&path).unwrap();
        let mut log = Log::open(&path).unwrap();
        log.append(0, b"whole").unwrap();
        // A header written without its payload: the payload reads as zeros.
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        let end = (HEADER_BYTES + 5) as u64;
        let mut header = Vec::new();
        header.extend_from_slice(&(9_u32).to_le_bytes());
        header.extend_from_slice(&1_u64.to_le_bytes());
        header.extend_from_slice(&checksum(1, b"nine byte"));
        file.write_all_at(&header, end).unwrap();
        assert_eq!(read(&path, 0), Err("risk event checksum mismatch".into()));
        // A stray byte past the last event is no end either.
        let path = log_path("stray");
        initialize(&path).unwrap();
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.write_all_at(&[7], 100).unwrap();
        assert!(read(&path, 0).is_err());
    }

    #[test]
    fn an_append_extends_the_zeros_and_refuses_a_replaced_log() {
        let path = log_path("extends");
        initialize(&path).unwrap();
        let mut log = Log::open(&path).unwrap();
        let payload = vec![1_u8; 100 * 1024];
        for sequence in 0..12 {
            log.append(sequence, &payload).unwrap();
        }
        assert!(std::fs::metadata(&path).unwrap().len() > PREALLOCATE_BYTES);
        assert_eq!(read(&path, 0).unwrap().len(), 12);
        // Moved aside and replaced: the held log is no longer the path's.
        std::fs::rename(&path, path.with_extension("moved")).unwrap();
        std::fs::write(&path, b"").unwrap();
        assert!(log.append(12, b"lost").unwrap_err().contains("replaced"));
    }
}
