//! Framed append-only events. A torn or corrupt tail refuses recovery.
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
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

pub(super) fn initialize(path: &Path) -> Result<(), String> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())?;
    File::open(path.parent().unwrap_or(Path::new(".")))
        .and_then(|directory| directory.sync_all())
        .map_err(|error| error.to_string())
}

pub(super) fn read(path: &Path, checkpoint: u64) -> Result<Vec<Vec<u8>>, String> {
    let file = File::open(path).map_err(|error| format!("risk event log: {error}"))?;
    let mut bytes = Vec::new();
    file.take(LOG_BYTES_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > LOG_BYTES_MAX {
        return Err("risk event log too large".into());
    }
    let mut records = Vec::new();
    let mut offset = 0_usize;
    let mut expected = None;
    for _ in 0..EVENTS_MAX {
        if offset == bytes.len() {
            if expected.is_some_and(|next| next < checkpoint) {
                return Err("risk event log ends before checkpoint".into());
            }
            return Ok(records);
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
    if offset != bytes.len() {
        return Err("risk event count exceeded".into());
    }
    Ok(records)
}

pub(super) fn append(path: &Path, sequence: u64, payload: &[u8]) -> Result<(), String> {
    if payload.len() > EVENT_BYTES_MAX {
        return Err("risk event capacity exceeded".into());
    }
    let mut frame = Vec::with_capacity(HEADER_BYTES + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&sequence.to_le_bytes());
    frame.extend_from_slice(&checksum(sequence, payload));
    frame.extend_from_slice(payload);
    assert_eq!(frame.len(), HEADER_BYTES + payload.len());
    // Never recreate a lost log. The lifetime authority lock serializes writers.
    let mut file = OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    file.write_all(&frame)
        .and_then(|()| file.sync_data())
        .map_err(|error| error.to_string())
}

fn checksum(sequence: u64, payload: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(sequence.to_le_bytes());
    hash.update(payload);
    hash.finalize().into()
}
