//! What a reactive cycle's swaps would use, simulated in process: the
//! compute estimator (`reactive.estimate_compute`).
//!
//! A desk learns each venue's compute from the swaps its cycles ran on
//! chain ([`super::compute`]), but a cycle that loses its race fails at
//! its first slippage check, and the swaps after it never run: a desk that
//! keeps losing learns slowly. The estimator runs each sent cycle again in
//! a surfnet's SVM (surfpool's `Surfnet::vm`, in process: no RPC round trip,
//! no preflight), so every swap in it teaches its venue within seconds.
//!
//! It runs after the send, on a task of its own, never on the send path:
//! a simulation takes a few milliseconds, which a same-slot send can't
//! spare. What each one took is logged (`reactive estimate`), the evidence
//! for ever estimating before the send instead.
//!
//! - **Warm-up.** The first time a cycle names an account the simulator
//!   doesn't hold (a program and its data, a lookup table, a mint, a
//!   pool's arrays), it is fetched from the node's RPC and kept.
//! - **Snapshot.** What the simulator holds is written to
//!   `<logs>/<strategy>.simulator.json` at most every [`SNAPSHOT_EVERY`],
//!   and loaded at the next start, so a restart doesn't warm up again.
//! - **Estimate.** The cycle is rebuilt as a probe ([`probe`]): every
//!   minimum relaxed, so a swap the trigger hasn't moved the pool for
//!   still runs its whole path; the accounts it writes are refreshed from
//!   the desk's reads, and the wallet's intermediate token accounts topped
//!   up, so each hop has what it sells. The probe runs on the bank before
//!   the trigger, not after it, so its swaps cross a similar but not the
//!   same path: an estimate, which the venue's window and margin absorb.

use std::{path::PathBuf, sync::Arc, time::Duration};

use mtx_kit::chain::ChainClient;
use solana_account::Account;
use solana_pubkey::Pubkey;

use super::outcomes::ProgramId;

/// How often the simulator's accounts are written to its snapshot at most:
/// a few megabytes of programs each time.
pub const SNAPSHOT_EVERY: Duration = Duration::from_secs(600);
/// The largest snapshot written: a desk's programs (a few megabytes each)
/// and its pools' accounts fit many times over.
pub const SNAPSHOT_BYTES_MAX: usize = 512 << 20;
/// Accounts the simulator holds at most: past it, it starts empty and warms
/// up again, so the pools a desk stopped watching don't pile up. A desk
/// watches a few hundred pools of a dozen accounts each.
pub const ACCOUNTS_MAX: usize = 50_000;
/// Accounts a probe writes at most: one transaction's writable accounts.
pub const MOVING_MAX: usize = 128;
/// What a token account a probe spends from is topped up to: far past any
/// hop's input, far below where a deposit could overflow it.
const TOPPED_UP: u64 = 1 << 62;
/// What a wrapped SOL account is topped up to, its lamports with it: a
/// thousand SOL, past any cycle's input.
const NATIVE_TOPPED_UP: u64 = 1_000_000_000_000;
/// What a payer the reads don't know is given, for fees and rent.
const PAYER_LAMPORTS: u64 = 10_000_000_000;
/// A token account's rent-exempt reserve, as SPL Token's 165 bytes need.
const TOKEN_ACCOUNT_RENT: u64 = 2_039_280;
/// An SPL token account's size, and where its amount sits (the same offset
/// under Token-2022).
const TOKEN_ACCOUNT_BYTES: usize = 165;
const AMOUNT_AT: std::ops::Range<usize> = 64..72;
/// An SPL token account's state byte, and its `is_native` option.
const STATE_AT: usize = 108;
const IS_NATIVE_AT: std::ops::Range<usize> = 109..121;

/// A desk's estimator: started on its first estimate.
pub struct Estimator {
    #[cfg(feature = "estimator")]
    rpc_url: String,
    #[cfg(feature = "estimator")]
    snapshot: Option<PathBuf>,
    #[cfg(feature = "estimator")]
    state: tokio::sync::Mutex<Option<engine::Warm>>,
}

/// What one estimate found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Estimate {
    /// Why the probe failed, if it did: its swaps before the failure still
    /// count.
    pub error: Option<String>,
    pub compute_units: u64,
    /// Each top-level instruction that succeeded and what it used.
    pub instructions: Vec<(ProgramId, u32)>,
    /// Accounts the transaction names, all fetched when missing.
    pub accounts: usize,
    pub fetch_us: u64,
    pub refresh_us: u64,
    pub simulate_us: u64,
}

impl Estimator {
    /// An estimator warming from `rpc_url`, its snapshot at `snapshot`.
    /// Refused when the runtime was built without the `estimator` feature.
    #[cfg_attr(not(feature = "estimator"), allow(unused_variables))]
    pub fn new(rpc_url: String, snapshot: Option<PathBuf>) -> Result<Arc<Estimator>, String> {
        #[cfg(feature = "estimator")]
        {
            Ok(Arc::new(Estimator {
                rpc_url,
                snapshot,
                state: tokio::sync::Mutex::new(None),
            }))
        }
        #[cfg(not(feature = "estimator"))]
        {
            Err(
                "reactive.estimate_compute needs a runtime built with the `estimator` feature"
                    .into(),
            )
        }
    }

    /// Simulate `transaction` with `moving` written first, `read` being
    /// every account the caller read for it, present or not: `None` while
    /// another estimate runs (one at a time: a probe is evidence, never
    /// worth a queue).
    #[cfg_attr(not(feature = "estimator"), allow(unused_variables))]
    pub async fn estimate(
        &self,
        transaction: solana_transaction::versioned::VersionedTransaction,
        moving: Vec<(Pubkey, Account)>,
        read: &[Pubkey],
    ) -> Option<Result<Estimate, String>> {
        assert!(moving.len() <= 2 * MOVING_MAX, "one transaction's accounts");
        #[cfg(feature = "estimator")]
        {
            let mut state = self.state.try_lock().ok()?;
            Some(engine::estimate(self, &mut state, transaction, moving, read).await)
        }
        #[cfg(not(feature = "estimator"))]
        {
            unreachable!("an estimator exists only with the `estimator` feature")
        }
    }
}

/// The accounts a probe writes, read now: each of `writable` that exists,
/// the wallet funded when the reads don't know it, and the wallet's token
/// accounts in `topped_up` (`(account, mint, token program)`) holding
/// more than any hop sells, created without extensions when missing: as
/// Token-2022 takes them for a mint that charges no transfer fee, which
/// the caller excludes. `None` when an existing one is too short to be a
/// token account.
pub async fn moving_accounts(
    reads: &dyn ChainClient,
    writable: &[Pubkey],
    topped_up: &[(Pubkey, Pubkey, Pubkey)],
    wallet: &Pubkey,
) -> Result<Option<Vec<(Pubkey, Account)>>, String> {
    assert!(writable.len() <= MOVING_MAX, "one transaction's accounts");
    let read = reads
        .get_multiple_accounts(writable)
        .await
        .map_err(|e| e.to_string())?;
    let mut moving: Vec<(Pubkey, Account)> = writable
        .iter()
        .zip(read)
        .filter_map(|(pubkey, account)| account.map(|account| (*pubkey, account)))
        .collect();
    if !moving.iter().any(|(pubkey, _)| pubkey == wallet) {
        moving.push((
            *wallet,
            Account::new(PAYER_LAMPORTS, 0, &mtx_kit::token::SYSTEM_PROGRAM_ID),
        ));
    }
    for &(address, mint, token_program) in topped_up {
        let existing = moving.iter_mut().find(|(pubkey, _)| *pubkey == address);
        match existing {
            Some((_, account)) if account.data.len() >= IS_NATIVE_AT.end => {
                top_up(account, &mint);
            }
            Some(_) => return Ok(None),
            None => moving.push((address, token_account(&mint, wallet, token_program))),
        }
    }
    assert!(moving.len() <= MOVING_MAX + topped_up.len());
    Ok(Some(moving))
}

/// An initialized token account of `mint` owned by `owner`, topped up,
/// with no extensions.
fn token_account(mint: &Pubkey, owner: &Pubkey, token_program: Pubkey) -> Account {
    let mut data = vec![0u8; TOKEN_ACCOUNT_BYTES];
    data[..32].copy_from_slice(mint.as_ref());
    data[32..64].copy_from_slice(owner.as_ref());
    // Initialized; no delegate, no close authority.
    data[STATE_AT] = 1;
    let mut account = Account {
        lamports: TOKEN_ACCOUNT_RENT,
        data,
        owner: token_program,
        executable: false,
        rent_epoch: u64::MAX,
    };
    top_up(&mut account, mint);
    account
}

/// Give token account `account` of `mint` more than any hop sells: wrapped
/// SOL as a native account, its lamports backing its amount, as SPL Token
/// keeps them.
fn top_up(account: &mut Account, mint: &Pubkey) {
    assert!(account.data.len() >= IS_NATIVE_AT.end, "a token account");
    if *mint == mtx_kit::protocols::WRAPPED_SOL_MINT {
        account.data[AMOUNT_AT].copy_from_slice(&NATIVE_TOPPED_UP.to_le_bytes());
        let mut native = [0u8; 12];
        native[..4].copy_from_slice(&1u32.to_le_bytes());
        native[4..].copy_from_slice(&TOKEN_ACCOUNT_RENT.to_le_bytes());
        account.data[IS_NATIVE_AT].copy_from_slice(&native);
        account.lamports = TOKEN_ACCOUNT_RENT + NATIVE_TOPPED_UP;
    } else {
        account.data[AMOUNT_AT].copy_from_slice(&TOPPED_UP.to_le_bytes());
    }
}

#[cfg(feature = "estimator")]
mod engine {
    use std::{collections::BTreeMap, time::Instant};

    use surfpool_sdk::{AccountSnapshot, Surfnet};

    use super::*;

    /// A started surfnet and when its snapshot was last written.
    pub struct Warm {
        surfnet: Surfnet,
        saved: Instant,
    }

    pub async fn estimate(
        estimator: &Estimator,
        state: &mut Option<Warm>,
        transaction: solana_transaction::versioned::VersionedTransaction,
        moving: Vec<(Pubkey, Account)>,
        read: &[Pubkey],
    ) -> Result<Estimate, String> {
        if state.is_none() {
            *state = Some(start(estimator).await?);
        }
        let warm = state.as_mut().expect("started above");
        let started = Instant::now();
        // Warm up only for an account neither held nor just read: one that
        // doesn't exist on chain (an account the cycle creates) would be
        // asked for again at every estimate.
        let named = named_accounts(&transaction);
        let mut cold = false;
        for pubkey in &named {
            if read.contains(pubkey) {
                continue;
            }
            if warm
                .surfnet
                .vm()
                .get_account(pubkey)
                .map_err(|e| e.to_string())?
                .is_none()
            {
                cold = true;
                break;
            }
        }
        if cold {
            warm.surfnet
                .vm()
                .fetch_transaction_accounts(&transaction)
                .await
                .map_err(|e| e.to_string())?;
        }
        let accounts = named.len();
        let fetched = Instant::now();
        warm.surfnet
            .vm()
            .set_accounts(moving)
            .map_err(|e| e.to_string())?;
        let refreshed = Instant::now();
        let simulation = warm
            .surfnet
            .vm()
            .estimate_transaction_cu(transaction)
            .map_err(|e| e.to_string())?;
        let simulated = Instant::now();
        let micros = |from: Instant, to: Instant| {
            u64::try_from(to.duration_since(from).as_micros()).unwrap_or(u64::MAX)
        };
        let estimate = Estimate {
            error: simulation.error.map(|error| error.to_string()),
            compute_units: simulation.units_consumed,
            instructions: super::super::outcomes::succeeded_instructions(&simulation.logs),
            accounts,
            fetch_us: micros(started, fetched),
            refresh_us: micros(fetched, refreshed),
            simulate_us: micros(refreshed, simulated),
        };
        if warm.saved.elapsed() >= SNAPSHOT_EVERY {
            warm.saved = Instant::now();
            if save(estimator, &warm.surfnet)? {
                // Too many accounts: start afresh at the next estimate.
                *state = None;
            }
        }
        Ok(estimate)
    }

    /// The accounts `transaction` names before any lookup: its static keys
    /// and its lookup tables, whose loaded addresses follow them in.
    fn named_accounts(
        transaction: &solana_transaction::versioned::VersionedTransaction,
    ) -> Vec<Pubkey> {
        let message = &transaction.message;
        let mut named = message.static_account_keys().to_vec();
        named.extend(
            message
                .address_table_lookups()
                .unwrap_or_default()
                .iter()
                .map(|lookup| lookup.account_key),
        );
        named
    }

    /// A surfnet warming from the estimator's RPC, its snapshot loaded when
    /// there is one; one that can't be read is set aside.
    async fn start(estimator: &Estimator) -> Result<Warm, String> {
        let surfnet = match &estimator.snapshot {
            Some(path) if path.exists() => match started(estimator, Some(path.clone())).await {
                Ok(surfnet) => surfnet,
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error,
                            "the estimator's snapshot was set aside");
                    let aside = path.with_extension("json.bad");
                    if let Err(error) = std::fs::rename(path, &aside) {
                        tracing::warn!(%error, "the bad snapshot couldn't be moved");
                    }
                    started(estimator, None).await?
                }
            },
            _ => started(estimator, None).await?,
        };
        Ok(Warm {
            surfnet,
            saved: Instant::now(),
        })
    }

    /// A surfnet for estimates: its remote the node's RPC, `snapshot`
    /// loaded, no profiling (each profile runs a transaction again), and
    /// its RPC behind a random secret path, so nothing else on the host
    /// reaches it. A surfnet's start blocks while it waits to be ready, so
    /// it runs on a blocking thread.
    async fn started(estimator: &Estimator, snapshot: Option<PathBuf>) -> Result<Surfnet, String> {
        let rpc_url = estimator.rpc_url.clone();
        // 64 random bytes from the OS, in base58: letters and digits only,
        // as a secret path must be.
        let secret = solana_keypair::Keypair::new().to_base58_string();
        tokio::task::spawn_blocking(move || {
            let mut builder = Surfnet::builder()
                .remote_rpc_url(rpc_url)
                .instruction_profiling(false)
                .secret_path(secret);
            if let Some(path) = snapshot {
                builder = builder.snapshot_file(path);
            }
            tokio::runtime::Handle::current().block_on(builder.start())
        })
        .await
        .map_err(|e| format!("the estimator's surfnet start: {e}"))?
        .map_err(|e| e.to_string())
    }

    /// Write the surfnet's accounts to the snapshot, through a file renamed
    /// into place. Returns whether it holds past [`ACCOUNTS_MAX`], when it
    /// is written empty instead.
    fn save(estimator: &Estimator, surfnet: &Surfnet) -> Result<bool, String> {
        let Some(path) = &estimator.snapshot else {
            return Ok(false);
        };
        let accounts = surfnet.vm().export_snapshot().map_err(|e| e.to_string())?;
        let full = accounts.len() > ACCOUNTS_MAX;
        let kept: BTreeMap<String, Option<AccountSnapshot>> =
            if full { BTreeMap::new() } else { accounts };
        let bytes = serde_json::to_vec(&kept).map_err(|e| e.to_string())?;
        if bytes.len() > SNAPSHOT_BYTES_MAX {
            tracing::warn!(
                bytes = bytes.len(),
                "the estimator's snapshot is past its bound"
            );
            return Ok(true);
        }
        let partial = path.with_extension("json.partial");
        std::fs::write(&partial, &bytes).map_err(|e| format!("{}: {e}", partial.display()))?;
        std::fs::rename(&partial, path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amount(account: &Account) -> u64 {
        u64::from_le_bytes(account.data[AMOUNT_AT].try_into().unwrap())
    }

    #[tokio::test]
    async fn moving_accounts_are_read_now_and_intermediate_balances_topped_up() {
        let wallet = Pubkey::new_unique();
        let (pool, held, missing) = (
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            Pubkey::new_unique(),
        );
        let mint = Pubkey::new_unique();
        let token = mtx_kit::token::TOKEN_PROGRAM_ID;
        let mut held_account = token_account(&mint, &wallet, token);
        held_account.data[AMOUNT_AT].copy_from_slice(&7u64.to_le_bytes());
        let reads = mtx_kit::chain::mock::MockChainClient::new();
        reads.set_account(pool, Account::new(1, 8, &Pubkey::new_unique()));
        reads.set_account(held, held_account);
        let moving = moving_accounts(
            &reads,
            &[pool, held, missing],
            &[(held, mint, token), (missing, mint, token)],
            &wallet,
        )
        .await
        .unwrap()
        .expect("SPL Token accounts can be made");
        assert_eq!(
            moving.len(),
            4,
            "the pool, the held account, the made one, the funded payer"
        );
        let by = |key: &Pubkey| &moving.iter().find(|(k, _)| k == key).unwrap().1;
        assert_eq!(amount(by(&held)), TOPPED_UP, "held: topped up");
        assert_eq!(amount(by(&missing)), TOPPED_UP, "missing: made");
        assert_eq!(by(&missing).data[..32], mint.to_bytes());
        assert_eq!(by(&missing).data[32..64], wallet.to_bytes());
        // An account too short to be a token account: no estimate.
        reads.set_account(missing, Account::new(1, 8, &token));
        assert_eq!(
            moving_accounts(&reads, &[missing], &[(missing, mint, token)], &wallet)
                .await
                .unwrap(),
            None
        );
        // Wrapped SOL is topped up as a native account, its lamports with it.
        let wsol = Pubkey::new_unique();
        let made = moving_accounts(
            &reads,
            &[],
            &[(wsol, mtx_kit::protocols::WRAPPED_SOL_MINT, token)],
            &wallet,
        )
        .await
        .unwrap()
        .unwrap();
        let (_, native) = made.iter().find(|(key, _)| *key == wsol).unwrap();
        assert_eq!(amount(native), NATIVE_TOPPED_UP);
        assert_eq!(native.lamports, TOKEN_ACCOUNT_RENT + NATIVE_TOPPED_UP);
        assert_eq!(native.data[IS_NATIVE_AT][..4], 1u32.to_le_bytes());
        assert!(
            made.iter()
                .any(|(key, account)| *key == wallet && account.lamports == PAYER_LAMPORTS),
            "a payer the reads don't know is funded"
        );
    }

    #[test]
    fn an_estimator_needs_its_feature() {
        let estimator = Estimator::new("http://127.0.0.1:8899".into(), None);
        assert_eq!(estimator.is_ok(), cfg!(feature = "estimator"));
    }
}
