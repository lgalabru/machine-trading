//! Signature checks off the capture thread.
//!
//! A transaction found in shreds goes to the runtime at once as a
//! candidate (`mtx_core::feed::datagram::Kind::Candidate`), and its fee
//! payer's signature is checked here, on a thread of its own: the check is
//! the largest part of a found transaction's work (42 µs at the median,
//! about 300 µs at the 90th percentile on a mainnet node, 2026-12-20), and
//! the runtime can read and search while it runs. The verdict follows as
//! the candidate's own bytes with their kind rewritten, verified or forged,
//! so the runtime never signs on a transaction this check refused.
//!
//! When the queue is full the check runs inline, on the caller's thread,
//! counted: a verdict is never skipped.

use std::{
    os::unix::net::UnixDatagram,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
};

use mtx_core::feed::datagram::{Kind, set_kind};

/// Checks waiting at most: the reader sends a few hundred transactions a
/// second and a check takes tens of microseconds, so the queue only fills
/// if the checker stalls, for seconds.
pub const QUEUE_MAX: usize = 1_024;
/// Forged signatures waiting for the capture thread at most: a few in a
/// hundred candidates are forged (misread bytes, mostly), and it takes them
/// at every packet.
pub const FORGED_MAX: usize = 1_024;
/// Check durations kept between two reports: minutes of checks.
pub const SAMPLES_MAX: usize = 1 << 18;

/// One candidate's check, and the datagram sent for it.
#[derive(Debug)]
pub struct Check {
    pub payer: [u8; 32],
    pub signature: [u8; 64],
    /// The bytes the signature covers.
    pub message: Vec<u8>,
    /// The candidate's datagram, as sent: its kind is rewritten for the
    /// verdict.
    pub datagram: Vec<u8>,
}

/// What the checks found since the reader started.
#[derive(Debug, Default)]
pub struct Counts {
    pub verified: AtomicU64,
    pub forged: AtomicU64,
    /// Checks run on the caller's thread: the queue was full.
    pub inline: AtomicU64,
    /// Verdicts the runtime's socket didn't take.
    pub send_failed: AtomicU64,
}

/// The checker: its queue, its thread, and what it found.
pub struct Verifier {
    shared: Arc<Shared>,
    queue: Option<mpsc::SyncSender<Check>>,
    forged: mpsc::Receiver<[u8; 64]>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    socket: UnixDatagram,
    path: String,
    counts: Counts,
    /// Microseconds each check took, for the reader's report.
    took_us: Mutex<Vec<u32>>,
    forged: mpsc::SyncSender<[u8; 64]>,
}

impl Verifier {
    /// A checker sending its verdicts to the runtime's socket at `path`,
    /// its thread on `core` when given.
    pub fn start(path: &str, core: Option<usize>) -> Result<Self, String> {
        // Never block on a slow runtime: a verdict it misses leaves its
        // candidate unsigned, as a late one would.
        let socket = UnixDatagram::unbound().map_err(|e| e.to_string())?;
        socket.set_nonblocking(true).map_err(|e| e.to_string())?;
        let (forged_sender, forged) = mpsc::sync_channel(FORGED_MAX);
        let shared = Arc::new(Shared {
            socket,
            path: path.to_string(),
            counts: Counts::default(),
            took_us: Mutex::new(Vec::new()),
            forged: forged_sender,
        });
        let (queue, checks) = mpsc::sync_channel::<Check>(QUEUE_MAX);
        let worker = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("shredtap-verify".into())
                .spawn(move || {
                    if let Some(core) = core {
                        crate::pin::current_thread(core);
                    }
                    // Ends when the verifier drops its sender.
                    for check in checks {
                        shared.settle(check);
                    }
                })
                .map_err(|e| e.to_string())?
        };
        Ok(Self {
            shared,
            queue: Some(queue),
            forged,
            worker: Some(worker),
        })
    }

    /// Check `check` on the checker's thread, or on this one if its queue
    /// is full or it stopped.
    pub fn check(&self, check: Check) {
        let queue = self.queue.as_ref().expect("the queue lives until drop");
        match queue.try_send(check) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(check) | mpsc::TrySendError::Disconnected(check)) => {
                self.shared.counts.inline.fetch_add(1, Ordering::Relaxed);
                self.shared.settle(check);
            }
        }
    }

    /// The signatures found forged since the last call, at most
    /// [`FORGED_MAX`]: their candidates may be read again from another copy.
    pub fn forged(&self) -> impl Iterator<Item = [u8; 64]> + '_ {
        self.forged.try_iter().take(FORGED_MAX)
    }

    pub fn counts(&self) -> &Counts {
        &self.shared.counts
    }

    /// The check durations since the last call, in microseconds.
    pub fn took_us(&self) -> Vec<u32> {
        // Poisoned: the checker panicked mid-record; the samples are only a
        // report, so it starts again.
        match self.shared.took_us.lock() {
            Ok(mut took) => std::mem::take(&mut *took),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        }
    }
}

impl Drop for Verifier {
    fn drop(&mut self) {
        // Closing the queue ends the worker's loop once it drained.
        self.queue.take();
        if let Some(worker) = self.worker.take() {
            // A worker that panicked has nothing left to send: its panic was
            // printed already.
            let _ = worker.join();
        }
    }
}

impl Shared {
    /// Check one candidate and send its verdict.
    fn settle(&self, mut check: Check) {
        let started = std::time::Instant::now();
        let is_signed = crate::scan::signed(&check.payer, &check.signature, &check.message);
        let took = u32::try_from(started.elapsed().as_micros()).unwrap_or(u32::MAX);
        // Poisoned: a sample is left out; the verdict still goes.
        if let Ok(mut samples) = self.took_us.lock()
            && samples.len() < SAMPLES_MAX
        {
            samples.push(took);
        }
        let kind = if is_signed {
            self.counts.verified.fetch_add(1, Ordering::Relaxed);
            Kind::Verified
        } else {
            self.counts.forged.fetch_add(1, Ordering::Relaxed);
            // Full: the capture thread hasn't taken the last thousand; this
            // one's other copies stay skipped, as before the checks moved.
            let _ = self.forged.try_send(check.signature);
            Kind::Forged
        };
        assert!(
            set_kind(&mut check.datagram, kind),
            "a candidate's datagram is one of ours"
        );
        if self.socket.send_to(&check.datagram, &self.path).is_err() {
            self.counts.send_failed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mtx_core::feed::{DeshredTransaction, datagram};

    #[test]
    fn a_verdict_follows_each_candidate_and_a_forged_one_comes_back() {
        let dir = std::env::temp_dir().join(format!("mtx-shredtap-verify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("runtime.sock");
        let runtime = UnixDatagram::bind(&path).unwrap();
        runtime
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        let message = b"a message".to_vec();
        let signature = ed25519_dalek::Signer::sign(&key, &message).to_bytes();
        let candidate = |signature: [u8; 64]| {
            datagram::encode(
                &DeshredTransaction {
                    slot: 1,
                    signature,
                    account_keys: vec![key.verifying_key().to_bytes()],
                    instructions: Vec::new(),
                    shreds: None,
                    stamps: Some(Default::default()),
                },
                Kind::Candidate,
            )
            .unwrap()
        };
        let verifier = Verifier::start(path.to_str().unwrap(), None).unwrap();
        let mut forged_signature = signature;
        forged_signature[0] ^= 1;
        for signature in [signature, forged_signature] {
            verifier.check(Check {
                payer: key.verifying_key().to_bytes(),
                signature,
                message: message.clone(),
                datagram: candidate(signature),
            });
        }
        let mut buffer = [0u8; 2048];
        let mut verdicts = Vec::new();
        for _ in 0..2 {
            let received = runtime.recv(&mut buffer).unwrap();
            let (transaction, kind) = datagram::decode(&buffer[..received]).unwrap();
            verdicts.push((transaction.signature, kind));
        }
        assert_eq!(
            verdicts,
            [
                (signature, Kind::Verified),
                (forged_signature, Kind::Forged)
            ]
        );
        assert_eq!(verifier.forged().collect::<Vec<_>>(), [forged_signature]);
        assert_eq!(verifier.counts().verified.load(Ordering::Relaxed), 1);
        assert_eq!(verifier.counts().forged.load(Ordering::Relaxed), 1);
        assert_eq!(verifier.took_us().len(), 2);
        drop(verifier);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
