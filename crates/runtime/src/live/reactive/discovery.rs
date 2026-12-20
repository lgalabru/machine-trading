//! Tokens worth watching: paired with the settlement token on at least two
//! pools across the discovery venues, one able to open a cycle and another
//! able to close it, each deep enough to fill a trade.
//!
//! Sightings ([`super::sightings`]) say which pools are being written, and
//! so traded. A pool's two mints come from its own account data, decoded
//! here off the validator's thread; a token with enough pools is then
//! judged once against the node: its mint must be SPL Token, or Token-2022
//! with only harmless extensions or a transfer fee, with no freeze
//! authority. Each pool must read and quote with the venue's own refusals
//! (Token-2022 extensions, limit-order bins, compounding pools, mayhem
//! coins); a transfer-fee mint is traded only on the venues that quote the
//! fee (Meteora DAMM v2 and DLMM). Buying the depth probe and selling it
//! straight back must lose at most the spec's bound. A token that passes joins the watch list and its pools the
//! plugin's watch set; one unseen for `idle_seconds_max` leaves both. The
//! list holds at most `tokens_max` tokens: a newcomer evicts the least
//! recently seen.

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use mtx_core::{
    mandate::{MarketKind, MarketRef},
    reactive::ReactiveSpec,
};
use mtx_kit::{
    chain::ChainClient,
    protocols::{
        meteora::{damm_v2 as damm, dlmm},
        orca::whirlpool,
        pumpswap as pump,
        raydium::clmm,
    },
};
use solana_pubkey::Pubkey;

use super::{
    cycle,
    sightings::{Sighting, Watched},
};
use crate::venue::amm::{Direction, Mode, Pool, Program, State};

/// Tokens followed before judging at most: every token seen paired with
/// the settlement token on a discovery venue in the last idle period. The
/// venues create tens of thousands of pools a day; the oldest seen goes.
pub const CANDIDATES_MAX: usize = 16_384;
/// Tokens judged a pass at most: each costs a few node reads per pool.
pub const JUDGED_PER_PASS_MAX: usize = 4;
/// A token judged and refused isn't judged again for this long, unless a
/// new pool of it is seen: depth and mints change slowly.
pub const REJUDGE_AFTER: Duration = Duration::from_secs(600);
/// Pools followed per candidate token at most, before judging: the busiest
/// memecoins have a pool on each venue and rarely more than a few per venue.
pub const CANDIDATE_POOLS_MAX: usize = 16;
/// A watched token stays at least this long before a busier newcomer may
/// take its place: the desk needs a token's pools watched for a while to
/// see a swap through them, and a list that turns over every pass sees none.
pub const RESIDENCY_MIN: Duration = Duration::from_secs(600);

/// Where a classic mint keeps its freeze authority's `COption` tag
/// (`spl_token::state::Mint`: mint authority 0..36, supply, decimals,
/// initialized, then the freeze authority at 46).
const FREEZE_AUTHORITY_TAG: std::ops::Range<usize> = 46..50;

/// The programs discovery watches for `spec`, with their pool accounts'
/// lengths: what the plugin compares each write against.
pub fn programs(spec: &ReactiveSpec) -> Vec<Watched> {
    spec.watched_venues()
        .into_iter()
        .filter_map(Program::of_venue)
        .map(|program| {
            let (bytes_min, bytes_max) = match program {
                Program::PumpSwap => (PUMP_POOL_BYTES_MIN, PUMP_POOL_BYTES_MAX),
                Program::MeteoraDammV2 => (damm::POOL_BYTES, damm::POOL_BYTES),
                Program::MeteoraDlmm => (dlmm::LB_PAIR_BYTES, dlmm::LB_PAIR_BYTES),
                Program::Whirlpool => (
                    whirlpool::state::WHIRLPOOL_SIZE,
                    whirlpool::state::WHIRLPOOL_SIZE,
                ),
                Program::RaydiumClmm => (clmm::state::POOL_SIZE, clmm::state::POOL_SIZE),
            };
            Watched {
                program: program.id().to_bytes(),
                bytes_min,
                bytes_max,
            }
        })
        .collect()
}

/// PumpSwap pools have grown fields over versions: the decoder reads the
/// first 261 bytes and the accounts on mainnet are 300 to 301 bytes long.
const PUMP_POOL_BYTES_MIN: usize = 261;
const PUMP_POOL_BYTES_MAX: usize = 400;

/// The program owning `address`'s account and its two mints, decoded from
/// `data`: `None` for anything that isn't a pool of a discovery venue.
pub fn mints(program: &[u8; 32], data: &[u8]) -> Option<(Program, [Pubkey; 2])> {
    let program = Pubkey::new_from_array(*program);
    let decoded = if program == pump::PROGRAM_ID {
        let pool = pump::Pool::decode(data).ok()?;
        (Program::PumpSwap, [pool.base_mint, pool.quote_mint])
    } else if program == damm::PROGRAM_ID {
        let pool = damm::Pool::decode(&program, data).ok()?;
        (Program::MeteoraDammV2, pool.mints())
    } else if program == dlmm::PROGRAM_ID {
        let pair = dlmm::LbPair::decode(data).ok()?;
        (Program::MeteoraDlmm, [pair.token_x_mint, pair.token_y_mint])
    } else if program == whirlpool::PROGRAM_ID {
        let pool = whirlpool::Whirlpool::decode(data).ok()?;
        (Program::Whirlpool, [pool.token_mint_a, pool.token_mint_b])
    } else if program == clmm::PROGRAM_ID {
        let pool = clmm::Pool::decode(data).ok()?;
        (Program::RaydiumClmm, [pool.token_mint_0, pool.token_mint_1])
    } else {
        return None;
    };
    (decoded.1[0] != decoded.1[1]).then_some(decoded)
}

/// The mandate name of `program`'s pools.
pub fn venue(program: Program) -> &'static str {
    match program {
        Program::MeteoraDammV2 => "meteora",
        Program::Whirlpool => whirlpool::VENUE,
        Program::RaydiumClmm => clmm::VENUE,
        Program::PumpSwap => pump::VENUE,
        Program::MeteoraDlmm => dlmm::VENUE,
    }
}

/// Whether `program`'s quotes and swaps account for a Token-2022 transfer
/// fee: the others would size a cycle on more than arrives.
fn quotes_transfer_fees(program: Program) -> bool {
    matches!(program, Program::MeteoraDammV2 | Program::MeteoraDlmm)
}

/// Whether `program` refuses a partial fill of an exact input, so it may
/// close a cycle ([`cycle::closes`] decides per direction once read).
fn may_close(program: Program) -> bool {
    !matches!(program, Program::Whirlpool)
}

#[derive(Debug, Clone)]
struct Candidate {
    pools: HashMap<Pubkey, Program>,
    /// Its pools paired with a bridge token, with that token.
    bridged: HashMap<Pubkey, (Program, Pubkey)>,
    /// Sightings of its pools since it was first seen: how busy it is.
    sightings: u64,
    last_seen: Instant,
    /// When it was last judged and refused, and with how many pools.
    refused: Option<(Instant, usize)>,
}

/// A watched token: its pools, read once, and when one was last seen.
#[derive(Debug, Clone)]
pub struct WatchedToken {
    pub mint: Pubkey,
    pub pools: Vec<Pool>,
    pub last_seen: Instant,
    /// When it joined the list.
    pub since: Instant,
    /// Sightings of its pools: how busy it is.
    pub sightings: u64,
    /// Whether its mint charges a Token-2022 transfer fee: only the venues
    /// that quote one (Meteora DAMM v2 and DLMM) trade it.
    pub transfer_fee: bool,
    /// Its pools paired with a bridge token, read once: three-pool cycles
    /// run through them and a bridge pool.
    pub bridged: Vec<Pool>,
}

/// The tokens the desk acts on, shared with it.
#[derive(Debug, Default)]
pub struct Watchlist {
    tokens: HashMap<Pubkey, WatchedToken>,
    /// Each watched pool's token.
    pools: HashMap<Pubkey, Pubkey>,
    /// Each watched pool's state accounts (the pool and its two vaults),
    /// with the pool they belong to and the program that owns it: what an
    /// unmodelled instruction must name, with that program, to move a
    /// watched pool.
    states: HashMap<Pubkey, (Pubkey, Pubkey)>,
    /// The bridge pools, pairing the settlement token with a bridge token,
    /// watched for as long as the desk runs.
    bridges: Vec<Pool>,
}

impl Watchlist {
    /// The bridge pools three-pool cycles close or open through.
    /// Watch `token` as discovery would once it qualified: for tests that
    /// drive a desk without judging its pools against a node.
    #[cfg(test)]
    pub(super) fn watch_for_tests(&mut self, token: WatchedToken) {
        for pool in token.pools.iter().chain(&token.bridged) {
            self.pools.insert(pool.address, token.mint);
            self.insert_states(pool);
        }
        self.tokens.insert(token.mint, token);
    }

    /// Every pool a decision may touch: each token's settlement and
    /// bridged pools, then the bridges.
    pub fn all_pools(&self) -> impl Iterator<Item = &Pool> {
        self.tokens
            .values()
            .flat_map(|token| token.pools.iter().chain(&token.bridged))
            .chain(&self.bridges)
    }

    pub fn bridges(&self) -> &[Pool] {
        &self.bridges
    }

    /// Every watched token's pools: what a scanning desk re-prices when the
    /// bank writes them.
    pub fn token_pools(&self) -> impl Iterator<Item = &Pubkey> {
        self.pools.keys()
    }

    /// Every watched token.
    pub fn tokens(&self) -> impl Iterator<Item = &WatchedToken> {
        self.tokens.values()
    }

    /// The token `pool` trades, with all its watched pools.
    pub fn token_of(&self, pool: &Pubkey) -> Option<&WatchedToken> {
        self.tokens.get(self.pools.get(pool)?)
    }

    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    pub fn pools(&self) -> usize {
        self.pools.len()
    }

    /// The watched pool `account` is a state account of (the pool itself or
    /// one of its vaults), if any.
    pub fn pool_of_state(&self, account: &Pubkey) -> Option<&Pubkey> {
        self.states.get(account).map(|(pool, _)| pool)
    }

    /// The program that owns the watched pool `account` is a state account
    /// of, if any: the only program that can change that pool's state,
    /// since its vaults move only under the pool's own authority.
    pub fn writer_of_state(&self, account: &Pubkey) -> Option<Pubkey> {
        self.states.get(account).map(|(_, program)| *program)
    }

    fn insert_states(&mut self, pool: &Pool) {
        for account in [pool.address, pool.base.vault, pool.quote.vault] {
            self.states
                .insert(account, (pool.address, pool.program.id()));
        }
        // Bridge pools' states are kept too, before and outside `pools`.
        assert!(
            self.states.len() <= 3 * (self.pools.len() + mtx_core::reactive::BRIDGES_MAX),
            "three state accounts a pool at most"
        );
    }

    fn remove_states(&mut self, pool: &Pool) {
        for account in [pool.address, pool.base.vault, pool.quote.vault] {
            if self.states.get(&account).map(|(owner, _)| owner) == Some(&pool.address) {
                self.states.remove(&account);
            }
        }
    }
}

/// The watch list as kept on disk between runs: each token's pools by
/// instrument, nothing judged. A restart hands them back to discovery as
/// candidates ([`Discovery::restore`]), judged again against the node
/// before any is watched, so a list saved hours ago can't put a pool that
/// no longer qualifies in front of the desk.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedWatchlist {
    pub tokens: Vec<SavedToken>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedToken {
    pub mint: String,
    /// How busy it was: a restored token keeps its place against newcomers.
    pub sightings: u64,
    /// Its settlement pools, as instruments (`pump:amm:<pool>`).
    pub pools: Vec<String>,
    /// Its bridged pools, as instruments, each with its bridge token.
    pub bridged: Vec<(String, String)>,
}

impl Watchlist {
    /// The list to keep on disk.
    pub fn saved(&self) -> SavedWatchlist {
        let instrument = |pool: &Pool| pool.instrument.to_string();
        let mut tokens: Vec<SavedToken> = self
            .tokens
            .values()
            .map(|token| SavedToken {
                mint: token.mint.to_string(),
                sightings: token.sightings,
                pools: token.pools.iter().map(instrument).collect(),
                bridged: token
                    .bridged
                    .iter()
                    .map(|pool| {
                        let bridge = if pool.base.mint == token.mint {
                            pool.quote.mint
                        } else {
                            pool.base.mint
                        };
                        (instrument(pool), bridge.to_string())
                    })
                    .collect(),
            })
            .collect();
        // Busiest first, so a file cut short by a smaller `tokens_max` keeps
        // the tokens most worth watching.
        tokens.sort_by(|a, b| b.sightings.cmp(&a.sightings).then(a.mint.cmp(&b.mint)));
        SavedWatchlist { tokens }
    }
}

/// Where watch-set changes go: the plugin's watch set in the runtime, a
/// record in tests.
pub trait Watching: Send + Sync {
    fn add(&self, address: Pubkey) -> Result<(), String>;
    fn remove(&self, address: &Pubkey);
}

impl Watching for super::super::feed::Watch {
    fn add(&self, address: Pubkey) -> Result<(), String> {
        super::super::feed::Watch::add(
            self,
            address.to_bytes(),
            super::super::feed::Holder::Discovery,
        )
    }

    fn remove(&self, address: &Pubkey) {
        super::super::feed::Watch::remove(
            self,
            &address.to_bytes(),
            super::super::feed::Holder::Discovery,
        );
    }
}

/// Discovery's state: the candidates and the shared watch list.
pub struct Discovery {
    spec: ReactiveSpec,
    settlement: Pubkey,
    /// Each bridge pool's bridge token (its mint other than the settlement
    /// token), with the pool.
    bridge_mints: Vec<(Pubkey, Pool)>,
    candidates: HashMap<Pubkey, Candidate>,
    list: Arc<RwLock<Watchlist>>,
    watch: Arc<dyn Watching>,
}

impl Discovery {
    pub fn new(spec: ReactiveSpec, settlement: Pubkey, watch: Arc<dyn Watching>) -> Self {
        assert!(spec.validate().is_ok(), "a validated reactive spec");
        Self {
            spec,
            settlement,
            bridge_mints: Vec::new(),
            candidates: HashMap::new(),
            list: Arc::new(RwLock::new(Watchlist::default())),
            watch,
        }
    }

    /// Bridge through `pools`, each pairing the settlement token with a
    /// bridge token: they join the watch set for good, and tokens paired
    /// with their bridge tokens become candidates for three-pool cycles.
    pub fn with_bridges(mut self, pools: Vec<Pool>) -> Result<Self, String> {
        assert!(
            pools.len() <= mtx_core::reactive::BRIDGES_MAX,
            "a validated spec's bridges"
        );
        let mut list = self.list.write().expect("watch list never poisoned");
        for pool in &pools {
            let bridge = if pool.base.mint == self.settlement {
                pool.quote.mint
            } else if pool.quote.mint == self.settlement {
                pool.base.mint
            } else {
                return Err(format!(
                    "bridge {} doesn't pair the settlement token",
                    pool.instrument
                ));
            };
            self.watch.add(pool.address)?;
            list.insert_states(pool);
            self.bridge_mints.push((bridge, pool.clone()));
        }
        list.bridges = pools;
        drop(list);
        Ok(self)
    }

    /// Take a saved list back as candidates, at most `tokens_max` of them,
    /// each with the sightings it had: discovery judges them again, as it
    /// would any candidate, before the desk sees one. An entry this runtime
    /// can't read (a venue it doesn't know, a malformed key) is skipped.
    /// Returns how many tokens were taken.
    pub fn restore(&mut self, saved: &SavedWatchlist, now: Instant) -> usize {
        let parse = |instrument: &str| -> Option<(Pubkey, Program)> {
            let instrument: MarketRef = instrument.parse().ok()?;
            let program = Program::of_venue(&instrument.venue)?;
            Some((instrument.symbol.parse().ok()?, program))
        };
        let mut taken = 0;
        for token in saved.tokens.iter().take(self.spec.tokens_max as usize) {
            let Ok(mint) = token.mint.parse::<Pubkey>() else {
                continue;
            };
            let pools: HashMap<Pubkey, Program> = token
                .pools
                .iter()
                .filter_map(|pool| parse(pool))
                .take(CANDIDATE_POOLS_MAX)
                .collect();
            let bridged: HashMap<Pubkey, (Program, Pubkey)> = token
                .bridged
                .iter()
                .filter_map(|(pool, bridge)| {
                    let (address, program) = parse(pool)?;
                    Some((address, (program, bridge.parse().ok()?)))
                })
                .take(CANDIDATE_POOLS_MAX)
                .collect();
            if pools.len() + bridged.len() < 2 || self.candidates.len() >= CANDIDATES_MAX {
                continue;
            }
            self.candidates.insert(
                mint,
                Candidate {
                    pools,
                    bridged,
                    sightings: token.sightings,
                    last_seen: now,
                    refused: None,
                },
            );
            taken += 1;
        }
        assert!(
            taken <= self.spec.tokens_max as usize,
            "restores are bounded"
        );
        assert!(self.candidates.len() <= CANDIDATES_MAX);
        taken
    }

    /// The bridge pool trading `bridge` for the settlement token, if any.
    fn bridge_pool(&self, bridge: &Pubkey) -> Option<&Pool> {
        self.bridge_mints
            .iter()
            .find(|(mint, _)| mint == bridge)
            .map(|(_, pool)| pool)
    }

    /// The watch list the desk reads.
    pub fn list(&self) -> Arc<RwLock<Watchlist>> {
        self.list.clone()
    }

    /// Take `sightings` in: each pool pairing the settlement token with
    /// another becomes, or refreshes, a candidate of that token, and keeps
    /// a watched token alive.
    pub fn absorb(&mut self, sightings: &[Sighting], now: Instant) {
        for sighting in sightings {
            let Some((program, [a, b])) = mints(&sighting.program, &sighting.data) else {
                continue;
            };
            let bridge_of = |m: &Pubkey| self.bridge_mints.iter().any(|(b, _)| b == m);
            let (token, bridge) = if a == self.settlement {
                (b, None)
            } else if b == self.settlement {
                (a, None)
            } else if bridge_of(&a) && !bridge_of(&b) {
                (b, Some(a))
            } else if bridge_of(&b) && !bridge_of(&a) {
                (a, Some(b))
            } else {
                continue;
            };
            // A bridge token cycles through its bridge pool, not as a token.
            if bridge_of(&token) {
                continue;
            }
            let address = Pubkey::new_from_array(sighting.address);
            if let Some(watched) = self
                .list
                .write()
                .expect("watch list never poisoned")
                .tokens
                .get_mut(&token)
            {
                watched.last_seen = now;
                watched.sightings = watched.sightings.saturating_add(1);
            }
            if self.candidates.len() >= CANDIDATES_MAX && !self.candidates.contains_key(&token) {
                let oldest = self
                    .candidates
                    .iter()
                    .min_by_key(|(_, c)| c.last_seen)
                    .map(|(token, _)| *token)
                    .expect("a full map has an oldest");
                self.candidates.remove(&oldest);
            }
            let candidate = self.candidates.entry(token).or_insert_with(|| Candidate {
                pools: HashMap::new(),
                bridged: HashMap::new(),
                sightings: 0,
                last_seen: now,
                refused: None,
            });
            candidate.last_seen = now;
            candidate.sightings = candidate.sightings.saturating_add(1);
            match bridge {
                None if candidate.pools.len() < CANDIDATE_POOLS_MAX => {
                    candidate.pools.insert(address, program);
                }
                Some(bridge) if candidate.bridged.len() < CANDIDATE_POOLS_MAX => {
                    candidate.bridged.insert(address, (program, bridge));
                }
                _ => {}
            }
            assert!(candidate.pools.len() <= CANDIDATE_POOLS_MAX);
            assert!(candidate.bridged.len() <= CANDIDATE_POOLS_MAX);
        }
        assert!(self.candidates.len() <= CANDIDATES_MAX);
    }

    /// The tokens worth judging now, at most [`JUDGED_PER_PASS_MAX`]: not
    /// watched, with two pools of which one may close a cycle (every venue
    /// opens one), and not refused recently with no new pool since.
    pub fn due(&self, now: Instant) -> Vec<Pubkey> {
        let list = self.list.read().expect("watch list never poisoned");
        let mut due: Vec<(&Pubkey, &Candidate)> = self
            .candidates
            .iter()
            .filter(|(token, _)| !list.tokens.contains_key(*token))
            .filter(|(_, c)| c.pools.len() >= 2 && c.pools.values().any(|p| may_close(*p)))
            .filter(|(_, c)| match c.refused {
                Some((at, pools)) => {
                    c.pools.len() + c.bridged.len() > pools
                        || now.duration_since(at) >= REJUDGE_AFTER
                }
                None => true,
            })
            .collect();
        let full = list.tokens.len() >= self.spec.tokens_max as usize;
        let displaceable = evictable(&list, now).map(|t| t.sightings);
        due.retain(|(_, c)| !full || displaceable.is_some_and(|least| c.sightings > least));
        due.sort_by_key(|(_, c)| std::cmp::Reverse(c.sightings));
        due.into_iter()
            .take(JUDGED_PER_PASS_MAX)
            .map(|(token, _)| *token)
            .collect()
    }

    /// Judge `token` against the node: watched if its mint and at least
    /// two of its pools (one opening, one closing) pass, refused otherwise.
    /// Returns why it was refused.
    pub async fn judge(
        &mut self,
        chain: &dyn ChainClient,
        token: Pubkey,
        now: Instant,
    ) -> Result<(), String> {
        let Some(candidate) = self.candidates.get(&token).cloned() else {
            return Err("no longer a candidate".into());
        };
        let verdict = self.judged(chain, token, &candidate).await;
        match verdict {
            Ok((pools, bridged, transfer_fee)) => {
                self.promote(token, pools, bridged, transfer_fee, now)?;
                Ok(())
            }
            Err(reason) => {
                if let Some(c) = self.candidates.get_mut(&token) {
                    c.refused = Some((now, candidate.pools.len() + candidate.bridged.len()));
                }
                Err(reason)
            }
        }
    }

    async fn judged(
        &self,
        chain: &dyn ChainClient,
        token: Pubkey,
        candidate: &Candidate,
    ) -> Result<(Vec<Pool>, Vec<Pool>, bool), String> {
        let transfer_fee = plain_unfreezable(chain, &token).await?;
        let mut passed = Vec::new();
        let mut reasons = Vec::new();
        for (address, program) in &candidate.pools {
            if passed.len() == self.spec.pools_per_token_max as usize {
                break;
            }
            if transfer_fee && !quotes_transfer_fees(*program) {
                reasons.push(format!(
                    "{address}: {} doesn't quote the mint's transfer fee",
                    venue(*program)
                ));
                continue;
            }
            let instrument = MarketRef {
                venue: venue(*program).into(),
                kind: MarketKind::Amm,
                symbol: address.to_string(),
            };
            match self.deep(chain, &instrument).await {
                Ok(pool) => passed.push(pool),
                Err(reason) => reasons.push(format!("{instrument}: {reason}")),
            }
        }
        let mut bridged = Vec::new();
        for (address, (program, bridge)) in &candidate.bridged {
            if bridged.len() == self.spec.pools_per_token_max as usize {
                break;
            }
            if transfer_fee && !quotes_transfer_fees(*program) {
                continue;
            }
            let instrument = MarketRef {
                venue: venue(*program).into(),
                kind: MarketKind::Amm,
                symbol: address.to_string(),
            };
            match self.deep_bridged(chain, &instrument, bridge).await {
                Ok(pool) => bridged.push(pool),
                Err(reason) => reasons.push(format!("{instrument}: {reason}")),
            }
        }
        // Every venue opens a cycle (with an exact input where it can't buy
        // an exact output); one must close it.
        let closing = passed
            .iter()
            .any(|p| cycle::closes(p.program, p.base.mint == self.settlement));
        let two_pools = passed.len() >= 2 && closing;
        let three_pools = self.three_pool_shape(&token, &passed, &bridged);
        if two_pools || three_pools {
            Ok((passed, bridged, transfer_fee))
        } else {
            Err(format!(
                "{} of {} pools and {} of {} bridged pools pass, closing {closing}; {}",
                passed.len(),
                candidate.pools.len(),
                bridged.len(),
                candidate.bridged.len(),
                reasons.join("; ")
            ))
        }
    }

    /// The pool `instrument` names, if it reads, quotes, and loses at most
    /// the spec's bound buying the depth probe and selling it back.
    async fn deep(&self, chain: &dyn ChainClient, instrument: &MarketRef) -> Result<Pool, String> {
        let pool = Pool::read(chain, instrument)
            .await
            .map_err(|e| e.to_string())?;
        let state = State::read(chain, &pool).await.map_err(|e| e.to_string())?;
        let settlement_is_base = pool.base.mint == self.settlement;
        let (buy, sell) = if settlement_is_base {
            (Direction::BaseIn, Direction::QuoteIn)
        } else {
            (Direction::QuoteIn, Direction::BaseIn)
        };
        let probe = self.spec.depth_probe_lamports;
        let bought = state.quote(&pool.address, buy, Mode::ExactIn, probe)?;
        let sold = state.quote(&pool.address, sell, Mode::ExactIn, bought.amount_out)?;
        let loss_bps =
            u128::from(probe.saturating_sub(sold.amount_out)) * 10_000 / u128::from(probe);
        if loss_bps > u128::from(self.spec.round_trip_loss_bps_max) {
            return Err(format!("the probe loses {loss_bps} bps round trip"));
        }
        Ok(pool)
    }

    /// Whether `token`'s settlement pools `direct` and bridged pools
    /// `bridged` make a three-pool cycle either way round: settlement into
    /// the token, the token into a bridge, the bridge back (every hop after
    /// the first filling its exact input), or the reverse.
    fn three_pool_shape(&self, token: &Pubkey, direct: &[Pool], bridged: &[Pool]) -> bool {
        bridged.iter().any(|b| {
            let bridge = if b.base.mint == *token {
                b.quote.mint
            } else {
                b.base.mint
            };
            let Some(bridge_pool) = self.bridge_pool(&bridge) else {
                return false;
            };
            let forward = !direct.is_empty()
                && cycle::fills_exact_in(b.program, b.base.mint == *token)
                && cycle::fills_exact_in(bridge_pool.program, bridge_pool.base.mint == bridge);
            let reverse = cycle::fills_exact_in(b.program, b.base.mint == bridge)
                && direct
                    .iter()
                    .any(|p| cycle::closes(p.program, p.base.mint == self.settlement));
            forward || reverse
        })
    }

    /// The bridged pool `instrument` names, if it reads, quotes, and loses
    /// at most the spec's bound buying the token with the depth probe's
    /// worth of `bridge` (priced on its bridge pool) and selling it back.
    async fn deep_bridged(
        &self,
        chain: &dyn ChainClient,
        instrument: &MarketRef,
        bridge: &Pubkey,
    ) -> Result<Pool, String> {
        let bridge_pool = self
            .bridge_pool(bridge)
            .ok_or("no bridge pool for its bridge token")?;
        let bridge_state = State::read(chain, bridge_pool)
            .await
            .map_err(|e| e.to_string())?;
        let into_bridge = if bridge_pool.base.mint == self.settlement {
            Direction::BaseIn
        } else {
            Direction::QuoteIn
        };
        let probe = bridge_state
            .quote(
                &bridge_pool.address,
                into_bridge,
                Mode::ExactIn,
                self.spec.depth_probe_lamports,
            )?
            .amount_out;
        let pool = Pool::read(chain, instrument)
            .await
            .map_err(|e| e.to_string())?;
        let state = State::read(chain, &pool).await.map_err(|e| e.to_string())?;
        let (buy, sell) = if pool.base.mint == *bridge {
            (Direction::BaseIn, Direction::QuoteIn)
        } else {
            (Direction::QuoteIn, Direction::BaseIn)
        };
        let bought = state.quote(&pool.address, buy, Mode::ExactIn, probe)?;
        let sold = state.quote(&pool.address, sell, Mode::ExactIn, bought.amount_out)?;
        let loss_bps =
            u128::from(probe.saturating_sub(sold.amount_out)) * 10_000 / u128::from(probe.max(1));
        if loss_bps > u128::from(self.spec.round_trip_loss_bps_max) {
            return Err(format!("the probe loses {loss_bps} bps round trip"));
        }
        Ok(pool)
    }

    /// Watch `token`'s `pools`. A full list makes room only by evicting
    /// its least busy token past [`RESIDENCY_MIN`], and only for a busier
    /// newcomer; otherwise the newcomer waits.
    fn promote(
        &mut self,
        token: Pubkey,
        pools: Vec<Pool>,
        bridged: Vec<Pool>,
        transfer_fee: bool,
        now: Instant,
    ) -> Result<(), String> {
        assert!(
            pools.len() + bridged.len() >= 2,
            "a watched token has a cycle's pools"
        );
        let sightings = self.candidates.get(&token).map_or(0, |c| c.sightings);
        let mut list = self.list.write().expect("watch list never poisoned");
        if list.tokens.len() >= self.spec.tokens_max as usize {
            let least = evictable(&list, now)
                .filter(|t| t.sightings < sightings)
                .map(|t| t.mint)
                .ok_or("the watch list is full of busier or newer tokens")?;
            unwatch(&mut list, self.watch.as_ref(), &least);
        }
        for pool in pools.iter().chain(&bridged) {
            self.watch.add(pool.address)?;
            list.pools.insert(pool.address, token);
            list.insert_states(pool);
        }
        list.tokens.insert(
            token,
            WatchedToken {
                mint: token,
                pools,
                last_seen: now,
                since: now,
                sightings,
                transfer_fee,
                bridged,
            },
        );
        assert!(list.tokens.len() <= self.spec.tokens_max as usize);
        Ok(())
    }

    /// Unwatch every token unseen for the spec's idle period. Returns how
    /// many left.
    pub fn evict_idle(&mut self, now: Instant) -> usize {
        let idle = Duration::from_secs(self.spec.idle_seconds_max);
        let mut list = self.list.write().expect("watch list never poisoned");
        let stale: Vec<Pubkey> = list
            .tokens
            .values()
            .filter(|t| now.duration_since(t.last_seen) >= idle)
            .map(|t| t.mint)
            .collect();
        for token in &stale {
            unwatch(&mut list, self.watch.as_ref(), token);
        }
        self.candidates
            .retain(|_, c| now.duration_since(c.last_seen) < idle);
        stale.len()
    }
}

/// The least busy watched token that has been watched [`RESIDENCY_MIN`].
fn evictable(list: &Watchlist, now: Instant) -> Option<&WatchedToken> {
    list.tokens
        .values()
        .filter(|t| now.duration_since(t.since) >= RESIDENCY_MIN)
        .min_by_key(|t| t.sightings)
}

fn unwatch(list: &mut Watchlist, watch: &dyn Watching, token: &Pubkey) {
    if let Some(watched) = list.tokens.remove(token) {
        for pool in watched.pools.iter().chain(&watched.bridged) {
            watch.remove(&pool.address);
            list.pools.remove(&pool.address);
            list.remove_states(pool);
        }
    }
}

/// The mint extensions a cycle's token may carry: metadata, the harmless
/// account flags, and a transfer fee (quoted by the venues that trade such
/// a mint, [`quotes_transfer_fees`]). Anything else (a hook; a permanent
/// delegate; frozen or non-transferable accounts; confidential transfers;
/// scaled amounts; an extension this list doesn't know) is refused: the
/// cycle must hold what it bought and sell it within the transaction.
const ALLOWED_EXTENSIONS: [mtx_kit::token::Extension; 6] = [
    mtx_kit::token::Extension::TransferFeeConfig,
    mtx_kit::token::Extension::MetadataPointer,
    mtx_kit::token::Extension::TokenMetadata,
    mtx_kit::token::Extension::ImmutableOwner,
    mtx_kit::token::Extension::MintCloseAuthority,
    mtx_kit::token::Extension::MemoTransfer,
];

/// Refused unless `mint` is SPL Token, or Token-2022 with only
/// [`ALLOWED_EXTENSIONS`], and has no freeze authority either way. Returns
/// whether it charges a transfer fee.
async fn plain_unfreezable(chain: &dyn ChainClient, mint: &Pubkey) -> Result<bool, String> {
    let account = chain
        .get_account(mint)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("no mint at its address")?;
    let decoded =
        mtx_kit::token::Mint::decode(&account.owner, &account.data).map_err(|e| e.to_string())?;
    if let Some(extension) = decoded
        .extensions
        .iter()
        .find(|e| !ALLOWED_EXTENSIONS.contains(e))
    {
        return Err(format!("the mint carries {extension:?}"));
    }
    let tag = account
        .data
        .get(FREEZE_AUTHORITY_TAG)
        .ok_or("a short mint")?;
    if tag != [0, 0, 0, 0] {
        return Err("the mint has a freeze authority".into());
    }
    if let Some(refusal) = decoded.swap_refusal() {
        return Err(format!("the mint is refused: {refusal}"));
    }
    Ok(decoded.transfer_fee.is_some())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use mtx_kit::chain::ChainClient as _;

    use super::*;
    use crate::venue::amm::tests::{
        dlmm_chain, make_token_2022, pumpswap_chain, transfer_fee_config,
    };

    const WSOL: Pubkey = solana_pubkey::pubkey!("So11111111111111111111111111111111111111112");

    #[derive(Default)]
    struct Recorded(Mutex<Vec<(bool, Pubkey)>>);

    impl Watching for Recorded {
        fn add(&self, address: Pubkey) -> Result<(), String> {
            self.0.lock().unwrap().push((true, address));
            Ok(())
        }
        fn remove(&self, address: &Pubkey) {
            self.0.lock().unwrap().push((false, *address));
        }
    }

    fn spec() -> ReactiveSpec {
        ReactiveSpec {
            venues: vec![],
            tokens_max: 1,
            pools_per_token_max: 4,
            depth_probe_lamports: 10_000_000,
            round_trip_loss_bps_max: 500,
            idle_seconds_max: 60,
            bid_bps_of_surplus: 500,
            bid_lamports_max: 200_000,
            bid_curve: None,
            compute_budget_bps: None,
            estimate_compute: false,
            bundle: None,
            sends_per_minute_max: 6,
            candidates_per_slot_max: 32,
            blockhash: Default::default(),
            unmodelled_triggers: Default::default(),
            trigger_reliability: Default::default(),
            bridges: Vec::new(),
            scan: None,
            evidence_only: false,
            prop_probe: None,
        }
    }

    /// The fixture PumpSwap pool, and a second pool of the same token: the
    /// same account at another address.
    async fn two_pools() -> (
        Arc<mtx_kit::chain::mock::MockChainClient>,
        Pubkey,
        [Sighting; 2],
    ) {
        let (chain, instrument) = pumpswap_chain();
        let first: Pubkey = instrument.symbol.parse().unwrap();
        let account = chain.get_account(&first).await.unwrap().unwrap();
        let second = Pubkey::new_unique();
        chain.set_account(second, account.clone());
        let decoded = pump::Pool::decode(&account.data).unwrap();
        assert_eq!(decoded.quote_mint, WSOL, "a SOL-quoted pool");
        let sighting = |address: Pubkey| Sighting {
            slot: 1,
            program: pump::PROGRAM_ID.to_bytes(),
            address: address.to_bytes(),
            data: account.data.clone(),
        };
        (
            chain,
            decoded.base_mint,
            [sighting(first), sighting(second)],
        )
    }

    #[test]
    fn programs_cover_each_venue_with_its_pool_lengths() {
        let watched = programs(&spec());
        assert_eq!(watched.len(), mtx_core::reactive::VENUES.len());
        assert!(watched.iter().all(|w| w.bytes_min <= w.bytes_max));
        let mut one = spec();
        one.venues = vec!["meteora-dlmm".into()];
        assert_eq!(programs(&one)[0].bytes_min, dlmm::LB_PAIR_BYTES);
    }

    #[tokio::test]
    async fn a_bridge_pool_is_accepted_before_any_token_is_watched() {
        let (chain, instrument) = pumpswap_chain();
        let pool = Pool::read(&*chain, &instrument).await.expect("pool");
        let discovery = Discovery::new(spec(), WSOL, Arc::new(Recorded::default()))
            .with_bridges(vec![pool.clone()])
            .expect("a pool pairing the settlement token bridges");
        let list = discovery.list();
        let list = list.read().unwrap();
        assert_eq!(list.bridges().len(), 1);
        assert_eq!(list.writer_of_state(&pool.address), Some(pool.program.id()));
    }

    #[tokio::test]
    async fn a_saved_list_comes_back_as_candidates_judged_again() {
        let (chain, token, sightings) = two_pools().await;
        let mut first = Discovery::new(spec(), WSOL, Arc::new(Recorded::default()));
        let now = Instant::now();
        first.absorb(&sightings, now);
        first.judge(&*chain, token, now).await.expect("judged deep");
        let saved = first.list().read().unwrap().saved();
        assert_eq!(saved.tokens.len(), 1);
        assert_eq!(saved.tokens[0].pools.len(), 2);
        assert_eq!(saved.tokens[0].sightings, 2);
        // Through its file form, as a restart reads it.
        let text = serde_json::to_string(&saved).unwrap();
        let saved: SavedWatchlist = serde_json::from_str(&text).unwrap();

        let mut second = Discovery::new(spec(), WSOL, Arc::new(Recorded::default()));
        assert_eq!(second.restore(&saved, now), 1);
        assert!(
            second.list().read().unwrap().is_empty(),
            "nothing watched unjudged"
        );
        assert_eq!(second.due(now), vec![token]);
        second
            .judge(&*chain, token, now)
            .await
            .expect("judged again");
        assert_eq!(second.list().read().unwrap().pools(), 2);
    }

    #[test]
    fn a_saved_entry_this_runtime_cannot_read_is_skipped() {
        let mut discovery = Discovery::new(spec(), WSOL, Arc::new(Recorded::default()));
        let pool = |venue: &str| format!("{venue}:amm:{}", Pubkey::new_unique());
        let token = |mint: String, pools: Vec<String>| SavedToken {
            mint,
            sightings: 1,
            pools,
            bridged: vec![],
        };
        let saved = SavedWatchlist {
            tokens: vec![
                token("not a key".into(), vec![pool("pump"), pool("pump")]),
                token(
                    Pubkey::new_unique().to_string(),
                    vec![pool("pump"), pool("nowhere")],
                ),
                token(Pubkey::new_unique().to_string(), vec![pool("pump")]),
            ],
        };
        assert_eq!(discovery.restore(&saved, Instant::now()), 0);
        // At most `tokens_max` (1 here), busiest first as saved.
        let two = SavedWatchlist {
            tokens: vec![
                token(
                    Pubkey::new_unique().to_string(),
                    vec![pool("pump"), pool("pump")],
                ),
                token(
                    Pubkey::new_unique().to_string(),
                    vec![pool("pump"), pool("pump")],
                ),
            ],
        };
        assert_eq!(discovery.restore(&two, Instant::now()), 1);
    }

    #[tokio::test]
    async fn a_token_with_two_deep_pools_is_watched_then_evicted_when_idle() {
        let (chain, token, sightings) = two_pools().await;
        let recorded = Arc::new(Recorded::default());
        let mut discovery = Discovery::new(spec(), WSOL, recorded.clone());
        let now = Instant::now();
        discovery.absorb(&sightings[..1], now);
        assert!(discovery.due(now).is_empty(), "one pool is no cycle");
        discovery.absorb(&sightings[1..], now);
        assert_eq!(discovery.due(now), vec![token]);
        discovery
            .judge(&*chain, token, now)
            .await
            .expect("judged deep");
        let list = discovery.list();
        assert_eq!(list.read().unwrap().len(), 1);
        assert_eq!(list.read().unwrap().pools(), 2);
        let first = Pubkey::new_from_array(sightings[0].address);
        assert_eq!(list.read().unwrap().token_of(&first).unwrap().mint, token);
        assert_eq!(
            recorded
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|(add, _)| *add)
                .count(),
            2
        );
        assert!(
            discovery.due(now).is_empty(),
            "a watched token isn't judged again"
        );
        let later = now + Duration::from_secs(61);
        assert_eq!(discovery.evict_idle(later), 1);
        assert!(list.read().unwrap().is_empty());
        assert_eq!(
            recorded
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|(add, _)| !*add)
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn a_freezable_mint_or_a_thin_probe_is_refused_and_not_rejudged_soon() {
        let (chain, token, sightings) = two_pools().await;
        let mut thin = spec();
        thin.round_trip_loss_bps_max = 1;
        thin.depth_probe_lamports = 1_000_000_000_000;
        let mut discovery = Discovery::new(thin, WSOL, Arc::new(Recorded::default()));
        let now = Instant::now();
        discovery.absorb(&sightings, now);
        assert!(
            discovery.judge(&*chain, token, now).await.is_err(),
            "too thin"
        );
        assert!(discovery.due(now).is_empty(), "refused recently");
        assert_eq!(discovery.due(now + REJUDGE_AFTER), vec![token]);
        let mut mint = chain.get_account(&token).await.unwrap().unwrap();
        mint.data[46] = 1;
        chain.set_account(token, mint);
        let mut discovery = Discovery::new(spec(), WSOL, Arc::new(Recorded::default()));
        discovery.absorb(&sightings, now);
        let refused = discovery.judge(&*chain, token, now).await.unwrap_err();
        assert!(refused.contains("freeze authority"), "{refused}");
    }

    fn token(mint: Pubkey) -> crate::venue::amm::Token {
        crate::venue::amm::Token {
            mint,
            token_program: mtx_kit::token::TOKEN_PROGRAM_ID,
            vault: Pubkey::new_unique(),
            asset: mtx_core::Asset::new(mint.to_string(), "T".to_string(), 6).unwrap(),
        }
    }

    #[test]
    fn a_full_list_makes_room_only_for_a_busier_token_past_its_residency() {
        let mut discovery = Discovery::new(spec(), WSOL, Arc::new(Recorded::default()));
        let now = Instant::now();
        let pool = |seed: u8| Pool {
            instrument: MarketRef {
                venue: "pump".into(),
                kind: MarketKind::Amm,
                symbol: String::new(),
            },
            address: Pubkey::new_from_array([seed; 32]),
            program: Program::PumpSwap,
            base: token(Pubkey::new_unique()),
            quote: token(WSOL),
        };
        let (a, b) = (Pubkey::new_unique(), Pubkey::new_unique());
        discovery
            .promote(a, vec![pool(1), pool(2)], vec![], false, now)
            .unwrap();
        let busy = |discovery: &mut Discovery, token: Pubkey, sightings: u64| {
            discovery.candidates.insert(
                token,
                Candidate {
                    pools: HashMap::new(),
                    bridged: HashMap::new(),
                    sightings,
                    last_seen: now,
                    refused: None,
                },
            );
        };
        busy(&mut discovery, b, 5);
        assert!(
            discovery
                .promote(
                    b,
                    vec![pool(3), pool(4)],
                    vec![],
                    false,
                    now + Duration::from_secs(1)
                )
                .is_err(),
            "a newcomer waits while the watched token is within its residency"
        );
        let later = now + RESIDENCY_MIN;
        discovery
            .promote(b, vec![pool(3), pool(4)], vec![], false, later)
            .unwrap();
        let c = Pubkey::new_unique();
        busy(&mut discovery, c, 1);
        assert!(
            discovery
                .promote(
                    c,
                    vec![pool(5), pool(6)],
                    vec![],
                    false,
                    later + RESIDENCY_MIN
                )
                .is_err(),
            "a quieter newcomer never displaces a busier token"
        );
        let list = discovery.list();
        let list = list.read().unwrap();
        assert_eq!(list.len(), 1, "tokens_max is one");
        assert!(list.token_of(&Pubkey::new_from_array([3; 32])).is_some());
        assert!(list.token_of(&Pubkey::new_from_array([1; 32])).is_none());
        let unknown = Sighting {
            slot: 1,
            program: [9; 32],
            address: [9; 32],
            data: vec![0; 300],
        };
        drop(list);
        let before = discovery.candidates.len();
        discovery.absorb(&[unknown], now);
        assert_eq!(
            discovery.candidates.len(),
            before,
            "not a pool of a discovery venue"
        );
    }

    #[tokio::test]
    async fn token_2022_mints_follow_each_venues_rules() {
        // A metadata-only Token-2022 coin is watched like a classic one.
        let (chain, token, sightings) = two_pools().await;
        make_token_2022(&chain, &token, &[(18, vec![0; 64])]).await;
        let mut discovery = Discovery::new(spec(), WSOL, Arc::new(Recorded::default()));
        let now = Instant::now();
        discovery.absorb(&sightings, now);
        discovery
            .judge(&*chain, token, now)
            .await
            .expect("a metadata-only mint");
        let list = discovery.list();
        assert!(
            !list
                .read()
                .unwrap()
                .token_of(&Pubkey::new_from_array(sightings[0].address))
                .unwrap()
                .transfer_fee
        );
        // A transfer fee: PumpSwap doesn't quote it, so neither pool passes.
        let (chain, token, sightings) = two_pools().await;
        make_token_2022(&chain, &token, &[transfer_fee_config(100, u64::MAX)]).await;
        let mut discovery = Discovery::new(spec(), WSOL, Arc::new(Recorded::default()));
        discovery.absorb(&sightings, now);
        let refused = discovery.judge(&*chain, token, now).await.unwrap_err();
        assert!(
            refused.contains("doesn't quote the mint's transfer fee"),
            "{refused}"
        );
        // A permanent delegate is refused at the mint.
        let (chain, token, sightings) = two_pools().await;
        make_token_2022(&chain, &token, &[(12, vec![0; 32])]).await;
        let mut discovery = Discovery::new(spec(), WSOL, Arc::new(Recorded::default()));
        discovery.absorb(&sightings, now);
        let refused = discovery.judge(&*chain, token, now).await.unwrap_err();
        assert!(refused.contains("PermanentDelegate"), "{refused}");
        // A hook with a program is refused at the mint.
        let (chain, token, sightings) = two_pools().await;
        let mut hook = vec![0u8; 64];
        hook[32..].copy_from_slice(&[7; 32]);
        make_token_2022(&chain, &token, &[(14, hook)]).await;
        let mut discovery = Discovery::new(spec(), WSOL, Arc::new(Recorded::default()));
        discovery.absorb(&sightings, now);
        assert!(
            discovery.judge(&*chain, token, now).await.is_err(),
            "a hook"
        );
    }

    #[tokio::test]
    async fn a_transfer_fee_token_is_watched_on_dlmm_pairs() {
        let (chain, instrument) = dlmm_chain();
        let first: Pubkey = instrument.symbol.parse().unwrap();
        let account = chain.get_account(&first).await.unwrap().unwrap();
        let second = Pubkey::new_unique();
        chain.set_account(second, account.clone());
        let pair = dlmm::LbPair::decode(&account.data).unwrap();
        // The copy's bin arrays and bitmap extension live at its own PDAs.
        for index in dlmm::bin_arrays_around(&pair, 8) {
            let from = dlmm::ix::bin_array_address(&first, index);
            if let Some(array) = chain.get_account(&from).await.unwrap() {
                let mut copy = array.clone();
                // A bin array names its pair after the discriminator, index
                // and version (bytes 24..56): point the copy's at the copy.
                copy.data[24..56].copy_from_slice(&second.to_bytes());
                chain.set_account(dlmm::ix::bin_array_address(&second, index), copy);
            }
        }
        if let Some(extension) = chain
            .get_account(&dlmm::ix::bitmap_extension_address(&first))
            .await
            .unwrap()
        {
            chain.set_account(dlmm::ix::bitmap_extension_address(&second), extension);
        }
        // Settle in the pair's Y token; X is the cycle's token, with a fee.
        let (token, settlement) = (pair.token_x_mint, pair.token_y_mint);
        make_token_2022(&chain, &token, &[transfer_fee_config(30, u64::MAX)]).await;
        let sighting = |address: Pubkey| Sighting {
            slot: 1,
            program: dlmm::PROGRAM_ID.to_bytes(),
            address: address.to_bytes(),
            data: account.data.clone(),
        };
        let mut wide = spec();
        wide.round_trip_loss_bps_max = 10_000;
        wide.depth_probe_lamports = 1_000_000;
        let mut discovery = Discovery::new(wide, settlement, Arc::new(Recorded::default()));
        let now = Instant::now();
        discovery.absorb(&[sighting(first), sighting(second)], now);
        discovery
            .judge(&*chain, token, now)
            .await
            .expect("DLMM quotes the fee");
        let list = discovery.list();
        let list = list.read().unwrap();
        let watched = list.token_of(&first).expect("watched");
        assert!(watched.transfer_fee);
        assert_eq!(watched.pools.len(), 2);
    }
}
