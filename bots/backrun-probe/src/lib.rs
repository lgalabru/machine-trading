//! A probe of `backrun-sol-usdc` (RFD 0005, task 2): on a trigger step (a
//! whale's chunk has just landed, its slot still open), it reads both pools,
//! sizes the SOL→USDC→SOL cycle that profits most on the kit's exact
//! quotes, and sends it as one atomic group of two swaps:
//!
//! 1. sell SOL into the pool that prices it higher, for at least what the
//!    quote gives;
//! 2. buy SOL back from the other with exactly that USDC, for at least the
//!    SOL sold plus the tip and a little: the route's least profit.
//!
//! It tips half the profit it expects, as a Jito bundle, so a group that
//! loses the race fails unpaid. Off trigger steps it does nothing. Its log
//! says what became of every group.
//!
//! It reads the pools as feeds: the pools, the CLMM pool's bitmap extension
//! and the clock first, then, through `follow`, the tick arrays a quote
//! from each pool's tick now crosses and the CLMM fee configuration.

use mtx_kit::{
    Pubkey, log,
    prelude::*,
    protocols::{orca::whirlpool, raydium::clmm},
    serde_json,
};

/// The share of the expected profit it tips.
const TIP_SHARE: f64 = 0.5;
/// What it keeps above the tip at least, in SOL: the group's fees.
const FEE_SOL: f64 = 0.0001;
/// The least profit it sends for, in SOL.
const MIN_PROFIT_SOL: f64 = 0.005;
/// The share of its SOL a cycle may sell.
const WALLET_SHARE: f64 = 0.95;
/// Golden-section steps over the cycle's size.
const SEARCH_STEPS: u32 = 60;
/// The least a cycle puts in, in atoms: 0.001 SOL.
const SOL_IN_MIN_ATOMS: f64 = 1e6;
/// Tick arrays a Raydium quote may need either way.
const CLMM_ARRAYS: usize = 16;
/// The tick arrays both pools may need: a Whirlpool's three each way, and
/// [`CLMM_ARRAYS`] each way for the CLMM pool.
const ARRAYS_MAX: usize = 6 + 2 * CLMM_ARRAYS;
const SOL_ATOMS: f64 = 1e9;
const USDC_ATOMS: f64 = 1e6;
/// The pools' units (`Scale::POOL`): a billionth of a token per atom of
/// the sheet, so a USDC atom (a millionth) is a thousand of them.
const SHEET_ATOMS_PER_USDC_ATOM: u64 = 1_000;
/// The pools' ticks: a billionth of a USDC a SOL.
const TICKS_PER_USDC: f64 = 1e9;

/// One pool as read on a step: what a quote through it needs.
pub enum Pool {
    Whirlpool {
        address: Pubkey,
        pool: Box<whirlpool::Whirlpool>,
        arrays: Vec<whirlpool::TickArray>,
        timestamp_s: u64,
    },
    Raydium {
        address: Pubkey,
        pool: Box<clmm::Pool>,
        config: clmm::AmmConfig,
        // Boxed: its bitmaps are kilobytes, the rest of the state isn't.
        extension: Option<Box<clmm::BitmapExtension>>,
        arrays: Vec<clmm::TickArray>,
        timestamp_s: u64,
    },
}

impl Pool {
    fn sqrt_price_x64(&self) -> u128 {
        match self {
            Pool::Whirlpool { pool, .. } => pool.sqrt_price_x64,
            Pool::Raydium { pool, .. } => pool.sqrt_price_x64,
        }
    }

    /// USDC a SOL, before fees.
    pub fn mid(&self) -> f64 {
        (self.sqrt_price_x64() as f64 / 2f64.powi(64)).powi(2) * SOL_ATOMS / USDC_ATOMS
    }

    /// Atoms out for `amount` atoms in, exactly as the program computes
    /// them: SOL in (`sells`) or USDC in. `None` when the quote can't take
    /// all of it.
    pub fn out(&self, sells: bool, amount: u64) -> Option<u64> {
        match self {
            Pool::Whirlpool {
                address,
                pool,
                arrays,
                timestamp_s,
            } => {
                let request = whirlpool::SwapRequest {
                    direction: match sells {
                        true => whirlpool::SwapDirection::AToB,
                        false => whirlpool::SwapDirection::BToA,
                    },
                    mode: whirlpool::SwapMode::ExactIn,
                    amount,
                    sqrt_price_limit_x64: 0,
                    timestamp_s: *timestamp_s,
                };
                let quote = whirlpool::quote(address, pool, arrays, None, &request).ok()?;
                (quote.amount_in == amount).then_some(quote.amount_out)
            }
            Pool::Raydium {
                address,
                pool,
                config,
                extension,
                arrays,
                timestamp_s,
            } => {
                let request = clmm::SwapRequest {
                    direction: match sells {
                        true => clmm::SwapDirection::ZeroForOne,
                        false => clmm::SwapDirection::OneForZero,
                    },
                    mode: clmm::SwapMode::ExactIn,
                    amount,
                    sqrt_price_limit_x64: 0,
                    block_timestamp_s: *timestamp_s,
                };
                let quote = clmm::quote(
                    address,
                    pool,
                    config,
                    arrays,
                    extension.as_deref(),
                    &request,
                )
                .ok()?;
                (quote.amount_in == amount).then_some(quote.amount_out)
            }
        }
    }
}

/// A cycle: `sol_in` atoms sold into pool `high`, the `usdc` atoms it gives
/// spent on pool `low`, which gives `sol_out` atoms back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cycle {
    pub high: usize,
    pub low: usize,
    pub sol_in: u64,
    pub usdc: u64,
    pub sol_out: u64,
}

impl Cycle {
    /// What it makes before tips and fees, in SOL.
    pub fn profit_sol(&self) -> f64 {
        (self.sol_out as f64 - self.sol_in as f64) / SOL_ATOMS
    }
}

/// The cycle of `sol_in` atoms through `pools`, from the dearer pool to the
/// cheaper.
pub fn cycle_of(pools: &[Pool; 2], sol_in: u64) -> Option<Cycle> {
    let (high, low) = match pools[0].mid() >= pools[1].mid() {
        true => (0, 1),
        false => (1, 0),
    };
    let usdc = pools[high].out(true, sol_in)?;
    let sol_out = pools[low].out(false, usdc)?;
    Some(Cycle {
        high,
        low,
        sol_in,
        usdc,
        sol_out,
    })
}

/// The cycle of at most `max_in` atoms that profits most, by golden-section
/// search: profit is concave in the size, as each pool's price moves
/// against the cycle while it trades. `None` when no size profits.
pub fn best(pools: &[Pool; 2], max_in: u64) -> Option<Cycle> {
    let profit = |sol_in: u64| {
        cycle_of(pools, sol_in).map_or(i128::MIN, |c| i128::from(c.sol_out) - i128::from(c.sol_in))
    };
    let ratio = (5f64.sqrt() - 1.0) / 2.0;
    let (mut lo, mut hi) = (SOL_IN_MIN_ATOMS, max_in as f64);
    if hi <= lo {
        return None;
    }
    for _ in 0..SEARCH_STEPS {
        let a = hi - ratio * (hi - lo);
        let b = lo + ratio * (hi - lo);
        if profit(a as u64) >= profit(b as u64) {
            hi = b;
        } else {
            lo = a;
        }
    }
    cycle_of(pools, ((lo + hi) / 2.0) as u64).filter(|c| c.sol_out > c.sol_in)
}

mtx_kit::feeds! {
    /// What a step reads: the clock, both pools, the CLMM pool's bitmap
    /// extension and fee configuration, and the tick arrays around each
    /// pool's price.
    pub struct Reads, sources ReadsSources {
        clock: ChainClock,
        pools: Accounts<PoolAccount, 2>,
        extensions: Accounts<ExtensionAccount, 2>,
        configs: Accounts<ConfigAccount, 2>,
        arrays: Accounts<ArrayAccount, ARRAYS_MAX>,
    }
}

/// A pool account, decoded by the program that owns it.
#[derive(Debug, Clone, PartialEq)]
pub enum PoolAccount {
    Whirlpool(Box<whirlpool::Whirlpool>),
    Raydium(Box<clmm::Pool>),
}

impl Decode for PoolAccount {
    fn decode(owner: &Address, data: &[u8]) -> Result<Self, FeedError> {
        let owner = Pubkey::new_from_array(owner.0);
        if owner == whirlpool::PROGRAM_ID {
            let pool = whirlpool::Whirlpool::decode(data).map_err(|_| FeedError::Undecodable)?;
            return Ok(PoolAccount::Whirlpool(Box::new(pool)));
        }
        if owner == clmm::PROGRAM_ID {
            let pool = clmm::Pool::decode(data).map_err(|_| FeedError::Undecodable)?;
            return Ok(PoolAccount::Raydium(Box::new(pool)));
        }
        Err(FeedError::WrongOwner)
    }
}

/// A CLMM pool's bitmap extension.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtensionAccount(pub Box<clmm::BitmapExtension>);

impl Decode for ExtensionAccount {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        let extension = clmm::BitmapExtension::decode(data).map_err(|_| FeedError::Undecodable)?;
        Ok(ExtensionAccount(Box::new(extension)))
    }
}

/// A CLMM pool's fee configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigAccount(pub clmm::AmmConfig);

impl Decode for ConfigAccount {
    fn decode(_: &Address, data: &[u8]) -> Result<Self, FeedError> {
        clmm::AmmConfig::decode(data)
            .map(ConfigAccount)
            .map_err(|_| FeedError::Undecodable)
    }
}

/// A tick array, decoded by the program that owns it.
#[derive(Debug, Clone, PartialEq)]
pub enum ArrayAccount {
    Whirlpool(Box<whirlpool::TickArray>),
    Raydium(Box<clmm::TickArray>),
}

impl Decode for ArrayAccount {
    fn decode(owner: &Address, data: &[u8]) -> Result<Self, FeedError> {
        let owner = Pubkey::new_from_array(owner.0);
        if owner == whirlpool::PROGRAM_ID {
            let array = whirlpool::TickArray::decode(data).map_err(|_| FeedError::Undecodable)?;
            return Ok(ArrayAccount::Whirlpool(Box::new(array)));
        }
        if owner == clmm::PROGRAM_ID {
            let array = clmm::TickArray::decode(data).map_err(|_| FeedError::Undecodable)?;
            return Ok(ArrayAccount::Raydium(Box::new(array)));
        }
        Err(FeedError::WrongOwner)
    }
}

/// One of the session's two pools: where the sheet sends to it, where it
/// is, and whose program runs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolKey {
    pub venue: VenueId,
    pub address: Address,
    pub whirlpool: bool,
}

/// The session's two pools.
#[derive(Debug, Clone, Copy)]
pub struct Keys {
    pub pools: [PoolKey; 2],
}

impl Invariant for Keys {
    fn holds(&self) -> bool {
        self.pools[0].address != self.pools[1].address
    }
}

/// The probe.
#[derive(Default)]
pub struct Probe;

/// The session's two pools, from its venue metadata, and its lookup table
/// for the log.
fn pools_of(session: &Session) -> Result<[PoolKey; 2], String> {
    let venue: serde_json::Value =
        serde_json::from_str(&session.metadata).map_err(|e| e.to_string())?;
    let mut pools = Vec::with_capacity(2);
    let mut ids = Vec::with_capacity(2);
    for p in venue["pools"].as_array().into_iter().flatten() {
        let text = |name: &str| p[name].as_str().unwrap_or_default();
        let address = Address::from_base58(text("address")).map_err(|_| "a pool's address")?;
        let venue_id = session
            .venue(text("id"))
            .ok_or_else(|| format!("a pool the session doesn't list: {}", text("id")))?;
        pools.push(PoolKey {
            venue: venue_id,
            address,
            whirlpool: text("program") == whirlpool::PROGRAM_ID.to_string(),
        });
        ids.push(text("id").to_string());
    }
    let pools: [PoolKey; 2] = pools.try_into().map_err(|found: Vec<PoolKey>| {
        format!("two pools to cycle through, not {}", found.len())
    })?;
    log(&format!(
        "pools {}, lookup table {}",
        ids.join(", "),
        venue["lookup_table"]
    ));
    Ok(pools)
}

fn pubkey(address: Address) -> Pubkey {
    Pubkey::new_from_array(address.0)
}

fn address(key: Pubkey) -> Address {
    Address(key.to_bytes())
}

impl Strategy for Probe {
    type State = Option<Keys>;
    type Feeds = Reads;

    /// The session's pools, from its venue metadata; a session that names
    /// fewer or more than two leaves the probe out.
    fn init(&self, session: &Session) -> (Option<Keys>, ReadsSources) {
        let mut sources = ReadsSources {
            clock: Source::at(Address::CLOCK),
            pools: AccountsSource::default(),
            extensions: AccountsSource::default(),
            configs: AccountsSource::default(),
            arrays: AccountsSource::default(),
        };
        let keys = match pools_of(session) {
            Ok(pools) => {
                for (index, pool) in pools.iter().enumerate() {
                    // Two places, two pools: a set within N can't fail.
                    let _ = sources.pools.set(index, Some(pool.address));
                    if !pool.whirlpool {
                        let extension = clmm::ix::bitmap_extension_address(&pubkey(pool.address));
                        let _ = sources.extensions.set(index, Some(address(extension)));
                    }
                }
                Some(Keys { pools })
            }
            Err(why) => {
                log(&format!("out of the session: {why}"));
                None
            }
        };
        (keys, sources)
    }

    /// After the pools are read, point at the CLMM pool's configuration and
    /// at the tick arrays a quote from each pool's tick now would cross.
    fn follow(
        &self,
        keys: &Option<Keys>,
        _: &Market,
        feeds: &Reads,
        sources: &mut ReadsSources,
    ) -> bool {
        let Some(keys) = keys else { return false };
        let before = *sources;
        for (index, config) in configs_of(feeds).iter().enumerate() {
            let _ = sources.configs.set(index, *config);
        }
        let layout = layout(keys, feeds).unwrap_or_default();
        for index in 0..ARRAYS_MAX {
            let at = layout.get(index).map(|slot| address(slot.address));
            let _ = sources.arrays.set(index, at);
        }
        *sources != before
    }

    fn decide(
        &self,
        keys: &Option<Keys>,
        market: &Market,
        feeds: &Reads,
        sheet: &mut Sheet,
    ) -> Option<Keys> {
        let keys = (*keys)?;
        step(&keys, market, feeds, sheet);
        Some(keys)
    }
}

/// Each CLMM pool's fee configuration's address, from the pool as read:
/// the account's owner says which program's pool it is.
fn configs_of(feeds: &Reads) -> [Option<Address>; 2] {
    let mut configs = [None; 2];
    let Ok(pools) = &feeds.pools.value else {
        return configs;
    };
    for (index, config) in configs.iter_mut().enumerate() {
        if let Some(Ok(PoolAccount::Raydium(pool))) = pools.get(index) {
            *config = Some(address(pool.amm_config));
        }
    }
    configs
}

/// One tick array a quote may need: its pool, where it starts, and where
/// it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArraySlot {
    pool: usize,
    start: i32,
    address: Pubkey,
}

/// The tick arrays a quote from each pool's tick as read may cross, both
/// ways, each once, in the pools' order: what `follow` points the arrays
/// feed at, and what `decide` reads them by. Both see the same reads, so
/// they agree.
/// `None` when a pool isn't read or a CLMM pool's bitmap can't be walked.
fn layout(keys: &Keys, feeds: &Reads) -> Option<Vec<ArraySlot>> {
    let mut slots: Vec<ArraySlot> = Vec::with_capacity(ARRAYS_MAX);
    let pools = feeds.pools.value.as_ref().ok()?;
    for (index, key) in keys.pools.iter().enumerate() {
        let address = pubkey(key.address);
        let mut push = |start: i32, at: Pubkey| {
            let slot = ArraySlot {
                pool: index,
                start,
                address: at,
            };
            if !slots.contains(&slot) && slots.len() < ARRAYS_MAX {
                slots.push(slot);
            }
        };
        match pools.get(index) {
            Some(Ok(PoolAccount::Whirlpool(pool))) => {
                for direction in [
                    whirlpool::SwapDirection::AToB,
                    whirlpool::SwapDirection::BToA,
                ] {
                    for (start, at) in whirlpool::tick_array_addresses(&address, pool, direction) {
                        push(start, at);
                    }
                }
            }
            Some(Ok(PoolAccount::Raydium(pool))) => {
                let extension = extension_of(feeds, index);
                for direction in [
                    clmm::SwapDirection::ZeroForOne,
                    clmm::SwapDirection::OneForZero,
                ] {
                    let starts =
                        clmm::tick_arrays_in_direction(pool, extension, direction, CLMM_ARRAYS)
                            .ok()?;
                    for start in starts {
                        push(start, clmm::ix::tick_array_address(&address, start));
                    }
                }
            }
            _ => return None,
        }
    }
    Some(slots)
}

/// A CLMM pool's bitmap extension, if it has one: an account that exists
/// but doesn't decode leaves the pool unread ([`read_pools`]).
fn extension_of(feeds: &Reads, index: usize) -> Option<&clmm::BitmapExtension> {
    match feeds.extensions.value.as_ref().ok()?.get(index)? {
        Ok(ExtensionAccount(extension)) => Some(extension),
        Err(_) => None,
    }
}

/// Both pools as read this step, with what a quote through each needs;
/// `None` when one can't be read.
fn read_pools(keys: &Keys, feeds: &Reads) -> Option<[Pool; 2]> {
    let timestamp_s = u64::try_from(feeds.clock.value.as_ref().ok()?.unix_timestamp).ok()?;
    let pools = feeds.pools.value.as_ref().ok()?;
    let arrays = feeds.arrays.value.as_ref().ok()?;
    let layout = layout(keys, feeds)?;
    let mut read: Vec<Pool> = Vec::with_capacity(2);
    for (index, key) in keys.pools.iter().enumerate() {
        let address = pubkey(key.address);
        let slots = layout
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.pool == index);
        read.push(match pools.get(index)?.as_ref().ok()? {
            PoolAccount::Whirlpool(pool) => {
                let mut found = Vec::new();
                for (place, slot) in slots {
                    found.push(match arrays.get(place)? {
                        Ok(ArrayAccount::Whirlpool(array)) => (**array).clone(),
                        // No account: an array no one has written to yet.
                        Err(FeedError::Missing) => {
                            whirlpool::TickArray::uninitialized(address, slot.start)
                        }
                        _ => return None,
                    });
                }
                Pool::Whirlpool {
                    address,
                    pool: pool.clone(),
                    arrays: found,
                    timestamp_s,
                }
            }
            PoolAccount::Raydium(pool) => {
                let config = match configs_read(feeds, index)? {
                    Ok(ConfigAccount(config)) => *config,
                    Err(_) => return None,
                };
                let mut found = Vec::new();
                for (place, _) in slots {
                    match arrays.get(place)? {
                        Ok(ArrayAccount::Raydium(array)) => found.push((**array).clone()),
                        // An array the bitmap lists but no account holds
                        // is skipped, as the quote reads the bitmap too.
                        Err(FeedError::Missing) => {}
                        _ => return None,
                    }
                }
                let extension_read = feeds.extensions.value.as_ref().ok()?.get(index)?;
                if matches!(extension_read, Err(error) if *error != FeedError::Missing) {
                    return None;
                }
                let extension = extension_of(feeds, index).map(|e| Box::new(e.clone()));
                Pool::Raydium {
                    address,
                    pool: pool.clone(),
                    config,
                    extension,
                    arrays: found,
                    timestamp_s,
                }
            }
        });
    }
    read.try_into().ok()
}

fn configs_read(feeds: &Reads, index: usize) -> Option<&Result<ConfigAccount, FeedError>> {
    feeds.configs.value.as_ref().ok()?.get(index)
}

/// On a trigger step, the best cycle, tipped half its profit, as one
/// atomic group; nothing on any other step.
fn step(keys: &Keys, market: &Market, feeds: &Reads, sheet: &mut Sheet) {
    for send in market.sends.iter() {
        log(&format!(
            "step {} sent: {:?} at {:?}: {:?} slot {:?} fee {:?} tip {:?}",
            send.step, send.source, send.venue, send.state, send.slot, send.fee, send.tip
        ));
    }
    let Some(trigger) = &market.trigger else {
        return;
    };
    let k = market.clock.step;
    let Some(pools) = read_pools(keys, feeds) else {
        log(&format!("step {k}: couldn't read the pools"));
        return;
    };
    // The wallet's SOL, as the host reads it, in lamports.
    let held = market.account.position.get() as f64 / SOL_ATOMS;
    let max_in = (held * WALLET_SHARE * SOL_ATOMS) as u64;
    let gap_bps =
        (pools[0].mid().max(pools[1].mid()) / pools[0].mid().min(pools[1].mid()) - 1.0) * 10_000.0;
    let traded = format!(
        "trigger at slot {} ({:?} {} lots on {:?})",
        trigger.slot,
        trigger.side,
        trigger.size.get(),
        trigger.venue
    );
    let Some(cycle) = best(&pools, max_in) else {
        log(&format!(
            "step {k}: {traded}, gap {gap_bps:.1} bp: no cycle pays"
        ));
        return;
    };
    let profit = (cycle.sol_out - cycle.sol_in) as f64 / SOL_ATOMS;
    if profit < MIN_PROFIT_SOL {
        log(&format!(
            "step {k}: gap {gap_bps:.1} bp, best cycle {profit:.5} SOL: too small"
        ));
        return;
    }
    let tip_sol = profit * TIP_SHARE;
    let (sol, usdc) = (
        cycle.sol_in as f64 / SOL_ATOMS,
        cycle.usdc as f64 / USDC_ATOMS,
    );
    log(&format!(
        "step {k} (slot {}): {traded}, gap {gap_bps:.1} bp: cycle {sol:.4} SOL -> {usdc:.2} USDC -> {:.4} SOL on pool {} then {}, profit {profit:.5} SOL, tip {tip_sol:.5}",
        market.clock.slot,
        cycle.sol_out as f64 / SOL_ATOMS,
        cycle.high,
        cycle.low,
    ));
    if let Err(refusal) = send(keys, cycle, tip_sol, sheet) {
        log(&format!("step {k}: the sheet refused the cycle: {refusal}"));
    }
}

/// The cycle's two swaps. The sale gives exactly the USDC the buy spends,
/// for at most the SOL quoted (mandate v0.3.0 allows $5 of USDC after any
/// transaction: a better price sells less SOL rather than leaving USDC
/// behind); the buy must give back the SOL sold, the tip and the fees.
/// Limits round looser by under a tick (a billionth of a USDC).
///
/// Built with `split` (`just backrun-smoke`'s check of mandate v0.3.0's
/// rule 11), the buy goes as a transaction of its own in the same step:
/// between the two the wallet holds the sale's USDC, and the rule breaks.
fn send(keys: &Keys, cycle: Cycle, tip_sol: f64, sheet: &mut Sheet) -> Result<(), Refusal> {
    let (sol, usdc) = (
        cycle.sol_in as f64 / SOL_ATOMS,
        cycle.usdc as f64 / USDC_ATOMS,
    );
    let sell_limit = usdc * (1.0 - 1e-9) / sol;
    let buy_limit = usdc / (sol + tip_sol + FEE_SOL);
    let sell_ticks =
        Ticks::new((sell_limit * TICKS_PER_USDC).floor() as u64).map_err(|_| Refusal::ZeroPrice)?;
    let buy_ticks =
        Ticks::new((buy_limit * TICKS_PER_USDC).ceil() as u64).map_err(|_| Refusal::ZeroPrice)?;
    let atoms = cycle
        .usdc
        .checked_mul(SHEET_ATOMS_PER_USDC_ATOM)
        .and_then(|atoms| QuoteAtoms::new(atoms).ok())
        .ok_or(Refusal::Full)?;
    let tx = TxOptions {
        tip: Some((tip_sol * SOL_ATOMS) as u64),
        ..TxOptions::default()
    };
    let (high, low) = (keys.pools[cycle.high].venue, keys.pools[cycle.low].venue);
    if cfg!(feature = "split") {
        sheet.atomic(Some(tx), |route| {
            route
                .on(high)
                .swap(Side::Ask, SwapAmount::Quote(atoms), sell_ticks)
                .map(drop)
        })?;
        return sheet
            .on(low)
            .tx(tx)
            .swap(Side::Bid, SwapAmount::Quote(atoms), buy_ticks)
            .map(drop);
    }
    sheet.atomic(Some(tx), |route| {
        route
            .on(high)
            .swap(Side::Ask, SwapAmount::Quote(atoms), sell_ticks)?;
        route
            .on(low)
            .swap(Side::Bid, SwapAmount::Quote(atoms), buy_ticks)?;
        Ok(())
    })
}

mtx_kit::export!(Probe);
