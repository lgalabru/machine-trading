//! A pool, read ready to quote: [`Pool`], watched by its venue.
//!
//! A strategy names a pool by its [`VenueId`]; the kit reads the rest. The
//! venue's address comes from the session, the program from the pool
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
//! (`Scale::POOL`: a billionth of a token per [`Lots`] and per
//! [`QuoteAtoms`], a billionth of the quote token per base unit per
//! [`Ticks`]), and names the mints, vaults and token programs a route needs.
//! Each kind is built with its `*-venue` feature.

#![cfg(any(
    feature = "orca-whirlpool-venue",
    feature = "raydium-clmm-venue",
    feature = "meteora-dlmm-venue",
    feature = "meteora-damm-v2-venue",
    feature = "pumpswap-venue",
))]

use solana_pubkey::Pubkey;

#[cfg(feature = "meteora-damm-v2-venue")]
use crate::protocols::meteora::damm_v2;
#[cfg(feature = "meteora-dlmm-venue")]
use crate::protocols::meteora::dlmm;
#[cfg(feature = "orca-whirlpool-venue")]
use crate::protocols::orca::whirlpool;
#[cfg(feature = "pumpswap-venue")]
use crate::protocols::pumpswap;
#[cfg(feature = "raydium-clmm-venue")]
use crate::protocols::raydium::clmm;
use crate::{
    decide::{
        Address, ChainAccount, ChainClock, Decode, Feed, FeedError, Lots, QuoteAtoms, Reader,
        Ticks, VenueId,
    },
    token,
};

/// The most pools one [`Pools`] watches: the largest benchmark universe
/// has twelve (`backrun-thin-pools`).
pub const POOLS_MAX: usize = 12;

/// Raydium tick arrays a quote may need either way: a large swap on a thin
/// pool crosses a few of its 60-tick arrays, and the backrun tasks read
/// this many (`bench/tasks/backrun-*`).
pub const CLMM_ARRAYS_EACH_WAY: usize = 16;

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
    pub venue: VenueId,
    pub address: Address,
    /// The program that owns the pool.
    pub program: Address,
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

impl Feed for Pool {
    type Source = VenueId;

    fn read(venue: &VenueId, reader: &mut Reader<'_>) -> Result<Pool, FeedError> {
        let info = reader
            .session()
            .venues
            .get(venue.index())
            .ok_or(FeedError::Missing)?;
        let address = info.address.ok_or(FeedError::Missing)?;
        let account = reader.account(address)?.ok_or(FeedError::Missing)?;
        let clock = read_clock(reader)?;
        let program = account.owner;
        let read = read_kind(reader, address, &account, &clock)?;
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
            venue: *venue,
            address,
            program,
            mints: read.mints,
            vaults: read.vaults,
            token_programs,
            decimals,
            clock,
            kind: read.kind,
        })
    }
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
) -> Result<Read, FeedError> {
    let owner = pubkey(account.owner);
    #[cfg(feature = "orca-whirlpool-venue")]
    if owner == whirlpool::PROGRAM_ID {
        return read_whirlpool(reader, address, &account.data);
    }
    #[cfg(feature = "raydium-clmm-venue")]
    if owner == clmm::PROGRAM_ID {
        return read_clmm(reader, address, &account.data);
    }
    #[cfg(feature = "meteora-dlmm-venue")]
    if owner == dlmm::PROGRAM_ID {
        return read_dlmm(reader, address, &account.data, clock);
    }
    #[cfg(feature = "meteora-damm-v2-venue")]
    if owner == damm_v2::PROGRAM_ID {
        return read_damm_v2(reader, address, account, clock);
    }
    #[cfg(feature = "pumpswap-venue")]
    if owner == pumpswap::PROGRAM_ID {
        return read_pumpswap(reader, &account.data);
    }
    let _ = (reader, address, clock, owner);
    Err(FeedError::WrongOwner)
}

fn read_clock(reader: &mut Reader<'_>) -> Result<ChainClock, FeedError> {
    let account = reader.account(Address::CLOCK)?.ok_or(FeedError::Missing)?;
    ChainClock::decode(&account.owner, &account.data)
}

/// A Whirlpool's tick arrays either way from its tick, and its oracle.
#[cfg(feature = "orca-whirlpool-venue")]
fn read_whirlpool(
    reader: &mut Reader<'_>,
    address: Address,
    data: &[u8],
) -> Result<Read, FeedError> {
    let pool = whirlpool::Whirlpool::decode(data).map_err(|_| FeedError::Undecodable)?;
    let key = pubkey(address);
    let mut starts: Vec<(i32, Pubkey)> = Vec::new();
    for direction in [
        whirlpool::SwapDirection::AToB,
        whirlpool::SwapDirection::BToA,
    ] {
        for found in whirlpool::tick_array_addresses(&key, &pool, direction) {
            if !starts.contains(&found) {
                starts.push(found);
            }
        }
    }
    let mut keys: Vec<Address> = starts.iter().map(|(_, at)| address_of(at)).collect();
    keys.push(address_of(&whirlpool::ix::oracle_address(&key)));
    let mut found = reader.accounts(&keys)?;
    let oracle = match found.pop().flatten() {
        Some(account) => Some(Box::new(
            whirlpool::Oracle::decode(&account.data).map_err(|_| FeedError::Undecodable)?,
        )),
        None => None,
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
        mints: [
            address_of(&pool.token_mint_a),
            address_of(&pool.token_mint_b),
        ],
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

/// A Raydium pool's config, bitmap extension and the initialized tick
/// arrays a swap either way enters first. An array the bitmap lists but no
/// account holds was closed since; a quote that needs it says so.
#[cfg(feature = "raydium-clmm-venue")]
fn read_clmm(reader: &mut Reader<'_>, address: Address, data: &[u8]) -> Result<Read, FeedError> {
    let pool = clmm::Pool::decode(data).map_err(|_| FeedError::Undecodable)?;
    let key = pubkey(address);
    let [config, extension]: [Option<ChainAccount>; 2] = reader
        .accounts(&[
            address_of(&pool.amm_config),
            address_of(&clmm::ix::bitmap_extension_address(&key)),
        ])?
        .try_into()
        .map_err(|_| FeedError::Undecodable)?;
    let config = config.ok_or(FeedError::Missing)?;
    let config = clmm::AmmConfig::decode(&config.data).map_err(|_| FeedError::Undecodable)?;
    let extension = match extension {
        Some(account) => Some(Box::new(
            clmm::BitmapExtension::decode(&account.data).map_err(|_| FeedError::Undecodable)?,
        )),
        None => None,
    };
    let mut starts: Vec<i32> = Vec::new();
    for direction in [
        clmm::SwapDirection::ZeroForOne,
        clmm::SwapDirection::OneForZero,
    ] {
        let found = clmm::tick_arrays_in_direction(
            &pool,
            extension.as_deref(),
            direction,
            CLMM_ARRAYS_EACH_WAY,
        )
        .map_err(|_| FeedError::Undecodable)?;
        for start in found {
            if !starts.contains(&start) {
                starts.push(start);
            }
        }
    }
    let keys: Vec<Address> = starts
        .iter()
        .map(|start| address_of(&clmm::ix::tick_array_address(&key, *start)))
        .collect();
    let mut arrays = Vec::with_capacity(keys.len());
    for account in reader.accounts(&keys)?.into_iter().flatten() {
        arrays.push(clmm::TickArray::decode(&account.data).map_err(|_| FeedError::Undecodable)?);
    }
    Ok(Read {
        mints: [
            address_of(&pool.token_mint_0),
            address_of(&pool.token_mint_1),
        ],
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

/// A DLMM pair's bin arrays around the active bin, and its mints' transfer
/// fees; a mint whose extensions a swap can't honour is refused.
#[cfg(feature = "meteora-dlmm-venue")]
fn read_dlmm(
    reader: &mut Reader<'_>,
    address: Address,
    data: &[u8],
    clock: &ChainClock,
) -> Result<Read, FeedError> {
    let pair = dlmm::LbPair::decode(data).map_err(|_| FeedError::Undecodable)?;
    let key = pubkey(address);
    let indexes = dlmm::bin_arrays_around(&pair, DLMM_BIN_ARRAYS_EACH_SIDE);
    let keys: Vec<Address> = indexes
        .iter()
        .map(|index| address_of(&dlmm::ix::bin_array_address(&key, *index)))
        .collect();
    let mut arrays = Vec::with_capacity(indexes.len());
    for (index, account) in indexes.iter().zip(reader.accounts(&keys)?) {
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
    let mints = [
        address_of(&pair.token_x_mint),
        address_of(&pair.token_y_mint),
    ];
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
    let found = reader.accounts(&[
        address_of(&pumpswap::ix::global_config_address()),
        address_of(&pumpswap::ix::fee_config_address()),
        vaults[0],
        vaults[1],
    ])?;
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

impl Pool {
    /// The atoms out for `amount` atoms in, exactly as the program would
    /// move them; `None` when the pool can't take all of it.
    pub fn quote_exact_in(&self, way: Way, amount: u64) -> Option<u64> {
        if amount == 0 {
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
    pub fn sell(&self, base: Lots) -> Option<QuoteAtoms> {
        let atoms = atoms_of(base.get(), self.decimals[0])?;
        let out = self.quote_exact_in(Way::BaseIn, atoms)?;
        QuoteAtoms::new(units_of(out, self.decimals[1])?).ok()
    }

    /// What buying with `quote` gives, in the pools' units.
    pub fn buy(&self, quote: QuoteAtoms) -> Option<Lots> {
        let atoms = atoms_of(quote.get(), self.decimals[1])?;
        let out = self.quote_exact_in(Way::QuoteIn, atoms)?;
        Lots::new(units_of(out, self.decimals[0])?).ok()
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
    pub fn price(&self) -> Option<Ticks> {
        let ticks = (self.mid() * TICKS_PER_QUOTE).round();
        if !(ticks >= 0.0 && ticks < u64::MAX as f64) {
            return None;
        }
        Ticks::new(ticks as u64).ok()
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

/// Where [`Pools`] read from: up to [`POOLS_MAX`] venues, by place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolsSource {
    venues: [Option<VenueId>; POOLS_MAX],
}

impl PoolsSource {
    /// Name, or clear, the pool at `index`; past [`POOLS_MAX`], nothing.
    pub fn set(&mut self, index: usize, venue: Option<VenueId>) -> Result<(), FeedError> {
        let slot = self.venues.get_mut(index).ok_or(FeedError::OverBudget)?;
        *slot = venue;
        Ok(())
    }

    pub fn venues(&self) -> &[Option<VenueId>; POOLS_MAX] {
        &self.venues
    }
}

impl Feed for Pools {
    type Source = PoolsSource;

    /// Each pool on its own: one that can't be read says why, and the
    /// others are read all the same.
    fn read(source: &PoolsSource, reader: &mut Reader<'_>) -> Result<Pools, FeedError> {
        let mut items = Vec::with_capacity(POOLS_MAX);
        for venue in &source.venues {
            items.push(venue.map(|venue| <Pool as Feed>::read(&venue, reader)));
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

    use super::*;
    use crate::decide::{FakeHost, Session, host::Edge};

    /// A fixture's accounts by address, as a fake chain holds them.
    fn fixture(name: &str) -> (Address, BTreeMap<Address, ChainAccount>) {
        let path = format!(
            "{}/tests/fixtures/{name}/accounts.json.gz",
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
            .map(|(index, address)| crate::VenueInfo {
                id: format!("orca:amm:pool-{index}"),
                kind: crate::InterfaceKind::Amm,
                address: address.map(|address| address.to_base58()),
                tradable: true,
            })
            .collect();
        let legacy = crate::Session {
            steps: 10,
            slots_per_step: 1,
            start_slot: 0,
            end_slot: 10,
            symbol: String::new(),
            start_mark: 100.0,
            start_oracle: 100.0,
            cap: f64::INFINITY,
            max_drawdown: 50.0,
            mandate: crate::Mandate::perp("phoenix", "SOL", 1.0, 50.0),
            venue: String::new(),
            authority: String::new(),
            vars: Vec::new(),
            seed: 7,
            venues,
            reports: crate::Reports::default(),
            applies_tx_options: false,
        };
        Edge::session(&legacy, None)
            .expect("a session in the pools' units")
            .1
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
        <Pool as Feed>::read(&venue, &mut Reader::new(host, session, 77))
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
            Lots::new(units_of(one, pool.decimals[0]).expect("at most nine decimals")).unwrap();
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
            host.calls, 4,
            "the pool, the clock, its arrays and oracle, the mints"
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
            host.calls, 5,
            "the pool, the clock, config and extension, arrays, mints"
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
            source.set(index, VenueId::new(index)).unwrap();
        }
        assert_eq!(
            source.set(POOLS_MAX, VenueId::new(0)),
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
