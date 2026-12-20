//! Each reactive trigger's path to its send, stage by stage.
//!
//! A trigger a shred reader found carries the reader's stamps
//! ([`mtx_core::feed::ShredStamps`]), from the kernel's arrival of the shred
//! that made it readable; the runtime adds its own, and the desk its stages
//! through the send. Every stage of every trigger lands here, by source, in
//! bounded reservoirs of the most recent: a strategy's status reports their
//! percentiles, and the table is logged once a minute while triggers come.
//! A trigger the validator or the replay scan delivered has no reader
//! stamps: its stages start at the desk's ring.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use mtx_core::{
    control::{
        AccountRole, HotReads, ReadFallback, ReadMiss, StageTiming, TriggerSource, TriggerStage,
    },
    feed::ShredStamps,
};
use strum::{EnumCount, IntoEnumIterator};

/// Triggers each stage's percentiles are taken over: the most recent. At a
/// few decided triggers a minute, hours of them.
pub const SAMPLES_MAX: usize = 4_096;
/// How often the table is logged while triggers come.
const LOG_EVERY: Duration = Duration::from_secs(60);
/// Desks with timings at once: one per strategy, as the desks themselves.
const DESKS_MAX: usize = super::super::MARKETS_MAX;

/// When each point of one trigger's path was reached, on the runtime's
/// monotonic clock. `None` is a point the source doesn't pass, or not reached.
#[derive(Debug, Clone, Copy, Default)]
pub struct Points {
    pub arrived: Option<Instant>,
    pub taken: Option<Instant>,
    pub reader_sent: Option<Instant>,
    pub received: Option<Instant>,
    pub decoded: Option<Instant>,
    pub ring: Option<Instant>,
    pub woke: Option<Instant>,
    pub read: Option<Instant>,
    pub searched: Option<Instant>,
    pub built: Option<Instant>,
    /// The trigger's signature check was known, after the build.
    pub verdict: Option<Instant>,
    pub signed: Option<Instant>,
    pub sent: Option<Instant>,
    /// Quotes the route search took: logged beside the stages.
    pub quotes: Option<u64>,
}

impl Points {
    /// The reader's and the runtime's wall-clock stamps on this clock, from
    /// one paired sample of both clocks taken now: on the same host the two
    /// advance together, so the conversion is exact to the sample's cost.
    pub fn with_stamps(mut self, stamps: Option<&ShredStamps>) -> Self {
        let Some(stamps) = stamps else {
            return self;
        };
        let (now, now_ns) = (Instant::now(), ShredStamps::now_ns());
        let at = |ns: u64| -> Option<Instant> {
            (ns > 0).then(|| now - Duration::from_nanos(now_ns.saturating_sub(ns)))
        };
        self.arrived = at(stamps.arrived_ns);
        self.taken = at(stamps.taken_ns);
        self.reader_sent = at(stamps.sent_ns);
        self.received = at(stamps.received_ns);
        self.decoded = at(stamps.decoded_ns);
        self
    }

    /// Each stage these points time, in microseconds: a stage whose ends
    /// weren't both reached, or ran backwards across the clock conversion,
    /// is left out.
    pub fn stages(&self, source: TriggerSource) -> Vec<(TriggerStage, u64)> {
        let span = |from: Option<Instant>, to: Option<Instant>| -> Option<u64> {
            let (from, to) = (from?, to?);
            let elapsed = to.checked_duration_since(from)?;
            Some(u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX))
        };
        let start = match source {
            TriggerSource::ShredReader => self.arrived.or(self.ring),
            TriggerSource::Validator | TriggerSource::Replay => self.ring,
        };
        let stages = TriggerStage::iter().filter_map(|stage| {
            let micros = match stage {
                TriggerStage::KernelToReader => span(self.arrived, self.taken),
                TriggerStage::Reader => span(self.taken, self.reader_sent),
                TriggerStage::Socket => span(self.reader_sent, self.received),
                TriggerStage::Decode => span(self.received, self.decoded),
                TriggerStage::ToRing => span(self.decoded, self.ring),
                TriggerStage::Wake => span(self.ring, self.woke),
                TriggerStage::Read => span(self.woke, self.read),
                TriggerStage::Search => span(self.read, self.searched),
                TriggerStage::Build => span(self.searched, self.built),
                TriggerStage::Verdict => span(self.built, self.verdict),
                TriggerStage::Sign => span(self.verdict.or(self.built), self.signed),
                TriggerStage::Send => span(self.signed, self.sent),
                TriggerStage::Total => span(start, self.sent),
            };
            micros.map(|micros| (stage, micros))
        });
        stages.collect()
    }
}

/// The most recent samples of one stage of one source.
#[derive(Debug, Default)]
struct Reservoir {
    samples: Vec<u64>,
    next: usize,
}

impl Reservoir {
    fn record(&mut self, micros: u64) {
        if self.samples.len() < SAMPLES_MAX {
            self.samples.push(micros);
        } else {
            self.samples[self.next] = micros;
        }
        self.next = (self.next + 1) % SAMPLES_MAX;
        assert!(self.samples.len() <= SAMPLES_MAX);
    }

    /// Its count and p50, p90 and p99, or `None` with no sample.
    fn percentiles(&self) -> Option<(u64, u64, u64, u64)> {
        if self.samples.is_empty() {
            return None;
        }
        let mut sorted = self.samples.clone();
        sorted.sort_unstable();
        let at = |percent: usize| sorted[(sorted.len() - 1) * percent / 100];
        Some((sorted.len() as u64, at(50), at(90), at(99)))
    }
}

/// One desk's stage timings, every source and stage.
#[derive(Debug)]
pub struct StageTimings {
    name: String,
    inner: Mutex<Inner>,
}

#[derive(Debug)]
struct Inner {
    /// `TriggerSource::COUNT * TriggerStage::COUNT` reservoirs, by
    /// [`slot`].
    table: Vec<Reservoir>,
    /// Quotes a trigger's search took, by source.
    quotes: Vec<Reservoir>,
    /// How the desk's reads were answered, since it started.
    reads: ReadCounts,
    /// The desk's last minute of triggers turned away by the slot bound.
    candidates: Option<mtx_core::control::CandidateCounts>,
    logged: Instant,
}

/// The desk's reads by how they were answered. The keys are of closed sets,
/// so each map holds at most `ReadMiss::COUNT * (AccountRole::COUNT + 1)`.
#[derive(Debug, Default)]
struct ReadCounts {
    hot: u64,
    fallbacks: HashMap<(ReadMiss, Option<AccountRole>), u64>,
    wallet_hot: u64,
    wallet_fallbacks: HashMap<(ReadMiss, Option<AccountRole>), u64>,
}

const READ_KEYS_MAX: usize = ReadMiss::COUNT * (AccountRole::COUNT + 1);

impl ReadCounts {
    fn snapshot(&self) -> HotReads {
        let rows = |map: &HashMap<(ReadMiss, Option<AccountRole>), u64>| {
            let mut rows: Vec<ReadFallback> = map
                .iter()
                .map(|(&(reason, role), &count)| ReadFallback {
                    reason,
                    role,
                    count,
                })
                .collect();
            rows.sort_by_key(|row| std::cmp::Reverse(row.count));
            rows
        };
        HotReads {
            hot: self.hot,
            fallbacks: rows(&self.fallbacks),
            wallet_hot: self.wallet_hot,
            wallet_fallbacks: rows(&self.wallet_fallbacks),
        }
    }
}

fn slot(source: TriggerSource, stage: TriggerStage) -> usize {
    let at = source as usize * TriggerStage::COUNT + stage as usize;
    assert!(at < TriggerSource::COUNT * TriggerStage::COUNT);
    at
}

impl StageTimings {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            inner: Mutex::new(Inner {
                table: (0..TriggerSource::COUNT * TriggerStage::COUNT)
                    .map(|_| Reservoir::default())
                    .collect(),
                quotes: (0..TriggerSource::COUNT)
                    .map(|_| Reservoir::default())
                    .collect(),
                reads: ReadCounts::default(),
                candidates: None,
                logged: Instant::now(),
            }),
        }
    }

    /// Record one trigger's `points`, and log the table if a minute passed.
    pub fn record(&self, source: TriggerSource, points: &Points) {
        let stages = points.stages(source);
        let mut inner = self.inner.lock().expect("timings never poisoned");
        for (stage, micros) in stages {
            inner.table[slot(source, stage)].record(micros);
        }
        if let Some(quotes) = points.quotes {
            inner.quotes[source as usize].record(quotes);
        }
        if inner.logged.elapsed() >= LOG_EVERY {
            inner.logged = Instant::now();
            log(&self.name, &table_of(&inner), &inner.quotes);
            let reads = inner.reads.snapshot();
            tracing::info!(strategy = %self.name, hot = reads.hot,
                fallbacks = ?reads.fallbacks.iter().map(|f| (f.reason, f.role, f.count)).collect::<Vec<_>>(),
                wallet_hot = reads.wallet_hot,
                wallet_fallbacks = ?reads.wallet_fallbacks.iter().map(|f| (f.reason, f.role, f.count)).collect::<Vec<_>>(),
                "reactive reads");
        }
    }

    /// Count one decision's pool read: from the cache at once, or read
    /// through for `miss`'s reason and kind of account.
    pub fn read(&self, miss: Option<(ReadMiss, Option<AccountRole>)>) {
        let mut inner = self.inner.lock().expect("timings never poisoned");
        let reads = &mut inner.reads;
        match miss {
            None => reads.hot += 1,
            Some(key) => *reads.fallbacks.entry(key).or_default() += 1,
        }
        assert!(reads.fallbacks.len() <= READ_KEYS_MAX, "closed sets");
    }

    /// Keep the desk's last minute of triggers the slot bound turned away.
    pub fn candidates(&self, counts: mtx_core::control::CandidateCounts) {
        self.inner
            .lock()
            .expect("timings never poisoned")
            .candidates = Some(counts);
    }

    /// Count one wallet account's read, as [`StageTimings::read`].
    pub fn wallet_read(&self, role: AccountRole, miss: Option<ReadMiss>) {
        let mut inner = self.inner.lock().expect("timings never poisoned");
        let reads = &mut inner.reads;
        match miss {
            None => reads.wallet_hot += 1,
            Some(reason) => {
                *reads
                    .wallet_fallbacks
                    .entry((reason, Some(role)))
                    .or_default() += 1
            }
        }
        assert!(reads.wallet_fallbacks.len() <= READ_KEYS_MAX, "closed sets");
    }

    /// Every stage with a sample, by source then stage.
    pub fn table(&self) -> Vec<StageTiming> {
        table_of(&self.inner.lock().expect("timings never poisoned"))
    }
}

fn table_of(inner: &Inner) -> Vec<StageTiming> {
    TriggerSource::iter()
        .flat_map(|source| TriggerStage::iter().map(move |stage| (source, stage)))
        .filter_map(|(source, stage)| {
            let (count, p50_us, p90_us, p99_us) = inner.table[slot(source, stage)].percentiles()?;
            Some(StageTiming {
                source,
                stage,
                count,
                p50_us,
                p90_us,
                p99_us,
            })
        })
        .collect()
}

fn log(name: &str, table: &[StageTiming], quotes: &[Reservoir]) {
    for source in TriggerSource::iter() {
        let line: Vec<String> = table
            .iter()
            .filter(|row| row.source == source)
            .map(|row| {
                format!(
                    "{:?} {}/{}/{}",
                    row.stage, row.p50_us, row.p90_us, row.p99_us
                )
            })
            .collect();
        if line.is_empty() {
            continue;
        }
        let count = table
            .iter()
            .find(|row| row.source == source && row.stage == TriggerStage::Total)
            .map_or(0, |row| row.count);
        let quotes = quotes[source as usize]
            .percentiles()
            .map(|(_, p50, p90, p99)| format!("{p50}/{p90}/{p99}"));
        tracing::info!(strategy = name, source = ?source, triggers = count,
            stages_us_p50_p90_p99 = %line.join(", "),
            search_quotes_p50_p90_p99 = quotes.as_deref().unwrap_or("-"),
            "reactive stage timings");
    }
}

/// Each strategy's desk timings, by name, for its status.
static TIMINGS: LazyLock<Mutex<HashMap<String, Arc<StageTimings>>>> =
    LazyLock::new(Default::default);

/// `name`'s timings, made the first time: a desk started again keeps its
/// samples.
pub fn of(name: &str) -> Arc<StageTimings> {
    let mut timings = TIMINGS.lock().expect("timings never poisoned");
    if !timings.contains_key(name) && timings.len() >= DESKS_MAX {
        // A bound on strategies elsewhere keeps this unreached; past it, a
        // desk times into a table nobody reports rather than grow this one.
        tracing::warn!(strategy = name, "reactive timings past their bound");
        return Arc::new(StageTimings::new(name));
    }
    timings
        .entry(name.to_string())
        .or_insert_with(|| Arc::new(StageTimings::new(name)))
        .clone()
}

/// `name`'s desk reads, `None` for a strategy with no desk or none yet.
pub fn hot_reads(name: &str) -> Option<HotReads> {
    let timings = TIMINGS.lock().expect("timings never poisoned");
    let reads = timings
        .get(name)?
        .inner
        .lock()
        .expect("timings never poisoned")
        .reads
        .snapshot();
    let is_empty = reads.hot == 0 && reads.fallbacks.is_empty() && reads.wallet_hot == 0;
    (!is_empty || !reads.wallet_fallbacks.is_empty()).then_some(reads)
}

/// `name`'s last minute of triggers the slot bound turned away.
pub fn candidates(name: &str) -> Option<mtx_core::control::CandidateCounts> {
    let timings = TIMINGS.lock().expect("timings never poisoned");
    timings
        .get(name)?
        .inner
        .lock()
        .expect("timings never poisoned")
        .candidates
}

/// `name`'s stage timings, empty for a strategy with no desk.
pub fn table(name: &str) -> Vec<StageTiming> {
    let timings = TIMINGS.lock().expect("timings never poisoned");
    timings
        .get(name)
        .map_or_else(Vec::new, |timings| timings.table())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(origin: Instant, micros: u64) -> Option<Instant> {
        Some(origin + Duration::from_micros(micros))
    }

    #[test]
    fn a_shred_readers_trigger_is_timed_from_the_kernel_to_the_send() {
        let origin = Instant::now();
        let points = Points {
            arrived: at(origin, 0),
            taken: at(origin, 10),
            reader_sent: at(origin, 100),
            received: at(origin, 106),
            decoded: at(origin, 110),
            ring: at(origin, 115),
            woke: at(origin, 125),
            read: at(origin, 525),
            searched: at(origin, 545),
            built: at(origin, 600),
            verdict: at(origin, 605),
            signed: at(origin, 615),
            sent: at(origin, 900),
            quotes: Some(84),
        };
        let stages = points.stages(TriggerSource::ShredReader);
        let of = |stage| stages.iter().find(|(s, _)| *s == stage).map(|(_, us)| *us);
        assert_eq!(stages.len(), TriggerStage::COUNT, "every stage");
        assert_eq!(of(TriggerStage::KernelToReader), Some(10));
        assert_eq!(of(TriggerStage::Socket), Some(6));
        assert_eq!(of(TriggerStage::Read), Some(400));
        assert_eq!(of(TriggerStage::Verdict), Some(5));
        assert_eq!(of(TriggerStage::Sign), Some(10), "after the verdict");
        assert_eq!(of(TriggerStage::Send), Some(285));
        assert_eq!(of(TriggerStage::Total), Some(900));
        let sum: u64 = stages
            .iter()
            .filter(|(stage, _)| *stage != TriggerStage::Total)
            .map(|(_, us)| us)
            .sum();
        assert_eq!(sum, 900, "the stages add up to the whole path");
    }

    #[test]
    fn reads_are_counted_by_reason_and_kind() {
        let name = "reads-are-counted";
        assert_eq!(hot_reads(name), None, "no desk yet");
        let timings = of(name);
        timings.read(None);
        let miss = (ReadMiss::NotHeld, Some(AccountRole::TickArray));
        timings.read(Some(miss));
        timings.read(Some(miss));
        timings.read(Some((ReadMiss::FeedBehind, None)));
        timings.wallet_read(AccountRole::SettlementBalance, None);
        timings.wallet_read(AccountRole::TokenAccount, Some(ReadMiss::Unwatched));
        let reads = hot_reads(name).expect("counted");
        assert_eq!((reads.hot, reads.wallet_hot), (1, 1));
        assert_eq!(
            reads.fallbacks[0],
            ReadFallback {
                reason: ReadMiss::NotHeld,
                role: Some(AccountRole::TickArray),
                count: 2
            },
            "the most frequent first"
        );
        assert_eq!(reads.fallbacks.len(), 2);
        assert_eq!(
            reads.wallet_fallbacks[0].role,
            Some(AccountRole::TokenAccount)
        );
    }

    #[test]
    fn the_validators_trigger_is_timed_from_the_ring_and_unreached_points_are_left_out() {
        let origin = Instant::now();
        let points = Points {
            ring: at(origin, 0),
            woke: at(origin, 20),
            read: at(origin, 420),
            ..Points::default()
        };
        let stages = points.stages(TriggerSource::Validator);
        assert_eq!(
            stages,
            vec![(TriggerStage::Wake, 20), (TriggerStage::Read, 400)],
            "nothing sent: no total"
        );
    }

    #[test]
    fn stamps_convert_to_the_monotonic_clock_and_zero_is_unreached() {
        let now_ns = ShredStamps::now_ns();
        let stamps = ShredStamps {
            arrived_ns: now_ns - 2_000_000,
            taken_ns: now_ns - 1_000_000,
            sent_ns: 0,
            received_ns: now_ns,
            decoded_ns: now_ns,
            verified_ns: now_ns,
        };
        let points = Points::default().with_stamps(Some(&stamps));
        let (arrived, taken) = (points.arrived.unwrap(), points.taken.unwrap());
        let gap = taken.duration_since(arrived);
        assert!(
            gap >= Duration::from_micros(999) && gap <= Duration::from_micros(1_001),
            "{gap:?}"
        );
        assert!(points.reader_sent.is_none());
        assert!(points.received.unwrap() <= Instant::now());
    }

    #[test]
    fn a_reservoir_keeps_the_most_recent_and_reports_percentiles() {
        let timings = StageTimings::new("synthetic");
        let origin = Instant::now();
        for micros in 0..(SAMPLES_MAX as u64 + 100) {
            let points = Points {
                ring: at(origin, 0),
                woke: at(origin, micros),
                ..Points::default()
            };
            timings.record(TriggerSource::Replay, &points);
        }
        let table = timings.table();
        let [row] = table.as_slice() else {
            panic!("{table:?}");
        };
        assert_eq!(
            (row.source, row.stage),
            (TriggerSource::Replay, TriggerStage::Wake)
        );
        assert_eq!(row.count, SAMPLES_MAX as u64, "bounded");
        assert!(row.p50_us >= 100, "the oldest were dropped: {row:?}");
        assert!(row.p50_us <= row.p90_us && row.p90_us <= row.p99_us);
    }
}
