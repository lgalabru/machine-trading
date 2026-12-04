//! A setup reservation is durable before its transaction may leave the process.
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use mtx_core::setup::Policy;
use serde::{Deserialize, Serialize};

/// Sixteen targets and one unresolved signature fit well below this bound.
const BYTES_MAX: u64 = 32 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub policy: Policy,
    pub wallet: String,
    pub spent_atoms: u64,
    pub spent_lamports: u64,
    pub attempts: u32,
    pub pending: Option<Pending>,
    pub finalized_slot: u64,
    #[serde(default)]
    pub fault: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending {
    pub signature: String,
    pub input_atoms_max: u64,
    pub output: mtx_core::setup::Target,
    pub cost_lamports_max: u64,
}

pub(super) struct Store {
    path: PathBuf,
    _lock: File,
    pub state: State,
}

impl Store {
    pub fn open(path: &Path, policy: &Policy, wallet: &str) -> Result<Self, String> {
        let marker = path.with_extension("setup-lock");
        let created;
        let lock = match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&marker)
        {
            Ok(file) => {
                created = true;
                file
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                created = false;
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&marker)
                    .map_err(|e| e.to_string())?
            }
            Err(error) => return Err(error.to_string()),
        };
        lock.try_lock().map_err(|_| "setup already active")?;
        let state = match read(path)? {
            Some(state) => state,
            None if created => State {
                policy: policy.clone(),
                wallet: wallet.into(),
                spent_atoms: 0,
                spent_lamports: 0,
                attempts: 0,
                pending: None,
                finalized_slot: 0,
                fault: None,
            },
            None => return Err("setup ledger missing; refusing to reset spent authority".into()),
        };
        state.validate(policy, wallet)?;
        let store = Self {
            path: path.into(),
            _lock: lock,
            state,
        };
        store.save()?;
        Ok(store)
    }

    pub fn save(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec(&self.state).map_err(|e| e.to_string())?;
        assert!(bytes.len() as u64 <= BYTES_MAX);
        let temporary = self.path.with_extension("setup-partial");
        let result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            std::fs::rename(&temporary, &self.path)?;
            File::open(
                self.path
                    .parent()
                    .ok_or_else(|| std::io::Error::other("setup parent missing"))?,
            )?
            .sync_all()
        })();
        result.map_err(|e| e.to_string())
    }
}

pub(super) fn read(path: &Path) -> Result<Option<State>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(BYTES_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > BYTES_MAX {
        return Err("setup ledger oversized".into());
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| e.to_string())
}

impl State {
    pub fn validate(&self, policy: &Policy, wallet: &str) -> Result<(), String> {
        policy.validate()?;
        if self.policy != *policy || self.wallet != wallet {
            return Err("setup authority changed".into());
        }
        if self.spent_atoms > policy.spend_atoms_max
            || self.spent_lamports > policy.cost_lamports_max
            || self.attempts > super::ATTEMPTS_MAX
        {
            return Err("invalid setup accounting".into());
        }
        if let Some(pending) = &self.pending {
            pending
                .signature
                .parse::<solana_transaction::Signature>()
                .map_err(|_| "invalid setup signature")?;
            let target = policy
                .targets
                .iter()
                .find(|target| target.mint == pending.output.mint)
                .ok_or("unapproved setup target")?;
            if self.attempts == 0
                || (pending.input_atoms_max == 0) != (target.atoms == 0)
                || pending.input_atoms_max > self.spent_atoms
                || pending.cost_lamports_max > self.spent_lamports
                || (pending.output.atoms == 0) != (target.atoms == 0)
                || pending.output.atoms > target.atoms
            {
                return Err("invalid setup reservation".into());
            }
        }
        Ok(())
    }

    pub fn cancel_not_submitted(&mut self, signature: &str) -> Result<(), String> {
        let pending = self.pending.as_ref().ok_or("setup reservation missing")?;
        if pending.signature != signature {
            return Err("setup refusal signature mismatch".into());
        }
        assert!(pending.input_atoms_max <= self.spent_atoms);
        assert!(pending.cost_lamports_max <= self.spent_lamports);
        self.spent_atoms -= pending.input_atoms_max;
        self.spent_lamports -= pending.cost_lamports_max;
        self.pending = None;
        // Refusals still consume an attempt, bounding retries across restarts.
        Ok(())
    }

    pub fn reserve(&mut self, pending: Pending) -> Result<(), String> {
        if self.pending.is_some() || self.attempts >= super::ATTEMPTS_MAX {
            return Err("setup already pending or attempt limit exhausted".into());
        }
        let atoms = self
            .spent_atoms
            .checked_add(pending.input_atoms_max)
            .ok_or("setup spend overflow")?;
        let lamports = self
            .spent_lamports
            .checked_add(pending.cost_lamports_max)
            .ok_or("setup cost overflow")?;
        if atoms > self.policy.spend_atoms_max || lamports > self.policy.cost_lamports_max {
            return Err("setup authority exhausted".into());
        }
        self.spent_atoms = atoms;
        self.spent_lamports = lamports;
        self.attempts += 1;
        self.pending = Some(pending);
        assert!(self.attempts <= super::ATTEMPTS_MAX);
        assert!(self.spent_atoms <= self.policy.spend_atoms_max);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use mtx_core::setup::Target;
    use solana_pubkey::Pubkey;
    use solana_transaction::Signature;

    use super::*;
    fn fixture() -> (PathBuf, Policy) {
        let path = std::env::temp_dir().join(format!(
            "mtx-setup-{}-{}",
            std::process::id(),
            Pubkey::new_unique()
        ));
        std::fs::create_dir(&path).unwrap();
        (
            path.join("setup.json"),
            Policy {
                funding_mint: Pubkey::new_unique().to_string(),
                spend_atoms_max: 100,
                cost_lamports_max: 10,
                native_reserve_lamports: 5,
                slippage_bps_max: 50,
                venues: vec![],
                targets: vec![Target {
                    mint: Pubkey::new_unique().to_string(),
                    atoms: 20,
                }],
            },
        )
    }
    fn reservation(policy: &Policy) -> Pending {
        Pending {
            signature: Signature::from([1; 64]).to_string(),
            input_atoms_max: 100,
            output: policy.targets[0].clone(),
            cost_lamports_max: 10,
        }
    }
    #[test]
    fn reservation_survives_restart_and_prevents_double_acquisition() {
        let (path, policy) = fixture();
        let mut store = Store::open(&path, &policy, "synthetic").unwrap();
        assert!(Store::open(&path, &policy, "synthetic").is_err());
        store.state.reserve(reservation(&policy)).unwrap();
        store.save().unwrap();
        drop(store);
        let mut recovered = Store::open(&path, &policy, "synthetic").unwrap();
        assert_eq!(recovered.state.spent_atoms, 100);
        assert!(recovered.state.pending.is_some());
        assert!(recovered.state.reserve(reservation(&policy)).is_err());
        recovered.state.pending = None;
        assert!(recovered.state.reserve(reservation(&policy)).is_err());
    }
    #[test]
    fn account_only_reservations_recover_without_token_spend_authority() {
        let (path, mut policy) = fixture();
        policy.targets[0].atoms = 0;
        policy.spend_atoms_max = 0;
        let mut store = Store::open(&path, &policy, "synthetic").unwrap();
        let mut pending = reservation(&policy);
        pending.input_atoms_max = 0;
        store.state.reserve(pending).unwrap();
        store.save().unwrap();
        drop(store);
        let mut recovered = Store::open(&path, &policy, "synthetic").unwrap();
        assert_eq!(recovered.state.spent_atoms, 0);
        assert_eq!(recovered.state.spent_lamports, 10);
        recovered.state.pending.as_mut().unwrap().output.atoms = 1;
        assert!(recovered.state.validate(&policy, "synthetic").is_err());
    }

    #[test]
    fn budget_rejection_does_not_partially_mutate() {
        let (path, policy) = fixture();
        let mut store = Store::open(&path, &policy, "synthetic").unwrap();
        let mut pending = reservation(&policy);
        pending.cost_lamports_max = 11;
        assert!(store.state.reserve(pending).is_err());
        assert_eq!(
            (
                store.state.spent_atoms,
                store.state.spent_lamports,
                store.state.attempts
            ),
            (0, 0, 0)
        );
        assert!(store.state.pending.is_none());
    }
    #[test]
    fn deletion_and_policy_change_cannot_reset_authority() {
        let (path, mut policy) = fixture();
        drop(Store::open(&path, &policy, "synthetic").unwrap());
        policy.spend_atoms_max += 1;
        assert!(Store::open(&path, &policy, "synthetic").is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(Store::open(&path, &policy, "synthetic").is_err());
    }
    #[test]
    fn oversized_and_corrupt_state_are_refused() {
        let (path, policy) = fixture();
        std::fs::write(&path, vec![b' '; BYTES_MAX as usize + 1]).unwrap();
        assert!(Store::open(&path, &policy, "synthetic").is_err());
        std::fs::write(&path, b"{}").unwrap();
        assert!(Store::open(&path, &policy, "synthetic").is_err());
    }
}
