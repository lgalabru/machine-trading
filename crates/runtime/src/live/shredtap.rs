//! Transactions from a process that reads turbine shreds itself.
//!
//! The validator hands the plugin a transaction rebuilt from shreds only
//! once its whole data set arrived, was verified and stored. A process on
//! the same host that reads shreds off the network (`mtx-shredtap`) can tell
//! of a transaction tens of milliseconds sooner. It sends each, signature
//! checked, as one datagram ([`mtx_core::feed::datagram`]) to a Unix socket
//! this listener owns; the listener hands it to the feed exactly as the
//! plugin hands the validator's, so a desk sees no difference but the time.
//! The validator's copy, later, is the same transaction and the ring drops
//! it ([`super::deshred`]).
//!
//! The socket's directory is the operator's: only a process of the
//! runtime's user should be able to write to it.

use std::{
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use super::feed::FeedSender;

/// How long a receive waits before the thread checks whether to stop: a
/// plugin reload waits for it at most this long.
const RECEIVE_WAIT: Duration = Duration::from_millis(100);
/// How often what the listener took and refused is logged: once a minute,
/// not once a datagram (a mismatched reader once wrote 40 a second).
const SUMMARY_EVERY: Duration = Duration::from_secs(60);
/// Distinct refusal reasons a summary counts: the decoder has fewer.
const REASONS_MAX: usize = 16;

/// The listener's settings, from the runtime's configuration.
#[derive(Debug, Clone, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ShredtapConfig {
    /// The Unix datagram socket the shred reader sends to.
    pub socket: PathBuf,
}

/// A running listener: stopped and joined when dropped.
#[derive(Debug)]
pub struct Listener {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Datagrams taken, and refused as malformed.
    pub counts: Arc<(AtomicU64, AtomicU64)>,
}

impl Listener {
    /// Bind `config.socket` (replacing a stale one) and hand every
    /// transaction received to `feed`.
    pub fn start(config: &ShredtapConfig, feed: FeedSender) -> Result<Self, String> {
        let socket = bind(&config.socket)?;
        socket
            .set_read_timeout(Some(RECEIVE_WAIT))
            .map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let counts = Arc::new((AtomicU64::new(0), AtomicU64::new(0)));
        let thread = std::thread::Builder::new()
            .name("mtx-shredtap".into())
            .spawn({
                let (stop, counts) = (stop.clone(), counts.clone());
                move || receive(&socket, &feed, &stop, &counts)
            })
            .map_err(|e| e.to_string())?;
        tracing::info!(socket = %config.socket.display(), "listening for transactions read from shreds");
        Ok(Self {
            stop,
            thread: Some(thread),
            counts,
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            // A panicked receiver already logged; nothing to recover here.
            let _ = thread.join();
        }
    }
}

fn bind(path: &Path) -> Result<UnixDatagram, String> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    UnixDatagram::bind(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn receive(
    socket: &UnixDatagram,
    feed: &FeedSender,
    stop: &AtomicBool,
    counts: &(AtomicU64, AtomicU64),
) {
    let mut buffer = vec![0u8; mtx_core::feed::datagram::DESHRED_DATAGRAM_BYTES_MAX + 1];
    let mut window = Window::default();
    while !stop.load(Ordering::Acquire) {
        window.report_if_due();
        let received = match socket.recv(&mut buffer) {
            Ok(received) => received,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => {
                tracing::error!(error = %e, "the shred reader's socket failed; it stops");
                return;
            }
        };
        let received_ns = mtx_core::feed::ShredStamps::now_ns();
        match mtx_core::feed::datagram::decode(&buffer[..received]) {
            Ok(mut transaction) => {
                if let Some(stamps) = transaction.stamps.as_mut() {
                    stamps.received_ns = received_ns;
                    stamps.decoded_ns = mtx_core::feed::ShredStamps::now_ns();
                }
                counts.0.fetch_add(1, Ordering::Relaxed);
                window.taken += 1;
                feed.deshredded(transaction);
            }
            Err(reason) => {
                counts.1.fetch_add(1, Ordering::Relaxed);
                window.refused(reason);
            }
        }
    }
}

/// What the listener took and refused since its last summary.
#[derive(Debug)]
struct Window {
    started: std::time::Instant,
    taken: u64,
    /// Refusals by the decoder's reason, at most [`REASONS_MAX`] of them.
    refusals: Vec<(&'static str, u64)>,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            started: std::time::Instant::now(),
            taken: 0,
            refusals: Vec::new(),
        }
    }
}

impl Window {
    fn refused(&mut self, reason: &'static str) {
        if let Some((_, count)) = self.refusals.iter_mut().find(|(r, _)| *r == reason) {
            *count += 1;
        } else if self.refusals.len() < REASONS_MAX {
            self.refusals.push((reason, 1));
        }
        assert!(self.refusals.len() <= REASONS_MAX);
    }

    /// Logs the window once it is [`SUMMARY_EVERY`] old, and starts anew;
    /// says nothing for a quiet one.
    fn report_if_due(&mut self) {
        if self.started.elapsed() < SUMMARY_EVERY {
            return;
        }
        let refused: u64 = self.refusals.iter().map(|(_, count)| count).sum();
        if refused > 0 {
            tracing::warn!(
                taken = self.taken,
                refused,
                reasons = ?self.refusals,
                "the shred reader's datagrams, some refused"
            );
        } else if self.taken > 0 {
            tracing::info!(taken = self.taken, "the shred reader's datagrams");
        }
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::feed::{Watch, channel};

    #[test]
    fn a_datagram_reaches_the_ring_and_a_bad_one_is_counted() {
        let dir = std::env::temp_dir().join(format!("mtx-shredtap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tap.sock");
        let watched = [5u8; 32];
        let watch = Arc::new(Watch::new([watched]));
        let (sender, _receiver) = channel(watch.clone());
        let listener = Listener::start(
            &ShredtapConfig {
                socket: path.clone(),
            },
            sender,
        )
        .unwrap();
        let transaction = mtx_core::feed::DeshredTransaction {
            slot: 9,
            signature: [1; 64],
            account_keys: vec![[4; 32], watched],
            instructions: vec![mtx_core::feed::CompiledInstruction {
                program: 1,
                accounts: vec![0],
                data: vec![2],
            }],
            shreds: None,
            stamps: None,
        };
        let client = UnixDatagram::unbound().unwrap();
        client
            .send_to(
                &mtx_core::feed::datagram::encode(&transaction).unwrap(),
                &path,
            )
            .unwrap();
        client.send_to(b"not a datagram", &path).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while listener.counts.1.load(Ordering::Relaxed) == 0 && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(listener.counts.0.load(Ordering::Relaxed), 1);
        assert_eq!(listener.counts.1.load(Ordering::Relaxed), 1);
        let (read, _) = watch.deshreds.since(Some(0));
        let [got] = read.transactions.as_slice() else {
            panic!("one transaction in the ring");
        };
        // The listener stamps when it received and decoded it, in order;
        // the rest is the transaction as sent.
        let stamps = got.stamps.expect("a reader's datagram carries stamps");
        assert!(stamps.received_ns > 0 && stamps.received_ns <= stamps.decoded_ns);
        let unstamped = mtx_core::feed::DeshredTransaction {
            stamps: None,
            ..got.clone()
        };
        assert_eq!(unstamped, transaction);
        drop(listener);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refusals_are_counted_by_reason_within_a_bound() {
        let mut window = Window::default();
        for _ in 0..3 {
            window.refused("an index past the keys");
        }
        window.refused("truncated");
        assert_eq!(
            window.refusals,
            vec![("an index past the keys", 3), ("truncated", 1)]
        );
        const OTHERS: [&str; REASONS_MAX] = [
            "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "r13",
            "r14", "r15",
        ];
        for reason in OTHERS {
            window.refused(reason);
        }
        assert_eq!(window.refusals.len(), REASONS_MAX, "bounded");
        window.started -= SUMMARY_EVERY;
        window.report_if_due();
        assert!(
            window.refusals.is_empty() && window.taken == 0,
            "a new window"
        );
    }
}
