//! How much compute a reactive desk's cycles ask for, learned from what its
//! own cycles' swaps used.
//!
//! A leader ranks transactions by priority fee per *requested* compute
//! unit, so a cycle that asks for far more than it uses divides its bid.
//! A cycle can't be simulated before it is sent (it is built on the state
//! its trigger will leave, which the bank doesn't hold yet), so each swap
//! starts from a share of its venue's round-trip budget
//! ([`crate::venue::amm::Program::round_trip_compute_unit_limit`]), the 99th
//! percentile of every arbitrage through that venue. A swap uses a
//! fraction of it: on 2026-12-14 a DLMM swap in a cycle used 43,635 units
//! and an Orca one 34,117, where each was budgeted 60,000 and 80,000.
//!
//! The host reports how each of the desk's cycles ran, with the units each
//! top-level instruction that succeeded used, as its log says
//! ([`super::outcomes::succeeded_instructions`]). A swap that succeeded ran
//! in full, even in a cycle that failed at a later swap, so every such
//! swap teaches its venue: the desk keeps, per venue, what its last
//! [`WINDOW`] successful swaps used. Once a venue has [`SAMPLES_MIN`] of
//! them, a swap there is priced at the most any used plus [`MARGIN_BPS`];
//! until then at its share of the round-trip budget. A swap that failed
//! teaches nothing: it stopped early, at its slippage check or a stale
//! account. The token accounts and the close around the swaps keep their
//! fixed overhead. The total never exceeds the cycle's whole budget and
//! never falls below [`LIMIT_FLOOR`].
//!
//! Until 2026-12-14 a desk learned per route (the pool programs in order)
//! and only from cycles that succeeded whole: a desk whose cycles all lost
//! their races never learned anything.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

use super::outcomes::ProgramId;
use crate::venue::amm::Program;

/// Successful swaps remembered per venue: enough that the most used among
/// them covers a heavy path (more bins or ticks crossed), few enough that a
/// venue's price follows its pools as they change.
pub const WINDOW: usize = 32;
/// Successful swaps a venue needs before its price is learned: below it,
/// one light swap would set the price for all.
pub const SAMPLES_MIN: usize = 8;
/// Headroom over the most a recent swap used, in bps: a path through more
/// bins or ticks than any recent one costs more, and running out of compute
/// fails the cycle (free in a bundle, a base fee as a plain send).
pub const MARGIN_BPS: u32 = 2_500;
/// The least a cycle asks for: the compute budget, token account and close
/// instructions alone use about 30,000 units.
pub const LIMIT_FLOOR: u32 = 40_000;
/// Cycles awaited at once at most: a desk keeps a handful of sends in
/// flight, and an outcome arrives within a few slots.
pub const AWAITED_MAX: usize = 1_024;
/// How long a cycle's outcome is awaited: past a blockhash's 150 blocks
/// (about 60 seconds) it can't land, and the host is no longer asked.
pub const AWAIT_FOR: Duration = Duration::from_secs(90);

const BPS: u32 = 10_000;

/// A transaction signature.
pub type Signature = [u8; 64];

/// What a desk's cycles' swaps used, per venue.
#[derive(Debug, Default)]
pub struct ComputeBudgets {
    /// Bounded by the venues there are, each window by [`WINDOW`].
    used: HashMap<Program, VecDeque<u32>>,
    awaited: HashSet<Signature>,
    /// The order cycles were sent in, and when, to forget the oldest
    /// unanswered.
    sent: VecDeque<(Signature, Instant)>,
}

impl ComputeBudgets {
    /// The units a cycle asks for: each of its `swaps` (venue, and its
    /// share of the round-trip budget) at what recent swaps there used,
    /// with headroom, once the venue has [`SAMPLES_MIN`], else at its
    /// share; plus `overhead` for the instructions around them; at most
    /// `ceiling`, the cycle's whole budget, and at least [`LIMIT_FLOOR`].
    pub fn limit(&self, swaps: &[(Program, u32)], overhead: u32, ceiling: u32) -> u32 {
        assert!(ceiling >= LIMIT_FLOOR, "a budget covers the floor");
        let swaps_units: u64 = swaps
            .iter()
            .map(|&(program, share)| u64::from(self.learned(program).unwrap_or(share)))
            .sum();
        let wanted = swaps_units + u64::from(overhead);
        let limit = u32::try_from(wanted)
            .unwrap_or(u32::MAX)
            .clamp(LIMIT_FLOOR, ceiling);
        assert!((LIMIT_FLOOR..=ceiling).contains(&limit));
        limit
    }

    /// What a swap on `program` is priced at, once learned.
    fn learned(&self, program: Program) -> Option<u32> {
        let used = self
            .used
            .get(&program)
            .filter(|used| used.len() >= SAMPLES_MIN)?;
        let most = used.iter().copied().max().expect("at least SAMPLES_MIN");
        let with_margin = u64::from(most) * u64::from(BPS + MARGIN_BPS) / u64::from(BPS);
        Some(u32::try_from(with_margin).unwrap_or(u32::MAX))
    }

    /// A cycle was sent as `signature` at `now`: its outcome will teach its
    /// venues. Returns the cycles no longer awaited, sent past
    /// [`AWAIT_FOR`] or the oldest past [`AWAITED_MAX`], which the host
    /// should stop being asked about.
    pub fn sent(&mut self, signature: Signature, now: Instant) -> Vec<Signature> {
        if self.awaited.insert(signature) {
            self.sent.push_back((signature, now));
        }
        let mut forgotten = self.expire(now);
        while self.sent.len() > AWAITED_MAX {
            let (oldest, _) = self.sent.pop_front().expect("over the bound");
            self.awaited.remove(&oldest);
            forgotten.push(oldest);
        }
        assert!(self.awaited.len() <= AWAITED_MAX, "bounded awaited cycles");
        assert_eq!(self.awaited.len(), self.sent.len(), "one entry each");
        forgotten
    }

    /// Stop awaiting cycles sent past [`AWAIT_FOR`] before `now`: they can't
    /// land. Returns them.
    pub fn expire(&mut self, now: Instant) -> Vec<Signature> {
        let mut expired = Vec::new();
        while let Some((signature, at)) = self.sent.front() {
            if now.saturating_duration_since(*at) < AWAIT_FOR {
                break;
            }
            self.awaited.remove(signature);
            expired.push(*signature);
            self.sent.pop_front();
        }
        expired
    }

    /// Whether `signature` is one of the desk's own cycles, awaited.
    pub fn awaits(&self, signature: &Signature) -> bool {
        self.awaited.contains(signature)
    }

    /// The host ran `signature`, one of the desk's cycles, whose top-level
    /// instructions that succeeded used `instructions`: each swap among
    /// them teaches its venue.
    pub fn ran(&mut self, signature: &Signature, instructions: &[(ProgramId, u32)]) {
        if !self.awaited.remove(signature) {
            return;
        }
        self.sent.retain(|(sent, _)| sent != signature);
        self.learn(instructions);
    }

    /// Top-level instructions that succeeded used `instructions`, on chain
    /// or in a simulation ([`super::estimate`]): each swap among them
    /// teaches its venue.
    pub fn learn(&mut self, instructions: &[(ProgramId, u32)]) {
        for &(id, units) in instructions {
            let Some(program) = Program::of_id(&solana_pubkey::Pubkey::new_from_array(id)) else {
                continue;
            };
            if units == 0 {
                continue;
            }
            let used = self.used.entry(program).or_default();
            if used.len() == WINDOW {
                used.pop_front();
            }
            used.push_back(units);
            assert!(used.len() <= WINDOW, "bounded window");
        }
    }

    /// Venues learned, and cycles awaited: for the desk's minute log.
    pub fn sizes(&self) -> (usize, usize) {
        let learned = self
            .used
            .values()
            .filter(|used| used.len() >= SAMPLES_MIN)
            .count();
        (learned, self.awaited.len())
    }
}

/// A desk's compute budgets, shared by its loop and its sends, with the
/// asker its cycles' outcomes come back under: apart from its triggers', so
/// they never count in a trigger kind's landing rate.
#[derive(Debug)]
pub struct CycleCompute {
    pub asker: super::outcomes::Asker,
    budgets: Mutex<ComputeBudgets>,
}

impl CycleCompute {
    pub fn new(asker: super::outcomes::Asker) -> CycleCompute {
        CycleCompute {
            asker,
            budgets: Mutex::new(ComputeBudgets::default()),
        }
    }

    pub fn limit(&self, swaps: &[(Program, u32)], overhead: u32, ceiling: u32) -> u32 {
        self.lock().limit(swaps, overhead, ceiling)
    }

    pub fn sent(&self, signature: Signature, now: Instant) -> Vec<Signature> {
        self.lock().sent(signature, now)
    }

    pub fn expire(&self, now: Instant) -> Vec<Signature> {
        self.lock().expire(now)
    }

    pub fn ran(&self, signature: &Signature, instructions: &[(ProgramId, u32)]) {
        self.lock().ran(signature, instructions);
    }

    pub fn learn(&self, instructions: &[(ProgramId, u32)]) {
        self.lock().learn(instructions);
    }

    pub fn sizes(&self) -> (usize, usize) {
        self.lock().sizes()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ComputeBudgets> {
        self.budgets.lock().expect("compute budgets never poisoned")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OVERHEAD: u32 = 40_000;

    fn signature(n: u64) -> Signature {
        let mut signature = [0u8; 64];
        signature[..8].copy_from_slice(&n.to_le_bytes());
        signature
    }

    fn swap(program: Program, units: u32) -> (ProgramId, u32) {
        (program.id().to_bytes(), units)
    }

    /// A DLMM-then-PumpSwap cycle at a 40% share of each venue's budget.
    fn cycle() -> [(Program, u32); 2] {
        [(Program::MeteoraDlmm, 60_000), (Program::PumpSwap, 40_000)]
    }

    #[test]
    fn a_venue_is_priced_at_its_share_until_its_swaps_teach_it() {
        let mut budgets = ComputeBudgets::default();
        let ata = (
            solana_pubkey::pubkey!("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL").to_bytes(),
            18_040,
        );
        for n in 0..(SAMPLES_MIN as u64 - 1) {
            budgets.sent(signature(n), Instant::now());
            budgets.ran(&signature(n), &[ata, swap(Program::MeteoraDlmm, 38_000)]);
        }
        assert_eq!(
            budgets.limit(&cycle(), OVERHEAD, 140_000),
            140_000,
            "too few"
        );
        budgets.sent(signature(99), Instant::now());
        budgets.ran(&signature(99), &[swap(Program::MeteoraDlmm, 42_000)]);
        // DLMM at the most used, 42,000, with a quarter more; PumpSwap
        // still at its share.
        assert_eq!(
            budgets.limit(&cycle(), OVERHEAD, 140_000),
            52_500 + 40_000 + OVERHEAD
        );
        assert_eq!(
            budgets.sizes().0,
            1,
            "one venue learned, the account program not"
        );
    }

    #[test]
    fn strangers_teach_nothing_and_limits_stay_in_bounds() {
        let mut budgets = ComputeBudgets::default();
        budgets.ran(&signature(500), &[swap(Program::MeteoraDlmm, 9_000)]);
        assert_eq!(budgets.sizes(), (0, 0), "not awaited: nothing learned");
        for n in 0..(SAMPLES_MIN as u64) {
            budgets.sent(signature(n), Instant::now());
            budgets.ran(
                &signature(n),
                &[
                    swap(Program::MeteoraDlmm, 0),
                    swap(Program::PumpSwap, 1_000),
                ],
            );
        }
        assert_eq!(
            budgets.limit(&[(Program::PumpSwap, 40_000)], 0, 140_000),
            LIMIT_FLOOR,
            "never below the floor"
        );
        assert_eq!(
            budgets.limit(&cycle(), OVERHEAD, 140_000),
            60_000 + 1_250 + OVERHEAD,
            "a swap reported using nothing teaches nothing"
        );
        for n in 100..(100 + SAMPLES_MIN as u64) {
            budgets.sent(signature(n), Instant::now());
            budgets.ran(&signature(n), &[swap(Program::PumpSwap, 190_000)]);
        }
        assert_eq!(
            budgets.limit(&cycle(), OVERHEAD, 140_000),
            140_000,
            "never above the budget"
        );
    }

    #[test]
    fn awaited_cycles_and_windows_are_bounded() {
        let mut budgets = ComputeBudgets::default();
        for n in 0..(AWAITED_MAX as u64 + 10) {
            budgets.sent(signature(n), Instant::now());
        }
        assert_eq!(budgets.sizes().1, AWAITED_MAX);
        assert!(!budgets.awaits(&signature(0)), "the oldest forgotten");
        assert!(budgets.awaits(&signature(AWAITED_MAX as u64 + 9)));
        for n in 0..(WINDOW as u64 + 5) {
            budgets.sent(signature(10_000 + n), Instant::now());
            let units = if n < 5 { 150_000 } else { 50_000 };
            budgets.ran(&signature(10_000 + n), &[swap(Program::Whirlpool, units)]);
        }
        // The heavy early swaps have left the window.
        assert_eq!(
            budgets.limit(&[(Program::Whirlpool, 80_000)], 0, 200_000),
            62_500
        );
    }

    #[test]
    fn a_cycle_unanswered_past_a_blockhash_lifetime_is_forgotten() {
        let mut budgets = ComputeBudgets::default();
        let at = Instant::now();
        assert!(budgets.sent(signature(1), at).is_empty());
        assert!(budgets.expire(at + AWAIT_FOR / 2).is_empty());
        assert_eq!(budgets.expire(at + AWAIT_FOR), vec![signature(1)]);
        assert!(!budgets.awaits(&signature(1)));
        budgets.ran(&signature(1), &[swap(Program::MeteoraDlmm, 40_000)]);
        assert_eq!(budgets.sizes(), (0, 0), "a late answer teaches nothing");
    }
}
