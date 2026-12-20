//! CPU profiles of the live runtime, taken on demand through the control
//! socket ([`Command::ProfileStart`](mtx_core::control::Command)): a
//! running plugin is profiled under its real load, with no restart, no
//! root and no `perf`, which a hardened host may forbid.
//!
//! **Never build it into a plugin a validator loads.** pprof-rs unwinds
//! each thread's stack from a SIGPROF handler, which is not
//! async-signal-safe: on an Agave validator (about 1,250 threads) it killed
//! the process within two minutes of `profile_start`, with no panic or log
//! line. Profile the runtime in a process of its own (the `hot_path_costs`
//! benchmark, a test harness, a sidecar), never the validator.
//!
//! Sampling is pprof-rs's SIGPROF timer over every thread of the process
//! (the validator's included), so a profile shows where the runtime's
//! threads spend their time in the same picture as what they contend
//! with. It is compiled in only with the `profiling` feature: a build
//! without it answers every start with why it can't.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mtx_core::control::ProfileStatus;

/// The highest sampling rate taken: pprof-rs's timer is a SIGPROF
/// interval, and past a few kHz the handler's own cost distorts the
/// profile it takes.
pub const FREQUENCY_HZ_MAX: u32 = 4_999;

/// The longest a profile runs before it stops by itself: ten minutes holds
/// hundreds of triggers, and a forgotten profile keeps costing the host.
pub const SECONDS_MAX: u32 = 600;

/// Profiles kept on disk: each stop writes two files, and the oldest go
/// once more are kept than this, so a host profiled often never fills.
pub const PROFILES_KEPT_MAX: usize = 32;

/// The profiler: at most one profile at a time.
pub struct Profiler {
    dir: PathBuf,
    active: Option<Active>,
    written: Vec<String>,
}

struct Active {
    #[cfg(feature = "profiling")]
    guard: pprof::ProfilerGuard<'static>,
    frequency_hz: u32,
    ends: Instant,
    ends_ms: u64,
}

impl Profiler {
    /// A profiler writing to `dir`, created when the first profile is.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            active: None,
            written: Vec::new(),
        }
    }

    pub fn status(&self) -> ProfileStatus {
        ProfileStatus {
            running: self.active.is_some(),
            frequency_hz: self.active.as_ref().map(|active| active.frequency_hz),
            ends_ms: self.active.as_ref().map(|active| active.ends_ms),
            written: self.written.clone(),
        }
    }

    /// Start sampling at `frequency_hz` for at most `seconds_max`.
    pub fn start(&mut self, frequency_hz: u32, seconds_max: u32) -> Result<ProfileStatus, String> {
        if self.active.is_some() {
            return Err("a profile is already running: stop it first".into());
        }
        if !(1..=FREQUENCY_HZ_MAX).contains(&frequency_hz) {
            return Err(format!(
                "frequency_hz {frequency_hz} outside 1..={FREQUENCY_HZ_MAX}"
            ));
        }
        if !(1..=SECONDS_MAX).contains(&seconds_max) {
            return Err(format!(
                "seconds_max {seconds_max} outside 1..={SECONDS_MAX}"
            ));
        }
        if !cfg!(feature = "profiling") {
            return Err("this runtime was built without the `profiling` feature".into());
        }
        let duration = Duration::from_secs(u64::from(seconds_max));
        let ends_ms = now_ms().saturating_add(u64::from(seconds_max) * 1_000);
        self.active = Some(Active {
            #[cfg(feature = "profiling")]
            guard: sample(frequency_hz)?,
            frequency_hz,
            ends: Instant::now() + duration,
            ends_ms,
        });
        tracing::info!(frequency_hz, seconds_max, "a CPU profile started");
        Ok(self.status())
    }

    /// Stop the running profile and write its flame graph and pprof
    /// profile under the profiler's directory.
    pub fn stop(&mut self) -> Result<ProfileStatus, String> {
        let active = self.active.take().ok_or("no profile is running")?;
        let stem = format!("runtime-{}", now_ms());
        let written = write(&self.dir, &stem, active)?;
        prune(&self.dir)?;
        tracing::info!(files = ?written, "a CPU profile was written");
        self.written = written;
        Ok(self.status())
    }

    /// Stop a profile past its time: called as the runtime goes about its
    /// slots, so a forgotten profile ends by itself.
    pub fn expire(&mut self) {
        let is_past = self
            .active
            .as_ref()
            .is_some_and(|active| Instant::now() >= active.ends);
        if !is_past {
            return;
        }
        if let Err(error) = self.stop() {
            tracing::warn!(%error, "a CPU profile past its time couldn't be written");
        }
    }
}

/// Every thread of the process sampled at `frequency_hz`.
#[cfg(feature = "profiling")]
fn sample(frequency_hz: u32) -> Result<pprof::ProfilerGuard<'static>, String> {
    pprof::ProfilerGuardBuilder::default()
        .frequency(i32::try_from(frequency_hz).expect("bounded by FREQUENCY_HZ_MAX"))
        // Unwinding through these while a thread holds their locks deadlocks
        // the sampled thread.
        .blocklist(&["libc", "libgcc", "pthread", "vdso"])
        .build()
        .map_err(|e| format!("the profiler wouldn't start: {e}"))
}

#[cfg(feature = "profiling")]
fn write(dir: &Path, stem: &str, active: Active) -> Result<Vec<String>, String> {
    use pprof::protos::Message;

    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let report = active
        .guard
        .report()
        .build()
        .map_err(|e| format!("the profile's report: {e}"))?;
    let svg = dir.join(format!("{stem}.svg"));
    let file = std::fs::File::create(&svg).map_err(|e| format!("{}: {e}", svg.display()))?;
    report
        .flamegraph(file)
        .map_err(|e| format!("the flame graph: {e}"))?;
    let profile = report
        .pprof()
        .map_err(|e| format!("the pprof profile: {e}"))?;
    let mut bytes = Vec::new();
    profile
        .encode(&mut bytes)
        .map_err(|e| format!("encoding the pprof profile: {e}"))?;
    let pb = dir.join(format!("{stem}.pb"));
    std::fs::write(&pb, bytes).map_err(|e| format!("{}: {e}", pb.display()))?;
    Ok(vec![svg.display().to_string(), pb.display().to_string()])
}

#[cfg(not(feature = "profiling"))]
fn write(_dir: &Path, _stem: &str, _active: Active) -> Result<Vec<String>, String> {
    unreachable!("a runtime without profiling never starts a profile")
}

/// Remove the oldest profiles past [`PROFILES_KEPT_MAX`] of each kind.
fn prune(dir: &Path) -> Result<(), String> {
    for extension in ["svg", "pb"] {
        let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut profiles: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension().is_some_and(|e| e == extension)
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("runtime-"))
            })
            .collect();
        // Named by their stop time in milliseconds: the name sorts by age.
        profiles.sort();
        let excess = profiles.len().saturating_sub(PROFILES_KEPT_MAX);
        for old in &profiles[..excess] {
            std::fs::remove_file(old).map_err(|e| format!("{}: {e}", old.display()))?;
        }
    }
    Ok(())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("mtx-profile-{}-{}", std::process::id(), now_ms()))
    }

    #[test]
    fn bounds_are_refused_before_anything_starts() {
        let mut profiler = Profiler::new(dir());
        for (hz, seconds) in [
            (0, 10),
            (FREQUENCY_HZ_MAX + 1, 10),
            (99, 0),
            (99, SECONDS_MAX + 1),
        ] {
            assert!(
                profiler.start(hz, seconds).is_err(),
                "{hz} Hz for {seconds} s"
            );
            assert!(!profiler.status().running);
        }
        assert!(profiler.stop().is_err(), "nothing to stop");
    }

    #[cfg(not(feature = "profiling"))]
    #[test]
    fn a_runtime_without_profiling_says_so() {
        let mut profiler = Profiler::new(dir());
        let refused = profiler.start(99, 10).unwrap_err();
        assert!(refused.contains("profiling"), "{refused}");
        assert!(!profiler.status().running);
    }

    #[cfg(feature = "profiling")]
    #[test]
    fn a_profile_writes_a_flame_graph_and_a_pprof_file_and_keeps_a_bounded_number() {
        let dir = dir();
        let mut profiler = Profiler::new(dir.clone());
        for round in 0..PROFILES_KEPT_MAX + 2 {
            profiler.start(499, 10).unwrap();
            assert!(profiler.start(499, 10).is_err(), "one at a time");
            // Some work to sample.
            let mut x = round as u64;
            for i in 0..200_000_u64 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(i);
            }
            std::hint::black_box(x);
            let status = profiler.stop().unwrap();
            assert_eq!(status.written.len(), 2);
            std::thread::sleep(Duration::from_millis(2));
        }
        let svgs = std::fs::read_dir(&dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|x| x == "svg")
            })
            .count();
        assert_eq!(svgs, PROFILES_KEPT_MAX);
    }
}
