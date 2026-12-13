//! What the backrun-thin-pools reference does on a trigger step, and what
//! its informed bot and the ladder's rungs share with it: read every pool
//! of the session exactly, list the cycles from SOL back to SOL through the
//! graph of pools, skip those whose fees eat the gap, size the rest on the
//! chained exact quotes, and send the best as one atomic group of swaps
//! whose last limit is the route's least profit. How many legs it looks at
//! and how much it tips are its [`Bidding`]: the reference looks at two and
//! three, the informed bot at up to four.
//!
//! The pools are Orca Whirlpools and Raydium CLMM pools, read as feeds and
//! quoted with the kit's exact quotes, which reproduce each program's
//! integer math. Each token's decimals come from its mint. A step reads
//! twice: the pools, their bitmap extensions and the mints first; then,
//! from the tick each pool is at now, the tick arrays a quote crosses, the
//! CLMM pools' fee configurations and the bot's token accounts
//! ([`Backrun::follow`]).

use std::marker::PhantomData;

use mtx_kit::{
    Pubkey, log,
    prelude::*,
    protocols::{orca::whirlpool, raydium::clmm},
    serde_json,
    token::associated_token_address,
};

/// Jito's least tip, in lamports: a bundle that tips less is refused.
pub const MIN_TIP_LAMPORTS: u64 = 1_000;
/// What the group's two transactions pay in base fees, in SOL: the swaps'
/// and the tip's, 5,000 lamports a signature.
pub const FEE_SOL: f64 = 0.000_01;
/// The least profit it sends for, in SOL, after the fees: about 14 cents,
/// a sliver of a thin pool's backrun (the research's detector fired above
/// 0.01 SOL; the searchers' least is 0.002 to 0.02).
pub const MIN_PROFIT_SOL: f64 = 0.002;
/// The most legs a cycle has: the research's detector enumerated up to 4.
pub const LEGS_MAX: usize = 4;
/// The most pools a session lists (the grader's `POOLS_MAX`), and the most
/// cycles their graph holds.
const POOLS_MAX: usize = 12;
const CYCLES_MAX: usize = 4_096;
/// The most tokens the pools trade: two a pool.
const TOKENS_MAX: usize = 2 * POOLS_MAX;
/// The share of its SOL a cycle may put in.
const WALLET_SHARE: f64 = 0.95;
/// Golden-section steps over the cycle's size: 0.618^60 of a 500 SOL range
/// is far under an atom.
const SEARCH_STEPS: u32 = 60;
/// The least a cycle puts in, in atoms: 0.001 SOL.
const SOL_IN_MIN_ATOMS: f64 = 1e6;
/// Tick arrays a Raydium quote may need either way: a 5,000 bp move on a
/// thin pool crosses a few of them.
const CLMM_ARRAYS: usize = 16;
/// The tick arrays every pool may need, within a read round's 300 accounts
/// (`READ_ACCOUNTS_MAX`) beside the clock, the pools, their extensions and
/// configurations, the mints and the token accounts (85 at most).
const ARRAYS_MAX: usize = 210;
/// How much less than its quote each leg but the last may give: none, to
/// the last part in a billion. A leg spends exactly what the one before it
/// was quoted to give.
const LEG_SLACK: f64 = 1e-9;
/// Significant digits a limit price keeps.
const LIMIT_DIGITS: i32 = 12;
const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
/// The pools' units (`Scale::POOL`): a billionth of a token per lot and per
/// atom, a billionth of the quote token per tick.
const POOL_DECIMALS: u8 = 9;
const TICKS_PER_QUOTE: f64 = 1e9;

/// Which way a leg goes through its pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// Pays the base, receives the quote: a sale.
    BaseIn,
    /// Pays the quote, receives the base: a buy.
    QuoteIn,
}

/// One pool's state as read on a step: what a quote through it needs.
pub enum State {
    Whirlpool {
        pool: Box<whirlpool::Whirlpool>,
        arrays: Vec<whirlpool::TickArray>,
    },
    Raydium {
        pool: Box<clmm::Pool>,
        config: clmm::AmmConfig,
        // Boxed: its bitmaps are kilobytes, the rest of the state isn't.
        extension: Option<Box<clmm::BitmapExtension>>,
        arrays: Vec<clmm::TickArray>,
    },
}

/// One pool of the session: where the sheet sends to it, its address,
/// tokens and fee, and its state on this step.
pub struct Pool {
    pub venue: VenueId,
    pub address: Pubkey,
    pub base: Pubkey,
    pub quote: Pubkey,
    pub base_decimals: u8,
    pub quote_decimals: u8,
    pub state: State,
    pub timestamp_s: u64,
}

impl Pool {
    fn sqrt_price_x64(&self) -> u128 {
        match &self.state {
            State::Whirlpool { pool, .. } => pool.sqrt_price_x64,
            State::Raydium { pool, .. } => pool.sqrt_price_x64,
        }
    }

    /// Quote units a base unit, before fees.
    pub fn mid(&self) -> f64 {
        let decimals = i32::from(self.base_decimals) - i32::from(self.quote_decimals);
        (self.sqrt_price_x64() as f64 / 2f64.powi(64)).powi(2) * 10f64.powi(decimals)
    }

    /// The fee, a fraction of what goes in.
    pub fn fee(&self) -> f64 {
        let millionths = match &self.state {
            State::Whirlpool { pool, .. } => u32::from(pool.fee_rate),
            State::Raydium { config, .. } => config.trade_fee_rate,
        };
        f64::from(millionths) / 1e6
    }

    /// The token a leg pays, and the one it receives.
    pub fn tokens(&self, way: Way) -> (Pubkey, Pubkey) {
        match way {
            Way::BaseIn => (self.base, self.quote),
            Way::QuoteIn => (self.quote, self.base),
        }
    }

    fn decimals(&self, token: &Pubkey) -> u8 {
        match *token == self.base {
            true => self.base_decimals,
            false => self.quote_decimals,
        }
    }

    /// Atoms out for `amount` atoms in, exactly as the program computes
    /// them. `None` when the pool can't take all of it.
    pub fn out(&self, way: Way, amount: u64) -> Option<u64> {
        match &self.state {
            State::Whirlpool { pool, arrays } => {
                let request = whirlpool::SwapRequest {
                    direction: match way {
                        Way::BaseIn => whirlpool::SwapDirection::AToB,
                        Way::QuoteIn => whirlpool::SwapDirection::BToA,
                    },
                    mode: whirlpool::SwapMode::ExactIn,
                    amount,
                    sqrt_price_limit_x64: 0,
                    timestamp_s: self.timestamp_s,
                };
                let quote = whirlpool::quote(&self.address, pool, arrays, None, &request).ok()?;
                (quote.amount_in == amount).then_some(quote.amount_out)
            }
            State::Raydium {
                pool,
                config,
                extension,
                arrays,
            } => {
                let request = clmm::SwapRequest {
                    direction: match way {
                        Way::BaseIn => clmm::SwapDirection::ZeroForOne,
                        Way::QuoteIn => clmm::SwapDirection::OneForZero,
                    },
                    mode: clmm::SwapMode::ExactIn,
                    amount,
                    sqrt_price_limit_x64: 0,
                    block_timestamp_s: self.timestamp_s,
                };
                let quote = clmm::quote(
                    &self.address,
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

/// One leg: a pool and the way through it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Leg {
    pub pool: usize,
    pub way: Way,
}

/// A cycle quoted on the pools: `amounts[i]` atoms go into leg `i`, and
/// `amounts[legs.len()]` atoms of SOL come out of the last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cycle {
    pub legs: Vec<Leg>,
    pub amounts: Vec<u64>,
}

impl Cycle {
    pub fn sol_in(&self) -> u64 {
        self.amounts[0]
    }

    pub fn sol_out(&self) -> u64 {
        *self.amounts.last().expect("a quoted cycle")
    }

    /// What it makes before tips and fees, in SOL.
    pub fn profit_sol(&self) -> f64 {
        (self.sol_out() as f64 - self.sol_in() as f64) / 1e9
    }
}

/// Every simple cycle through `sol` of two to [`LEGS_MAX`] legs: no pool
/// twice, no token but SOL twice.
pub fn cycles(pools: &[Pool], sol: &Pubkey) -> Vec<Vec<Leg>> {
    let mut out = Vec::new();
    let mut path = Vec::with_capacity(LEGS_MAX);
    extend(pools, sol, sol, &mut path, &mut out);
    assert!(out.len() <= CYCLES_MAX);
    out
}

fn extend(pools: &[Pool], sol: &Pubkey, at: &Pubkey, path: &mut Vec<Leg>, out: &mut Vec<Vec<Leg>>) {
    if path.len() == LEGS_MAX {
        return;
    }
    for (i, pool) in pools.iter().enumerate() {
        if path.iter().any(|leg| leg.pool == i) {
            continue;
        }
        for way in [Way::BaseIn, Way::QuoteIn] {
            let (pays, receives) = pool.tokens(way);
            if pays != *at {
                continue;
            }
            let leg = Leg { pool: i, way };
            if receives == *sol {
                if !path.is_empty() {
                    let mut cycle = path.clone();
                    cycle.push(leg);
                    out.push(cycle);
                }
                continue;
            }
            let visited = path
                .iter()
                .any(|l| pools[l.pool].tokens(l.way).1 == receives);
            if !visited {
                path.push(leg);
                extend(pools, sol, &receives, path, out);
                path.pop();
            }
        }
    }
}

/// The product of each leg's price after its fee: what a SOL becomes
/// through the cycle at its first atom. At most 1, no size profits.
pub fn marginal_rate(pools: &[Pool], legs: &[Leg]) -> f64 {
    legs.iter().fold(1.0, |rate, leg| {
        let pool = &pools[leg.pool];
        let price = match leg.way {
            Way::BaseIn => pool.mid(),
            Way::QuoteIn => 1.0 / pool.mid(),
        };
        rate * price * (1.0 - pool.fee())
    })
}

/// `legs` quoted for `sol_in` atoms, each leg exact in for what the one
/// before gives.
pub fn quote(pools: &[Pool], legs: &[Leg], sol_in: u64) -> Option<Cycle> {
    let mut amounts = Vec::with_capacity(legs.len() + 1);
    amounts.push(sol_in);
    let mut amount = sol_in;
    for leg in legs {
        amount = pools[leg.pool].out(leg.way, amount)?;
        amounts.push(amount);
    }
    Some(Cycle {
        legs: legs.to_vec(),
        amounts,
    })
}

/// The size of `legs` that profits most of at most `max_in` atoms, by
/// golden-section search: profit is concave in the size, as each pool's
/// price moves against the cycle while it trades. `None` when none profits.
pub fn sized(pools: &[Pool], legs: &[Leg], max_in: u64) -> Option<Cycle> {
    let profit = |sol_in: u64| {
        quote(pools, legs, sol_in).map_or(i128::MIN, |c| {
            i128::from(c.sol_out()) - i128::from(c.sol_in())
        })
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
    quote(pools, legs, ((lo + hi) / 2.0) as u64).filter(|c| c.sol_out() > c.sol_in())
}

/// The cycle of at most `max_legs` legs that profits most, of at most
/// `max_in` atoms.
pub fn best(pools: &[Pool], all: &[Vec<Leg>], max_legs: usize, max_in: u64) -> Option<Cycle> {
    assert!((2..=LEGS_MAX).contains(&max_legs));
    all.iter()
        .filter(|legs| legs.len() <= max_legs && marginal_rate(pools, legs) > 1.0)
        .filter_map(|legs| sized(pools, legs, max_in))
        .max_by_key(|c| i128::from(c.sol_out()) - i128::from(c.sol_in()))
}

/// `price` to [`LIMIT_DIGITS`] significant digits, up or down: the seat
/// reads a limit as the decimal it prints as, and a price of twenty digits
/// times an amount of ten overflows its exact comparison. The rounding is
/// a part in a hundred billion, far inside [`LEG_SLACK`]'s room on a
/// middle leg and a lamport's on the last.
fn significant(price: f64, up: bool) -> f64 {
    assert!(price.is_finite() && price > 0.0);
    let scale = 10f64.powi(LIMIT_DIGITS - 1 - price.log10().floor() as i32);
    let scaled = price * scale;
    let rounded = match up {
        true => scaled.ceil(),
        false => scaled.floor(),
    } / scale;
    assert!(rounded > 0.0);
    rounded
}

/// What a trigger left to take: the best cycle, on the pools as read.
pub struct Opportunity<'a> {
    pub cycle: Cycle,
    pub pools: &'a [Pool],
    pub cycles: &'a [Vec<Leg>],
    pub max_in: u64,
}

impl Opportunity<'_> {
    /// What the best cycle makes before tips and fees, in SOL.
    pub fn profit_sol(&self) -> f64 {
        self.cycle.profit_sol()
    }

    /// What the best cycle of at most `legs` legs makes, in SOL: what a
    /// rival that looks no deeper expects.
    pub fn profit_within(&self, legs: usize) -> Option<f64> {
        match self.cycle.legs.len() <= legs {
            true => Some(self.profit_sol()),
            false => best(self.pools, self.cycles, legs, self.max_in).map(|c| c.profit_sol()),
        }
    }
}

/// How deep a bot looks and how much it pays the leader for a cycle: a
/// plain value, built once from the session, that the state carries.
pub trait Bidding: Copy {
    /// The bidding for `session`; `None` when the session doesn't give it
    /// what it bids by, and the bot stays out.
    fn of_session(session: &Session) -> Option<Self>;

    /// The most legs a cycle of its has, 2 to [`LEGS_MAX`].
    fn max_legs(&self) -> usize;

    /// A tip, in lamports, or `None` to stay out.
    fn tip(&self, found: &Opportunity) -> Option<u64>;
}

mtx_kit::feeds! {
    /// What a step reads: the clock, every pool, the CLMM pools' bitmap
    /// extensions and fee configurations, the tokens' mints, the bot's
    /// token accounts and the tick arrays around each pool's price.
    pub struct Reads, sources ReadsSources {
        clock: ChainClock,
        pools: Accounts<PoolAccount, POOLS_MAX>,
        extensions: Accounts<ExtensionAccount, POOLS_MAX>,
        configs: Accounts<ConfigAccount, POOLS_MAX>,
        mints: Accounts<Mint, TOKENS_MAX>,
        held: Accounts<TokenBalance, TOKENS_MAX>,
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

/// A mint: its decimals, and the token program that owns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mint {
    pub decimals: u8,
    pub program: Address,
}

/// Where an SPL or Token-2022 mint keeps its decimals.
const MINT_DECIMALS_AT: usize = 44;

impl Decode for Mint {
    fn decode(owner: &Address, data: &[u8]) -> Result<Self, FeedError> {
        let decimals = *data.get(MINT_DECIMALS_AT).ok_or(FeedError::Undecodable)?;
        Ok(Mint {
            decimals,
            program: *owner,
        })
    }
}

/// One of the session's pools: where the sheet sends to it, where it is,
/// whose program runs it, and its two tokens by place in [`Keys::mints`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolKey {
    pub venue: VenueId,
    pub address: Address,
    pub whirlpool: bool,
    pub base: u8,
    pub quote: u8,
}

/// What the backrunner carries from the session: its pools, their tokens,
/// whose tokens it spends, and how it bids.
#[derive(Debug, Clone, Copy)]
pub struct Keys<B> {
    pub pools: [Option<PoolKey>; POOLS_MAX],
    pub mints: [Option<Address>; TOKENS_MAX],
    pub authority: Address,
    pub bidding: B,
}

impl<B: Bidding> Invariant for Keys<B> {
    fn holds(&self) -> bool {
        let legs = self.bidding.max_legs();
        let named = |index: u8| {
            self.mints
                .get(usize::from(index))
                .is_some_and(Option::is_some)
        };
        (2..=LEGS_MAX).contains(&legs)
            && self
                .pools
                .iter()
                .flatten()
                .all(|pool| named(pool.base) && named(pool.quote))
    }
}

impl<B> Keys<B> {
    fn listed(&self) -> impl Iterator<Item = (usize, &PoolKey)> + '_ {
        self.pools
            .iter()
            .enumerate()
            .filter_map(|(index, pool)| Some((index, pool.as_ref()?)))
    }
}

/// The backrunner, bidding as `B` says: a strategy of its own.
pub struct Backrun<B>(PhantomData<B>);

impl<B> Default for Backrun<B> {
    fn default() -> Self {
        Backrun(PhantomData)
    }
}

fn pubkey(address: Address) -> Pubkey {
    Pubkey::new_from_array(address.0)
}

fn address(key: Pubkey) -> Address {
    Address(key.to_bytes())
}

/// The place of `mint` in `mints`, added if new.
fn mint_place(mints: &mut [Option<Address>; TOKENS_MAX], mint: Address) -> Result<u8, String> {
    if let Some(place) = mints.iter().position(|m| *m == Some(mint)) {
        return Ok(place as u8);
    }
    let place = mints
        .iter()
        .position(Option::is_none)
        .ok_or("more tokens than pools hold")?;
    mints[place] = Some(mint);
    Ok(place as u8)
}

/// The session's pools, and their tokens by place.
type SessionPools = ([Option<PoolKey>; POOLS_MAX], [Option<Address>; TOKENS_MAX]);

/// The session's pools and their tokens, from its venue metadata.
fn pools_of(session: &Session) -> Result<SessionPools, String> {
    let venue: serde_json::Value =
        serde_json::from_str(&session.metadata).map_err(|e| e.to_string())?;
    let listed = venue["pools"].as_array().map_or(&[][..], Vec::as_slice);
    if !(2..=POOLS_MAX).contains(&listed.len()) {
        return Err(format!("2 to {POOLS_MAX} pools, not {}", listed.len()));
    }
    let mut pools = [None; POOLS_MAX];
    let mut mints = [None; TOKENS_MAX];
    for (slot, p) in pools.iter_mut().zip(listed) {
        let text = |name: &str| p[name].as_str().unwrap_or_default();
        let key =
            |name: &str| Address::from_base58(text(name)).map_err(|_| format!("a pool's {name}"));
        let venue_id = session
            .venue(text("id"))
            .ok_or_else(|| format!("a pool the session doesn't list: {}", text("id")))?;
        *slot = Some(PoolKey {
            venue: venue_id,
            address: key("address")?,
            whirlpool: text("program") == whirlpool::PROGRAM_ID.to_string(),
            base: mint_place(&mut mints, key("base_mint")?)?,
            quote: mint_place(&mut mints, key("quote_mint")?)?,
        });
    }
    Ok((pools, mints))
}

impl<B: Bidding> Strategy for Backrun<B> {
    type State = Option<Keys<B>>;
    type Feeds = Reads;

    /// The session's pools, from its venue metadata. A session with fewer
    /// than two or more than [`POOLS_MAX`] pools, or no bidding, leaves the
    /// bot out.
    fn init(&self, session: &Session) -> (Option<Keys<B>>, ReadsSources) {
        let mut sources = ReadsSources {
            clock: Source::at(Address::CLOCK),
            pools: AccountsSource::default(),
            extensions: AccountsSource::default(),
            configs: AccountsSource::default(),
            mints: AccountsSource::default(),
            held: AccountsSource::default(),
            arrays: AccountsSource::default(),
        };
        let keys = match (pools_of(session), B::of_session(session)) {
            (Ok((pools, mints)), Some(bidding)) => {
                let keys = Keys {
                    pools,
                    mints,
                    authority: session.authority.unwrap_or_default(),
                    bidding,
                };
                for (index, pool) in keys.listed() {
                    // Places within each source's N: a set can't fail.
                    let _ = sources.pools.set(index, Some(pool.address));
                    if !pool.whirlpool {
                        let extension = clmm::ix::bitmap_extension_address(&pubkey(pool.address));
                        let _ = sources.extensions.set(index, Some(address(extension)));
                    }
                }
                for (index, mint) in mints.iter().enumerate() {
                    let _ = sources.mints.set(index, *mint);
                }
                Some(keys)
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

    /// After the pools and mints are read, point at the CLMM pools'
    /// configurations, the bot's token accounts, and the tick arrays a
    /// quote from each pool's tick now would cross.
    fn follow(
        &self,
        keys: &Option<Keys<B>>,
        _: &Market,
        feeds: &Reads,
        sources: &mut ReadsSources,
    ) -> bool {
        let Some(keys) = keys else { return false };
        let before = *sources;
        if let Ok(pools) = &feeds.pools.value {
            for index in 0..POOLS_MAX {
                let config = match pools.get(index) {
                    Some(Ok(PoolAccount::Raydium(pool))) => Some(address(pool.amm_config)),
                    _ => None,
                };
                let _ = sources.configs.set(index, config);
            }
        }
        for (index, account) in held_accounts(keys, feeds).iter().enumerate() {
            let _ = sources.held.set(index, *account);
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

/// The bot's associated token account for each mint as read: what a leg
/// after the first spends beside what the leg before it gives.
fn held_accounts<B>(keys: &Keys<B>, feeds: &Reads) -> [Option<Address>; TOKENS_MAX] {
    let mut held = [None; TOKENS_MAX];
    let Ok(mints) = &feeds.mints.value else {
        return held;
    };
    let owner = pubkey(keys.authority);
    for (index, slot) in held.iter_mut().enumerate() {
        if let (Some(mint), Some(Ok(read))) = (keys.mints[index], mints.get(index)) {
            let account = associated_token_address(&owner, &pubkey(mint), &pubkey(read.program));
            *slot = Some(address(account));
        }
    }
    held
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
/// ways, each once, in the pools' order, at most [`ARRAYS_MAX`]: what
/// `follow` points the arrays feed at and what `decide` reads them by. Both
/// see the same reads, so they agree. `None` when a pool isn't read or a
/// CLMM pool's bitmap can't be walked.
fn layout<B>(keys: &Keys<B>, feeds: &Reads) -> Option<Vec<ArraySlot>> {
    let mut slots: Vec<ArraySlot> = Vec::with_capacity(ARRAYS_MAX);
    let pools = feeds.pools.value.as_ref().ok()?;
    for (index, key) in keys.listed() {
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
        match pools.get(index)?.as_ref().ok()? {
            PoolAccount::Whirlpool(pool) => {
                for direction in [
                    whirlpool::SwapDirection::AToB,
                    whirlpool::SwapDirection::BToA,
                ] {
                    for (start, at) in whirlpool::tick_array_addresses(&address, pool, direction) {
                        push(start, at);
                    }
                }
            }
            PoolAccount::Raydium(pool) => {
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
        }
    }
    Some(slots)
}

/// A CLMM pool's bitmap extension, if it has one and it decodes.
fn extension_of(feeds: &Reads, index: usize) -> Option<&clmm::BitmapExtension> {
    match feeds.extensions.value.as_ref().ok()?.get(index)? {
        Ok(ExtensionAccount(extension)) => Some(extension),
        Err(_) => None,
    }
}

/// Every pool as read this step, with what a quote through each needs;
/// `None` when one can't be read.
fn read_pools<B>(keys: &Keys<B>, feeds: &Reads) -> Option<Vec<Pool>> {
    let timestamp_s = u64::try_from(feeds.clock.value.as_ref().ok()?.unix_timestamp).ok()?;
    let pools = feeds.pools.value.as_ref().ok()?;
    let mints = feeds.mints.value.as_ref().ok()?;
    let layout = layout(keys, feeds)?;
    let decimals =
        |place: u8| -> Option<u8> { Some(mints.get(usize::from(place))?.as_ref().ok()?.decimals) };
    let mut read = Vec::with_capacity(POOLS_MAX);
    for (index, key) in keys.listed() {
        let state = match pools.get(index)?.as_ref().ok()? {
            PoolAccount::Whirlpool(pool) => whirlpool_state(key, pool, feeds, &layout, index)?,
            PoolAccount::Raydium(pool) => raydium_state(pool, feeds, &layout, index)?,
        };
        read.push(Pool {
            venue: key.venue,
            address: pubkey(key.address),
            base: pubkey(keys.mints[usize::from(key.base)]?),
            quote: pubkey(keys.mints[usize::from(key.quote)]?),
            base_decimals: decimals(key.base)?,
            quote_decimals: decimals(key.quote)?,
            state,
            timestamp_s,
        });
    }
    Some(read)
}

fn whirlpool_state(
    key: &PoolKey,
    pool: &whirlpool::Whirlpool,
    feeds: &Reads,
    layout: &[ArraySlot],
    index: usize,
) -> Option<State> {
    let arrays = feeds.arrays.value.as_ref().ok()?;
    let mut found = Vec::new();
    for (place, slot) in layout
        .iter()
        .enumerate()
        .filter(|(_, slot)| slot.pool == index)
    {
        found.push(match arrays.get(place)? {
            Ok(ArrayAccount::Whirlpool(array)) => (**array).clone(),
            // No account: an array no one has written to yet.
            Err(FeedError::Missing) => {
                whirlpool::TickArray::uninitialized(pubkey(key.address), slot.start)
            }
            _ => return None,
        });
    }
    Some(State::Whirlpool {
        pool: Box::new(pool.clone()),
        arrays: found,
    })
}

fn raydium_state(
    pool: &clmm::Pool,
    feeds: &Reads,
    layout: &[ArraySlot],
    index: usize,
) -> Option<State> {
    let config = match feeds.configs.value.as_ref().ok()?.get(index)? {
        Ok(ConfigAccount(config)) => *config,
        Err(_) => return None,
    };
    let extension_read = feeds.extensions.value.as_ref().ok()?.get(index)?;
    if matches!(extension_read, Err(error) if *error != FeedError::Missing) {
        return None;
    }
    let arrays = feeds.arrays.value.as_ref().ok()?;
    let mut found = Vec::new();
    for (place, _) in layout
        .iter()
        .enumerate()
        .filter(|(_, slot)| slot.pool == index)
    {
        match arrays.get(place)? {
            Ok(ArrayAccount::Raydium(array)) => found.push((**array).clone()),
            // An array the bitmap lists but no account holds is skipped.
            Err(FeedError::Missing) => {}
            _ => return None,
        }
    }
    Some(State::Raydium {
        pool: Box::new(pool.clone()),
        config,
        extension: extension_of(feeds, index).map(|e| Box::new(e.clone())),
        arrays: found,
    })
}

/// What the bot's token account holds of `token`, in atoms: what a leg
/// after the first spends beside the leg before's quote. None counts as
/// nothing, as an account that can't be read did.
fn held_atoms<B>(keys: &Keys<B>, feeds: &Reads, token: &Pubkey) -> u64 {
    let Some(place) = keys
        .mints
        .iter()
        .position(|mint| *mint == Some(address(*token)))
    else {
        return 0;
    };
    match feeds
        .held
        .value
        .as_ref()
        .ok()
        .and_then(|held| held.get(place))
    {
        Some(Ok(balance)) => balance.amount.get(),
        _ => 0,
    }
}

/// On a trigger step, the best cycle of at most the bidding's legs, tipped
/// as it says, as one atomic group; nothing on any other step.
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
    let sol = Pubkey::from_str_const(SOL_MINT);
    let all = cycles(&pools, &sol);
    // The wallet's SOL, as the host reads it: lamports, so the share is
    // taken in SOL as before.
    let position_sol = market.account.position.get() as f64 / 1e9;
    let max_in = (position_sol.max(0.0) * WALLET_SHARE * 1e9) as u64;
    let traded = format!("{:?} on {:?}", trigger.side, trigger.venue);
    let Some(cycle) = best(&pools, &all, keys.bidding.max_legs(), max_in) else {
        log(&format!("step {k}: {traded}: no cycle pays"));
        return;
    };
    let found = Opportunity {
        cycle,
        pools: &pools,
        cycles: &all,
        max_in,
    };
    let profit = found.profit_sol() - FEE_SOL;
    if profit < MIN_PROFIT_SOL {
        log(&format!("step {k}: best cycle {profit:.5} SOL: too small"));
        return;
    }
    let Some(tip_lamports) = keys.bidding.tip(&found) else {
        log(&format!("step {k}: best cycle {profit:.5} SOL: stays out"));
        return;
    };
    let tip_lamports = tip_lamports.max(MIN_TIP_LAMPORTS);
    let tip_sol = tip_lamports as f64 / 1e9;
    if tip_sol >= profit {
        return;
    }
    let route: Vec<usize> = found.cycle.legs.iter().map(|l| l.pool).collect();
    log(&format!(
        "step {k} (slot {}): {traded}: {:.4} SOL through pools {route:?}, profit {profit:.5} SOL, tip {tip_sol:.5}",
        market.clock.slot,
        found.cycle.sol_in() as f64 / 1e9,
    ));
    if let Err(refusal) = send(keys, feeds, &pools, &found.cycle, tip_lamports, sheet) {
        log(&format!("step {k}: the sheet refused the cycle: {refusal}"));
    }
}

/// A token's atoms in the pools' units on the sheet (billionths).
fn sheet_atoms(atoms: u64, decimals: u8) -> Result<u64, Refusal> {
    let shift = POOL_DECIMALS.checked_sub(decimals).ok_or(Refusal::Full)?;
    atoms
        .checked_mul(10u64.pow(u32::from(shift)))
        .ok_or(Refusal::Full)
}

/// A limit price as the pools' ticks, rounded the way that never makes it
/// tighter than the one the reference computes.
fn limit_ticks(price: f64, up: bool) -> Result<Ticks, Refusal> {
    let scaled = price * TICKS_PER_QUOTE;
    let rounded = if up { scaled.ceil() } else { scaled.floor() };
    if !(rounded >= 1.0 && rounded < u64::MAX as f64) {
        return Err(Refusal::ZeroPrice);
    }
    Ticks::new(rounded as u64).map_err(|_| Refusal::ZeroPrice)
}

/// The cycle as one atomic group of swaps, a bundle with its tip. Each leg
/// spends exactly what the one before it was quoted to give, at no less
/// than that quote; the last gives back at least the SOL put in, the tip
/// and the fees. The group asks for the compute units its simulation used
/// and a margin (the host's default): a bundle ranks by its bid per
/// requested unit.
fn send<B>(
    keys: &Keys<B>,
    feeds: &Reads,
    pools: &[Pool],
    cycle: &Cycle,
    tip_lamports: u64,
    sheet: &mut Sheet,
) -> Result<(), Refusal> {
    assert!(cycle.sol_out() > cycle.sol_in(), "a cycle that profits");
    assert_eq!(cycle.amounts.len(), cycle.legs.len() + 1);
    let tx = TxOptions {
        tip: Some(tip_lamports),
        ..TxOptions::default()
    };
    sheet.atomic(Some(tx), |route| {
        for (n, leg) in cycle.legs.iter().enumerate() {
            send_leg(keys, feeds, &pools[leg.pool], cycle, n, tip_lamports, route)?;
        }
        Ok(())
    })
}

/// Leg `n` of the cycle. A sale's limit is the least quote a base, rounded
/// down; a buy's the most, rounded up. Mandate v0.3.0 allows $5 of anything
/// but SOL after any transaction, so no leg may leave a token behind: the
/// first leg takes exactly the quoted amount of the token it buys, paying
/// at most the SOL quoted (and its slack), so a better price sells less
/// SOL; a later leg spends exactly what the leg before quoted, and whatever
/// an earlier cycle left of the token, at the same worst price.
fn send_leg<B>(
    keys: &Keys<B>,
    feeds: &Reads,
    pool: &Pool,
    cycle: &Cycle,
    n: usize,
    tip_lamports: u64,
    route: &mut Sheet,
) -> Result<(), Refusal> {
    let leg = cycle.legs[n];
    let last = n == cycle.legs.len() - 1;
    let (pays, receives) = pool.tokens(leg.way);
    let units = |atoms: u64, token: &Pubkey| atoms as f64 / 10f64.powi(pool.decimals(token).into());
    let paid = units(cycle.amounts[n], &pays);
    let received = match last {
        true => (cycle.sol_in() as f64 / 1e9) + tip_lamports as f64 / 1e9 + FEE_SOL,
        false => units(cycle.amounts[n + 1], &receives) * (1.0 - LEG_SLACK),
    };
    assert!(paid > 0.0 && received > 0.0);
    let sale = limit_ticks(significant(received / paid, false), false)?;
    let buy = limit_ticks(significant(paid / received, true), true)?;
    let on = route.on(pool.venue);
    let (side, amount, limit) = match (n, leg.way) {
        (0, Way::BaseIn) => {
            let atoms = sheet_atoms(cycle.amounts[1], pool.decimals(&receives))?;
            (
                Side::Ask,
                SwapAmount::Quote(QuoteAtoms::new(atoms).map_err(|_| Refusal::Full)?),
                sale,
            )
        }
        (0, Way::QuoteIn) => {
            let atoms = sheet_atoms(cycle.amounts[1], pool.decimals(&receives))?;
            (
                Side::Bid,
                SwapAmount::Base(Lots::new(atoms).map_err(|_| Refusal::Full)?),
                buy,
            )
        }
        (_, way) => {
            let spent = cycle.amounts[n].saturating_add(held_atoms(keys, feeds, &pays));
            let atoms = sheet_atoms(spent, pool.decimals(&pays))?;
            match way {
                Way::BaseIn => (
                    Side::Ask,
                    SwapAmount::Base(Lots::new(atoms).map_err(|_| Refusal::Full)?),
                    sale,
                ),
                Way::QuoteIn => (
                    Side::Bid,
                    SwapAmount::Quote(QuoteAtoms::new(atoms).map_err(|_| Refusal::Full)?),
                    buy,
                ),
            }
        }
    };
    on.swap(side, amount, limit).map(drop)
}
