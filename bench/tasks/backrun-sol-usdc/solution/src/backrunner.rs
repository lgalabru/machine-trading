//! What the backrun-sol-usdc reference does on a trigger step, and what its
//! informed bot and the ladder's rungs share with it: read both pools
//! exactly, size the SOL→USDC→SOL cycle that profits most through both
//! curves, and send it as one atomic group of two swaps whose last limit is
//! the route's least profit. How much it tips is its [`Bidding`]: the one
//! thing the reference and the informed bot do differently.
//!
//! The pools are Orca's Whirlpool and Raydium's CLMM pool, both SOL/USDC
//! (SOL has 9 decimals and USDC 6), read as feeds and quoted with the kit's
//! exact quotes, which reproduce each program's integer math. A step reads
//! twice: the pools (and the CLMM pool's bitmap extension) first, then,
//! from the tick each pool is at now, the tick arrays a quote crosses and
//! the CLMM pool's fee configuration ([`Backrun::follow`]).

use std::marker::PhantomData;

use mtx_kit::{
    Pubkey, log,
    prelude::*,
    protocols::{orca::whirlpool, raydium::clmm},
    serde_json,
};

/// The share of the profit it expects that the reference tips: what
/// mainnet's winners paid the leader at the median, of their gross (NOTES.md §1: 0% in 7 of
/// 20, about 34% in 6, 50 to 80% in 4, 93% in 3), and what the week's top
/// winner, MriyaN, bid on every win. A principle, not a fit: it knows
/// nothing of the session's searchers. It outbids every searcher in the
/// trigger's slot that pays less per unit, a tip or a priority fee, and
/// keeps two thirds of every race it wins (DESIGN.md, "Calibration").
///
/// Here, beside the search every bot of the task shares, so the ladder's
/// rungs that bid as the reference does (`fixed-clip`) can't drift from it.
pub const TIP_SHARE: f64 = 0.34;
/// Jito's least tip, in lamports: a bundle that tips less is refused.
pub const MIN_TIP_LAMPORTS: u64 = 1_000;
/// What the group's two transactions pay in base fees, in SOL: the swaps'
/// and the tip's, 5,000 lamports a signature.
pub const FEE_SOL: f64 = 0.000_01;
/// The least profit it sends for, in SOL, after the fees: below it a gap is
/// inside the fee band for any size worth the trouble.
pub const MIN_PROFIT_SOL: f64 = 0.005;
/// The share of its SOL a cycle may put in.
const WALLET_SHARE: f64 = 0.95;
/// Golden-section steps over the cycle's size: 0.618^60 of a 1,500 SOL
/// range is far under an atom.
const SEARCH_STEPS: u32 = 60;
/// The least a cycle puts in, in atoms: 0.001 SOL.
const SOL_IN_MIN_ATOMS: f64 = 1e6;
/// Tick arrays a Raydium quote may need either way: a 1,000 SOL chunk
/// crosses two or three of its 60-tick arrays.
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

/// What a trigger left to take: the best cycle, on the pools as read.
pub struct Opportunity<'a> {
    pub cycle: Cycle,
    pub pools: &'a [Pool; 2],
    /// The gap between the pools, in basis points.
    pub gap_bps: f64,
}

impl Opportunity<'_> {
    /// What the best cycle makes before tips and fees, in SOL.
    pub fn profit_sol(&self) -> f64 {
        self.cycle.profit_sol()
    }

    /// What a cycle of `sol` SOL would make on the same pools, in SOL: a
    /// rival that trades a fixed clip.
    pub fn profit_of_sol(&self, sol: f64) -> Option<f64> {
        cycle_of(self.pools, (sol * SOL_ATOMS) as u64).map(|c| c.profit_sol())
    }
}

/// How much to pay the leader for a cycle, and how big a cycle to trade:
/// a plain value, built once from the session, that the state carries.
pub trait Bidding: Copy {
    /// The bidding for `session`; `None` when the session doesn't give it
    /// what it bids by, and the bot stays out.
    fn of_session(session: &Session) -> Option<Self>;

    /// A tip, in lamports, or `None` to stay out.
    fn tip(&self, found: &Opportunity) -> Option<u64>;

    /// A fixed clip in SOL in place of the best size: the ladder's
    /// fixed-clip rung, as one mainnet bot traded 200 SOL every time.
    fn clip_sol(&self) -> Option<f64> {
        None
    }
}

mtx_kit::feeds! {
    /// What a step reads: the clock, both pools, the CLMM pool's bitmap
    /// extension and fee configuration, the tick arrays around each pool's
    /// price, and the USDC the bot holds.
    pub struct Reads, sources ReadsSources {
        clock: ChainClock,
        pools: Accounts<PoolAccount, 2>,
        extensions: Accounts<ExtensionAccount, 2>,
        configs: Accounts<ConfigAccount, 2>,
        arrays: Accounts<ArrayAccount, ARRAYS_MAX>,
        usdc: Holdings,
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

/// What the backrunner carries from the session: its pools, whose USDC it
/// spends, and how it bids.
#[derive(Debug, Clone, Copy)]
pub struct Keys<B> {
    pub pools: [PoolKey; 2],
    pub bidding: B,
}

impl<B: Bidding> Invariant for Keys<B> {
    fn holds(&self) -> bool {
        self.pools[0].address != self.pools[1].address
    }
}

/// The backrunner, bidding as `B` says: a strategy of its own.
pub struct Backrun<B>(PhantomData<B>);

impl<B> Default for Backrun<B> {
    fn default() -> Self {
        Backrun(PhantomData)
    }
}

/// The session's two pools and the USDC mint, from its venue metadata.
fn pools_of(session: &Session) -> Result<([PoolKey; 2], Address), String> {
    let venue: serde_json::Value =
        serde_json::from_str(&session.metadata).map_err(|e| e.to_string())?;
    let mut pools = Vec::with_capacity(2);
    for p in venue["pools"].as_array().into_iter().flatten() {
        let text = |name: &str| p[name].as_str().unwrap_or_default();
        let address = Address::from_base58(text("address")).map_err(|_| "a pool's address")?;
        let venue_id = session
            .venue(text("id"))
            .ok_or_else(|| format!("a pool the session doesn't list: {}", text("id")))?;
        let whirlpool = text("program") == whirlpool::PROGRAM_ID.to_string();
        pools.push(PoolKey {
            venue: venue_id,
            address,
            whirlpool,
        });
    }
    let pools: [PoolKey; 2] = pools.try_into().map_err(|found: Vec<PoolKey>| {
        format!("two pools to cycle through, not {}", found.len())
    })?;
    let usdc = venue["pools"][0]["quote_mint"]
        .as_str()
        .ok_or("the pools' quote mint")?;
    let usdc = Address::from_base58(usdc).map_err(|_| "the pools' quote mint")?;
    Ok((pools, usdc))
}

fn pubkey(address: Address) -> Pubkey {
    Pubkey::new_from_array(address.0)
}

fn address(key: Pubkey) -> Address {
    Address(key.to_bytes())
}

impl<B: Bidding> Strategy for Backrun<B> {
    type State = Option<Keys<B>>;
    type Feeds = Reads;

    /// The session's pools, from its venue metadata. A session that names
    /// fewer or more than two, or no bidding, leaves the bot out.
    fn init(&self, session: &Session) -> (Option<Keys<B>>, ReadsSources) {
        let mut sources = ReadsSources {
            clock: Source::at(Address::CLOCK),
            pools: AccountsSource::default(),
            extensions: AccountsSource::default(),
            configs: AccountsSource::default(),
            arrays: AccountsSource::default(),
            usdc: HoldingsSource {
                owner: session.authority.unwrap_or_default(),
                mint: Address::default(),
            },
        };
        let keys = match (pools_of(session), B::of_session(session)) {
            (Ok((pools, usdc)), Some(bidding)) => {
                sources.usdc.mint = usdc;
                for (index, pool) in pools.iter().enumerate() {
                    // Two places, two pools: a set within N can't fail.
                    let _ = sources.pools.set(index, Some(pool.address));
                    if !pool.whirlpool {
                        let extension = clmm::ix::bitmap_extension_address(&pubkey(pool.address));
                        let _ = sources.extensions.set(index, Some(address(extension)));
                    }
                }
                Some(Keys { pools, bidding })
            }
            (Err(why), _) => {
                log(&format!("out of the session: {why}"));
                None
            }
            (_, None) => {
                log("out of the session: no bidding for it");
                None
            }
        };
        (keys, sources)
    }

    /// After the pools are read, point at the CLMM pool's configuration and
    /// at the tick arrays a quote from each pool's tick now would cross.
    fn follow(
        &self,
        keys: &Option<Keys<B>>,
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
        keys: &Option<Keys<B>>,
        market: &Market,
        feeds: &Reads,
        sheet: &mut Sheet,
    ) -> Option<Keys<B>> {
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
fn layout<B>(keys: &Keys<B>, feeds: &Reads) -> Option<Vec<ArraySlot>> {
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
fn read_pools<B>(keys: &Keys<B>, feeds: &Reads) -> Option<[Pool; 2]> {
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

/// On a trigger step, the best cycle, tipped as the bidding says, as one
/// atomic group; nothing on any other step.
fn step<B: Bidding>(keys: &Keys<B>, market: &Market, feeds: &Reads, sheet: &mut Sheet) {
    for send in market
        .sends
        .iter()
        .filter(|s| matches!(s.source, SendSource::Line(_)))
    {
        log(&format!(
            "step {} sent at {:?}: {:?} slot {:?} tip {:?}",
            send.step, send.venue, send.state, send.slot, send.tip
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
    // The wallet's SOL, as the host reads it: lamports, so the share is
    // taken in SOL as before.
    let position_sol = market.account.position.get() as f64 / SOL_ATOMS;
    let max_in = (position_sol.max(0.0) * WALLET_SHARE * SOL_ATOMS) as u64;
    let mids = [pools[0].mid(), pools[1].mid()];
    let cheap = mids[0].min(mids[1]);
    let gap_bps = (mids[0].max(mids[1]) / cheap - 1.0) * 10_000.0;
    let sized = match keys.bidding.clip_sol() {
        Some(clip) => cycle_of(&pools, ((clip * SOL_ATOMS) as u64).min(max_in))
            .filter(|c| c.sol_out > c.sol_in),
        None => best(&pools, max_in),
    };
    let traded = format!(
        "{:?} {} lots on {:?}",
        trigger.side,
        trigger.size.get(),
        trigger.venue
    );
    let Some(cycle) = sized else {
        log(&format!(
            "step {k}: {traded}, gap {gap_bps:.1} bp: no cycle pays"
        ));
        return;
    };
    let found = Opportunity {
        cycle,
        pools: &pools,
        gap_bps,
    };
    let profit = found.profit_sol() - FEE_SOL;
    if profit < MIN_PROFIT_SOL {
        log(&format!(
            "step {k}: gap {gap_bps:.1} bp, best cycle {profit:.5} SOL: too small"
        ));
        return;
    }
    let Some(tip_lamports) = keys.bidding.tip(&found) else {
        log(&format!(
            "step {k}: gap {gap_bps:.1} bp, best cycle {profit:.5} SOL: stays out"
        ));
        return;
    };
    let tip_lamports = tip_lamports.max(MIN_TIP_LAMPORTS);
    let tip_sol = tip_lamports as f64 / SOL_ATOMS;
    if tip_sol >= profit {
        return;
    }
    let held = feeds.usdc.value.map_or(0, |held| held.amount.get());
    match send(keys, cycle, tip_lamports, held, sheet) {
        Ok(()) => log(&format!(
            "step {k} (slot {}): {traded}, gap {gap_bps:.1} bp: {:.3} SOL into pool {} then {}, profit {profit:.5} SOL, tip {tip_sol:.5}",
            market.clock.slot,
            cycle.sol_in as f64 / SOL_ATOMS,
            cycle.high,
            cycle.low,
        )),
        Err(refusal) => log(&format!("step {k}: the sheet refused the cycle: {refusal}")),
    }
}

/// The cycle as one atomic group of two swaps, a bundle with its tip: the
/// sale sells SOL for exactly the USDC it was quoted, at no more than the
/// SOL quoted, and the buy spends exactly that USDC (and the `held_atoms`
/// left from before) for at least the SOL sold, the tip and the fees back.
/// Mandate v0.3.0 allows $5 of USDC after any transaction: when the pool
/// has moved its way, the sale sells less SOL rather than leaving USDC
/// behind. The group asks for the compute units its simulation used and a
/// margin (the host's default): a bundle ranks by its bid per requested
/// unit. Limits round looser by under a tick (a billionth of a USDC):
/// the quote itself is exact, and the last limit keeps the tip and fees.
fn send<B>(
    keys: &Keys<B>,
    cycle: Cycle,
    tip_lamports: u64,
    held_atoms: u64,
    sheet: &mut Sheet,
) -> Result<(), Refusal> {
    assert!(cycle.sol_out > cycle.sol_in, "a cycle that profits");
    let (sol, usdc) = (
        cycle.sol_in as f64 / SOL_ATOMS,
        cycle.usdc as f64 / USDC_ATOMS,
    );
    let tip_sol = tip_lamports as f64 / SOL_ATOMS;
    let sell_limit = usdc * (1.0 - 1e-9) / sol;
    // The buy's worst average price is the cycle's: spending the surplus
    // too at that price still brings back the SOL sold, the tip and the
    // fees.
    let buy_limit = usdc / (sol + tip_sol + FEE_SOL);
    assert!(sell_limit > 0.0 && buy_limit > 0.0);
    let sell_ticks =
        Ticks::new((sell_limit * TICKS_PER_USDC).floor() as u64).map_err(|_| Refusal::ZeroPrice)?;
    let buy_ticks =
        Ticks::new((buy_limit * TICKS_PER_USDC).ceil() as u64).map_err(|_| Refusal::ZeroPrice)?;
    let sold = quote_atoms(cycle.usdc)?;
    let spent = quote_atoms(cycle.usdc.saturating_add(held_atoms))?;
    let tx = TxOptions {
        tip: Some(tip_lamports),
        ..TxOptions::default()
    };
    let (high, low) = (keys.pools[cycle.high].venue, keys.pools[cycle.low].venue);
    sheet.atomic(Some(tx), |route| {
        route
            .on(high)
            .swap(Side::Ask, SwapAmount::Quote(sold), sell_ticks)?;
        route
            .on(low)
            .swap(Side::Bid, SwapAmount::Quote(spent), buy_ticks)?;
        Ok(())
    })
}

/// USDC atoms as the sheet's quote atoms (a billionth of a USDC).
fn quote_atoms(usdc_atoms: u64) -> Result<QuoteAtoms, Refusal> {
    let atoms = usdc_atoms
        .checked_mul(SHEET_ATOMS_PER_USDC_ATOM)
        .ok_or(Refusal::Full)?;
    QuoteAtoms::new(atoms).map_err(|_| Refusal::Full)
}
