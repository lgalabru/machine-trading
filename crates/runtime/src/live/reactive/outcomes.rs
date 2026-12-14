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

/// Top-level instructions an outcome reports at most: a reactive cycle
/// has its compute budget, a few token accounts, up to three swaps, a
/// close and a tip.
pub const INSTRUCTIONS_MAX: usize = 16;
/// Log lines read for an outcome at most: the host truncates a
/// transaction's log at 10,000 bytes, a few hundred lines.
const LOG_LINES_MAX: usize = 1_024;

/// A program's address.
pub type ProgramId = [u8; 32];

/// How an asked-about transaction ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub signature: Signature,
    /// Whether it ran without error.
    pub succeeded: bool,
    /// The compute units it used, as the host reports them.
    pub compute_units: u64,
    /// Each top-level instruction that succeeded and the units it used, in
    /// order, as its log says ([`succeeded_instructions`]): an instruction
    /// that succeeded ran in full even in a transaction that failed later.
    pub instructions: Vec<(ProgramId, u32)>,
}

#[derive(Debug, Default)]
pub struct Outcomes {
    /// How many signatures are asked about: zero lets the host return at
    /// once.
    asked_count: AtomicUsize,
    asked: Mutex<HashMap<Signature, Asker>>,
    landed: Mutex<VecDeque<(Outcome, Asker)>>,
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

    /// The host executed `signature`: `succeeded` if it didn't fail, using
    /// `compute_units`, logging `logs` (read only for an asked signature).
    /// Never waits: a contended lock drops the outcome.
    pub fn executed<Line: AsRef<str>>(
        &self,
        signature: &[u8],
        succeeded: bool,
        compute_units: u64,
        logs: Option<&[Line]>,
    ) {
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
        let instructions = logs.map_or_else(Vec::new, |logs| succeeded_instructions(logs));
        let Ok(mut landed) = self.landed.try_lock() else {
            return;
        };
        if landed.len() == OUTCOMES_MAX {
            landed.pop_front();
        }
        landed.push_back((
            Outcome {
                signature,
                succeeded,
                compute_units,
                instructions,
            },
            asker,
        ));
        assert!(landed.len() <= OUTCOMES_MAX, "bounded outcomes");
    }

    /// `asker`'s outcomes reported since its last call, oldest first.
    pub fn take(&self, asker: Asker) -> Vec<Outcome> {
        let mut landed = self.landed.lock().expect("outcomes never poisoned");
        let (taken, kept): (VecDeque<_>, VecDeque<_>) =
            landed.drain(..).partition(|(_, by)| *by == asker);
        *landed = kept;
        taken.into_iter().map(|(outcome, _)| outcome).collect()
    }

    /// How many signatures are asked about now.
    pub fn asked(&self) -> usize {
        self.asked_count.load(Ordering::Acquire)
    }
}

/// The top-level instructions in `logs` that succeeded, with the units
/// each used, in order; at most [`INSTRUCTIONS_MAX`]. Only a program run by
/// a loader logs what it used (`Program <id> consumed <n> of <m> compute
/// units`, just before its `success` or `failed`); a builtin, such as the
/// system or compute budget program, logs none and is left out. A
/// truncated log yields what it read before the cut.
pub fn succeeded_instructions<Line: AsRef<str>>(logs: &[Line]) -> Vec<(ProgramId, u32)> {
    let mut found = Vec::new();
    let mut depth = 0u32;
    // The top-level instruction's program and units, once logged, until
    // it ends.
    let mut used: Option<(&str, u32)> = None;
    for line in logs.iter().take(LOG_LINES_MAX) {
        let Some(rest) = line.as_ref().strip_prefix("Program ") else {
            continue;
        };
        let Some((program, event)) = rest.split_once(' ') else {
            continue;
        };
        if let Some(level) = event
            .strip_prefix("invoke [")
            .and_then(|level| level.strip_suffix(']'))
        {
            let Ok(level) = level.parse::<u32>() else {
                return found;
            };
            depth = level;
            if depth == 1 {
                used = None;
            }
        } else if let Some(consumed) = event.strip_prefix("consumed ") {
            if depth == 1
                && let Some((units, _)) = consumed.split_once(' ')
                && let Ok(units) = units.parse::<u32>()
            {
                used = Some((program, units));
            }
        } else if event == "success" || event.starts_with("failed") {
            if depth == 1
                && event == "success"
                && let Some((logged, units)) = used.take()
                && logged == program
                && let Ok(id) = program.parse::<solana_pubkey::Pubkey>()
            {
                found.push((id.to_bytes(), units));
                if found.len() == INSTRUCTIONS_MAX {
                    return found;
                }
            }
            depth = depth.saturating_sub(1);
        }
    }
    assert!(found.len() <= INSTRUCTIONS_MAX, "bounded instructions");
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_asked_signatures_report_once_and_asks_are_bounded() {
        let outcomes = Outcomes::default();
        outcomes.executed(&[1; 64], true, 0, None::<&[&str]>);
        assert!(outcomes.take(7).is_empty(), "nothing asked, nothing kept");
        assert!(outcomes.ask(7, [1; 64]));
        assert!(outcomes.ask(7, [2; 64]));
        assert!(outcomes.ask(8, [4; 64]));
        outcomes.executed(&[1; 64], false, 0, None::<&[&str]>);
        outcomes.executed(&[1; 64], true, 0, None::<&[&str]>);
        outcomes.executed(&[3; 64], true, 0, None::<&[&str]>);
        outcomes.executed(&[2; 63], true, 0, None::<&[&str]>);
        outcomes.executed(&[4; 64], true, 0, None::<&[&str]>);
        let outcome = |signature, succeeded| Outcome {
            signature,
            succeeded,
            compute_units: 0,
            instructions: Vec::new(),
        };
        assert_eq!(
            outcomes.take(7),
            vec![outcome([1; 64], false)],
            "once, as it ran"
        );
        assert_eq!(
            outcomes.take(8),
            vec![outcome([4; 64], true)],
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

    #[test]
    fn a_log_yields_each_top_level_instruction_that_succeeded() {
        let ata = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";
        let token = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";
        let dlmm = "LBUZKhRxPF3XUpBCjp4YzTKgLccjZhTSDM9YuVaPwxo";
        let system = "11111111111111111111111111111111";
        // As a failed cycle logged it on mainnet (abridged): two account
        // creations, the first with inner calls, then a swap that failed.
        let logs: Vec<String> = [
            format!("Program {ata} invoke [1]"),
            "Program log: Create".to_string(),
            format!("Program {token} invoke [2]"),
            format!("Program {token} consumed 1495 of 134736 compute units"),
            format!("Program {token} success"),
            format!("Program {system} invoke [2]"),
            format!("Program {system} success"),
            format!("Program {ata} consumed 18040 of 140000 compute units"),
            format!("Program {ata} success"),
            format!("Program {system} invoke [1]"),
            format!("Program {system} success"),
            format!("Program {ata} invoke [1]"),
            format!("Program {ata} consumed 4339 of 121960 compute units"),
            format!("Program {ata} success"),
            format!("Program {dlmm} invoke [1]"),
            format!("Program {token} invoke [2]"),
            format!("Program {token} consumed 2977 of 82931 compute units"),
            format!("Program {token} success"),
            format!("Program {dlmm} consumed 43635 of 117621 compute units"),
            format!("Program {dlmm} failed: custom program error: 0x1773"),
        ]
        .into_iter()
        .collect();
        let id = |text: &str| text.parse::<solana_pubkey::Pubkey>().unwrap().to_bytes();
        assert_eq!(
            succeeded_instructions(&logs),
            vec![(id(ata), 18_040), (id(ata), 4_339)],
            "inner calls, builtins and the failed swap left out"
        );
        // The same swap succeeding counts, and a truncated log keeps what
        // came before the cut.
        let mut succeeded = logs.clone();
        *succeeded.last_mut().unwrap() = format!("Program {dlmm} success");
        succeeded.push("Log truncated".to_string());
        assert_eq!(
            succeeded_instructions(&succeeded).last(),
            Some(&(id(dlmm), 43_635))
        );
        assert!(succeeded_instructions::<&str>(&[]).is_empty());
        let many: Vec<String> = (0..2 * INSTRUCTIONS_MAX)
            .flat_map(|_| {
                [
                    format!("Program {ata} invoke [1]"),
                    format!("Program {ata} consumed 4339 of 200000 compute units"),
                    format!("Program {ata} success"),
                ]
            })
            .collect();
        assert_eq!(succeeded_instructions(&many).len(), INSTRUCTIONS_MAX);
    }
}
