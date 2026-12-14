//! A pool, read ready to quote: [`Pool`], watched by its venue.
//!
//! A strategy names a pool by its [`PoolId`], which
//! [`Session::pool`](mtx_addon_kit::decide::Session::pool) gives; the kit reads the
//! rest. The pool's address comes from the session, the program from the pool
//! account's owner, and then what that program's exact quote needs, each
//! read depending on the last:
//!
//! - **Orca Whirlpool:** the tick arrays a swap either way from the current
//!   tick enters (an address with no account is an uninitialized array),
//!   and the oracle of an adaptive-fee pool.
//! - **Raydium CLMM:** the fee configuration, the bitmap extension, and the
//!   initialized tick arrays a swap either way enters first.
//! - **Meteora DLMM:** the bin arrays around the active bin (a missing one is
//!   empty), with the mints' Token-2022 transfer fees.
//! - **Meteora DAMM v2:** the mints and vaults, validated as one snapshot.
//! - **PumpSwap:** the global config, the fee schedule, both vaults and the
//!   base mint's supply.
//!
//! Every pool also reads the clock and both mints. The value quotes exactly
//! what the program would move, in atoms or in the pools' units
//! (`Scale::POOL`: a billionth of a token per [`Size`] and per
//! [`Money`], a billionth of the quote token per base unit per
//! [`Price`]), and names the mints, vaults and token programs a route needs.
//! Each kind is built with its `*-venue` feature.

#![cfg(any(
    feature = "orca-whirlpool-venue",
    feature = "raydium-clmm-venue",
    feature = "meteora-dlmm-venue",
    feature = "meteora-damm-v2-venue",
    feature = "pumpswap-venue",
))]

use mtx_addon_kit::{
    decide::{
        Address, ChainAccount, ChainClock, Decode, Feed, FeedError, Money, PoolId, Price, Reader,
        Size, VenueId, Watched,
    },
    solana::token,
};
#[cfg(feature = "meteora-damm-v2-venue")]
use mtx_addon_meteora::damm_v2;
#[cfg(feature = "meteora-dlmm-venue")]
use mtx_addon_meteora::dlmm;
#[cfg(feature = "orca-whirlpool-venue")]
use mtx_addon_orca::whirlpool;
#[cfg(feature = "pumpswap-venue")]
use mtx_addon_pumpswap as pumpswap;
#[cfg(feature = "raydium-clmm-venue")]
use mtx_addon_raydium::clmm;
use solana_pubkey::Pubkey;

/// The most pools one [`Pools`] watches: the largest benchmark universe
/// has twelve (`backrun-thin-pools`).
pub const POOLS_MAX: usize = 12;

/// Raydium tick arrays a full read reaches each way: a large swap on a thin
/// pool crosses a few of its 60-tick arrays. The backrun tasks read 16 and
/// grade the same, session by session, with 8 (2026-12-13); a quote that
/// would cross further is refused, not misquoted.
pub const CLMM_ARRAYS_EACH_WAY: usize = 8;

/// DLMM bin arrays read each side of the active one: what one swap may
/// walk (`dlmm::SWAP_BIN_ARRAYS_MAX` in all).
#[cfg(feature = "meteora-dlmm-venue")]
const DLMM_BIN_ARRAYS_EACH_SIDE: i64 = 3;

/// The pools' units: a billionth of a token per lot and per atom of the
/// sheet. A token with more decimals has no exact amount in them.
const POOL_DECIMALS: u8 = 9;

/// A billionth of the quote token per base unit per tick.
const TICKS_PER_QUOTE: f64 = 1e9;

/// Which way a swap goes through a pool. The base is the pool's first
/// token (Whirlpool A, CLMM 0, DLMM X, PumpSwap base).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// Pays the base, receives the quote: a sale.
    BaseIn,
    /// Pays the quote, receives the base: a buy.
    QuoteIn,
}

/// A pool, read this step: who runs it, its tokens, and what its program's
/// exact quote needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Pool {
    pub venue: PoolId,
    pub address: Address,
    /// The program that owns the pool.
    pub program: Address,
    /// Whether it was read to quote [`Way::BaseIn`] and [`Way::QuoteIn`]
    /// ([`Reach`]): a way it wasn't is never quoted.
    pub quotable: [bool; 2],
    /// The base and the quote token, their vaults, the token programs that
    /// own them, and their decimals.
    pub mints: [Address; 2],
    pub vaults: [Address; 2],
    pub token_programs: [Address; 2],
    pub decimals: [u8; 2],
    /// The clock the quote reads: a pool's time-dependent fees, a pair's
    /// activation.
    pub clock: ChainClock,
    pub kind: PoolKind,
}

/// A pool's state, by its program.
#[derive(Debug, Clone, PartialEq)]
pub enum PoolKind {
    #[cfg(feature = "orca-whirlpool-venue")]
    Whirlpool {
        pool: Box<whirlpool::Whirlpool>,
        arrays: Vec<whirlpool::TickArray>,
        /// An adaptive-fee pool's oracle; `None` for a static fee.
        oracle: Option<Box<whirlpool::Oracle>>,
    },
    #[cfg(feature = "raydium-clmm-venue")]
    RaydiumClmm {
        pool: Box<clmm::Pool>,
        config: clmm::AmmConfig,
        // Boxed: its bitmaps are kilobytes, the rest of the state isn't.
        extension: Option<Box<clmm::BitmapExtension>>,
        arrays: Vec<clmm::TickArray>,
    },
    #[cfg(feature = "meteora-dlmm-venue")]
    MeteoraDlmm {
        pair: Box<dlmm::LbPair>,
        bins: dlmm::Bins,
        /// The mints' transfer fees at the clock's epoch, X to Y.
        transfers: token::Transfers,
    },
    #[cfg(feature = "meteora-damm-v2-venue")]
    MeteoraDammV2 { snapshot: Box<damm_v2::Snapshot> },
    #[cfg(feature = "pumpswap-venue")]
    PumpSwap {
        pool: Box<pumpswap::Pool>,
        global: Box<pumpswap::GlobalConfig>,
        fees: Box<pumpswap::FeeConfig>,
        reserves: pumpswap::Reserves,
    },
}

/// Which swaps a strategy quotes through a pool: both, or only the ones
/// that sell a mint (the pool's base or quote, whichever it is). A pool
/// that doesn't trade the mint reads with no swap to quote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Ways {
    #[default]
    Both,
    Selling(Address),
}

/// How far a pool's read reaches: the swaps it quotes, and the most tick or
/// bin arrays it reads each way (`None` is the kind's default: a CLMM
/// pool's [`CLMM_ARRAYS_EACH_WAY`], a DLMM pair's three beyond the active
/// one). A Whirlpool reads the arrays its program walks, three at most,
/// whatever the bound. A quote that would cross past what was read is
/// refused (`None`), never a wrong number.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reach {
    pub ways: Ways,
    pub arrays_per_way: Option<u8>,
}

impl Reach {
    /// The full read: both ways, the kinds' defaults.
    pub const FULL: Reach = Reach {
        ways: Ways::Both,
        arrays_per_way: None,
    };

    /// Which of [`Way::BaseIn`] and [`Way::QuoteIn`] a pool trading
    /// `mints` quotes.
    fn quotable(&self, mints: &[Address; 2]) -> [bool; 2] {
        match self.ways {
            Ways::Both => [true, true],
            Ways::Selling(mint) => [mint == mints[0], mint == mints[1]],
        }
    }
}

/// Where a [`Pool`] reads from: its venue, and how far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolSource {
    pub venue: PoolId,
    pub reach: Reach,
}

impl From<PoolId> for PoolSource {
    /// The full read of `venue`.
    fn from(venue: PoolId) -> PoolSource {
        PoolSource {
            venue,
            reach: Reach::FULL,
        }
    }
}

impl Feed for Pool {
    type Source = PoolSource;

    fn read(source: &PoolSource, reader: &mut Reader<'_>) -> Result<Pool, FeedError> {
        let address = venue_address(reader, source.venue.venue())?;
        // The pool and the clock in one batch, then all the pool account
        // names in another: the reads below find them fetched. A batch that
        // fails leaves each read to fail on its own and say why.
        let _ = reader.accounts(&[address, Address::CLOCK]);
        let account = reader.account(address)?.ok_or(FeedError::Missing)?;
        let _ = reader.accounts(&known_needs(address, &account, &source.reach));
        let clock = read_clock(reader)?;
        let program = account.owner;
        let read = read_kind(reader, address, &account, &clock, &source.reach)?;
        let mints = reader.accounts(&read.mints)?;
        let mut decimals = [0u8; 2];
        let mut token_programs = [Address::default(); 2];
        for (index, mint) in mints.iter().enumerate() {
            let mint = mint.as_ref().ok_or(FeedError::Missing)?;
            let decoded = token::Mint::decode(&pubkey(mint.owner), &mint.data)
                .map_err(|_| FeedError::Undecodable)?;
            decimals[index] = decoded.decimals;
            token_programs[index] = mint.owner;
        }
        Ok(Pool {
            venue: source.venue,
            address,
            program,
            quotable: source.reach.quotable(&read.mints),
            mints: read.mints,
            vaults: read.vaults,
            token_programs,
            decimals,
            clock,
            kind: read.kind,
        })
    }
}

/// The venue's account, as the session names it.
fn venue_address(reader: &Reader<'_>, venue: VenueId) -> Result<Address, FeedError> {
    let info = reader
        .session()
        .venues
        .get(venue.index())
        .ok_or(FeedError::Missing)?;
    info.address.ok_or(FeedError::Missing)
}

/// What a program's read gives: its state and the tokens it trades.
struct Read {
    kind: PoolKind,
    mints: [Address; 2],
    vaults: [Address; 2],
}

/// The pool's state, read as its owner's program needs.
fn read_kind(
    reader: &mut Reader<'_>,
    address: Address,
    account: &ChainAccount,
    clock: &ChainClock,
    reach: &Reach,
) -> Result<Read, FeedError> {
    let owner = pubkey(account.owner);
    #[cfg(feature = "orca-whirlpool-venue")]
    if owner == whirlpool::PROGRAM_ID {
        return read_whirlpool(reader, address, &account.data, reach);
    }
    #[cfg(feature = "raydium-clmm-venue")]
    if owner == clmm::PROGRAM_ID {
        return read_clmm(reader, address, &account.data, reach);
    }
    #[cfg(feature = "meteora-dlmm-venue")]
    if owner == dlmm::PROGRAM_ID {
        return read_dlmm(reader, address, &account.data, clock, reach);
    }
    #[cfg(feature = "meteora-damm-v2-venue")]
    if owner == damm_v2::PROGRAM_ID {
        return read_damm_v2(reader, address, account, clock);
    }
    #[cfg(feature = "pumpswap-venue")]
    if owner == pumpswap::PROGRAM_ID {
        return read_pumpswap(reader, &account.data);
    }
    let _ = (reader, address, clock, owner, reach);
    Err(FeedError::WrongOwner)
}

/// What a pool's quote needs that its own account names, given the reach:
/// the accounts a read fetches in its second stage, the mints included.
/// [`Pools`] fetches every pool's in one batch; the read fetches the same.
fn known_needs(address: Address, account: &ChainAccount, reach: &Reach) -> Vec<Address> {
    let owner = pubkey(account.owner);
    let data = &account.data;
    #[cfg(feature = "orca-whirlpool-venue")]
    if owner == whirlpool::PROGRAM_ID
        && let Ok(pool) = whirlpool::Whirlpool::decode(data)
    {
        let mints = [
            address_of(&pool.token_mint_a),
            address_of(&pool.token_mint_b),
        ];
        let mut needs = whirlpool_needs(address, &pool, reach.quotable(&mints));
        needs.extend(mints);
        return needs;
    }
    #[cfg(feature = "raydium-clmm-venue")]
    if owner == clmm::PROGRAM_ID
        && let Ok(pool) = clmm::Pool::decode(data)
    {
        let mut needs = clmm_config_needs(address, &pool).to_vec();
        needs.extend([
            address_of(&pool.token_mint_0),
            address_of(&pool.token_mint_1),
        ]);
        return needs;
    }
    #[cfg(feature = "meteora-dlmm-venue")]
    if owner == dlmm::PROGRAM_ID
        && let Ok(pair) = dlmm::LbPair::decode(data)
    {
        let mints = [
            address_of(&pair.token_x_mint),
            address_of(&pair.token_y_mint),
        ];
        let indexes = dlmm_indexes(&pair, reach, reach.quotable(&mints));
        let mut needs: Vec<Address> = dlmm_needs(address, &indexes);
        needs.extend(mints);
        return needs;
    }
    #[cfg(feature = "meteora-damm-v2-venue")]
    if owner == damm_v2::PROGRAM_ID
        && let Ok(pool) = damm_v2::Pool::decode(&owner, data)
    {
        let [mint_a, mint_b] = pool.mints().map(|mint| address_of(&mint));
        let [vault_a, vault_b] = pool.vaults().map(|vault| address_of(&vault));
        return vec![mint_a, mint_b, vault_a, vault_b];
    }
    #[cfg(feature = "pumpswap-venue")]
    if owner == pumpswap::PROGRAM_ID
        && let Ok(pool) = pumpswap::Pool::decode(data)
    {
        let mut needs = pumpswap_needs(&pool).to_vec();
        needs.extend([address_of(&pool.base_mint), address_of(&pool.quote_mint)]);
        return needs;
    }
    let _ = (address, data, reach, owner);
    Vec::new()
}

/// What a pool's quote needs once its second stage is read: a CLMM pool's
/// tick arrays, which its bitmap extension locates. `reader` holds the
/// extension by then, so this reads nothing new.
fn later_needs(
    reader: &mut Reader<'_>,
    address: Address,
    account: &ChainAccount,
    reach: &Reach,
) -> Vec<Address> {
    #[cfg(feature = "raydium-clmm-venue")]
    if pubkey(account.owner) == clmm::PROGRAM_ID
        && let Ok(pool) = clmm::Pool::decode(&account.data)
        && let Ok(extension) = clmm_extension(reader, address, &pool)
    {
        let mints = [
            address_of(&pool.token_mint_0),
            address_of(&pool.token_mint_1),
        ];
        let starts = clmm_starts(&pool, extension.as_deref(), reach, reach.quotable(&mints))
            .unwrap_or_default();
        return clmm_array_needs(address, &starts);
    }
    let _ = (reader, address, account, reach);
    Vec::new()
}

/// A kind of account a pool's program derives from the pool's address
/// (and an index): what [`derived`] keys its memo by.
#[cfg(any(
    feature = "orca-whirlpool-venue",
    feature = "raydium-clmm-venue",
    feature = "meteora-dlmm-venue"
))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Derived {
    #[cfg(feature = "orca-whirlpool-venue")]
    WhirlpoolArray,
    #[cfg(feature = "orca-whirlpool-venue")]
    WhirlpoolOracle,
    #[cfg(feature = "raydium-clmm-venue")]
    ClmmArray,
    #[cfg(feature = "raydium-clmm-venue")]
    ClmmExtension,
    #[cfg(feature = "meteora-dlmm-venue")]
    DlmmArray,
}

/// The most derived addresses remembered: twelve pools' arrays both ways,
/// many times over. Past it the memo starts again, so it stays bounded.
#[cfg(any(
    feature = "orca-whirlpool-venue",
    feature = "raydium-clmm-venue",
    feature = "meteora-dlmm-venue"
))]
const DERIVED_MAX: usize = 4_096;

#[cfg(any(
    feature = "orca-whirlpool-venue",
    feature = "raydium-clmm-venue",
    feature = "meteora-dlmm-venue"
))]
thread_local! {
    /// Derived addresses already found. A program-derived address costs a
    /// hash per bump tried, a heavy cost in a component, and a pool's
    /// arrays, extension and oracle are the same address every step; a
    /// strategy runs on one thread, so this is a memo of a pure function.
    static DERIVED_ADDRESSES: std::cell::RefCell<std::collections::BTreeMap<(Derived, Address, i64), Address>> =
        const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

/// The address `derive` finds from `pool` for `what` at `index`, found once.
#[cfg(any(
    feature = "orca-whirlpool-venue",
    feature = "raydium-clmm-venue",
    feature = "meteora-dlmm-venue"
))]
fn derived(
    what: Derived,
    pool: Address,
    index: i64,
    derive: impl FnOnce(&Pubkey) -> Pubkey,
) -> Address {
    DERIVED_ADDRESSES.with(|memo| {
        let mut memo = memo.borrow_mut();
        if let Some(found) = memo.get(&(what, pool, index)) {
            return *found;
        }
        if memo.len() >= DERIVED_MAX {
            memo.clear();
        }
        let found = address_of(&derive(&pubkey(pool)));
        memo.insert((what, pool, index), found);
        found
    })
}

fn read_clock(reader: &mut Reader<'_>) -> Result<ChainClock, FeedError> {
    let account = reader.account(Address::CLOCK)?.ok_or(FeedError::Missing)?;
    ChainClock::decode(&account.owner, &account.data)
}

/// The tick arrays a Whirlpool's quote walks each way it quotes, each once,
/// with their starts; and its oracle when its fee is adaptive. A static
/// pool's fee needs no oracle.
#[cfg(feature = "orca-whirlpool-venue")]
fn whirlpool_starts(
    address: Address,
    pool: &whirlpool::Whirlpool,
    quotable: [bool; 2],
) -> Vec<(i32, Address)> {
    let mut starts: Vec<(i32, Address)> = Vec::new();
    let directions = [
        whirlpool::SwapDirection::AToB,
        whirlpool::SwapDirection::BToA,
    ];
    for (direction, quoted) in directions.into_iter().zip(quotable) {
        if !quoted {
            continue;
        }
        for start in whirlpool::tick_array_start_indexes(pool, direction) {
            let at = derived(Derived::WhirlpoolArray, address, i64::from(start), |key| {
                whirlpool::ix::tick_array_address(key, start)
            });
            if !starts.contains(&(start, at)) {
                starts.push((start, at));
            }
        }
    }
    starts
}

#[cfg(feature = "orca-whirlpool-venue")]
fn whirlpool_needs(
    address: Address,
    pool: &whirlpool::Whirlpool,
    quotable: [bool; 2],
) -> Vec<Address> {
    let mut needs: Vec<Address> = whirlpool_starts(address, pool, quotable)
        .iter()
        .map(|(_, at)| *at)
        .collect();
    if pool.is_adaptive_fee_tier() {
        needs.push(derived(
            Derived::WhirlpoolOracle,
            address,
            0,
            whirlpool::ix::oracle_address,
        ));
    }
    needs
}

/// A Whirlpool's tick arrays for the ways it quotes, and an adaptive
/// pool's oracle.
#[cfg(feature = "orca-whirlpool-venue")]
fn read_whirlpool(
    reader: &mut Reader<'_>,
    address: Address,
    data: &[u8],
    reach: &Reach,
) -> Result<Read, FeedError> {
    let pool = whirlpool::Whirlpool::decode(data).map_err(|_| FeedError::Undecodable)?;
    let key = pubkey(address);
    let mints = [
        address_of(&pool.token_mint_a),
        address_of(&pool.token_mint_b),
    ];
    let quotable = reach.quotable(&mints);
    let starts = whirlpool_starts(address, &pool, quotable);
    let mut found = reader.accounts(&whirlpool_needs(address, &pool, quotable))?;
    let oracle = match pool.is_adaptive_fee_tier() {
        true => match found.pop().flatten() {
            Some(account) => Some(Box::new(
                whirlpool::Oracle::decode(&account.data).map_err(|_| FeedError::Undecodable)?,
            )),
            None => None,
        },
        false => None,
    };
    let mut arrays = Vec::with_capacity(starts.len());
    for ((start, _), account) in starts.iter().zip(found) {
        arrays.push(match account {
            Some(account) => {
                whirlpool::TickArray::decode(&account.data).map_err(|_| FeedError::Undecodable)?
            }
            // No account: an array no one has written to yet.
            None => whirlpool::TickArray::uninitialized(key, *start),
        });
    }
    Ok(Read {
        mints,
        vaults: [
            address_of(&pool.token_vault_a),
            address_of(&pool.token_vault_b),
        ],
        kind: PoolKind::Whirlpool {
            pool: Box::new(pool),
            arrays,
            oracle,
        },
    })
}

/// A CLMM pool's fee configuration and bitmap extension.
#[cfg(feature = "raydium-clmm-venue")]
fn clmm_config_needs(address: Address, pool: &clmm::Pool) -> [Address; 2] {
    [
        address_of(&pool.amm_config),
        derived(
            Derived::ClmmExtension,
            address,
            0,
            clmm::ix::bitmap_extension_address,
        ),
    ]
}

/// A CLMM pool's bitmap extension, if it has one.
#[cfg(feature = "raydium-clmm-venue")]
fn clmm_extension(
    reader: &mut Reader<'_>,
    address: Address,
    pool: &clmm::Pool,
) -> Result<Option<Box<clmm::BitmapExtension>>, FeedError> {
    match reader.account(clmm_config_needs(address, pool)[1])? {
        Some(account) => Ok(Some(Box::new(
            clmm::BitmapExtension::decode(&account.data).map_err(|_| FeedError::Undecodable)?,
        ))),
        None => Ok(None),
    }
}

/// The initialized tick arrays a CLMM swap enters first, each way it
/// quotes, up to the reach's bound each way, each once.
#[cfg(feature = "raydium-clmm-venue")]
fn clmm_starts(
    pool: &clmm::Pool,
    extension: Option<&clmm::BitmapExtension>,
    reach: &Reach,
    quotable: [bool; 2],
) -> Result<Vec<i32>, FeedError> {
    let each_way = reach
        .arrays_per_way
        .map_or(CLMM_ARRAYS_EACH_WAY, usize::from)
        .clamp(1, clmm::TICK_ARRAYS_MAX);
    let mut starts: Vec<i32> = Vec::new();
    let directions = [
        clmm::SwapDirection::ZeroForOne,
        clmm::SwapDirection::OneForZero,
    ];
    for (direction, quoted) in directions.into_iter().zip(quotable) {
        if !quoted {
            continue;
        }
        let found = clmm::tick_arrays_in_direction(pool, extension, direction, each_way)
            .map_err(|_| FeedError::Undecodable)?;
        for start in found {
            if !starts.contains(&start) {
                starts.push(start);
            }
        }
    }
    Ok(starts)
}

#[cfg(feature = "raydium-clmm-venue")]
fn clmm_array_needs(address: Address, starts: &[i32]) -> Vec<Address> {
    starts
        .iter()
        .map(|start| {
            derived(Derived::ClmmArray, address, i64::from(*start), |key| {
                clmm::ix::tick_array_address(key, *start)
            })
        })
        .collect()
}

/// A Raydium pool's config, bitmap extension and the initialized tick
/// arrays a swap each way it quotes enters first. An array the bitmap lists
/// but no account holds was closed since; a quote that needs it says so.
#[cfg(feature = "raydium-clmm-venue")]
fn read_clmm(
    reader: &mut Reader<'_>,
    address: Address,
    data: &[u8],
    reach: &Reach,
) -> Result<Read, FeedError> {
    let pool = clmm::Pool::decode(data).map_err(|_| FeedError::Undecodable)?;
    let config = reader
        .account(clmm_config_needs(address, &pool)[0])?
        .ok_or(FeedError::Missing)?;
    let config = clmm::AmmConfig::decode(&config.data).map_err(|_| FeedError::Undecodable)?;
    let extension = clmm_extension(reader, address, &pool)?;
    let mints = [
        address_of(&pool.token_mint_0),
        address_of(&pool.token_mint_1),
    ];
    let starts = clmm_starts(&pool, extension.as_deref(), reach, reach.quotable(&mints))?;
    let mut arrays = Vec::with_capacity(starts.len());
    for account in reader
        .accounts(&clmm_array_needs(address, &starts))?
        .into_iter()
        .flatten()
    {
        arrays.push(clmm::TickArray::decode(&account.data).map_err(|_| FeedError::Undecodable)?);
    }
    Ok(Read {
        mints,
        vaults: [
            address_of(&pool.token_vault_0),
            address_of(&pool.token_vault_1),
        ],
        kind: PoolKind::RaydiumClmm {
            pool: Box::new(pool),
            config,
            extension,
            arrays,
        },
    })
}

/// The bin arrays a DLMM swap may walk each way it quotes: the active one,
/// and up to the reach's bound below it (selling X walks down) and above
/// it (selling Y walks up).
#[cfg(feature = "meteora-dlmm-venue")]
fn dlmm_indexes(pair: &dlmm::LbPair, reach: &Reach, quotable: [bool; 2]) -> Vec<i64> {
    let each_side = reach
        .arrays_per_way
        .map_or(DLMM_BIN_ARRAYS_EACH_SIDE, i64::from);
    let active = dlmm::bin_array_index(pair.active_id);
    let low = if quotable[0] {
        active - each_side
    } else {
        active
    };
    let high = if quotable[1] {
        active + each_side
    } else {
        active
    };
    if !(quotable[0] || quotable[1]) {
        return Vec::new();
    }
    (low..=high).collect()
}

#[cfg(feature = "meteora-dlmm-venue")]
fn dlmm_needs(address: Address, indexes: &[i64]) -> Vec<Address> {
    indexes
        .iter()
        .map(|index| {
            derived(Derived::DlmmArray, address, *index, |key| {
                dlmm::ix::bin_array_address(key, *index)
            })
        })
        .collect()
}

/// A DLMM pair's bin arrays for the ways it quotes, and its mints' transfer
/// fees; a mint whose extensions a swap can't honour is refused.
#[cfg(feature = "meteora-dlmm-venue")]
fn read_dlmm(
    reader: &mut Reader<'_>,
    address: Address,
    data: &[u8],
    clock: &ChainClock,
    reach: &Reach,
) -> Result<Read, FeedError> {
    let pair = dlmm::LbPair::decode(data).map_err(|_| FeedError::Undecodable)?;
    let key = pubkey(address);
    let mints = [
        address_of(&pair.token_x_mint),
        address_of(&pair.token_y_mint),
    ];
    let indexes = dlmm_indexes(&pair, reach, reach.quotable(&mints));
    let mut arrays = Vec::with_capacity(indexes.len());
    for (index, account) in indexes
        .iter()
        .zip(reader.accounts(&dlmm_needs(address, &indexes))?)
    {
        arrays.push(match account {
            Some(account) => {
                let array =
                    dlmm::BinArray::decode(&account.data).map_err(|_| FeedError::Undecodable)?;
                if array.index != *index || array.lb_pair != key {
                    return Err(FeedError::Undecodable);
                }
                array
            }
            None => dlmm::BinArray::empty(key, *index),
        });
    }
    let [x, y] = swappable_mints(reader, &mints)?;
    let epoch = clock.epoch;
    Ok(Read {
        mints,
        vaults: [address_of(&pair.reserve_x), address_of(&pair.reserve_y)],
        kind: PoolKind::MeteoraDlmm {
            transfers: token::Transfers::at(&x, &y, epoch),
            pair: Box::new(pair),
            bins: dlmm::Bins { arrays },
        },
    })
}

/// A DAMM v2 pool validated with its mints, vaults and the clock. The
/// world waits while a step reads, so every account is dated at the
/// clock's slot.
#[cfg(feature = "meteora-damm-v2-venue")]
fn read_damm_v2(
    reader: &mut Reader<'_>,
    address: Address,
    account: &ChainAccount,
    clock: &ChainClock,
) -> Result<Read, FeedError> {
    let pool = damm_v2::Pool::decode(&pubkey(account.owner), &account.data)
        .map_err(|_| FeedError::Undecodable)?;
    let mints = pool.mints().map(|mint| address_of(&mint));
    let vaults = pool.vaults().map(|vault| address_of(&vault));
    let found = reader.accounts(&[mints[0], mints[1], vaults[0], vaults[1]])?;
    let found: Vec<ChainAccount> = found
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or(FeedError::Missing)?;
    let slot = clock.slot;
    fn view(at: Address, account: &ChainAccount, slot: u64) -> damm_v2::AccountView<'_> {
        damm_v2::AccountView {
            address: pubkey(at),
            owner: pubkey(account.owner),
            data: &account.data,
            slot,
        }
    }
    let observed = damm_v2::Observation {
        slot,
        epoch: clock.epoch,
        timestamp_s: u64::try_from(clock.unix_timestamp).map_err(|_| FeedError::Undecodable)?,
    };
    let snapshot = damm_v2::Snapshot::validate(
        view(address, account, slot),
        [
            view(mints[0], &found[0], slot),
            view(mints[1], &found[1], slot),
        ],
        [
            view(vaults[0], &found[2], slot),
            view(vaults[1], &found[3], slot),
        ],
        observed,
    )
    .map_err(|_| FeedError::Undecodable)?;
    Ok(Read {
        mints,
        vaults,
        kind: PoolKind::MeteoraDammV2 {
            snapshot: Box::new(snapshot),
        },
    })
}

/// A PumpSwap pool's global config, fee schedule and vaults.
#[cfg(feature = "pumpswap-venue")]
fn pumpswap_needs(pool: &pumpswap::Pool) -> [Address; 4] {
    [
        address_of(&pumpswap::ix::global_config_address()),
        address_of(&pumpswap::ix::fee_config_address()),
        address_of(&pool.pool_base_token_account),
        address_of(&pool.pool_quote_token_account),
    ]
}

/// A PumpSwap pool's config, fee schedule, vault balances and base mint
/// supply; a pool or mint a v2 trade can't go through is refused.
#[cfg(feature = "pumpswap-venue")]
fn read_pumpswap(reader: &mut Reader<'_>, data: &[u8]) -> Result<Read, FeedError> {
    let pool = pumpswap::Pool::decode(data).map_err(|_| FeedError::Undecodable)?;
    pumpswap::ix::check_supported(&pool).map_err(|_| FeedError::Undecodable)?;
    let mints = [address_of(&pool.base_mint), address_of(&pool.quote_mint)];
    let vaults = [
        address_of(&pool.pool_base_token_account),
        address_of(&pool.pool_quote_token_account),
    ];
    let found = reader.accounts(&pumpswap_needs(&pool))?;
    let found: Vec<ChainAccount> = found
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or(FeedError::Missing)?;
    let global =
        pumpswap::GlobalConfig::decode(&found[0].data).map_err(|_| FeedError::Undecodable)?;
    let fees = pumpswap::FeeConfig::decode(&found[1].data).map_err(|_| FeedError::Undecodable)?;
    let [base, quote] = swappable_mints(reader, &mints)?;
    for mint in [&base, &quote] {
        pumpswap::check_mint(mint).map_err(|_| FeedError::Undecodable)?;
    }
    let reserves = pumpswap::Reserves {
        base: token_amount(&found[2])?,
        quote_vault: token_amount(&found[3])?,
        base_mint_supply: base.supply,
    };
    Ok(Read {
        mints,
        vaults,
        kind: PoolKind::PumpSwap {
            pool: Box::new(pool),
            global: Box::new(global),
            fees: Box::new(fees),
            reserves,
        },
    })
}

/// Both mints, refused where a swap can't honour one of their Token-2022
/// extensions.
#[cfg(any(feature = "meteora-dlmm-venue", feature = "pumpswap-venue"))]
fn swappable_mints(
    reader: &mut Reader<'_>,
    mints: &[Address; 2],
) -> Result<[token::Mint; 2], FeedError> {
    let found = reader.accounts(mints)?;
    let mut decoded = Vec::with_capacity(2);
    for account in found {
        let account = account.ok_or(FeedError::Missing)?;
        let mint = token::Mint::decode(&pubkey(account.owner), &account.data)
            .map_err(|_| FeedError::Undecodable)?;
        if mint.swap_refusal().is_some() {
            return Err(FeedError::Undecodable);
        }
        decoded.push(mint);
    }
    decoded.try_into().map_err(|_| FeedError::Undecodable)
}

/// A token account's balance: both token programs keep it at bytes 64..72.
#[cfg(feature = "pumpswap-venue")]
fn token_amount(account: &ChainAccount) -> Result<u64, FeedError> {
    account
        .data
        .get(64..72)
        .map(|bytes| u64::from_le_bytes(bytes.try_into().expect("an 8-byte range")))
        .ok_or(FeedError::Undecodable)
}

/// Swaps and liquidity are placed on a pool read this step as on its id:
/// `intents.on(&pool)`.
impl Watched for Pool {
    type Id = PoolId;

    fn market_id(&self) -> PoolId {
        self.venue
    }
}

impl Pool {
    /// The atoms out for `amount` atoms in, exactly as the program would
    /// move them; `None` when the pool can't take all of it, or when the
    /// swap is a way the read didn't reach or would cross past the arrays
    /// it read.
    pub fn quote_exact_in(&self, way: Way, amount: u64) -> Option<u64> {
        let quoted = match way {
            Way::BaseIn => self.quotable[0],
            Way::QuoteIn => self.quotable[1],
        };
        if amount == 0 || !quoted {
            return None;
        }
        match &self.kind {
            #[cfg(feature = "orca-whirlpool-venue")]
            PoolKind::Whirlpool {
                pool,
                arrays,
                oracle,
            } => {
                let request = whirlpool::SwapRequest {
                    direction: match way {
                        Way::BaseIn => whirlpool::SwapDirection::AToB,
                        Way::QuoteIn => whirlpool::SwapDirection::BToA,
                    },
                    mode: whirlpool::SwapMode::ExactIn,
                    amount,
                    sqrt_price_limit_x64: 0,
                    timestamp_s: self.timestamp_s()?,
                };
                let quote = whirlpool::quote(
                    &pubkey(self.address),
                    pool,
                    arrays,
                    oracle.as_deref(),
                    &request,
                )
                .ok()?;
                (quote.amount_in == amount).then_some(quote.amount_out)
            }
            #[cfg(feature = "raydium-clmm-venue")]
            PoolKind::RaydiumClmm {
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
                    block_timestamp_s: self.timestamp_s()?,
                };
                let quote = clmm::quote(
                    &pubkey(self.address),
                    pool,
                    config,
                    arrays,
                    extension.as_deref(),
                    &request,
                )
                .ok()?;
                (quote.amount_in == amount).then_some(quote.amount_out)
            }
            #[cfg(feature = "meteora-dlmm-venue")]
            PoolKind::MeteoraDlmm {
                pair,
                bins,
                transfers,
            } => {
                let (direction, transfers) = match way {
                    Way::BaseIn => (dlmm::Direction::XToY, *transfers),
                    Way::QuoteIn => (dlmm::Direction::YToX, transfers.reversed()),
                };
                let quote = dlmm::quote_exact_in(
                    pair,
                    bins,
                    direction,
                    amount,
                    &transfers,
                    self.clock.slot,
                    self.clock.unix_timestamp,
                )
                .ok()?;
                (quote.amount_in == amount).then_some(quote.amount_out)
            }
            #[cfg(feature = "meteora-damm-v2-venue")]
            PoolKind::MeteoraDammV2 { snapshot } => {
                let direction = match way {
                    Way::BaseIn => damm_v2::Direction::AToB,
                    Way::QuoteIn => damm_v2::Direction::BToA,
                };
                let swap = snapshot
                    .swap_exact_in(direction, amount, snapshot.observation())
                    .ok()?;
                (swap.amount_in == amount).then_some(swap.amount_out)
            }
            #[cfg(feature = "pumpswap-venue")]
            PoolKind::PumpSwap {
                pool,
                global,
                fees,
                reserves,
            } => {
                let direction = match way {
                    Way::BaseIn => pumpswap::Direction::BaseIn,
                    Way::QuoteIn => pumpswap::Direction::QuoteIn,
                };
                let quote =
                    pumpswap::quote_exact_in(pool, global, fees, reserves, direction, amount)
                        .ok()?;
                (quote.amount_in == amount).then_some(quote.amount_out)
            }
        }
    }

    /// The clock's time in Unix seconds; `None` before 1970.
    #[cfg(any(feature = "orca-whirlpool-venue", feature = "raydium-clmm-venue"))]
    fn timestamp_s(&self) -> Option<u64> {
        u64::try_from(self.clock.unix_timestamp).ok()
    }

    /// What selling `base` gives, in the pools' units: the base rounded
    /// down to whole atoms of the token, the quote exact.
    pub fn sell(&self, base: Size) -> Option<Money> {
        let atoms = atoms_of(base.get(), self.decimals[0])?;
        let out = self.quote_exact_in(Way::BaseIn, atoms)?;
        Money::new(units_of(out, self.decimals[1])?).ok()
    }

    /// What buying with `quote` gives, in the pools' units.
    pub fn buy(&self, quote: Money) -> Option<Size> {
        let atoms = atoms_of(quote.get(), self.decimals[1])?;
        let out = self.quote_exact_in(Way::QuoteIn, atoms)?;
        Size::new(units_of(out, self.decimals[0])?).ok()
    }

    /// The pool's price before fees, in quote units a base unit.
    pub fn mid(&self) -> f64 {
        let scale = 10f64.powi(i32::from(self.decimals[0]) - i32::from(self.decimals[1]));
        match &self.kind {
            #[cfg(feature = "orca-whirlpool-venue")]
            PoolKind::Whirlpool { pool, .. } => {
                (pool.sqrt_price_x64 as f64 / 2f64.powi(64)).powi(2) * scale
            }
            #[cfg(feature = "raydium-clmm-venue")]
            PoolKind::RaydiumClmm { pool, .. } => {
                (pool.sqrt_price_x64 as f64 / 2f64.powi(64)).powi(2) * scale
            }
            #[cfg(feature = "meteora-dlmm-venue")]
            PoolKind::MeteoraDlmm { pair, bins, .. } => {
                dlmm_active_price(pair, bins) as f64 / 2f64.powi(64) * scale
            }
            #[cfg(feature = "meteora-damm-v2-venue")]
            PoolKind::MeteoraDammV2 { snapshot } => {
                (snapshot.pool().sqrt_price() as f64 / 2f64.powi(64)).powi(2) * scale
            }
            #[cfg(feature = "pumpswap-venue")]
            PoolKind::PumpSwap { pool, reserves, .. } => {
                let quote =
                    pumpswap::effective_quote_reserve(pool, reserves.quote_vault).unwrap_or(0);
                match reserves.base {
                    0 => 0.0,
                    base => quote as f64 / base as f64 * scale,
                }
            }
        }
    }

    /// The pool's price before fees in the pools' ticks, rounded to the
    /// nearest; `None` past their range.
    pub fn price(&self) -> Option<Price> {
        let ticks = (self.mid() * TICKS_PER_QUOTE).round();
        if !(ticks >= 0.0 && ticks < u64::MAX as f64) {
            return None;
        }
        Price::new(ticks as u64).ok()
    }

    /// The fee a swap pays now, a fraction of what goes in: the static rate,
    /// or the dynamic one at this step's state. A screen for whether a gap
    /// can pay; the quote is what counts.
    pub fn fee(&self) -> f64 {
        match &self.kind {
            #[cfg(feature = "orca-whirlpool-venue")]
            PoolKind::Whirlpool { pool, .. } => f64::from(pool.fee_rate) / 1e6,
            #[cfg(feature = "raydium-clmm-venue")]
            PoolKind::RaydiumClmm { config, .. } => f64::from(config.trade_fee_rate) / 1e6,
            #[cfg(feature = "meteora-dlmm-venue")]
            PoolKind::MeteoraDlmm { pair, .. } => {
                dlmm::total_fee_rate(pair, pair.v_parameters.volatility_accumulator) as f64 / 1e9
            }
            #[cfg(feature = "meteora-damm-v2-venue")]
            PoolKind::MeteoraDammV2 { snapshot } => snapshot
                .pool()
                .fee_numerator(snapshot.observation())
                .map_or(0.0, |numerator| numerator as f64 / 1e9),
            #[cfg(feature = "pumpswap-venue")]
            PoolKind::PumpSwap {
                pool,
                global,
                fees,
                reserves,
            } => {
                let quote =
                    pumpswap::effective_quote_reserve(pool, reserves.quote_vault).unwrap_or(0);
                pumpswap::fee_bps(
                    pool,
                    global,
                    fees,
                    reserves.base,
                    quote,
                    reserves.base_mint_supply,
                )
                .map_or(0.0, |fees| {
                    (fees.lp_fee_bps + fees.protocol_fee_bps + fees.creator_fee_bps) as f64 / 1e4
                })
            }
        }
    }

    /// The token a swap `way` pays, and the one it receives.
    pub fn tokens(&self, way: Way) -> (Address, Address) {
        match way {
            Way::BaseIn => (self.mints[0], self.mints[1]),
            Way::QuoteIn => (self.mints[1], self.mints[0]),
        }
    }

    /// The decimals of `mint`, if the pool trades it.
    pub fn decimals_of(&self, mint: &Address) -> Option<u8> {
        let index = self.mints.iter().position(|known| known == mint)?;
        Some(self.decimals[index])
    }
}

/// The active bin's price, Q64.64 Y atoms per X atom: the bin's own, or
/// `(1 + bin_step / 10_000)^id` where the bin was never initialized.
#[cfg(feature = "meteora-dlmm-venue")]
fn dlmm_active_price(pair: &dlmm::LbPair, bins: &dlmm::Bins) -> u128 {
    let index = dlmm::bin_array_index(pair.active_id);
    let stored = bins
        .arrays
        .iter()
        .find(|array| array.index == index)
        .and_then(|array| {
            let offset = i64::from(pair.active_id) - index * dlmm::BINS_PER_ARRAY as i64;
            array.bins.get(usize::try_from(offset).ok()?)
        })
        .map_or(0, |bin| bin.price);
    if stored != 0 {
        return stored;
    }
    let price = (1.0 + f64::from(pair.bin_step) / 10_000.0).powi(pair.active_id);
    (price * 2f64.powi(64)) as u128
}

/// A token's atoms in the pools' units (billionths); `None` for a token of
/// more than nine decimals or an amount past a `u64`.
pub fn units_of(atoms: u64, decimals: u8) -> Option<u64> {
    let shift = POOL_DECIMALS.checked_sub(decimals)?;
    atoms.checked_mul(10u64.pow(u32::from(shift)))
}

/// The pools' units as a token's atoms, rounded down to whole atoms.
pub fn atoms_of(units: u64, decimals: u8) -> Option<u64> {
    let shift = POOL_DECIMALS.checked_sub(decimals)?;
    Some(units / 10u64.pow(u32::from(shift)))
}

/// Up to [`POOLS_MAX`] pools by place: every pool of a session at once.
#[derive(Debug, Clone, PartialEq)]
pub struct Pools {
    items: Vec<Option<Result<Pool, FeedError>>>,
}

impl Pools {
    /// The pool at `index` of the source, if it named one there.
    pub fn get(&self, index: usize) -> Option<&Result<Pool, FeedError>> {
        self.items.get(index)?.as_ref()
    }

    /// Every pool the source named, with its place.
    pub fn iter(&self) -> impl Iterator<Item = (usize, &Result<Pool, FeedError>)> + '_ {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| Some((index, item.as_ref()?)))
    }
}

/// Where [`Pools`] read from: up to [`POOLS_MAX`] venues, by place, each
/// as far as one [`Reach`] says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolsSource {
    venues: [Option<PoolId>; POOLS_MAX],
    pub reach: Reach,
}

impl PoolsSource {
    /// Name, or clear, the pool at `index`; past [`POOLS_MAX`], nothing.
    pub fn set(&mut self, index: usize, venue: Option<PoolId>) -> Result<(), FeedError> {
        let slot = self.venues.get_mut(index).ok_or(FeedError::OverBudget)?;
        *slot = venue;
        Ok(())
    }

    pub fn venues(&self) -> &[Option<PoolId>; POOLS_MAX] {
        &self.venues
    }
}

impl Feed for Pools {
    type Source = PoolsSource;

    /// Every pool's reads in stages, each one batch for all the pools: the
    /// pools and the clock; then what each pool account names (configs,
    /// extensions, arrays, oracles, vaults, mints); then a CLMM pool's tick
    /// arrays, which its extension locates. Each pool then reads from what
    /// was fetched; one that can't be read says why, and the others are
    /// read all the same.
    fn read(source: &PoolsSource, reader: &mut Reader<'_>) -> Result<Pools, FeedError> {
        let addresses: Vec<(usize, Address)> = source
            .venues
            .iter()
            .enumerate()
            .filter_map(|(index, venue)| {
                Some((index, venue_address(reader, (*venue)?.venue()).ok()?))
            })
            .collect();
        let mut first: Vec<Address> = addresses.iter().map(|(_, address)| *address).collect();
        first.push(Address::CLOCK);
        // A batch that fails leaves each pool to read, and fail, on its own.
        let accounts: Vec<Option<ChainAccount>> = reader.accounts(&first).unwrap_or_default();
        let found: Vec<(Address, ChainAccount)> = addresses
            .iter()
            .zip(accounts)
            .filter_map(|((_, address), account)| Some((*address, account?)))
            .collect();
        let second: Vec<Address> = found
            .iter()
            .flat_map(|(address, account)| known_needs(*address, account, &source.reach))
            .collect();
        let _ = reader.accounts(&second);
        let mut third = Vec::new();
        for (address, account) in &found {
            third.extend(later_needs(reader, *address, account, &source.reach));
        }
        let _ = reader.accounts(&third);
        let mut items = Vec::with_capacity(POOLS_MAX);
        for venue in &source.venues {
            items.push(venue.map(|venue| {
                let pool = PoolSource {
                    venue,
                    reach: source.reach,
                };
                <Pool as Feed>::read(&pool, reader)
            }));
        }
        Ok(Pools { items })
    }
}

fn pubkey(address: Address) -> Pubkey {
    Pubkey::new_from_array(address.0)
}

fn address_of(key: &Pubkey) -> Address {
    Address(key.to_bytes())
}

#[cfg(test)]
mod tests {
    //! Each kind read from a fake chain holding a mainnet fixture
    //! (`crates/kit/tests/fixtures`), and quoted against the program's
    //! quote assembled straight from the same accounts.

    use std::{collections::BTreeMap, io::Read as _};

    use base64::Engine as _;
    use mtx_addon_kit::decide::{FakeHost, PoolUnits, Session, exact_session};

    use super::*;

    /// A fixture's accounts by address, as a fake chain holds them.
    fn fixture(name: &str) -> (Address, BTreeMap<Address, ChainAccount>) {
        let path = format!(
            "{}/../../kit/tests/fixtures/{name}/accounts.json.gz",
            env!("CARGO_MANIFEST_DIR")
        );
        let compressed = std::fs::read(path).expect("the fixture is checked in");
        let mut text = String::new();
        flate2::read::GzDecoder::new(&compressed[..])
            .read_to_string(&mut text)
            .expect("the fixture is gzipped JSON");
        let json: serde_json::Value = serde_json::from_str(&text).expect("the fixture is JSON");
        let entry = if json.is_array() { &json[0] } else { &json };
        let mut accounts = BTreeMap::new();
        for (address, account) in entry["accounts"].as_object().expect("accounts by address") {
            let data = base64::engine::general_purpose::STANDARD
                .decode(account["data"].as_str().expect("base64 data"))
                .expect("base64");
            let owner = key(account["owner"].as_str().expect("an owner"));
            accounts.insert(key(address), ChainAccount { owner, data });
        }
        (key(entry["pool"].as_str().expect("the pool")), accounts)
    }

    #[cfg(any(feature = "orca-whirlpool-venue", feature = "raydium-clmm-venue"))]
    const TOKENKEG: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
    #[cfg(any(feature = "orca-whirlpool-venue", feature = "raydium-clmm-venue"))]
    const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
    #[cfg(any(feature = "orca-whirlpool-venue", feature = "raydium-clmm-venue"))]
    const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
    /// The fixtures with a static fee need only a plausible time.
    #[cfg(any(
        feature = "orca-whirlpool-venue",
        feature = "raydium-clmm-venue",
        feature = "pumpswap-venue"
    ))]
    const TIMESTAMP_S: i64 = 1_763_700_000;

    fn key(text: &str) -> Address {
        Address::from_base58(text).expect("a base58 address")
    }

    /// A classic SPL mint: initialized, `decimals`, no authorities.
    #[cfg(any(feature = "orca-whirlpool-venue", feature = "raydium-clmm-venue"))]
    fn mint(decimals: u8) -> ChainAccount {
        let mut data = vec![0u8; 82];
        data[36..44].copy_from_slice(&1_000_000_000_000u64.to_le_bytes());
        data[44] = decimals;
        data[45] = 1;
        ChainAccount {
            owner: key(TOKENKEG),
            data,
        }
    }

    #[cfg(any(
        feature = "orca-whirlpool-venue",
        feature = "raydium-clmm-venue",
        feature = "pumpswap-venue"
    ))]
    fn clock(slot: u64) -> ChainAccount {
        let mut data = vec![0u8; 40];
        data[0..8].copy_from_slice(&slot.to_le_bytes());
        data[16..24].copy_from_slice(&900u64.to_le_bytes());
        data[32..40].copy_from_slice(&TIMESTAMP_S.to_le_bytes());
        ChainAccount {
            owner: key("Sysvar1111111111111111111111111111111111111"),
            data,
        }
    }

    /// A session whose venues are `pools`, in order.
    fn session(pools: &[Option<Address>]) -> Session {
        let venues = pools
            .iter()
            .enumerate()
            .map(|(index, address)| mtx_addon_kit::VenueInfo {
                id: format!("orca:amm:pool-{index}"),
                kind: mtx_addon_kit::InterfaceKind::Amm,
                address: address.map(|address| address.to_base58()),
                tradable: true,
            })
            .collect();
        let legacy = mtx_addon_kit::Session {
            steps: 10,
            slots_per_step: 1,
            start_slot: 0,
            end_slot: 10,
            symbol: String::new(),
            start_mark: 100.0,
            start_oracle: 100.0,
            cap: f64::INFINITY,
            max_drawdown: 50.0,
            mandate: mtx_addon_kit::Mandate::perp("phoenix", "SOL", 1.0, 50.0),
            venue: String::new(),
            authority: String::new(),
            vars: Vec::new(),
            seed: 7,
            venues,
            reports: mtx_addon_kit::Reports::default(),
            applies_tx_options: false,
        };
        exact_session::<PoolUnits>(&legacy, None).expect("a session in the pools' units")
    }

    fn host(accounts: BTreeMap<Address, ChainAccount>) -> FakeHost {
        FakeHost {
            slot: 77,
            accounts,
            ..FakeHost::default()
        }
    }

    fn read(host: &mut FakeHost, session: &Session, venue: usize) -> Result<Pool, FeedError> {
        let venue = VenueId::new(venue).expect("a venue in range");
        <Pool as Feed>::read(
            &PoolSource::from(PoolId::unchecked(venue)),
            &mut Reader::new(host, session, 77),
        )
    }

    /// A SOL/USDC fixture, with the clock and the two mints it lacks.
    #[cfg(any(feature = "orca-whirlpool-venue", feature = "raydium-clmm-venue"))]
    fn sol_usdc(name: &str) -> (Address, FakeHost) {
        let (pool, mut accounts) = fixture(name);
        accounts.insert(Address::CLOCK, clock(77));
        accounts.insert(key(SOL_MINT), mint(9));
        accounts.insert(key(USDC_MINT), mint(6));
        (pool, host(accounts))
    }

    /// What every kind shares: the pools' units agree with the atoms, a
    /// round trip pays the fee, and the price and fee are in range.
    fn check_units(pool: &Pool) {
        let one = 10u64.pow(u32::from(pool.decimals[0]));
        let out = pool
            .quote_exact_in(Way::BaseIn, one)
            .expect("a unit of base quotes");
        let lots =
            Size::new(units_of(one, pool.decimals[0]).expect("at most nine decimals")).unwrap();
        let sold = pool.sell(lots).expect("the same sale in the pools' units");
        assert_eq!(sold.get(), units_of(out, pool.decimals[1]).unwrap());
        let back = pool.buy(sold).expect("buying back");
        assert!(back < lots, "a round trip pays the fee both ways");
        // Whole ticks: within half a tick of the price, whatever its size.
        let price = pool.price().expect("a price in range").get() as f64 / TICKS_PER_QUOTE;
        assert!((price - pool.mid()).abs() <= 0.5 / TICKS_PER_QUOTE + pool.mid() * 1e-15);
        assert!(
            pool.fee() > 0.0 && pool.fee() < 0.1,
            "a fee between 0 and 10%: {}",
            pool.fee()
        );
        assert_eq!(
            pool.quote_exact_in(Way::BaseIn, 0),
            None,
            "nothing in, no quote"
        );
    }

    #[cfg(feature = "orca-whirlpool-venue")]
    // Built with one kind, the enum has one variant and the `else`
    // can't be reached; with several it can.
    #[allow(irrefutable_let_patterns)]
    #[test]
    fn a_whirlpool_reads_its_tick_arrays_and_quotes_as_the_program() {
        let (address, mut host) = sol_usdc("orca-whirlpool-sol-usdc");
        let session = session(&[Some(address)]);
        let pool = read(&mut host, &session, 0).expect("the pool reads");
        assert_eq!(
            host.calls, 2,
            "the pool and the clock, then its arrays and mints (a static fee reads no oracle)"
        );
        assert_eq!(pool.mints, [key(SOL_MINT), key(USDC_MINT)]);
        assert_eq!(pool.decimals, [9, 6]);
        assert_eq!(pubkey(pool.program), whirlpool::PROGRAM_ID);
        let PoolKind::Whirlpool {
            pool: state,
            arrays,
            oracle,
        } = &pool.kind
        else {
            panic!("a Whirlpool");
        };
        assert!(oracle.is_none(), "a static-fee pool has no oracle");
        assert_eq!(
            pool.vaults,
            [
                address_of(&state.token_vault_a),
                address_of(&state.token_vault_b)
            ]
        );
        // The program's quote, from the same accounts as read.
        let request = whirlpool::SwapRequest {
            direction: whirlpool::SwapDirection::AToB,
            mode: whirlpool::SwapMode::ExactIn,
            amount: 25_000_000_000,
            sqrt_price_limit_x64: 0,
            timestamp_s: TIMESTAMP_S as u64,
        };
        let direct =
            whirlpool::quote(&pubkey(address), state, arrays, None, &request).expect("a quote");
        assert_eq!(
            pool.quote_exact_in(Way::BaseIn, 25_000_000_000),
            Some(direct.amount_out)
        );
        // SOL was about $70 at the fixture's slot.
        assert!(
            (60.0..80.0).contains(&pool.mid()),
            "SOL in dollars: {}",
            pool.mid()
        );
        check_units(&pool);
    }

    #[cfg(feature = "raydium-clmm-venue")]
    // Built with one kind, the enum has one variant and the `else`
    // can't be reached; with several it can.
    #[allow(irrefutable_let_patterns)]
    #[test]
    fn a_clmm_pool_reads_its_config_extension_and_arrays() {
        let (address, mut host) = sol_usdc("raydium-clmm-sol-usdc");
        let session = session(&[Some(address)]);
        let pool = read(&mut host, &session, 0).expect("the pool reads");
        assert_eq!(
            host.calls, 3,
            "the pool and the clock, then config, extension and mints, then the arrays"
        );
        let PoolKind::RaydiumClmm {
            pool: state,
            config,
            extension,
            arrays,
        } = &pool.kind
        else {
            panic!("a CLMM pool");
        };
        assert!(!arrays.is_empty());
        assert_eq!(
            pool.decimals,
            [state.mint_decimals_0, state.mint_decimals_1]
        );
        let request = clmm::SwapRequest {
            direction: clmm::SwapDirection::OneForZero,
            mode: clmm::SwapMode::ExactIn,
            amount: 3_000_000_000,
            sqrt_price_limit_x64: 0,
            block_timestamp_s: TIMESTAMP_S as u64,
        };
        let direct = clmm::quote(
            &pubkey(address),
            state,
            config,
            arrays,
            extension.as_deref(),
            &request,
        )
        .expect("a quote");
        assert_eq!(
            pool.quote_exact_in(Way::QuoteIn, 3_000_000_000),
            Some(direct.amount_out)
        );
        check_units(&pool);
    }

    #[cfg(feature = "meteora-dlmm-venue")]
    // Built with one kind, the enum has one variant and the `else`
    // can't be reached; with several it can.
    #[allow(irrefutable_let_patterns)]
    #[test]
    fn a_dlmm_pair_reads_its_bins_and_mints() {
        let (address, accounts) = fixture("meteora-dlmm-pair");
        let mut host = host(accounts);
        let session = session(&[Some(address)]);
        let pool = read(&mut host, &session, 0).expect("the pair reads");
        let PoolKind::MeteoraDlmm {
            pair,
            bins,
            transfers,
        } = &pool.kind
        else {
            panic!("a DLMM pair");
        };
        assert_eq!(bins.arrays.len(), dlmm::SWAP_BIN_ARRAYS_MAX);
        let amount = 10u64.pow(u32::from(pool.decimals[0]));
        let direct = dlmm::quote_exact_in(
            pair,
            bins,
            dlmm::Direction::XToY,
            amount,
            transfers,
            pool.clock.slot,
            pool.clock.unix_timestamp,
        )
        .expect("a quote");
        assert_eq!(
            pool.quote_exact_in(Way::BaseIn, amount),
            Some(direct.amount_out)
        );
        check_units(&pool);
    }

    #[cfg(feature = "meteora-damm-v2-venue")]
    // Built with one kind, the enum has one variant and the `else`
    // can't be reached; with several it can.
    #[allow(irrefutable_let_patterns)]
    #[test]
    fn a_damm_v2_pool_reads_as_one_validated_snapshot() {
        let (address, accounts) = fixture("meteora-damm-v2-pools");
        let mut host = host(accounts);
        let session = session(&[Some(address)]);
        let pool = read(&mut host, &session, 0).expect("the pool reads");
        let PoolKind::MeteoraDammV2 { snapshot } = &pool.kind else {
            panic!("a DAMM v2 pool");
        };
        assert_eq!(
            pool.vaults,
            snapshot.pool().vaults().map(|vault| address_of(&vault))
        );
        let amount = 10u64.pow(u32::from(pool.decimals[0]));
        let direct = snapshot
            .swap_exact_in(damm_v2::Direction::AToB, amount, snapshot.observation())
            .expect("a quote");
        assert_eq!(
            pool.quote_exact_in(Way::BaseIn, amount),
            Some(direct.amount_out)
        );
        check_units(&pool);
    }

    #[cfg(feature = "pumpswap-venue")]
    // Built with one kind, the enum has one variant and the `else`
    // can't be reached; with several it can.
    #[allow(irrefutable_let_patterns)]
    #[test]
    fn a_pumpswap_pool_reads_its_configs_vaults_and_supply() {
        let (address, mut accounts) = fixture("pumpswap-sol-pool");
        accounts.insert(Address::CLOCK, clock(77));
        let mut host = host(accounts);
        let session = session(&[Some(address)]);
        let pool = read(&mut host, &session, 0).expect("the pool reads");
        let PoolKind::PumpSwap {
            pool: state,
            global,
            fees,
            reserves,
        } = &pool.kind
        else {
            panic!("a PumpSwap pool");
        };
        assert!(reserves.base > 0 && reserves.quote_vault > 0);
        let amount = 10u64.pow(u32::from(pool.decimals[1]));
        let direct = pumpswap::quote_exact_in(
            state,
            global,
            fees,
            reserves,
            pumpswap::Direction::QuoteIn,
            amount,
        )
        .expect("a quote");
        assert_eq!(
            pool.quote_exact_in(Way::QuoteIn, amount),
            Some(direct.amount_out)
        );
        check_units(&pool);
    }

    #[cfg(feature = "orca-whirlpool-venue")]
    #[test]
    fn a_pool_that_cant_be_read_says_why_and_the_others_still_read() {
        let (address, mut host) = sol_usdc("orca-whirlpool-sol-usdc");
        let stranger = Address([3; 32]);
        host.accounts.insert(
            stranger,
            ChainAccount {
                owner: Address([4; 32]),
                data: vec![1, 2],
            },
        );
        let gone = Address([5; 32]);
        let session = session(&[Some(address), None, Some(stranger), Some(gone)]);
        assert_eq!(
            read(&mut host, &session, 1),
            Err(FeedError::Missing),
            "a venue with no address"
        );
        assert_eq!(
            read(&mut host, &session, 2),
            Err(FeedError::WrongOwner),
            "a program no quote reads"
        );
        assert_eq!(
            read(&mut host, &session, 3),
            Err(FeedError::Missing),
            "no account there"
        );
        assert_eq!(
            read(&mut host, &session, 9),
            Err(FeedError::Missing),
            "a venue the session lacks"
        );

        let mut source = PoolsSource::default();
        for index in 0..4 {
            source
                .set(index, VenueId::new(index).map(PoolId::unchecked))
                .unwrap();
        }
        assert_eq!(
            source.set(POOLS_MAX, VenueId::new(0).map(PoolId::unchecked)),
            Err(FeedError::OverBudget)
        );
        let pools =
            <Pools as Feed>::read(&source, &mut Reader::new(&mut host, &session, 77)).unwrap();
        assert!(matches!(pools.get(0), Some(Ok(_))));
        assert_eq!(pools.get(2), Some(&Err(FeedError::WrongOwner)));
        assert_eq!(pools.get(4), None, "a place not named");
        assert_eq!(pools.iter().count(), 4);
    }

    #[cfg(feature = "orca-whirlpool-venue")]
    #[test]
    fn a_pool_without_its_clock_or_mints_isnt_read() {
        let (address, mut host) = sol_usdc("orca-whirlpool-sol-usdc");
        let session = session(&[Some(address)]);
        let mut no_mint = host.clone();
        no_mint.accounts.remove(&key(USDC_MINT));
        assert_eq!(read(&mut no_mint, &session, 0), Err(FeedError::Missing));
        host.accounts.remove(&Address::CLOCK);
        assert_eq!(read(&mut host, &session, 0), Err(FeedError::Missing));
    }

    /// A read that reaches only `ways`, `arrays` deep.
    #[cfg(any(
        feature = "orca-whirlpool-venue",
        feature = "raydium-clmm-venue",
        feature = "meteora-dlmm-venue"
    ))]
    fn read_reaching(
        host: &mut FakeHost,
        session: &Session,
        ways: Ways,
        arrays: Option<u8>,
    ) -> Result<Pool, FeedError> {
        let source = PoolSource {
            venue: PoolId::unchecked(VenueId::new(0).expect("a venue in range")),
            reach: Reach {
                ways,
                arrays_per_way: arrays,
            },
        };
        <Pool as Feed>::read(&source, &mut Reader::new(host, session, 77))
    }

    #[cfg(feature = "orca-whirlpool-venue")]
    #[test]
    fn a_reach_that_sells_one_mint_quotes_that_way_alone() {
        let (address, host) = sol_usdc("orca-whirlpool-sol-usdc");
        let session = session(&[Some(address)]);
        let full = read(&mut host.clone(), &session, 0).expect("the full read");
        let mut selling = host.clone();
        let pool = read_reaching(&mut selling, &session, Ways::Selling(key(SOL_MINT)), None)
            .expect("the read selling SOL");
        assert_eq!(pool.quotable, [true, false], "SOL is the Whirlpool's base");
        let sol = 40_000_000_000;
        assert_eq!(
            pool.quote_exact_in(Way::BaseIn, sol),
            full.quote_exact_in(Way::BaseIn, sol),
            "a way it reached quotes as the full read does"
        );
        assert_eq!(
            pool.quote_exact_in(Way::QuoteIn, 1_000_000),
            None,
            "never the other way"
        );
        let full_arrays = |pool: &Pool| match &pool.kind {
            PoolKind::Whirlpool { arrays, .. } => arrays.len(),
            #[allow(unreachable_patterns)]
            _ => unreachable!("a Whirlpool"),
        };
        assert!(
            full_arrays(&pool) < full_arrays(&full),
            "one way reads fewer arrays"
        );
        let mut elsewhere = host.clone();
        let other = read_reaching(
            &mut elsewhere,
            &session,
            Ways::Selling(Address([7; 32])),
            None,
        )
        .expect("a pool that doesn't trade the mint still reads");
        assert_eq!(other.quotable, [false, false]);
        assert_eq!(other.quote_exact_in(Way::BaseIn, sol), None);
        assert_eq!(full_arrays(&other), 0, "and reads no arrays");
    }

    #[cfg(feature = "raydium-clmm-venue")]
    #[test]
    fn a_bounded_reach_refuses_what_crosses_past_it_and_quotes_the_rest_exactly() {
        let (address, host) = sol_usdc("raydium-clmm-sol-usdc");
        let session = session(&[Some(address)]);
        let full = read(&mut host.clone(), &session, 0).expect("the full read");
        let mut bounded = host.clone();
        let pool =
            read_reaching(&mut bounded, &session, Ways::Both, Some(1)).expect("one array a way");
        let arrays = |pool: &Pool| match &pool.kind {
            PoolKind::RaydiumClmm { arrays, .. } => arrays.len(),
            #[allow(unreachable_patterns)]
            _ => unreachable!("a CLMM pool"),
        };
        assert!(arrays(&pool) <= 2 && arrays(&pool) < arrays(&full));
        // Doubling sizes until the bounded read refuses: every size it
        // quotes is the full read's number, and it refuses one the full
        // read can quote, rather than inventing one.
        let mut sol = 1_000_000u64;
        let mut refused = false;
        for _ in 0..40 {
            match pool.quote_exact_in(Way::BaseIn, sol) {
                Some(out) => assert_eq!(Some(out), full.quote_exact_in(Way::BaseIn, sol)),
                None => {
                    assert!(
                        full.quote_exact_in(Way::BaseIn, sol).is_some(),
                        "the full read reaches further"
                    );
                    refused = true;
                    break;
                }
            }
            sol = sol.saturating_mul(2);
        }
        assert!(refused, "a large enough sale crosses past one array");
    }

    #[cfg(feature = "meteora-dlmm-venue")]
    // Built with one kind, the enum has one variant and the `else`
    // can't be reached; with several it can.
    #[allow(irrefutable_let_patterns)]
    #[test]
    fn a_dlmm_reach_reads_the_bins_the_swap_walks() {
        let (address, accounts) = fixture("meteora-dlmm-pair");
        let session = session(&[Some(address)]);
        let full = read(&mut host(accounts.clone()), &session, 0).expect("the full read");
        let x = full.mints[0];
        let pool = read_reaching(&mut host(accounts), &session, Ways::Selling(x), Some(2))
            .expect("selling X, two arrays down");
        let PoolKind::MeteoraDlmm { pair, bins, .. } = &pool.kind else {
            panic!("a DLMM pair");
        };
        let active = dlmm::bin_array_index(pair.active_id);
        let indexes: Vec<i64> = bins.arrays.iter().map(|array| array.index).collect();
        assert_eq!(
            indexes,
            vec![active - 2, active - 1, active],
            "down from the active bin"
        );
        let amount = 10u64.pow(u32::from(pool.decimals[0]));
        assert_eq!(
            pool.quote_exact_in(Way::BaseIn, amount),
            full.quote_exact_in(Way::BaseIn, amount)
        );
        assert_eq!(pool.quote_exact_in(Way::QuoteIn, 1), None);
    }

    #[cfg(all(feature = "orca-whirlpool-venue", feature = "raydium-clmm-venue"))]
    #[test]
    fn pools_read_in_three_batches_however_many_there_are() {
        let (whirl, mut accounts) = fixture("orca-whirlpool-sol-usdc");
        let (clmm, more) = fixture("raydium-clmm-sol-usdc");
        accounts.extend(more);
        accounts.insert(Address::CLOCK, clock(77));
        accounts.insert(key(SOL_MINT), mint(9));
        accounts.insert(key(USDC_MINT), mint(6));
        let session = session(&[Some(whirl), Some(clmm)]);
        let mut source = PoolsSource::default();
        source
            .set(0, VenueId::new(0).map(PoolId::unchecked))
            .unwrap();
        source
            .set(1, VenueId::new(1).map(PoolId::unchecked))
            .unwrap();
        let mut together = host(accounts.clone());
        let pools =
            <Pools as Feed>::read(&source, &mut Reader::new(&mut together, &session, 77)).unwrap();
        assert!(matches!(pools.get(0), Some(Ok(_))) && matches!(pools.get(1), Some(Ok(_))));
        assert_eq!(
            together.calls, 3,
            "pools and clock; what they name; the CLMM pool's arrays"
        );
        let mut alone = host(accounts.clone());
        for venue in 0..2 {
            read(&mut alone, &session, venue).unwrap();
        }
        assert!(
            together.calls < alone.calls,
            "fewer calls than one pool at a time"
        );
        source.reach = Reach {
            ways: Ways::Selling(key(SOL_MINT)),
            arrays_per_way: Some(3),
        };
        let mut selling = host(accounts);
        let read =
            <Pools as Feed>::read(&source, &mut Reader::new(&mut selling, &session, 77)).unwrap();
        for (_, pool) in read.iter() {
            let pool = pool.as_ref().expect("each pool reads");
            let sold = pool.tokens(Way::BaseIn).0 == key(SOL_MINT);
            assert_eq!(
                pool.quotable,
                [sold, !sold],
                "the way that sells SOL, alone"
            );
        }
    }

    #[test]
    fn amounts_convert_to_the_pools_units_and_back() {
        assert_eq!(units_of(1_500_000, 6), Some(1_500_000_000));
        assert_eq!(units_of(7, 9), Some(7));
        assert_eq!(
            units_of(1, 10),
            None,
            "more than nine decimals has no exact unit"
        );
        assert_eq!(units_of(u64::MAX, 6), None, "past a u64");
        assert_eq!(
            atoms_of(1_500_000_999, 6),
            Some(1_500_000),
            "rounded down to whole atoms"
        );
        assert_eq!(atoms_of(5, 12), None);
    }
}
