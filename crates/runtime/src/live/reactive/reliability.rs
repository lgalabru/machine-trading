//! How often each kind of trigger lands: a trigger's kind is the set of
//! programs its transaction calls, and an arbitrage's leg conditional on a
//! venue mtx can't see reverts with it (a third of the time for the
//! commonest kind on 2026-12 mainnet), taking the move a cycle priced with
//! it. The desk weighs each trigger by its kind's landing rate
//! ([`mtx_core::reactive::TriggerReliability`]).
//!
//! Each kind keeps decayed counts of landings and reverts, so a kind whose
//! senders changed tactics is judged on its recent outcomes; a kind with
//! few outcomes leans on the configured prior.

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    time::{Duration, Instant},
};

use mtx_core::reactive::BPS;
use solana_pubkey::Pubkey;

use super::outcomes::Signature;

/// Kinds tracked at once at most: kinds are program sets, and the
/// triggers on a watch list of 64 tokens come from a few hundred bots.
pub const KINDS_MAX: usize = 512;
/// Triggers awaiting their outcome at most: as many as the host is asked
/// about ([`super::outcomes::ASKED_MAX`]).
pub const WAITING_MAX: usize = super::outcomes::ASKED_MAX;
/// How long a trigger's outcome is awaited: it runs within its slot, and
/// the host reports it as it replays; a trigger unreported after this ran
/// on a dropped fork, and says nothing about its kind.
pub const OUTCOME_WAIT: Duration = Duration::from_secs(10);
/// Each outcome scales a kind's earlier counts by this: about the last 70
/// outcomes of a kind weigh half of its estimate.
pub const DECAY: f64 = 0.99;
/// The weight of the prior, in outcomes: a kind's first two outcomes move
/// its estimate halfway from the prior.
pub const PRIOR_WEIGHT: f64 = 2.0;

/// A trigger's kind: a digest of the set of programs its transaction calls
/// at top level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Kind(u64);

impl Kind {
    pub fn of(programs: impl IntoIterator<Item = Pubkey>) -> Self {
        let set: BTreeSet<Pubkey> = programs.into_iter().collect();
        let mut hasher = DefaultHasher::new();
        set.hash(&mut hasher);
        Self(hasher.finish())
    }
}

#[derive(Debug, Clone, Copy)]
struct Counts {
    landed: f64,
    seen: f64,
    updated: Instant,
}

/// The landing rates of trigger kinds, and the triggers awaiting outcomes.
pub struct Reliability {
    prior_bps: u32,
    kinds: HashMap<Kind, Counts>,
    waiting: VecDeque<(Signature, Kind, Instant)>,
}

impl Reliability {
    pub fn new(prior_bps: u32) -> Self {
        assert!((1..=BPS).contains(&prior_bps), "a validated prior");
        Self {
            prior_bps,
            kinds: HashMap::new(),
            waiting: VecDeque::with_capacity(WAITING_MAX),
        }
    }

    /// `kind`'s landing rate, in bps.
    pub fn estimate(&self, kind: Kind) -> u32 {
        let prior = f64::from(self.prior_bps) / f64::from(BPS);
        let (landed, seen) = self
            .kinds
            .get(&kind)
            .map_or((0.0, 0.0), |c| (c.landed, c.seen));
        let rate = (landed + prior * PRIOR_WEIGHT) / (seen + PRIOR_WEIGHT);
        assert!((0.0..=1.0).contains(&rate), "a rate is a share");
        // Rounded down: never more confident than the counts.
        (rate * f64::from(BPS)).floor() as u32
    }

    /// Await `signature`'s outcome as one of `kind`. Returns whether it is
    /// awaited: past [`WAITING_MAX`] it isn't.
    pub fn wait(&mut self, signature: Signature, kind: Kind, now: Instant) -> bool {
        if self.waiting.len() >= WAITING_MAX {
            return false;
        }
        self.waiting.push_back((signature, kind, now));
        true
    }

    /// Take the reported `outcomes` in, and give up on triggers awaited past
    /// [`OUTCOME_WAIT`]. Returns the signatures given up on, which the host
    /// should stop being asked about.
    pub fn absorb(&mut self, outcomes: &[(Signature, bool)], now: Instant) -> Vec<Signature> {
        for (signature, landed) in outcomes {
            let Some(at) = self.waiting.iter().position(|(s, _, _)| s == signature) else {
                continue;
            };
            let (_, kind, _) = self.waiting.remove(at).expect("found above");
            self.observe(kind, *landed, now);
        }
        let mut expired = Vec::new();
        while let Some((signature, _, since)) = self.waiting.front() {
            if now.duration_since(*since) < OUTCOME_WAIT {
                break;
            }
            expired.push(*signature);
            self.waiting.pop_front();
        }
        assert!(self.waiting.len() <= WAITING_MAX, "bounded waiting");
        expired
    }

    fn observe(&mut self, kind: Kind, landed: bool, now: Instant) {
        if !self.kinds.contains_key(&kind) && self.kinds.len() >= KINDS_MAX {
            let stalest = self
                .kinds
                .iter()
                .min_by_key(|(_, c)| c.updated)
                .map(|(k, _)| *k)
                .expect("a full map has an entry");
            self.kinds.remove(&stalest);
        }
        let counts = self.kinds.entry(kind).or_insert(Counts {
            landed: 0.0,
            seen: 0.0,
            updated: now,
        });
        counts.landed = counts.landed * DECAY + if landed { 1.0 } else { 0.0 };
        counts.seen = counts.seen * DECAY + 1.0;
        counts.updated = now;
        assert!(counts.landed <= counts.seen, "no more landings than seen");
        assert!(self.kinds.len() <= KINDS_MAX, "bounded kinds");
    }

    /// How many kinds are tracked, and triggers awaited.
    pub fn sizes(&self) -> (usize, usize) {
        (self.kinds.len(), self.waiting.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signature(i: u64) -> Signature {
        let mut s = [0u8; 64];
        s[..8].copy_from_slice(&i.to_le_bytes());
        s
    }

    #[test]
    fn a_kind_starts_at_the_prior_and_follows_its_outcomes() {
        let now = Instant::now();
        let mut r = Reliability::new(5_000);
        let kind = Kind::of([Pubkey::new_unique(), Pubkey::new_unique()]);
        assert_eq!(r.estimate(kind), 5_000, "the prior");
        for i in 0..300 {
            assert!(r.wait(signature(i), kind, now));
        }
        // Two in three land.
        let outcomes: Vec<_> = (0..300).map(|i| (signature(i), i % 3 != 0)).collect();
        assert!(r.absorb(&outcomes, now).is_empty());
        let rate = r.estimate(kind);
        assert!((6_400..=6_900).contains(&rate), "about two thirds: {rate}");
        assert_eq!(r.sizes().1, 0, "every outcome taken");
    }

    #[test]
    fn a_kind_is_the_set_of_programs_whatever_their_order() {
        let (a, b) = (Pubkey::new_unique(), Pubkey::new_unique());
        assert_eq!(Kind::of([a, b]), Kind::of([b, a, b]));
        assert_ne!(Kind::of([a]), Kind::of([a, b]));
    }

    #[test]
    fn waits_and_kinds_are_bounded_and_stale_waits_expire() {
        let now = Instant::now();
        let mut r = Reliability::new(5_000);
        let kind = Kind::of([Pubkey::new_unique()]);
        for i in 0..WAITING_MAX as u64 {
            assert!(r.wait(signature(i), kind, now));
        }
        assert!(!r.wait(signature(u64::MAX), kind, now), "past the bound");
        let expired = r.absorb(&[], now + OUTCOME_WAIT);
        assert_eq!(expired.len(), WAITING_MAX, "all given up on");
        for i in 0..(KINDS_MAX as u64 + 10) {
            let k = Kind::of([Pubkey::new_unique()]);
            assert!(r.wait(signature(i), k, now));
            r.absorb(&[(signature(i), true)], now + Duration::from_millis(i));
        }
        assert_eq!(r.sizes().0, KINDS_MAX, "the stalest kinds evicted");
    }
}
