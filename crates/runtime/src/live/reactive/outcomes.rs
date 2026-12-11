//! Whether the triggers a reactive desk saw before they ran landed: the
//! host reports every executed transaction ([`Outcomes::executed`]), and
//! the desk asks only about the signatures it registered.
//!
//! The host calls [`Outcomes::executed`] on its replay thread for every
//! transaction, so it must cost nothing when nothing is asked (one atomic
//! load) and never wait: with the lock taken, the outcome is dropped, and
//! a dropped outcome only leaves a trigger's kind one observation short.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Signatures asked about at once at most: a desk registers each trigger
/// on a watched pool, about 24,000 an hour at 2026-12 mainnet volume, and
/// an outcome arrives within a few slots, so a few seconds of triggers.
pub const ASKED_MAX: usize = 4_096;
/// Outcomes kept until the desk takes them at most: as many as asked.
pub const OUTCOMES_MAX: usize = ASKED_MAX;

/// A transaction signature.
pub type Signature = [u8; 64];

/// Who asked: each desk takes only its own outcomes.
pub type Asker = u32;

#[derive(Debug, Default)]
pub struct Outcomes {
    /// How many signatures are asked about: zero lets the host return at
    /// once.
    asked_count: AtomicUsize,
    asked: Mutex<HashMap<Signature, Asker>>,
    landed: Mutex<VecDeque<(Signature, bool, Asker)>>,
}

impl Outcomes {
    /// `asker` asks whether `signature` lands. Refused past [`ASKED_MAX`].
    pub fn ask(&self, asker: Asker, signature: Signature) -> bool {
        let mut asked = self.asked.lock().expect("outcomes never poisoned");
        if asked.len() >= ASKED_MAX && !asked.contains_key(&signature) {
            return false;
        }
        asked.insert(signature, asker);
        self.asked_count.store(asked.len(), Ordering::Release);
        assert!(asked.len() <= ASKED_MAX, "bounded asks");
        true
    }

    /// Stop asking about `signature`: it never ran (its slot was dropped).
    pub fn forget(&self, signature: &Signature) {
        let mut asked = self.asked.lock().expect("outcomes never poisoned");
        asked.remove(signature);
        self.asked_count.store(asked.len(), Ordering::Release);
    }

    /// The host executed `signature`: `succeeded` if it didn't fail. Never
    /// waits: a contended lock drops the outcome.
    pub fn executed(&self, signature: &[u8], succeeded: bool) {
        if self.asked_count.load(Ordering::Acquire) == 0 {
            return;
        }
        let Ok(signature) = <Signature>::try_from(signature) else {
            return;
        };
        let Ok(mut asked) = self.asked.try_lock() else {
            return;
        };
        let Some(asker) = asked.remove(&signature) else {
            return;
        };
        self.asked_count.store(asked.len(), Ordering::Release);
        drop(asked);
        let Ok(mut landed) = self.landed.try_lock() else {
            return;
        };
        if landed.len() == OUTCOMES_MAX {
            landed.pop_front();
        }
        landed.push_back((signature, succeeded, asker));
        assert!(landed.len() <= OUTCOMES_MAX, "bounded outcomes");
    }

    /// `asker`'s outcomes reported since its last call, oldest first.
    pub fn take(&self, asker: Asker) -> Vec<(Signature, bool)> {
        let mut landed = self.landed.lock().expect("outcomes never poisoned");
        let mut taken = Vec::new();
        landed.retain(|(signature, succeeded, by)| {
            let mine = *by == asker;
            if mine {
                taken.push((*signature, *succeeded));
            }
            !mine
        });
        taken
    }

    /// How many signatures are asked about now.
    pub fn asked(&self) -> usize {
        self.asked_count.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_asked_signatures_report_once_and_asks_are_bounded() {
        let outcomes = Outcomes::default();
        outcomes.executed(&[1; 64], true);
        assert!(outcomes.take(7).is_empty(), "nothing asked, nothing kept");
        assert!(outcomes.ask(7, [1; 64]));
        assert!(outcomes.ask(7, [2; 64]));
        assert!(outcomes.ask(8, [4; 64]));
        outcomes.executed(&[1; 64], false);
        outcomes.executed(&[1; 64], true);
        outcomes.executed(&[3; 64], true);
        outcomes.executed(&[2; 63], true);
        outcomes.executed(&[4; 64], true);
        assert_eq!(outcomes.take(7), vec![([1; 64], false)], "once, as it ran");
        assert_eq!(
            outcomes.take(8),
            vec![([4; 64], true)],
            "each asker its own"
        );
        assert_eq!(outcomes.asked(), 1);
        outcomes.forget(&[2; 64]);
        assert_eq!(outcomes.asked(), 0);
        for i in 0..ASKED_MAX {
            let mut signature = [0u8; 64];
            signature[..8].copy_from_slice(&(i as u64).to_le_bytes());
            assert!(outcomes.ask(7, signature));
        }
        assert!(!outcomes.ask(7, [9; 64]), "refused past the bound");
    }
}
