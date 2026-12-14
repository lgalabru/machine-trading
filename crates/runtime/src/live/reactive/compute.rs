//! How much compute a reactive desk's cycles ask for, learned from what its
//! own cycles used.
//!
//! A leader ranks transactions by priority fee per *requested* compute
//! unit, so a cycle that asks for far more than it uses divides its bid.
//! A cycle can't be simulated before it is sent (it is built on the state
//! its trigger will leave, which the bank doesn't hold yet), so it starts
//! from each venue's round-trip budget ([`crate::venue::amm::Program::round_trip_compute_unit_limit`]),
//! the 99th percentile of every arbitrage through that venue. A two-swap
//! cycle uses a fraction of it: on 2026-12-14 a DLMM-then-Raydium cycle
//! asked for 200,000 units, bid 6,900 micro-lamports per unit, and lost to
//! a rival bidding 27,185 per unit with fewer lamports in all.
//!
//! The host reports every executed transaction's units, so the desk asks
//! about its own cycles ([`ComputeBudgets::sent`]) and keeps, per route (the
//! pool programs in order), what its recent successful cycles used. Once a
//! route has [`SAMPLES_MIN`] of them, a cycle on it asks for the most any of
//! them used plus [`MARGIN_BPS`], never more than the round-trip budget and
//! never less than [`LIMIT_FLOOR`]. A failed cycle teaches nothing: it
//! stopped early, at its slippage check or a stale account, and used less
//! than a successful one would.

use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::venue::amm::Program;

/// Most swaps in a cycle: a reactive cycle is two or three legs.
pub const LEGS_MAX: usize = 4;
/// Successful cycles remembered per route: enough that the most used among
/// them covers a heavy path (more bins or ticks crossed), few enough that a
/// route's limit follows its pools as they change.
pub const WINDOW: usize = 32;
/// Successful cycles a route needs before its limit is learned: below it,
/// one light cycle would set the limit for all.
pub const SAMPLES_MIN: usize = 8;
/// Headroom over the most a recent cycle used, in bps: a path through more
/// bins or ticks than any recent one costs more, and running out of compute
/// fails the cycle (free in a bundle, a base fee as a plain send).
pub const MARGIN_BPS: u32 = 2_500;
/// The least a cycle asks for: the compute budget, token account and close
/// instructions alone use about 30,000 units.
pub const LIMIT_FLOOR: u32 = 40_000;
/// Routes remembered at most: a desk watches a few dozen pools, which pair
/// into a few hundred routes at the most.
pub const ROUTES_MAX: usize = 256;
/// Cycles awaited at once at most: a desk keeps a handful of sends in
/// flight, and an outcome arrives within a few slots.
pub const AWAITED_MAX: usize = 1_024;

/// How long a cycle's outcome is awaited: past a blockhash's 150 blocks
/// (about 60 seconds) it can't land, and the host is no longer asked.
pub const AWAIT_FOR: Duration = Duration::from_secs(90);

const BPS: u32 = 10_000;

/// A transaction signature.
pub type Signature = [u8; 64];

/// A cycle's pool programs, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Route([Option<ProgramKey>; LEGS_MAX]);

/// A pool program, as a route stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ProgramKey(u8);

impl Route {
    /// The route through `programs`, in order; `None` past [`LEGS_MAX`].
    pub fn of(programs: impl IntoIterator<Item = Program>) -> Option<Route> {
        let mut legs = [None; LEGS_MAX];
        for (at, program) in programs.into_iter().enumerate() {
            *legs.get_mut(at)? = Some(ProgramKey(program as u8));
        }
        Some(Route(legs))
    }
}

/// What a desk's cycles used, per route.
#[derive(Debug, Default)]
pub struct ComputeBudgets {
    used: HashMap<Route, VecDeque<u32>>,
    /// The order routes were first learned in, to forget the oldest.
    learned: VecDeque<Route>,
    awaited: HashMap<Signature, Route>,
    /// The order cycles were sent in, and when, to forget the oldest
    /// unanswered.
    sent: VecDeque<(Signature, Instant)>,
}

impl ComputeBudgets {
    /// The units a cycle on `route` asks for: what recent cycles used, with
    /// headroom, once the route has [`SAMPLES_MIN`]; `budget` until then,
    /// and never above it.
    pub fn limit(&self, route: Route, budget: u32) -> u32 {
        assert!(budget >= LIMIT_FLOOR, "a budget covers the floor");
        let Some(used) = self
            .used
            .get(&route)
            .filter(|used| used.len() >= SAMPLES_MIN)
        else {
            return budget;
        };
        let most = used.iter().copied().max().expect("at least SAMPLES_MIN");
        let with_margin = u64::from(most) * u64::from(BPS + MARGIN_BPS) / u64::from(BPS);
        let limit = u32::try_from(with_margin)
            .unwrap_or(u32::MAX)
            .clamp(LIMIT_FLOOR, budget);
        assert!((LIMIT_FLOOR..=budget).contains(&limit));
        limit
    }

    /// A cycle on `route` was sent as `signature` at `now`: its outcome will
    /// teach the route. Returns the cycles no longer awaited, sent past
    /// [`AWAIT_FOR`] or the oldest past [`AWAITED_MAX`], which the host
    /// should stop being asked about.
    pub fn sent(&mut self, signature: Signature, route: Route, now: Instant) -> Vec<Signature> {
        if self.awaited.insert(signature, route).is_none() {
            self.sent.push_back((signature, now));
        }
        let mut forgotten = self.expire(now);
        while self.sent.len() > AWAITED_MAX {
            let (oldest, _) = self.sent.pop_front().expect("over the bound");
            self.awaited.remove(&oldest);
            forgotten.push(oldest);
        }
        assert!(self.awaited.len() <= AWAITED_MAX, "bounded awaited cycles");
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
        self.awaited.contains_key(signature)
    }

    /// The host ran `signature`, one of the desk's cycles: a success that
    /// used `units` teaches its route.
    pub fn ran(&mut self, signature: &Signature, succeeded: bool, units: u64) {
        let Some(route) = self.awaited.remove(signature) else {
            return;
        };
        self.sent.retain(|(sent, _)| sent != signature);
        let Ok(units) = u32::try_from(units) else {
            return;
        };
        if !succeeded || units == 0 {
            return;
        }
        if !self.used.contains_key(&route) {
            if self.learned.len() == ROUTES_MAX {
                let oldest = self.learned.pop_front().expect("full");
                self.used.remove(&oldest);
            }
            self.learned.push_back(route);
        }
        let used = self.used.entry(route).or_default();
        if used.len() == WINDOW {
            used.pop_front();
        }
        used.push_back(units);
        assert!(used.len() <= WINDOW, "bounded window");
        assert!(self.used.len() <= ROUTES_MAX, "bounded routes");
    }

    /// Routes learned, and cycles awaited: for the desk's minute log.
    pub fn sizes(&self) -> (usize, usize) {
        (self.used.len(), self.awaited.len())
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

    pub fn limit(&self, route: Route, budget: u32) -> u32 {
        self.lock().limit(route, budget)
    }

    pub fn sent(&self, signature: Signature, route: Route, now: Instant) -> Vec<Signature> {
        self.lock().sent(signature, route, now)
    }

    pub fn expire(&self, now: Instant) -> Vec<Signature> {
        self.lock().expire(now)
    }

    pub fn ran(&self, signature: &Signature, succeeded: bool, units: u64) {
        self.lock().ran(signature, succeeded, units);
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

    fn route() -> Route {
        Route::of([Program::MeteoraDlmm, Program::RaydiumClmm]).expect("two legs")
    }

    fn signature(n: u64) -> Signature {
        let mut signature = [0u8; 64];
        signature[..8].copy_from_slice(&n.to_le_bytes());
        signature
    }

    #[test]
    fn a_route_asks_for_its_budget_until_it_has_learned_enough() {
        let mut budgets = ComputeBudgets::default();
        for n in 0..(SAMPLES_MIN as u64 - 1) {
            budgets.sent(signature(n), route(), Instant::now());
            budgets.ran(&signature(n), true, 38_000);
        }
        assert_eq!(budgets.limit(route(), 200_000), 200_000, "too few");
        budgets.sent(signature(99), route(), Instant::now());
        budgets.ran(&signature(99), true, 42_000);
        // The most used, 42,000, with a quarter more.
        assert_eq!(budgets.limit(route(), 200_000), 52_500);
        let other = Route::of([Program::Whirlpool, Program::RaydiumClmm]).expect("two legs");
        assert_eq!(budgets.limit(other, 200_000), 200_000, "each route its own");
    }

    #[test]
    fn failures_and_strangers_teach_nothing_and_limits_stay_in_bounds() {
        let mut budgets = ComputeBudgets::default();
        for n in 0..(SAMPLES_MIN as u64) {
            budgets.sent(signature(n), route(), Instant::now());
            budgets.ran(&signature(n), false, 9_000);
        }
        budgets.ran(&signature(500), true, 9_000);
        assert_eq!(budgets.limit(route(), 200_000), 200_000, "nothing learned");
        for n in 0..(SAMPLES_MIN as u64) {
            budgets.sent(signature(n), route(), Instant::now());
            budgets.ran(&signature(n), true, 1_000);
        }
        assert_eq!(
            budgets.limit(route(), 200_000),
            LIMIT_FLOOR,
            "never below the floor"
        );
        for n in 100..(100 + SAMPLES_MIN as u64) {
            budgets.sent(signature(n), route(), Instant::now());
            budgets.ran(&signature(n), true, 190_000);
        }
        assert_eq!(
            budgets.limit(route(), 200_000),
            200_000,
            "never above the budget"
        );
    }

    #[test]
    fn awaited_cycles_and_windows_are_bounded() {
        let mut budgets = ComputeBudgets::default();
        for n in 0..(AWAITED_MAX as u64 + 10) {
            budgets.sent(signature(n), route(), Instant::now());
        }
        assert_eq!(budgets.sizes().1, AWAITED_MAX);
        assert!(!budgets.awaits(&signature(0)), "the oldest forgotten");
        assert!(budgets.awaits(&signature(AWAITED_MAX as u64 + 9)));
        for n in 0..(WINDOW as u64 + 5) {
            budgets.sent(signature(10_000 + n), route(), Instant::now());
            budgets.ran(
                &signature(10_000 + n),
                true,
                if n < 5 { 150_000 } else { 50_000 },
            );
        }
        // The heavy early cycles have left the window.
        assert_eq!(budgets.limit(route(), 200_000), 62_500);
        assert!(Route::of([Program::Whirlpool; LEGS_MAX + 1]).is_none());
    }

    #[test]
    fn a_cycle_unanswered_past_a_blockhash_lifetime_is_forgotten() {
        let mut budgets = ComputeBudgets::default();
        let at = Instant::now();
        assert!(budgets.sent(signature(1), route(), at).is_empty());
        assert!(budgets.expire(at + AWAIT_FOR / 2).is_empty());
        assert_eq!(budgets.expire(at + AWAIT_FOR), vec![signature(1)]);
        assert!(!budgets.awaits(&signature(1)));
        budgets.ran(&signature(1), true, 40_000);
        assert_eq!(budgets.sizes(), (0, 0), "a late answer teaches nothing");
    }
}
