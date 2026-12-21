//! The reactive desk: on a swap through a watched pool, seen in the deshred
//! feed before it runs, the best cycle its token offers on the state it
//! leaves, sent at once.
//!
//! For each pending swap the desk reads the token's pools at the node's
//! newest bank, applies the swap to its own pool's copy (the predictor's
//! [`super::super::pending::amm::apply`]), and sizes every ordered pair of
//! pools as a cycle ([`super::cycle::best`]). The best that clears the
//! round trip's profit floor after its fee and bid is built as one
//! transaction: the entry pool's token accounts created if missing, the
//! entry buying an exact amount of the token, the exit selling exactly that
//! with its minimum return set to input, fee, bid and floor, and the
//! token's account closed again if this transaction created it, so the
//! rent comes back in the same transaction. It isn't simulated (the bank
//! hasn't run the trigger yet); the risk authority admits its fee, and the
//! leader-aware sender sends it to the leaders now producing.
//!
//! Every decision is logged as evidence: the trigger, the cycle, the bid,
//! the leaders, and what became of the send.

use std::{
    collections::VecDeque,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use mtx_core::{
    feed::DeshredTransaction,
    pending::{Intent, Pending, Swap},
    reactive::{ReactiveSpec, UnmodelledTriggers},
    roundtrip::{Bounds, Policy},
};
use mtx_kit::chain::{
    ChainClient, TransactionPlan,
    tx::{Simulation, SubmissionContext},
};
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_transaction::{AccountMeta, Instruction};

use super::super::pending::amm::LiquidityMove;
use super::{
    cycle::{self, Chain, Cycle, Entry, Hop, Leg},
    discovery::{Discovery, SavedWatchlist, Watchlist},
};
use crate::venue::amm::{Direction, Mode, Pool, PoolSeat, Program, Quoted, State, SwapOrder};

/// The base fee of a one-signature transaction, in lamports.
pub const BASE_FEE_LAMPORTS: u64 = 5_000;
/// Compute units for the compute-budget, token-account create and close
/// instructions around a cycle's two swaps: an idempotent create is about
/// 25,000 when it creates, a close about 3,000.
pub const OVERHEAD_COMPUTE_UNITS: u32 = 40_000;
/// The most compute a transaction may ask for (the runtime's per-transaction
/// limit). Each venue's own swap budget is generous, and two of them with
/// the overhead can pass it.
pub const COMPUTE_UNITS_MAX: u32 = 1_400_000;
/// Trigger transactions acted on per deshred read at most: a read carries a few
/// slots' watched transactions at the busiest.
pub const PENDING_PER_READ_MAX: usize = 64;
/// How often discovery drains its sightings and judges candidates.
pub const DISCOVERY_PASS: Duration = Duration::from_millis(500);
/// How often idle tokens are evicted, and the watch list saved.
pub const EVICT_EVERY: Duration = Duration::from_secs(60);
/// A saved watch list's size at most: 256 tokens of eight pools each, an
/// instrument under 60 bytes, take about 150 KiB; past this the file isn't
/// one the desk wrote, and is ignored.
pub const WATCHLIST_BYTES_MAX: u64 = 1024 * 1024;
/// The longest the desk waits for a deshred arrival before looking at its
/// strategy's state again.
pub const ARRIVAL_WAIT: Duration = Duration::from_millis(200);
/// Sends remembered for the per-minute bound.
const SENT_REMEMBERED_MAX: usize = mtx_core::reactive::SENDS_PER_MINUTE_MAX as usize;
/// Both token programs' `CloseAccount` instruction tag.
const CLOSE_ACCOUNT: u8 = 9;
/// Decoded swaps on watched pools remembered per slot: what ran in a slot
/// before a later trigger in it. The busiest watched pools see a few
/// hundred direct swaps a slot; past this the slot's oldest are dropped.
pub const SLOT_SWAPS_MAX: usize = 4_096;
/// Three-pool cycles sized per trigger at most: each takes up to
/// [`cycle::SIZING_STEPS_MAX`] sizings of three quotes, and the decision
/// must stay within a few milliseconds of the trigger.
pub const CHAINS_PER_TRIGGER_MAX: usize = 16;
/// Slots whose swaps are remembered: a trigger is acted on within a slot
/// or two of its own, and the bank read is at most a few slots behind.
const SLOTS_REMEMBERED: usize = 4;
/// The share of a cycle's margin over its floor, bid and fee that the
/// entry may pay above its quote, in halves: the entry's maximum input and
/// the exit's minimum return each give up half, so a pool that moved a
/// little since the quote still lands a profit at the floor, never a loss.
const SLACK_DIVISOR: u64 = 2;
/// Programs a transaction may call around its swaps without them changing
/// any pool: compute budget, system, both token programs, associated token
/// accounts and both memo programs. Any other undecoded program is a leg
/// the desk can't model.
const HARMLESS_PROGRAMS: [Pubkey; 7] = [
    solana_pubkey::pubkey!("ComputeBudget111111111111111111111111111111"),
    solana_pubkey::pubkey!("11111111111111111111111111111111"),
    solana_pubkey::pubkey!("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"),
    solana_pubkey::pubkey!("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb"),
    solana_pubkey::pubkey!("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL"),
    solana_pubkey::pubkey!("Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo"),
    solana_pubkey::pubkey!("MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"),
];

/// Decoded swaps on watched pools seen in the last few slots, in arrival
/// order, for the bank that hasn't run their slot yet.
#[derive(Default)]
pub struct SlotSwaps {
    slots: VecDeque<(u64, Vec<Swap>)>,
    /// Watched pools an unmodelled instruction named with their program
    /// (a router's CPI, say), by slot: the desk knows they moved, not how.
    tainted: VecDeque<(u64, Pubkey)>,
}

/// Unmodelled writes to watched pools remembered: a few slots' worth.
const TAINTED_MAX: usize = 1_024;

impl SlotSwaps {
    /// An unmodelled instruction moved `pool` in `slot`.
    fn taint(&mut self, slot: u64, pool: Pubkey) {
        if self.tainted.contains(&(slot, pool)) {
            return;
        }
        if self.tainted.len() == TAINTED_MAX {
            self.tainted.pop_front();
        }
        self.tainted.push_back((slot, pool));
        assert!(self.tainted.len() <= TAINTED_MAX, "bounded taints");
    }

    /// The first of `pools` an unmodelled instruction moved in a slot
    /// after `after`.
    fn tainted_after(&self, after: u64, pools: &[Pubkey]) -> Option<Pubkey> {
        self.tainted
            .iter()
            .find(|(slot, pool)| *slot > after && pools.contains(pool))
            .map(|(_, pool)| *pool)
    }

    /// The swaps seen in the slots after `after`, each with its slot, in
    /// order: those a bank of `after` hasn't run.
    fn after(&self, after: u64) -> Vec<(u64, Swap)> {
        self.slots
            .iter()
            .filter(|(slot, _)| *slot > after)
            .flat_map(|(slot, swaps)| swaps.iter().map(move |swap| (*slot, *swap)))
            .collect()
    }

    /// The swaps seen so far in `slot`.
    fn of(&self, slot: u64) -> &[Swap] {
        self.slots
            .iter()
            .find(|(s, _)| *s == slot)
            .map_or(&[], |(_, swaps)| swaps.as_slice())
    }

    /// `swaps` ran in `slot` after those already seen.
    fn push(&mut self, slot: u64, swaps: impl IntoIterator<Item = Swap>) {
        let at = match self.slots.iter().position(|(s, _)| *s == slot) {
            Some(at) => at,
            None => {
                if self.slots.len() == SLOTS_REMEMBERED {
                    self.slots.pop_front();
                }
                self.slots.push_back((slot, Vec::new()));
                self.slots.len() - 1
            }
        };
        let kept = &mut self.slots[at].1;
        for swap in swaps {
            if kept.len() == SLOT_SWAPS_MAX {
                kept.remove(0);
            }
            kept.push(swap);
        }
        assert!(self.slots.len() <= SLOTS_REMEMBERED, "bounded slots");
        assert!(self.slots[at].1.len() <= SLOT_SWAPS_MAX, "bounded swaps");
    }
}

/// What a trigger's legs that no decoder models can do to the watched
/// pools ([`mtx_core::reactive::UnmodelledTriggers`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unmodelled {
    /// Every leg decoded or harmless.
    None,
    /// Legs of these programs, none of which can change a watched pool:
    /// they name no watched pool's state account, or name one only to read
    /// it (a guard: they don't name the program that owns the pool, the
    /// only one that can change it).
    Disjoint(Vec<Pubkey>),
    /// A leg of `program` names a watched pool's state account together
    /// with the program that owns that pool, so it may change it. Its
    /// data's first eight bytes (an Anchor program's discriminator) say
    /// which instruction it is, for the desk's counts.
    Names {
        program: Pubkey,
        account: Pubkey,
        discriminator: [u8; 8],
    },
    /// A leg indexes keys the transaction doesn't carry (an address lookup
    /// table the host didn't resolve): it could name anything.
    Unresolved,
}

/// Distinct unmodelled programs kept for a trigger's evidence at most.
const UNMODELLED_PROGRAMS_MAX: usize = 8;

/// What `transaction`'s top-level instructions that neither decoded into
/// one of `decoded` (their indexes) nor call a harmless program can touch:
/// `writer_of` gives, for a watched pool's state account, the program that
/// owns that pool.
///
/// A program sees only the accounts its instruction names, and so do the
/// programs it calls, so an instruction naming no watched state account
/// can't move a pool. One that names a pool's state account can change it
/// only through the pool's own program: a pool account is written only by
/// its owner, and its vaults move only under the pool's authority, which
/// only that program signs for (mints with a permanent delegate, which
/// could move a vault otherwise, are refused by every venue). So an
/// instruction naming a watched state account but not that pool's program
/// only reads it: a guard that may make its transaction revert, but can't
/// move the pool. The landing rate of the trigger's kind prices that risk.
fn unmodelled_legs(
    transaction: &DeshredTransaction,
    decoded: &[u8],
    writer_of: impl Fn(&Pubkey) -> Option<Pubkey>,
) -> Unmodelled {
    let key = |index: u8| {
        transaction
            .account_keys
            .get(usize::from(index))
            .map(|key| Pubkey::new_from_array(*key))
    };
    let mut programs = Vec::new();
    for (at, instruction) in transaction.instructions.iter().enumerate() {
        let decoded_here = u8::try_from(at).is_ok_and(|at| decoded.contains(&at));
        if decoded_here {
            continue;
        }
        let Some(program) = key(instruction.program) else {
            return Unmodelled::Unresolved;
        };
        if HARMLESS_PROGRAMS.contains(&program) {
            continue;
        }
        // Known to leave a pool's quote as it was (a fee collection):
        // ignored, as a harmless program is.
        if super::super::pending::amm::is_price_neutral(&program.to_bytes(), &instruction.data) {
            continue;
        }
        let mut named = Vec::with_capacity(instruction.accounts.len());
        for index in &instruction.accounts {
            let Some(account) = key(*index) else {
                return Unmodelled::Unresolved;
            };
            named.push(account);
        }
        for account in &named {
            let Some(writer) = writer_of(account) else {
                continue;
            };
            if program == writer || named.contains(&writer) {
                let mut discriminator = [0u8; 8];
                let head = instruction.data.len().min(8);
                discriminator[..head].copy_from_slice(&instruction.data[..head]);
                return Unmodelled::Names {
                    program,
                    account: *account,
                    discriminator,
                };
            }
        }
        if !programs.contains(&program) && programs.len() < UNMODELLED_PROGRAMS_MAX {
            programs.push(program);
        }
    }
    assert!(
        programs.len() <= UNMODELLED_PROGRAMS_MAX,
        "bounded evidence"
    );
    if programs.is_empty() {
        Unmodelled::None
    } else {
        Unmodelled::Disjoint(programs)
    }
}

/// Why a trigger's unmodelled legs leave it, under `policy`, if they do.
fn refusal_for(policy: UnmodelledTriggers, legs: &Unmodelled) -> Option<String> {
    match (policy, legs) {
        (_, Unmodelled::None) | (UnmodelledTriggers::IgnoreAll, _) => None,
        (UnmodelledTriggers::Refuse, _) => {
            Some("the trigger calls a program no decoder models".to_string())
        }
        (UnmodelledTriggers::IgnoreDisjoint, Unmodelled::Disjoint(_)) => None,
        (
            UnmodelledTriggers::IgnoreDisjoint,
            Unmodelled::Names {
                program, account, ..
            },
        ) => Some(format!(
            "an unmodelled instruction of {program} names a watched pool's {account}"
        )),
        (UnmodelledTriggers::IgnoreDisjoint, Unmodelled::Unresolved) => {
            Some("an unmodelled instruction's accounts aren't resolved".to_string())
        }
    }
}

/// A trigger's kind for its landing rate: every program its transaction
/// calls at top level but the harmless ones.
fn kind_of(transaction: &DeshredTransaction) -> super::reliability::Kind {
    super::reliability::Kind::of(transaction.instructions.iter().filter_map(|instruction| {
        transaction
            .account_keys
            .get(usize::from(instruction.program))
            .map(|key| Pubkey::new_from_array(*key))
            .filter(|program| !HARMLESS_PROGRAMS.contains(program))
    }))
}

/// Each desk's name for its outcome asks ([`super::outcomes::Asker`]).
static ASKERS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// A new desk's compute budgets, under an asker of their own.
pub fn cycle_compute() -> Arc<super::compute::CycleCompute> {
    let asker = ASKERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Arc::new(super::compute::CycleCompute::new(asker))
}

/// What the desk of one strategy needs.
pub struct Config {
    pub name: String,
    pub spec: ReactiveSpec,
    pub policy: Policy,
    pub settlement: Pubkey,
    /// Where its transactions go: the strategy's risk-admitted chain.
    pub sends: Arc<dyn ChainClient>,
    /// Where it reads pools and the wallet: the node's newest bank.
    pub reads: Arc<dyn ChainClient>,
    /// The same reads' cache, to assemble a trigger's pools from without an
    /// await ([`super::super::cached_reads::CachedReads::assemble_now`]):
    /// `reads` serves what it can't.
    pub hot: Option<Arc<super::super::cached_reads::CachedReads>>,
    /// The core its desk runs pinned on, on a thread of its own; on the
    /// strategies' runtime without.
    pub core: Option<usize>,
    /// The newest slot `reads` answered from: whether the bank read already
    /// ran a pending swap's slot.
    pub fresh: mtx_kit::chain::FreshReads,
    pub keypair: Arc<Keypair>,
    pub watch: Arc<super::super::feed::Watch>,
    pub registry: Arc<super::super::pending::Registry>,
    /// The leaders now in reach, for evidence.
    pub leaders: Option<super::super::roundtrip::LeaderSource>,
    /// The feed's slot clocks, for each opportunity's timeline.
    pub progress: super::super::feed::FeedProgress,
    /// Whether the strategy runs: `None` once it is gone.
    pub running: Arc<dyn Fn() -> Option<bool> + Send + Sync>,
    /// The address lookup tables its transactions compile against (the
    /// round-trip policy's): a three-pool cycle names more accounts than
    /// fit a transaction without one.
    pub lookup_tables: Vec<mtx_kit::chain::AddressLookupTableAccount>,
    /// Where tipped bundles go, when the spec asks for them: the leaders in
    /// reach, and whether BAM leaders take our Jito bundles.
    pub bundles: Option<super::super::roundtrip::Bundles>,
    /// Where the watch list is kept between runs, if anywhere.
    pub watchlist: Option<std::path::PathBuf>,
    /// The risk authority `sends` admits through: told each cycle's swaps
    /// before it is sent, so its execution record says what it was for.
    pub risk: Arc<std::sync::Mutex<super::super::risk::Authority>>,
    /// The swaps, and the unmodelled writes, its trigger loop has seen in
    /// the recent slots: shared with its scan, which prices on a bank that
    /// hasn't run them.
    pub writes: Arc<std::sync::Mutex<SlotSwaps>>,
    /// The routes it sent lately, its trigger loop's and its scan's alike:
    /// one opportunity, one send.
    pub routes: Arc<std::sync::Mutex<RecentRoutes>>,
    /// Decisions bid so far, alternating the priority-fee comparison's
    /// arms ([`BidArm`]).
    pub bids: Arc<std::sync::atomic::AtomicU64>,
    /// Each pool's recent per-slot price drift, from the states the desk
    /// reads.
    pub drift: Arc<std::sync::Mutex<Drift>>,
    /// What its cycles' swaps used, per venue, which sizes the compute
    /// they ask for ([`super::compute`]).
    pub compute: Arc<super::compute::CycleCompute>,
    /// Each sent cycle simulated again to teach `compute`, when the spec
    /// asks for it (`reactive.estimate_compute`, [`super::estimate`]).
    pub estimator: Option<Arc<super::estimate::Estimator>>,
}

/// The desk running for each strategy, by name: a strategy started again
/// (upgraded, its mandate replaced) gets one desk, never two.
static DESKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, tokio::task::AbortHandle>>,
> = std::sync::LazyLock::new(Default::default);

/// Reads of a bridge pool at a desk's start: a minute at one a second,
/// longer than a node takes to answer again after a plugin reload.
const BRIDGE_READ_ATTEMPTS_MAX: u32 = 60;
/// The wait between those reads.
const BRIDGE_READ_RETRY_WAIT: Duration = Duration::from_secs(1);

/// Start `config`'s desk, stopping the one its strategy had before.
pub fn spawn(config: Config) {
    let name = config.name.clone();
    let handle = tokio::spawn(run(config)).abort_handle();
    let mut desks = DESKS.lock().expect("desks never poisoned");
    if let Some(previous) = desks.insert(name, handle) {
        previous.abort();
    }
    assert!(
        desks.len() <= super::super::MARKETS_MAX,
        "a desk a strategy, bounded"
    );
}

/// Run discovery and the desk until the strategy is gone.
pub async fn run(config: Config) {
    let programs = super::discovery::programs(&config.spec);
    if let Err(error) = config.watch.sightings.watch(&programs) {
        tracing::error!(strategy = %config.name, %error, "reactive discovery can't watch its venues");
        return;
    }
    let mut bridges = Vec::with_capacity(config.spec.bridges.len());
    for bridge in &config.spec.bridges {
        let instrument = match bridge.parse::<mtx_core::mandate::MarketRef>() {
            Ok(instrument) => instrument,
            Err(error) => {
                tracing::error!(strategy = %config.name, %bridge, %error, "a reactive bridge pool is no market");
                return;
            }
        };
        // The node may not answer yet at a reload: a read that fails is
        // tried again, for a bounded while, rather than leave the desk dead.
        let mut attempts = 0u32;
        let pool = loop {
            attempts += 1;
            match Pool::read(config.reads.as_ref(), &instrument).await {
                Ok(pool) => break pool,
                Err(error) if attempts < BRIDGE_READ_ATTEMPTS_MAX => {
                    tracing::warn!(strategy = %config.name, %bridge, %error, attempts, "a reactive bridge pool can't be read yet");
                    tokio::time::sleep(BRIDGE_READ_RETRY_WAIT).await;
                }
                Err(error) => {
                    tracing::error!(strategy = %config.name, %bridge, %error, attempts, "a reactive bridge pool can't be read");
                    return;
                }
            }
        };
        assert!(
            attempts <= BRIDGE_READ_ATTEMPTS_MAX,
            "bridge reads are bounded"
        );
        bridges.push(pool);
    }
    let discovery =
        match Discovery::new(config.spec.clone(), config.settlement, config.watch.clone())
            .with_bridges(bridges)
        {
            Ok(discovery) => discovery,
            Err(error) => {
                tracing::error!(strategy = %config.name, %error, "reactive bridges refused");
                return;
            }
        };
    let mut discovery = discovery;
    if let Some(path) = &config.watchlist {
        match load_watchlist(path) {
            Ok(Some(saved)) => {
                let restored = discovery.restore(&saved, Instant::now());
                tracing::info!(strategy = %config.name, restored, "reactive watch list restored as candidates");
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(strategy = %config.name, %error, "a saved reactive watch list was ignored");
            }
        }
    }
    let list = discovery.list();
    let config = Arc::new(config);
    let discovering = tokio::spawn(discover(config.clone(), discovery));
    // Evidence only: prop-AMM cycles simulated at the bank, never sent.
    let probing = config
        .spec
        .prop_probe
        .clone()
        .map(|spec| tokio::spawn(super::propprobe::run(config.clone(), list.clone(), spec)));
    match config.spec.scan {
        None => react_on_core(config, list).await,
        Some(spec) if !spec.pending => scan(config, list, spec).await,
        Some(spec) => {
            let scanning = tokio::spawn(scan(config.clone(), list.clone(), spec));
            react_on_core(config, list).await;
            scanning.abort();
        }
    }
    discovering.abort();
    if let Some(probing) = probing {
        probing.abort();
    }
}

/// Read ahead the tick and bin arrays the watched pools would need if
/// their prices left their ranges (`amm::prefetch_keys`), so a trigger
/// finds them in the cache rather than reading through: at most
/// `cached_reads::WARM_KEYS_MAX` a pass, the rest on later passes.
async fn warm_arrays(config: &Config, discovery: &Discovery) -> usize {
    let Some(cache) = config.hot.as_ref() else {
        return 0;
    };
    let pools: Vec<Pool> = {
        let list = discovery.list();
        let list = list.read().expect("watch list never poisoned");
        list.all_pools().cloned().collect()
    };
    let keys = cache.prefetch_keys(&pools);
    match cache.warm(&keys).await {
        Ok(read) => read,
        // The arrays are read through when a trigger needs them, as before.
        Err(error) => {
            tracing::debug!(strategy = %config.name, %error, "reactive arrays not read ahead");
            0
        }
    }
}

async fn discover(config: Arc<Config>, mut discovery: Discovery) {
    let mut cursor = None;
    let mut evicted_at = Instant::now();
    let mut read_ahead = 0_usize;
    loop {
        tokio::time::sleep(DISCOVERY_PASS).await;
        if (config.running)().is_none() {
            return;
        }
        let (read, next) = config.watch.sightings.since(cursor);
        cursor = Some(next);
        let now = Instant::now();
        if read.missed > 0 {
            tracing::warn!(strategy = %config.name, missed = read.missed, "reactive discovery fell behind its sightings");
        }
        discovery.absorb(&read.sightings, now);
        read_ahead += warm_arrays(&config, &discovery).await;
        for token in discovery.due(now) {
            match discovery.judge(config.reads.as_ref(), token, now).await {
                Ok(()) => tracing::info!(strategy = %config.name, %token,
                    counter.mtx_reactive_tokens_watched = 1_u64, "a token joined the reactive watch list"),
                Err(reason) => tracing::debug!(strategy = %config.name, %token, %reason,
                    "a token was refused by reactive discovery"),
            }
        }
        if now.duration_since(evicted_at) >= EVICT_EVERY {
            let evicted = discovery.evict_idle(now);
            evicted_at = now;
            let list = discovery.list();
            let list = list.read().expect("watch list never poisoned");
            tracing::info!(strategy = %config.name, evicted, tokens = list.len(), pools = list.pools(),
                sightings_dropped = config.watch.sightings.dropped(), read_ahead,
                adopted = config.hot.as_ref().map(|cache| cache.adopted()),
                "reactive watch list");
            read_ahead = 0;
            // An empty list is a desk just started: keep the file it may
            // still restore from.
            if let Some(path) = &config.watchlist
                && !list.is_empty()
                && let Err(error) = save_watchlist(path, &list.saved())
            {
                tracing::warn!(strategy = %config.name, %error, "the reactive watch list wasn't saved");
            }
        }
    }
}

/// The watch list saved at `path`, if there is one: `None` when no file is
/// there, an error when one is but isn't a list this desk wrote.
fn load_watchlist(path: &std::path::Path) -> Result<Option<SavedWatchlist>, String> {
    use std::io::Read as _;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(WATCHLIST_BYTES_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() as u64 > WATCHLIST_BYTES_MAX {
        return Err(format!(
            "{} is past {WATCHLIST_BYTES_MAX} bytes",
            path.display()
        ));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Write `saved` to `path` whole or not at all: a sibling file renamed over
/// it, so a crash mid-write leaves the previous list.
fn save_watchlist(path: &std::path::Path, saved: &SavedWatchlist) -> Result<(), String> {
    let bytes = serde_json::to_vec(saved).map_err(|error| error.to_string())?;
    assert!(
        bytes.len() as u64 <= WATCHLIST_BYTES_MAX,
        "a list within tokens_max fits the bound"
    );
    let partial = path.with_extension("json.partial");
    std::fs::write(&partial, &bytes)
        .and_then(|()| std::fs::rename(&partial, path))
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// The per-slot and per-minute bounds on the desk's work.
struct Budget {
    slot: u64,
    candidates: u32,
    sent: VecDeque<Instant>,
}

/// What the per-slot bound says of one more candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Candidacy {
    Taken,
    /// Its slot's candidates are at the spec's bound.
    OverCap,
    /// From a slot before the newest the desk took one from: a late copy
    /// (the validator's, or the replay's) after the shred reader moved on.
    Passed {
        /// Whether it is the slot just before, in the same leader's window
        /// of [`LEADER_WINDOW_SLOTS`]: its pools may still be as it left
        /// them.
        is_previous_in_window: bool,
    },
}

/// Consecutive slots one leader produces (Agave's
/// `NUM_CONSECUTIVE_LEADER_SLOTS`), each window starting at a multiple.
const LEADER_WINDOW_SLOTS: u64 = 4;

impl Budget {
    /// Whether one more candidate of `slot` fits the spec's per-slot bound.
    fn candidate(&mut self, slot: u64, spec: &ReactiveSpec) -> Candidacy {
        if slot > self.slot {
            self.slot = slot;
            self.candidates = 0;
        }
        if slot < self.slot {
            let is_previous_in_window = slot + 1 == self.slot
                && slot / LEADER_WINDOW_SLOTS == self.slot / LEADER_WINDOW_SLOTS;
            return Candidacy::Passed {
                is_previous_in_window,
            };
        }
        if self.candidates >= spec.candidates_per_slot_max {
            return Candidacy::OverCap;
        }
        self.candidates += 1;
        Candidacy::Taken
    }

    /// Whether one more send fits the spec's per-minute bound, counted if so.
    fn send(&mut self, now: Instant, spec: &ReactiveSpec) -> bool {
        while self
            .sent
            .front()
            .is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(60))
        {
            self.sent.pop_front();
        }
        if self.sent.len() >= spec.sends_per_minute_max as usize {
            return false;
        }
        self.sent.push_back(now);
        assert!(self.sent.len() <= SENT_REMEMBERED_MAX);
        true
    }
}

/// What the desk saw and did over a minute, logged as one line: the
/// evidence of how often opportunities come and why most go.
#[derive(Debug, Default)]
struct Tally {
    /// Pending swaps through watched pools.
    swaps: u64,
    /// Those past the per-slot bound.
    over_budget: u64,
    /// Refused: no cycle made money before fees.
    no_cycle: u64,
    /// Refused: a cycle, but under the fee and profit floor.
    under_floor: u64,
    /// Refused for any other reason (a read, the trigger, the policy).
    refused: u64,
    /// Cycles sent, and cycles not sent (bounds, admission, build).
    sent: u64,
    not_sent: u64,
    /// Asked-about triggers reported landed, and reverted.
    landed: u64,
    reverted: u64,
    /// The other refusals by the start of their reason, digits dropped.
    reasons: std::collections::BTreeMap<String, u64>,
    /// Unmodelled instructions naming a watched pool, by program and
    /// discriminator, at most [`UNMODELLED_KINDS_MAX`].
    unmodelled: std::collections::BTreeMap<String, u64>,
    /// Triggers from a slot already passed, by [`Source`].
    passed: [u64; 3],
    /// Of those, from the slot just before in the same leader's window.
    passed_previous: u64,
    /// Triggers a later one in the same read on the same token superseded.
    superseded: u64,
    /// How long triggers waited in the ring, by whether the desk was parked.
    wakes: Wakes,
}

/// A minute of the desk's wakes: each trigger's time in the ring, apart for
/// the desk parked (waiting on a wake) or not (spinning, or busy with the
/// triggers before), and the desk's own work between waking and reading the
/// ring. At most [`WAKES_MAX`] samples each.
#[derive(Debug, Default)]
struct Wakes {
    parked: Vec<u32>,
    awake: Vec<u32>,
    bookkeeping: Vec<u32>,
}

/// Samples a minute keeps of each: thousands of triggers a minute at the
/// busiest.
const WAKES_MAX: usize = 8_192;

impl Wakes {
    fn record(
        &mut self,
        is_parked: bool,
        bookkeeping: Duration,
        in_ring: impl Iterator<Item = Duration>,
    ) {
        let micros = |at: Duration| u32::try_from(at.as_micros()).unwrap_or(u32::MAX);
        if self.bookkeeping.len() < WAKES_MAX {
            self.bookkeeping.push(micros(bookkeeping));
        }
        let samples = if is_parked {
            &mut self.parked
        } else {
            &mut self.awake
        };
        for wait in in_ring {
            if samples.len() == WAKES_MAX {
                break;
            }
            samples.push(micros(wait));
        }
    }

    /// `n p50/p90/p99` of each, for the minute's line.
    fn summary(&mut self) -> String {
        let of = |samples: &mut Vec<u32>| {
            if samples.is_empty() {
                return "none".to_string();
            }
            samples.sort_unstable();
            let at = |q: usize| samples[(samples.len() - 1) * q / 100];
            format!("{} {}/{}/{}", samples.len(), at(50), at(90), at(99))
        };
        format!(
            "parked {} | awake {} | bookkeeping {}",
            of(&mut self.parked),
            of(&mut self.awake),
            of(&mut self.bookkeeping)
        )
    }
}

/// Distinct unmodelled instructions a minute's tally counts: a venue has a
/// few dozen instructions, and the busiest are what matter.
const UNMODELLED_KINDS_MAX: usize = 16;

/// Distinct other-refusal reasons a minute's tally keeps: the rest count
/// in `refused` alone.
const REASONS_MAX: usize = 8;
/// The characters of a reason kept as its key.
const REASON_CHARS_MAX: usize = 48;

impl Tally {
    /// Count an unmodelled instruction of `program` by its discriminator.
    fn unmodelled(&mut self, program: &Pubkey, discriminator: &[u8; 8]) {
        let hex: String = discriminator.iter().map(|b| format!("{b:02x}")).collect();
        let key = format!("{}:{hex}", &program.to_string()[..8]);
        if self.unmodelled.len() < UNMODELLED_KINDS_MAX || self.unmodelled.contains_key(&key) {
            *self.unmodelled.entry(key).or_default() += 1;
        }
        assert!(self.unmodelled.len() <= UNMODELLED_KINDS_MAX);
    }

    fn refusal(&mut self, reason: &str) {
        if reason.starts_with("no cycle") {
            self.no_cycle += 1;
        } else if reason.starts_with("gross") {
            self.under_floor += 1;
        } else {
            self.refused += 1;
            let key: String = reason
                .chars()
                .filter(|c| !c.is_ascii_digit())
                .take(REASON_CHARS_MAX)
                .collect();
            if self.reasons.len() < REASONS_MAX || self.reasons.contains_key(&key) {
                *self.reasons.entry(key).or_default() += 1;
            }
            assert!(self.reasons.len() <= REASONS_MAX);
        }
    }
}

/// How long a desk on a core of its own spins for the next trigger before
/// it parks: a burst's next trigger is taken at once, and an idle desk
/// spins this long a wake, a few times a second at most.
const SPIN: Duration = Duration::from_micros(100);

/// Signatures the desk took lately: a shred reader's candidate comes back
/// as its verified copy (`live::deshred`), and is decided on once. As many
/// as the ring remembers to drop its own repeats.
const HANDLED_MAX: usize = 2 * super::super::deshred::DESHRED_TRANSACTIONS_MAX;

/// How long a decision on a shred reader's candidate waits for its verdict
/// before it is dropped: the reader's signature check took 42 µs at the
/// median and about 300 µs at the 90th percentile on a mainnet node
/// (2026-12-20), so this is ten times that, and a trigger later than that
/// has mostly been taken.
const VERDICT_WAIT: Duration = Duration::from_millis(3);

/// The signatures the desk took, the oldest dropped past [`HANDLED_MAX`].
#[derive(Debug, Default)]
struct Handled {
    order: VecDeque<[u8; 64]>,
    set: std::collections::HashSet<[u8; 64]>,
}

impl Handled {
    /// Whether `signature` is new to the desk; remembers it.
    fn first(&mut self, signature: [u8; 64]) -> bool {
        if !self.set.insert(signature) {
            return false;
        }
        self.order.push_back(signature);
        if self.order.len() > HANDLED_MAX {
            let oldest = self.order.pop_front().expect("a non-empty queue");
            self.set.remove(&oldest);
        }
        assert!(
            self.order.len() <= HANDLED_MAX && self.set.len() == self.order.len(),
            "the handled signatures are bounded"
        );
        true
    }
}

/// Until the signature check of the trigger `signature` is known, at most
/// [`VERDICT_WAIT`]: `Ok` once verified, `Err` if forged, late or
/// forgotten. Nothing is ever signed on an unverified trigger. `spin` on a
/// desk's own core: the verdict usually lands within [`SPIN`].
async fn verdict(
    deshreds: &super::super::deshred::Deshreds,
    signature: &[u8; 64],
    spin: bool,
) -> Result<(), String> {
    use super::super::deshred::Verdict;
    let deadline = tokio::time::Instant::now() + VERDICT_WAIT;
    // Subscribed before the first look: a verdict between the look and the
    // wait still wakes it.
    let mut pushed = deshreds.subscribe();
    loop {
        match deshreds.verdict(signature) {
            Some(Verdict::Verified) => return Ok(()),
            Some(Verdict::Pending) => {}
            Some(Verdict::Forged) => {
                tracing::warn!(
                    counter.mtx_reactive_verdicts_forged = 1_u64,
                    "a reactive decision dropped: its trigger's signature was forged"
                );
                return Err("its trigger's signature was forged".to_string());
            }
            None => return Err("its trigger's verdict was forgotten".to_string()),
        }
        if spin {
            let spun = Instant::now();
            while !pushed.has_changed().unwrap_or(true) && spun.elapsed() < SPIN {
                std::hint::spin_loop();
            }
        }
        // Every push wakes it, so this ends by the deadline however busy
        // the ring is.
        match tokio::time::timeout_at(deadline, pushed.changed()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err("the deshred ring closed".to_string()),
            Err(_) => {
                tracing::info!(
                    counter.mtx_reactive_verdicts_late = 1_u64,
                    "a reactive decision dropped: its trigger's verdict came late"
                );
                return Err(format!(
                    "its trigger's verdict didn't come within {} ms",
                    VERDICT_WAIT.as_millis()
                ));
            }
        }
    }
}

/// Set when the task that started a pinned desk ends (aborted when its
/// strategy is started again or gone): the desk's thread then returns.
struct StopOnDrop(Arc<std::sync::atomic::AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// [`react`], on a thread of its own pinned to `config.core` with a runtime
/// of its own, so a trigger never waits behind the strategies' tasks; on
/// this runtime when the desk has no core. Discovery stays here.
async fn react_on_core(config: Arc<Config>, list: Arc<RwLock<Watchlist>>) {
    let Some(core) = config.core else {
        return react(config, list, None).await;
    };
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _stop_on_drop = StopOnDrop(stop.clone());
    let (done, finished) = tokio::sync::oneshot::channel();
    let name = config.name.clone();
    let spawned = std::thread::Builder::new()
        .name("mtx-desk".into())
        .spawn(move || {
            if !super::super::strategies::pin_current_thread(core) {
                tracing::warn!(strategy = %config.name, core, "a reactive desk couldn't be pinned");
            }
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(runtime) => runtime.block_on(react(config, list, Some(stop))),
                Err(error) => {
                    tracing::error!(strategy = %config.name, %error, "a reactive desk's runtime failed");
                }
            }
            // The receiver is gone when this task was aborted: nobody waits.
            let _ = done.send(());
        });
    match spawned {
        // Until the desk returns; dropping this (an abort) stops it.
        Ok(_) => {
            let _ = finished.await;
        }
        Err(error) => tracing::error!(strategy = %name, %error, "a reactive desk's thread failed"),
    }
}

async fn react(
    config: Arc<Config>,
    list: Arc<RwLock<Watchlist>>,
    stop: Option<Arc<std::sync::atomic::AtomicBool>>,
) {
    let mut tally = Tally::default();
    let mut tallied_at = Instant::now();
    let mut cursor = None;
    let mut budget = Budget {
        slot: 0,
        candidates: 0,
        sent: VecDeque::with_capacity(SENT_REMEMBERED_MAX),
    };
    let signer = config.keypair.pubkey();
    let asker = ASKERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let reliability_spec = config.spec.trigger_reliability;
    let mut reliability = super::reliability::Reliability::new(reliability_spec.prior_success_bps);
    // Its own receiver: the pending-intent waker takes `arrival`'s permits.
    let mut pushed = config.watch.deshreds.subscribe();
    let mut handled = Handled::default();
    loop {
        // Whether the next trigger found the desk parked rather than
        // spinning or busy: its wake is counted apart.
        let mut is_parked = false;
        if let Some(stop) = &stop {
            if stop.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }
            // A thread of its own: spin a moment before parking, so the
            // next trigger is taken the instant it lands.
            let spun = Instant::now();
            while !pushed.has_changed().unwrap_or(true) && spun.elapsed() < SPIN {
                std::hint::spin_loop();
            }
            is_parked = !pushed.has_changed().unwrap_or(true);
        }
        let arrived = tokio::time::timeout(ARRIVAL_WAIT, pushed.changed()).await;
        let woke_at = Instant::now();
        if matches!(arrived, Ok(Err(_))) {
            return;
        }
        match (config.running)() {
            None => return,
            // Paused: nothing is sent, but an evidence-only desk still
            // decides and logs.
            Some(false) if !config.spec.evidence_only => continue,
            Some(_) => {}
        }
        if tallied_at.elapsed() >= EVICT_EVERY {
            let (kinds, awaited) = reliability.sizes();
            tracing::info!(strategy = %config.name, swaps = tally.swaps, over_budget = tally.over_budget,
                kinds, awaited, outcomes_landed = tally.landed, outcomes_reverted = tally.reverted,
                no_cycle = tally.no_cycle, under_floor = tally.under_floor, refused = tally.refused,
                sent = tally.sent, not_sent = tally.not_sent, reasons = ?tally.reasons,
                unmodelled = ?tally.unmodelled,
                passed_shred_reader = tally.passed[Source::ShredReader as usize],
                passed_validator = tally.passed[Source::Validator as usize],
                passed_replay = tally.passed[Source::Replay as usize],
                passed_previous = tally.passed_previous, superseded = tally.superseded,
                route_repeats = config.routes.lock().map_or(0, |routes| routes.suppressed),
                wakes_us_n_p50_p90_p99 = %tally.wakes.summary(),
                compute_venues = config.compute.sizes().0, compute_awaited = config.compute.sizes().1,
                "reactive desk minute");
            super::timing::of(&config.name).candidates(mtx_core::control::CandidateCounts {
                over_budget: tally.over_budget,
                passed_shred_reader: tally.passed[Source::ShredReader as usize],
                passed_validator: tally.passed[Source::Validator as usize],
                passed_replay: tally.passed[Source::Replay as usize],
                passed_previous: tally.passed_previous,
            });
            tally = Tally::default();
            tallied_at = Instant::now();
        }
        if arrived.is_err() && cursor.is_some() {
            continue;
        }
        let outcomes: Vec<(super::outcomes::Signature, bool)> = config
            .watch
            .outcomes
            .take(asker)
            .iter()
            .map(|outcome| (outcome.signature, outcome.succeeded))
            .collect();
        tally.landed += outcomes.iter().filter(|(_, landed)| *landed).count() as u64;
        tally.reverted += outcomes.iter().filter(|(_, landed)| !*landed).count() as u64;
        for signature in reliability.absorb(&outcomes, Instant::now()) {
            config.watch.outcomes.forget(&signature);
        }
        // What our own cycles' swaps used teaches their venues' compute.
        for outcome in config.watch.outcomes.take(config.compute.asker) {
            config
                .compute
                .ran(&outcome.signature, &outcome.instructions);
        }
        for signature in config.compute.expire(Instant::now()) {
            config.watch.outcomes.forget(&signature);
        }
        let (read, next) = config.watch.deshreds.since(cursor);
        cursor = Some(next);
        let seen_at = Instant::now();
        tally.wakes.record(
            is_parked,
            seen_at.saturating_duration_since(woke_at),
            read.received
                .iter()
                .map(|received| seen_at.saturating_duration_since(*received)),
        );
        assert_eq!(
            read.received.len(),
            read.transactions.len(),
            "a time per transaction"
        );
        let pending = config.registry.decode(&read.transactions);
        let mut acted_on = 0usize;
        let mut gathered: Newest<Gathered> = Newest::default();
        for (at, transaction) in read.transactions.iter().enumerate() {
            // Our own transactions come back through the feed too.
            if transaction.account_keys.first() == Some(&signer.to_bytes()) {
                continue;
            }
            // A candidate's verified copy follows it into the ring: the
            // desk decided on the candidate already.
            if !handled.first(transaction.signature) {
                continue;
            }
            let is_forged = !transaction.is_verified()
                && config.watch.deshreds.verdict(&transaction.signature)
                    == Some(super::super::deshred::Verdict::Forged);
            if is_forged {
                tally.refusal("its trigger's signature was forged");
                continue;
            }
            let intents: Vec<&Pending> = pending
                .iter()
                .filter(|p| p.signature == transaction.signature)
                .collect();
            let swaps: Vec<(&Pending, Swap)> = intents
                .iter()
                .filter_map(|p| match p.intent {
                    Intent::Swap(swap) => Some((*p, swap)),
                    _ => None,
                })
                .collect();
            let slot = transaction.slot;
            let decoded: Vec<u8> = intents.iter().map(|p| p.instruction).collect();
            let (watched, legs, bridges, moved) = {
                let list = list.read().expect("watch list never poisoned");
                let watched = swaps.iter().find_map(|(p, swap)| {
                    let pool = Pubkey::new_from_array(swap.pool);
                    list.token_of(&pool).map(|token| (*p, pool, token.clone()))
                });
                let legs = unmodelled_legs(transaction, &decoded, |account| {
                    list.writer_of_state(account)
                });
                let moved = match &legs {
                    Unmodelled::Names { account, .. } => list.pool_of_state(account).copied(),
                    _ => None,
                };
                (watched, legs, list.bridges().to_vec(), moved)
            };
            // A watched pool an unmodelled instruction moves (a router's
            // CPI, whose amounts its own data doesn't show) is remembered
            // for its slot, trigger or not: a decision on that pool can't
            // know its state there.
            if let Some(pool) = moved {
                config
                    .writes
                    .lock()
                    .expect("slot writes never poisoned")
                    .taint(slot, pool);
            }
            if swaps.is_empty() {
                continue;
            }
            let kind = kind_of(transaction);
            let landing_bps = reliability.estimate(kind);
            let refusal = refusal_for(config.spec.unmodelled_triggers, &legs);
            // What ran ahead of it in its slot, then it: a transaction whose
            // unmodelled legs may move a pool, or of a kind that seldom
            // lands, isn't counted as having moved its pools for later
            // triggers.
            let ahead: Vec<Swap> = {
                let mut writes = config.writes.lock().expect("slot writes never poisoned");
                let ahead = writes.of(slot).to_vec();
                if refusal.is_none() && landing_bps >= reliability_spec.success_bps_min {
                    writes.push(slot, swaps.iter().map(|(_, swap)| *swap));
                }
                ahead
            };
            let Some((pending, pool, token)) = watched else {
                continue;
            };
            if acted_on == PENDING_PER_READ_MAX {
                break;
            }
            acted_on += 1;
            tally.swaps += 1;
            // Its outcome teaches its kind's landing rate, acted on or not.
            if config.watch.outcomes.ask(asker, transaction.signature)
                && !reliability.wait(transaction.signature, kind, Instant::now())
            {
                config.watch.outcomes.forget(&transaction.signature);
            }
            if let Some(reason) = refusal {
                if let Unmodelled::Names {
                    program,
                    discriminator,
                    ..
                } = &legs
                {
                    tally.unmodelled(program, discriminator);
                }
                tally.refusal(&reason);
                continue;
            }
            if landing_bps < reliability_spec.success_bps_min {
                tally.refusal(&format!(
                    "the trigger's kind lands {landing_bps} bps, under the threshold"
                ));
                continue;
            }
            // Decided after the batch is gathered, only if no later trigger
            // in it moves the same token: that one's pools already include
            // this one's swaps (`ahead`), and its state is the one a send
            // would meet.
            // Its position changes on the token's pools, each after the
            // swaps that run before it in the transaction.
            let liquidity: Vec<(usize, LiquidityMove)> = transaction
                .instructions
                .iter()
                .enumerate()
                .filter_map(|(at, instruction)| {
                    let change = super::super::pending::amm::liquidity_move(
                        &transaction.account_keys,
                        instruction,
                    )?;
                    let is_token_pool = token
                        .pools
                        .iter()
                        .chain(&token.bridged)
                        .any(|pool| pool.address.to_bytes() == change.pool);
                    let before = swaps
                        .iter()
                        .filter(|(p, s)| usize::from(p.instruction) < at && on_token(&token, s))
                        .count();
                    is_token_pool.then_some((before, change))
                })
                .collect();
            let mint = token.mint;
            let superseded = gathered.push(
                mint,
                Gathered {
                    at,
                    pending,
                    pool,
                    token,
                    bridges,
                    slot,
                    ahead,
                    own: swaps.iter().map(|(_, s)| *s).collect(),
                    legs,
                    landing_bps,
                    liquidity,
                },
            );
            tally.superseded += u64::from(superseded);
        }
        // Newest first: the latest trigger is the likeliest to still pay,
        // and one from a slot the desk has passed is turned away.
        for Gathered {
            at,
            pending,
            pool,
            token,
            bridges,
            slot,
            ahead,
            own,
            legs,
            landing_bps,
            liquidity,
        } in gathered.newest_first()
        {
            let transaction = &read.transactions[at];
            match budget.candidate(slot, &config.spec) {
                Candidacy::Taken => {}
                Candidacy::OverCap => {
                    tally.over_budget += 1;
                    continue;
                }
                Candidacy::Passed {
                    is_previous_in_window,
                } => {
                    // Turned away even from the slot just before in the
                    // same leader's window: none of 900 decided on a
                    // mainnet node had a cycle that paid (2026-12-20).
                    tally.passed[Source::of(transaction) as usize] += 1;
                    tally.passed_previous += u64::from(is_previous_in_window);
                    continue;
                }
            }
            let ahead: Vec<Swap> = ahead.into_iter().filter(|s| on_token(&token, s)).collect();
            let own: Vec<Swap> = own.into_iter().filter(|s| on_token(&token, s)).collect();
            // The watch list maps a token's bridged pools to it too, so a
            // trigger found through one always keeps a leg; refuse rather
            // than decide on nothing if that ever stops holding.
            if own.is_empty() {
                tally.refusal("the trigger moves none of its token's pools");
                continue;
            }
            let mut timeline = Timeline {
                received: read.received[at],
                source: Source::of(transaction),
                stamps: transaction.stamps,
                woke: seen_at,
                read: None,
                searched: None,
                built: None,
                verdict: None,
                signed: None,
                hot: None,
                miss: None,
                quotes: None,
                spans: [0; Span::COUNT],
                span_from: None,
                sent: None,
            };
            let decision = decide(
                &config,
                &token,
                &bridges,
                pool,
                Pendings {
                    slot,
                    ahead: &ahead,
                    own: &own,
                    liquidity: &liquidity,
                    later: &[],
                    scanning: false,
                },
                &mut timeline,
            )
            .await
            .and_then(|decision| {
                let cost = BASE_FEE_LAMPORTS + decision.bid_lamports;
                if reliability_spec.worth(landing_bps, decision.gross(), cost) {
                    Ok(decision)
                } else {
                    Err(format!(
                        "expected value negative at the trigger's landing rate of {landing_bps} bps"
                    ))
                }
            });
            if let Err(reason) = &decision {
                tally.refusal(reason);
            }
            let evidence = Evidence {
                landing_bps,
                legs_applied: own.len(),
                ignored: match &legs {
                    Unmodelled::Disjoint(programs) => programs.clone(),
                    _ => Vec::new(),
                },
            };
            match act(
                &config,
                &mut budget,
                pending,
                token.mint,
                decision,
                timeline,
                evidence,
            )
            .await
            {
                Acted::Refused => {}
                Acted::Sent => tally.sent += 1,
                Acted::NotSent => tally.not_sent += 1,
            }
        }
    }
}

/// One read's items by key, in arrival order, each superseded by a later
/// one of its key: what's left, newest first, is the newest of each key.
struct Newest<T> {
    items: Vec<Option<T>>,
    at: std::collections::HashMap<Pubkey, usize>,
}

impl<T> Default for Newest<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            at: std::collections::HashMap::new(),
        }
    }
}

impl<T> Newest<T> {
    /// Keep `item` of `key`; whether it superseded an earlier one.
    fn push(&mut self, key: Pubkey, item: T) -> bool {
        assert!(
            self.items.len() < PENDING_PER_READ_MAX,
            "bounded by a read's triggers"
        );
        let superseded = self.at.insert(key, self.items.len());
        if let Some(older) = superseded {
            assert!(
                self.items[older].take().is_some(),
                "an item superseded once"
            );
        }
        self.items.push(Some(item));
        superseded.is_some()
    }

    /// The newest of each key, newest first.
    fn newest_first(self) -> impl Iterator<Item = T> {
        self.items.into_iter().rev().flatten()
    }
}

/// A trigger of one read that passed its own checks, waiting for the read's
/// later triggers to say whether it is still the newest on its token.
struct Gathered<'a> {
    /// Its place in the read.
    at: usize,
    pending: &'a Pending,
    pool: Pubkey,
    token: super::discovery::WatchedToken,
    bridges: Vec<Pool>,
    slot: u64,
    /// What ran ahead of it in its slot, and its own swaps.
    ahead: Vec<Swap>,
    own: Vec<Swap>,
    legs: Unmodelled,
    landing_bps: u32,
    /// Its own position changes on the token's pools ([`Pendings`]).
    liquidity: Vec<(usize, LiquidityMove)>,
}

/// Whether `swap` moves one of `token`'s pools: a settlement pool or a
/// bridged pool, every pool a decision on it may trade through.
fn on_token(token: &super::discovery::WatchedToken, swap: &Swap) -> bool {
    token
        .pools
        .iter()
        .chain(&token.bridged)
        .any(|pool| pool.address.to_bytes() == swap.pool)
}

/// The pending swaps a decision applies, for a bank that hasn't run `slot`:
/// those seen earlier in it on the token's pools, then the trigger
/// transaction's own, every leg of it.
struct Pendings<'a> {
    slot: u64,
    ahead: &'a [Swap],
    own: &'a [Swap],
    /// The trigger's own changes to its pools' positions, each with the
    /// number of its own swaps that run before it: applied in the
    /// transaction's order.
    liquidity: &'a [(usize, LiquidityMove)],
    /// For a scan, the swaps the trigger loop saw in slots after the
    /// scanned write's, each with its slot: those its bank hasn't run.
    later: &'a [(u64, Swap)],
    /// A scan of a pool the bank wrote in `slot`: nothing to predict, and
    /// the bank read must already have run `slot`.
    scanning: bool,
}

/// Who read a trigger from shreds first: the ring keeps the first copy of a
/// signature, and the timeline says whose it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// The validator's deshred notification: only once the trigger's whole
    /// data set arrived. It names the data set's shreds.
    Validator,
    /// A shred reader beside it (`mtx-shredtap`), as early as the shreds
    /// holding the transaction allow. It names none.
    ShredReader,
    /// No transaction: a pool the replayed bank wrote, found by the scan.
    Replay,
}

impl Source {
    fn of(transaction: &DeshredTransaction) -> Self {
        match transaction.shreds {
            Some(_) => Self::Validator,
            None => Self::ShredReader,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Validator => "validator",
            Self::ShredReader => "shred_reader",
            Self::Replay => "replay",
        }
    }

    fn timing(self) -> mtx_core::control::TriggerSource {
        use mtx_core::control::TriggerSource;
        match self {
            Self::Validator => TriggerSource::Validator,
            Self::ShredReader => TriggerSource::ShredReader,
            Self::Replay => TriggerSource::Replay,
        }
    }
}

/// The parts of a decision past its search, timed one after the other:
/// each ends where the next begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Span {
    /// The floor and the bid, from the search's end.
    Floor,
    /// The tip market: rival bids and the compute limit.
    TipMarket,
    /// The delivery route and its tip.
    Route,
    /// The exact plan of the chosen size.
    Plan,
    /// The policy's bounds.
    Check,
    /// Admission's per-minute bound and the send's start.
    Act,
    /// The instructions and the plan, its size checked.
    Transaction,
    /// The risk book's legs, after the verdict.
    Legs,
}

impl Span {
    const COUNT: usize = 8;
    const ALL: [Span; Span::COUNT] = [
        Span::Floor,
        Span::TipMarket,
        Span::Route,
        Span::Plan,
        Span::Check,
        Span::Act,
        Span::Transaction,
        Span::Legs,
    ];
}

impl Timeline {
    /// End `span` now: it began where the last ended, or at the search's
    /// end, or after the verdict for the legs.
    fn span(&mut self, span: Span) {
        let now = Instant::now();
        let from = match span {
            Span::Floor => self.searched,
            Span::Legs => self.verdict,
            _ => self.span_from,
        };
        if let Some(from) = from {
            let micros = now.saturating_duration_since(from).as_micros();
            self.spans[span as usize] = u32::try_from(micros).unwrap_or(u32::MAX);
        }
        self.span_from = Some(now);
    }

    /// The spans reached, by name, for the timeline's log.
    fn spans_us(&self) -> String {
        Span::ALL
            .iter()
            .filter(|span| self.spans[**span as usize] > 0)
            .map(|span| format!("{span:?} {}", self.spans[*span as usize]))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Its points for [`super::timing`]: the stamps from before the ring on
    /// the runtime's clock, then the desk's own.
    fn points(&self) -> super::timing::Points {
        super::timing::Points {
            ring: Some(self.received),
            woke: Some(self.woke),
            read: self.read,
            searched: self.searched,
            built: self.built,
            verdict: self.verdict,
            signed: self.signed,
            sent: self.sent,
            quotes: self.quotes,
            ..super::timing::Points::default()
        }
        .with_stamps(self.stamps.as_ref())
    }
}

/// A slot's length on mainnet: what a leader's window lasts when the slot's
/// last shred hasn't arrived yet.
pub const SLOT: Duration = Duration::from_millis(400);

/// When each stage of one opportunity happened.
#[derive(Debug, Clone, Copy)]
struct Timeline {
    /// The trigger reached the deshred ring.
    received: Instant,
    /// Which reader put it there first.
    source: Source,
    /// A shred reader's stamps, and the runtime's, from before the ring.
    stamps: Option<mtx_core::feed::ShredStamps>,
    /// The desk read it.
    woke: Instant,
    /// The pools' states and the wallet were read.
    read: Option<Instant>,
    /// The prediction and route search were done.
    searched: Option<Instant>,
    /// The transaction was built, before it was signed and sent.
    built: Option<Instant>,
    /// The trigger's signature check was known, after the build: at once
    /// unless it was a shred reader's candidate whose verdict was out.
    verdict: Option<Instant>,
    /// The transaction was signed.
    signed: Option<Instant>,
    /// Whether its pools came from the cache without an await (`None`
    /// before the read).
    hot: Option<bool>,
    /// Why they didn't, and the kind of account that made them read through.
    miss: Option<(
        mtx_core::control::ReadMiss,
        Option<mtx_core::control::AccountRole>,
    )>,
    /// Quotes its route search took (`None` before the search).
    quotes: Option<u64>,
    /// Microseconds each [`Span`] of the build took, and when the last
    /// one ended.
    spans: [u32; Span::COUNT],
    span_from: Option<Instant>,
    /// The send returned.
    sent: Option<Instant>,
}

/// `at` in microseconds after `origin`, negative before it.
fn micros_after(origin: Instant, at: Option<Instant>) -> Option<i64> {
    let at = at?;
    Some(if at >= origin {
        i64::try_from(at.duration_since(origin).as_micros()).unwrap_or(i64::MAX)
    } else {
        -i64::try_from(origin.duration_since(at).as_micros()).unwrap_or(i64::MAX)
    })
}

/// One swap of a decided cycle: its pool, the state it was quoted on, the
/// order sent and its quote.
#[derive(Debug, Clone)]
struct PlannedSwap {
    pool: Pool,
    /// Shared with the decision's other reads: a state holds its tick or
    /// bin arrays, kilobytes a copy would cost.
    state: Arc<State>,
    order: SwapOrder,
    quoted: Quoted,
}

/// A decided cycle's shape, for its evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// Two pools, the entry buying an exact intermediate amount.
    PairExactOut,
    /// Two pools, the entry paying an exact settlement input.
    PairExactIn,
    /// Three pools through a bridge token, every hop an exact input.
    Chain,
}

/// A cycle worth sending: its swaps in order, priced and bounded.
#[derive(Clone)]
struct Decision {
    swaps: Vec<PlannedSwap>,
    shape: Shape,
    /// Settlement atoms the first swap pays, as quoted.
    input_atoms: u64,
    /// What the first swap delivers, as quoted.
    intermediate_atoms: u64,
    /// Settlement atoms the last swap returns, as quoted.
    return_atoms: u64,
    bid_lamports: u64,
    /// Which arm of the priority-fee comparison its bid is.
    bid_arm: BidArm,
    /// The most the entry may pay: its quote plus any slack.
    input_max: u64,
    return_min: u64,
    available: u64,
    token_account_exists: bool,
    /// Whether the token charges a Token-2022 transfer fee: its account
    /// then keeps withheld fees and can't be closed in the cycle.
    transfer_fee: bool,
    /// The cycle's token, whose account it may open.
    token: crate::venue::amm::Token,
    /// The bank the pools were read at, and whether the pending swap was
    /// applied to it (only to a bank older than its slot).
    bank_slot: u64,
    applied: bool,
    /// Swaps seen earlier in the trigger's slot that were applied first.
    ahead_applied: u32,
    /// How it travels: plain, or a tipped bundle to the leader in reach.
    route: super::super::bundle::Decision,
    /// The inclusion plan it was admitted on, when a policy planned it.
    inclusion: Option<mtx_core::inclusion::Sent>,
}

impl Decision {
    fn gross(&self) -> u64 {
        self.return_atoms.saturating_sub(self.input_atoms)
    }
}

/// The best route found, before pricing: a pair of pools or a chain.
enum Found {
    Pair(usize, usize, Box<Cycle>),
    Chain(Vec<(usize, Direction)>, Chain),
}

impl Found {
    #[cfg(test)]
    fn clone_found(&self) -> Self {
        match self {
            Self::Pair(e, x, c) => Self::Pair(*e, *x, c.clone()),
            Self::Chain(h, c) => Self::Chain(h.clone(), c.clone()),
        }
    }

    fn gross(&self) -> u64 {
        match self {
            Self::Pair(_, _, cycle) => cycle.gross(),
            Self::Chain(_, chain) => chain.gross(),
        }
    }

    /// What it pays in, in the settlement token.
    fn input_atoms(&self) -> u64 {
        match self {
            Self::Pair(_, _, cycle) => cycle.input_atoms,
            Self::Chain(_, chain) => chain.input_atoms(),
        }
    }

    /// The pools it trades through, by index, in order.
    fn pools(&self) -> Vec<usize> {
        match self {
            Self::Pair(entry, exit, _) => vec![*entry, *exit],
            Self::Chain(hops, _) => hops.iter().map(|(i, _)| *i).collect(),
        }
    }
}

/// The best cycle `swap` through `trigger` leaves among the token's pools
/// (two of its settlement pools, or one of them, a bridged pool and a
/// bridge pool), priced and bounded, or why there is none.
/// How long a scan waits for a write before re-checking its strategy.
const SCAN_WAIT: Duration = Duration::from_millis(400);
/// Writes deferred for a bank read that hasn't run their slot yet, at most:
/// a few slots of every scanned pool.
const SCAN_DEFERRED_MAX: usize = 1_024;
/// A deferred write older than this many slots is dropped: its pool has
/// been written again, or the moment has passed.
const SCAN_DEFERRED_SLOTS_MAX: u64 = 4;
/// The round trip a scan prices when no cycle pays, to log how close the
/// best pair came: 0.01 SOL, small enough that impact barely moves it.
const SCAN_PROBE_LAMPORTS: u64 = 10_000_000;
/// Opportunities tracked for persistence at once, at most.
const PERSISTENT_MAX: usize = 1_024;
/// A tracked opportunity unseen this many slots is forgotten.
const PERSISTENT_SLOTS_MAX: u64 = 150;

/// For each token, when a profitable cycle through it was first and last
/// seen: how long a mispricing persists, the scan's central evidence.
#[derive(Debug, Default)]
struct Persistence {
    seen: std::collections::HashMap<Pubkey, (u64, u64)>,
}

impl Persistence {
    /// Note a profitable cycle through `token` in `slot`; its age in slots.
    fn seen(&mut self, token: Pubkey, slot: u64) -> u64 {
        if self.seen.len() >= PERSISTENT_MAX && !self.seen.contains_key(&token) {
            self.forget_before(slot.saturating_sub(PERSISTENT_SLOTS_MAX));
            if self.seen.len() >= PERSISTENT_MAX {
                return 0;
            }
        }
        let entry = self.seen.entry(token).or_insert((slot, slot));
        if slot > entry.1.saturating_add(PERSISTENT_SLOTS_MAX) {
            *entry = (slot, slot);
        }
        entry.1 = entry.1.max(slot);
        assert!(entry.0 <= entry.1, "first seen before last");
        entry.1 - entry.0
    }

    /// A token whose cycle stopped paying: its next one starts afresh.
    fn closed(&mut self, token: &Pubkey) {
        self.seen.remove(token);
    }

    fn forget_before(&mut self, slot: u64) {
        self.seen.retain(|_, (_, last)| *last >= slot);
    }
}

/// The best probe margin through `pool` among `token`'s settlement pools,
/// on the bank's state, with how many ordered pairs were priced: the
/// near miss a scan logs when no cycle pays.
async fn near_miss(
    config: &Config,
    token: &super::discovery::WatchedToken,
    pool: Pubkey,
) -> (u32, Option<i64>) {
    let reads = config.reads.as_ref();
    let states =
        futures_util::future::join_all(token.pools.iter().map(|p| State::read(reads, p))).await;
    let Some(changed) = token.pools.iter().position(|p| p.address == pool) else {
        return (0, None);
    };
    let leg = |i: usize| -> Option<Leg<'_>> {
        Some(Leg {
            pool: &token.pools[i],
            state: states[i].as_ref().ok()?,
            settlement_is_base: token.pools[i].base.mint == config.settlement,
        })
    };
    let mut priced = 0u32;
    let mut best: Option<i64> = None;
    for other in 0..token.pools.len() {
        if other == changed {
            continue;
        }
        for (entry, exit) in [(changed, other), (other, changed)] {
            let (Some(entry), Some(exit)) = (leg(entry), leg(exit)) else {
                continue;
            };
            priced += 1;
            if let Some(bps) = cycle::margin_bps(entry, exit, SCAN_PROBE_LAMPORTS) {
                best = Some(best.map_or(bps, |b| b.max(bps)));
            }
        }
    }
    assert!(
        priced as usize <= 2 * token.pools.len(),
        "two orders a pair"
    );
    (priced, best)
}

/// The scanned writes worth re-pricing now: per token, its newest written
/// pool, oldest first, at most `limit`, those the bank read hasn't reached
/// deferred.
fn scan_batch(
    writes: Vec<([u8; 32], u64)>,
    token_of: impl Fn(&Pubkey) -> Option<Pubkey>,
    bank_slot: u64,
    limit: usize,
    deferred: &mut Vec<([u8; 32], u64)>,
) -> Vec<(Pubkey, u64)> {
    let mut newest: std::collections::HashMap<Pubkey, (Pubkey, u64)> = Default::default();
    let tip = writes
        .iter()
        .map(|(_, slot)| *slot)
        .max()
        .unwrap_or(bank_slot);
    let mut waiting = Vec::new();
    for (address, slot) in writes.into_iter().chain(std::mem::take(deferred)) {
        if slot.saturating_add(SCAN_DEFERRED_SLOTS_MAX) < tip.max(bank_slot) {
            continue;
        }
        if slot > bank_slot {
            waiting.push((address, slot));
            continue;
        }
        let pool = Pubkey::new_from_array(address);
        let Some(token) = token_of(&pool) else {
            continue;
        };
        let entry = newest.entry(token).or_insert((pool, slot));
        if slot > entry.1 {
            *entry = (pool, slot);
        }
    }
    waiting.truncate(SCAN_DEFERRED_MAX);
    *deferred = waiting;
    let mut batch: Vec<(Pubkey, u64)> = newest.into_values().collect();
    batch.sort_by_key(|(_, slot)| *slot);
    batch.truncate(limit);
    assert!(batch.len() <= limit, "a scan's batch is bounded");
    batch
}

/// The scan: each time the bank writes a watched token's pool, the best
/// cycle through that pool on the bank's own state, logged as evidence and,
/// unless the spec keeps it evidence-only, sent.
async fn scan(
    config: Arc<Config>,
    list: Arc<RwLock<Watchlist>>,
    spec: mtx_core::reactive::ScanSpec,
) {
    let mut budget = Budget {
        slot: 0,
        candidates: 0,
        sent: VecDeque::with_capacity(SENT_REMEMBERED_MAX),
    };
    let mut tally = Tally::default();
    let mut tallied_at = Instant::now();
    let mut found_per_minute = 0u64;
    let mut persistent = 0u64;
    let mut persistence = Persistence::default();
    let mut deferred = Vec::new();
    let mut priced = 0u64;
    let mut best_margin: Option<(i64, Pubkey)> = None;
    let mut scanned = std::collections::HashSet::new();
    loop {
        config.watch.touches.changed(SCAN_WAIT).await;
        let running = match (config.running)() {
            None => return,
            // Paused: nothing is sent, but an evidence-only desk or scan
            // still decides and logs.
            Some(false) if !config.spec.evidence_only && !spec.evidence_only => continue,
            Some(running) => running,
        };
        // A scan sends only while its strategy runs and neither it nor its
        // desk is evidence-only.
        let sends = running && !spec.evidence_only && !config.spec.evidence_only;
        let (pools, bridges) = {
            let list = list.read().expect("watch list never poisoned");
            (
                list.token_pools()
                    .map(|p| p.to_bytes())
                    .collect::<std::collections::HashSet<_>>(),
                list.bridges().to_vec(),
            )
        };
        // Rewriting the scanned set takes the lock every account write on
        // the validator's thread tries, which then drops the write: only
        // rewrite it when the watch list changed it.
        if pools != scanned {
            if let Err(error) = config.watch.touches.scan(pools.iter().copied()) {
                tracing::warn!(strategy = %config.name, %error, "the scan can't cover every watched pool");
            }
            scanned = pools;
        }
        if tallied_at.elapsed() >= EVICT_EVERY {
            let (best_margin_bps, best_margin_token) = match best_margin {
                Some((bps, token)) => (Some(bps), Some(token.to_string())),
                None => (None, None),
            };
            tracing::info!(strategy = %config.name, scanned = tally.swaps, found = found_per_minute,
                persistent, priced, best_margin_bps, best_margin_token, no_cycle = tally.no_cycle, under_floor = tally.under_floor,
                refused = tally.refused, sent = tally.sent, not_sent = tally.not_sent,
                dropped = config.watch.touches.dropped(), reasons = ?tally.reasons,
                evidence_only = spec.evidence_only, "scan desk minute");
            tally = Tally::default();
            tallied_at = Instant::now();
            found_per_minute = 0;
            persistent = 0;
            priced = 0;
            best_margin = None;
        }
        let writes = config.watch.touches.take();
        let bank_slot = config.fresh.floor();
        let batch = {
            let list = list.read().expect("watch list never poisoned");
            scan_batch(
                writes,
                |pool| list.token_of(pool).map(|token| token.mint),
                bank_slot,
                spec.tokens_per_slot_max as usize,
                &mut deferred,
            )
        };
        for (pool, slot) in batch {
            let Some(token) = list
                .read()
                .expect("watch list never poisoned")
                .token_of(&pool)
                .cloned()
            else {
                continue;
            };
            if token.pools.len() < 2 && token.bridged.is_empty() {
                continue;
            }
            tally.swaps += 1;
            let now = Instant::now();
            let mut timeline = Timeline {
                received: now,
                source: Source::Replay,
                stamps: None,
                woke: now,
                read: None,
                searched: None,
                built: None,
                verdict: None,
                signed: None,
                hot: None,
                miss: None,
                quotes: None,
                spans: [0; Span::COUNT],
                span_from: None,
                sent: None,
            };
            // The swaps the trigger loop saw after the scanned write, on the
            // token's pools: the bank it prices on hasn't run them.
            let later: Vec<(u64, Swap)> = config
                .writes
                .lock()
                .expect("slot writes never poisoned")
                .after(slot)
                .into_iter()
                .filter(|(_, swap)| on_token(&token, swap))
                .collect();
            let decision = decide(
                &config,
                &token,
                &bridges,
                pool,
                Pendings {
                    slot,
                    ahead: &[],
                    own: &[],
                    liquidity: &[],
                    later: &later,
                    scanning: true,
                },
                &mut timeline,
            )
            .await;
            let decision = match decision {
                Ok(decision) => decision,
                Err(reason) => {
                    persistence.closed(&token.mint);
                    if reason.starts_with("no cycle") {
                        let (pairs, margin) = near_miss(&config, &token, pool).await;
                        priced += u64::from(pairs);
                        if let Some(bps) = margin
                            && best_margin.is_none_or(|(best, _)| bps > best)
                        {
                            best_margin = Some((bps, token.mint));
                        }
                    }
                    tally.refusal(&reason);
                    continue;
                }
            };
            found_per_minute += 1;
            let age_slots = persistence.seen(token.mint, slot);
            if age_slots > 0 {
                persistent += 1;
            }
            let decided_us = u64::try_from(timeline.woke.elapsed().as_micros()).unwrap_or(u64::MAX);
            let outcome = if !sends {
                "evidence only".to_string()
            } else if age_slots < u64::from(spec.send_after_slots) {
                tally.not_sent += 1;
                format!(
                    "not sent: paid {age_slots} slots, sends after {}",
                    spec.send_after_slots
                )
            } else if budget.send(Instant::now(), &config.spec) {
                // A scan has no trigger whose verdict could be out.
                match send(&config, None, &decision, &mut timeline).await {
                    Ok(signature) => {
                        tally.sent += 1;
                        format!("sent {signature}")
                    }
                    Err(reason) => {
                        tally.not_sent += 1;
                        format!("not sent: {reason}")
                    }
                }
            } else {
                tally.not_sent += 1;
                "not sent: the per-minute bound".to_string()
            };
            tracing::info!(strategy = %config.name, token = %token.mint, %pool, slot,
                bank_slot = decision.bank_slot, shape = ?decision.shape,
                input_atoms = decision.input_atoms, return_atoms = decision.return_atoms,
                gross = decision.gross(), bid_lamports = decision.bid_lamports,
                input_max = decision.input_max, return_min = decision.return_min,
                available = decision.available, age_slots, decided_us, outcome,
                mids = %leg_mids(&decision), "scan opportunity");
        }
    }
}

/// A trigger's change to a position on one of `pools`, applied to its
/// state from the position's account as the cache holds it (read through
/// to the node when it doesn't, and kept). Refused, rather than decided on
/// a state the change would leave, when the position can't be read or the
/// program would refuse the change.
async fn apply_position(
    config: &Config,
    pools: &[Pool],
    states: &mut [State],
    change: &LiquidityMove,
) -> Result<(), String> {
    let Some(at) = pools
        .iter()
        .position(|p| p.address.to_bytes() == change.pool)
    else {
        return Ok(());
    };
    let position = Pubkey::new_from_array(change.position);
    let cached = config
        .hot
        .as_ref()
        .and_then(|cache| cache.account_now(&position).ok());
    let account = match cached {
        Some(account) => account,
        None => config
            .reads
            .get_account(&position)
            .await
            .map_err(|e| format!("a liquidity change's position: {e}"))?,
    };
    let account = account.ok_or("a liquidity change's position doesn't exist")?;
    super::super::pending::amm::apply_liquidity(&mut states[at], &account.data, change.change)
        .ok_or_else(|| {
            "the trigger's liquidity change wouldn't apply to the pool's state".to_string()
        })
}

/// One of the wallet's accounts: from the cache at once when it can answer,
/// else read through. Each read is counted, by how it was answered.
async fn wallet_account(
    config: &Config,
    timings: &super::timing::StageTimings,
    key: &Pubkey,
    role: mtx_core::control::AccountRole,
) -> Result<Option<solana_account::Account>, mtx_kit::chain::ChainError> {
    let now = match config.hot.as_ref() {
        Some(cache) => cache.account_now(key),
        None => Err(mtx_core::control::ReadMiss::FeedBehind),
    };
    match now {
        Ok(account) => {
            timings.wallet_read(role, None);
            Ok(account)
        }
        Err(miss) => {
            timings.wallet_read(role, Some(miss));
            config.reads.get_account(key).await
        }
    }
}

async fn decide(
    config: &Config,
    watched: &super::discovery::WatchedToken,
    bridges: &[Pool],
    trigger: Pubkey,
    pendings: Pendings<'_>,
    timeline: &mut Timeline,
) -> Result<Decision, String> {
    let direct = watched.pools.len();
    let bridged = watched.bridged.len();
    // Every pool the decision may touch, in one list: the token's
    // settlement pools, its bridged pools, then the bridge pools.
    let pools: Vec<Pool> = watched
        .pools
        .iter()
        .chain(&watched.bridged)
        .chain(bridges)
        .cloned()
        .collect();
    let slot = pendings.slot;
    assert!(
        pendings.scanning || !pendings.own.is_empty(),
        "a trigger has a swap"
    );
    assert!(
        !pendings.scanning || pendings.own.is_empty() && pendings.ahead.is_empty(),
        "a scan predicts nothing"
    );
    let seen_at = timeline.woke;
    assert!(direct + bridged >= 2, "a watched token has a cycle's pools");
    let wallet = config.keypair.pubkey();
    let reads = config.reads.as_ref();
    let trigger_at = pools[..direct + bridged]
        .iter()
        .position(|p| p.address == trigger)
        .ok_or("the trigger isn't one of its token's pools")?;
    let token = pools[..direct + bridged]
        .iter()
        .find_map(|p| {
            if p.base.mint == watched.mint {
                Some(p.base.clone())
            } else if p.quote.mint == watched.mint {
                Some(p.quote.clone())
            } else {
                None
            }
        })
        .expect("a watched token's pools trade it");
    let token_account =
        mtx_kit::token::associated_token_address(&wallet, &token.mint, &token.token_program);
    // What a cycle spends: its swaps pay from the wallet's associated account
    // for the settlement token, one read the cache serves, where a scan of
    // every account the wallet holds of it would be an RPC call per trigger.
    let settlement_program = pools[..direct]
        .iter()
        .find_map(|p| {
            if p.base.mint == config.settlement {
                Some(p.base.token_program)
            } else if p.quote.mint == config.settlement {
                Some(p.quote.token_program)
            } else {
                None
            }
        })
        .ok_or("no settlement pool among the token's pools")?;
    let settlement_account =
        mtx_kit::token::associated_token_address(&wallet, &config.settlement, &settlement_program);
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    // The cache first: every pool at once, no await. What it can't answer
    // the usual reads do, which read through to the node.
    let timings = super::timing::of(&config.name);
    let hot = config
        .hot
        .as_ref()
        .map(|cache| cache.assemble_now(&pools, now_s));
    let miss = match &hot {
        Some(Ok(_)) => None,
        Some(Err(miss)) => Some((miss.reason, miss.role)),
        // No cache to answer: every read goes to the node.
        None => Some((mtx_core::control::ReadMiss::FeedBehind, None)),
    };
    timings.read(miss);
    timeline.hot = Some(miss.is_none());
    timeline.miss = miss;
    let states = async {
        match hot {
            Some(Ok((states, _))) => Ok(states),
            _ => futures_util::future::join_all(pools.iter().map(|pool| State::read(reads, pool)))
                .await
                .into_iter()
                .collect::<Result<Vec<State>, _>>(),
        }
    };
    let (states, settlement, token_account) = tokio::join!(
        states,
        wallet_account(
            config,
            &timings,
            &settlement_account,
            mtx_core::control::AccountRole::SettlementBalance
        ),
        wallet_account(
            config,
            &timings,
            &token_account,
            mtx_core::control::AccountRole::TokenAccount
        ),
    );
    timeline.read = Some(Instant::now());
    let available = match settlement.map_err(|e| e.to_string())? {
        Some(account) => {
            mtx_kit::chain::token::token_balance(&account).map_err(|e| e.to_string())?
        }
        None => 0,
    };
    let token_account_exists = token_account.map_err(|e| e.to_string())?.is_some();
    let mut states: Vec<State> = states.map_err(|e| e.to_string())?;
    {
        let mut drift = config.drift.lock().expect("drift never poisoned");
        let bank = config.fresh.floor();
        for (pool, state) in pools.iter().zip(&states) {
            drift.observe(pool.address, bank, state.mid(pool));
        }
    }
    // A bank at or past the swap's slot has run it, if it landed: applying
    // it again would price its move twice. Only an older bank needs it, and
    // it needs what ran before it in the slot too, then every leg of the
    // trigger's transaction, in order.
    let bank_slot = config.fresh.floor();
    if pendings.scanning && bank_slot < slot {
        return Err("the bank read hasn't run the scanned write's slot".into());
    }
    let applied = bank_slot < slot;
    let mut ahead_applied = 0u32;
    if applied {
        let apply = |states: &mut [State], swap: &Swap| -> Option<()> {
            let at = pools
                .iter()
                .position(|p| p.address.to_bytes() == swap.pool)?;
            super::super::pending::amm::apply(&pools[at], &mut states[at], swap).map(|_| ())
        };
        for swap in pendings.ahead {
            // A swap ahead that wouldn't execute fails on chain too.
            if apply(&mut states, swap).is_some() {
                ahead_applied += 1;
            }
        }
        // The trigger's own swaps and position changes, in its order.
        let mut liquidity = pendings.liquidity.iter().peekable();
        for (done, swap) in pendings.own.iter().enumerate() {
            while let Some((_, change)) = liquidity.next_if(|(before, _)| *before == done) {
                apply_position(config, &pools, &mut states, change).await?;
            }
            apply(&mut states, swap)
                .ok_or("the trigger's swap wouldn't execute on the pool's state")?;
        }
        for (_, change) in liquidity {
            apply_position(config, &pools, &mut states, change).await?;
        }
    }
    // A scan prices on a bank that hasn't run the slots after it: the swaps
    // the trigger loop saw there are applied, in order.
    for (_, swap) in pendings.later.iter().filter(|(seen, _)| *seen > bank_slot) {
        let Some(at) = pools.iter().position(|p| p.address.to_bytes() == swap.pool) else {
            continue;
        };
        if super::super::pending::amm::apply(&pools[at], &mut states[at], swap).is_some() {
            ahead_applied += 1;
        }
    }
    let budget = config.policy.input_atoms_max.min(available);
    // Only this search's quotes: the thread's count is read around it.
    super::cycle::quotes_taken();
    let found = search_routes(
        config.settlement,
        &watched.mint,
        &pools,
        &states,
        direct,
        bridged,
        trigger_at,
        budget,
    );
    timeline.searched = Some(Instant::now());
    timeline.quotes = Some(super::cycle::quotes_taken());
    let found = found.ok_or("no cycle makes money before fees")?;
    // A route pool an unmodelled instruction moved after the bank's slot
    // (a router's CPI) has a state the desk can't know: refused, rather
    // than sent on a price that already moved.
    let route_pools: Vec<Pubkey> = found.pools().iter().map(|&i| pools[i].address).collect();
    let tainted = config
        .writes
        .lock()
        .expect("slot writes never poisoned")
        .tainted_after(bank_slot, &route_pools);
    if let Some(pool) = tainted {
        return Err(format!(
            "an unmodelled instruction moved the route's pool {pool} after the bank's slot"
        ));
    }
    let gross = found.gross();
    let floor = BASE_FEE_LAMPORTS
        .checked_add(config.policy.profit_atoms_min)
        .expect("bounded policy amounts");
    let surplus = gross
        .checked_sub(floor)
        .filter(|s| *s > 0)
        .ok_or_else(|| format!("gross {gross} under the floor {floor}"))?;
    // Every other decision bids twice the spec's bid, within its cap and
    // the policy's cost bound: a priority-fee comparison on landing.
    let bid_arm = BidArm::of(
        config
            .bids
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let base_bid = config.spec.bid(surplus);
    let bid_lamports = bid_arm.bid(
        base_bid,
        config.spec.bid_lamports_max,
        config.policy.cost_atoms_max,
    );
    let cost = BASE_FEE_LAMPORTS + bid_lamports;
    if cost > config.policy.cost_atoms_max {
        return Err(format!(
            "cost {cost} past the policy's {}",
            config.policy.cost_atoms_max
        ));
    }
    // The edge after fees must clear the entry pool's recent drift: a send
    // lands a slot or more after its decision, and a pool that moves more
    // than the edge in that time reverts the cycle.
    let entry = pools[found.pools()[0]].address;
    let drift_bp = config
        .drift
        .lock()
        .expect("drift never poisoned")
        .bp(&entry);
    let input = found.input_atoms().max(1);
    let edge_bp = surplus.saturating_sub(bid_lamports) as f64 * 1e4 / input as f64;
    if let Some(drift_bp) = drift_bp
        && edge_bp <= drift_bp + DRIFT_MARGIN_BP
    {
        tracing::info!(strategy = %config.name, counter.mtx_reactive_drift_refusals = 1_u64,
            %entry, edge_bp, drift_bp, "a cycle refused for its entry pool's drift");
        return Err(format!(
            "the edge of {edge_bp:.1} bp doesn't clear the entry's drift of {drift_bp:.1} bp"
        ));
    }
    timeline.span(Span::Floor);
    let market = tip_market(config, &pools, &found, bank_slot);
    timeline.span(Span::TipMarket);
    let (route, inclusion) = route(
        config.bundles.as_ref(),
        config.policy.profit_atoms_min,
        gross,
        cost,
        market,
    )?;
    // A tip is paid from the cycle's return: the exit's minimum rises by it,
    // so a cycle that can't pay it reverts, and a bundle reverting pays nothing.
    let tip_units = route.tip().map_or(0, |tip| tip.settlement_units);
    let kept = cost + config.policy.profit_atoms_min + tip_units;
    timeline.span(Span::Route);
    // Shared from here: the plan keeps each swap's state, and a copy of a
    // concentrated pool's arrays would cost tens of microseconds.
    let states: Vec<Arc<State>> = states.into_iter().map(Arc::new).collect();
    let planned = plan(
        config.settlement,
        &pools,
        &states,
        found,
        (kept, drift_bp),
        budget,
    );
    timeline.span(Span::Plan);
    assert!(
        planned.input_max + kept <= planned.return_min,
        "the floor is kept above the most paid"
    );
    let mut policy = config.policy.clone();
    policy.cost_atoms_max = cost;
    let quoted_ms = super::super::roundtrip::now_ms()?
        .saturating_sub(u64::try_from(seen_at.elapsed().as_millis()).unwrap_or(u64::MAX));
    policy.check(
        Bounds {
            input_atoms_max: planned.input_max,
            intermediate_atoms: planned.intermediate_atoms,
            return_atoms_min: planned.return_min,
        },
        available,
        quoted_ms,
        super::super::roundtrip::now_ms()?,
    )?;
    timeline.span(Span::Check);
    Ok(Decision {
        swaps: planned.swaps,
        shape: planned.shape,
        input_atoms: planned.input_atoms,
        intermediate_atoms: planned.intermediate_atoms,
        return_atoms: planned.return_atoms,
        bid_lamports,
        bid_arm,
        input_max: planned.input_max,
        return_min: planned.return_min,
        available,
        token_account_exists,
        transfer_fee: watched.transfer_fee,
        token,
        bank_slot,
        applied,
        ahead_applied,
        route,
        inclusion,
    })
}

/// Lamports in a whole SOL: a WSOL settlement's units per SOL, the native
/// price a tip converts at.
const LAMPORTS_PER_SOL: u64 = 1_000_000_000;

/// How a cycle grossing `gross` at `cost` travels: plain without bundles,
/// else as the strategy's inclusion policy plans it on what the cycle keeps
/// above its floor, and its delivery admits.
fn route(
    bundles: Option<&super::super::roundtrip::Bundles>,
    profit_atoms_min: u64,
    gross: u64,
    cost: u64,
    market: mtx_core::tip::TipMarket,
) -> Result<
    (
        super::super::bundle::Decision,
        Option<mtx_core::inclusion::Sent>,
    ),
    String,
> {
    use super::super::bundle::{self, Decision};
    let Some(bundles) = bundles else {
        return Ok((Decision::Plain, None));
    };
    let surplus = gross
        .checked_sub(cost)
        .ok_or("the cycle doesn't cover its cost")?;
    let candidate = mtx_core::inclusion::Candidate {
        origin: mtx_core::inclusion::Origin::Reactive,
        surplus_units: surplus,
        profit_units_min: profit_atoms_min,
        native_price_units_max: LAMPORTS_PER_SOL,
    };
    let market = bundle::market(bundles, market);
    let (decision, sent) =
        bundle::plan(bundles, &candidate, &market, None).map_err(str::to_string)?;
    if let Some(tip) = decision.tip() {
        assert!(
            tip.settlement_units + profit_atoms_min <= surplus,
            "a tip keeps the floor"
        );
    }
    Ok((decision, Some(sent)))
}

/// How long a pool's rivals' bids are remembered for: about an hour of
/// slots, a few dozen contests on a busy pool.
const RIVAL_MEMORY_SLOTS: u64 = 9_000;

/// What `found`'s tip is sized from besides its profit: the strongest bid
/// of the rivals that took its pools' recent opportunities
/// ([`super::super::rivals::Rivals::strongest`]), and the compute it will
/// ask for, which a priority tip buys per unit of. Jito's tip floor is
/// added where the bundles are known.
fn tip_market(
    config: &Config,
    pools: &[Pool],
    found: &Found,
    bank_slot: u64,
) -> mtx_core::tip::TipMarket {
    let indexes = found.pools();
    let addresses: Vec<[u8; 32]> = indexes
        .iter()
        .map(|&i| pools[i].address.to_bytes())
        .collect();
    let rival = config
        .watch
        .rivals
        .strongest(&addresses, bank_slot.saturating_sub(RIVAL_MEMORY_SLOTS))
        .map(|bid| mtx_core::tip::RivalBid {
            paid_lamports: bid.paid_lamports,
            priority_micro_lamports_per_cu: bid.priority_micro_lamports_per_cu,
        });
    let swaps = swap_budgets(
        indexes.iter().map(|&i| pools[i].program),
        config
            .spec
            .compute_budget_bps
            .unwrap_or(mtx_core::reactive::BPS),
    );
    let compute_unit_limit =
        config
            .compute
            .limit(&swaps, OVERHEAD_COMPUTE_UNITS, compute_budget(&swaps));
    mtx_core::tip::TipMarket {
        floor: None,
        rival,
        compute_unit_limit,
    }
}

/// The direction that pays `mint` into `pool`.
fn paying(pool: &Pool, mint: &Pubkey) -> Direction {
    if pool.base.mint == *mint {
        Direction::BaseIn
    } else {
        Direction::QuoteIn
    }
}

/// The most profitable route through the trigger's pool, before fees: an
/// ordered pair of the token's settlement pools, one of them the trigger's (`pools[..direct]`), or a
/// chain of one of them, one bridged pool (`pools[direct..direct +
/// bridged]`) and the bridge pool trading that bridged pool's bridge
/// token, either way round, at most [`CHAINS_PER_TRIGGER_MAX`] chains.
#[allow(clippy::too_many_arguments)]
fn search_routes(
    settlement: Pubkey,
    token: &Pubkey,
    pools: &[Pool],
    states: &[State],
    direct: usize,
    bridged: usize,
    trigger_at: usize,
    budget: u64,
) -> Option<Found> {
    assert_eq!(pools.len(), states.len(), "a state per pool");
    let mut best: Option<Found> = None;
    let mut keep = |found: Found| {
        if best.as_ref().is_none_or(|b| found.gross() > b.gross()) {
            best = Some(found);
        }
    };
    // Only a route through the trigger's pool changed: the others were
    // judged when their own pools last moved.
    for entry in 0..direct {
        for exit in 0..direct {
            if entry == exit || (entry != trigger_at && exit != trigger_at) {
                continue;
            }
            let leg = |i: usize| Leg {
                pool: &pools[i],
                state: &states[i],
                settlement_is_base: pools[i].base.mint == settlement,
            };
            if let Some(found) = cycle::best(leg(entry), leg(exit), budget) {
                keep(Found::Pair(entry, exit, Box::new(found)));
            }
        }
    }
    let mut chains = 0usize;
    'chains: for b in direct..direct + bridged {
        let bridge = if pools[b].base.mint == *token {
            pools[b].quote.mint
        } else {
            pools[b].base.mint
        };
        let Some(r) = (direct + bridged..pools.len())
            .find(|&i| pools[i].base.mint == bridge || pools[i].quote.mint == bridge)
        else {
            continue;
        };
        for d in 0..direct {
            if trigger_at != d && trigger_at != b {
                continue;
            }
            for route in [[d, b, r], [r, b, d]] {
                if chains == CHAINS_PER_TRIGGER_MAX {
                    break 'chains;
                }
                chains += 1;
                // What each hop pays in: settlement, then the next hop's.
                let pays = if route[0] == d {
                    [settlement, *token, bridge]
                } else {
                    [settlement, bridge, *token]
                };
                let hops: Vec<(usize, Direction)> = route
                    .iter()
                    .zip(pays)
                    .map(|(&i, mint)| (i, paying(&pools[i], &mint)))
                    .collect();
                let quoted: Vec<Hop<'_>> = hops
                    .iter()
                    .map(|&(i, direction)| Hop {
                        pool: &pools[i],
                        state: &states[i],
                        direction,
                    })
                    .collect();
                if let Some(chain) = cycle::best_chain(&quoted, budget) {
                    keep(Found::Chain(hops, chain));
                }
            }
        }
    }
    assert!(chains <= CHAINS_PER_TRIGGER_MAX, "chains are bounded");
    best
}

/// A found route's swaps, orders and bounds.
struct Planned {
    swaps: Vec<PlannedSwap>,
    shape: Shape,
    input_atoms: u64,
    intermediate_atoms: u64,
    return_atoms: u64,
    input_max: u64,
    return_min: u64,
}

/// The swaps `found` sends and its bounds, keeping `kept` (fee, bid and
/// profit floor) above what it may pay, within `budget`.
fn plan(
    settlement: Pubkey,
    pools: &[Pool],
    states: &[Arc<State>],
    found: Found,
    (kept, drift_bp): (u64, Option<f64>),
    budget: u64,
) -> Planned {
    let swap = |i: usize, order: SwapOrder, quoted: Quoted| PlannedSwap {
        pool: pools[i].clone(),
        state: states[i].clone(),
        order,
        quoted,
    };
    match found {
        Found::Pair(entry, exit, cycle) if cycle.entry_mode == Entry::ExactOut => {
            let (input_max, return_min) = slippage_bounds(
                cycle.input_atoms,
                cycle.return_atoms,
                (kept, drift_bp),
                budget,
            );
            let entry_order = SwapOrder {
                direction: paying(&pools[entry], &settlement),
                mode: Mode::ExactOut,
                amount: cycle.intermediate_atoms,
                other_amount_threshold: input_max,
            };
            let exit_order = SwapOrder {
                direction: selling(&pools[exit], &settlement),
                mode: Mode::ExactIn,
                amount: cycle.intermediate_atoms,
                other_amount_threshold: return_min,
            };
            Planned {
                shape: Shape::PairExactOut,
                input_atoms: cycle.input_atoms,
                intermediate_atoms: cycle.intermediate_atoms,
                return_atoms: cycle.return_atoms,
                input_max,
                return_min,
                swaps: vec![
                    swap(entry, entry_order, cycle.entry.clone()),
                    swap(exit, exit_order, cycle.exit.clone()),
                ],
            }
        }
        // An exact input pays exactly its amount: no slack to give on the
        // entry, whose minimum output takes a share of the margin instead.
        Found::Pair(entry, exit, cycle) => {
            let hops = [
                (entry, paying(&pools[entry], &settlement)),
                (exit, selling(&pools[exit], &settlement)),
            ];
            let (orders, return_atoms) = exact_in_orders(
                pools,
                states,
                &hops,
                cycle.input_atoms,
                cycle.return_atoms,
                (cycle.input_atoms + kept, drift_bp),
            );
            Planned {
                shape: Shape::PairExactIn,
                input_atoms: cycle.input_atoms,
                intermediate_atoms: cycle.intermediate_atoms,
                return_atoms,
                input_max: cycle.input_atoms,
                return_min: cycle.input_atoms + kept,
                swaps: hops
                    .iter()
                    .zip(orders)
                    .map(|(&(i, _), (order, quoted))| swap(i, order, quoted))
                    .collect(),
            }
        }
        Found::Chain(hops, chain) => {
            let input = chain.input_atoms();
            let return_min = input + kept;
            let (orders, return_atoms) = exact_in_orders(
                pools,
                states,
                &hops,
                input,
                chain.return_atoms(),
                (return_min, drift_bp),
            );
            Planned {
                shape: Shape::Chain,
                input_atoms: input,
                intermediate_atoms: chain.amounts[1],
                return_atoms,
                input_max: input,
                return_min,
                swaps: hops
                    .iter()
                    .zip(orders)
                    .map(|(&(i, _), (order, quoted))| swap(i, order, quoted))
                    .collect(),
            }
        }
    }
}

/// The direction that sells the cycle's token into `pool` for `settlement`.
fn selling(pool: &Pool, settlement: &Pubkey) -> Direction {
    if pool.base.mint == *settlement {
        Direction::QuoteIn
    } else {
        Direction::BaseIn
    }
}

/// The orders of exact-input `hops` (pool index, direction) paying `input`
/// and quoted to return `quoted_return`, and what the last returns at
/// quoted prices. Every hop sells exactly what the one before must deliver
/// at least: an intermediate hop's minimum gives up as much of the margin
/// over `return_min` as leaves half of it to the last hop's slippage
/// ([`SLACK_DIVISOR`]), so a small trade ahead of any hop still lets the
/// cycle land, and the last hop's minimum keeps the floor.
fn exact_in_orders(
    pools: &[Pool],
    states: &[Arc<State>],
    hops: &[(usize, Direction)],
    input: u64,
    quoted_return: u64,
    (return_min, drift_bp): (u64, Option<f64>),
) -> (Vec<(SwapOrder, Quoted)>, u64) {
    assert!(return_min <= quoted_return, "the quote clears the floor");
    let quoted: Vec<Hop<'_>> = hops
        .iter()
        .map(|&(i, direction)| Hop {
            pool: &pools[i],
            state: &states[i],
            direction,
        })
        .collect();
    let slack = slack(quoted_return - return_min, quoted_return, drift_bp);
    let target = quoted_return - slack;
    let tolerant = cycle::tolerant(&quoted, input, target)
        .expect("a found route quotes again on the states it was found on");
    assert!(tolerant.return_atoms >= return_min, "the floor is kept");
    assert_eq!(tolerant.sells[0], input, "the entry pays the input");
    let last = hops.len() - 1;
    let orders = (0..hops.len())
        .map(|at| {
            let order = SwapOrder {
                direction: hops[at].1,
                mode: Mode::ExactIn,
                amount: tolerant.sells[at],
                other_amount_threshold: if at == last {
                    return_min
                } else {
                    tolerant.minimums[at]
                },
            };
            (order, tolerant.quotes[at].clone())
        })
        .collect();
    (orders, tolerant.return_atoms)
}

/// The entry's maximum input and the exit's minimum return for a cycle
/// quoted to pay `input` and return `quoted_return`, keeping `kept` (fee,
/// bid and profit floor) and never paying past `budget`. Half the margin
/// over the floor goes to the entry's maximum input, so a pool moved a
/// little since the quote still lands at the floor; the exit's minimum
/// rises by the same amount, so the cycle never lands a loss.
fn slippage_bounds(
    input: u64,
    quoted_return: u64,
    (kept, drift_bp): (u64, Option<f64>),
    budget: u64,
) -> (u64, u64) {
    let floor_return = input + kept;
    assert!(floor_return <= quoted_return, "the quote clears the floor");
    assert!(input <= budget, "the quote is within the budget");
    let slack = slack(quoted_return - floor_return, input, drift_bp).min(budget - input);
    let input_max = input + slack;
    let return_min = input_max + kept;
    assert!(
        return_min <= quoted_return,
        "the slack comes out of the margin"
    );
    assert!(input_max <= budget, "never past the budget");
    (input_max, return_min)
}

/// The entry leg's room, out of `margin` (what the quote clears the floor
/// by): half of it, or the entry pool's drift on `amount` if more, never
/// past the margin itself, so the exit's minimum keeps the floor.
fn slack(margin: u64, amount: u64, drift_bp: Option<f64>) -> u64 {
    let half = margin / SLACK_DIVISOR;
    let drifted = drift_bp.map_or(0, |bp| (amount as f64 * bp / 1e4).ceil() as u64);
    let slack = half.max(drifted).min(margin);
    assert!(slack <= margin, "the slack comes out of the margin");
    slack
}

/// What a decision was made on, for its evidence.
struct Evidence {
    /// The trigger's kind's landing rate, in bps.
    landing_bps: u32,
    /// The trigger's legs on the token's pools that were applied.
    legs_applied: usize,
    /// Unmodelled programs its transaction calls, ignored as disjoint.
    ignored: Vec<Pubkey>,
}

/// What became of a decision.
enum Acted {
    Refused,
    Sent,
    NotSent,
}

/// Send `decision` if the bounds allow, and log what happened as evidence.
async fn act(
    config: &Config,
    budget: &mut Budget,
    pending: &Pending,
    token: Pubkey,
    decision: Result<Decision, String>,
    mut timeline: Timeline,
    evidence: Evidence,
) -> Acted {
    let seen_at = timeline.woke;
    let trigger = solana_transaction::Signature::from(pending.signature).to_string();
    let decision = match decision {
        Ok(decision) => decision,
        Err(reason) => {
            // Timed too: most triggers end here, and their read and search
            // are the desk's work as much as a sent one's.
            super::timing::of(&config.name).record(timeline.source.timing(), &timeline.points());
            tracing::debug!(strategy = %config.name, trigger, trigger_slot = pending.slot,
                %token, %reason, "reactive candidate refused");
            return Acted::Refused;
        }
    };
    let decided_us = u64::try_from(seen_at.elapsed().as_micros()).unwrap_or(u64::MAX);
    let sendable = !config.spec.evidence_only && budget.send(Instant::now(), &config.spec);
    let (acted, outcome) = if config.spec.evidence_only {
        (Acted::NotSent, "not sent: evidence only".to_string())
    } else if sendable {
        // A shred reader's candidate was decided on while the reader checked
        // its signature: the send waits for the verdict.
        let is_verified = timeline.stamps.is_none_or(|stamps| stamps.verified_ns > 0);
        let awaiting = (!is_verified).then_some(&pending.signature);
        let sent = send(config, awaiting, &decision, &mut timeline).await;
        timeline.sent = Some(Instant::now());
        match sent {
            Ok(signature) => (Acted::Sent, format!("sent {signature}")),
            Err(reason) => (Acted::NotSent, format!("not sent: {reason}")),
        }
    } else {
        (
            Acted::NotSent,
            "not sent: the per-minute send bound".to_string(),
        )
    };
    let send_us = u64::try_from(seen_at.elapsed().as_micros()).unwrap_or(u64::MAX);
    // Read after the send: the leader context is evidence, and building it
    // takes milliseconds the send can't spare.
    let leaders = config.leaders.as_ref().and_then(|leaders| leaders());
    let (current, next) = leaders
        .as_ref()
        .map(|context| {
            let ingress = |slot| context.ingress_at(slot).map(|i| format!("{i:?}"));
            (ingress(context.feed_slot), ingress(context.feed_slot + 1))
        })
        .unwrap_or((None, None));
    // The timeline from the trigger slot's first shred: its leader's window
    // closes with the slot's last shred, or a slot after its first.
    let clocks = config.progress.clocks();
    let clock = clocks.get(pending.slot);
    let origin = clock
        .and_then(|c| c.first_shred)
        .unwrap_or(timeline.received);
    let window_end = clock.and_then(|c| c.completed).unwrap_or(origin + SLOT);
    let after = |at: Option<Instant>| micros_after(origin, at);
    let tip_slot = clocks.tip().map(|tip| tip.slot);
    super::timing::of(&config.name).record(timeline.source.timing(), &timeline.points());
    tracing::info!(strategy = %config.name, trigger_slot = pending.slot,
        has_first_shred = clock.and_then(|c| c.first_shred).is_some(),
        source = timeline.source.as_str(),
        first_deshred_us = after(clock.and_then(|c| c.first_deshred)),
        received_us = after(Some(timeline.received)), woke_us = after(Some(timeline.woke)),
        read_us = after(timeline.read), searched_us = after(timeline.searched),
        built_us = after(timeline.built), verdict_us = after(timeline.verdict), sent_us = after(timeline.sent),
        hot_read = timeline.hot, read_miss = ?timeline.miss, spans_us = %timeline.spans_us(), search_quotes = timeline.quotes,
        window_end_us = after(Some(window_end)), slot_completed = clock.and_then(|c| c.completed).is_some(),
        tip_slot, outcome = %if matches!(acted, Acted::Sent) { "sent" } else { "not sent" },
        "reactive timeline");
    tracing::info!(strategy = %config.name, counter.mtx_reactive_decisions = 1_u64,
        trigger, trigger_slot = pending.slot, %token,
        entry = %decision.swaps[0].pool.instrument,
        exit = %decision.swaps[decision.swaps.len() - 1].pool.instrument,
        route = %route_label(&decision), shape = ?decision.shape,
        transfer_fee = decision.transfer_fee,
        intermediate_atoms = decision.intermediate_atoms,
        input_atoms = decision.input_atoms, input_max = decision.input_max,
        return_atoms = decision.return_atoms, ahead_applied = decision.ahead_applied,
        return_min = decision.return_min, gross = decision.gross(),
        bid_lamports = decision.bid_lamports, bid_arm = decision.bid_arm.as_str(), available = decision.available,
        delivery = decision.route.label(),
        tip_lamports = decision.route.tip().map(|tip| tip.lamports),
        bank_slot = decision.bank_slot, applied = decision.applied,
        feed_slot = leaders.as_ref().map(|l| l.feed_slot), current_ingress = current,
        next_ingress = next, decided_us, send_us, outcome,
        landing_bps = evidence.landing_bps, legs_applied = evidence.legs_applied,
        ignored_programs = ?evidence.ignored.iter().map(Pubkey::to_string).collect::<Vec<_>>(),
        "reactive cycle");
    acted
}

/// Each leg's pool price as the decision read it, quote per base, in
/// order: what an operator compares with the chain when a cycle looks too
/// good to be true.
fn leg_mids(decision: &Decision) -> String {
    decision
        .swaps
        .iter()
        .map(|swap| format!("{:.6e}", swap.state.mid(&swap.pool)))
        .collect::<Vec<_>>()
        .join(" -> ")
}

/// A decision's pools in order, for its labels and evidence.
fn route_label(decision: &Decision) -> String {
    decision
        .swaps
        .iter()
        .map(|swap| swap.pool.instrument.to_string())
        .collect::<Vec<_>>()
        .join(" -> ")
}

/// Each pool's recent price drift per slot, in bp, from the mids the desk
/// read it at: how far its price may move between a decision and the slot
/// its send lands in.
#[derive(Debug, Default)]
pub struct Drift {
    pools: std::collections::HashMap<Pubkey, PoolDrift>,
    order: VecDeque<Pubkey>,
}

#[derive(Debug)]
struct PoolDrift {
    slot: u64,
    mid: f64,
    /// The latest per-slot moves, in bp, at most [`DRIFT_SAMPLES`].
    samples: VecDeque<f64>,
}

/// Pools whose drift is kept: the watch list's, with room.
const DRIFT_POOLS_MAX: usize = 2_048;
/// Moves a pool's drift is taken over: a few minutes of a busy pool's.
const DRIFT_SAMPLES: usize = 64;
/// Moves a drift needs before it guards anything.
const DRIFT_SAMPLES_MIN: usize = 8;
/// Reads further apart than this aren't a per-slot move.
const DRIFT_SLOTS_MAX: u64 = 8;
/// How much the edge after fees must clear the entry pool's drift by.
const DRIFT_MARGIN_BP: f64 = 1.0;

impl Drift {
    /// `pool` read at `mid` on a bank of `slot`.
    fn observe(&mut self, pool: Pubkey, slot: u64, mid: f64) {
        if !mid.is_finite() || mid <= 0.0 {
            return;
        }
        if let Some(seen) = self.pools.get_mut(&pool) {
            let slots = slot.saturating_sub(seen.slot);
            if slots == 0 {
                return;
            }
            if slots <= DRIFT_SLOTS_MAX {
                let moved_bp = ((mid / seen.mid) - 1.0).abs() * 1e4 / slots as f64;
                if seen.samples.len() == DRIFT_SAMPLES {
                    seen.samples.pop_front();
                }
                seen.samples.push_back(moved_bp);
            }
            seen.slot = slot;
            seen.mid = mid;
            return;
        }
        if self.order.len() == DRIFT_POOLS_MAX {
            let oldest = self.order.pop_front().expect("a full queue has an oldest");
            self.pools.remove(&oldest);
        }
        self.order.push_back(pool);
        self.pools.insert(
            pool,
            PoolDrift {
                slot,
                mid,
                samples: VecDeque::new(),
            },
        );
        assert!(self.pools.len() <= DRIFT_POOLS_MAX, "bounded pools");
    }

    /// `pool`'s per-slot drift, the 90th percentile of its recent moves in
    /// bp; `None` before it has [`DRIFT_SAMPLES_MIN`].
    fn bp(&self, pool: &Pubkey) -> Option<f64> {
        let samples = &self.pools.get(pool)?.samples;
        if samples.len() < DRIFT_SAMPLES_MIN {
            return None;
        }
        let mut sorted: Vec<f64> = samples.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        Some(sorted[(sorted.len() - 1) * 9 / 10])
    }
}

/// The priority-fee comparison's arms, alternating decision by decision:
/// the spec's bid, or twice it within the spec's cap and the policy's cost
/// bound. Each send logs its arm; landing in the trigger's slot and the
/// block position tell them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BidArm {
    Base,
    Doubled,
}

impl BidArm {
    fn of(decision: u64) -> Self {
        if decision.is_multiple_of(2) {
            Self::Base
        } else {
            Self::Doubled
        }
    }

    /// The arm's bid on a spec bid of `base`: never past the spec's cap nor
    /// what the policy's cost bound leaves after the base fee.
    fn bid(self, base: u64, cap: u64, cost_max: u64) -> u64 {
        let bid = match self {
            Self::Base => base,
            Self::Doubled => base
                .saturating_mul(2)
                .min(cap)
                .min(cost_max.saturating_sub(BASE_FEE_LAMPORTS)),
        };
        assert!(self == Self::Base || bid <= cap, "within the spec's cap");
        bid
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Doubled => "doubled",
        }
    }
}

/// Routes a desk sent, with when: a second send of the same route within
/// [`ROUTE_REPEAT_WINDOW`] is the same opportunity found twice (the scan
/// and a trigger, or two triggers), and only the first goes.
#[derive(Debug, Default)]
pub struct RecentRoutes {
    sent: VecDeque<(Vec<[u8; 32]>, Instant)>,
    /// Sends suppressed as a route's repeat, since the desk started.
    pub suppressed: u64,
}

/// How long a route's send stands for its opportunity: two slots, past
/// which a send on it is a new state's.
const ROUTE_REPEAT_WINDOW: Duration = Duration::from_millis(800);
/// Routes remembered: far more than a desk sends in a window.
const ROUTES_REMEMBERED_MAX: usize = 256;

impl RecentRoutes {
    /// Whether `route` (its pools in order) may be sent now; remembers it
    /// if so, counts it suppressed if not.
    fn claim(&mut self, route: Vec<[u8; 32]>, now: Instant) -> bool {
        while self
            .sent
            .front()
            .is_some_and(|(_, at)| now.duration_since(*at) >= ROUTE_REPEAT_WINDOW)
        {
            self.sent.pop_front();
        }
        if self.sent.iter().any(|(sent, _)| *sent == route) {
            self.suppressed += 1;
            return false;
        }
        if self.sent.len() == ROUTES_REMEMBERED_MAX {
            self.sent.pop_front();
        }
        self.sent.push_back((route, now));
        assert!(self.sent.len() <= ROUTES_REMEMBERED_MAX, "bounded routes");
        true
    }
}

/// Build, sign and send `decision`'s transaction through the strategy's
/// chain, once the trigger `awaiting`'s signature checks, if its verdict
/// is out. Returns its signature.
async fn send(
    config: &Config,
    awaiting: Option<&[u8; 64]>,
    decision: &Decision,
    timeline: &mut Timeline,
) -> Result<String, String> {
    let route: Vec<[u8; 32]> = decision
        .swaps
        .iter()
        .map(|swap| swap.pool.address.to_bytes())
        .collect();
    let is_first = config
        .routes
        .lock()
        .expect("recent routes never poisoned")
        .claim(route, Instant::now());
    if !is_first {
        tracing::info!(strategy = %config.name, counter.mtx_reactive_route_repeats = 1_u64,
            route = %route_label(decision), "a route's repeat suppressed");
        return Err("the route was sent within the repeat window".to_string());
    }
    timeline.span(Span::Act);
    let blockhash = config
        .bundles
        .as_ref()
        .map_or(config.spec.blockhash, |bundles| {
            super::super::bundle::blockhash(
                &decision.route,
                &bundles.delivery,
                config.spec.blockhash,
            )
        });
    let (plan, compiled) = transaction(
        decision,
        &config.keypair,
        config.sends.clone(),
        blockhash,
        config.lookup_tables.clone(),
        Duration::from_millis(config.policy.quote_age_ms_max),
        (
            config
                .spec
                .compute_budget_bps
                .unwrap_or(mtx_core::reactive::BPS),
            config.compute.as_ref(),
        ),
    )?;
    timeline.span(Span::Transaction);
    timeline.built = Some(Instant::now());
    if let Some(trigger) = awaiting {
        verdict(&config.watch.deshreds, trigger, config.core.is_some()).await?;
    }
    timeline.verdict = Some(Instant::now());
    stage_legs(config, decision, &plan)?;
    timeline.span(Span::Legs);
    let signature = crate::venue::send_plan_compiled(
        config.sends.as_ref(),
        &config.keypair,
        &plan,
        Some(compiled),
        &mut timeline.signed,
    )
    .await?;
    learn_from(config, *signature.as_array());
    estimate_later(config, decision);
    Ok(signature.to_string())
}

/// Simulate `decision` again as a probe, on a task of its own, so its
/// swaps teach their venues' compute even if it loses on chain
/// ([`super::estimate`]). Nothing when the desk has no estimator.
fn estimate_later(config: &Config, decision: &Decision) {
    let Some(estimator) = config.estimator.clone() else {
        return;
    };
    let probe = probe(decision);
    let name = config.name.clone();
    let keypair = config.keypair.clone();
    let sends = config.sends.clone();
    let reads = config.reads.clone();
    let lookup_tables = config.lookup_tables.clone();
    let compute = config.compute.clone();
    tokio::spawn(async move {
        let route = route_label(&probe);
        match estimate(
            &estimator,
            &probe,
            &keypair,
            sends,
            reads.as_ref(),
            lookup_tables,
        )
        .await
        {
            Ok(Some(estimate)) => {
                compute.learn(&estimate.instructions);
                tracing::info!(strategy = %name, %route,
                    compute_units = estimate.compute_units, error = ?estimate.error,
                    swaps_learned = estimate.instructions.iter()
                        .filter(|(id, _)| Program::of_id(&Pubkey::new_from_array(*id)).is_some())
                        .count(),
                    accounts = estimate.accounts, fetch_us = estimate.fetch_us,
                    refresh_us = estimate.refresh_us, simulate_us = estimate.simulate_us,
                    "reactive estimate");
            }
            Ok(None) => {
                tracing::debug!(strategy = %name, %route, "reactive estimate skipped");
            }
            Err(error) => {
                tracing::warn!(strategy = %name, %route, %error, "reactive estimate failed");
            }
        }
    });
}

/// `decision` as a probe: every minimum relaxed, so each swap runs its
/// whole path on a pool its trigger hasn't moved yet; no tip and no close,
/// whose outcome says nothing about the swaps.
fn probe(decision: &Decision) -> Decision {
    let mut probe = decision.clone();
    for planned in &mut probe.swaps {
        // One atom, not zero: PumpSwap refuses a zero minimum output.
        planned.order.other_amount_threshold = match planned.order.mode {
            Mode::ExactIn => 1,
            Mode::ExactOut => u64::MAX,
        };
    }
    probe.route = super::super::bundle::Decision::Plain;
    // A topped-up token account can't be closed.
    probe.token_account_exists = true;
    assert_eq!(probe.swaps.len(), decision.swaps.len());
    probe
}

/// Build `probe`'s transaction, at the most compute a transaction holds,
/// and simulate it with the accounts it writes read now. `None` when the
/// estimator is busy or the probe's token accounts can't be made.
async fn estimate(
    estimator: &super::estimate::Estimator,
    probe: &Decision,
    keypair: &Keypair,
    sends: Arc<dyn ChainClient>,
    reads: &dyn ChainClient,
    lookup_tables: Vec<mtx_kit::chain::AddressLookupTableAccount>,
) -> Result<Option<super::estimate::Estimate>, String> {
    // A token charging a transfer fee needs accounts with the extension
    // that withholds it, which a probe can't make up.
    if probe.transfer_fee {
        return Ok(None);
    }
    let wallet = keypair.pubkey();
    let (mut plan, _) = transaction(
        probe,
        keypair,
        sends,
        Default::default(),
        lookup_tables.clone(),
        Duration::from_secs(1),
        (
            mtx_core::reactive::BPS,
            &super::compute::CycleCompute::new(0),
        ),
    )?;
    plan.compute_unit_limit = COMPUTE_UNITS_MAX;
    plan.compute_unit_price = None;
    let transaction = plan
        .versioned(&wallet, Default::default())
        .map_err(|e| e.to_string())?;
    let writable = writable_accounts(&transaction.message, &lookup_tables);
    if writable.len() > super::estimate::MOVING_MAX {
        return Err(format!("{} writable accounts", writable.len()));
    }
    // Every token a hop sells, the settlement input first: the probe runs
    // on the bank before its trigger, where a hop may deliver less than
    // the next one sells.
    let mut topped_up: Vec<(Pubkey, Pubkey, Pubkey)> = Vec::with_capacity(probe.swaps.len());
    for planned in &probe.swaps {
        let sold = match planned.order.direction {
            Direction::BaseIn => &planned.pool.base,
            Direction::QuoteIn => &planned.pool.quote,
        };
        let account =
            mtx_kit::token::associated_token_address(&wallet, &sold.mint, &sold.token_program);
        if !topped_up.iter().any(|(known, _, _)| *known == account) {
            topped_up.push((account, sold.mint, sold.token_program));
        }
    }
    let Some(moving) =
        super::estimate::moving_accounts(reads, &writable, &topped_up, &wallet).await?
    else {
        return Ok(None);
    };
    let mut read = writable;
    read.extend(topped_up.iter().map(|(account, _, _)| *account));
    read.push(wallet);
    estimator
        .estimate(transaction, moving, &read)
        .await
        .transpose()
}

/// The accounts `message` may write: its writable static keys, and those
/// its lookups load writable from `tables`.
fn writable_accounts(
    message: &solana_message::VersionedMessage,
    tables: &[mtx_kit::chain::AddressLookupTableAccount],
) -> Vec<Pubkey> {
    let keys = message.static_account_keys();
    let mut writable: Vec<Pubkey> = keys
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            message.is_maybe_writable_with_reserved_addresses(
                *index,
                None::<&std::collections::HashSet<Pubkey>>,
            )
        })
        .map(|(_, key)| *key)
        .collect();
    for lookup in message.address_table_lookups().unwrap_or_default() {
        let Some(table) = tables.iter().find(|table| table.key == lookup.account_key) else {
            continue;
        };
        for &index in &lookup.writable_indexes {
            if let Some(address) = table.addresses.get(usize::from(index)) {
                writable.push(*address);
            }
        }
    }
    writable
}

/// Ask the host how the cycle sent as `signature` runs, so what its swaps
/// used teaches their venues' compute; and stop asking about cycles that
/// can no longer land.
fn learn_from(config: &Config, signature: super::compute::Signature) {
    if !config.watch.outcomes.ask(config.compute.asker, signature) {
        // The host's asks are full: this cycle teaches nothing.
        return;
    }
    for forgotten in config.compute.sent(signature, Instant::now()) {
        config.watch.outcomes.forget(&forgotten);
    }
}

/// Tell the risk authority what `plan`'s swaps are, as `decision` quoted
/// them: its swaps are the plan's pool-program instructions, in order.
fn stage_legs(config: &Config, decision: &Decision, plan: &TransactionPlan) -> Result<(), String> {
    let (swaps, legs) = legs_of(decision, plan)?;
    config
        .risk
        .lock()
        .expect("risk poisoned")
        .stage_legs(config.keypair.pubkey(), &swaps, legs)
}

/// `plan`'s swaps, and the leg each makes as `decision` quoted it.
fn legs_of(
    decision: &Decision,
    plan: &TransactionPlan,
) -> Result<(Vec<Instruction>, Vec<mtx_core::execution::Leg>), String> {
    let swaps: Vec<Instruction> = plan
        .instructions
        .iter()
        .filter(|instruction| crate::venue::amm::Program::of_id(&instruction.program_id).is_some())
        .cloned()
        .collect();
    if swaps.len() != decision.swaps.len() {
        return Err("a cycle's plan carries one swap per planned swap".into());
    }
    let legs = decision
        .swaps
        .iter()
        .zip(&swaps)
        .map(|(planned, swap)| {
            assert_eq!(
                swap.program_id,
                planned.pool.program.id(),
                "swaps in planned order"
            );
            let quoted_atoms = match planned.order.mode {
                Mode::ExactIn => planned.quoted.amount_out,
                Mode::ExactOut => planned.quoted.amount_in,
            };
            super::super::roundtrip::leg_of(&planned.pool, planned.order, quoted_atoms)
        })
        .collect();
    Ok((swaps, legs))
}

/// Each swap on `programs` with the compute it is budgeted before its
/// venue is learned: `compute_budget_bps` of the venue's round-trip budget.
fn swap_budgets(
    programs: impl Iterator<Item = Program>,
    compute_budget_bps: u32,
) -> Vec<(Program, u32)> {
    assert!(
        compute_budget_bps <= mtx_core::reactive::BPS,
        "a validated share"
    );
    programs
        .map(|program| {
            let share = u64::from(program.round_trip_compute_unit_limit())
                * u64::from(compute_budget_bps)
                / u64::from(mtx_core::reactive::BPS);
            (
                program,
                u32::try_from(share).expect("a share of a u32 fits a u32"),
            )
        })
        .collect()
}

/// The compute a cycle is budgeted before anything is learned: its swaps'
/// budgets and the overhead around them, at most the transaction ceiling.
fn compute_budget(swaps: &[(Program, u32)]) -> u32 {
    let legs: u32 = swaps.iter().map(|&(_, units)| units).sum();
    (legs + OVERHEAD_COMPUTE_UNITS).min(COMPUTE_UNITS_MAX)
}

/// `decision`'s transaction, refused if it doesn't fit one.
fn transaction(
    decision: &Decision,
    keypair: &Keypair,
    sends: Arc<dyn ChainClient>,
    blockhash: mtx_core::blockhash::BlockhashLifetime,
    lookup_tables: Vec<mtx_kit::chain::AddressLookupTableAccount>,
    quote_age: Duration,
    (compute_budget_bps, compute): (u32, &super::compute::CycleCompute),
) -> Result<(TransactionPlan, solana_transaction::VersionedMessage), String> {
    let wallet = keypair.pubkey();
    let seat = |pool: &Pool| {
        PoolSeat::new(
            pool.clone(),
            sends.clone(),
            // A copy of the key as it is: rebuilding it from its bytes derives
            // its public half again, a curve multiplication per swap.
            keypair.insecure_clone(),
        )
    };
    // Each swap builds its token accounts idempotently, then the swap:
    // the accounts first, once each, then the swaps in order.
    let mut setup: Vec<Instruction> = Vec::new();
    let mut swaps: Vec<Instruction> = Vec::with_capacity(decision.swaps.len());
    for planned in &decision.swaps {
        let built = seat(&planned.pool).swap_instructions(
            &planned.state,
            &planned.order,
            &planned.quoted,
        )?;
        let (swap, accounts) = built
            .split_last()
            .ok_or_else(|| "a swap builds its swap last".to_string())?;
        for account in accounts {
            if !setup.contains(account) {
                setup.push(account.clone());
            }
        }
        swaps.push(swap.clone());
    }
    let mut instructions = setup;
    instructions.extend(swaps);
    if closes_token_account(decision) {
        let token = &decision.token;
        let account =
            mtx_kit::token::associated_token_address(&wallet, &token.mint, &token.token_program);
        instructions.push(close_account(token.token_program, account, wallet));
    }
    // A Jito tip is a transfer, last: it runs only once the swaps have.
    if let super::super::bundle::Decision::Bundle { tip, account } = decision.route {
        instructions.push(super::super::bundle::tip_instruction(
            wallet,
            account,
            tip.lamports,
        ));
    }
    // Harmonic's, and a priority tip, is the priority fee: bounded with it.
    let priority_tip = match decision.route {
        super::super::bundle::Decision::HarmonicBundle { tip }
        | super::super::bundle::Decision::Priority { tip } => Some(tip.lamports),
        _ => None,
    };
    let swaps = swap_budgets(
        decision.swaps.iter().map(|planned| planned.pool.program),
        compute_budget_bps,
    );
    let budget = compute_budget(&swaps);
    // What the venues' recent swaps used, once known: never more than the
    // budget, so learning only ever tightens the request.
    let compute_unit_limit = compute.limit(&swaps, OVERHEAD_COMPUTE_UNITS, budget);
    assert!(compute_unit_limit <= budget && compute_unit_limit <= COMPUTE_UNITS_MAX);
    let price =
        mtx_kit::chain::tx::price_for_priority_fee(0, compute_unit_limit, decision.bid_lamports)
            .map_err(str::to_string)?;
    let now = Instant::now();
    let plan = TransactionPlan {
        inclusion: None,
        labels: vec![format!("reactive cycle {}", route_label(decision))],
        submission_context: Some(SubmissionContext {
            fee_lamports_max: Some(
                BASE_FEE_LAMPORTS + decision.bid_lamports + priority_tip.unwrap_or(0),
            ),
            priority_fee_lamports_max: Some(decision.bid_lamports + priority_tip.unwrap_or(0)),
            quote_started: now,
            timing: Default::default(),
            broadcast_until: now + quote_age,
            only_route: decision.route.only_route(),
            priority_tip_lamports: priority_tip,
            bundle_tip_lamports: decision.route.tip().map(|tip| tip.lamports),
            simulation: Simulation::SkippedForPredictedState,
            blockhash,
            last_valid_block_height: None,
            inclusion: decision.inclusion,
            // The desk takes its next trigger at once: the transport's
            // answers reach the risk book without it.
            returns_at_dispatch: true,
        }),
        instructions,
        compute_unit_limit,
        compute_unit_price: (price > 0).then_some(price),
        lookup_tables,
    };
    // Compiled once: its size checked here, and signed at its blockhash.
    let compiled = plan
        .compiled(&wallet)
        .filter(|compiled| compiled.fits())
        .ok_or_else(|| {
            format!(
                "the transaction is {} bytes or past 64 accounts, more than v1 holds: the route needs an address lookup table",
                plan.serialized_size(&wallet)
            )
        })?;
    Ok((plan, compiled.message))
}

/// Whether the cycle closes the intermediate token account it opened: only
/// when the entry bought an exact amount the exit sells whole, of a mint
/// that withholds no transfer fees in it. An exact-input entry filled
/// better than quoted leaves the difference behind, and a fee-charging
/// mint's account keeps withheld fees; closing either would revert the
/// cycle, so the account stays open.
fn closes_token_account(decision: &Decision) -> bool {
    closes(
        decision.token_account_exists,
        decision.shape,
        decision.transfer_fee,
    )
}

fn closes(token_account_exists: bool, shape: Shape, transfer_fee: bool) -> bool {
    !token_account_exists && shape == Shape::PairExactOut && !transfer_fee
}

/// `CloseAccount` of `program` (SPL Token or Token-2022, which share the
/// instruction): `account`'s rent back to `owner`, who signs.
fn close_account(program: Pubkey, account: Pubkey, owner: Pubkey) -> Instruction {
    assert!(
        mtx_kit::token::is_token_program(&program),
        "a token program closes"
    );
    Instruction {
        program_id: program,
        accounts: vec![
            AccountMeta::new(account, false),
            AccountMeta::new(owner, false),
            AccountMeta::new_readonly(owner, true),
        ],
        data: vec![CLOSE_ACCOUNT],
    }
}

#[cfg(test)]
pub(super) mod tests {
    /// `states` as a decision shares them with its plan.
    fn shared(states: &[State]) -> Vec<Arc<State>> {
        states.iter().cloned().map(Arc::new).collect()
    }

    use super::*;

    #[test]
    fn a_saved_watchlist_reads_back_and_a_bad_file_is_refused() {
        let dir = std::env::temp_dir().join(format!("mtx-watchlist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("zoom.watchlist.json");
        assert_eq!(load_watchlist(&path), Ok(None), "no file yet");
        let saved = SavedWatchlist {
            tokens: vec![super::super::discovery::SavedToken {
                mint: Pubkey::new_unique().to_string(),
                sightings: 7,
                pools: vec![format!("pump:amm:{}", Pubkey::new_unique())],
                bridged: vec![],
            }],
        };
        save_watchlist(&path, &saved).unwrap();
        assert_eq!(load_watchlist(&path), Ok(Some(saved)));
        assert!(!path.with_extension("json.partial").exists());
        std::fs::write(&path, b"{not json").unwrap();
        assert!(load_watchlist(&path).is_err());
        std::fs::write(&path, vec![b' '; WATCHLIST_BYTES_MAX as usize + 1]).unwrap();
        assert!(load_watchlist(&path).unwrap_err().contains("past"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// [`spec`], for the end-to-end test.
    pub(super) fn spec_for_tests() -> ReactiveSpec {
        spec()
    }

    fn spec() -> ReactiveSpec {
        ReactiveSpec {
            venues: vec![],
            tokens_max: 8,
            pools_per_token_max: 4,
            depth_probe_lamports: 100_000_000,
            round_trip_loss_bps_max: 300,
            idle_seconds_max: 3_600,
            bid_bps_of_surplus: 500,
            bid_lamports_max: 200_000,
            bid_curve: None,
            compute_budget_bps: None,
            estimate_compute: false,
            bundle: None,
            sends_per_minute_max: 2,
            candidates_per_slot_max: 3,
            blockhash: Default::default(),
            unmodelled_triggers: Default::default(),
            trigger_reliability: Default::default(),
            bridges: Vec::new(),
            scan: None,
            evidence_only: false,
            prop_probe: None,
        }
    }

    #[test]
    fn a_swap_on_a_bridged_pool_is_its_tokens_own_leg() {
        // Live, a trigger on a token's bridged pool (the token against a
        // bridge token) mapped to the token but kept no leg, and the empty
        // prediction tripped `decide`'s assertion, ending the desk.
        use mtx_core::mandate::{MarketKind, MarketRef};
        let wsol = Pubkey::new_unique();
        let usdc = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let side = |mint: Pubkey| crate::venue::amm::Token {
            mint,
            token_program: mtx_kit::token::TOKEN_PROGRAM_ID,
            vault: Pubkey::new_unique(),
            asset: mtx_core::Asset::new(mint.to_string(), "T".to_string(), 6).unwrap(),
        };
        let pool = |quote: Pubkey| Pool {
            instrument: MarketRef {
                venue: "pump".into(),
                kind: MarketKind::Amm,
                symbol: String::new(),
            },
            address: Pubkey::new_unique(),
            program: crate::venue::amm::Program::PumpSwap,
            base: side(mint),
            quote: side(quote),
        };
        let (direct, bridged) = (pool(wsol), pool(usdc));
        let now = Instant::now();
        let token = super::super::discovery::WatchedToken {
            mint,
            pools: vec![direct.clone()],
            last_seen: now,
            since: now,
            sightings: 1,
            transfer_fee: false,
            bridged: vec![bridged.clone()],
        };
        let swap_on = |address: Pubkey| Swap {
            venue: [0; 32],
            pool: address.to_bytes(),
            direction: mtx_core::pending::SwapDirection::BaseIn,
            amount: 1,
            limit: 0,
            exact_in: true,
            price_limit: 0,
        };
        assert!(on_token(&token, &swap_on(direct.address)));
        assert!(
            on_token(&token, &swap_on(bridged.address)),
            "a bridged pool's swap is a leg the decision applies"
        );
        assert!(!on_token(&token, &swap_on(Pubkey::new_unique())));
    }

    #[test]
    fn a_reads_newest_trigger_of_each_token_is_decided_first() {
        let (a, b, c) = (
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            Pubkey::new_unique(),
        );
        let mut read = Newest::default();
        assert!(!read.push(a, "a1"));
        assert!(!read.push(b, "b1"));
        assert!(read.push(a, "a2"), "a later trigger on the same token");
        assert!(!read.push(c, "c1"));
        assert!(read.push(a, "a3"));
        assert_eq!(read.newest_first().collect::<Vec<_>>(), ["a3", "c1", "b1"]);
        assert_eq!(Newest::<u8>::default().newest_first().count(), 0);
    }

    #[test]
    #[should_panic(expected = "bounded by a read's triggers")]
    fn a_read_holds_no_more_triggers_than_it_takes() {
        let mut read = Newest::default();
        for n in 0..=PENDING_PER_READ_MAX {
            read.push(Pubkey::new_unique(), n);
        }
    }

    #[test]
    fn a_signature_is_handled_once_within_a_bound() {
        let mut handled = Handled::default();
        assert!(handled.first([1; 64]));
        assert!(!handled.first([1; 64]), "the verified copy of a candidate");
        for n in 0..HANDLED_MAX as u64 {
            let mut signature = [0u8; 64];
            signature[..8].copy_from_slice(&n.to_le_bytes());
            signature[63] = 2;
            handled.first(signature);
        }
        assert_eq!(handled.order.len(), HANDLED_MAX);
        assert!(handled.first([1; 64]), "forgotten past the bound");
    }

    #[tokio::test]
    async fn nothing_is_signed_on_a_candidate_until_it_is_verified() {
        use crate::live::deshred::Deshreds;
        let candidate = |byte: u8| mtx_core::feed::DeshredTransaction {
            slot: 1,
            signature: [byte; 64],
            account_keys: vec![[9; 32]],
            instructions: Vec::new(),
            shreds: None,
            stamps: Some(mtx_core::feed::ShredStamps::default()),
        };
        let deshreds = Arc::new(Deshreds::default());
        // Verified while it waits.
        deshreds.push(candidate(1));
        let verifier = {
            let deshreds = deshreds.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_micros(500)).await;
                let mut verified = candidate(1);
                verified.stamps.as_mut().unwrap().verified_ns = 1;
                deshreds.push(verified);
            })
        };
        assert_eq!(verdict(&deshreds, &[1; 64], false).await, Ok(()));
        verifier.await.unwrap();
        // Forged: refused at once.
        deshreds.push(candidate(2));
        deshreds.forged(&[2; 64]);
        assert!(
            verdict(&deshreds, &[2; 64], true)
                .await
                .unwrap_err()
                .contains("forged")
        );
        // No verdict: refused at the bound, not before.
        deshreds.push(candidate(3));
        let started = Instant::now();
        let late = verdict(&deshreds, &[3; 64], false).await.unwrap_err();
        assert!(late.contains("didn't come") && started.elapsed() >= VERDICT_WAIT);
        assert!(
            verdict(&deshreds, &[4; 64], false)
                .await
                .unwrap_err()
                .contains("forgotten")
        );
    }

    #[test]
    fn the_budget_bounds_candidates_per_slot_and_sends_per_minute() {
        let spec = spec();
        let mut budget = Budget {
            slot: 0,
            candidates: 0,
            sent: VecDeque::new(),
        };
        assert!((0..3).all(|_| budget.candidate(10, &spec) == Candidacy::Taken));
        assert_eq!(
            budget.candidate(10, &spec),
            Candidacy::OverCap,
            "three a slot"
        );
        // 9 and 10 are both in the window of 8 through 11; 8 isn't the one before.
        assert_eq!(
            budget.candidate(9, &spec),
            Candidacy::Passed {
                is_previous_in_window: true
            },
            "an older slot is passed, not over the cap"
        );
        assert_eq!(
            budget.candidate(8, &spec),
            Candidacy::Passed {
                is_previous_in_window: false
            }
        );
        assert_eq!(
            budget.candidate(11, &spec),
            Candidacy::Taken,
            "a new slot resets"
        );
        assert_eq!(budget.candidate(12, &spec), Candidacy::Taken);
        assert_eq!(
            budget.candidate(11, &spec),
            Candidacy::Passed {
                is_previous_in_window: false
            },
            "the slot before, but the last of another leader's window"
        );
        let now = Instant::now();
        assert!(budget.send(now, &spec) && budget.send(now, &spec));
        assert!(!budget.send(now, &spec), "two a minute");
        assert!(
            budget.send(now + Duration::from_secs(61), &spec),
            "the window slides"
        );
    }

    #[test]
    fn the_slack_splits_the_margin_and_never_lands_a_loss() {
        // 100 in, 120 back, 10 kept: a margin of 10, half of it slack.
        assert_eq!(slippage_bounds(100, 120, (10, None), 1_000), (105, 115));
        // At the floor exactly: no slack, the quote's own bounds.
        assert_eq!(slippage_bounds(100, 110, (10, None), 1_000), (100, 110));
        // The budget caps the slack.
        assert_eq!(slippage_bounds(100, 140, (10, None), 102), (102, 112));
        // Whatever the entry pays up to its maximum, the exit's minimum
        // keeps the floor: return_min - input_max == kept.
        let (max_in, min_back) =
            slippage_bounds(99_999_999, 101_402_737, (55_000, None), 100_000_000);
        assert_eq!(min_back - max_in, 55_000);
    }

    #[test]
    fn only_an_exact_output_entry_of_a_fee_free_mint_closes_the_account_it_opened() {
        assert!(closes(false, Shape::PairExactOut, false));
        assert!(
            !closes(true, Shape::PairExactOut, false),
            "an account it didn't open"
        );
        assert!(
            !closes(false, Shape::PairExactIn, false),
            "an exact input may leave atoms"
        );
        assert!(
            !closes(false, Shape::Chain, false),
            "a chain may leave atoms"
        );
        assert!(
            !closes(false, Shape::PairExactOut, true),
            "withheld fees stay in it"
        );
    }

    #[test]
    fn a_slots_writes_answer_what_a_bank_hasnt_run_and_what_moved_unseen() {
        let swap = |pool: u8| Swap {
            venue: [1; 32],
            pool: [pool; 32],
            direction: mtx_core::pending::SwapDirection::BaseIn,
            amount: 1,
            limit: 0,
            exact_in: true,
            price_limit: 0,
        };
        let mut writes = SlotSwaps::default();
        writes.push(10, [swap(1)]);
        writes.push(11, [swap(2), swap(3)]);
        let after: Vec<(u64, u8)> = writes
            .after(10)
            .iter()
            .map(|(s, w)| (*s, w.pool[0]))
            .collect();
        assert_eq!(
            after,
            [(11, 2), (11, 3)],
            "only what a bank of slot 10 hasn't run"
        );
        assert!(writes.after(11).is_empty());
        let (a, b) = (Pubkey::new_unique(), Pubkey::new_unique());
        writes.taint(11, a);
        writes.taint(11, a);
        assert_eq!(writes.tainted_after(10, &[b, a]), Some(a));
        assert_eq!(
            writes.tainted_after(11, &[a]),
            None,
            "a bank of slot 11 ran it"
        );
        assert_eq!(writes.tainted_after(10, &[b]), None, "another pool");
        for n in 0..TAINTED_MAX + 5 {
            writes.taint(20 + n as u64, b);
        }
        assert_eq!(writes.tainted.len(), TAINTED_MAX, "bounded");
        assert_eq!(
            writes.tainted_after(10, &[a]),
            None,
            "the oldest went first"
        );
    }

    /// The bundle that wrote the route's entry pool at index 66 of slot
    /// 484021689, before two sends of ours landed in the next slot and
    /// missed their first leg's minimum by 5.28 bp: its CPI's balance
    /// changes on the pool's vaults (`getTransaction`, pre and post) move the
    /// pool's quote per base by exactly that, so applying the slot's writes
    /// is what the quote lacked, and a router's unseen amounts can only be
    /// refused.
    #[test]
    fn the_captured_router_write_explains_the_first_legs_shortfall() {
        let (quote_before, base_before) = (245_654_667_657_f64, 538_685_491_814_577_f64);
        let (quote_after, base_after) = (245_719_685_633_f64, 538_543_346_525_412_f64);
        let moved_bp = ((quote_after / base_after) / (quote_before / base_before) - 1.0) * 1e4;
        assert!((moved_bp - 5.28).abs() < 0.05, "{moved_bp} bp");
    }

    #[test]
    fn a_pools_drift_is_its_recent_per_slot_moves() {
        let mut drift = Drift::default();
        let pool = Pubkey::new_unique();
        drift.observe(pool, 100, 1.0);
        assert_eq!(drift.bp(&pool), None, "nothing to measure yet");
        // Moves of 1 to 10 bp a slot; a read in the same slot adds nothing,
        // one far later isn't a per-slot move.
        let mut mid = 1.0;
        for n in 1..=10_u64 {
            mid *= 1.0 + n as f64 * 1e-4;
            drift.observe(pool, 100 + n, mid);
            drift.observe(pool, 100 + n, mid * 2.0);
        }
        drift.observe(pool, 200, mid * 3.0);
        let bp = drift.bp(&pool).unwrap();
        assert!(
            (bp - 9.0).abs() < 0.01,
            "the 90th percentile of 1..=10: {bp}"
        );
        // Two slots apart, a move counts per slot.
        let other = Pubkey::new_unique();
        for n in 0..=DRIFT_SAMPLES_MIN as u64 {
            drift.observe(other, 2 * n, 1.0 + (n % 2) as f64 * 4e-4);
        }
        assert!((drift.bp(&other).unwrap() - 2.0).abs() < 0.01);
        drift.observe(Pubkey::new_unique(), 1, f64::NAN);
        for _ in 0..DRIFT_POOLS_MAX + 2 {
            drift.observe(Pubkey::new_unique(), 1, 1.0);
        }
        assert_eq!(drift.pools.len(), DRIFT_POOLS_MAX, "bounded");
    }

    #[test]
    fn the_entrys_room_follows_its_drift_and_never_takes_the_floor() {
        // Half the margin, as before, when drift is smaller or unknown.
        assert_eq!(slack(100, 1_000_000, None), 50);
        assert_eq!(slack(100, 1_000_000, Some(0.1)), 50);
        // More when the pool drifts more: 5 bp of a million is 500, the
        // whole margin at most, so the exit's minimum keeps the floor.
        assert_eq!(slack(1_000, 1_000_000, Some(5.0)), 500);
        assert_eq!(slack(100, 1_000_000, Some(5.0)), 100);
        // A margin of 600 over the floor: half is 300, the drift's 500.
        let (input_max, return_min) =
            slippage_bounds(1_000_000, 1_000_700, (100, Some(5.0)), 2_000_000);
        assert_eq!(input_max, 1_000_500, "the drift's room on the input");
        assert_eq!(return_min, input_max + 100, "the floor kept");
    }

    #[test]
    fn the_bid_arms_alternate_and_the_doubled_one_keeps_every_cap() {
        assert_eq!(
            (0..4).map(BidArm::of).collect::<Vec<_>>(),
            [BidArm::Base, BidArm::Doubled, BidArm::Base, BidArm::Doubled]
        );
        assert_eq!(BidArm::Base.bid(1_000, 1_500, 100_000), 1_000);
        assert_eq!(BidArm::Doubled.bid(1_000, 10_000, 100_000), 2_000);
        assert_eq!(
            BidArm::Doubled.bid(1_000, 1_500, 100_000),
            1_500,
            "the spec's cap"
        );
        assert_eq!(
            BidArm::Doubled.bid(1_000, 10_000, BASE_FEE_LAMPORTS + 1_200),
            1_200,
            "the policy's cost bound"
        );
    }

    #[test]
    fn a_routes_repeat_within_its_window_is_suppressed_and_counted() {
        let mut routes = RecentRoutes::default();
        let now = Instant::now();
        let (a, b) = (vec![[1; 32], [2; 32]], vec![[2; 32], [1; 32]]);
        assert!(routes.claim(a.clone(), now));
        assert!(
            !routes.claim(a.clone(), now + Duration::from_millis(59)),
            "the scan's twin"
        );
        assert!(routes.claim(b, now), "the reverse route is another");
        assert_eq!(routes.suppressed, 1);
        assert!(
            routes.claim(a, now + ROUTE_REPEAT_WINDOW),
            "a new window, a new state"
        );
        for n in 0..ROUTES_REMEMBERED_MAX + 3 {
            routes.claim(
                vec![[n as u8; 32], [(n / 256) as u8; 32]],
                now + ROUTE_REPEAT_WINDOW,
            );
        }
        assert_eq!(routes.sent.len(), ROUTES_REMEMBERED_MAX);
    }

    #[test]
    fn slot_swaps_are_kept_per_slot_in_order_and_bounded() {
        let swap = |amount| Swap {
            venue: [1; 32],
            pool: [2; 32],
            direction: mtx_core::pending::SwapDirection::BaseIn,
            amount,
            limit: 0,
            exact_in: true,
            price_limit: 0,
        };
        let mut history = SlotSwaps::default();
        history.push(10, [swap(1), swap(2)]);
        history.push(11, [swap(3)]);
        history.push(10, [swap(4)]);
        let amounts = |slot| {
            history
                .of(slot)
                .iter()
                .map(|s| s.amount)
                .collect::<Vec<_>>()
        };
        assert_eq!(amounts(10), vec![1, 2, 4], "in arrival order");
        assert_eq!(amounts(11), vec![3]);
        assert!(history.of(12).is_empty(), "an unseen slot has none");
        for slot in 12..12 + SLOTS_REMEMBERED as u64 {
            history.push(slot, [swap(0)]);
        }
        assert!(history.of(10).is_empty(), "the oldest slot is dropped");
        history.push(99, (0..SLOT_SWAPS_MAX as u64 + 5).map(swap));
        assert_eq!(
            history.of(99).len(),
            SLOT_SWAPS_MAX,
            "a slot's swaps are bounded"
        );
        assert_eq!(history.of(99)[0].amount, 5, "the oldest go first");
    }

    /// A trigger like the commonest on 2026-12 mainnet: compute budget, an
    /// Orca swap on a watched pool, and two prop-AMM instructions on their
    /// own accounts, plus a wallet-guard assertion.
    struct Trigger {
        keys: Vec<Pubkey>,
    }

    const COMPUTE: u8 = 0;
    const ORCA: u8 = 1;
    const PROP_AMM: u8 = 2;
    const GUARD: u8 = 3;
    const WATCHED_POOL: u8 = 4;
    const WATCHED_VAULT: u8 = 5;
    const PROP_POOL: u8 = 6;
    const USER: u8 = 7;

    impl Trigger {
        fn new() -> Self {
            let mut keys = vec![HARMLESS_PROGRAMS[0]];
            keys.extend((0..7).map(|_| Pubkey::new_unique()));
            Self { keys }
        }

        fn ix(program: u8, accounts: &[u8]) -> mtx_core::feed::CompiledInstruction {
            mtx_core::feed::CompiledInstruction {
                program,
                accounts: accounts.to_vec(),
                data: vec![],
            }
        }

        fn transaction(
            &self,
            instructions: Vec<mtx_core::feed::CompiledInstruction>,
        ) -> DeshredTransaction {
            DeshredTransaction {
                slot: 1,
                signature: [0; 64],
                account_keys: self.keys.iter().map(Pubkey::to_bytes).collect(),
                instructions,
                shreds: None,
                stamps: None,
            }
        }

        /// The watched pool and its vault belong to the Orca program.
        fn writer_of(&self) -> impl Fn(&Pubkey) -> Option<Pubkey> + '_ {
            |account| {
                let watched = *account == self.keys[usize::from(WATCHED_POOL)]
                    || *account == self.keys[usize::from(WATCHED_VAULT)];
                watched.then(|| self.keys[usize::from(ORCA)])
            }
        }
    }

    #[test]
    fn a_disjoint_prop_amm_leg_is_ignored_and_only_the_decoded_swap_counts() {
        let t = Trigger::new();
        let transaction = t.transaction(vec![
            Trigger::ix(COMPUTE, &[]),
            Trigger::ix(ORCA, &[WATCHED_POOL, WATCHED_VAULT, USER]),
            Trigger::ix(PROP_AMM, &[PROP_POOL, USER]),
            Trigger::ix(PROP_AMM, &[PROP_POOL, USER]),
        ]);
        // The Orca swap (instruction 1) decoded; the prop-AMM legs name only
        // their own pool and the trader.
        let legs = unmodelled_legs(&transaction, &[1], t.writer_of());
        assert_eq!(
            legs,
            Unmodelled::Disjoint(vec![t.keys[usize::from(PROP_AMM)]])
        );
        assert_eq!(refusal_for(UnmodelledTriggers::IgnoreDisjoint, &legs), None);
        assert!(refusal_for(UnmodelledTriggers::Refuse, &legs).is_some());
        // Nothing unmodelled at all, under any policy.
        let plain = t.transaction(vec![
            Trigger::ix(COMPUTE, &[]),
            Trigger::ix(ORCA, &[WATCHED_POOL, WATCHED_VAULT, USER]),
        ]);
        let legs = unmodelled_legs(&plain, &[1], t.writer_of());
        assert_eq!(legs, Unmodelled::None);
        assert_eq!(refusal_for(UnmodelledTriggers::Refuse, &legs), None);
    }

    #[test]
    fn an_unmodelled_leg_that_can_call_the_pools_program_is_refused() {
        let t = Trigger::new();
        // Naming the vault with the Orca program, it could move the pool
        // through a call the desk can't see.
        let transaction = t.transaction(vec![
            Trigger::ix(ORCA, &[WATCHED_POOL, USER]),
            Trigger::ix(PROP_AMM, &[PROP_POOL, WATCHED_VAULT, ORCA]),
        ]);
        let legs = unmodelled_legs(&transaction, &[0], t.writer_of());
        assert_eq!(
            legs,
            Unmodelled::Names {
                program: t.keys[usize::from(PROP_AMM)],
                account: t.keys[usize::from(WATCHED_VAULT)],
                discriminator: [0; 8],
            }
        );
        let reason = refusal_for(UnmodelledTriggers::IgnoreDisjoint, &legs).expect("refused");
        assert!(reason.contains("names a watched pool"), "{reason}");
        assert_eq!(
            refusal_for(UnmodelledTriggers::IgnoreAll, &legs),
            None,
            "unsafe mode"
        );
        // An undecoded instruction of a venue on its own watched pool counts
        // the same: the desk can't see what it does.
        let undecoded = t.transaction(vec![Trigger::ix(ORCA, &[WATCHED_POOL])]);
        assert!(matches!(
            unmodelled_legs(&undecoded, &[], t.writer_of()),
            Unmodelled::Names { .. }
        ));
    }

    #[test]
    fn a_fee_collection_on_a_watched_pool_is_ignored_not_refused() {
        let mut t = Trigger::new();
        // The pool's program is Orca's own: what the discriminators are of.
        t.keys[usize::from(ORCA)] = mtx_kit::protocols::orca::whirlpool::PROGRAM_ID;
        let collect_fees_v2 = [0xcf, 0x75, 0x5f, 0xbf, 0xe5, 0xb4, 0xe2, 0x0f];
        let mut collect = Trigger::ix(ORCA, &[WATCHED_POOL, USER]);
        collect.data = collect_fees_v2.to_vec();
        let transaction = t.transaction(vec![Trigger::ix(ORCA, &[WATCHED_POOL, USER]), collect]);
        assert_eq!(
            unmodelled_legs(&transaction, &[0], t.writer_of()),
            Unmodelled::None,
            "it can't move the pool's quote"
        );
        // Another instruction of the pool's program on it still is refused,
        // counted by its discriminator.
        let reposition = [0xbf, 0xa9, 0xe0, 0x0b, 0x83, 0x13, 0x9e, 0xfd];
        let mut other = Trigger::ix(ORCA, &[WATCHED_POOL, USER]);
        other.data = reposition.to_vec();
        let transaction = t.transaction(vec![Trigger::ix(ORCA, &[WATCHED_POOL, USER]), other]);
        assert!(matches!(
            unmodelled_legs(&transaction, &[0], t.writer_of()),
            Unmodelled::Names { discriminator, .. } if discriminator == reposition
        ));
    }

    #[test]
    fn unresolved_lookup_table_accounts_are_refused() {
        let t = Trigger::new();
        // Index 9 is past the 8 keys carried: a lookup table not resolved.
        let transaction = t.transaction(vec![
            Trigger::ix(ORCA, &[WATCHED_POOL]),
            Trigger::ix(PROP_AMM, &[PROP_POOL, 9]),
        ]);
        let legs = unmodelled_legs(&transaction, &[0], t.writer_of());
        assert_eq!(legs, Unmodelled::Unresolved);
        assert!(refusal_for(UnmodelledTriggers::IgnoreDisjoint, &legs).is_some());
        // A decoded swap may still use lookup-table accounts: only
        // unmodelled legs are judged.
        let decoded_only = t.transaction(vec![Trigger::ix(ORCA, &[WATCHED_POOL, 12])]);
        assert_eq!(
            unmodelled_legs(&decoded_only, &[0], t.writer_of()),
            Unmodelled::None
        );
    }

    /// The commonest refused trigger on 2026-12 mainnet: a guard program
    /// reading the clock, then reading the Orca pool it is about to swap
    /// through, before the swap. It names the pool but not the Orca
    /// program, so it can only make the transaction revert.
    #[test]
    fn a_guard_reading_a_watched_pool_without_its_program_is_ignored() {
        let t = Trigger::new();
        let clock = PROP_POOL; // any account but a watched one
        let transaction = t.transaction(vec![
            Trigger::ix(GUARD, &[clock]),
            Trigger::ix(GUARD, &[WATCHED_POOL]),
            Trigger::ix(ORCA, &[WATCHED_POOL, WATCHED_VAULT, USER]),
        ]);
        let legs = unmodelled_legs(&transaction, &[2], t.writer_of());
        assert_eq!(legs, Unmodelled::Disjoint(vec![t.keys[usize::from(GUARD)]]));
        assert_eq!(refusal_for(UnmodelledTriggers::IgnoreDisjoint, &legs), None);
        // Reading the vault the same way, still only a read.
        let vault = t.transaction(vec![
            Trigger::ix(PROP_AMM, &[PROP_POOL, WATCHED_VAULT]),
            Trigger::ix(ORCA, &[WATCHED_POOL, WATCHED_VAULT, USER]),
        ]);
        assert_eq!(
            unmodelled_legs(&vault, &[1], t.writer_of()),
            Unmodelled::Disjoint(vec![t.keys[usize::from(PROP_AMM)]])
        );
        // Its kind keeps the guard, so its landing rate is learnt apart
        // from unguarded swaps.
        assert_eq!(
            kind_of(&transaction),
            super::super::reliability::Kind::of([
                t.keys[usize::from(GUARD)],
                t.keys[usize::from(ORCA)]
            ])
        );
    }

    #[test]
    fn a_wallet_guard_naming_only_the_trader_is_ignored() {
        let t = Trigger::new();
        let transaction = t.transaction(vec![
            Trigger::ix(ORCA, &[WATCHED_POOL, WATCHED_VAULT, USER]),
            Trigger::ix(GUARD, &[USER]),
        ]);
        let legs = unmodelled_legs(&transaction, &[0], t.writer_of());
        assert_eq!(legs, Unmodelled::Disjoint(vec![t.keys[usize::from(GUARD)]]));
        assert_eq!(refusal_for(UnmodelledTriggers::IgnoreDisjoint, &legs), None);
        // Its kind is its programs, harmless ones aside.
        assert_eq!(
            kind_of(&transaction),
            super::super::reliability::Kind::of([
                t.keys[usize::from(ORCA)],
                t.keys[usize::from(GUARD)]
            ])
        );
    }

    #[test]
    fn a_close_returns_the_rent_to_its_signing_owner() {
        let (account, owner) = (Pubkey::new_unique(), Pubkey::new_unique());
        let close = close_account(mtx_kit::token::TOKEN_PROGRAM_ID, account, owner);
        assert_eq!(close.program_id, mtx_kit::token::TOKEN_PROGRAM_ID);
        assert_eq!(close.data, vec![CLOSE_ACCOUNT]);
        assert!(close.accounts[2].is_signer && !close.accounts[0].is_signer);
        assert_eq!(close.accounts[1].pubkey, owner);
    }

    /// A token pool `direct` (token/WSOL, the PumpSwap fixture), a bridged
    /// pool (token/bridge, a DAMM v2 fixture) and a bridge pool
    /// (bridge/WSOL, the PumpSwap fixture again), with mints relabelled:
    /// quotes don't read mints. The bridged pool's orientation is the one
    /// whose prices leave a profitable loop, as a trigger would.
    async fn triangle() -> (Vec<Pool>, Vec<State>, Pubkey, Pubkey) {
        let (chain, instrument) = crate::venue::amm::tests::pumpswap_chain();
        let pump = Pool::read(&*chain, &instrument).await.expect("pool");
        let pump_state = State::read(&*chain, &pump).await.expect("state");
        let wsol = pump.quote.mint;
        let token = pump.base.mint;
        let bridge = Pubkey::new_unique();
        let relabel = |pool: &Pool, base: Pubkey, quote: Pubkey| {
            let mut copy = pool.clone();
            copy.address = Pubkey::new_unique();
            copy.base.mint = base;
            copy.quote.mint = quote;
            copy
        };
        let direct = relabel(&pump, token, wsol);
        let bridge_pool = relabel(&pump, bridge, wsol);
        for (damm_chain, damm_instrument) in crate::venue::amm::tests::damm_chains() {
            let damm = Pool::read(&*damm_chain, &damm_instrument)
                .await
                .expect("pool");
            let damm_state = State::read(&*damm_chain, &damm).await.expect("state");
            for (base, quote) in [(token, bridge), (bridge, token)] {
                let bridged = relabel(&damm, base, quote);
                let pools = vec![direct.clone(), bridged, bridge_pool.clone()];
                let states = vec![pump_state.clone(), damm_state.clone(), pump_state.clone()];
                if search_routes(wsol, &token, &pools, &states, 1, 1, 1, 100_000_000).is_some() {
                    return (pools, states, wsol, token);
                }
            }
        }
        panic!("no fixture orientation leaves a profitable loop")
    }

    #[tokio::test]
    async fn a_bridged_move_is_cycled_through_three_pools_with_a_minimum_per_hop() {
        let (pools, states, wsol, token) = triangle().await;
        let budget = 100_000_000;
        let started = Instant::now();
        let found = search_routes(wsol, &token, &pools, &states, 1, 1, 1, budget)
            .expect("a three-pool cycle");
        let searched = started.elapsed();
        let Found::Chain(hops, chain) = &found else {
            panic!("a chain, not a pair (one settlement pool)")
        };
        let order: Vec<usize> = hops.iter().map(|(i, _)| *i).collect();
        assert!(order == [0, 1, 2] || order == [2, 1, 0], "{order:?}");
        // The first hop pays WSOL in, the last pays WSOL out: both pools
        // quote WSOL.
        assert_eq!(hops[0].1, Direction::QuoteIn, "WSOL into the first pool");
        assert_eq!(
            hops[2].1,
            Direction::BaseIn,
            "the last pool's base out to WSOL"
        );
        assert!(chain.input_atoms() <= budget);
        assert!(chain.gross() > 0);
        // Bounds: every hop sells what the one before must deliver at
        // least, a share of the margin under its quote; the last keeps the
        // floor above the input.
        let kept = 10_000;
        let planned = plan(
            wsol,
            &pools,
            &shared(&states),
            found.clone_found(),
            (kept, None),
            budget,
        );
        assert_eq!(planned.shape, Shape::Chain);
        assert_eq!(planned.swaps.len(), 3);
        assert_eq!(planned.swaps[0].order.amount, chain.input_atoms());
        for at in 0..2 {
            let minimum = planned.swaps[at].order.other_amount_threshold;
            assert!(minimum <= chain.amounts[at + 1], "at most the quote");
            assert_eq!(
                planned.swaps[at + 1].order.amount,
                minimum,
                "the next hop sells the minimum"
            );
        }
        for swap in &planned.swaps {
            assert_eq!(swap.order.mode, Mode::ExactIn);
            assert_eq!(swap.quoted.amount_in, swap.order.amount);
        }
        assert_eq!(
            planned.swaps[2].order.other_amount_threshold,
            chain.input_atoms() + kept
        );
        assert!(planned.return_atoms <= chain.return_atoms());
        assert!(
            planned.return_atoms >= planned.return_min,
            "the floor is kept"
        );
        // Unmoved, every hop clears its minimum.
        assert!(executes(&planned));
        assert_eq!(planned.input_max, chain.input_atoms(), "an exact input");
        // The search stays well inside the decision's budget.
        assert!(searched < Duration::from_millis(250), "{searched:?}");
        eprintln!("three-pool search: {searched:?}");
        // A trigger on neither the token's settlement pool nor its bridged
        // pool sizes no chain.
        assert!(search_routes(wsol, &token, &pools, &states, 1, 1, 2, budget).is_none());
    }

    /// Whether `planned`'s swaps all clear their minimums, each run on the
    /// state it carries (its own pool's), in order.
    fn executes(planned: &Planned) -> bool {
        let mut ran = planned
            .swaps
            .iter()
            .map(|swap| State::clone(&swap.state))
            .collect::<Vec<_>>();
        for (at, swap) in planned.swaps.iter().enumerate() {
            let Ok(quoted) = ran[at].quote(
                &swap.pool.address,
                swap.order.direction,
                swap.order.mode,
                swap.order.amount,
            ) else {
                return false;
            };
            if quoted.amount_out < swap.order.other_amount_threshold {
                return false;
            }
            ran[at].advance(&quoted).expect("advance");
        }
        true
    }

    #[tokio::test]
    async fn a_small_trade_ahead_of_the_entry_no_longer_fails_the_cycle() {
        let (pools, states, wsol, token) = triangle().await;
        let budget = 100_000_000;
        let found = search_routes(wsol, &token, &pools, &states, 1, 1, 1, budget)
            .expect("a three-pool cycle");
        let Found::Chain(hops, chain) = &found else {
            panic!("a chain")
        };
        let (entry, direction) = hops[0];
        let planned = plan(
            wsol,
            &pools,
            &shared(&states),
            found.clone_found(),
            (10_000, None),
            budget,
        );
        let tolerated = chain.amounts[1] - planned.swaps[0].order.other_amount_threshold;
        assert!(tolerated > 0, "the margin leaves the entry some room");
        // A buy ahead of ours on the entry pool, the smallest that costs our
        // entry some of its quote: with no room it would have failed.
        let moved = (0..40u32)
            .rev()
            .map(|shift| chain.input_atoms() >> shift)
            .filter(|&atoms| atoms > 0)
            .find_map(|atoms| {
                let mut state = states[entry].clone();
                let ahead = state
                    .quote(&pools[entry].address, direction, Mode::ExactIn, atoms)
                    .ok()?;
                state.advance(&ahead).ok()?;
                let ours = state
                    .quote(
                        &pools[entry].address,
                        direction,
                        Mode::ExactIn,
                        chain.input_atoms(),
                    )
                    .ok()?;
                (ours.amount_out < chain.amounts[1]).then_some(state)
            })
            .expect("a trade that moves the entry");
        let mut moved_plan = plan(
            wsol,
            &pools,
            &shared(&states),
            found,
            (10_000, None),
            budget,
        );
        moved_plan.swaps[0].state = Arc::new(moved);
        assert!(
            executes(&moved_plan),
            "a move within the entry's room still lands"
        );
    }

    /// A probe of a real pool's round trip, estimated against mainnet: what
    /// warming up, refreshing and simulating cost, and what the swaps use.
    /// `MTX_ESTIMATOR_RPC=<url> cargo test --release -p mtx-runtime
    /// --features estimator --lib estimates_a_round_trip -- --ignored
    /// --nocapture`.
    #[cfg(feature = "estimator")]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "reads mainnet over MTX_ESTIMATOR_RPC"]
    async fn estimates_a_round_trip_on_mainnet() {
        let url = std::env::var("MTX_ESTIMATOR_RPC").expect("MTX_ESTIMATOR_RPC");
        let (fixture, instrument) = crate::venue::amm::tests::pumpswap_chain();
        let pool = Pool::read(&*fixture, &instrument).await.expect("pool");
        // The pool as mainnet holds it now: the probe's accounts follow it.
        let reads = mtx_kit::chain::RpcChainClient::new(url.clone());
        let state = State::read(&reads, &pool).await.expect("state");
        let input = 10_000_000;
        let bought = state
            .quote(&pool.address, Direction::QuoteIn, Mode::ExactIn, input)
            .expect("buy");
        let sold = state
            .quote(
                &pool.address,
                Direction::BaseIn,
                Mode::ExactIn,
                bought.amount_out,
            )
            .expect("sell");
        let order = |direction, amount| SwapOrder {
            direction,
            mode: Mode::ExactIn,
            amount,
            other_amount_threshold: 0,
        };
        let swap = |order, quoted| PlannedSwap {
            pool: pool.clone(),
            state: state.clone(),
            order,
            quoted,
        };
        let decision = Decision {
            swaps: vec![
                swap(order(Direction::QuoteIn, input), bought.clone()),
                swap(order(Direction::BaseIn, bought.amount_out), sold.clone()),
            ],
            shape: Shape::PairExactIn,
            input_atoms: input,
            intermediate_atoms: bought.amount_out,
            return_atoms: sold.amount_out,
            bid_lamports: 1_000,
            bid_arm: BidArm::Base,
            input_max: input,
            return_min: 0,
            available: input,
            token_account_exists: false,
            transfer_fee: false,
            token: pool.base.clone(),
            bank_slot: 0,
            applied: false,
            ahead_applied: 0,
            route: crate::live::bundle::Decision::Plain,
            inclusion: None,
        };
        let estimator = super::super::estimate::Estimator::new(url, None).expect("feature on");
        let keypair = Keypair::new();
        for round in 0..4 {
            let estimate = estimate(
                &estimator,
                &probe(&decision),
                &keypair,
                fixture.clone(),
                &reads,
                Vec::new(),
            )
            .await
            .expect("estimate")
            .expect("one at a time");
            eprintln!(
                "round {round}: {} units, error {:?}, {} accounts; fetch {} µs, refresh {} µs, simulate {} µs; {:?}",
                estimate.compute_units,
                estimate.error,
                estimate.accounts,
                estimate.fetch_us,
                estimate.refresh_us,
                estimate.simulate_us,
                estimate.instructions
            );
            assert_eq!(estimate.error, None);
            let swaps = estimate
                .instructions
                .iter()
                .filter(|(id, _)| Pubkey::new_from_array(*id) == Program::PumpSwap.id())
                .count();
            assert_eq!(swaps, 2, "both swaps ran");
        }
    }

    #[test]
    fn a_scan_batch_keeps_each_tokens_newest_write_defers_the_unread_and_is_bounded() {
        let pool = |n: u8| [n; 32];
        let token = |pool: &Pubkey| Some(Pubkey::new_from_array([pool.to_bytes()[0] / 10; 32]));
        let mut deferred = Vec::new();
        // Pools 10 and 11 trade token 1, 20 trades token 2; the bank has run slot 100.
        let writes = vec![
            (pool(10), 99),
            (pool(11), 100),
            (pool(20), 101),
            (pool(30), 98),
        ];
        let batch = scan_batch(writes, token, 100, 8, &mut deferred);
        assert_eq!(
            batch,
            vec![
                (Pubkey::new_from_array(pool(30)), 98),
                (Pubkey::new_from_array(pool(11)), 100)
            ],
            "token 1's newest pool, token 3's, oldest first"
        );
        assert_eq!(deferred, vec![(pool(20), 101)], "the unread slot waits");
        let batch = scan_batch(Vec::new(), token, 101, 8, &mut deferred);
        assert_eq!(batch, vec![(Pubkey::new_from_array(pool(20)), 101)]);
        assert!(deferred.is_empty());
        // Stale deferred writes are dropped; the batch is bounded.
        let mut deferred = vec![(pool(40), 90)];
        let writes: Vec<_> = (0..20u8).map(|n| ([n * 10 + 1; 32], 100)).collect();
        let batch = scan_batch(writes, |p: &Pubkey| Some(*p), 100, 5, &mut deferred);
        assert_eq!(batch.len(), 5);
        assert!(
            deferred.is_empty(),
            "a write {SCAN_DEFERRED_SLOTS_MAX}+ slots stale is dropped"
        );
    }

    #[test]
    fn persistence_measures_how_long_a_tokens_cycle_keeps_paying() {
        let mut persistence = Persistence::default();
        let token = Pubkey::new_unique();
        assert_eq!(persistence.seen(token, 100), 0);
        assert_eq!(persistence.seen(token, 103), 3);
        persistence.closed(&token);
        assert_eq!(
            persistence.seen(token, 104),
            0,
            "a closed cycle starts afresh"
        );
        assert_eq!(
            persistence.seen(token, 104 + PERSISTENT_SLOTS_MAX + 1),
            0,
            "a long gap starts afresh"
        );
        for n in 0..PERSISTENT_MAX {
            persistence.seen(Pubkey::new_from_array([(n % 251) as u8; 32]), 1_000);
        }
        assert!(persistence.seen.len() <= PERSISTENT_MAX, "bounded");
    }

    #[tokio::test]
    async fn chains_per_trigger_are_bounded() {
        let (pools, states, wsol, token) = triangle().await;
        // Many settlement pools and bridged pools: at most the bound sized.
        let mut many_pools = Vec::new();
        let mut many_states = Vec::new();
        for source in [0, 1] {
            for _ in 0..6 {
                let mut copy = pools[source].clone();
                copy.address = Pubkey::new_unique();
                many_pools.push(copy);
                many_states.push(states[source].clone());
            }
        }
        many_pools.push(pools[2].clone());
        many_states.push(states[2].clone());
        let started = Instant::now();
        let found = search_routes(
            wsol,
            &token,
            &many_pools,
            &many_states,
            6,
            6,
            6,
            100_000_000,
        );
        eprintln!("bounded search over 6+6 pools: {:?}", started.elapsed());
        assert!(found.is_some());
    }

    /// What each step of a trigger's decision costs on this machine, on the
    /// fixtures: decoding a pool's state, searching the cycle, planning it,
    /// building and compiling its transaction, and signing it. Ignored: a
    /// measurement, run on the host that trades (`cargo test --release --
    /// --ignored hot_path_costs --nocapture`) to compare builds.
    #[tokio::test]
    #[ignore]
    async fn hot_path_costs() {
        /// Runs per step: enough for a stable p50 and p90 in seconds.
        const RUNS: usize = 2_000;
        fn report(label: &str, mut samples: Vec<Duration>) {
            samples.sort_unstable();
            let at = |q: usize| samples[(samples.len() - 1) * q / 100].as_nanos();
            eprintln!(
                "HOTPATH {label:<28} p50 {:>8} ns  p90 {:>8} ns  p99 {:>8} ns",
                at(50),
                at(90),
                at(99)
            );
        }
        async fn time_reads(
            label: &str,
            chain: Arc<mtx_kit::chain::mock::MockChainClient>,
            instrument: mtx_core::mandate::MarketRef,
        ) {
            let pool = Pool::read(&*chain, &instrument).await.expect("pool");
            let mut samples = Vec::with_capacity(RUNS);
            for _ in 0..RUNS {
                let started = Instant::now();
                let state = State::read(&*chain, &pool).await.expect("state");
                samples.push(started.elapsed());
                std::hint::black_box(state);
            }
            report(label, samples);
            if let Ok(dir) = std::env::var("MTX_BENCH_PROFILE_DIR") {
                let mut profiler = crate::live::profile::Profiler::new(
                    std::path::PathBuf::from(dir).join(label.replace(' ', "-")),
                );
                profiler.start(4_999, 60).expect("profiling feature on");
                for _ in 0..5_000 {
                    std::hint::black_box(State::read(&*chain, &pool).await.expect("state"));
                }
                eprintln!(
                    "PROFILE {label} {:?}",
                    profiler.stop().expect("written").written
                );
            }
        }
        let (chain, instrument) = crate::venue::amm::tests::pumpswap_chain();
        time_reads("read pumpswap", chain, instrument).await;
        let (chain, instrument) = crate::venue::amm::tests::dlmm_chain();
        time_reads("read meteora dlmm", chain, instrument).await;
        for (fixture, program) in [
            crate::venue::amm::tests::ORCA,
            crate::venue::amm::tests::RAYDIUM,
        ] {
            let (chain, instrument) = crate::venue::amm::tests::chain_of(fixture, program);
            time_reads(&format!("read {fixture}"), chain, instrument).await;
        }

        let (pools, states, wsol, token) = triangle().await;
        let budget = 100_000_000;
        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            let found = search_routes(wsol, &token, &pools, &states, 1, 1, 1, budget);
            samples.push(started.elapsed());
            std::hint::black_box(found);
        }
        report("search 3-pool cycle", samples);

        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let found =
                search_routes(wsol, &token, &pools, &states, 1, 1, 1, budget).expect("a cycle");
            let started = Instant::now();
            let planned = plan(
                wsol,
                &pools,
                &shared(&states),
                found,
                (10_000, None),
                budget,
            );
            samples.push(started.elapsed());
            std::hint::black_box(planned);
        }
        report("plan", samples);
        let found = search_routes(wsol, &token, &pools, &states, 1, 1, 1, budget).expect("a cycle");

        let planned = plan(
            wsol,
            &pools,
            &shared(&states),
            found,
            (10_000, None),
            budget,
        );
        let decision = Decision {
            swaps: planned.swaps,
            shape: planned.shape,
            input_atoms: planned.input_atoms,
            intermediate_atoms: planned.intermediate_atoms,
            return_atoms: planned.return_atoms,
            bid_lamports: 1_000,
            bid_arm: BidArm::Base,
            input_max: planned.input_max,
            return_min: planned.return_min,
            available: 1_000_000_000,
            token_account_exists: true,
            transfer_fee: false,
            token: pools[0].base.clone(),
            bank_slot: 0,
            applied: false,
            ahead_applied: 0,
            route: crate::live::bundle::Decision::Plain,
            inclusion: None,
        };
        let keypair = Keypair::new();
        let chain: Arc<dyn ChainClient> = Arc::new(mtx_kit::chain::mock::MockChainClient::new());
        let compute = super::super::compute::CycleCompute::new(0);
        let build = || {
            transaction(
                &decision,
                &keypair,
                chain.clone(),
                Default::default(),
                Vec::new(),
                Duration::from_secs(1),
                (mtx_core::reactive::BPS, &compute),
            )
            .expect("a transaction")
        };
        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            std::hint::black_box(build());
            samples.push(started.elapsed());
        }
        report("build transaction plan", samples);
        if let Ok(dir) = std::env::var("MTX_BENCH_PROFILE_DIR") {
            let mut profiler = crate::live::profile::Profiler::new(dir.into());
            profiler.start(4_999, 60).expect("profiling feature on");
            for _ in 0..20_000 {
                std::hint::black_box(build());
            }
            eprintln!("PROFILE {:?}", profiler.stop().expect("written").written);
        }

        let (built, _) = build();
        let payer = keypair.pubkey();
        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            std::hint::black_box(
                built
                    .versioned(&payer, Default::default())
                    .expect("compiles"),
            );
            samples.push(started.elapsed());
        }
        report("compile message", samples);

        let unsigned = built
            .versioned(&payer, Default::default())
            .expect("compiles");
        let message = unsigned.message.serialize();
        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            std::hint::black_box(keypair.sign_message(&message));
            samples.push(started.elapsed());
        }
        report("sign", samples);

        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            std::hint::black_box(built.clone());
            samples.push(started.elapsed());
        }
        report("clone plan", samples);

        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            std::hint::black_box(Keypair::try_from(keypair.to_bytes().as_slice()).expect("bytes"));
            samples.push(started.elapsed());
        }
        report("keypair from bytes", samples);

        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            std::hint::black_box(mtx_kit::token::associated_token_address(
                &payer,
                &token,
                &pools[0].base.token_program,
            ));
            samples.push(started.elapsed());
        }
        report("associated token address", samples);
    }

    /// What building, signing and handing over a decided cycle costs, the
    /// way the live desk does it: a lookup table of 256 addresses holding
    /// the route's, the plan's simulation skipped, a priority bid capped.
    #[tokio::test]
    #[ignore = "a benchmark: run it in release"]
    async fn send_path_costs() {
        const RUNS: usize = 2_000;
        fn report(label: &str, mut samples: Vec<Duration>) {
            samples.sort_unstable();
            let at = |q: usize| samples[(samples.len() - 1) * q / 100].as_nanos();
            eprintln!(
                "SENDPATH {label:<24} p50 {:>8} ns  p90 {:>8} ns",
                at(50),
                at(90)
            );
        }
        let (pools, states, wsol, token) = triangle().await;
        let budget = 100_000_000;
        let found = search_routes(wsol, &token, &pools, &states, 1, 1, 1, budget).expect("a cycle");
        let planned = plan(
            wsol,
            &pools,
            &shared(&states),
            found,
            (10_000, None),
            budget,
        );
        let decision = Decision {
            swaps: planned.swaps,
            shape: planned.shape,
            input_atoms: planned.input_atoms,
            intermediate_atoms: planned.intermediate_atoms,
            return_atoms: planned.return_atoms,
            bid_lamports: 1_000,
            bid_arm: BidArm::Base,
            input_max: planned.input_max,
            return_min: planned.return_min,
            available: 1_000_000_000,
            token_account_exists: true,
            transfer_fee: false,
            token: pools[0].base.clone(),
            bank_slot: 0,
            applied: false,
            ahead_applied: 0,
            route: crate::live::bundle::Decision::Plain,
            inclusion: None,
        };
        let keypair = Keypair::new();
        let mock = Arc::new(mtx_kit::chain::mock::MockChainClient::new());
        let chain: Arc<dyn ChainClient> = mock.clone();
        let compute = super::super::compute::CycleCompute::new(0);
        let mut addresses: Vec<Pubkey> = (0..240).map(|_| Pubkey::new_unique()).collect();
        let (route, _) = transaction(
            &decision,
            &keypair,
            chain.clone(),
            Default::default(),
            Vec::new(),
            Duration::from_secs(1),
            (mtx_core::reactive::BPS, &compute),
        )
        .expect("a transaction");
        for instruction in &route.instructions {
            addresses.extend(instruction.accounts.iter().map(|meta| meta.pubkey));
        }
        addresses.sort_unstable();
        addresses.dedup();
        addresses.truncate(256);
        let tables = vec![mtx_kit::chain::AddressLookupTableAccount {
            key: Pubkey::new_unique(),
            addresses,
        }];
        let build = || {
            transaction(
                &decision,
                &keypair,
                chain.clone(),
                Default::default(),
                tables.clone(),
                Duration::from_secs(1),
                (mtx_core::reactive::BPS, &compute),
            )
            .expect("a transaction")
        };
        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            std::hint::black_box(build());
            samples.push(started.elapsed());
        }
        report("build", samples);
        let (built, compiled) = build();
        let mut signing = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            let mut signed = None;
            // The mock refuses a send with a quote's expiry: signed before.
            let refused = crate::venue::send_plan_compiled(
                &*chain,
                &keypair,
                &built,
                Some(compiled.clone()),
                &mut signed,
            )
            .await;
            assert!(refused.is_err(), "the mock transport refuses it");
            signing.push(signed.expect("signed") - started);
        }
        report("blockhash to signed", signing);
        assert!(mock.sent().is_empty());
    }

    #[tokio::test]
    async fn a_three_pool_transaction_fits_or_is_refused_for_want_of_a_lookup_table() {
        let (pools, states, wsol, token) = triangle().await;
        let found = search_routes(wsol, &token, &pools, &states, 1, 1, 1, 100_000_000)
            .expect("a three-pool cycle");
        let planned = plan(
            wsol,
            &pools,
            &shared(&states),
            found,
            (10_000, None),
            100_000_000,
        );
        let decision = Decision {
            swaps: planned.swaps,
            shape: planned.shape,
            input_atoms: planned.input_atoms,
            intermediate_atoms: planned.intermediate_atoms,
            return_atoms: planned.return_atoms,
            bid_lamports: 1_000,
            bid_arm: BidArm::Base,
            input_max: planned.input_max,
            return_min: planned.return_min,
            available: 1_000_000_000,
            token_account_exists: false,
            transfer_fee: false,
            token: pools[0].base.clone(),
            bank_slot: 0,
            applied: false,
            ahead_applied: 0,
            route: crate::live::bundle::Decision::Plain,
            inclusion: None,
        };
        let keypair = Keypair::new();
        let chain: Arc<dyn ChainClient> = Arc::new(mtx_kit::chain::mock::MockChainClient::new());
        match transaction(
            &decision,
            &keypair,
            chain,
            Default::default(),
            Vec::new(),
            Duration::from_secs(1),
            (
                mtx_core::reactive::BPS,
                &super::super::compute::CycleCompute::new(0),
            ),
        ) {
            Ok((plan, compiled)) => {
                let size = plan.serialized_size(&keypair.pubkey());
                assert_eq!(
                    compiled,
                    plan.versioned_message(&keypair.pubkey(), Default::default())
                        .unwrap(),
                    "the build's message is the plan's"
                );
                eprintln!("three-pool transaction without a lookup table: {size} bytes");
                assert!(size <= mtx_kit::chain::tx::MAX_TRANSACTION_SIZE);
                let (swaps, legs) = legs_of(&decision, &plan).unwrap();
                assert_eq!(swaps.len(), 3);
                assert_eq!(legs.len(), 3);
                assert_eq!(
                    legs[0].input_units, decision.input_atoms,
                    "the entry pays the quoted input"
                );
                assert_eq!(
                    legs[2].output_mint,
                    wsol.to_string(),
                    "the cycle returns to settlement"
                );
                assert!(
                    legs.windows(2)
                        .all(|pair| pair[0].output_mint == pair[1].input_mint)
                );
                mtx_core::execution::validate_legs(&legs).unwrap();
                let mut short = plan.clone();
                let last = short
                    .instructions
                    .iter()
                    .rposition(|i| i.program_id == swaps[2].program_id && i.data == swaps[2].data)
                    .unwrap();
                short.instructions.remove(last);
                assert!(
                    legs_of(&decision, &short).is_err(),
                    "a plan missing a swap describes none"
                );
                assert_eq!(
                    plan.instructions
                        .iter()
                        .filter(|i| pools.iter().any(|p| p.program.id() == i.program_id))
                        .count(),
                    3
                );
            }
            Err(reason) => {
                eprintln!("three-pool transaction refused: {reason}");
                assert!(reason.contains("lookup table"), "{reason}");
            }
        }
    }

    fn bundles(
        client: mtx_core::leader::Client,
        otherwise: mtx_core::roundtrip::NonBundleLeader,
    ) -> crate::live::roundtrip::Bundles {
        use mtx_core::leader::{ClientObservation, LeaderContext, LeaderWindow};
        let context = LeaderContext {
            schedule_observed_ms: 1,
            feed_slot: 100,
            leaders: vec![LeaderWindow {
                first_slot: 100,
                last_slot: 103,
                identity: "synthetic".into(),
                client: Some(ClientObservation {
                    client,
                    reported_client: None,
                    version: None,
                    feature_set: None,
                    observed_ms: 1,
                }),
            }],
        };
        crate::live::roundtrip::Bundles {
            delivery: mtx_core::roundtrip::BundleDelivery {
                jito: Some(mtx_core::tip::TipPolicy::share_of_profit(
                    4_000, 1_000, 5_000_000,
                )),
                harmonic: Some(mtx_core::tip::TipPolicy::share_of_profit(
                    4_000, 1_000, 5_000_000,
                )),
                otherwise,
                blockhash: None,
                inclusion: None,
            },
            leaders: Arc::new(move || Some(context.clone())),
            jito_authenticated: false,
            tip_floor: Arc::new(|| None),
            inclusion: crate::live::inclusion::Policies::default()
                .choose(None)
                .expect("mtx's policy"),
        }
    }

    /// How a cycle travels, and that mtx's policy planned it when bundled.
    fn decided(
        bundles: Option<&crate::live::roundtrip::Bundles>,
        profit_atoms_min: u64,
        gross: u64,
        cost: u64,
        market: mtx_core::tip::TipMarket,
    ) -> Result<crate::live::bundle::Decision, String> {
        let (decision, sent) = route(bundles, profit_atoms_min, gross, cost, market)?;
        assert_eq!(sent.is_some(), bundles.is_some());
        assert!(sent.is_none_or(|sent| sent.policy == Some(0)));
        Ok(decision)
    }

    #[test]
    fn where_no_leader_bundles_a_priority_tip_outbids_the_pools_rivals() {
        use mtx_core::{
            leader::Client,
            roundtrip::NonBundleLeader,
            tip::{PastCap, RivalBid, TipMarket, TipPolicy, TipStrategy},
        };

        use crate::live::bundle::Decision;
        let policy = TipPolicy {
            strategy: TipStrategy::Rivals {
                outbid_bps: 1_000,
                unseen_bps: 0,
            },
            lamports_min: 0,
            lamports_max: 1_000_000,
            profit_bps_max: 9_000,
            past_cap: PastCap::Skip,
        };
        let native = bundles(Client::Agave, NonBundleLeader::Priority(policy));
        let (gross, cost, floor) = (100_000, 5_000, 10_000);
        let seen = TipMarket {
            floor: None,
            rival: Some(RivalBid {
                paid_lamports: 0,
                priority_micro_lamports_per_cu: 150_000,
            }),
            compute_unit_limit: 100_000,
        };
        let Decision::Priority { tip } = decided(Some(&native), floor, gross, cost, seen).unwrap()
        else {
            panic!("a priority tip")
        };
        assert_eq!(
            tip.lamports, 16_500,
            "150,000 µlamports a unit over 100,000 units, a tenth more"
        );
        let outbid = TipMarket {
            rival: Some(RivalBid {
                paid_lamports: 0,
                priority_micro_lamports_per_cu: 1_000_000,
            }),
            ..seen
        };
        assert!(
            decided(Some(&native), floor, gross, cost, outbid).is_err(),
            "110,000 lamports to win is past 90% of the 85,000 above the floor: skipped"
        );
    }

    #[test]
    fn a_cycle_bundles_for_the_leader_in_reach_and_its_tip_keeps_the_floor() {
        use mtx_core::{leader::Client, roundtrip::NonBundleLeader};

        use crate::live::bundle::Decision;
        let (gross, cost, floor) = (1_000_000, 10_000, 50_000);
        assert_eq!(
            decided(None, floor, gross, cost, Default::default()).unwrap(),
            Decision::Plain,
            "no bundles: plain"
        );
        let jito = decided(
            Some(&bundles(Client::JitoLabs, NonBundleLeader::Plain)),
            floor,
            gross,
            cost,
            Default::default(),
        )
        .unwrap();
        let Decision::Bundle { tip, .. } = jito else {
            panic!("a Jito leader takes a bundle: {jito:?}")
        };
        // 40% of what the cycle keeps above its floor.
        assert_eq!(tip.lamports, (gross - cost - floor) * 4 / 10);
        assert_eq!(
            jito.only_route(),
            Some(mtx_core::delivery::Transport::JitoBundle)
        );
        let harmonic = decided(
            Some(&bundles(Client::HarmonicAgave, NonBundleLeader::Plain)),
            floor,
            gross,
            cost,
            Default::default(),
        )
        .unwrap();
        assert!(
            matches!(harmonic, Decision::HarmonicBundle { .. }),
            "{harmonic:?}"
        );
        let native = Some(&bundles(Client::Agave, NonBundleLeader::Plain));
        assert_eq!(
            decided(native, floor, gross, cost, Default::default()).unwrap(),
            Decision::Plain,
            "otherwise plain"
        );
        let skip = Some(&bundles(Client::Agave, NonBundleLeader::Skip));
        assert!(
            decided(skip, floor, gross, cost, Default::default()).is_err(),
            "otherwise skip: not sent"
        );
        let bam = Some(&bundles(Client::AgaveBam, NonBundleLeader::Plain));
        assert_eq!(
            decided(bam, floor, gross, cost, Default::default()).unwrap(),
            Decision::Plain,
            "BAM takes no bundle without a whitelisted key"
        );
        assert!(
            decided(
                Some(&bundles(Client::JitoLabs, NonBundleLeader::Plain)),
                floor,
                cost + floor - 1,
                cost,
                Default::default()
            )
            .is_err(),
            "under the floor: refused"
        );
    }
}

/// A deshredded trigger driven through a running desk to a dispatched,
/// risk-admitted send, on fixture pools.
#[cfg(test)]
mod end_to_end {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use mtx_kit::chain::{
        ChainError, SimulationOutcome, TransactionSummary, mock::MockChainClient,
    };
    use solana_account::Account;
    use solana_transaction::{Hash, Signature, versioned::VersionedTransaction};

    use super::*;

    /// The node: `inner`'s accounts, a fixed fee, and every send recorded.
    struct Node {
        inner: Arc<MockChainClient>,
        sent: Mutex<Vec<VersionedTransaction>>,
    }

    #[async_trait]
    impl ChainClient for Node {
        async fn get_account(&self, key: &Pubkey) -> Result<Option<Account>, ChainError> {
            self.inner.get_account(key).await
        }
        async fn get_multiple_accounts(
            &self,
            keys: &[Pubkey],
        ) -> Result<Vec<Option<Account>>, ChainError> {
            self.inner.get_multiple_accounts(keys).await
        }
        async fn account_snapshot(
            &self,
            keys: &[Pubkey],
        ) -> Result<mtx_kit::chain::client::AccountSnapshot, ChainError> {
            self.inner.account_snapshot(keys).await
        }
        async fn get_program_accounts(
            &self,
            program: &Pubkey,
            filters: Vec<solana_rpc_client_api::filter::RpcFilterType>,
        ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
            self.inner.get_program_accounts(program, filters).await
        }
        async fn get_token_accounts_by_owner(
            &self,
            owner: &Pubkey,
            mint: &Pubkey,
        ) -> Result<Vec<(Pubkey, Account)>, ChainError> {
            self.inner.get_token_accounts_by_owner(owner, mint).await
        }
        async fn get_balance(&self, _: &Pubkey) -> Result<u64, ChainError> {
            Ok(10_000_000_000)
        }
        async fn get_slot(&self) -> Result<u64, ChainError> {
            self.inner.get_slot().await
        }
        async fn get_latest_blockhash(&self) -> Result<Hash, ChainError> {
            self.inner.get_latest_blockhash().await
        }
        async fn simulate(
            &self,
            transaction: &VersionedTransaction,
            watch: &[Pubkey],
        ) -> Result<SimulationOutcome, ChainError> {
            self.inner.simulate(transaction, watch).await
        }
        async fn send_and_confirm(
            &self,
            transaction: &VersionedTransaction,
        ) -> Result<Signature, ChainError> {
            self.send(transaction).await
        }
        async fn send(&self, transaction: &VersionedTransaction) -> Result<Signature, ChainError> {
            self.sent.lock().unwrap().push(transaction.clone());
            Ok(transaction.signatures[0])
        }
        async fn send_with_context(
            &self,
            transaction: &VersionedTransaction,
            _: Option<mtx_kit::chain::tx::SubmissionContext>,
        ) -> Result<Signature, ChainError> {
            self.send(transaction).await
        }
        async fn get_transaction(
            &self,
            signature: &Signature,
        ) -> Result<Option<TransactionSummary>, ChainError> {
            self.inner.get_transaction(signature).await
        }
        async fn transaction_fee(&self, _: &VersionedTransaction) -> Result<u64, ChainError> {
            Ok(BASE_FEE_LAMPORTS)
        }
        async fn finalized_transaction(
            &self,
            _: &Signature,
        ) -> Result<Option<TransactionSummary>, ChainError> {
            Ok(None)
        }
        async fn finalized_blockhash_valid(&self, _: &Hash) -> Result<bool, ChainError> {
            Ok(true)
        }
    }

    /// A token account of `mint` owned by `owner` holding `amount`.
    fn token_account(mint: &Pubkey, owner: &Pubkey, amount: u64, program: &Pubkey) -> Account {
        let mut data = vec![0_u8; 165];
        data[..32].copy_from_slice(mint.as_ref());
        data[32..64].copy_from_slice(owner.as_ref());
        data[64..72].copy_from_slice(&amount.to_le_bytes());
        // Initialized.
        data[108] = 1;
        Account {
            lamports: 2_039_280,
            data,
            owner: *program,
            executable: false,
            rent_epoch: 0,
        }
    }

    /// A PumpSwap sell of `amount` base atoms on `pool`, as the shred reader
    /// would hand it over.
    fn sell(pool: &Pubkey, amount: u64, slot: u64) -> DeshredTransaction {
        let mut data = mtx_kit::protocols::pumpswap::ix::SELL_DISCRIMINATOR.to_vec();
        data.extend_from_slice(&amount.to_le_bytes());
        data.extend_from_slice(&0_u64.to_le_bytes());
        DeshredTransaction {
            slot,
            signature: [7; 64],
            account_keys: vec![
                Pubkey::new_unique().to_bytes(),
                pool.to_bytes(),
                mtx_kit::protocols::pumpswap::PROGRAM_ID.to_bytes(),
            ],
            instructions: vec![mtx_core::feed::CompiledInstruction {
                program: 2,
                accounts: vec![1],
                data,
            }],
            shreds: None,
            stamps: None,
        }
    }

    /// What a run of the desk on the fixture pair sent.
    struct Run {
        sent: Vec<VersionedTransaction>,
        pending: Vec<Signature>,
        wallet: Pubkey,
        pools: [Pubkey; 2],
    }

    /// Run a desk on two fixture PumpSwap pools of one pair; push
    /// `before(first pool)` into its ring, then a large sell on the first
    /// pool as the trigger, all in slot 100; wait up to `wait` for a send.
    async fn run(before: impl Fn(&Pubkey) -> Vec<DeshredTransaction>, wait: Duration) -> Run {
        run_with(before, |_| Vec::new(), wait).await
    }

    /// [`run`], pushing `after(first pool)` once the trigger's send went.
    async fn run_with(
        before: impl Fn(&Pubkey) -> Vec<DeshredTransaction>,
        after: impl Fn(&Pubkey) -> Vec<DeshredTransaction>,
        wait: Duration,
    ) -> Run {
        let (chain, instrument) = crate::venue::amm::tests::pumpswap_chain();
        let pool = Pool::read(&*chain, &instrument).await.expect("pool");
        // A second pool on the same pair: the same accounts at another
        // address, so the trigger's sell opens a gap between the two.
        let other = Pubkey::new_unique();
        let account = chain.get_account(&pool.address).await.unwrap().unwrap();
        chain.set_account(other, account);
        let other_instrument = mtx_core::mandate::MarketRef {
            symbol: other.to_string(),
            ..instrument.clone()
        };
        let other_pool = Pool::read(&*chain, &other_instrument).await.expect("pool");
        let keypair = Arc::new(Keypair::new());
        let wallet = keypair.pubkey();
        let settlement = pool.quote.mint;
        let settlement_account = mtx_kit::token::associated_token_address(
            &wallet,
            &settlement,
            &pool.quote.token_program,
        );
        chain.set_account(
            settlement_account,
            token_account(
                &settlement,
                &wallet,
                10_000_000_000,
                &pool.quote.token_program,
            ),
        );
        let node = Arc::new(Node {
            inner: chain.clone(),
            sent: Mutex::new(Vec::new()),
        });
        let name = "e2e";
        let mut risk_config = crate::live::risk::tests_config();
        risk_config.wallets = [(wallet.to_string(), 1_000_000_000)].into();
        risk_config.strategies = [(name.to_string(), 1_000_000_000)].into();
        risk_config.portfolio_fee_lamports = 1_000_000_000;
        risk_config.transaction_fee_lamports_max = 1_000_000;
        let authority = crate::live::risk::Authority::open(risk_config).unwrap();
        let sends: Arc<dyn ChainClient> = Arc::new(crate::live::risk::GuardedChain::new(
            node.clone(),
            node.clone(),
            authority.clone(),
            name.to_string(),
            wallet,
        ));
        let watch = Arc::new(crate::live::feed::Watch::new([]));
        let (_sender, receiver) = crate::live::feed::channel(watch.clone());
        let token = super::super::discovery::WatchedToken {
            mint: pool.base.mint,
            pools: vec![pool.clone(), other_pool.clone()],
            last_seen: Instant::now(),
            since: Instant::now(),
            sightings: 1,
            transfer_fee: false,
            bridged: Vec::new(),
        };
        let mut list = super::super::discovery::Watchlist::default();
        list.watch_for_tests(token);
        let mut spec = super::tests::spec_for_tests();
        spec.bid_lamports_max = 10_000;
        let config = Arc::new(Config {
            name: name.into(),
            spec,
            policy: mtx_core::roundtrip::Policy {
                lookup_tables: Vec::new(),
                submissions_max: 100,
                duration_ms_max: None,
                input_atoms_max: 1_000_000_000,
                cost_atoms_max: 10_000_000,
                profit_atoms_min: 1,
                quote_age_ms_max: 1_000,
                settlement_mint: Some(settlement.to_string()),
                intermediate_mint: Some(pool.base.mint.to_string()),
                blockhash: Default::default(),
            },
            settlement,
            sends,
            reads: node.clone(),
            hot: None,
            core: None,
            fresh: mtx_kit::chain::FreshReads::new(),
            keypair: keypair.clone(),
            watch: watch.clone(),
            registry: Arc::new(super::super::super::pending::Registry::default()),
            leaders: None,
            progress: receiver.progress(),
            running: Arc::new(|| Some(true)),
            lookup_tables: Vec::new(),
            bundles: None,
            watchlist: None,
            risk: authority.clone(),
            writes: Default::default(),
            routes: Default::default(),
            drift: Default::default(),
            bids: Default::default(),
            compute: cycle_compute(),
            estimator: None,
        });
        let desk = tokio::spawn(react(config.clone(), Arc::new(RwLock::new(list)), None));
        // A large sell on the first pool: its price falls under the second's.
        let trigger = sell(
            &pool.address,
            10_u64.pow(u32::from(pool.base.asset.decimals)) * 5_000_000,
            100,
        );
        // The desk's first wait times out and puts its cursor at the ring's
        // end: only then is the trigger pushed, as a new one.
        tokio::time::sleep(ARRIVAL_WAIT * 2).await;
        for transaction in before(&pool.address) {
            watch.deshreds.push(transaction);
        }
        watch.deshreds.push(trigger);
        let deadline = Instant::now() + wait;
        while node.sent.lock().unwrap().is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let later = after(&pool.address);
        if !later.is_empty() {
            for transaction in later {
                watch.deshreds.push(transaction);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        desk.abort();
        let sent = node.sent.lock().unwrap().clone();
        let pending = authority.lock().unwrap().pending();
        Run {
            sent,
            pending,
            wallet,
            pools: [pool.address, other_pool.address],
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_deshredded_trigger_becomes_a_dispatched_admitted_send() {
        let run = run(|_| Vec::new(), Duration::from_secs(10)).await;
        let sent = run.sent.first().expect("the trigger was sent").clone();
        // Signed by the wallet, admitted before it left: its fee reserved.
        assert_eq!(sent.message.static_account_keys()[0], run.wallet);
        sent.verify_and_hash_message().expect("a valid signature");
        assert_eq!(run.pending, [sent.signatures[0]], "reserved, unresolved");
        // The desk's stages were timed.
        assert!(
            super::super::timing::table("e2e")
                .iter()
                .any(|row| row.stage == mtx_core::control::TriggerStage::Send)
        );
        // It trades both pools, through the PumpSwap program.
        let keys = sent.message.static_account_keys();
        for address in run.pools {
            assert!(keys.contains(&address), "{address} is traded");
        }
    }

    /// A router transaction earlier in the trigger's slot naming the first
    /// pool with its program, its swaps inside its own CPI (as the bundle
    /// that beat two sends on 2026-12-21 at index 66): the desk can't know
    /// the pool's state after it, and sends nothing on the route.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_router_write_earlier_in_the_slot_stops_the_route() {
        let router = |pool: &Pubkey| {
            vec![DeshredTransaction {
                slot: 100,
                signature: [3; 64],
                account_keys: vec![
                    Pubkey::new_unique().to_bytes(),
                    Pubkey::new_unique().to_bytes(),
                    pool.to_bytes(),
                    mtx_kit::protocols::pumpswap::PROGRAM_ID.to_bytes(),
                ],
                instructions: vec![mtx_core::feed::CompiledInstruction {
                    program: 1,
                    accounts: vec![3, 2, 0],
                    data: vec![9; 24],
                }],
                shreds: None,
                stamps: None,
            }]
        };
        let run = run(router, Duration::from_secs(2)).await;
        assert!(run.sent.is_empty(), "no send on a pool a router moved");
        assert!(run.pending.is_empty(), "nothing reserved");
    }

    /// The same opportunity found twice (a second sell on the same pool,
    /// a moment later): one send.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_opportunity_is_sent_once() {
        let again = |pool: &Pubkey| {
            let mut twin = sell(pool, 10_u64.pow(6) * 5_000_000, 100);
            twin.signature = [8; 64];
            vec![twin]
        };
        let run = run_with(|_| Vec::new(), again, Duration::from_secs(10)).await;
        assert_eq!(run.sent.len(), 1, "the twin was suppressed");
    }
}
